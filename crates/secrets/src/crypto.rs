//! The transport encryption of a Secret Service session: `dh-ietf1024-sha256-aes128-cbc-pkcs7`
//! from the Secret Service specification ("Transfer of Secrets").
//!
//! - Diffie-Hellman over the 1024-bit MODP group of RFC 2409 §6.2 (Second Oakley Group),
//!   generator 2. Our public key is sent as 128 big-endian bytes.
//! - The shared value, as big-endian bytes left-padded with zeros to the prime's length (128
//!   bytes), is the input of HKDF-SHA256 with no salt and no info; its first 16 bytes of output
//!   are the AES-128 key. Padding is what GNOME Keyring and libsecret do (their `egg-dh` code
//!   pads to the prime's length); a test against GNOME Keyring stores and reads back a secret
//!   in a session whose shared value starts with a zero byte, where an unpadded peer would
//!   derive another key.
//! - Each secret is AES-128-CBC with PKCS #7 padding and a fresh random 16-byte IV, which
//!   travels as the secret's `parameters`.
//!
//! What this module holds is wiped when it is dropped or no longer needed: the private exponent,
//! the shared value (as a number, in Montgomery form and as bytes), the HKDF input, the AES key
//! and every plaintext buffer it fills; HMAC's state inside HKDF is wiped by `hmac`'s `zeroize`
//! feature. Copies the compiler or `crypto-bigint` make in registers and on the stack during an
//! exponentiation are out of its reach. Modular exponentiation is constant time in the exponent
//! (`crypto-bigint`).

use aes::Aes128;
use cbc::cipher::{BlockModeDecrypt, BlockModeEncrypt, KeyIvInit, block_padding::Pkcs7};
use crypto_bigint::{
    Odd, U1024,
    modular::{FixedMontyForm, FixedMontyParams},
};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::{Zeroize, Zeroizing};

/// The algorithm name sent to `OpenSession`.
pub(crate) const ALGORITHM: &str = "dh-ietf1024-sha256-aes128-cbc-pkcs7";

/// The length of a number modulo the prime, in bytes.
pub(crate) const KEY_BYTES: usize = 128;

/// The length of the AES key and of the IV, in bytes.
const AES_BYTES: usize = 16;

/// The prime of the Second Oakley Group (RFC 2409 §6.2): 2^1024 - 2^960 - 1 + 2^64 * (floor(2^894
/// pi) + 129093).
const PRIME_HEX: &str = concat!(
    "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD1",
    "29024E088A67CC74020BBEA63B139B22514A08798E3404DD",
    "EF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245",
    "E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7ED",
    "EE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381",
    "FFFFFFFFFFFFFFFF",
);

/// What went wrong in the session's cryptography. None of these carries secret material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub(crate) enum CryptoError {
    /// The operating system's random number generator failed.
    #[error("the system's random number generator failed")]
    Random,
    /// The service's public key is empty, longer than the prime, or a value that would make
    /// the shared secret guessable (0, 1, p - 1 or anything not below p).
    #[error("the Secret Service sent an invalid public key")]
    BadPublicKey,
    /// The IV the service sent with a secret is not 16 bytes.
    #[error("the Secret Service sent a secret with an invalid IV")]
    BadIv,
    /// The ciphertext is not a whole number of blocks or its padding is wrong: it was not
    /// encrypted with our session key.
    #[error("the Secret Service sent a secret that does not decrypt with the session key")]
    Undecryptable,
    /// A secret could not be encrypted (the cipher refused the buffer; never expected).
    #[error("a secret could not be encrypted")]
    Unencryptable,
}

/// The modulus, checked to be odd when the crate is compiled (a `const` that panics is a build
/// error, never a run-time one).
const MODULUS: Odd<U1024> = Odd::<U1024>::from_be_hex(PRIME_HEX);

/// Montgomery parameters of [`MODULUS`], computed at compile time.
const PARAMS: FixedMontyParams<{ U1024::LIMBS }> = FixedMontyParams::new_vartime(MODULUS);

