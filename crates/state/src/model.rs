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
    /// An item whose name or parent the provider gives in a way no tree can hold
    /// ([`UnusableItem`]). It exists, so it is never missing; it and everything below it have no
    /// path, are reported ([`Outline::held_back`](crate::Outline::held_back)) and never synced.
    Unusable(UnusableReason),
}

/// Why an item that exists cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UnusableReason {
    /// It has no name, or one the provider's own rules make impossible.
    Name,
    /// It names no parent, and it is not the root.
    NoParent,
    /// Its parent's id is not an id.
    InvalidParent,
    /// It is its own parent.
    OwnParent,
    /// The provider says it belongs to another drive than the one asked for.
    OtherDrive,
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
            Self::Unusable(UnusableReason::Name) => "unusable_name",
            Self::Unusable(UnusableReason::NoParent) => "unusable_no_parent",
            Self::Unusable(UnusableReason::InvalidParent) => "unusable_invalid_parent",
            Self::Unusable(UnusableReason::OwnParent) => "unusable_own_parent",
            Self::Unusable(UnusableReason::OtherDrive) => "unusable_other_drive",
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
            "unusable_name" => Some(Self::Unusable(UnusableReason::Name)),
            "unusable_no_parent" => Some(Self::Unusable(UnusableReason::NoParent)),
            "unusable_invalid_parent" => Some(Self::Unusable(UnusableReason::InvalidParent)),
            "unusable_own_parent" => Some(Self::Unusable(UnusableReason::OwnParent)),
            "unusable_other_drive" => Some(Self::Unusable(UnusableReason::OtherDrive)),
            _ => None,
        }
    }
}

/// How sure it is that an item the provider never reported deleted is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Certainty {
    /// Concluded at the end of one sequence, from what it did not list. Nothing is deleted
    /// because of it: that sequence may have been incomplete.
    Presumed,
    /// A further sequence of changes completed, and did not list the item either.
    Confirmed,
}

/// Whether a remote item exists, as far as the provider has said.
///
/// Only [`Deleted`](Self::Deleted) is something the provider said. The engine does not judge by
/// this alone: [`SettledTree::fate`](crate::SettledTree::fate) also knows what is still there
/// below a folder that is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemState {
    /// It exists.
    Present,
    /// The provider reported it deleted (Graph's `deleted` facet). The row is a tombstone
    /// keeping its last known name, parent and content.
    Deleted,
    /// A folder above it was reported deleted and the sequence did not list the item: it went
    /// with the folder, as far as can be told.
    WentWithFolder(Certainty),
    /// A full enumeration did not list it.
    Missing(Certainty),
}

