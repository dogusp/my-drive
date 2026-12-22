//! The log line: one line per event, every piece of text escaped and bounded.
//!
//! Everything that reaches a line (the message, every field however it was recorded, errors
//! and their causes, span names and fields, targets) is written into a [`Line`], which writes
//! as escapes, as it goes: backslashes (`\\`), double quotes (`\"`), every control character
//! (C0 with `\n`, `\r`, `\t`, DEL and C1), the line and paragraph separators, and every
//! character that does not show: each `General_Category=Cf` (format) code point and each
//! `Default_Ignorable_Code_Point` of Unicode, among them the zero-width, joiner, bidirectional,
//! variation selector, tag and Hangul filler characters, and every enclosing mark
//! (`General_Category=Me`), which draws over what comes before it. A combining mark (`Mn`,
//! `Mc`) is shown only on a character of its own text and at most three in a row: one that
//! starts a value or a name, follows the line's own syntax or an escape, or stacks beyond three
//! is escaped. The classes come from the tables in [`crate::unicode_tables`]. So text cannot
//! start a new line, forge a journal priority prefix, rewrite the terminal, or reorder, hide
//! or draw over what is shown (ARCHITECTURE §10, §12), whichever crate logged it and how.
//!
//! The message comes first, unquoted; every field after it is `name="value"`, numbers and
//! booleans too. Since no text can hold a bare `"`, no text can pass for a field.
//!
//! Each value keeps its first [`VALUE_CAP`] bytes of original text and each line its first
//! [`LINE_CAP`] bytes, cut between characters and marked `…[truncated N bytes]`: a field's
//! marker stays inside its quotes (`name="text…[truncated N bytes]"`), so a cut line still reads
//! as fields; the message's marker follows its text. journald splits
//! a longer line into several entries and would read a `<N>` at the start of a piece as that
//! entry's priority.

use std::fmt::{self, Write as _};

use tracing::{Event, Level, Subscriber, field::Field};
use tracing_subscriber::{
    field::{RecordFields, Visit},
    fmt::{
        FmtContext, FormatEvent, FormatFields, FormattedFields,
        format::Writer,
        time::{FormatTime, SystemTime},
    },
    registry::LookupSpan,
};

use crate::unicode_tables::{COMBINING_MARKS, ENCLOSING_MARKS, INVISIBLE};

/// The most bytes of original text of one value (the message, a field, an error with its
/// causes) a line shows; escapes can make what is shown longer.
pub const VALUE_CAP: usize = 4 * 1024;

/// The most bytes a line holds, its newline included: a third of journald's `LineMax`
/// (48 KiB), so the journal never splits it.
pub const LINE_CAP: usize = 16 * 1024;

/// How a truncation marker starts.
const MARKER_START: &str = "…[truncated ";

/// How a truncation marker ends.
const MARKER_END: &str = " bytes]";

/// The room the end of a line may need: the longest marker, the quote that closes a value cut
/// with the line or the space before a marker outside a value (never both), and the newline.
const LINE_END_ROOM: usize = MARKER_START.len() + 20 + MARKER_END.len() + 2;

/// How many combining marks in a row a line shows on one character; any after them are escaped,
/// so marks cannot stack into a tall smear over the text around them.
const MAX_STACKED_MARKS: usize = 3;

