//! The activation token a desktop hands out with a click, which lets the window take the focus
//! (xdg-activation on Wayland, the startup id on X11).

use std::fmt;

/// The longest token taken, in bytes; the same limit the window has (ARCHITECTURE §4).
const LONGEST: usize = 512;

/// An activation token: 1 to 512 bytes of printable ASCII. Whoever holds it can take the focus
/// once, so it is never logged.
#[derive(Clone, PartialEq, Eq)]
pub struct ActivationToken(String);

impl ActivationToken {
    /// Checks `token`; `None` for one that is empty, too long or not printable ASCII.
    #[must_use]
    pub fn new(token: &str) -> Option<Self> {
        let printable = token.bytes().all(|byte| (b' '..=b'~').contains(&byte));
        (!token.is_empty() && token.len() <= LONGEST && printable).then(|| Self(token.to_owned()))
    }

    /// The token as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ActivationToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ActivationToken(…)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_short_printable_tokens_are_taken() {
        assert_eq!(
            ActivationToken::new("kwin-7_x").unwrap().as_str(),
            "kwin-7_x"
        );
        assert!(ActivationToken::new(&"a".repeat(512)).is_some());
        for bad in ["", "a\nb", "é", "\u{7f}", &"a".repeat(513)] {
            assert_eq!(ActivationToken::new(bad), None);
        }
        assert!(!format!("{:?}", ActivationToken::new("secret")).contains("secret"));
    }
}