fn prime() -> U1024 {
    *MODULUS.as_ref()
}

/// Our half of the key exchange: a random private exponent and its public value.
pub(crate) struct KeyPair {
    private: U1024,
    public: [u8; KEY_BYTES],
}

impl std::fmt::Debug for KeyPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyPair").finish_non_exhaustive()
    }
}

impl Drop for KeyPair {
    fn drop(&mut self) {
        self.private.zeroize();
    }
}

impl KeyPair {
    /// A fresh key pair from the operating system's random number generator.
    pub(crate) fn generate() -> Result<Self, CryptoError> {
        let mut bytes = Zeroizing::new([0_u8; KEY_BYTES]);
        getrandom::fill(bytes.as_mut_slice()).map_err(|_| CryptoError::Random)?;
        Ok(Self::from_private_bytes(&bytes))
    }

    /// The key pair whose private exponent is `bytes` (big-endian), for tests with fixed keys.
    pub(crate) fn from_private_bytes(bytes: &[u8; KEY_BYTES]) -> Self {
        let private = U1024::from_be_slice(bytes);
        let generator = FixedMontyForm::new(&U1024::from_u8(2), &PARAMS);
        let public = generator.pow(&private).retrieve().to_be_bytes();
        let mut encoded = [0_u8; KEY_BYTES];
        encoded.copy_from_slice(public.as_ref());
        Self {
            private,
            public: encoded,
        }
    }

    /// The shared value with `peer` as 128 big-endian bytes, left-padded with zeros. Every
    /// intermediate form of it is wiped before this returns.
    fn shared_value(&self, peer: &[u8]) -> Result<Zeroizing<[u8; KEY_BYTES]>, CryptoError> {
        let peer = parse_public(peer)?;
        let mut monty = FixedMontyForm::new(&peer, &PARAMS).pow(&self.private);
        let mut shared = monty.retrieve();
        monty.zeroize();
        let mut bytes = shared.to_be_bytes();
        shared.zeroize();
        let mut ikm = Zeroizing::new([0_u8; KEY_BYTES]);
        ikm.copy_from_slice(bytes.as_ref());
        bytes.zeroize();
        Ok(ikm)
    }

    /// The first byte of the padded shared value with `peer`: zero in one session of 256, the
    /// case where padding matters (for the test against GNOME Keyring).
    #[cfg(test)]
    pub(crate) fn shared_first_byte(&self, peer: &[u8]) -> Result<u8, CryptoError> {
        Ok(self.shared_value(peer)?[0])
    }

    /// Our public value, 128 big-endian bytes, as `OpenSession` sends it.
    pub(crate) fn public(&self) -> &[u8; KEY_BYTES] {
        &self.public
    }

    /// The session key shared with the owner of `peer`, the service's public value.
    pub(crate) fn derive(&self, peer: &[u8]) -> Result<SessionKey, CryptoError> {
        let ikm = self.shared_value(peer)?;
        let mut key = Zeroizing::new([0_u8; AES_BYTES]);
        Hkdf::<Sha256>::new(None, ikm.as_slice())
            .expand(&[], key.as_mut_slice())
            // 16 bytes is far below HKDF-SHA256's limit of 255 * 32 bytes.
            .map_err(|_| CryptoError::Undecryptable)?;
        Ok(SessionKey { key })
    }
}

/// Reads the service's public value: big-endian, at most 128 significant bytes, strictly
/// between 1 and p - 1.
fn parse_public(bytes: &[u8]) -> Result<U1024, CryptoError> {
    let significant = bytes
        .iter()
        .position(|&byte| byte != 0)
        .map_or(&[][..], |start| &bytes[start..]);
    if significant.is_empty() || significant.len() > KEY_BYTES {
        return Err(CryptoError::BadPublicKey);
    }
    let mut padded = [0_u8; KEY_BYTES];
    padded[KEY_BYTES - significant.len()..].copy_from_slice(significant);
    let value = U1024::from_be_slice(&padded);
    let upper = prime().wrapping_sub(&U1024::ONE);
    if value <= U1024::ONE || value >= upper {
        return Err(CryptoError::BadPublicKey);
    }
    Ok(value)
}

