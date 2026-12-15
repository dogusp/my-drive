//! Validated GUIDs: application (client) ids and Microsoft Entra tenant ids.
//!
//! Both are written the way Microsoft shows them, `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` in
//! hexadecimal; parsing accepts either case and the canonical form is lowercase. Nothing else is
//! accepted (no braces, no spaces, no other length), so a value that passed [`ClientId::parse`]
//! or [`TenantId::parse`] can be placed into an address without escaping.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A GUID, held as its 128-bit value.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Guid(u128);

impl Guid {
    /// Parses `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (hexadecimal, either case). The nil GUID is
    /// refused: Microsoft never issues it as an id, and it is the placeholder users see.
    fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        if bytes.len() != 36 {
            return None;
        }
        let mut value: u128 = 0;
        for (index, &byte) in bytes.iter().enumerate() {
            if matches!(index, 8 | 13 | 18 | 23) {
                if byte != b'-' {
                    return None;
                }
                continue;
            }
            let digit = char::from(byte).to_digit(16)?;
            value = (value << 4) | u128::from(digit);
        }
        (value != 0).then_some(Self(value))
    }
}

impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let v = self.0;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
            v >> 96,
            (v >> 80) & 0xffff,
            (v >> 64) & 0xffff,
            (v >> 48) & 0xffff,
            v & 0xffff_ffff_ffff
        )
    }
}

/// The value given to [`ClientId::parse`] or [`TenantId::parse`] is not a GUID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("not a GUID of the form xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx")]
pub struct InvalidGuid;

macro_rules! guid_type {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        pub struct $name(Guid);

        impl $name {
            /// Parses an id written as `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` (hexadecimal,
            /// either case). Surrounding spaces are not trimmed: the caller decides that.
            ///
            /// # Errors
            ///
            /// [`InvalidGuid`] for anything else, and for the nil GUID.
            pub fn parse(text: &str) -> Result<Self, InvalidGuid> {
                Guid::parse(text).map(Self).ok_or(InvalidGuid)
            }
        }

        impl fmt::Display for $name {
            /// The canonical form: lowercase hexadecimal with hyphens.
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.0)
            }
        }

        impl FromStr for $name {
            type Err = InvalidGuid;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                Self::parse(text)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
                Self::parse(&text).map_err(serde::de::Error::custom)
            }
        }
    };
}

guid_type!(
    /// A Microsoft Entra application (client) id: the built-in one ([`BUILTIN_CLIENT_ID`]) or
    /// one the user registered (ARCHITECTURE §5, "The user's own client id"). Both go through
    /// the same code.
    ClientId
);

guid_type!(
    /// A Microsoft Entra tenant (directory) id. Personal Microsoft accounts all belong to one
    /// tenant, [`PERSONAL_ACCOUNTS_TENANT`].
    TenantId
);

/// my-drive's own OneDrive app registration (ARCHITECTURE §5, "The built-in OneDrive client
/// id"), registered by the owner on 2026-12-15: for all Microsoft account users (personal, work
/// and school), no client secret, one "Mobile and desktop applications" redirect URI
/// [`REDIRECT_URI`](crate::REDIRECT_URI), and public client flows allowed (for the device code
/// flow). A client id is not a secret: every desktop client ships its own.
pub const BUILTIN_CLIENT_ID: ClientId = ClientId(Guid(0xad35_f57e_d23f_4a68_a1fb_42d6_b1c5_59c8));

/// The tenant every personal Microsoft account signs in to (Microsoft's documented constant for
/// the "consumers" tenant). An ID token with this `tid` belongs to a personal account; any other
/// `tid` is a work or school organisation.
pub const PERSONAL_ACCOUNTS_TENANT: TenantId =
    TenantId(Guid(0x9188_040d_6c67_4c5b_b112_36a3_04b6_6dad));

impl ClientId {
    /// The built-in client id, [`BUILTIN_CLIENT_ID`].
    #[must_use]
    pub const fn builtin() -> Self {
        BUILTIN_CLIENT_ID
    }

    /// Whether this is the built-in client id.
    #[must_use]
    pub fn is_builtin(&self) -> bool {
        *self == BUILTIN_CLIENT_ID
    }
}

impl TenantId {
    /// Whether this is the tenant of personal Microsoft accounts.
    #[must_use]
    pub fn is_personal_accounts(&self) -> bool {
        *self == PERSONAL_ACCOUNTS_TENANT
    }

