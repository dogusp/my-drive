//! Drive items as Graph describes them (`driveItem`), read from listing and delta pages
//! (ARCHITECTURE §5, "Reading the drive").
//!
//! The reader is tolerant where Graph varies and strict where a mistake could cost a file:
//!
//! - Unknown fields are ignored, and an optional field that is missing, `null` or of another
//!   type than documented counts as absent (a malformed `size` is an unknown size, a malformed
//!   `quickXorHash` an unknown hash).
//! - What the tree is built from is required and checked, or the whole page is refused
//!   ([`Error::InvalidResponse`], nothing of it is used): every item's id; a present item's
//!   name (non-empty, no `/`, no NUL, at most [`MAX_NAME_LEN`] bytes) and, unless it is the
//!   root, its parent's id; that the item belongs to the drive asked for; that a page names at
//!   most one root and never reports the root deleted. An item is never dropped on its own: a
//!   page missing one would make it look deleted once a full enumeration ends.
//! - Memory is bounded: a page's body is capped before it is read
//!   ([`PAGE_BODY_CAP`](crate::listing::PAGE_BODY_CAP)) and a page holds at most
//!   [`MAX_PAGE_ITEMS`] items, counted while it is read, so a hostile server can make a page
//!   fail but not allocate without bound. No value read here is ever indexed or unwrapped.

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

/// The longest `eTag` or `cTag` kept, in bytes; a longer one is treated as absent.
const MAX_TAG_LEN: usize = 1024;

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
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemName(String);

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
    /// item of another drive refuses the page).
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

/// One entry of a delta page: an item's latest state. The same id may appear more than once
/// in a sequence; the last one counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemChange {
    /// The item exists as described.
    Present(DriveItem),
    /// The item was deleted.
    Deleted(DeletedItem),
}

