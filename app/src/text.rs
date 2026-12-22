//! Text from outside the window, made safe to show.
//!
//! The views draw every such text as plain text (`Text.PlainText`), so it can never be read as
//! markup. What plain text still lets through are characters that change how the text around
//! them looks: control characters (a line break inside a name, a terminal escape), the line and
//! paragraph separators, and the Unicode bidirectional embeddings, overrides and isolates that
//! can make `evil\u{202E}txt.exe` read as `evilexe.txt`. Those are shown as escapes,
//! `\u{202E}`, before the text reaches QML (DESIGN §14, ARCHITECTURE §10).
//!
//! This is the interface's rule, and it is deliberately narrower than the logs': the log
//! formatter (`my_drive_log`, ARCHITECTURE §12) also escapes backslashes, zero-width characters
//! and the bidirectional marks, because a log line is parsed by tools; a person reading a name
//! is not misled by those. The marks LRM (U+200E), RLM (U+200F) and ALM (U+061C) are left alone
//! here: they cannot reorder text outside the name they are in.
//!
//! Text from the bus can be of any length; [`from_outside`] also cuts it to
//! [`OUTSIDE_TEXT_LIMIT`] characters, so a daemon or a bus cannot make the window lay out a
//! megabyte of text.

use std::fmt::Write as _;

/// The most characters of a text from outside that the window shows; longer ones are cut and
/// end with "…".
pub const OUTSIDE_TEXT_LIMIT: usize = 512;

/// The most characters of an error's details the window shows and copies: room for Microsoft's
/// longest answers, and no more.
pub const DETAILS_LIMIT: usize = 8192;

/// The most characters of a version the window accepts.
pub const VERSION_LIMIT: usize = 64;

/// Whether `c` is shown as an escape rather than as itself: exactly the characters DESIGN §14
/// names, U+202A–U+202E, U+2066–U+2069, U+2028, U+2029, the C0 controls, DEL and the C1
/// controls.
#[must_use]
pub fn is_escaped(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'..='\u{001F}'
            | '\u{007F}'..='\u{009F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// `text` with every character [`is_escaped`] names written as `\u{XXXX}` (four or more
/// upper-case hexadecimal digits); everything else, backslashes included, as it is.
///
/// The result is meant to be read by a person, not parsed back. Escaping twice changes nothing
/// more: an escape is made only of characters that are not escaped.
#[must_use]
pub fn escape_for_display(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        if is_escaped(c) {
            // Writing to a `String` cannot fail.
            let _ = write!(shown, "\\u{{{:04X}}}", u32::from(c));
        } else {
            shown.push(c);
        }
    }
    shown
}

/// `text` cut to `limit` characters, the last of them "…", when it is longer; whole characters
/// only.
#[must_use]
pub fn cut(text: &str, limit: usize) -> &str {
    if text.char_indices().nth(limit).is_none() {
        return text;
    }
    // `limit - 1` characters and the ellipsis make `limit`.
    let end = text
        .char_indices()
        .nth(limit.saturating_sub(1))
        .map_or(text.len(), |(index, _)| index);
    &text[..end]
}

/// A text from the bus, ready for the window: cut to [`OUTSIDE_TEXT_LIMIT`] characters (ending
/// in "…" when cut), then escaped for display.
#[must_use]
pub fn from_outside(text: &str) -> String {
    let kept = cut(text, OUTSIDE_TEXT_LIMIT);
    let mut shown = escape_for_display(kept);
    if kept.len() < text.len() {
        shown.push('…');
    }
    shown
}

/// [`from_outside`], wrapped in a first-strong isolate (FSI … PDI), for a name or an address
/// inside a sentence of ours: a right-to-left one cannot reorder the words around it (DESIGN
/// §14). Escaped first and wrapped second, so nothing inside can close the isolate.
#[must_use]
pub fn isolated(text: &str) -> String {
    format!("\u{2068}{}\u{2069}", from_outside(text))
}

/// The details of an error, for **Show details** and **Copy details** (DESIGN §7.3): their line
/// breaks are kept, every other character [`is_escaped`] names is escaped, and the whole is cut
/// to [`DETAILS_LIMIT`] characters.
#[must_use]
pub fn details_from_outside(text: &str) -> String {
    let text = text.trim_end();
    let kept = cut(text, DETAILS_LIMIT);
    let mut shown = String::with_capacity(kept.len());
    for (index, line) in kept.split('\n').enumerate() {
        if index > 0 {
            shown.push('\n');
        }
        shown.push_str(&escape_for_display(line.strip_suffix('\r').unwrap_or(line)));
    }
    if kept.len() < text.len() {
        shown.push('…');
    }
    shown
}

