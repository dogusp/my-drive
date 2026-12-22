//! Drive items as Graph describes them (`driveItem`), read from listing and delta pages
//! (ARCHITECTURE §5, "Reading the drive").
//!
//! The reader is tolerant where Graph varies and strict where a mistake could cost a file:
//!
//! - Unknown fields are ignored, and an optional field that is missing, `null` or of another
//!   type than documented counts as absent (a malformed `size` is an unknown size, a malformed
//!   `quickXorHash` an unknown hash). A facet is an object: `"deleted": false`, a number or text
//!   says nothing, least of all that an item is deleted.
//! - A present item whose name or parent cannot be used (no name, one that is empty, too long
//!   or holds `/` or NUL; no parent, one that is not an id, or itself), and an item Graph says is
//!   of another drive, present or deleted, is handed on as
//!   [`ItemChange::Unusable`] with its id and the reason: it counts as listed, so it never looks
//!   deleted, and it is reported, never synced and never dropped. One such item must not stop
//!   the account's other changes. The root needs neither, so neither is checked for it, and a
//!   deleted item's bad name or parent counts as absent.
//! - Only what leaves no safe reading refuses the whole page ([`Error::InvalidResponse`],
//!   nothing of it is used): an invalid item id, a root of another drive, and a page after which
//!   the drive would have no root or two (judged by each item's last entry, not on the way). The
//!   refusal is logged with the item's id, never its name.
//! - Memory is bounded: a page's body is capped before it is read
//!   ([`PAGE_BODY_CAP`](crate::listing::PAGE_BODY_CAP)) and a page holds at most
//!   [`MAX_PAGE_ITEMS`] items, counted while it is read, so a hostile server can make a page
//!   fail but not allocate without bound. No value read here is ever indexed or unwrapped.

use std::collections::BTreeMap;
use std::fmt;
use std::marker::PhantomData;

use serde::Deserialize;
use serde::de::{DeserializeOwned, Deserializer, IgnoredAny, SeqAccess, Visitor};

use crate::error::Error;
use crate::quickxor::QuickXorHash;
use crate::timestamp::Timestamp;

/// The longest item or drive id accepted, in bytes (the state database's limit too).
pub const MAX_ID_LEN: usize = 512;

/// The longest item name accepted, in bytes of UTF-8. OneDrive allows 400 UTF-16 code units in
/// a whole path, so a real name is at most 1,200 bytes; this leaves room and still bounds what
/// is kept.
pub const MAX_NAME_LEN: usize = 2048;

/// The most items one page may hold. Pages are asked for 200 at a time
/// ([`PAGE_SIZE`](crate::listing::PAGE_SIZE)); this allows a server that ignores `$top`, and
/// refuses one that would make a page's items take unbounded memory.
pub const MAX_PAGE_ITEMS: usize = 5_000;

/// The name Graph gives a drive's root, for a root it gives none that can be used.
const ROOT_NAME: &str = "root";

/// The longest `eTag` or `cTag` kept, in bytes; a longer one is treated as absent.
const MAX_TAG_LEN: usize = 1024;

/// The most characters of an item id that is not valid that a log line holds.
const MAX_LOGGED_ID: usize = 80;

/// The longest MIME type or package type kept, in bytes; a longer one is treated as absent.
const MAX_SHORT_TEXT_LEN: usize = 255;

/// The longest `parentReference.path` kept, in bytes; a longer one is treated as absent.
const MAX_PATH_LEN: usize = 16 * 1024;

/// A value from outside did not have the shape its type requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{what} {reason}")]
pub struct InvalidValue {
    what: &'static str,
    reason: &'static str,
}

impl InvalidValue {
    pub(crate) const fn new(what: &'static str, reason: &'static str) -> Self {
        Self { what, reason }
    }

    /// What was wrong, a fixed sentence (for [`Error::InvalidResponse`]).
    #[must_use]
    pub const fn reason(&self) -> &'static str {
        self.reason
    }
}

/// Whether `text` is 1 to [`MAX_ID_LEN`] bytes of visible ASCII and not `.` or `..` (which a
/// URL path would read as a step up, not as an id).
fn valid_id(text: &str) -> Result<(), &'static str> {
    if text.is_empty() || text.len() > MAX_ID_LEN {
        Err("must be 1 to 512 bytes long")
    } else if !text.bytes().all(|byte| byte.is_ascii_graphic()) {
        Err("must be visible ASCII")
    } else if text == "." || text == ".." {
        Err("must not be `.` or `..`")
    } else {
        Ok(())
    }
}

/// An item's id in its drive, as Graph gives it: the identity of a remote file or folder,
/// kept across renames and moves (ARCHITECTURE §6), compared byte for byte. 1 to
/// [`MAX_ID_LEN`] bytes of visible ASCII, never `.` or `..`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId(String);

