//! The values kept in the database and handed to and from it.

use crate::ids::{DeltaLink, ItemId};

/// The hash a drive reports for file content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HashKind {
    /// OneDrive's `QuickXorHash`, as Graph's `quickXorHash` (base64).
    QuickXor,
}

impl HashKind {
    pub(crate) fn as_sql(self) -> &'static str {
        match self {
            Self::QuickXor => "quick_xor",
        }
    }

    pub(crate) fn from_sql(text: &str) -> Option<Self> {
        match text {
            "quick_xor" => Some(Self::QuickXor),
            _ => None,
        }
    }
}

/// Why a full enumeration is running again, from what the provider said when it refused the
/// delta link (Graph's resync codes). Kept until the engine has compared the enumeration with
/// its base ([`Store::clear_resync`](crate::Store::clear_resync)), so a crash in between
/// still knows how careful to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ResyncKind {
    /// The provider's state can be trusted for what was synced before
    /// (`resyncChangesApplyDifferences`): local changes it does not know are uploaded.
    ApplyDifferences,
    /// The provider may be behind (`resyncChangesUploadDifferences`, or a `410 Gone` that does
    /// not say): what it did not list is uploaded, and differing files keep both copies. The
    /// more careful of the two; a resync that does not say which is this one.
    UploadDifferences,
}

impl ResyncKind {
    pub(crate) fn as_sql(self) -> &'static str {
        match self {
            Self::ApplyDifferences => "apply_differences",
            Self::UploadDifferences => "upload_differences",
        }
    }

    pub(crate) fn from_sql(text: &str) -> Option<Self> {
        match text {
            "apply_differences" => Some(Self::ApplyDifferences),
            "upload_differences" => Some(Self::UploadDifferences),
            _ => None,
        }
    }
}

/// What a remote item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ItemKind {
    /// The drive's root folder (Graph's `root` facet).
    Root,
    /// A folder.
    Folder,
    /// A file.
    File,
    /// A package (Graph's `package` facet, such as a `OneNote` notebook): shown by the provider
    /// as one item, it is neither synced as a file nor entered as a folder.
    Package,
    /// An item standing for an item of another drive (Graph's `remoteItem` facet: a shared
    /// folder the user added to their OneDrive). Its content is not in this drive's change feed;
    /// kept so the tree is whole, neither a file nor a folder here.
    Shortcut,
    /// An item with none of the facets this version knows. Kept so the page stays whole; never
    /// synced.
    Unknown,
}

impl ItemKind {
    pub(crate) fn as_sql(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Folder => "folder",
            Self::File => "file",
            Self::Package => "package",
            Self::Shortcut => "shortcut",
            Self::Unknown => "unknown",
        }
    }

    pub(crate) fn from_sql(text: &str) -> Option<Self> {
        match text {
            "root" => Some(Self::Root),
            "folder" => Some(Self::Folder),
            "file" => Some(Self::File),
            "package" => Some(Self::Package),
            "shortcut" => Some(Self::Shortcut),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Whether a remote item exists, as far as the provider has said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemState {
    /// It exists.
    Present,
    /// The provider reported it deleted (Graph's `deleted` facet). The row is a tombstone
    /// keeping its last known name, parent and content.
    Deleted,
    /// A full enumeration (a resync) did not list it: the provider no longer has it, but never
    /// said so. The engine treats it with the same safety limits as a deletion.
    Missing,
}

impl ItemState {
    pub(crate) fn from_sql(text: &str) -> Option<Self> {
        match text {
            "present" => Some(Self::Present),
            "deleted" => Some(Self::Deleted),
            "missing" => Some(Self::Missing),
            _ => None,
        }
    }
}

/// An item as the provider describes it now: one entry of a delta page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// Its id.
    pub id: ItemId,
    /// Its parent folder's id; `None` only for the root.
    pub parent: Option<ItemId>,
    /// Its name as the provider has it, unchanged: the local side decides what Linux can hold
    /// (ARCHITECTURE §6, "Names one side cannot hold").
    pub name: String,
    /// What it is.
    pub kind: ItemKind,
    /// Its size in bytes (for a folder, what the provider reports, which the tree does not
    /// use: sizes are summed from the files).
    pub size: Option<u64>,
    /// Its content hash in the drive's [`HashKind`], as the provider writes it.
    pub hash: Option<String>,
    /// Graph's `eTag`: changes with the item's metadata or content.
    pub etag: Option<String>,
    /// Graph's `cTag`: changes with the item's content.
    pub ctag: Option<String>,
    /// The file system time the provider reports (`fileSystemInfo.lastModifiedDateTime`), in
    /// milliseconds since 1970.
    pub modified_ms: Option<i64>,
}

/// An item the provider reports deleted. Work drives may leave out its name or parent.
///
/// When the sequence completes, everything the database still has under it is deleted with it
/// (a personal drive reports only the folder), except what the sequence listed itself, in any
/// order (an item moved out, or listed as present), and what is below that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tombstone {
    /// Its id.
    pub id: ItemId,
    /// Its parent when it was deleted, when the provider says.
    pub parent: Option<ItemId>,
    /// Its name, when the provider says.
    pub name: Option<String>,
    /// What it was, when the provider says.
    pub kind: Option<ItemKind>,
}

