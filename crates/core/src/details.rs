//! The text behind **Show details** (DESIGN §5.2, §7.3) before it is shown, kept in the account
//! file or copied into a report by the user.
//!
//! Part of it is text from outside: Microsoft's messages. Microsoft's errors are not known to
//! repeat a token or a code, but nothing promises it, so two things are done to every text:
//!
//! - The secrets the daemon holds at that moment ([`Known`]) are taken out wherever they appear
//!   whole, as they are or percent-encoded. While a sign-in runs these are its `state` and, once
//!   Microsoft gave them, its tokens; for an account's check, the refresh token it was made with,
//!   the newest one Microsoft rotated to, and the access token. The authorisation code and the
//!   PKCE verifier never leave `my_drive_onedrive`, so they cannot be compared here.
//! - Every unbroken run that looks like one is taken out: 64 or more characters a token can be
//!   made of, or 43 or more of the base64url alphabet, the length of our `state` and verifier.
//!   What people need stays: Microsoft's ids are 36 characters.
//!
//! Neither finds a secret that is cut into pieces, nor an unknown one shorter than that (a
//! personal account's authorisation code can be).

use my_drive_ipc::types::is_forbidden_in_name;
use my_drive_secrets::{ExposeSecret as _, SecretString};

/// The most bytes kept. Microsoft's message is at most 2 KiB; with 1,000 accounts the account
/// file stays far below its limit.
const MAX: usize = 4096;

/// What stands in place of what was taken out.
const REMOVED: &str = "[removed]";

/// The secrets known where an error is described. Dropping it wipes them.
#[derive(Debug, Default)]
pub(crate) struct Known(Vec<SecretString>);

impl Known {
    /// Adds `secret`; an empty one is no secret.
    pub(crate) fn add(&mut self, secret: &str) {
        if !secret.is_empty() {
            self.0.push(SecretString::from(secret.to_owned()));
        }
    }

    /// Adds the secrets of `other`.
    pub(crate) fn extend(&mut self, other: Self) {
        self.0.extend(other.0);
    }

    /// `text` with every known secret in it replaced.
    fn redact(&self, mut text: String) -> String {
        let mut forms: Vec<SecretString> = Vec::new();
        for secret in &self.0 {
            let encoded = percent_encoded(secret.expose_secret());
            forms.push(secret.clone());
            forms.push(SecretString::from(encoded));
        }
        // The longest first, so one that holds another is taken out whole.
        forms.sort_by_key(|form| std::cmp::Reverse(form.expose_secret().len()));
        for form in &forms {
            let form = form.expose_secret();
            if text.contains(form) {
                text = text.replace(form, REMOVED);
            }
        }
        text
    }
}

/// `text` as it stands in an address or a form.
fn percent_encoded(text: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// `text` as it may be shown and kept (see the module documentation): without control
/// characters but line breaks, and without those that hide themselves or change the direction of
/// text, which could make it read as something else; without what is `known` or looks like a
/// secret; and at most 4 KiB. Applying it again changes nothing.
pub(crate) fn tidy(text: &str, known: &Known) -> String {
    let printable: String = text
        .chars()
        .filter(|&c| c == '\n' || !is_forbidden_in_name(c))
        .collect();
    let text = without_runs(&known.redact(printable), 64, |c| {
        c.is_ascii_alphanumeric() || "-._~+/=!*$%".contains(c)
    });
    let mut text = without_runs(&text, 43, |c| c.is_ascii_alphanumeric() || "-_".contains(c));
    let mut end = text.len().min(MAX);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

/// `text` with every unbroken run of `length` or more characters that are `part` of a secret
/// replaced.
fn without_runs(text: &str, length: usize, part: impl Fn(char) -> bool) -> String {
    let mut tidy = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(first) = rest.chars().next() {
        let run = rest.find(|c: char| !part(c)).unwrap_or(rest.len());
        let taken = run.max(first.len_utf8());
        // Only ASCII is part of a run: its bytes are its characters.
        tidy.push_str(if run >= length {
            REMOVED
        } else {
            &rest[..taken]
        });
        rest = &rest[taken..];
    }
    tidy
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn known(secrets: &[&str]) -> Known {
        let mut known = Known::default();
        for secret in secrets {
            known.add(secret);
        }
        known
    }

    #[test]
    fn nothing_like_a_token_is_left() {
        let token = "M.C5xx_BAY.0.U.-Cq!xyz*abc$$".repeat(6);
        let code = "0.AXoA".repeat(20);
        // As long as our state and verifier are, on an address whose own run is broken by it.
        let state = "aB3_".repeat(10) + "x-9";
        assert_eq!(state.len(), 43);
        let text = format!(
            "my-drive error: sign_in_again\nCodes: AADSTS700082\nMessage: The token {token} and \
             code={code}, expired for {state}.\u{1b}[31m\r\nTrace ID: 11111111-2222-3333-4444-555555555555\n\
             See https://login.microsoftonline.com/error?code=700082\n"
        );
        assert_eq!(
            tidy(&text, &Known::default()),
            "my-drive error: sign_in_again\nCodes: AADSTS700082\nMessage: The token [removed] and \
             [removed], expired for [removed].[31m\nTrace ID: 11111111-2222-3333-4444-555555555555\n\
             See https://login.microsoftonline.com/error?code=700082\n"
        );
        assert_eq!(tidy(&"é ".repeat(5000), &Known::default()).len(), MAX - 1);
    }

    #[test]
    fn characters_that_hide_or_turn_text_are_taken_out() {
        assert_eq!(
            tidy(
                "a\u{202e}b\u{2066}c\u{200b}d\u{feff}e\u{2028}f\nnext\tline",
                &Known::default()
            ),
            "abcdef\nnextline"
        );
    }

    #[test]
    fn known_secrets_are_taken_out_however_short() {
        let known = known(&["short!1", "short!1-and-longer", ""]);
        assert_eq!(
            tidy(
                "a short!1 b short!1-and-longer c sho\u{200b}rt!1 d short%211 e",
                &known
            ),
            "a [removed] b [removed] c [removed] d [removed] e"
        );
        assert!(!format!("{known:?}").contains("short"));
    }

    proptest! {
        #[test]
        fn tidying_again_changes_nothing(text in "(.|[a-zA-Z0-9._-]{40,70}|\\PC|\n){0,40}") {
            let tidied = tidy(&text, &Known::default());
            prop_assert_eq!(tidy(&tidied, &Known::default()), tidied.clone());
            prop_assert!(!tidied.contains(|c: char| is_forbidden_in_name(c) && c != '\n'));
        }

        #[test]
        fn a_known_secret_is_never_left(
            secret in "[!-~]{4,80}",
            before in "\\PC{0,30}",
            after in "\\PC{0,30}",
        ) {
            prop_assume!(!REMOVED.contains(&secret));
            let tidied = tidy(&format!("{before} {secret} {after}"), &known(&[&secret]));
            prop_assert!(!tidied.contains(&secret), "{}", tidied);
        }
    }
}