impl ItemId {
    /// `id` as it is.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] unless `id` is 1 to [`MAX_ID_LEN`] bytes of visible ASCII and not `.`
    /// or `..`.
    pub fn new(id: &str) -> Result<Self, InvalidValue> {
        valid_id(id)
            .map(|()| Self(id.to_owned()))
            .map_err(|reason| InvalidValue::new("an item id", reason))
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A drive's id, as Graph gives it in `/me/drive` and in `parentReference.driveId`. 1 to
/// [`MAX_ID_LEN`] bytes of visible ASCII, never `.` or `..`.
///
/// Personal drive ids are 16 hexadecimal digits that Graph writes in either case and
/// sometimes without the leading zero (ARCHITECTURE §5, "Identity, canonical form");
/// [`same_drive`](Self::same_drive) compares them in that canonical form, and every other id
/// (a work drive's `b!…`) exactly.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DriveId(String);

impl DriveId {
    /// `id` as it is.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] unless `id` is 1 to [`MAX_ID_LEN`] bytes of visible ASCII and not `.`
    /// or `..`.
    pub fn new(id: &str) -> Result<Self, InvalidValue> {
        valid_id(id)
            .map(|()| Self(id.to_owned()))
            .map_err(|reason| InvalidValue::new("a drive id", reason))
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `other` names the same drive: equal, or both personal drive ids (up to 16
    /// hexadecimal digits) equal once lowercased and padded to 16.
    #[must_use]
    pub fn same_drive(&self, other: &Self) -> bool {
        fn personal(id: &str) -> Option<String> {
            (id.len() <= 16 && id.bytes().all(|byte| byte.is_ascii_hexdigit()))
                .then(|| format!("{:0>16}", id.to_ascii_lowercase()))
        }
        self.0 == other.0
            || matches!((personal(&self.0), personal(&other.0)), (Some(a), Some(b)) if a == b)
    }
}

impl fmt::Display for DriveId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An item's name as Graph gives it: non-empty, without `/` or NUL, at most
/// [`MAX_NAME_LEN`] bytes. Nothing else is changed or checked here: whether Linux can hold it
/// (`.`, `..`, more than 255 bytes) is the local side's to report (ARCHITECTURE §6, "Names one
/// side cannot hold"), and local paths are never built from it directly.
///
/// Control characters (line breaks, escape sequences) and bidirectional overrides pass through
/// as they are, since they are part of the item's name. Wherever a name is shown, ARCHITECTURE
/// §10's rule applies: "Text from content is plain text".
///
/// `Debug` does not print it: names are the user's, and debug output ends up in logs.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemName(String);

impl fmt::Debug for ItemName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ItemName({} bytes)", self.0.len())
    }
}

impl ItemName {
    /// `name` as it is.
    ///
    /// # Errors
    ///
    /// [`InvalidValue`] when `name` is empty, longer than [`MAX_NAME_LEN`] bytes, or holds
    /// `/` or NUL.
    pub fn new(name: &str) -> Result<Self, InvalidValue> {
        if name.is_empty() || name.len() > MAX_NAME_LEN {
            Err(InvalidValue::new(
                "an item name",
                "must be 1 to 2048 bytes long",
            ))
        } else if name.contains(['/', '\0']) {
            Err(InvalidValue::new(
                "an item name",
                "must not hold `/` or NUL",
            ))
        } else {
            Ok(Self(name.to_owned()))
        }
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ItemName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// An item's parent (`parentReference`).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParentReference {
    /// The parent folder's id.
    pub id: ItemId,
    /// The drive the parent is in, when Graph says (always the drive that was asked for: an
    /// item of another drive is unusable).
    pub drive_id: Option<DriveId>,
    /// The parent's path (`/drive/root:/Folder`), percent-encoded, as Graph gives it. Only
    /// listings of children carry it; delta never does ("track items by id"). Informative
    /// only: never build a local path from it (ARCHITECTURE §6).
    pub path: Option<String>,
}

/// What an item is, from its facets. When an item carries several, the first of this order
/// wins: `root`, `remoteItem`, `package`, `folder`, `file`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ItemKind {
    /// The drive's top folder (the `root` facet).
    Root,
    /// A folder.
    Folder {
        /// How many items it holds directly, when Graph says.
        child_count: Option<u64>,
    },
    /// A file.
    File {
        /// Its content hash (`hashes.quickXorHash`), or why there is none.
        hash: FileHash,
        /// Its MIME type, when Graph says.
        mime_type: Option<String>,
    },
    /// A package (the `package` facet, such as a `OneNote` notebook): one item to the user,
    /// neither a file to download nor a folder to enter.
    Package {
        /// Graph's package type (`oneNote`), when it says.
        package_type: Option<String>,
    },
    /// An item that stands for an item of another drive (the `remoteItem` facet): a folder
    /// someone shared that the user added to their OneDrive ("Add to my files", a shortcut).
    /// Its content lives in the other drive and is not in this drive's delta; ARCHITECTURE §5
    /// says what my-drive does with it.
    Shortcut(RemoteTarget),
    /// An item with none of these facets. Kept so the page stays whole; never synced.
    Unknown,
}

/// A file's `quickXorHash` as Graph gave it.
///
/// Only [`Known`](Self::Known) can be compared: [`Missing`](Self::Missing) and
/// [`Malformed`](Self::Malformed) are both an unknown hash, never a match or a difference
/// (ARCHITECTURE §5, "Hash"). They are told apart so a malformed one can be reported: Graph
/// documents the hash as "if available", never as text in another form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileHash {
    /// Graph's hash, in its canonical form.
    Known(QuickXorHash),
    /// Graph gave no `quickXorHash`.
    Missing,
    /// Graph gave a `quickXorHash` that is not 28 characters of standard base64 holding 20
    /// bytes (or not text at all). Logged at `warn` with the item's id.
    Malformed,
}

impl FileHash {
    /// The hash, when it is known.
    #[must_use]
    pub const fn known(self) -> Option<QuickXorHash> {
        match self {
            Self::Known(hash) => Some(hash),
            Self::Missing | Self::Malformed => None,
        }
    }
}

/// What a [`ItemKind::Shortcut`] points at, from its `remoteItem` facet.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RemoteTarget {
    /// The other drive, when Graph says.
    pub drive_id: Option<DriveId>,
    /// The item in the other drive, when Graph says.
    pub id: Option<ItemId>,
    /// What the item there is.
    pub kind: RemoteKind,
}

/// What the item behind a shortcut is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RemoteKind {
    /// A folder.
    Folder,
    /// A file.
    File,
    /// A package.
    Package,
    /// Graph did not say.
    Unknown,
}

/// An item that exists, as Graph describes it now.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DriveItem {
    /// Its id.
    pub id: ItemId,
    /// Its name (the root's is Graph's `root`).
    pub name: ItemName,
    /// Its parent; `None` only for the root.
    pub parent: Option<ParentReference>,
    /// What it is.
    pub kind: ItemKind,
    /// Its size in bytes, when Graph says (for a folder, the size of what it holds).
    pub size: Option<u64>,
    /// `eTag`: changes with the item's metadata or content.
    pub etag: Option<String>,
    /// `cTag`: changes with the item's content. Work drives' delta leaves it out
    /// (ARCHITECTURE §5), so it is often `None`.
    pub ctag: Option<String>,
    /// When the file was created, as the client that uploaded it said
    /// (`fileSystemInfo.createdDateTime`).
    pub created: Option<Timestamp>,
    /// When the file was last modified, as the client that uploaded it said
    /// (`fileSystemInfo.lastModifiedDateTime`): the time to give the local copy.
    pub modified: Option<Timestamp>,
    /// When the service last saw the item change (`lastModifiedDateTime`).
    pub last_modified: Option<Timestamp>,
}