/// Whether `code` is in `table`, a list of sorted, disjoint, inclusive ranges.
fn in_table(table: &[(u32, u32)], code: u32) -> bool {
    table
        .binary_search_by(|&(start, end)| {
            if end < code {
                std::cmp::Ordering::Less
            } else if start > code {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Whether `character` is a combining mark (`General_Category=Mn` or `Mc`): it attaches to the
/// character before it, so [`Line`] shows it only after a character of the same text.
pub(crate) fn is_combining_mark(character: char) -> bool {
    let code = u32::from(character);
    code >= 0x300 && in_table(COMBINING_MARKS, code)
}

/// The marker that says `bytes` bytes were left out.
fn marker(bytes: usize) -> String {
    format!("{MARKER_START}{bytes}{MARKER_END}")
}

/// The length of the escape `text` starts with, if it starts with one a [`Line`] writes: `\\`,
/// `\"`, `\n`, `\r`, `\t`, or `\u{…}` with one to six hexadecimal digits.
fn escape_length(text: &str) -> Option<usize> {
    let rest = text.strip_prefix('\\')?;
    if rest.starts_with(['\\', '"', 'n', 'r', 't']) {
        return Some(2);
    }
    let digits = rest.strip_prefix("u{")?;
    let end = digits.find('}')?;
    ((1..=6).contains(&end) && digits[..end].bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then_some(end + 4)
}

/// `text` with everything escaped that a log line escapes (see the crate's documentation), for a
/// program that prints a name from outside to a terminal: it cannot move the cursor, change the
/// text's direction, hide or pass for something else. Text longer than [`LINE_CAP`] once escaped
/// is cut and marked.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut line = Line::default();
    line.text(text);
    line.into_text()
}

/// Whether `character` is always written as a `\u{…}` escape (or `\n`, `\r`, `\t`): every C0
/// control, DEL, every C1 control, the line and paragraph separators, every code point of
/// `General_Category` `Cf` or `Default_Ignorable_Code_Point`, and every enclosing mark (`Me`).
/// Combining marks are escaped by where they stand ([`escape`]).
#[must_use]
pub fn must_escape(character: char) -> bool {
    let code = u32::from(character);
    if code < 0x80 {
        return code < 0x20 || code == 0x7f;
    }
    if code <= 0x9f || code == 0x2028 || code == 0x2029 {
        return true;
    }
    in_table(INVISIBLE, code) || in_table(ENCLOSING_MARKS, code)
}

/// How one character of text is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece {
    /// As itself.
    Char(char),
    /// As a short escape: `\n`, `\r`, `\t`, `\\`, `\"`.
    Short(&'static str),
    /// As `\u{…}` with its code point in hexadecimal.
    Code(u32),
}

impl Piece {
    /// How `character` is written.
    fn of(character: char) -> Self {
        match character {
            '\n' => Self::Short("\\n"),
            '\r' => Self::Short("\\r"),
            '\t' => Self::Short("\\t"),
            '\\' => Self::Short("\\\\"),
            '"' => Self::Short("\\\""),
            other if must_escape(other) => Self::Code(u32::from(other)),
            other => Self::Char(other),
        }
    }

    /// How many bytes it takes.
    fn len(self) -> usize {
        match self {
            Self::Char(character) => character.len_utf8(),
            Self::Short(text) => text.len(),
            // `\u{` and `}` around at least one hexadecimal digit.
            Self::Code(code) => 4 + ((32 - code.leading_zeros() as usize).div_ceil(4)).max(1),
        }
    }

    fn push(self, out: &mut String) {
        match self {
            Self::Char(character) => out.push(character),
            Self::Short(text) => out.push_str(text),
            Self::Code(code) => {
                // Writing to a `String` cannot fail.
                let _ = write!(out, "\\u{{{code:x}}}");
            }
        }
    }
}

/// How much of one value was written and left out.
#[derive(Debug, Default)]
struct Value {
    /// Bytes of the value written so far.
    taken: usize,
    /// Bytes of the value left out because it reached [`VALUE_CAP`].
    dropped: usize,
}

/// A log line being written: escaped, and never longer than [`LINE_CAP`].
///
/// A combining mark is shown only after a character of the same piece of text shown as itself,
/// and at most [`MAX_STACKED_MARKS`] in a row; anywhere else (first in a value or a name, after
/// the line's own quotes, `=` or separators, after an escape) it would attach to something
/// that is not its text, so it is escaped.
#[derive(Debug, Default)]
pub(crate) struct Line {
    text: String,
    /// Bytes left out because the line was full; once non-zero, everything is left out.
    dropped: usize,
    /// Whether a quoted value is open: the line was cut inside it, or it is being written.
    quote_open: bool,
    /// `Some(n)` when the last thing written is a character of outside text shown as itself
    /// followed by `n` combining marks; `None` when it is the line's own syntax, an escape or
    /// nothing, which a combining mark must not attach to.
    marks: Option<usize>,
}

impl Line {
    /// The bytes still free for text, keeping room for the end of the line.
    fn room(&self) -> usize {
        LINE_CAP
            .saturating_sub(LINE_END_ROOM)
            .saturating_sub(self.text.len())
    }

    /// Writes `text` escaped, counted against `value`'s cap when it is part of a value.
    fn push(&mut self, text: &str, mut value: Option<&mut Value>) {
        for character in text.chars() {
            let bytes = character.len_utf8();
            if self.dropped > 0 {
                self.dropped += bytes;
                continue;
            }
            if let Some(value) = value.as_deref_mut()
                && (value.dropped > 0 || value.taken + bytes > VALUE_CAP)
            {
                value.dropped += bytes;
                continue;
            }
            let piece = self.piece(character);
            if piece.len() > self.room() {
                self.dropped += bytes;
                continue;
            }
            piece.push(&mut self.text);
            self.track(piece);
            if let Some(value) = value.as_deref_mut() {
                value.taken += bytes;
            }
        }
    }

    /// How `character` of outside text is written here: as [`Piece::of`] says, and a combining
    /// mark escaped unless it follows a character of the text shown as itself, with fewer than
    /// [`MAX_STACKED_MARKS`] marks on it already.
    fn piece(&self, character: char) -> Piece {
        let piece = Piece::of(character);
        if piece == Piece::Char(character)
            && is_combining_mark(character)
            && !matches!(self.marks, Some(stacked) if stacked < MAX_STACKED_MARKS)
        {
            return Piece::Code(u32::from(character));
        }
        piece
    }

    /// Notes what a combining mark written next would attach to.
    fn track(&mut self, piece: Piece) {
        self.marks = match piece {
            Piece::Char(character) if is_combining_mark(character) => {
                self.marks.map(|stacked| stacked + 1)
            }
            Piece::Char(_) => Some(0),
            Piece::Short(_) | Piece::Code(_) => None,
        };
    }

    /// Writes text that is not a value (a target, a span or field name), escaped.
    fn text(&mut self, text: &str) {
        self.push(text, None);
    }

    /// Writes the line's own syntax (separators, quotes, the level, the time), which is never
    /// outside text and is written as it is.
    fn syntax(&mut self, syntax: &str) {
        if self.dropped > 0 || syntax.len() > self.room() {
            self.dropped += syntax.len();
        } else {
            self.text.push_str(syntax);
            self.marks = None;
        }
    }

    /// Writes span fields a [`Line`] wrote before, cutting them only between escapes, and
    /// escaping anything that is neither an escape nor the fields' own quotes.
    fn push_escaped(&mut self, text: &str) {
        // Where the last whole field ends: a cut outside a value goes back to it, so the line
        // never ends with a name and no value.
        let mut boundary = self.text.len();
        let mut rest = text;
        while let Some(first) = rest.chars().next() {
            // An escape a `Line` writes, or the fields' own quote, is copied as it is; anything
            // else, a `\` that starts no such escape included, is a character like any other.
            let raw = escape_length(rest).or((first == '"').then_some(1));
            let (unit, tail) = rest.split_at(raw.unwrap_or(first.len_utf8()));
            rest = tail;
            if self.dropped == 0 && !self.quote_open && boundary < self.text.len() {
                let fits = if raw.is_some() {
                    unit.len()
                } else {
                    self.piece(first).len()
                };
                if fits > self.room() {
                    self.dropped += self.text.len() - boundary;
                    self.text.truncate(boundary);
                }
            }
            if raw.is_some() {
                if self.dropped > 0 || unit.len() > self.room() {
                    self.dropped += unit.len();
                } else {
                    self.text.push_str(unit);
                    self.marks = None;
                    // Inside stored fields a bare quote is always one of theirs.
                    if unit == "\"" {
                        self.quote_open = !self.quote_open;
                        if !self.quote_open {
                            boundary = self.text.len();
                        }
                    }
                }
            } else {
                let piece = self.piece(first);
                if self.dropped > 0 || piece.len() > self.room() {
                    self.dropped += unit.len();
                } else {
                    piece.push(&mut self.text);
                    self.track(piece);
                }
            }
        }
    }

    /// Opens a quoted value.
    fn open_quote(&mut self) {
        if self.dropped == 0 && self.room() >= 1 {
            self.text.push('"');
            self.quote_open = true;
            self.marks = None;
        } else {
            self.dropped += 1;
        }
    }

    /// Closes a quoted value. While the line is not cut the quote always fits, as
    /// [`LINE_END_ROOM`] keeps a byte for it; once it is cut, [`Line::into_text`] closes the
    /// value after the marker.
    fn close_quote(&mut self) {
        if self.dropped == 0 && self.quote_open {
            self.text.push('"');
            self.quote_open = false;
            self.marks = None;
        }
    }

    /// Starts a field, ` name="` (without the space for the first), whole or not at all: a line
    /// cut between a field's name and its value would end with a name and no value.
    fn field_start(&mut self, separator: bool, name: &str) {
        let mut escaped_name = Line::default();
        escaped_name.text(name);
        let mut start = String::with_capacity(name.len() + 3);
        if separator {
            start.push(' ');
        }
        start.push_str(&escaped_name.text);
        start.push_str("=\"");
        if self.dropped == 0 && start.len() <= self.room() {
            self.text.push_str(&start);
            self.quote_open = true;
            self.marks = None;
        } else {
            self.dropped += start.len();
        }
    }

    /// Ends a value: marks it when it was cut at [`VALUE_CAP`], inside its quotes when `quoted`,
    /// else (the message) after a space, the way a line cut outside a value is marked.
    fn end_value(&mut self, quoted: bool, value: &Value) {
        if value.dropped == 0 {
            return;
        }
        let marker = if quoted {
            marker(value.dropped)
        } else {
            format!(" {}", marker(value.dropped))
        };
        if self.dropped == 0 && marker.len() <= self.room() {
            self.text.push_str(&marker);
            self.marks = None;
        } else {
            self.dropped += value.dropped;
        }
    }

    /// The text without a newline, marked when the line was cut: inside the value it was cut in,
    /// before its closing quote, or else after a space, so whatever came before stays whole.
    fn into_text(mut self) -> String {
        if self.dropped > 0 {
            if self.quote_open {
                self.text.push_str(&marker(self.dropped));
                self.text.push('"');
            } else {
                self.text.push(' ');
                self.text.push_str(&marker(self.dropped));
            }
        }
        self.text
    }

    /// The finished line, newline included.
    pub(crate) fn finish(self) -> String {
        let mut text = self.into_text();
        text.push('\n');
        text
    }
}

/// Writes formatted text into a [`Line`] as part of one value.
struct ValueWriter<'a> {
    line: &'a mut Line,
    value: &'a mut Value,
}

impl fmt::Write for ValueWriter<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        self.line.push(text, Some(self.value));
        Ok(())
    }
}

/// Formats fields as `name="value"`, the message first without its name or quotes; every
/// value escaped and capped.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct EscapingFields;

impl<'writer> FormatFields<'writer> for EscapingFields {
    fn format_fields<R: RecordFields>(
        &self,
        mut writer: Writer<'writer>,
        fields: R,
    ) -> fmt::Result {
        let mut line = Line::default();
        fields.record(&mut FieldVisitor::new(&mut line));
        writer.write_str(&line.into_text())
    }
}

/// Writes each field it visits into a [`Line`].
pub(crate) struct FieldVisitor<'a> {
    line: &'a mut Line,
    first: bool,
}

