//! Types that hold secrets: zeroised when dropped, never printed.
//!
//! Each wraps a [`secrecy::SecretString`], whose memory is overwritten on drop; `Debug` shows
//! only the type's name, so `{:?}` of a token, of a struct holding one or of an error can never
//! print it. The value is reached only through `expose_secret`, which makes every use visible in
//! review (ARCHITECTURE §12).
//!
//! What is zeroised is our own copy. The HTTP client, TLS and the kernel keep buffers of their
//! own that this crate cannot reach; request bodies holding secrets are handed over in buffers
//! that are wiped when the client drops them ([`zeroizing_bytes`]).

use std::fmt;

use bytes::Bytes;
use secrecy::{ExposeSecret, SecretString};
use zeroize::{Zeroize as _, Zeroizing};

macro_rules! secret_type {
    ($(#[$meta:meta])* $vis:vis $name:ident) => {
        $(#[$meta])*
        #[derive(Clone)]
        $vis struct $name(SecretString);

        impl $name {
            /// Wraps a secret value: it is copied into a secret buffer of exactly its size,
            /// and the `String` given (its whole capacity) is overwritten before it is dropped.
            #[must_use]
            #[allow(dead_code, reason = "not every secret type is built from a string")]
            $vis fn new(mut value: String) -> Self {
                Self(take_secret(&mut value))
            }

            /// Wraps a value already held as a secret (deserialised straight into one).
            #[must_use]
            #[allow(dead_code, reason = "not every secret type is deserialised")]
            pub(crate) fn from_secret(value: SecretString) -> Self {
                Self(value)
            }

            /// The secret itself. Never log it, print it or put it in an error.
            #[must_use]
            $vis fn expose_secret(&self) -> &str {
                self.0.expose_secret()
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "([redacted])"))
            }
        }
    };
}

secret_type!(
    /// An OAuth access token for Microsoft Graph: short-lived (about an hour), sent as
    /// `Authorization: Bearer` and never stored.
    pub AccessToken
);

secret_type!(
    /// An OAuth refresh token. It lives only in the Secret Service (ARCHITECTURE §8) and in
    /// memory while in use. Microsoft rotates it: a refresh can return a new one, which the
    /// caller stores in place of the old one ([`Session::new`](crate::Session::new)).
    pub RefreshToken
);

secret_type!(
    /// An authorisation code from the redirect, used once.
    pub(crate) AuthorizationCode
);

secret_type!(
    /// The PKCE code verifier (RFC 7636): only its hash leaves this process before the code is
    /// exchanged.
    pub(crate) PkceVerifier
);

secret_type!(
    /// The OAuth `state` of one sign-in attempt, compared with the redirect's before its code is
    /// used.
    pub(crate) State
);

secret_type!(
    /// The device code of a device code sign-in: whoever holds it can collect the tokens once
    /// the user has signed in.
    pub(crate) DeviceCode
);

/// Copies `value` into a secret of exactly its length and overwrites `value`, its spare
/// capacity included, leaving it empty.
fn take_secret(value: &mut String) -> SecretString {
    let secret = SecretString::from(value.as_str());
    value.zeroize();
    secret
}

impl State {
    /// Compares with `other` in time that depends only on the lengths, not on where the values
    /// first differ.
    pub(crate) fn matches(&self, other: &str) -> bool {
        constant_time_eq(self.expose_secret().as_bytes(), other.as_bytes())
    }
}

/// Byte equality whose running time does not depend on the content.
pub(crate) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let difference = a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y));
    std::hint::black_box(difference) == 0
}

/// A buffer that is overwritten when the last `Bytes` pointing at it is dropped.
struct ZeroizingOwner(Zeroizing<Vec<u8>>);

