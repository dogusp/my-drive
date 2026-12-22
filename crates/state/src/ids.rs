//! The identifiers and cursors kept in the database, each checked for shape when it is made and
//! again when it is read back, so a damaged or edited database cannot hand the engine a value
//! that breaks its rule.

use std::fmt;

use rusqlite::types::{Assign, FromSql, FromSqlError, FromSqlResult, ToSql, ValueRef};

/// A value that does not have the shape its type requires.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{what} {reason}")]
pub struct InvalidValue {
    what: &'static str,
    reason: &'static str,
}

impl InvalidValue {
    fn new(what: &'static str, reason: &'static str) -> Self {
        Self { what, reason }
    }
}

/// Whether every byte of `value` is visible ASCII (`!` to `~`): no space, no control character.
fn visible_ascii(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_graphic())
}

/// An account's id as the core keeps it: 32 lowercase hexadecimal digits. It names the
/// account's database file, so its shape is what makes the name safe.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountKey(String);

impl AccountKey {
    /// `id` as an account key.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] unless `id` is 32 lowercase hexadecimal digits.
    pub fn new(id: &str) -> Result<Self, InvalidValue> {
        if id.len() == 32
            && id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            Ok(Self(id.to_owned()))
        } else {
            Err(InvalidValue::new(
                "an account id",
                "must be 32 lowercase hexadecimal digits",
            ))
        }
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AccountKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The id a database gets when it is made: 32 lowercase hexadecimal digits, random. The core keeps
/// the one it last used for each account, and gives it to [`Store::open`](crate::Store::open) to
/// notice a database that was lost or exchanged.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DatabaseId(String);

impl DatabaseId {
    /// `id` as a database id.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] unless `id` is 32 lowercase hexadecimal digits.
    pub fn new(id: &str) -> Result<Self, InvalidValue> {
        AccountKey::new(id).map(|id| Self(id.0)).map_err(|_| {
            InvalidValue::new("a database id", "must be 32 lowercase hexadecimal digits")
        })
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The longest provider id accepted, in bytes. Graph's item and drive ids are well under 100.
pub const MAX_ID_LEN: usize = 512;

macro_rules! provider_id {
    ($(#[$doc:meta])* $name:ident, $what:literal) => {
        $(#[$doc])*
        #[derive(Debug, Clone)]
        pub struct $name(String);

        impl $name {
            /// `id` as it is.
            ///
            /// # Errors
            ///
            /// [`InvalidValue`] unless `id` is 1 to [`MAX_ID_LEN`] bytes of visible ASCII
            /// (`!` to `~`).
            pub fn new(id: &str) -> Result<Self, InvalidValue> {
                if id.is_empty() || id.len() > MAX_ID_LEN {
                    Err(InvalidValue::new($what, "must be 1 to 512 bytes long"))
                } else if !visible_ascii(id) {
                    Err(InvalidValue::new($what, "must be visible ASCII"))
                } else {
                    Ok(Self(id.to_owned()))
                }
            }

            /// The id.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl ToSql for $name {
            fn to_sql(&self, assign: Assign<'_>) -> rusqlite::Result<()> {
                self.0.to_sql(assign)
            }
        }

        impl FromSql for $name {
            fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
                let text = value.as_str()?;
                Self::new(text).map_err(|error| FromSqlError::Other(Box::new(error)))
            }
        }
    };
}

provider_id!(
    /// A drive's id as the provider gives it (Graph's `/me/drive` id in the canonical form of
    /// ARCHITECTURE §5). Compared byte for byte.
    #[derive(PartialEq, Eq, Hash, PartialOrd, Ord)]
    DriveId,
    "a drive id"
);

provider_id!(
    /// An item's id as the provider gives it: the identity of a remote file or folder, kept
    /// across renames and moves (ARCHITECTURE §6).
    ///
    /// Compared without regard to the case of its letters: Graph writes the ids of personal drives
    /// in either, and takes either. The database does the same, keeps the first spelling it was
    /// given, and hands out only that one, so an id read from it can also be compared byte for
    /// byte with another. (Ids that differ in nothing else would be one item. Google's do tell
    /// the cases apart, but are random and long: two such will not meet.)
    ItemId,
    "an item id"
);

impl PartialEq for ItemId {
    fn eq(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for ItemId {}

impl std::hash::Hash for ItemId {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        for byte in self.0.bytes() {
            state.write_u8(byte.to_ascii_lowercase());
        }
        state.write_u8(0xff);
    }
}

impl PartialOrd for ItemId {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ItemId {
    /// As `COLLATE NOCASE` orders them.
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let folded = |id: &'_ Self| id.0.to_ascii_lowercase();
        folded(self).cmp(&folded(other))
    }
}

/// The longest delta link accepted, in bytes.
pub const MAX_LINK_LEN: usize = 16 * 1024;

/// A link of the provider's change feed: Graph's `@odata.nextLink` or `@odata.deltaLink`.
///
/// It is not a credential (Graph still asks for the account's access token), but it is the
/// account's position in its change feed and holds an opaque token, so it is never logged:
/// `Debug` prints only its length. The provider checks its host before sending anything to it.
#[derive(Clone, PartialEq, Eq)]
pub struct DeltaLink(String);

impl DeltaLink {
    /// `link` as it is.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] unless `link` is 1 to [`MAX_LINK_LEN`] bytes of visible ASCII (an
    /// address with its query, percent-encoded).
    pub fn new(link: &str) -> Result<Self, InvalidValue> {
        if link.is_empty() || link.len() > MAX_LINK_LEN {
            Err(InvalidValue::new(
                "a delta link",
                "must be 1 to 16384 bytes long",
            ))
        } else if !visible_ascii(link) {
            Err(InvalidValue::new("a delta link", "must be visible ASCII"))
        } else {
            Ok(Self(link.to_owned()))
        }
    }

    /// The link, to fetch the next page with.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for DeltaLink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "DeltaLink({} bytes)", self.0.len())
    }
}

impl ToSql for DeltaLink {
    fn to_sql(&self, assign: Assign<'_>) -> rusqlite::Result<()> {
        self.0.to_sql(assign)
    }
}

impl FromSql for DeltaLink {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let text = value.as_str()?;
        Self::new(text).map_err(|error| FromSqlError::Other(Box::new(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_keys_are_32_lowercase_hex_digits() {
        assert!(AccountKey::new("0123456789abcdef0123456789abcdef").is_ok());
        for bad in [
            "",
            "0123456789ABCDEF0123456789abcdef",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "../456789abcdef0123456789abcdef0",
            "0123456789abcdef0123456789abcdeg",
        ] {
            assert!(AccountKey::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn provider_ids_are_visible_ascii_of_bounded_length() {
        assert!(ItemId::new("D4648F06C91D9D3D!54927").is_ok());
        assert!(ItemId::new("01BYE5RZ6QN3ZWBTUFOFD3GSPGOHDJD36K").is_ok());
        assert!(ItemId::new(&"a".repeat(MAX_ID_LEN)).is_ok());
        for bad in ["", " x", "x y", "a\0b", "é", "a\nb"] {
            assert!(ItemId::new(bad).is_err(), "{bad:?}");
            assert!(DriveId::new(bad).is_err(), "{bad:?}");
        }
        assert!(ItemId::new(&"a".repeat(MAX_ID_LEN + 1)).is_err());
    }

    #[test]
    fn delta_links_never_print_themselves() {
        let link =
            DeltaLink::new("https://graph.microsoft.com/v1.0/me/drive/root/delta?token=SECRET")
                .unwrap();
        let printed = format!("{link:?}");
        assert!(!printed.contains("SECRET"), "{printed}");
        assert!(!printed.contains("graph"), "{printed}");
        assert!(DeltaLink::new("").is_err());
        assert!(DeltaLink::new("https://x/ y").is_err());
        assert!(DeltaLink::new(&"a".repeat(MAX_LINK_LEN + 1)).is_err());
    }
}