impl<'a> FieldVisitor<'a> {
    pub(crate) fn new(line: &'a mut Line) -> Self {
        Self { line, first: true }
    }

    /// Writes a field: the message bare, any other as `name="value"`.
    fn field(&mut self, field: &Field, value: fmt::Arguments<'_>) {
        let separator = !self.first;
        self.first = false;
        let name = field.name();
        if name == "message" {
            if separator {
                self.line.syntax(" ");
            }
            self.value(false, value);
        } else {
            self.line
                .field_start(separator, name.strip_prefix("r#").unwrap_or(name));
            self.contents(true, value);
        }
    }

    /// Writes a value, inside quotes when `quoted`.
    fn value(&mut self, quoted: bool, value: fmt::Arguments<'_>) {
        if quoted {
            self.line.open_quote();
        }
        self.contents(quoted, value);
    }

    /// Writes a value's text and, when `quoted`, its closing quote; a cut value's marker goes
    /// before the closing quote.
    fn contents(&mut self, quoted: bool, value: fmt::Arguments<'_>) {
        let mut state = Value::default();
        let mut writer = ValueWriter {
            line: self.line,
            value: &mut state,
        };
        // A `Display` or `Debug` implementation that fails leaves what it wrote so far.
        let _ = writer.write_fmt(value);
        self.line.end_value(quoted, &state);
        if quoted {
            self.line.close_quote();
        }
    }
}

