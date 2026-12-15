//! PKCE (RFC 7636) and the `state` value, from the operating system's CSPRNG.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::error::Error;
use crate::secret::{PkceVerifier, State};

/// Random bytes behind each value: 32 bytes (256 bits) give 43 characters of base64url, the
/// length RFC 7636 §4.1 recommends for the verifier.
const RANDOM_BYTES: usize = 32;

/// A PKCE pair: the verifier stays here, the challenge goes into the sign-in address.
#[derive(Debug)]
pub(crate) struct Pkce {
    pub(crate) verifier: PkceVerifier,
    pub(crate) challenge: String,
}

impl Pkce {
    /// A fresh verifier and its `S256` challenge.
    pub(crate) fn generate() -> Result<Self, Error> {
        let verifier = PkceVerifier::new(random_token()?);
        let challenge = s256_challenge(verifier.expose_secret());
        Ok(Self {
            verifier,
            challenge,
        })
    }
}

/// A fresh `state` value.
pub(crate) fn new_state() -> Result<State, Error> {
    Ok(State::new(random_token()?))
}

/// `BASE64URL-ENCODE(SHA256(ASCII(verifier)))`, RFC 7636 §4.2.
pub(crate) fn s256_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// 32 bytes from the CSPRNG as unpadded base64url (43 characters of `[A-Za-z0-9_-]`).
fn random_token() -> Result<String, Error> {
    let mut bytes = Zeroizing::new([0u8; RANDOM_BYTES]);
    getrandom::fill(&mut *bytes).map_err(|error| Error::Local {
        context: "the system's random number generator failed",
        source: error.into(),
    })?;
    // Encoded from a slice: `*bytes` would copy the array onto the stack, outside `Zeroizing`.
    Ok(URL_SAFE_NO_PAD.encode(&bytes[..]))
}

/// A uniformly random duration in `[0, max]` (full jitter); `max` itself when the CSPRNG fails,
/// which only makes the wait longer.
pub(crate) fn jitter(max: std::time::Duration) -> std::time::Duration {
    let Ok(random) = getrandom::u64() else {
        return max;
    };
    let nanos = u64::try_from(max.as_nanos()).unwrap_or(u64::MAX);
    if nanos == 0 {
        return max;
    }
    std::time::Duration::from_nanos(random % nanos.saturating_add(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn the_challenge_matches_rfc_7636_appendix_b() {
        assert_eq!(
            s256_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn verifiers_are_long_enough_unreserved_and_fresh() {
        let a = Pkce::generate().unwrap();
        let b = Pkce::generate().unwrap();
        for pkce in [&a, &b] {
            let verifier = pkce.verifier.expose_secret();
            assert_eq!(verifier.len(), 43);
            assert!(
                verifier
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
            );
            assert_eq!(pkce.challenge, s256_challenge(verifier));
        }
        assert_ne!(a.verifier.expose_secret(), b.verifier.expose_secret());
        let s1 = new_state().unwrap();
        let s2 = new_state().unwrap();
        assert_eq!(s1.expose_secret().len(), 43);
        assert_ne!(s1.expose_secret(), s2.expose_secret());
    }

    #[test]
    fn jitter_stays_in_range() {
        for _ in 0..1000 {
            assert!(jitter(Duration::from_millis(10)) <= Duration::from_millis(10));
        }
        assert_eq!(jitter(Duration::ZERO), Duration::ZERO);
    }
}