/// The AES-128 key of one session.
pub(crate) struct SessionKey {
    key: Zeroizing<[u8; AES_BYTES]>,
}

impl std::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionKey").finish_non_exhaustive()
    }
}

/// A secret as the Secret Service carries it: the IV and the ciphertext.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sealed {
    pub(crate) iv: Vec<u8>,
    pub(crate) ciphertext: Vec<u8>,
}

impl SessionKey {
    /// Encrypts `plaintext` with a fresh random IV.
    pub(crate) fn seal(&self, plaintext: &[u8]) -> Result<Sealed, CryptoError> {
        let mut iv = [0_u8; AES_BYTES];
        getrandom::fill(&mut iv).map_err(|_| CryptoError::Random)?;
        self.seal_with_iv(plaintext, iv)
    }

    /// Encrypts `plaintext` with the given IV.
    pub(crate) fn seal_with_iv(
        &self,
        plaintext: &[u8],
        iv: [u8; AES_BYTES],
    ) -> Result<Sealed, CryptoError> {
        // The buffer holds the plaintext until it is encrypted in place, so it is zeroised
        // whatever happens; what is left in it afterwards is ciphertext.
        let padded_len = (plaintext.len() / AES_BYTES + 1) * AES_BYTES;
        let mut buffer = Zeroizing::new(vec![0_u8; padded_len]);
        buffer[..plaintext.len()].copy_from_slice(plaintext);
        let encryptor = cbc::Encryptor::<Aes128>::new((&*self.key).into(), (&iv).into());
        let ciphertext = encryptor
            .encrypt_padded::<Pkcs7>(&mut buffer, plaintext.len())
            .map_err(|_| CryptoError::Unencryptable)?
            .to_vec();
        Ok(Sealed {
            iv: iv.to_vec(),
            ciphertext,
        })
    }

    /// Decrypts a secret the service sent. The plaintext comes back in a buffer of exactly its
    /// own length, so turning it into a `Box<str>` copies nothing.
    pub(crate) fn open(&self, sealed: &Sealed) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
        let iv: [u8; AES_BYTES] = sealed
            .iv
            .as_slice()
            .try_into()
            .map_err(|_| CryptoError::BadIv)?;
        if sealed.ciphertext.is_empty() || !sealed.ciphertext.len().is_multiple_of(AES_BYTES) {
            return Err(CryptoError::Undecryptable);
        }
        let mut buffer = Zeroizing::new(sealed.ciphertext.clone());
        let decryptor = cbc::Decryptor::<Aes128>::new((&*self.key).into(), (&iv).into());
        let plaintext = decryptor
            .decrypt_padded::<Pkcs7>(&mut buffer)
            .map_err(|_| CryptoError::Undecryptable)?;
        let mut exact = Vec::with_capacity(plaintext.len());
        exact.extend_from_slice(plaintext);
        Ok(Zeroizing::new(exact))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn key_pair(seed: u8) -> KeyPair {
        let mut bytes = [seed; KEY_BYTES];
        bytes[0] = 0x7f;
        KeyPair::from_private_bytes(&bytes)
    }

    #[test]
    fn the_prime_is_the_second_oakley_group() {
        let bytes = prime().to_be_bytes();
        assert_eq!(bytes.as_ref().len(), KEY_BYTES);
        assert!(bytes.as_ref()[..8].iter().all(|&byte| byte == 0xff));
        assert!(
            bytes.as_ref()[KEY_BYTES - 8..]
                .iter()
                .all(|&byte| byte == 0xff)
        );
        assert_eq!(&bytes.as_ref()[8..12], &[0xc9, 0x0f, 0xda, 0xa2]);
    }