impl AsRef<[u8]> for ZeroizingOwner {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// `Bytes` over `data`, wiped when the HTTP client drops it (request bodies and the
/// `Authorization` header).
pub(crate) fn zeroizing_bytes(data: Zeroizing<Vec<u8>>) -> Bytes {
    Bytes::from_owner(ZeroizingOwner(data))
}

/// Appends `data` to `buffer` without leaving an unwiped copy behind: when the buffer must grow,
/// the contents move to a new zeroising buffer and the old one is wiped as it is dropped.
pub(crate) fn extend_zeroizing(buffer: &mut Zeroizing<Vec<u8>>, data: &[u8]) {
    let needed = buffer.len().saturating_add(data.len());
    if needed > buffer.capacity() {
        let mut grown = Zeroizing::new(Vec::with_capacity(needed.max(buffer.capacity() * 2)));
        grown.extend_from_slice(buffer);
        *buffer = grown;
    }
    buffer.extend_from_slice(data);
}

/// An `application/x-www-form-urlencoded` body built in a zeroising buffer that never
/// reallocates (its capacity is the longest the encoding can be).
pub(crate) fn form_body(pairs: &[(&str, &str)]) -> Zeroizing<Vec<u8>> {
    // Each byte encodes to at most three ("%XX"), plus `=` and `&` per pair.
    let capacity = pairs
        .iter()
        .map(|(key, value)| 3 * (key.len() + value.len()) + 2)
        .sum();
    let mut text = Zeroizing::new(String::with_capacity(capacity));
    {
        let mut serializer = form_urlencoded::Serializer::new(&mut *text);
        for (key, value) in pairs {
            serializer.append_pair(key, value);
        }
        serializer.finish();
    }
    debug_assert!(text.len() <= capacity);
    Zeroizing::new(std::mem::take(&mut *text).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_shows_the_secret() {
        let token = AccessToken::new("eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.secret".to_owned());
        let refresh = RefreshToken::new("M.C123_secret-refresh".to_owned());
        let shown = format!("{token:?} {refresh:?} {:?}", Some(&refresh));
        assert!(!shown.contains("secret"), "{shown}");
        assert_eq!(format!("{token:?}"), "AccessToken([redacted])");
        assert_eq!(
            token.expose_secret(),
            "eyJ0eXAiOiJKV1QiLCJhbGciOiJub25lIn0.secret"
        );
    }

    #[test]
    fn a_new_secret_wipes_the_string_it_came_from() {
        let mut value = String::with_capacity(64);
        value.push_str("fake-refresh-token");
        let secret = take_secret(&mut value);
        assert_eq!(secret.expose_secret(), "fake-refresh-token");
        assert_eq!(value, "");
        let token = RefreshToken::new("fake-refresh-token".to_owned());
        assert_eq!(token.expose_secret(), "fake-refresh-token");
    }

    #[test]
    fn state_comparison() {
        let state = State::new("abcdef".to_owned());
        assert!(state.matches("abcdef"));
        assert!(!state.matches("abcdeg"));
        assert!(!state.matches("abcde"));
        assert!(!state.matches(""));
        assert!(!state.matches("abcdefg"));
    }

    #[test]
    fn form_bodies_encode_and_fit_their_capacity() {
        let body = form_body(&[("a b", "x&y=z"), ("code", "ü/+"), ("empty", "")]);
        assert_eq!(&body[..], b"a+b=x%26y%3Dz&code=%C3%BC%2F%2B&empty=");
    }

    #[test]
    fn extending_keeps_the_content() {
        let mut buffer = Zeroizing::new(Vec::with_capacity(2));
        extend_zeroizing(&mut buffer, b"ab");
        extend_zeroizing(&mut buffer, b"cdefgh");
        extend_zeroizing(&mut buffer, b"");
        extend_zeroizing(&mut buffer, b"i");
        assert_eq!(&buffer[..], b"abcdefghi");
    }

    #[test]
    fn zeroizing_bytes_hold_the_data() {
        let bytes = zeroizing_bytes(Zeroizing::new(b"secret body".to_vec()));
        assert_eq!(&bytes[..], b"secret body");
    }
}
