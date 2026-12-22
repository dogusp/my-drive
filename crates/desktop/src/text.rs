//! Text the desktop shows for us, in notifications and the tray (`docs/DESIGN.md` §11, §14): names
//! from outside are escaped and isolated, and what is too long ends in "…".

use std::fmt::Write as _;

const FIRST_STRONG_ISOLATE: char = '\u{2068}';
const POP_ISOLATE: char = '\u{2069}';

/// A sentence made of our own words and of names from outside.
///
/// Names keep their right-to-left letters to themselves: each is wrapped in an isolate, and what
/// could close it, or reorder or break the line, is shown as an escape (`\u{202E}`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sentence(Vec<Part>);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Part {
    Words(String),
    Name(String),
}

impl Sentence {
    /// An empty sentence.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds words of ours.
    #[must_use]
    pub fn words(mut self, words: &str) -> Self {
        self.0.push(Part::Words(words.to_owned()));
        self
    }

    /// Adds a name from outside: a file, a folder, an account.
    #[must_use]
    pub fn name(mut self, name: &str) -> Self {
        self.0.push(Part::Name(name.to_owned()));
        self
    }

    /// The sentence in at most `limit` characters, the last one "…" when it was longer. The
    /// isolates, which nobody sees, are not counted and always closed; an escape is kept whole or
    /// left out.
    #[must_use]
    pub fn to_text(&self, limit: usize) -> String {
        let length: usize = self
            .0
            .iter()
            .flat_map(|part| part.characters().chars())
            .map(shown_length)
            .try_fold(0_usize, |sum, length| {
                // Far enough to know that it is too long.
                (sum <= limit).then_some(sum + length)
            })
            .unwrap_or(usize::MAX);
        let mut room = if length > limit {
            limit.saturating_sub(1)
        } else {
            limit
        };
        let mut text = String::new();
        for part in &self.0 {
            let isolated = matches!(part, Part::Name(_));
            if isolated {
                text.push(FIRST_STRONG_ISOLATE);
            }
            let mut cut = false;
            for c in part.characters().chars() {
                let Some(left) = room.checked_sub(shown_length(c)) else {
                    cut = true;
                    break;
                };
                room = left;
                push_shown(&mut text, c);
            }
            if cut && limit > 0 {
                text.push('…');
            }
            if isolated {
                text.push(POP_ISOLATE);
            }
            if cut {
                break;
            }
        }
        text
    }
}

impl From<&str> for Sentence {
    fn from(words: &str) -> Self {
        Self::new().words(words)
    }
}

impl Part {
    fn characters(&self) -> &str {
        match self {
            Self::Words(text) | Self::Name(text) => text,
        }
    }
}

/// Whether `c` is shown as an escape: exactly the characters DESIGN §14 names.
fn is_escaped(c: char) -> bool {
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

/// How many characters show `c`. Every escaped one has four digits: `\u{XXXX}`.
fn shown_length(c: char) -> usize {
    if is_escaped(c) { 8 } else { 1 }
}

fn push_shown(text: &mut String, c: char) {
    if is_escaped(c) {
        // Writing to a `String` cannot fail.
        let _ = write!(text, "\\u{{{:04X}}}", u32::from(c));
    } else {
        text.push(c);
    }
}

/// `text` for something that reads markup: `&`, `<` and `>` as entities.
pub(crate) fn escape_markup(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_name_is_escaped_and_isolated() {
        let sentence = Sentence::new()
            .name("a\u{202E}b\u{2069}\n")
            .words(" changed in two places");
        assert_eq!(
            sentence.to_text(100),
            "\u{2068}a\\u{202E}b\\u{2069}\\u{000A}\u{2069} changed in two places"
        );
    }

    #[test]
    fn a_cut_name_still_closes_its_isolate() {
        let sentence = Sentence::new().name("abcdefgh").words(" and more");
        assert_eq!(sentence.to_text(5), "\u{2068}abcd…\u{2069}");
        assert_eq!(sentence.to_text(17), "\u{2068}abcdefgh\u{2069} and more");
        assert_eq!(sentence.to_text(16), "\u{2068}abcdefgh\u{2069} and mo…");
        // The end of the room falls between two parts.
        assert_eq!(sentence.to_text(9), "\u{2068}abcdefgh\u{2069}…");
        assert_eq!(Sentence::from("abc").to_text(0), "");
    }

    #[test]
    fn markup_is_escaped() {
        assert_eq!(escape_markup("<b>R&D</b>"), "&lt;b&gt;R&amp;D&lt;/b&gt;");
    }

    proptest! {
        #[test]
        fn any_sentence_is_short_closed_and_free_of_controls(
            parts in proptest::collection::vec((any::<bool>(), ".{0,40}|[\u{0}-\u{1F}\u{2028}-\u{202E}\u{2066}-\u{2069}]{0,9}"), 0..6),
            limit in 0_usize..80,
        ) {
            let sentence = parts.iter().fold(Sentence::new(), |sentence, (name, text)| {
                if *name { sentence.name(text) } else { sentence.words(text) }
            });
            let text = sentence.to_text(limit);
            let mut depth = 0_i32;
            let mut shown = 0_usize;
            for c in text.chars() {
                match c {
                    FIRST_STRONG_ISOLATE => depth += 1,
                    POP_ISOLATE => depth -= 1,
                    other => {
                        prop_assert!(!is_escaped(other));
                        shown += 1;
                    }
                }
                prop_assert!((0..=1).contains(&depth));
            }
            prop_assert_eq!(depth, 0);
            prop_assert!(shown <= limit);
        }
    }
}