/// Whether `version` is one the window shows: 1 to [`VERSION_LIMIT`] characters of ASCII
/// letters, digits, `.`, `+` and `-`, as Cargo and semantic versioning write versions. Anything
/// else is treated as a daemon that did not answer properly.
#[must_use]
pub fn is_valid_version(version: &str) -> bool {
    (1..=VERSION_LIMIT).contains(&version.len())
        && version
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'+' | b'-'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn ordinary_text_is_unchanged() {
        assert_eq!(
            escape_for_display("Report 2026 (final).pdf"),
            "Report 2026 (final).pdf"
        );
        assert_eq!(
            escape_for_display("Çalışma ağacı – 日本語"),
            "Çalışma ağacı – 日本語"
        );
        assert_eq!(escape_for_display("C:\\path\\u{41}"), "C:\\path\\u{41}");
        assert_eq!(escape_for_display(""), "");
    }

    #[test]
    fn exactly_the_design_set_is_escaped() {
        assert_eq!(
            escape_for_display("evil\u{202E}txt.exe"),
            "evil\\u{202E}txt.exe"
        );
        assert_eq!(escape_for_display("a\nb\tc"), "a\\u{000A}b\\u{0009}c");
        assert_eq!(escape_for_display("\u{1B}[31mred"), "\\u{001B}[31mred");
        assert_eq!(
            escape_for_display("\u{2066}x\u{2069}"),
            "\\u{2066}x\\u{2069}"
        );
        assert_eq!(
            escape_for_display("\u{7F}\u{80}\u{9F}"),
            "\\u{007F}\\u{0080}\\u{009F}"
        );
        assert_eq!(
            escape_for_display("a\u{2028}b\u{2029}c"),
            "a\\u{2028}b\\u{2029}c"
        );
        assert_eq!(escape_for_display("\u{202A}\u{202D}"), "\\u{202A}\\u{202D}");
    }

    #[test]
    fn marks_and_zero_width_characters_are_left_alone() {
        for text in [
            "a\u{200E}b",
            "a\u{200F}b",
            "a\u{061C}b",
            "a\u{200B}b",
            "a\u{FEFF}b",
            "\u{A0}",
        ] {
            assert_eq!(escape_for_display(text), text);
        }
    }

    #[test]
    fn long_text_is_cut_on_a_character_boundary() {
        assert_eq!(cut("abcdef", 4), "abc");
        assert_eq!(cut("abcd", 4), "abcd");
        assert_eq!(cut("çğüşöı", 3), "çğ");
        assert_eq!(from_outside("short"), "short");
        let long = "ü".repeat(OUTSIDE_TEXT_LIMIT + 1);
        let shown = from_outside(&long);
        assert_eq!(shown.chars().count(), OUTSIDE_TEXT_LIMIT);
        assert!(shown.ends_with("ü…"));
        assert_eq!(
            from_outside(&"x".repeat(OUTSIDE_TEXT_LIMIT)),
            "x".repeat(OUTSIDE_TEXT_LIMIT)
        );
    }

    #[test]
    fn text_from_outside_is_cut_before_it_is_escaped() {
        let shown = from_outside(&"\n".repeat(1 << 20));
        // 511 kept characters, each shown as an eight-character escape, and the ellipsis.
        assert_eq!(shown.chars().count(), (OUTSIDE_TEXT_LIMIT - 1) * 8 + 1);
        assert!(!shown.chars().any(is_escaped));
    }

    #[test]
    fn details_keep_their_lines_and_nothing_else() {
        assert_eq!(
            details_from_outside("my-drive error: x\r\nHTTP 400\n\tat\u{202E}\n\n"),
            "my-drive error: x\nHTTP 400\n\\u{0009}at\\u{202E}"
        );
        let long = details_from_outside(&"é\n".repeat(DETAILS_LIMIT));
        assert_eq!(long.chars().count(), DETAILS_LIMIT);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn a_name_cannot_leave_its_isolate() {
        assert_eq!(
            isolated("a\u{2069}b\u{202E}"),
            "\u{2068}a\\u{2069}b\\u{202E}\u{2069}"
        );
    }

    #[test]
    fn versions_are_checked() {
        for good in ["0.1.0-dev", "1.2.3+build.7", "2026.12", "a"] {
            assert!(is_valid_version(good), "{good}");
        }
        for bad in [
            "",
            "1.0 beta",
            "1.0\n",
            "1.0\u{202E}",
            "１.0",
            &"9".repeat(65),
        ] {
            assert!(!is_valid_version(bad), "{bad:?}");
        }
        assert!(is_valid_version(&"9".repeat(64)));
    }

    proptest! {
        #[test]
        fn nothing_escaped_survives_and_escaping_twice_changes_nothing(text in any::<String>()) {
            let shown = escape_for_display(&text);
            prop_assert!(!shown.chars().any(is_escaped));
            prop_assert_eq!(escape_for_display(&shown), shown);
        }

        #[test]
        fn text_without_escaped_characters_is_kept(
            text in "[^\\x00-\\x1F\\x7F-\\x9F\u{2028}\u{2029}\u{202A}-\u{202E}\u{2066}-\u{2069}]*"
        ) {
            prop_assert_eq!(escape_for_display(&text), text);
        }

        #[test]
        fn text_from_outside_is_bounded(text in any::<String>()) {
            let shown = from_outside(&text);
            prop_assert!(!shown.chars().any(is_escaped));
            // At most the limit's worth of characters, each at most an eight-character escape.
            prop_assert!(shown.chars().count() <= OUTSIDE_TEXT_LIMIT * 8);
        }

        #[test]
        fn details_are_bounded_and_escaped(text in any::<String>()) {
            let shown = details_from_outside(&text);
            prop_assert!(!shown.chars().any(|c| c != '\n' && is_escaped(c)));
            prop_assert!(shown.chars().count() <= DETAILS_LIMIT * 8);
        }

        #[test]
        fn valid_versions_are_shown_as_they_are(version in "[0-9A-Za-z.+-]{1,64}") {
            prop_assert!(is_valid_version(&version));
            prop_assert_eq!(from_outside(&version), version);
        }
    }
}