/// An item Graph reports deleted (the `deleted` facet). Personal drives leave out its size and
/// `cTag`; work drives its name and `cTag` (ARCHITECTURE §5): match it by id, never by name.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeletedItem {
    /// Its id.
    pub id: ItemId,
    /// Its name, when Graph gives a valid one.
    pub name: Option<ItemName>,
    /// Its parent when it was deleted, when Graph says.
    pub parent: Option<ParentReference>,
    /// What it was, from the facets it still carries ([`ItemKind::Unknown`] when none).
    pub kind: ItemKind,
}

/// Why an item that exists cannot be used ([`UnusableItem`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UnusableReason {
    /// It has no name, or one that is empty, longer than [`MAX_NAME_LEN`] bytes, or holds `/`
    /// or NUL.
    Name,
    /// Graph gave no parent id for it, and it is not the root.
    NoParent,
    /// Its parent's id, or the parent's drive id, is not an id.
    InvalidParent,
    /// It names itself as its parent.
    OwnParent,
    /// Graph says it is in another drive than the one asked for. Whatever else it says of the
    /// item, a deletion included, may be about something else.
    OtherDrive,
}

impl UnusableReason {
    /// What is wrong, a fixed sentence for logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Name => "its name is missing, empty, too long, or holds `/` or NUL",
            Self::NoParent => "it has no parent",
            Self::InvalidParent => "its parent's id is not valid",
            Self::OwnParent => "it is its own parent",
            Self::OtherDrive => "it belongs to another drive than the one asked for",
        }
    }
}

/// An item that exists but that Graph describes in a way no tree can hold. It counts as
/// listed (it is not deleted), and is reported and never synced, with everything below it.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct UnusableItem {
    /// Its id.
    pub id: ItemId,
    /// What is wrong; when several things are, the first of: another drive, the name, the parent.
    pub reason: UnusableReason,
    /// Its name as Graph gave it, cut to [`MAX_NAME_LEN`] bytes, when there is any text: only to
    /// show the user which item it is, as plain text. It may hold `/` and NUL, and is never
    /// part of a path or a log line.
    pub name: Option<String>,
    /// Its parent's id, when that is valid.
    pub parent: Option<ItemId>,
}

/// One entry of a delta page: an item's latest state. The same id may appear more than once
/// in a sequence; the last one counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemChange {
    /// The item exists as described.
    Present(DriveItem),
    /// The item exists, but its name or parent cannot be used.
    Unusable(UnusableItem),
    /// The item was deleted.
    Deleted(DeletedItem),
}

impl ItemChange {
    /// The item's id.
    #[must_use]
    pub fn id(&self) -> &ItemId {
        match self {
            Self::Present(item) => &item.id,
            Self::Unusable(item) => &item.id,
            Self::Deleted(item) => &item.id,
        }
    }
}

// --- What Graph sends ---------------------------------------------------------------------

/// An optional field: absent, `null` and values of another shape than `T` are all `None`.
pub(crate) struct Lenient<T>(pub(crate) Option<T>);

impl<T> Default for Lenient<T> {
    fn default() -> Self {
        Self(None)
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if value.is_null() {
            return Ok(Self(None));
        }
        Ok(Self(T::deserialize(value).ok()))
    }
}

/// A facet: an object, whose presence is what counts; its content is read leniently. A value of
/// any other type is absence.
#[derive(Default)]
pub(crate) enum Facet<T> {
    #[default]
    Absent,
    Present(Option<T>),
}

impl<T> Facet<T> {
    fn is_present(&self) -> bool {
        matches!(self, Self::Present(_))
    }