impl ItemState {
    pub(crate) fn from_sql(text: &str) -> Option<Self> {
        match text {
            "present" => Some(Self::Present),
            "deleted" => Some(Self::Deleted),
            "with_folder" => Some(Self::WentWithFolder(Certainty::Presumed)),
            "with_folder_confirmed" => Some(Self::WentWithFolder(Certainty::Confirmed)),
            "missing" => Some(Self::Missing(Certainty::Presumed)),
            "missing_confirmed" => Some(Self::Missing(Certainty::Confirmed)),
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
    /// What it is; never [`ItemKind::Unusable`], which is an [`UnusableItem`].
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
/// When the sequence completes, everything the database still has under it is taken to have gone
/// with it ([`ItemState::WentWithFolder`]: a personal drive reports only the folder), except what
/// the sequence listed itself, in any order (an item moved out, or listed as present), and what is
/// below that.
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

/// An item that exists, but whose name or parent cannot be used. It counts as listed, so a full
/// enumeration never takes it, or what it lists below it, for gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnusableItem {
    /// Its id.
    pub id: ItemId,
    /// What is wrong.
    pub reason: UnusableReason,
    /// Its name as the provider gave it, only to show the user which item it is, as plain text;
    /// never part of a path.
    pub name: Option<String>,
    /// Its parent, when the provider gave one that can be used. Without one the last known
    /// parent is forgotten: the item may have moved, and must not be deleted with a folder it may
    /// have left.
    pub parent: Option<ItemId>,
}

/// One entry of a delta page: the item's latest state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeltaItem {
    /// The item exists as described.
    Present(RemoteEntry),
    /// The item exists, but its name or parent cannot be used.
    Unusable(UnusableItem),
    /// The item was deleted.
    Deleted(Tombstone),
}

impl DeltaItem {
    /// The item's id.
    #[must_use]
    pub fn id(&self) -> &ItemId {
        match self {
            Self::Present(entry) => &entry.id,
            Self::Unusable(item) => &item.id,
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

/// Where a [`Cursor`] points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Position {
    /// A full enumeration from the start (Graph's `/root/delta` without a token): the first
    /// one, or after a resync.
    Start,
    /// The next page of the sequence in progress.
    Resume(DeltaLink),
    /// The changes since the last complete sequence.
    Changes(DeltaLink),
}

/// What to fetch next for a drive. Only [`Store::cursor`](crate::Store::cursor) and
/// [`Store::recover`](crate::Store::recover) make one: besides the position it names the attempt it
/// belongs to, so a page fetched before a restart or a resync is refused after it even when the
/// position is the same again (the start, or the same delta link).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub(crate) drive: i64,
    pub(crate) generation: i64,
    pub(crate) position: Position,
}

impl Cursor {
    /// Where it points.
    #[must_use]
    pub fn position(&self) -> &Position {
        &self.position
    }

    /// The link to follow; `None` for the start of a full enumeration.
    #[must_use]
    pub fn link(&self) -> Option<&DeltaLink> {
        match &self.position {
            Position::Start => None,
            Position::Resume(link) | Position::Changes(link) => Some(link),
        }
    }
}

/// Why the change feed cannot go on from a cursor ([`Store::recover`](crate::Store::recover)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Failure {
    /// The provider refuses the cursor's link, or the sequence does not end
    /// ([`Error::Endless`](crate::Error::Endless)).
    LinkRefused,
    /// The provider asks for a full enumeration (Graph's `410 Gone` and its resync codes).
    Resync(ResyncKind),
    /// The page itself was refused, by the provider's reader or as
    /// [`Error::InvalidPage`](crate::Error::InvalidPage).
    PageRefused,
    /// [`Error::RootReplaced`](crate::Error::RootReplaced).
    RootReplaced,
}

/// Where a drive goes on after a [`Failure`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recovery {
    /// Fetch this next.
    Retry(Cursor),
    /// It failed too often without a sequence of changes completing: stop, tell the user, and go
    /// on from this cursor only much later or when asked to.
    GiveUp(Cursor),
}

/// Whether a sequence of changes that completed leaves something only a full enumeration can
/// tell: what is in a folder that came back. The drive's cursor is then the start of one, and the
/// tree is not settled before it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Relisting {
    /// Nothing is left to ask.
    #[default]
    No,
    /// List the drive in full now.
    Now,
    /// List it in full, but much later, as after [`Recovery::GiveUp`]: this has happened with
    /// every sequence of changes for a while.
    Later,
}

/// What applying a page did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Applied {
    /// Items written as present.
    pub present: usize,
    /// Items written as existing but unusable: to be reported.
    pub unusable: usize,
    /// The page's tombstones.
    pub deleted: usize,
    /// On a sequence's last page: what went with the sequence's deleted folders, now
    /// [`ItemState::WentWithFolder`].
    pub went_with_folder: usize,
    /// Items a completed full enumeration did not list, now [`ItemState::Missing`].
    pub missing: usize,
    /// Whether the drive has to be listed in full though the sequence completed.
    pub relisting: Relisting,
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
    /// Its name; `None` only for a tombstone whose name was never known and an unusable item
    /// without one.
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
    /// It is gone, but something below it is present, or only presumed gone: nothing acts on its
    /// absence.
    pub held: bool,
}