impl Visit for FieldVisitor<'_> {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.field(field, format_args!("{value}"));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.field(field, format_args!("{}", crate::chain(value)));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.field(field, format_args!("{value:?}"));
    }
}

/// The syslog priority of a level, for the journal's `<N>` line prefix (sd-daemon(3)).
pub(crate) fn priority(level: Level) -> u8 {
    match level {
        Level::ERROR => 3,
        Level::WARN => 4,
        Level::INFO => 6,
        Level::DEBUG | Level::TRACE => 7,
    }
}

/// The event line: `[<priority>][timestamp ]LEVEL [span{fields}: …]target: message fields`.
///
/// It works with [`EscapingFields`] only, so span fields are known to be escaped once already.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EventFormat {
    /// Prefix each line with its syslog priority, for the journal.
    pub(crate) priorities: bool,
    /// Start each line with the time; the journal keeps its own.
    pub(crate) timestamps: bool,
}

impl<S> FormatEvent<S, EscapingFields> for EventFormat
where
    S: Subscriber + for<'span> LookupSpan<'span>,
{
    fn format_event(
        &self,
        context: &FmtContext<'_, S, EscapingFields>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let metadata = event.metadata();
        let mut line = Line::default();
        if self.priorities {
            line.syntax(&format!("<{}>", priority(*metadata.level())));
        }
        if self.timestamps {
            let mut time = String::new();
            SystemTime.format_time(&mut Writer::new(&mut time))?;
            line.syntax(&time);
            line.syntax(" ");
        }
        line.syntax(&format!("{:>5} ", metadata.level()));
        if let Some(scope) = context.event_scope() {
            for span in scope.from_root() {
                line.text(span.name());
                let extensions = span.extensions();
                if let Some(fields) = extensions.get::<FormattedFields<EscapingFields>>()
                    && !fields.is_empty()
                {
                    line.syntax("{");
                    line.push_escaped(fields.as_str());
                    line.syntax("}");
                }
                line.syntax(": ");
            }
        }
        line.text(metadata.target());
        line.syntax(": ");
        event.record(&mut FieldVisitor::new(&mut line));
        writer.write_str(&line.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn escaped(text: &str) -> String {
        escape(text)
    }

    fn quoted_value(text: &str) -> String {
        let mut line = Line::default();
        let mut state = Value::default();
        line.push(text, Some(&mut state));
        line.end_value(true, &state);
        line.into_text()
    }

    /// Characters that must not reach a line raw, from every part of the set.
    const NAMED: &[char] = &[
        // C0, DEL, C1.
        '\u{0}',
        '\u{7}',
        '\u{1b}',
        '\u{1f}',
        '\u{7f}',
        '\u{80}',
        '\u{85}',
        '\u{9f}',
        // Soft hyphen, combining grapheme joiner, Arabic number sign and letter mark.
        '\u{ad}',
        '\u{34f}',
        '\u{600}',
        '\u{61c}',
        '\u{6dd}',
        '\u{70f}',
        // Hangul fillers, Khmer vowels, Mongolian variation selectors and vowel separator.
        '\u{115f}',
        '\u{1160}',
        '\u{17b4}',
        '\u{17b5}',
        '\u{180b}',
        '\u{180e}',
        '\u{180f}',
        // Zero-width space, joiners, direction marks, embeddings, overrides.
        '\u{200b}',
        '\u{200c}',
        '\u{200d}',
        '\u{200e}',
        '\u{200f}',
        '\u{202a}',
        '\u{202b}',
        '\u{202c}',
        '\u{202d}',
        '\u{202e}',
        // Line and paragraph separators.
        '\u{2028}',
        '\u{2029}',
        // Word joiner, invisible operators, isolates, deprecated format characters.
        '\u{2060}',
        '\u{2061}',
        '\u{2064}',
        '\u{2065}',
        '\u{2066}',
        '\u{2067}',
        '\u{2068}',
        '\u{2069}',
        '\u{206a}',
        '\u{206f}',
        // Hangul filler, variation selectors, byte order mark, halfwidth filler.
        '\u{3164}',
        '\u{fe00}',
        '\u{fe0f}',
        '\u{feff}',
        '\u{ffa0}',
        // Unassigned default ignorables and interlinear annotations.
        '\u{fff0}',
        '\u{fff8}',
        '\u{fff9}',
        '\u{fffa}',
        '\u{fffb}',
        // Kaithi number signs, Egyptian hieroglyph format controls, shorthand format controls.
        '\u{110bd}',
        '\u{110cd}',
        '\u{13430}',
        '\u{1343f}',
        '\u{1bca0}',
        '\u{1bca3}',
        // Musical symbol format characters, tags, variation selectors supplement.
        '\u{1d173}',
        '\u{1d17a}',
        '\u{e0000}',
        '\u{e0001}',
        '\u{e0020}',
        '\u{e007f}',
        '\u{e0100}',
        '\u{e01ef}',
        '\u{e0fff}',
    ];

    #[test]
    fn every_named_character_is_escaped() {
        for &character in NAMED {
            assert!(must_escape(character), "{character:?}");
            let out = escaped(&format!("a{character}b"));
            let expected = match character {
                '\n' | '\r' | '\t' => unreachable!("not in the list"),
                other => format!("a\\u{{{:x}}}b", u32::from(other)),
            };
            assert_eq!(out, expected);
            assert_eq!(Piece::of(character).len(), out.len() - 2, "{character:?}");
        }
        assert_eq!(escaped("a\nb\rc\td"), "a\\nb\\rc\\td");
    }

    #[test]
    fn visible_neighbours_of_the_set_are_left_alone() {
        for character in [
            ' ',
            '~',
            '\u{a0}',
            '\u{ac}',
            '\u{ae}',
            '\u{34e}',
            '\u{350}',
            '\u{200a}',
            '\u{2010}',
            '\u{2027}',
            '\u{202f}',
            '\u{205f}',
            '\u{2070}',
            '\u{3163}',
            '\u{3165}',
            '\u{fdff}',
            '\u{fe10}',
            '\u{fffc}',
            '\u{fffd}',
            '\u{1d172}',
            '\u{1d17b}',
            '\u{e1000}',
        ] {
            assert!(!must_escape(character), "{character:?}");
        }
    }

    #[test]
    fn the_tables_are_sorted_disjoint_and_merged() {
        for (table, at_least) in [
            (INVISIBLE, 20),
            (ENCLOSING_MARKS, 5),
            (COMBINING_MARKS, 300),
        ] {
            assert!(table.len() >= at_least, "{}", table.len());
            for &(start, end) in table {
                assert!(start <= end, "{start:x}..{end:x}");
                assert!(char::from_u32(start).is_some() && char::from_u32(end).is_some());
            }
            for pair in table.windows(2) {
                assert!(pair[0].1 + 1 < pair[1].0, "{pair:x?}");
            }
        }
        assert!(crate::unicode_tables::UNICODE_VERSION.starts_with("18."));
    }

    #[test]
    fn the_tables_hold_every_code_point_of_their_unicode_classes() {
        use icu_properties::{
            CodePointMapData, CodePointSetData,
            props::{DefaultIgnorableCodePoint, GeneralCategory},
        };
        let ignorable = CodePointSetData::new::<DefaultIgnorableCodePoint>();
        let category = CodePointMapData::<GeneralCategory>::new();
        let (mut invisible, mut enclosing, mut combining) = (0, 0, 0);
        for code in 0..=0x10_ffff_u32 {
            let Some(character) = char::from_u32(code) else {
                continue;
            };
            let class = category.get(character);
            if ignorable.contains(character) || class == GeneralCategory::Format {
                assert!(must_escape(character), "U+{code:04X} is not escaped");
                invisible += 1;
            }
            if class == GeneralCategory::EnclosingMark {
                assert!(must_escape(character), "U+{code:04X} is not escaped");
                enclosing += 1;
            }
            if matches!(
                class,
                GeneralCategory::NonspacingMark | GeneralCategory::SpacingMark
            ) {
                assert!(is_combining_mark(character), "U+{code:04X} is not a mark");
                combining += 1;
            }
        }
        // Over four thousand invisible code points (the tag and variation selector blocks),
        // a handful of enclosing marks, some two thousand combining ones.
        assert!(invisible > 4000, "{invisible}");
        assert!(enclosing >= 13, "{enclosing}");
        assert!(combining > 2000, "{combining}");
    }

    #[test]
    fn enclosing_marks_are_always_escaped() {
        for character in [
            '\u{488}', '\u{489}', '\u{1abe}', '\u{20dd}', '\u{20e4}', '\u{a670}', '\u{a672}',
        ] {
            assert_eq!(
                escaped(&format!("a{character}")),
                format!("a\\u{{{:x}}}", u32::from(character))
            );
        }
    }

    #[test]
    fn combining_marks_show_on_their_own_text_only() {
        // On a letter of the same text: shown, so accented and Indic text stays readable.
        assert_eq!(escaped("e\u{301}"), "e\u{301}");
        assert_eq!(escaped("क\u{94d}\u{937}"), "क\u{94d}\u{937}");
        // First in a piece of text: it would attach to the line's own `"`, `=` or separator.
        assert_eq!(escaped("\u{301}e"), r"\u{301}e");
        assert_eq!(quoted_value("\u{903}x"), r"\u{903}x");
        let mut line = Line::default();
        line.syntax("k=");
        FieldVisitor::new(&mut line).value(true, format_args!("\u{301}a\u{301}"));
        assert_eq!(line.into_text(), "k=\"\\u{301}a\u{301}\"");
        // After an escape: it would attach to the escape's `}` or `"`.
        assert_eq!(escaped("\u{202e}\u{301}"), r"\u{202e}\u{301}");
        assert_eq!(escaped("\"\u{301}"), r#"\"\u{301}"#);
        // Stacked: three show, the rest are escaped.
        assert_eq!(
            escaped("a\u{301}\u{302}\u{303}\u{304}\u{305}b\u{306}"),
            "a\u{301}\u{302}\u{303}\\u{304}\\u{305}b\u{306}"
        );
    }

    #[test]
    fn stored_span_fields_keep_the_mark_rules() {
        let mut line = Line::default();
        line.syntax("{");
        line.push_escaped("k=\"\u{301}e\u{301}\u{302}\u{303}\u{304}\"");
        assert_eq!(
            line.into_text(),
            "{k=\"\\u{301}e\u{301}\u{302}\u{303}\\u{304}\""
        );
    }

    #[test]
    fn backslashes_are_doubled_so_no_escape_can_be_forged() {
        assert_eq!(escaped(r"C:\new\u{202e}"), r"C:\\new\\u{202e}");
        assert_eq!(escaped("a\\\nb"), "a\\\\\\nb");
    }

    #[test]
    fn quotes_are_escaped_everywhere() {
        assert_eq!(escaped(r#"say "hi""#), r#"say \"hi\""#);
        assert_eq!(quoted_value(r#"x" other="y"#), r#"x\" other=\"y"#);
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        let text = "Résumé – 東京 \u{1f600} 'single' ü";
        assert_eq!(escaped(text), text);
    }

    #[test]
    fn a_value_keeps_its_first_bytes_and_says_how_many_were_cut() {
        let text = "é".repeat(VALUE_CAP); // two bytes each
        let out = quoted_value(&text);
        let shown = "é".repeat(VALUE_CAP / 2);
        assert_eq!(out, format!("{shown}…[truncated {VALUE_CAP} bytes]"));
        assert_eq!(quoted_value(&"a".repeat(VALUE_CAP)), "a".repeat(VALUE_CAP));
    }

    #[test]
    fn a_value_is_cut_between_characters() {
        // Three bytes short of the cap, then a four-byte character that does not fit.
        let text = format!("{}\u{1f600}", "a".repeat(VALUE_CAP - 3));
        let out = quoted_value(&text);
        assert_eq!(
            out,
            format!("{}…[truncated 4 bytes]", "a".repeat(VALUE_CAP - 3))
        );
    }

    #[test]
    fn a_cut_value_is_marked_inside_its_quotes() {
        let mut line = Line::default();
        let mut visitor = FieldVisitor::new(&mut line);
        let long = "a".repeat(VALUE_CAP + 10);
        visitor.value(true, format_args!("{long}"));
        line.syntax(" next=");
        let mut visitor = FieldVisitor::new(&mut line);
        visitor.value(true, format_args!("b"));
        let out = line.into_text();
        let shown = "a".repeat(VALUE_CAP);
        assert_eq!(out, format!("\"{shown}…[truncated 10 bytes]\" next=\"b\""));
    }

    #[test]
    fn a_line_cut_inside_a_value_still_closes_it() {
        let mut line = Line::default();
        line.text(&"x".repeat(LINE_CAP - LINE_END_ROOM - 4));
        let mut visitor = FieldVisitor::new(&mut line);
        visitor.value(true, format_args!("abcdef"));
        let out = line.finish();
        assert!(out.ends_with("x\"abc…[truncated 3 bytes]\"\n"), "{out}");
        assert!(out.len() <= LINE_CAP, "{}", out.len());
    }

    /// A line `room` bytes short of full, as `FieldVisitor` sees it.
    fn nearly_full_line(room: usize) -> Line {
        let mut line = Line::default();
        line.syntax(&"x".repeat(LINE_CAP - LINE_END_ROOM - room));
        line
    }

    #[test]
    fn a_line_cut_between_a_name_and_its_value_drops_the_whole_field() {
        // The case a property test found: room for ` d=` but not for its opening quote, so the
        // line ended `d=…[truncated N bytes]`, which is no field.
        let mut line = nearly_full_line(3);
        line.field_start(true, "d");
        FieldVisitor::new(&mut line).contents(true, format_args!("value"));
        let out = line.finish();
        assert!(
            out.ends_with("xxx …[truncated 9 bytes]\n"),
            "{}",
            &out[out.len() - 40..]
        );
        assert!(out.len() <= LINE_CAP);
    }

    #[test]
    fn a_line_cut_between_fields_marks_after_a_space() {
        let mut line = nearly_full_line(7);
        line.field_start(false, "c");
        FieldVisitor::new(&mut line).contents(true, format_args!("ab"));
        line.field_start(true, "d");
        FieldVisitor::new(&mut line).contents(true, format_args!("value"));
        let out = line.finish();
        // ` d="` and `value` are left out: 9 bytes.
        assert!(
            out.ends_with("xc=\"ab\" …[truncated 9 bytes]\n"),
            "{}",
            &out[out.len() - 40..]
        );
        assert!(out.len() <= LINE_CAP);
    }

    #[test]
    fn a_line_cut_inside_stored_span_fields_closes_the_open_value() {
        let mut line = nearly_full_line(8);
        line.push_escaped("k=\"abcdefgh\"");
        let out = line.into_text();
        assert!(
            out.ends_with("k=\"abcde…[truncated 4 bytes]\""),
            "{}",
            &out[out.len() - 40..]
        );
    }

    #[test]
    fn a_line_cut_between_stored_span_fields_drops_the_cut_field_whole() {
        // Room for ` k=` of the second field but not for its quote; ` k="v"` is left out.
        let mut line = nearly_full_line(8);
        line.push_escaped("a=\"b\" k=\"v\"");
        let out = line.into_text();
        assert!(
            out.ends_with("xa=\"b\" …[truncated 6 bytes]"),
            "{}",
            &out[out.len() - 40..]
        );
    }

    #[test]
    fn stored_span_fields_keep_only_real_escapes() {
        // A `\` before a raw control, a stray `\u{` and a trailing `\` start no escape: each `\`
        // is doubled and what follows is escaped like any other character.
        let mut line = Line::default();
        line.push_escaped("k=\"a\\\u{1}b\\u{zz}\\\u{1b}\" e=\"\\n\\u{202e}\\\\\\\"\" t=\"x\\");
        assert_eq!(
            line.into_text(),
            r#"k="a\\\u{1}b\\u{zz}\\\u{1b}" e="\n\u{202e}\\\"" t="x\\"#
        );
    }

    #[test]
    fn escape_lengths_are_only_those_a_line_writes() {
        assert_eq!(escape_length(r"\n"), Some(2));
        assert_eq!(escape_length(r#"\""#), Some(2));
        assert_eq!(escape_length(r"\\x"), Some(2));
        assert_eq!(escape_length(r"\u{10ffff}"), Some(10));
        assert_eq!(escape_length(r"\u{1}"), Some(5));
        assert_eq!(escape_length(r"\u{}"), None);
        assert_eq!(escape_length(r"\u{1234567}"), None);
        assert_eq!(escape_length(r"\u{12"), None);
        assert_eq!(escape_length("\\\u{1}"), None);
        assert_eq!(escape_length(r"\"), None);
        assert_eq!(escape_length("a"), None);
    }

    #[test]
    fn a_combining_mark_after_an_escape_in_a_value_is_escaped() {
        // The input the property test showed first: `\n` then a combining mark, in a value.
        let mut line = Line::default();
        line.field_start(false, "a");
        FieldVisitor::new(&mut line).contents(true, format_args!("\n\u{301} k=\"v\""));
        assert_eq!(line.into_text(), r#"a="\n\u{301} k=\"v\"""#);
    }

    #[test]
    fn the_message_marker_follows_its_text() {
        let mut line = Line::default();
        let mut visitor = FieldVisitor::new(&mut line);
        let long = "m".repeat(VALUE_CAP + 1);
        visitor.value(false, format_args!("{long}"));
        assert_eq!(
            line.into_text(),
            format!("{} …[truncated 1 bytes]", "m".repeat(VALUE_CAP))
        );
    }

    #[test]
    fn a_message_cut_by_its_cap_or_by_the_line_is_marked_alike() {
        let mut by_value = Line::default();
        FieldVisitor::new(&mut by_value)
            .value(false, format_args!("{}", "m".repeat(VALUE_CAP + 5)));
        let by_value = by_value.into_text();

        let mut by_line = nearly_full_line(4);
        FieldVisitor::new(&mut by_line).value(false, format_args!("mmmmmmmmm"));
        let by_line = by_line.into_text();

        assert!(
            by_value.ends_with("mmmm …[truncated 5 bytes]"),
            "{}",
            &by_value[by_value.len() - 40..]
        );
        assert!(
            by_line.ends_with("mmmm …[truncated 5 bytes]"),
            "{}",
            &by_line[by_line.len() - 40..]
        );
    }

    #[test]
    fn a_full_line_is_cut_once_and_marked_at_its_end() {
        let mut line = Line::default();
        let mut visitor = FieldVisitor::new(&mut line);
        let field_text = "x".repeat(VALUE_CAP);
        for _ in 0..8 {
            visitor.value(true, format_args!("{field_text}"));
        }
        let out = line.finish();
        assert!(out.len() <= LINE_CAP, "{}", out.len());
        // Cut inside a value: the marker, then the quote that closes it.
        assert!(out.ends_with(" bytes]\"\n"), "{}", &out[out.len() - 60..]);
        assert_eq!(out.matches("…[truncated").count(), 1);
        assert_eq!(out.matches('\n').count(), 1);
    }

    #[test]
    fn stored_span_fields_are_cut_only_between_escapes() {
        // Stored fields are `name="value"` lists; room for `k="bc` and part of `\u{202e}`.
        let mut line = Line::default();
        line.text(&"a".repeat(LINE_CAP - LINE_END_ROOM - 8));
        line.push_escaped(r#"k="bc\u{202e}d""#);
        let out = line.into_text();
        assert!(out.ends_with("ak=\"bc…[truncated 10 bytes]\""), "{out}");
    }

    #[test]
    fn stored_span_fields_are_escaped_if_anything_slipped_through() {
        let mut line = Line::default();
        line.push_escaped("k=\"a\nb\\nc\\u{202e}\u{202e}\u{e0041}\"");
        assert_eq!(line.into_text(), r#"k="a\nb\nc\u{202e}\u{202e}\u{e0041}""#);
    }

    #[test]
    fn the_priorities_follow_syslog() {
        assert_eq!(priority(Level::ERROR), 3);
        assert_eq!(priority(Level::WARN), 4);
        assert_eq!(priority(Level::INFO), 6);
        assert_eq!(priority(Level::DEBUG), 7);
        assert_eq!(priority(Level::TRACE), 7);
    }

    /// Text made of pieces that stress the escaping and the caps.
    fn hostile_text(max_pieces: usize) -> impl Strategy<Value = String> {
        proptest::collection::vec(
            proptest::sample::select(
                &[
                    "<0>",
                    "\n",
                    "\\",
                    "\"",
                    "=",
                    "\u{202e}",
                    "\u{200b}",
                    "\u{ad}",
                    "\u{feff}",
                    "\u{e0041}",
                    "\u{fe0f}",
                    "\u{301}",
                    "\u{94d}",
                    "\u{903}",
                    "\u{20dd}",
                    "\u{a670}",
                    "é",
                    "a",
                ][..],
            ),
            0..max_pieces,
        )
        .prop_map(|pieces| pieces.concat())
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn escaped_text_holds_no_character_that_must_be_escaped(text in any::<String>()) {
            let out = escaped(&text);
            prop_assert!(!out.chars().any(must_escape));
            prop_assert!(!out.replace("\\\\", "").replace("\\\"", "").contains('"'));
            prop_assert!(marks_are_attached(&out), "{:?}", out);
            if !text.chars().any(|character| {
                must_escape(character)
                    || is_combining_mark(character)
                    || character == '\\'
                    || character == '"'
            }) {
                prop_assert_eq!(out, text);
            }
        }

        #[test]
        fn escaping_can_be_undone(text in any::<String>()) {
            let out = escaped(&text);
            prop_assert_eq!(unescape(&out), text);
        }

        #[test]
        fn hostile_pieces_are_escaped_and_can_be_undone(text in hostile_text(200)) {
            let out = escaped(&text);
            prop_assert!(!out.chars().any(must_escape));
            prop_assert!(marks_are_attached(&out), "{:?}", out);
            prop_assert_eq!(unescape(&out), text);
        }

        #[test]
        fn a_line_never_exceeds_its_cap(
            values in proptest::collection::vec(hostile_text(3000), 0..12),
        ) {
            let mut line = Line::default();
            let mut visitor = FieldVisitor::new(&mut line);
            for (index, value) in values.iter().enumerate() {
                visitor.value(index % 2 == 0, format_args!("{value}"));
            }
            let out = line.finish();
            prop_assert!(out.len() <= LINE_CAP);
            prop_assert_eq!(out.matches('\n').count(), 1);
            prop_assert!(!out[..out.len() - 1].chars().any(must_escape));
            prop_assert!(marks_are_attached(&out), "{:?}", out);
        }
    }

    /// Whether every combining mark shown as itself in `out` (escaped text or a whole line)
    /// follows a character shown as itself that is not a quote of the line's own, with at most
    /// [`MAX_STACKED_MARKS`] in a row.
    fn marks_are_attached(out: &str) -> bool {
        // `Some(n)`: after a character shown as itself and `n` marks; `None`: at the start,
        // after an escape or after an unescaped quote, which only the line writes.
        let mut marks: Option<usize> = None;
        let mut characters = out.chars();
        while let Some(character) = characters.next() {
            if character == '\\' {
                match characters.next() {
                    Some('u') => {
                        for character in characters.by_ref() {
                            if character == '}' {
                                break;
                            }
                        }
                    }
                    Some(_) => {}
                    None => return false,
                }
                marks = None;
            } else if character == '"' {
                marks = None;
            } else if is_combining_mark(character) {
                match marks {
                    Some(stacked) if stacked < MAX_STACKED_MARKS => marks = Some(stacked + 1),
                    _ => return false,
                }
            } else {
                marks = Some(0);
            }
        }
        true
    }

    /// Undoes [`Line::text`], to show the escaping loses nothing.
    fn unescape(text: &str) -> String {
        let mut out = String::new();
        let mut characters = text.chars();
        while let Some(character) = characters.next() {
            if character != '\\' {
                out.push(character);
                continue;
            }
            match characters.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('u') => {
                    let code: String = characters
                        .by_ref()
                        .skip(1)
                        .take_while(|&character| character != '}')
                        .collect();
                    out.push(char::from_u32(u32::from_str_radix(&code, 16).unwrap()).unwrap());
                }
                other => panic!("unknown escape {other:?}"),
            }
        }
        out
    }
}
