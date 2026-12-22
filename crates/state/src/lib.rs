//! my-drive's state database (ARCHITECTURE §6, "The state database"): for each account, one
//! SQLite file holding
//!
//! - the **remote tree** as the provider last described it, keyed by item id (parent, name,
//!   kind, size, content hash, `eTag`, `cTag`, modified time, and whether it was deleted),
//!   with the **delta link** of its change feed, applied page by page, each page in one
//!   transaction with its link ([`Store::apply_delta_page`]);
//! - the **selective-sync exclusions**, by folder id ([`Store::set_exclusions`]);
//! - the **sync roots** and the **base**, what both sides had at the last successful sync,
//!   with each local file's identity (file system id, inode, birth time).
//!
//! The tree is read through [`Tree`]: an item by id or by path, a folder's subfolders (the tree
//! selective sync shows), and what everything holds, worked out in one pass ([`Outline`]). The
//! engine plans through [`SettledTree`] only.
//!
//! # Safety
//!
//! A database that cannot be read is set aside, never deleted, and the caller is told; a new,
//! empty one means "nothing known yet", never "everything deleted": the base is empty (so
//! nothing looks deleted locally) and the remote tree is incomplete until a full enumeration
//! ends ([`TreePhase::Settled`]). Every other failure leaves the file as it was. See
//! [`Store::open`].
//!
//! Every call is blocking; the daemon runs them on a thread of its own or in `spawn_blocking`.

mod answers;
mod base;
mod delta;
mod error;
mod folder;
mod ids;
mod model;
mod outline;
mod schema;
mod steps;
mod store;
mod tree;

#[cfg(feature = "fuzzing")]
pub mod fuzzing;

pub use answers::{Answer, Answered};
pub use base::{
    BaseFacts, BaseItem, BaseKind, BaseUpdate, Deleted, Interim, LocalIdentity, LocalState,
    RootKey, RootMark, Side, SyncRoot, Timestamp,
};
pub use delta::{MAX_FAILURES, MAX_IDLE_PAGES};
pub use error::Error;
pub use ids::{
    AccountKey, DatabaseId, DeltaLink, DriveId, InvalidValue, ItemId, MAX_ID_LEN, MAX_LINK_LEN,
};
pub use model::{
    Applied, Cursor, DeltaItem, DeltaPage, Failure, HashKind, ItemKind, ItemState, PageLink,
    Position, Recovery, Relisting, RemoteEntry, RemoteItem, ResyncKind, Tombstone, UnusableItem,
    UnusableReason,
};
pub use outline::{Contents, HeldBack, HeldReason, Outline, TreeSummary};
pub use store::{DriveKey, MAX_SET_ASIDE, OpenEvent, Opened, Origin, Reader, Store, StoreInfo};
pub use tree::{
    Fate, FolderListing, HeldBackItem, Lookup, MAX_DEPTH, Question, SettledTree, Subfolder, Tree,
    TreePhase, TreeStatus,
};
