//! The two things an item is known by: the account key in its attributes (for my-drive) and its
//! label (for people, in Seahorse, KWalletManager or KeePassXC).

use std::fmt;

/// The longest account key accepted, in bytes.
pub const ACCOUNT_KEY_MAX: usize = 128;

/// The longest name placed in a label, in characters, before it is cut with "…".
pub const LABEL_NAME_MAX: usize = 200;

/// The key that ties a stored token to one of the daemon's accounts: the account's id in the
/// daemon's state, stored in the item's `account` attribute.
///
/// It is 1 to [`ACCOUNT_KEY_MAX`] bytes of ASCII letters, digits, `.`, `_`, `:` and `-`, so it
/// reads the same in every Secret Service, file format and log line. It is not secret.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountKey(String);

/// An account key that does not have the shape [`AccountKey`] requires.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("an account key is 1 to {ACCOUNT_KEY_MAX} ASCII letters, digits, '.', '_', ':' or '-'")]
pub struct InvalidAccountKey;

impl AccountKey {
    /// Checks `key` and wraps it.
    ///
    /// # Errors
    ///
    /// [`InvalidAccountKey`] when it is empty, too long or holds another character.
    pub fn new(key: impl Into<String>) -> Result<Self, InvalidAccountKey> {
        let key = key.into();
        let valid = !key.is_empty()
            && key.len() <= ACCOUNT_KEY_MAX
            && key.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')
            });
        if valid {
            Ok(Self(key))
        } else {
            Err(InvalidAccountKey)
        }
    }

    /// The key as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The label of a stored sign-in, as people see it in their password manager:
/// "my-drive: {provider} sign-in for {email}" (`docs/DESIGN.md` §9.4), for example
/// "my-drive: OneDrive sign-in for ada@example.com".
///
/// The provider's name and the e-mail address come from outside (the e-mail from the provider),
/// so control characters, bidirectional controls, invisible format characters and line or
/// paragraph separators are removed from both, runs of white space (line breaks and tabs
/// included) become one space, and each is
/// cut to [`LABEL_NAME_MAX`] characters: a label can never hide or reorder text in a password
/// manager's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemLabel(String);

impl ItemLabel {
    /// The label for the sign-in of `email` at `provider` ("OneDrive").
    #[must_use]
    pub fn sign_in(provider: &str, email: &str) -> Self {
        let provider = clean(provider);
        let email = clean(email);
        let provider = if provider.is_empty() {
            "cloud drive".to_owned()
        } else {
            provider
        };
        let label = if email.is_empty() {
            format!("my-drive: {provider} sign-in")
        } else {
            format!("my-drive: {provider} sign-in for {email}")
        };
        Self(label)
    }

    /// The label as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ItemLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Whether `c` is removed from names placed in a label: controls (C0, C1, DEL), the line and
/// paragraph separators, and format characters that are invisible or reorder text.
fn removed(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{00ad}'
                | '\u{061c}'
                | '\u{180e}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{e0000}'..='\u{e007f}'
        )
}

fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut pending_space = false;
    for c in text.chars() {
        // White space first: a line break or tab between two words becomes a space instead of
        // joining them.
        if c.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if removed(c) {
            continue;
        }
        let needed = usize::from(pending_space) + 1;
        if count + needed > LABEL_NAME_MAX {
            out.push('…');
            return out;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
        count += needed;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn account_keys_have_one_shape() {
        for good in [
            "a",
            "onedrive-1",
            "acc_01.x:y",
            &"k".repeat(ACCOUNT_KEY_MAX),
        ] {
            assert_eq!(AccountKey::new(good).unwrap().as_str(), good);
        }
        for bad in [
            "",
            "with space",
            "slash/",
            "ünï",
            "new\nline",
            &"k".repeat(ACCOUNT_KEY_MAX + 1),
        ] {
            assert_eq!(AccountKey::new(bad), Err(InvalidAccountKey), "{bad:?}");
        }
    }

    #[test]
    fn the_label_follows_the_design() {
        assert_eq!(
            ItemLabel::sign_in("OneDrive", "ada@example.com").as_str(),
            "my-drive: OneDrive sign-in for ada@example.com"
        );
        assert_eq!(
            ItemLabel::sign_in("OneDrive", "").as_str(),
            "my-drive: OneDrive sign-in"
        );
        assert_eq!(
            ItemLabel::sign_in("", "ada@example.com").as_str(),
            "my-drive: cloud drive sign-in for ada@example.com"
        );
    }

    #[test]
    fn names_cannot_hide_or_reorder_text() {
        let label = ItemLabel::sign_in(
            "One\u{202e}Drive",
            "  eve\u{200b}@exa\nmple.com\u{2066}\u{0007}  ",
        );
        assert_eq!(
            label.as_str(),
            "my-drive: OneDrive sign-in for eve@exa mple.com"
        );
    }

    #[test]
    fn long_names_are_cut() {
        let label = ItemLabel::sign_in("OneDrive", &"a".repeat(500));
        let email = label
            .as_str()
            .strip_prefix("my-drive: OneDrive sign-in for ")
            .unwrap();
        assert_eq!(email.chars().count(), LABEL_NAME_MAX + 1);
        assert!(email.ends_with('…'));
    }

    proptest! {
        #[test]
        fn a_label_never_holds_a_removed_character(provider in ".{0,300}", email in ".{0,300}") {
            let label = ItemLabel::sign_in(&provider, &email);
            prop_assert!(label.as_str().starts_with("my-drive: "));
            prop_assert!(!label.as_str().chars().any(removed));
            prop_assert!(!label.as_str().contains("  "));
            prop_assert!(label.as_str().chars().count() <= 2 * (LABEL_NAME_MAX + 1) + 40);
        }

        #[test]
        fn account_keys_are_accepted_exactly_when_they_have_the_shape(key in ".{0,140}") {
            let shaped = !key.is_empty()
                && key.len() <= ACCOUNT_KEY_MAX
                && key.chars().all(|c| c.is_ascii_alphanumeric() || ".:_-".contains(c));
            prop_assert_eq!(AccountKey::new(key).is_ok(), shaped);
        }
    }
}