/// One entry of a delta page: the item's latest state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaItem {
    /// The item exists as described.
    Present(RemoteEntry),
    /// The item was deleted.
    Deleted(Tombstone),
}

impl DeltaItem {
    /// The item's id.
    #[must_use]
    pub fn id(&self) -> &ItemId {
        match self {
            Self::Present(entry) => &entry.id,
            Self::Deleted(tombstone) => &tombstone.id,
        }
    }
}

/// Where a page leaves the change sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageLink {
    /// More pages follow (Graph's `@odata.nextLink`).
    Next(DeltaLink),
    /// The sequence is complete; this link asks for the changes after it (Graph's
    /// `@odata.deltaLink`).
    Final(DeltaLink),
}

/// One page of the provider's change feed, applied as a whole or not at all, together with
/// its link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaPage {
    /// The items, in the provider's order; an id listed twice keeps its last state.
    pub items: Vec<DeltaItem>,
    /// Where the sequence goes on.
    pub link: PageLink,
}

/// What to fetch next for a drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cursor {
    /// A full enumeration from the start (Graph's `/root/delta` without a token): the first
    /// one, or after a resync. When it completes, items it did not list become
    /// [`ItemState::Missing`].
    Start,
    /// The next page of the sequence in progress.
    Resume(DeltaLink),
    /// The changes since the last complete sequence.
    Changes(DeltaLink),
}

/// What applying a page did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Applied {
    /// Items written as present.
    pub present: usize,
    /// Items written as deleted: the page's tombstones and, on a sequence's last page, the
    /// present items below the sequence's deleted folders.
    pub deleted: usize,
    /// Items a completed full enumeration did not list, now [`ItemState::Missing`].
    pub missing: usize,
    /// Whether this page completed a sequence: the tree now describes the whole drive.
    pub completed: bool,
    /// The drive's tree revision after the page.
    pub revision: u64,
}

/// A remote item as the database keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteItem {
    /// Its id.
    pub id: ItemId,
    /// Its parent's id (for a tombstone, the last known one).
    pub parent: Option<ItemId>,
    /// Its name; `None` only for a tombstone whose name was never known.
    pub name: Option<String>,
    /// What it is; `None` only for a tombstone of an item never seen whole.
    pub kind: Option<ItemKind>,
    /// Its size in bytes.
    pub size: Option<u64>,
    /// Its content hash.
    pub hash: Option<String>,
    /// Graph's `eTag`.
    pub etag: Option<String>,
    /// Graph's `cTag`.
    pub ctag: Option<String>,
    /// Its file system time, milliseconds since 1970.
    pub modified_ms: Option<i64>,
    /// Whether it exists.
    pub state: ItemState,
}
