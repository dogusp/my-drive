//! What the engine shows ([`View`]): plain values, sent whole each time something changed.

use std::{path::PathBuf, sync::Arc, time::Duration};

use my_drive_local::RootProblem;
use my_drive_state::ItemId;

use crate::issues::Issue;

/// What the root is doing. Of several that are true, the first in the order of the user's need:
/// what stops everything, then what waits, then work.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum State {
    /// Nothing can be said yet.
    GettingReady(Phase),
    /// Files are being fetched, moved or removed.
    Syncing,
    /// Both sides are in step, but for [`View::issues`].
    UpToDate,
    /// The drive cannot be asked; the engine tries again by itself.
    Waiting {
        /// Why.
        reason: Waiting,
        /// How long from when this was shown.
        retry_in: Duration,
    },
    /// The account has to sign in again; then [`Engine::look`](crate::Engine::look).
    SignInAgain,
    /// The sync folder cannot be used. Nothing counts as deleted.
    Folder(FolderProblem),
    /// The disk is full, or nearly so. Looked at again by itself.
    DiskFull,
    /// Nothing is done before the user decides ([`View::stop`]).
    SafetyStop,
    /// The state database or the journal cannot be read or written, with what was said.
    Database(String),
    /// The engine has ended.
    Stopped,
}

/// What comes before the first steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// The drive's listing is not complete.
    Listing,
    /// The sync folder is read.
    Scanning,
    /// Files are read or asked for that only a closer look can tell apart.
    Comparing,
}

/// Why the drive cannot be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Waiting {
    /// It cannot be reached.
    Offline,
    /// It asks to wait.
    Throttled,
    /// It fails, with what was said.
    Failed(String),
}

/// Why the sync folder cannot be used ([`RootProblem`], without what it carries).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FolderProblem {
    /// Nothing is there.
    Missing,
    /// Another folder is there.
    Replaced,
    /// What is there is no folder.
    NotAFolder,
    /// It has lost its marker.
    Unmarked,
    /// It has another root's marker.
    OtherMarker,
    /// It is an older copy.
    Older,
    /// It is newer than the database.
    Newer,
    /// Other users can write to it.
    OthersWrite,
    /// It is on a file system that cannot be used.
    FileSystem(&'static str),
    /// It can only be read.
    ReadOnly,
    /// It cannot be looked at, with what was said.
    Unreadable(String),
}

impl From<RootProblem> for FolderProblem {
    fn from(problem: RootProblem) -> Self {
        match problem {
            RootProblem::Missing => Self::Missing,
            RootProblem::Replaced => Self::Replaced,
            RootProblem::NotAFolder => Self::NotAFolder,
            RootProblem::Unmarked => Self::Unmarked,
            RootProblem::OtherMarker => Self::OtherMarker,
            RootProblem::Older => Self::Older,
            RootProblem::Newer => Self::Newer,
            RootProblem::OthersWrite => Self::OthersWrite,
            RootProblem::FileSystem(name) => Self::FileSystem(name),
            RootProblem::Unreadable(my_drive_local::Error::ReadOnly) => Self::ReadOnly,
            other => Self::Unreadable(other.to_string()),
        }
    }
}

/// A file on its way.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    /// Where it goes, relative to the sync folder.
    pub path: PathBuf,
    /// Bytes that are here.
    pub received: u64,
    /// Bytes in all, when the drive says.
    pub total: Option<u64>,
}

/// Something the engine did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    /// What.
    pub what: Done,
    /// Where it is now, or was, relative to the sync folder.
    pub path: PathBuf,
    /// When, seconds since 1970.
    pub at: i64,
    /// Which cycle of this run: what is shown as one belongs to one.
    pub cycle: u64,
}

/// What was done.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Done {
    /// A new file came.
    Downloaded,
    /// A newer version came.
    Updated,
    /// Both versions were kept; the user's is now called this.
    KeptBoth(PathBuf),
    /// A folder was made.
    FolderMade,
    /// Moved or renamed, from here.
    Moved(PathBuf),
    /// Moved to the trash, because it was deleted on the drive.
    Trashed,
}

/// Why nothing is done until the user, or time, decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    /// Everything seems to be gone from the drive. Deleting is not offered: only looking again.
    LooksEmpty,
    /// More files would be deleted here than the limits allow.
    TooMany,
}

/// A safety stop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// Its number, which an answer names. It stays while every file of [`files`](Self::files) would
    /// still be deleted.
    pub id: u64,
    /// Why.
    pub reason: StopReason,
    /// The files that would be deleted here: what an answer is for.
    pub files: Arc<Vec<StopFile>>,
    /// How many files are synced.
    pub synced: usize,
}

/// A file of a [`Stop`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopFile {
    /// Its id.
    pub id: ItemId,
    /// Where it was at the last sync, relative to the sync folder.
    pub path: PathBuf,
}

/// The answer to a [`Stop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Move these files to the trash.
    Delete,
    /// Keep them here. While only downloading they are then no longer synced.
    KeepHere,
}

/// What became of an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answered {
    /// It holds.
    Accepted,
    /// The stop is another one by now, or gone: look at it again.
    Changed,
    /// This stop does not offer it.
    NotOffered,
}

/// The trash cannot take anything of this folder, so what needs it waits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashTrouble {
    /// What is wrong.
    pub reason: String,
    /// How many changes wait for it.
    pub waiting: usize,
}

/// Everything there is to show of a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    /// What it is doing.
    pub state: State,
    /// The files on their way.
    pub transfers: Vec<Transfer>,
    /// How many more wait for their turn.
    pub queued: usize,
    /// How many bytes all of these have left.
    pub bytes_left: u64,
    /// What does not sync, and why.
    pub issues: Arc<Vec<Issue>>,
    /// What the user has to decide.
    pub stop: Option<Stop>,
    /// How many files' deletion is still being confirmed with the drive.
    pub confirming: usize,
    /// Set while the trash cannot be used.
    pub trash: Option<TrashTrouble>,
    /// When both sides were last found in step, seconds since 1970.
    pub last_sync: Option<i64>,
    /// The last things done, the newest last.
    pub activity: Arc<Vec<Activity>>,
    /// Goes up when the drive has changes the change feed has not brought: read it now.
    pub feed_wanted: u64,
}

impl View {
    pub(crate) fn new() -> Self {
        Self {
            state: State::GettingReady(Phase::Listing),
            transfers: Vec::new(),
            queued: 0,
            bytes_left: 0,
            issues: Arc::default(),
            stop: None,
            confirming: 0,
            trash: None,
            last_sync: None,
            activity: Arc::default(),
            feed_wanted: 0,
        }
    }
}
