//! my-drive's local side: the only code that touches the user's files (ARCHITECTURE §6, "The
//! user's files").
//!
//! - [`check`](check()) says whether a folder can be a sync root, and [`bind`] makes it one.
//! - [`SyncRoot`] is an open root. Everything below it is reached from its descriptor by names that
//!   were checked, so nothing outside it can be touched and no link is followed.
//! - [`SyncRoot::scan`] tells what is on the disk, and never takes what it could not read for
//!   absent; [`SyncRoot::scan_again`] goes on where something changed meanwhile.
//!   [`SyncRoot::absent`] alone concludes that something is gone; an [`Absent`] is what a
//!   deletion on the provider's side requires.
//! - [`SyncRoot::hash_file`] and [`SyncRoot::open_file`] read a file and know whether it stayed the
//!   same meanwhile. What they give, and what a download was when it was placed, is a [`Synced`]:
//!   the only state of a file that belongs in the base.
//! - [`SyncRoot::create_temp`], [`SyncRoot::place`] and [`SyncRoot::replace`] write a download.
//! - [`SyncRoot::create_folder`] and [`SyncRoot::rename`] never replace anything.
//! - [`SyncRoot::trash_file`] and [`SyncRoot::trash_folder`] move to the system's trash. There is
//!   no other way to remove a user's item: this crate only ever deletes its own temporary files,
//!   markers and trash records.
//! - [`SyncRoot::begin_cycle`] and [`SyncRoot::end_cycle`] count the cycles in the root's marker, so
//!   that an older copy of the disk is not taken for the root, and one made in a cycle that did not
//!   finish deletes nothing.
//!
//! Every call blocks. What an operation expects is a state a scan or an earlier operation gave;
//! when the disk does not show it any more, the operation does nothing and says
//! [`Error::Changed`].

mod absent;
mod beneath;
mod change;
mod check;
mod error;
mod filesystem;
mod item;
mod name;
mod people;
mod read;
mod root;
mod scan;
mod steps;
mod sys;
mod trash;
mod write;

pub use absent::{Absent, Missing, NoAbsence, Scanned};
pub use change::Moved;
pub use check::{
    CheckError, CheckToken, Checked, Contents, Found, OtherRoot, Places, Refusal, Sandbox, bind,
    bind_copy, check, full_path,
};
pub use error::{Error, TrashProblem, Unexpected};
pub use item::{Expected, FileState, FolderState, Identity, Item, Synced, Timestamp};
pub use name::{NAME_MAX, Name, NameProblem, PATH_MAX, RelPath, TempName};
pub use read::LocalFile;
pub use root::{DiskId, RootId, RootProblem, RootRecord, SyncRoot};
pub use scan::{Reading, ScanEvent, ScanOptions, ScanSummary, SkipReason, Unreadable};
#[cfg(any(test, feature = "testing"))]
pub use steps::{no_hook, on_step};
pub use trash::{Trash, Trashed};
pub use write::{
    AsExpected, ContentCheck, Displaced, Placed, ReadyFile, Recovered, Replaced, Sealed, SizeOnly,
    TempFile, TempRecord,
};