impl ItemChange {
    /// The item's id.
    #[must_use]
    pub fn id(&self) -> &ItemId {
        match self {
            Self::Present(item) => &item.id,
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

/// A facet: its presence is what counts (`null` is absence); its content is read leniently.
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
        if value.is_null() {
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

fn refuse(reason: &'static str) -> Error {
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

/// The parent of an item of `drive`: refuses one in another drive or with an invalid id;
/// `None` when Graph gave no parent id.
fn parent(
    raw: Option<RawParentReference>,
    drive: &DriveId,
) -> Result<Option<ParentReference>, Error> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let drive_id = match raw.drive_id.0 {
        Some(text) => {
            let id = DriveId::new(&text)
                .map_err(|_| refuse("an item's parent drive id is not valid"))?;
            if !drive.same_drive(&id) {
                return Err(refuse(
                    "an item belongs to another drive than the one asked for",
                ));
            }
            Some(id)
        }
        None => None,
    };
    let Some(id) = raw.id.0 else {
        return Ok(None);
    };
    let id = ItemId::new(&id).map_err(|_| refuse("an item's parent id is not valid"))?;
    Ok(Some(ParentReference {
        id,
        drive_id,
        path: capped(raw.path.0, MAX_PATH_LEN),
    }))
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
    let id = ItemId::new(&raw.id).map_err(|_| refuse("an item id is not valid"))?;
    let is_root = raw.root.is_present();
    let parent = parent(raw.parent_reference.0, drive)?;
    if parent.as_ref().is_some_and(|parent| parent.id == id) {
        return Err(refuse("an item is its own parent"));
    }
    let facets = KindFacets {
        package: raw.package,
        folder: raw.folder,
        file: raw.file,
    };

    if raw.deleted.is_present() {
        if is_root {
            return Err(refuse("the drive's root was reported deleted"));
        }
        let kind = kind(raw.remote_item, facets);
        return Ok(ItemChange::Deleted(DeletedItem {
            id,
            name: raw.name.0.and_then(|name| ItemName::new(&name).ok()),
            parent,
            kind,
        }));
    }

    let name = raw.name.0.ok_or(refuse("an item has no name"))?;
    let name = ItemName::new(&name)
        .map_err(|_| refuse("an item's name is empty, too long, or holds `/` or NUL"))?;
    let (kind, parent) = if is_root {
        // A work drive's root carries a `parentReference` naming only its drive, checked
        // above; the root has no parent.
        (ItemKind::Root, None)
    } else {
        let parent = parent.ok_or(refuse("an item has no parent"))?;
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
        (kind, Some(parent))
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

/// Every item of a page of `drive`, checked: refuses the page when one item is invalid, when
/// it names two roots, or when it reports the root deleted.
pub(crate) fn convert_all(raw: Vec<RawItem>, drive: &DriveId) -> Result<Vec<ItemChange>, Error> {
    let mut root: Option<ItemId> = None;
    let mut items = Vec::with_capacity(raw.len());
    for raw in raw {
        let item = convert(raw, drive)?;
        if let ItemChange::Present(DriveItem {
            id,
            kind: ItemKind::Root,
            ..
        }) = &item
        {
            match &root {
                Some(known) if known != id => {
                    return Err(refuse("a page names two different roots"));
                }
                _ => root = Some(id.clone()),
            }
        }
        items.push(item);
    }
    // The root listed present and then deleted in the same page is the root deleted.
    if let Some(root) = &root
        && items
            .iter()
            .any(|item| matches!(item, ItemChange::Deleted(deleted) if &deleted.id == root))
    {
        return Err(refuse("the drive's root was reported deleted"));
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
        // A file facet of another shape is still a file.
        let ItemChange::Present(item) =
            one(r#"{"id":"i","name":"x","parentReference":{"id":"p"},"file":true}"#).unwrap()
        else {
            panic!();
        };
        assert!(matches!(item.kind, ItemKind::File { .. }));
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
            ItemChange::Deleted(item) => panic!("{item:?}"),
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
    fn the_root_has_no_parent_and_cannot_be_deleted() {
        let ItemChange::Present(root) = one(
            r#"{"id":"01ROOT","name":"root","root":{},"folder":{"childCount":2},"parentReference":{"driveId":"0a1b2c3d4e5f6a7b","driveType":"personal"}}"#,
        )
        .unwrap() else {
            panic!();
        };
        assert_eq!(root.kind, ItemKind::Root);
        assert_eq!(root.parent, None);
        assert_eq!(
            reason(one(r#"{"id":"01ROOT","root":{},"deleted":{}}"#)),
            "the drive's root was reported deleted"
        );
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
    fn what_the_tree_needs_refuses_the_page() {
        for (json, expected) in [
            (r#"{"id":"","name":"x"}"#, "an item id is not valid"),
            (r#"{"id":"..","name":"x"}"#, "an item id is not valid"),
            (
                r#"{"id":"i","parentReference":{"id":"p"}}"#,
                "an item has no name",
            ),
            (
                r#"{"id":"i","name":"a/b","parentReference":{"id":"p"}}"#,
                "an item's name is empty, too long, or holds `/` or NUL",
            ),
            (
                r#"{"id":"i","name":"a\u0000b","parentReference":{"id":"p"}}"#,
                "an item's name is empty, too long, or holds `/` or NUL",
            ),
            (r#"{"id":"i","name":"x"}"#, "an item has no parent"),
            (
                r#"{"id":"i","name":"x","parentReference":{"driveId":"0a1b2c3d4e5f6a7b"}}"#,
                "an item has no parent",
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":"i"}}"#,
                "an item is its own parent",
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":"p x"}}"#,
                "an item's parent id is not valid",
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":"p","driveId":"ffffffffffffffff"}}"#,
                "an item belongs to another drive than the one asked for",
            ),
            (
                r#"{"id":"i","deleted":{},"parentReference":{"id":"p","driveId":"b!other"}}"#,
                "an item belongs to another drive than the one asked for",
            ),
            (
                r#"{"id":"i","name":"x","parentReference":{"id":"p","driveId":"a b"}}"#,
                "an item's parent drive id is not valid",
            ),
        ] {
            assert_eq!(reason(one(json)), expected, "{json}");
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