    /// The address an administrator of this organisation opens to approve `client_id` for
    /// everyone in it (DESIGN §7.3): `https://login.microsoftonline.com/{tenant}/adminconsent?client_id={id}`,
    /// built only from fixed parts and these two validated GUIDs, never from anything Microsoft
    /// wrote in an error. `None` for the personal accounts tenant, which has no administrator.
    #[must_use]
    pub fn admin_consent_address(&self, client_id: &ClientId) -> Option<String> {
        if self.is_personal_accounts() {
            return None;
        }
        Some(format!(
            "https://login.microsoftonline.com/{self}/adminconsent?client_id={client_id}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn the_builtin_client_id_is_the_registered_one() {
        assert_eq!(
            BUILTIN_CLIENT_ID.to_string(),
            "ad35f57e-d23f-4a68-a1fb-42d6b1c559c8"
        );
        assert_eq!(
            ClientId::parse("ad35f57e-d23f-4a68-a1fb-42d6b1c559c8"),
            Ok(BUILTIN_CLIENT_ID)
        );
        assert!(ClientId::builtin().is_builtin());
    }

    #[test]
    fn the_personal_accounts_tenant_is_microsofts_constant() {
        assert_eq!(
            PERSONAL_ACCOUNTS_TENANT.to_string(),
            "9188040d-6c67-4c5b-b112-36a304b66dad"
        );
        assert!(PERSONAL_ACCOUNTS_TENANT.is_personal_accounts());
    }

    #[test]
    fn parsing_accepts_either_case_and_prints_lowercase() {
        let id = ClientId::parse("1A2B3C4D-1A2B-1A2B-1A2B-1A2B3C4D5E6F").unwrap();
        assert_eq!(id.to_string(), "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f");
        assert_eq!(
            format!("{id:?}"),
            "ClientId(1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f)"
        );
    }

    #[test]
    fn parsing_refuses_everything_else() {
        for bad in [
            "",
            "00000000-0000-0000-0000-000000000000",
            "{1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f}",
            " 1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f",
            "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f ",
            "1a2b3c4d1a2b1a2b1a2b1a2b3c4d5e6f",
            "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6g",
            "1a2b3c4d_1a2b-1a2b-1a2b-1a2b3c4d5e6f",
            "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6",
            "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f0",
            "+a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f",
            "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6\u{0660}",
        ] {
            assert_eq!(ClientId::parse(bad), Err(InvalidGuid), "{bad:?}");
            assert_eq!(TenantId::parse(bad), Err(InvalidGuid), "{bad:?}");
        }
    }

    #[test]
    fn the_admin_consent_address_is_built_from_fixed_parts() {
        let tenant = TenantId::parse("11111111-2222-3333-4444-555555555555").unwrap();
        assert_eq!(
            tenant.admin_consent_address(&BUILTIN_CLIENT_ID).as_deref(),
            Some(
                "https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/adminconsent?client_id=ad35f57e-d23f-4a68-a1fb-42d6b1c559c8"
            )
        );
        assert_eq!(
            PERSONAL_ACCOUNTS_TENANT.admin_consent_address(&BUILTIN_CLIENT_ID),
            None
        );
    }

    #[test]
    fn serde_uses_the_canonical_form_and_validates() {
        let id = ClientId::parse("1A2B3C4D-1A2B-1A2B-1A2B-1A2B3C4D5E6F").unwrap();
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, "\"1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f\"");
        assert_eq!(serde_json::from_str::<ClientId>(&json).unwrap(), id);
        assert!(serde_json::from_str::<TenantId>("\"not-a-guid\"").is_err());
    }

    proptest! {
        #[test]
        fn any_nonzero_value_round_trips(value in 1u128..) {
            let id = TenantId(Guid(value));
            let text = id.to_string();
            prop_assert_eq!(text.len(), 36);
            prop_assert_eq!(TenantId::parse(&text), Ok(id));
            prop_assert_eq!(TenantId::parse(&text.to_uppercase()), Ok(id));
        }

        #[test]
        fn arbitrary_text_never_panics_and_accepted_text_is_canonical(text in ".{0,40}") {
            if let Ok(id) = ClientId::parse(&text) {
                prop_assert_eq!(id.to_string(), text.to_ascii_lowercase());
            }
        }
    }
}
