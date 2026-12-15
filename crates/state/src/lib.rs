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
//! The tree is read through [`Tree`]: an item by id or by path, a folder's subfolders with
//! what each holds (the tree selective sync shows), the whole tree's summary.
//!
//! # Safety
//!
//! A database that cannot be read is set aside, never deleted, and the caller is told; a new,
//! empty one means "nothing known yet", never "everything deleted": the base is empty (so
//! nothing looks deleted locally) and the remote tree is incomplete until a full enumeration
//! ends ([`TreeStatus::complete`]). Every other failure leaves the file as it was. See
//! [`Store::open`].
//!
//! Every call is blocking; the daemon runs them on a thread of its own or in `spawn_blocking`.

mod base;
mod delta;
mod error;
mod folder;
mod ids;
mod model;
mod schema;
mod store;
mod tree;

#[cfg(feature = "fuzzing")]
pub mod fuzzing;

pub use base::{BaseItem, BaseKind, LocalIdentity, LocalState, RootKey, SyncRoot, Timestamp};
pub use error::Error;
pub use ids::{AccountKey, DeltaLink, DriveId, InvalidValue, ItemId, MAX_ID_LEN, MAX_LINK_LEN};
pub use model::{
    Applied, Cursor, DeltaItem, DeltaPage, HashKind, ItemKind, ItemState, PageLink, RemoteEntry,
    RemoteItem, ResyncKind, Tombstone,
};
pub use store::{DriveKey, OpenEvent, Opened, Origin, Reader, Store, StoreInfo};
pub use tree::{
    Contents, FolderListing, Lookup, MAX_DEPTH, Subfolder, Tree, TreeStatus, TreeSummary,
};