    #[test]
    fn a_private_exponent_of_one_gives_the_generator() {
        let mut one = [0_u8; KEY_BYTES];
        one[KEY_BYTES - 1] = 1;
        let pair = KeyPair::from_private_bytes(&one);
        let mut two = [0_u8; KEY_BYTES];
        two[KEY_BYTES - 1] = 2;
        assert_eq!(pair.public(), &two);
    }

    #[test]
    fn a_small_exponent_matches_plain_arithmetic() {
        // 2^100 < p, so it is its own residue.
        let mut exponent = [0_u8; KEY_BYTES];
        exponent[KEY_BYTES - 1] = 100;
        let pair = KeyPair::from_private_bytes(&exponent);
        let mut expected = [0_u8; KEY_BYTES];
        expected[KEY_BYTES - 1 - 12] = 0x10; // 2^100 = 0x10 followed by 12 zero bytes
        assert_eq!(pair.public(), &expected);
    }

    #[test]
    fn both_sides_derive_the_same_key() {
        let ours = KeyPair::generate().unwrap();
        let theirs = KeyPair::generate().unwrap();
        let a = ours.derive(theirs.public()).unwrap();
        let b = theirs.derive(ours.public()).unwrap();
        assert_eq!(*a.key, *b.key);
        let sealed = a.seal(b"refresh-token").unwrap();
        assert_eq!(b.open(&sealed).unwrap().as_slice(), b"refresh-token");
    }

    #[test]
    fn trivial_and_oversized_public_keys_are_refused() {
        let pair = key_pair(3);
        let p = prime().to_be_bytes();
        let p_minus_one = prime().wrapping_sub(&U1024::ONE).to_be_bytes();
        let p_plus_one = prime().wrapping_add(&U1024::ONE).to_be_bytes();
        for bad in [
            &[][..],
            &[0][..],
            &[0, 0, 0][..],
            &[1][..],
            &[0, 1][..],
            p.as_ref(),
            p_minus_one.as_ref(),
            p_plus_one.as_ref(),
            &[0xff; KEY_BYTES][..],
            &[1; KEY_BYTES + 1][..],
        ] {
            assert_eq!(
                pair.derive(bad).err(),
                Some(CryptoError::BadPublicKey),
                "{bad:?}"
            );
        }
        // Leading zeros are not significant, and a short key is a small number.
        let mut padded = vec![0_u8; 3];
        padded.extend_from_slice(key_pair(9).public());
        assert!(pair.derive(&padded).is_ok());
        assert!(pair.derive(&[2]).is_ok());
    }

    #[test]
    fn known_answer_for_aes_128_cbc_with_pkcs7() {
        // The example of the `cbc` crate's documentation.
        let key = SessionKey {
            key: Zeroizing::new([0x42; AES_BYTES]),
        };
        let sealed = key
            .seal_with_iv(b"hello world! this is my plaintext.", [0x24; AES_BYTES])
            .unwrap();
        assert_eq!(
            sealed.ciphertext,
            [
                0xc7, 0xfe, 0x24, 0x7e, 0xf9, 0x7b, 0x21, 0xf0, 0x7c, 0xbd, 0xd2, 0x6c, 0xb5, 0xd3,
                0x46, 0xbf, 0xd2, 0x78, 0x67, 0xcb, 0x00, 0xd9, 0x48, 0x67, 0x23, 0xe1, 0x59, 0x97,
                0x8f, 0xb9, 0xa5, 0xf9, 0x14, 0xcf, 0xb2, 0x28, 0xa7, 0x10, 0xde, 0x41, 0x71, 0xe3,
                0x96, 0xe7, 0xb6, 0xcf, 0x85, 0x9e,
            ]
        );
        assert_eq!(sealed.iv, [0x24; AES_BYTES]);
    }