    fn content(self) -> Option<T> {
        match self {
            Self::Present(content) => content,
            Self::Absent => None,
        }
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Facet<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Ok(Self::Absent);
        }
        Ok(Self::Present(T::deserialize(value).ok()))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawItem {
    id: String,
    #[serde(default)]
    name: Lenient<String>,
    #[serde(default)]
    size: Lenient<i64>,
    #[serde(default, rename = "eTag")]
    e_tag: Lenient<String>,
    #[serde(default, rename = "cTag")]
    c_tag: Lenient<String>,
    #[serde(default)]
    last_modified_date_time: Lenient<String>,
    #[serde(default)]
    file_system_info: Lenient<RawFileSystemInfo>,
    #[serde(default)]
    parent_reference: Lenient<RawParentReference>,
    #[serde(default)]
    root: Facet<IgnoredAny>,
    #[serde(default)]
    deleted: Facet<IgnoredAny>,
    #[serde(default)]
    remote_item: Facet<RawRemoteItem>,
    #[serde(default)]
    package: Facet<RawPackage>,
    #[serde(default)]
    folder: Facet<RawFolder>,
    #[serde(default)]
    file: Facet<RawFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawParentReference {
    #[serde(default)]
    id: Lenient<String>,
    #[serde(default)]
    drive_id: Lenient<String>,
    #[serde(default)]
    path: Lenient<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFileSystemInfo {
    #[serde(default)]
    created_date_time: Lenient<String>,
    #[serde(default)]
    last_modified_date_time: Lenient<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFile {
    #[serde(default)]
    hashes: Lenient<RawHashes>,
    #[serde(default)]
    mime_type: Lenient<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawHashes {
    /// Kept as any value, so one of another type is told from a missing one.
    #[serde(default)]
    quick_xor_hash: Lenient<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFolder {
    #[serde(default)]
    child_count: Lenient<i64>,
}

#[derive(Deserialize)]
struct RawPackage {
    #[serde(default, rename = "type")]
    package_type: Lenient<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRemoteItem {
    #[serde(default)]
    id: Lenient<String>,
    #[serde(default)]
    parent_reference: Lenient<RawParentReference>,
    #[serde(default)]
    package: Facet<IgnoredAny>,
    #[serde(default)]
    folder: Facet<IgnoredAny>,
    #[serde(default)]
    file: Facet<IgnoredAny>,
}

/// A page's `value`: at most [`MAX_PAGE_ITEMS`] items, counted while they are read.
pub(crate) struct BoundedItems(pub(crate) Vec<RawItem>);

impl<'de> Deserialize<'de> for BoundedItems {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Items(PhantomData<RawItem>);

        impl<'de> Visitor<'de> for Items {
            type Value = BoundedItems;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an array of drive items")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element::<RawItem>()? {
                    if items.len() == MAX_PAGE_ITEMS {
                        return Err(serde::de::Error::custom("too many items in one page"));
                    }
                    items.push(item);
                }
                Ok(BoundedItems(items))
            }
        }

        deserializer.deserialize_seq(Items(PhantomData))
    }
}

// --- From what Graph sends to the typed items ----------------------------------------------

/// Refuses the page because of the item `id`, logged so the fault can be found: the id only,
/// escaped and cut, since it may be the very thing that is not valid. Never the name.
fn refuse(id: &str, reason: &'static str) -> Error {
    let shown: String = id.chars().take(MAX_LOGGED_ID).collect();
    tracing::warn!(item = ?shown, reason, "a page of drive items was refused");
    Error::InvalidResponse { reason }
}

/// Text kept only when it is at most `cap` bytes.
fn capped(text: Option<String>, cap: usize) -> Option<String> {
    text.filter(|text| text.len() <= cap)
}

fn timestamp(text: Option<&str>) -> Option<Timestamp> {
    text.and_then(Timestamp::parse)
}

fn non_negative(value: Option<i64>) -> Option<u64> {
    value.and_then(|value| u64::try_from(value).ok())
}

/// What an item's `parentReference` says.
enum Parent {
    /// A parent that can be used.
    Usable(ParentReference),
    /// None, or one that cannot be used.
    Unusable(UnusableReason),
}

/// The parent of the item `id` of `drive`.
fn parent(id: &ItemId, raw: Option<RawParentReference>, drive: &DriveId) -> Parent {
    let Some(raw) = raw else {
        return Parent::Unusable(UnusableReason::NoParent);
    };
    let drive_id = match raw.drive_id.0.as_deref().map(DriveId::new) {
        None => None,
        Some(Ok(given)) if drive.same_drive(&given) => Some(given),
        Some(Ok(_)) => return Parent::Unusable(UnusableReason::OtherDrive),
        Some(Err(_)) => return Parent::Unusable(UnusableReason::InvalidParent),
    };
    match raw.id.0.as_deref().map(ItemId::new) {
        None => Parent::Unusable(UnusableReason::NoParent),
        Some(Err(_)) => Parent::Unusable(UnusableReason::InvalidParent),
        Some(Ok(parent)) if parent == *id => Parent::Unusable(UnusableReason::OwnParent),
        Some(Ok(parent)) => Parent::Usable(ParentReference {
            id: parent,
            drive_id,
            path: capped(raw.path.0, MAX_PATH_LEN),
        }),
    }
}

/// Text cut to at most `cap` bytes, on a character boundary.
fn cut(mut text: String, cap: usize) -> String {
    if text.len() > cap {
        let mut end = cap;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    text
}

/// The item `id`, which exists but cannot be used.
fn unusable(
    id: ItemId,
    reason: UnusableReason,
    name: Option<String>,
    parent: Option<ItemId>,
) -> ItemChange {
    tracing::warn!(
        item = id.as_str(),
        reason = reason.as_str(),
        "an item of the drive cannot be used; it is reported and not synced"
    );
    ItemChange::Unusable(UnusableItem {
        id,
        reason,
        name: name
            .filter(|name| !name.is_empty())
            .map(|name| cut(name, MAX_NAME_LEN)),
        parent,
    })
}

/// The kind an item's facets give, in [`ItemKind`]'s order (the root is handled first by
/// the caller).
fn kind(raw_remote: Facet<RawRemoteItem>, raw: KindFacets) -> ItemKind {
    if raw_remote.is_present() {
        let remote = raw_remote.content();
        let (drive_id, id, kind) = match remote {
            Some(remote) => {
                let kind = if remote.package.is_present() {
                    RemoteKind::Package
                } else if remote.folder.is_present() {
                    RemoteKind::Folder
                } else if remote.file.is_present() {
                    RemoteKind::File
                } else {
                    RemoteKind::Unknown
                };
                let drive_id = remote
                    .parent_reference
                    .0
                    .and_then(|parent| parent.drive_id.0)
                    .and_then(|text| DriveId::new(&text).ok());
                let id = remote.id.0.and_then(|text| ItemId::new(&text).ok());
                (drive_id, id, kind)
            }
            None => (None, None, RemoteKind::Unknown),
        };
        return ItemKind::Shortcut(RemoteTarget { drive_id, id, kind });
    }
    if raw.package.is_present() {
        return ItemKind::Package {
            package_type: capped(
                raw.package
                    .content()
                    .and_then(|package| package.package_type.0),
                MAX_SHORT_TEXT_LEN,
            ),
        };
    }
    if raw.folder.is_present() {
        return ItemKind::Folder {
            child_count: non_negative(raw.folder.content().and_then(|folder| folder.child_count.0)),
        };
    }
    if raw.file.is_present() {
        let file = raw.file.content();
        let (hash, mime_type) = match file {
            Some(file) => (
                file.hashes.0.and_then(|hashes| hashes.quick_xor_hash.0),
                file.mime_type.0,
            ),
            None => (None, None),
        };
        let hash = match hash {
            None => FileHash::Missing,
            Some(serde_json::Value::String(text)) => {
                QuickXorHash::parse(&text).map_or(FileHash::Malformed, FileHash::Known)
            }
            Some(_) => FileHash::Malformed,
        };
        return ItemKind::File {
            hash,
            mime_type: capped(mime_type, MAX_SHORT_TEXT_LEN),
        };
    }
    ItemKind::Unknown
}

struct KindFacets {
    package: Facet<RawPackage>,
    folder: Facet<RawFolder>,
    file: Facet<RawFile>,
}

/// One item of a page of `drive`, checked.
pub(crate) fn convert(raw: RawItem, drive: &DriveId) -> Result<ItemChange, Error> {
    let id = ItemId::new(&raw.id).map_err(|_| refuse(&raw.id, "an item id is not valid"))?;
    let is_root = raw.root.is_present();
    let parent = parent(&id, raw.parent_reference.0, drive);
    let facets = KindFacets {
        package: raw.package,
        folder: raw.folder,
        file: raw.file,
    };

    if matches!(parent, Parent::Unusable(UnusableReason::OtherDrive)) {
        if is_root {
            return Err(refuse(id.as_str(), "the root is of another drive"));
        }
        return Ok(unusable(id, UnusableReason::OtherDrive, raw.name.0, None));
    }
    if raw.deleted.is_present() {
        let kind = if is_root {
            ItemKind::Root
        } else {
            kind(raw.remote_item, facets)
        };
        return Ok(ItemChange::Deleted(DeletedItem {
            id,
            name: raw.name.0.and_then(|name| ItemName::new(&name).ok()),
            parent: match parent {
                Parent::Usable(parent) => Some(parent),
                Parent::Unusable(_) => None,
            },
            kind,
        }));
    }

    let name = raw.name.0;
    let (name, kind, parent) = if is_root {
        // A drive's root has no parent (a work drive's names only its drive, checked above),
        // and its name is only shown: neither can make the drive unusable.
        let name = name
            .and_then(|name| ItemName::new(&name).ok())
            .unwrap_or_else(|| ItemName(ROOT_NAME.to_owned()));
        (name, ItemKind::Root, None)
    } else {
        let checked = name.as_deref().map(ItemName::new);
        let (checked, parent) = match (checked, parent) {
            (Some(Ok(checked)), Parent::Usable(parent)) => (checked, parent),
            (Some(Ok(_)), Parent::Unusable(reason)) => {
                return Ok(unusable(id, reason, name, None));
            }
            (None | Some(Err(_)), parent) => {
                let parent = match parent {
                    Parent::Usable(parent) => Some(parent.id),
                    Parent::Unusable(_) => None,
                };
                return Ok(unusable(id, UnusableReason::Name, name, parent));
            }
        };
        let kind = kind(raw.remote_item, facets);
        if matches!(
            kind,
            ItemKind::File {
                hash: FileHash::Malformed,
                ..
            }
        ) {
            // The id only: names are file names, which stay out of logs above debug.
            tracing::warn!(
                item = id.as_str(),
                "Graph gave a quickXorHash that is not valid; the file's hash is unknown"
            );
        }
        (checked, kind, Some(parent))
    };
    let file_system = raw.file_system_info.0;
    let (created, modified) = match file_system {
        Some(info) => (
            timestamp(info.created_date_time.0.as_deref()),
            timestamp(info.last_modified_date_time.0.as_deref()),
        ),
        None => (None, None),
    };
    Ok(ItemChange::Present(DriveItem {
        id,
        name,
        parent,
        kind,
        size: non_negative(raw.size.0),
        etag: capped(raw.e_tag.0, MAX_TAG_LEN),
        ctag: capped(raw.c_tag.0, MAX_TAG_LEN),
        created,
        modified,
        last_modified: timestamp(raw.last_modified_date_time.0.as_deref()),
    }))
}

/// Every item of a page of `drive`, checked: refuses the page when an item's id is not valid, and
/// when the page leaves the drive with two roots or with its root deleted.
pub(crate) fn convert_all(raw: Vec<RawItem>, drive: &DriveId) -> Result<Vec<ItemChange>, Error> {
    let items = raw
        .into_iter()
        .map(|raw| convert(raw, drive))
        .collect::<Result<Vec<_>, _>>()?;
    let is_root = |item: &ItemChange| {
        matches!(
            item,
            ItemChange::Present(DriveItem {
                kind: ItemKind::Root,
                ..
            }) | ItemChange::Deleted(DeletedItem {
                kind: ItemKind::Root,
                ..
            })
        )
    };
    // What the page ends with for every item it calls a root: the last entry counts.
    let mut roots: BTreeMap<&ItemId, &ItemChange> = items
        .iter()
        .filter(|item| is_root(item))
        .map(|item| (item.id(), item))
        .collect();
    if roots.is_empty() {
        return Ok(items);
    }
    for item in &items {
        if let Some(last) = roots.get_mut(item.id()) {
            *last = item;
        }
    }
    let mut present = roots
        .iter()
        .filter(|(_, last)| !matches!(last, ItemChange::Deleted(_)));
    match (present.next(), present.next()) {
        (Some(_), Some((second, _))) => {
            return Err(refuse(second.as_str(), "a page names two different roots"));
        }
        (None, _) => {
            let deleted = roots.keys().next().map_or("", |id| id.as_str());
            return Err(refuse(deleted, "the drive's root was reported deleted"));
        }
        (Some(_), None) => {}
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drive() -> DriveId {
        DriveId::new("0a1b2c3d4e5f6a7b").unwrap()
    }

    fn one(json: &str) -> Result<ItemChange, Error> {
        let raw: RawItem = serde_json::from_str(json).unwrap();
        convert(raw, &drive())
    }

    fn reason(result: Result<ItemChange, Error>) -> &'static str {
        match result {
            Err(Error::InvalidResponse { reason }) => reason,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ids_are_visible_ascii_and_never_dot_segments() {
        assert!(ItemId::new("A1B2C3D4E5F6A7B!101").is_ok());
        assert!(ItemId::new("01BYE5RZ6QN3ZWBTUFOFD3GSPGOHDJD36K").is_ok());
        assert!(ItemId::new(&"a".repeat(MAX_ID_LEN)).is_ok());
        for bad in ["", ".", "..", " x", "a b", "a\0b", "é", "a\nb"] {
            assert!(ItemId::new(bad).is_err(), "{bad:?}");
            assert!(DriveId::new(bad).is_err(), "{bad:?}");
        }
        assert!(ItemId::new(&"a".repeat(MAX_ID_LEN + 1)).is_err());
        assert!(ItemId::new("...").is_ok());
    }

    #[test]
    fn personal_drive_ids_compare_in_canonical_form() {
        let drive = drive();
        for same in ["0a1b2c3d4e5f6a7b", "A1B2C3D4E5F6A7B", "0A1B2C3D4E5F6A7B"] {
            assert!(drive.same_drive(&DriveId::new(same).unwrap()), "{same}");
        }
        for other in [
            "1a1b2c3d4e5f6a7b",
            "b!0a1b2c3d4e5f6a7b",
            "00a1b2c3d4e5f6a7b",
        ] {
            assert!(!drive.same_drive(&DriveId::new(other).unwrap()), "{other}");
        }
        let work = DriveId::new("b!AbC").unwrap();
        assert!(work.same_drive(&DriveId::new("b!AbC").unwrap()));
        assert!(!work.same_drive(&DriveId::new("b!abc").unwrap()));
    }

    #[test]
    fn names_refuse_only_what_no_side_can_hold() {
        for good in ["a", "..", ".", " lead", "naïve ☃.txt", "a\\b", "a:b"] {
            assert!(ItemName::new(good).is_ok(), "{good:?}");
        }
        assert!(ItemName::new(&"é".repeat(MAX_NAME_LEN / 2)).is_ok());
        for bad in ["", "a/b", "/", "a\0b"] {
            assert!(ItemName::new(bad).is_err(), "{bad:?}");
        }
        assert!(ItemName::new(&"a".repeat(MAX_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn a_file_with_every_field() {
        let item = one(r#"{
            "id": "A1B2C3D4E5F6A7B!103",
            "name": "report.pdf",
            "size": 12345,
            "eTag": "aQTFCMkMzRDRFNUY2QTdCITEwMy4w",
            "cTag": "aYzpBMUIyQzNENEU1RjZBN0IhMTAzLjI1Nw",
            "lastModifiedDateTime": "2026-11-02T08:30:00.123Z",
            "fileSystemInfo": {
                "createdDateTime": "2026-11-01T08:00:00Z",
                "lastModifiedDateTime": "2026-11-02T08:29:59Z"
            },
            "parentReference": {"driveId": "A1B2C3D4E5F6A7B", "driveType": "personal", "id": "A1B2C3D4E5F6A7B!101", "path": "/drive/root:"},
            "file": {"mimeType": "application/pdf", "hashes": {"quickXorHash": "AAAAAAAAAAAAAAAAAAAAAAAAAAA=", "sha1Hash": "X"}},
            "@microsoft.graph.downloadUrl": "https://example.invalid/secret",
            "unknownFacet": {"deep": [1, 2, {"x": null}]}
        }"#)
        .unwrap();
        let ItemChange::Present(item) = item else {
            panic!("{item:?}");
        };
        assert_eq!(item.id.as_str(), "A1B2C3D4E5F6A7B!103");
        assert_eq!(item.name.as_str(), "report.pdf");
        assert_eq!(item.size, Some(12345));
        let parent = item.parent.unwrap();
        assert_eq!(parent.id.as_str(), "A1B2C3D4E5F6A7B!101");
        assert_eq!(parent.path.as_deref(), Some("/drive/root:"));
        assert_eq!(
            item.kind,
            ItemKind::File {
                hash: FileHash::Known(QuickXorHash::from_bytes([0; 20])),
                mime_type: Some("application/pdf".to_owned()),
            }
        );
        assert_eq!(
            item.last_modified.map(Timestamp::unix_millis),
            Timestamp::parse("2026-11-02T08:30:00.123Z").map(Timestamp::unix_millis)
        );
        assert!(item.created.is_some() && item.modified.is_some());
        assert!(item.etag.is_some() && item.ctag.is_some());
    }

    #[test]
    fn malformed_optional_fields_are_unknown() {
        let item = one(r#"{
            "id": "A1B2C3D4E5F6A7B!103",
            "name": "x",
            "size": -1,
            "eTag": 5,
            "cTag": null,
            "lastModifiedDateTime": "yesterday",
            "fileSystemInfo": "not an object",
            "parentReference": {"id": "A1B2C3D4E5F6A7B!101", "path": 7},
            "file": {"hashes": {"quickXorHash": "not base64"}, "mimeType": ["x"]}
        }"#)
        .unwrap();
        let ItemChange::Present(item) = item else {
            panic!("{item:?}");
        };
        assert_eq!(item.size, None);
        assert_eq!(item.etag, None);
        assert_eq!(item.ctag, None);
        assert_eq!(item.last_modified, None);
        assert_eq!(item.created, None);
        assert_eq!(item.parent.unwrap().path, None);
        assert_eq!(
            item.kind,
            ItemKind::File {
                hash: FileHash::Malformed,
                mime_type: None
            }
        );
    }

    /// A facet is an object. Anything else in its place says nothing: `false` must not delete an
    /// item, make it the root, or make a file a folder.
    #[test]
    fn a_facet_that_is_no_object_does_not_count() {
        for value in [
            "false",
            "true",
            "0",
            "1",
            "\"\"",
            "\"deleted\"",
            "[]",
            "null",
        ] {
            let json = format!(
                r#"{{"id":"i","name":"x","parentReference":{{"id":"p"}},"file":{{}},"deleted":{value},"root":{value},"folder":{value},"package":{value},"remoteItem":{value}}}"#
            );
            let ItemChange::Present(item) = one(&json).unwrap() else {
                panic!("{json}");
            };
            assert!(matches!(item.kind, ItemKind::File { .. }), "{json}");
        }
        // Without any facet it is kept, and never synced.
        let ItemChange::Present(item) =
            one(r#"{"id":"i","name":"x","parentReference":{"id":"p"},"file":true}"#).unwrap()
        else {
            panic!();
        };
        assert_eq!(item.kind, ItemKind::Unknown);
    }

    #[test]
    fn a_hash_is_known_missing_or_malformed() {
        let hash = |file: &str| match one(&format!(
            r#"{{"id":"i","name":"x","parentReference":{{"id":"p"}},"file":{file}}}"#
        ))
        .unwrap()
        {
            ItemChange::Present(DriveItem {
                kind: ItemKind::File { hash, .. },
                ..
            }) => hash,
            other => panic!("{other:?}"),
        };
        let zero = QuickXorHash::from_bytes([0; 20]);
        assert_eq!(
            hash(r#"{"hashes":{"quickXorHash":"AAAAAAAAAAAAAAAAAAAAAAAAAAA="}}"#),
            FileHash::Known(zero)
        );
        assert_eq!(hash("{}"), FileHash::Missing);
        assert_eq!(hash(r#"{"hashes":{}}"#), FileHash::Missing);
        assert_eq!(
            hash(r#"{"hashes":{"quickXorHash":null}}"#),
            FileHash::Missing
        );
        assert_eq!(hash(r#"{"hashes":{"sha1Hash":"X"}}"#), FileHash::Missing);
        for malformed in [
            r#""""#,
            r#""AAAAAAAAAAAAAAAAAAAAAAAAAAA""#,
            r#""AAAAAAAAAAAAAAAAAAAAAAAAAAA==""#,
            r#""AAAAAAAAAAAAAAAAAAAAAAAAAAB=""#,
            r#""aGVsbG8gd29ybGQgMDEyMzQ1Njc4OQ==""#,
            "7",
            "[]",
        ] {
            assert_eq!(
                hash(&format!(r#"{{"hashes":{{"quickXorHash":{malformed}}}}}"#)),
                FileHash::Malformed,
                "{malformed}"
            );
        }
        assert_eq!(FileHash::Known(zero).known(), Some(zero));
        assert_eq!(FileHash::Missing.known(), None);
        assert_eq!(FileHash::Malformed.known(), None);
    }

    #[test]
    fn facets_decide_the_kind_in_order() {
        let kind = |facets: &str| match one(&format!(
            r#"{{"id":"i","name":"x","parentReference":{{"id":"p"}}{facets}}}"#
        ))
        .unwrap()
        {
            ItemChange::Present(item) => item.kind,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            kind(r#","folder":{"childCount":3}"#),
            ItemKind::Folder {
                child_count: Some(3)
            }
        );
        assert_eq!(
            kind(r#","folder":{"childCount":-3}"#),
            ItemKind::Folder { child_count: None }
        );
        assert_eq!(
            kind(r#","package":{"type":"oneNote"},"folder":{}"#),
            ItemKind::Package {
                package_type: Some("oneNote".to_owned())
            }
        );
        assert_eq!(kind(r#","folder":null,"file":null"#), ItemKind::Unknown);
        assert_eq!(kind(""), ItemKind::Unknown);
        assert_eq!(
            kind(
                r#","folder":{"childCount":1},"remoteItem":{"id":"F00DF00DF00DF00D!5","folder":{"childCount":9},"parentReference":{"driveId":"f00df00df00df00d","driveType":"personal"}}"#
            ),
            ItemKind::Shortcut(RemoteTarget {
                drive_id: Some(DriveId::new("f00df00df00df00d").unwrap()),
                id: Some(ItemId::new("F00DF00DF00DF00D!5").unwrap()),
                kind: RemoteKind::Folder,
            })
        );
        assert_eq!(
            kind(r#","remoteItem":{}"#),
            ItemKind::Shortcut(RemoteTarget {
                drive_id: None,
                id: None,
                kind: RemoteKind::Unknown
            })
        );
    }

    #[test]
    fn the_root_has_no_parent() {
        let ItemChange::Present(root) = one(
            r#"{"id":"01ROOT","name":"root","root":{},"folder":{"childCount":2},"parentReference":{"driveId":"0a1b2c3d4e5f6a7b","driveType":"personal"}}"#,
        )
        .unwrap() else {
            panic!();
        };
        assert_eq!(root.kind, ItemKind::Root);
        assert_eq!(root.parent, None);
    }

    /// The root is judged by what the whole page says of it.
    #[test]
    fn a_page_ends_with_one_root_or_says_nothing_of_it() {
        const HERE: &str = r#"{"id":"r","name":"root","root":{}}"#;
        const GONE: &str = r#"{"id":"r","root":{},"deleted":{}}"#;
        const GONE_BY_ID: &str = r#"{"id":"r","deleted":{}}"#;
        const OTHER: &str = r#"{"id":"s","name":"root","root":{}}"#;
        let deleted = Some("the drive's root was reported deleted");
        let two = Some("a page names two different roots");
        for (page, expected) in [
            (&[][..], None),
            (&[HERE, HERE], None),
            (&[GONE, HERE], None),
            (&[GONE_BY_ID, HERE], None),
            // Only the database knows that this one was the root.
            (&[GONE_BY_ID], None),
            (&[GONE], deleted),
            (&[HERE, GONE], deleted),
            (&[HERE, GONE_BY_ID], deleted),
            (&[HERE, OTHER], two),
            // Replaced: the database asks for a full enumeration.
            (&[GONE, OTHER], None),
            (&[HERE, OTHER, GONE], None),
        ] {
            let raw: Vec<RawItem> = page
                .iter()
                .map(|item| serde_json::from_str(item).unwrap())
                .collect();
            let found = match convert_all(raw, &drive()) {
                Ok(items) => {
                    assert_eq!(items.len(), page.len());
                    None
                }
                Err(Error::InvalidResponse { reason }) => Some(reason),
                Err(error) => panic!("{error}"),
            };
            assert_eq!(found, expected, "{page:?}");
        }
    }

    #[test]
    fn deleted_items_need_only_an_id() {
        // A work drive's shape: no name, no size, no cTag.
        let ItemChange::Deleted(item) = one(
            r#"{"id":"01GONE","deleted":{"state":"deleted"},"parentReference":{"driveId":"0a1b2c3d4e5f6a7b","driveType":"personal","id":"01PARENT"},"file":{}}"#,
        )
        .unwrap() else {
            panic!();
        };
        assert_eq!(item.name, None);
        assert_eq!(item.parent.unwrap().id.as_str(), "01PARENT");
        assert!(matches!(item.kind, ItemKind::File { .. }));
        // A name that could not be a present item's is dropped, not the page.
        let ItemChange::Deleted(item) =
            one(r#"{"id":"01GONE","deleted":{},"name":"a/b"}"#).unwrap()
        else {
            panic!();
        };
        assert_eq!(item.name, None);
        assert_eq!(item.parent, None);
        assert_eq!(item.kind, ItemKind::Unknown);
    }

    #[test]
    fn what_leaves_no_safe_reading_refuses_the_page() {
        for (json, expected) in [
            (r#"{"id":"","name":"x"}"#, "an item id is not valid"),
            (r#"{"id":"..","name":"x"}"#, "an item id is not valid"),
            (
                r#"{"id":"i","name":"root","root":{},"parentReference":{"driveId":"b!other"}}"#,
                "the root is of another drive",
            ),
        ] {
            assert_eq!(reason(one(json)), expected, "{json}");
        }
    }

    /// An item Graph says is another drive's is not used for anything, and stops nothing. Whose
    /// deletion it is when it says deleted is not known either.
    #[test]
    fn an_item_of_another_drive_is_unusable() {
        for json in [
            r#"{"id":"i","name":"x","file":{},"parentReference":{"id":"p","driveId":"ffffffffffffffff"}}"#,
            r#"{"id":"i","name":"x","deleted":{},"parentReference":{"id":"p","driveId":"b!other"}}"#,
        ] {
            assert_eq!(
                one(json).unwrap(),
                ItemChange::Unusable(UnusableItem {
                    id: ItemId::new("i").unwrap(),
                    reason: UnusableReason::OtherDrive,
                    name: Some("x".to_owned()),
                    parent: None,
                }),
                "{json}"
            );
        }
    }

    /// One item with a name or a parent no tree can hold is handed on as such, not dropped and
    /// not a reason to refuse the others on its page.
    #[test]
    fn an_item_with_an_unusable_name_or_parent_is_handed_on_as_unusable() {
        let long = "é".repeat(MAX_NAME_LEN);
        let long_json = format!(r#"{{"id":"i","name":"{long}","parentReference":{{"id":"p"}}}}"#);
        for (json, reason, name, parent) in [
            (
                r#"{"id":"i","parentReference":{"id":"p"}}"#,
                UnusableReason::Name,
                None,
                Some("p"),
            ),
            (
                r#"{"id":"i","name":7,"parentReference":{"id":"p"}}"#,
                UnusableReason::Name,
                None,
                Some("p"),
            ),
            (
                r#"{"id":"i","name":"","parentReference":{"id":"p"}}"#,
                UnusableReason::Name,
                None,
                Some("p"),
            ),
            (
                r#"{"id":"i","name":"a/b","folder":{},"parentReference":{"id":"p"}}"#,
                UnusableReason::Name,
                Some("a/b"),
                Some("p"),
            ),
            (
                r#"{"id":"i","name":"a\u0000b","parentReference":{"id":"p"}}"#,
                UnusableReason::Name,
                Some("a\0b"),
                Some("p"),
            ),
            (
                &long_json,
                UnusableReason::Name,
                Some(&long[..MAX_NAME_LEN]),
                Some("p"),
            ),
            (
                r#"{"id":"i","name":"a/b"}"#,
                UnusableReason::Name,
                Some("a/b"),
                None,
            ),
            (
                r#"{"id":"i","name":"x"}"#,
                UnusableReason::NoParent,
                Some("x"),
                None,
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"driveId":"0a1b2c3d4e5f6a7b"}}"#,
                UnusableReason::NoParent,
                Some("x"),
                None,
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":7}}"#,
                UnusableReason::NoParent,
                Some("x"),
                None,
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":"p x"}}"#,
                UnusableReason::InvalidParent,
                Some("x"),
                None,
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":"p","driveId":"a b"}}"#,
                UnusableReason::InvalidParent,
                Some("x"),
                None,
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":"i"}}"#,
                UnusableReason::OwnParent,
                Some("x"),
                None,
            ),
        ] {
            assert_eq!(
                one(json).unwrap(),
                ItemChange::Unusable(UnusableItem {
                    id: ItemId::new("i").unwrap(),
                    reason,
                    name: name.map(str::to_owned),
                    parent: parent.map(|parent| ItemId::new(parent).unwrap()),
                }),
                "{json}"
            );
        }
    }

    #[test]
    fn a_deleted_items_unusable_parent_counts_as_absent() {
        for parent in [
            r#"{"id":"p x"}"#,
            r#"{"id":"i"}"#,
            r#"{"id":"p","driveId":"a b"}"#,
        ] {
            let json = format!(r#"{{"id":"i","deleted":{{}},"parentReference":{parent}}}"#);
            let ItemChange::Deleted(item) = one(&json).unwrap() else {
                panic!("{json}");
            };
            assert_eq!(item.parent, None, "{json}");
        }
    }

    #[test]
    fn the_roots_name_and_parent_are_not_checked() {
        for fields in [
            "",
            r#","name":null"#,
            r#","name":"a/b""#,
            r#","name":"root","parentReference":{"id":"01ROOT"}"#,
            r#","name":"root","parentReference":{"id":"p x"}"#,
            r#","name":"root","parentReference":{"id":"p","driveId":"a b"}"#,
        ] {
            let ItemChange::Present(root) =
                one(&format!(r#"{{"id":"01ROOT","root":{{}}{fields}}}"#)).unwrap()
            else {
                panic!("{fields}");
            };
            assert_eq!(root.kind, ItemKind::Root, "{fields}");
            assert_eq!(root.name.as_str(), "root", "{fields}");
            assert_eq!(root.parent, None, "{fields}");
        }
    }

    #[test]
    fn a_page_has_one_root_that_is_never_deleted() {
        let raw = |json: &str| -> Vec<RawItem> { serde_json::from_str(json).unwrap() };
        assert!(
            convert_all(
                raw(r#"[{"id":"r","name":"root","root":{}},{"id":"r","name":"root","root":{}}]"#),
                &drive()
            )
            .is_ok()
        );
        assert!(matches!(
            convert_all(
                raw(r#"[{"id":"r","name":"root","root":{}},{"id":"s","name":"root","root":{}}]"#),
                &drive()
            ),
            Err(Error::InvalidResponse {
                reason: "a page names two different roots"
            })
        ));
        assert!(matches!(
            convert_all(
                raw(r#"[{"id":"r","name":"root","root":{}},{"id":"r","deleted":{}}]"#),
                &drive()
            ),
            Err(Error::InvalidResponse {
                reason: "the drive's root was reported deleted"
            })
        ));
    }

    #[test]
    fn a_page_holds_at_most_the_item_limit() {
        let item = r#"{"id":"i","deleted":{}}"#;
        let json = |count: usize| format!("[{}]", vec![item; count].join(","));
        assert_eq!(
            serde_json::from_str::<BoundedItems>(&json(MAX_PAGE_ITEMS))
                .unwrap()
                .0
                .len(),
            MAX_PAGE_ITEMS
        );
        assert!(serde_json::from_str::<BoundedItems>(&json(MAX_PAGE_ITEMS + 1)).is_err());
    }
}