    #[test]
    fn known_answer_for_the_key_derivation() {
        // HKDF-SHA256 of 128 zero bytes plus 0x01 (no salt, no info), first 16 bytes; computed
        // independently with Python's `hmac` module:
        //   prk = hmac.new(b"\0" * 32, b"\0" * 127 + b"\1", "sha256").digest()
        //   hmac.new(prk, b"\1", "sha256").digest()[:16]
        let mut ikm = [0_u8; KEY_BYTES];
        ikm[KEY_BYTES - 1] = 1;
        let mut okm = [0_u8; AES_BYTES];
        Hkdf::<Sha256>::new(None, &ikm)
            .expand(&[], &mut okm)
            .unwrap();
        assert_eq!(
            okm,
            [
                0xe9, 0xdd, 0x7e, 0x34, 0x5f, 0xdb, 0x5e, 0x13, 0xc1, 0x5d, 0xc2, 0xf3, 0xd9, 0xb6,
                0x29, 0x4f,
            ]
        );
    }

    #[test]
    fn a_bad_iv_or_ciphertext_is_refused() {
        let key = key_pair(5).derive(key_pair(6).public()).unwrap();
        let sealed = key.seal(b"token").unwrap();
        let short_iv = Sealed {
            iv: vec![0; 15],
            ciphertext: sealed.ciphertext.clone(),
        };
        assert_eq!(key.open(&short_iv).err(), Some(CryptoError::BadIv));
        let ragged = Sealed {
            iv: sealed.iv.clone(),
            ciphertext: sealed.ciphertext[..sealed.ciphertext.len() - 1].to_vec(),
        };
        assert_eq!(key.open(&ragged).err(), Some(CryptoError::Undecryptable));
        let empty = Sealed {
            iv: sealed.iv.clone(),
            ciphertext: Vec::new(),
        };
        assert_eq!(key.open(&empty).err(), Some(CryptoError::Undecryptable));
        let other = key_pair(7).derive(key_pair(6).public()).unwrap();
        // Another key almost never yields valid padding; when it does, never the plaintext.
        if let Ok(plaintext) = other.open(&sealed) {
            assert_ne!(plaintext.as_slice(), b"token");
        }
    }

    #[test]
    fn debug_output_shows_no_key_material() {
        let pair = key_pair(1);
        let key = pair.derive(key_pair(2).public()).unwrap();
        assert_eq!(format!("{pair:?}"), "KeyPair { .. }");
        assert_eq!(format!("{key:?}"), "SessionKey { .. }");
    }

    proptest! {
        #[test]
        fn sealing_then_opening_gives_the_plaintext_back(
            plaintext in proptest::collection::vec(any::<u8>(), 0..300),
            key in any::<[u8; AES_BYTES]>(),
            iv in any::<[u8; AES_BYTES]>(),
        ) {
            let key = SessionKey { key: Zeroizing::new(key) };
            let sealed = key.seal_with_iv(&plaintext, iv).unwrap();
            prop_assert_eq!(sealed.ciphertext.len() % AES_BYTES, 0);
            prop_assert!(sealed.ciphertext.len() > plaintext.len());
            let opened = key.open(&sealed).unwrap();
            prop_assert_eq!(opened.as_slice(), plaintext.as_slice());
            prop_assert_eq!(opened.capacity(), opened.len());
        }

        #[test]
        fn opening_arbitrary_input_never_panics(
            iv in proptest::collection::vec(any::<u8>(), 0..40),
            ciphertext in proptest::collection::vec(any::<u8>(), 0..100),
            key in any::<[u8; AES_BYTES]>(),
        ) {
            let key = SessionKey { key: Zeroizing::new(key) };
            let _ = key.open(&Sealed { iv, ciphertext });
        }

        #[test]
        fn any_public_key_is_parsed_or_refused_without_panicking(
            peer in proptest::collection::vec(any::<u8>(), 0..200),
        ) {
            let _ = key_pair(4).derive(&peer);
        }

        #[test]
        fn public_keys_are_always_128_bytes_and_in_range(seed in any::<[u8; KEY_BYTES]>()) {
            let pair = KeyPair::from_private_bytes(&seed);
            prop_assert_eq!(pair.public().len(), KEY_BYTES);
            prop_assert!(U1024::from_be_slice(pair.public()) < prime());
        }
    }
}
