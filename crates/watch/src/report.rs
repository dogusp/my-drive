//! What the watcher tells the engine.

use std::{path::PathBuf, time::Duration};

use crate::{error::Stopped, kernel::Limit};

/// One message of the watcher.
#[derive(Debug)]
pub enum Update {
    /// Places to look at again.
    Look(Report),
    /// How the folder is being watched, when that changes.
    Mode(Mode),
    /// The watcher ended; this is its last message.
    Stopped(Stopped),
}

/// How a sync folder is being watched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Every folder that can be read is watched.
    Watching {
        /// How many folders that is.
        folders: usize,
        /// Folders (relative to the sync folder) that could not be opened, at most 1,000: no
        /// permission. They are watched as soon as they can be.
        unreadable: Vec<PathBuf>,
    },
    /// A limit of the system was reached: nothing is watched, and a scan of everything is asked
    /// for at an interval.
    Timed(Limit),
}

/// Places to look at again. All paths are relative to the sync folder; the empty path is the
/// sync folder itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// Where to look.
    pub scan: Scan,
    /// Files anywhere in the sync folder that were written to and not closed since, as far as is
    /// known, at most 1,000. Those not [`OpenFile::settled`] are still being written.
    pub open: Vec<OpenFile>,
    /// Files may be being written that `open` does not name: there are too many, or they were
    /// opened before they could be seen (at start, in a folder that is new or was moved in, under
    /// a skipped name, after an overflow). A file changed within the last [`crate::Timing::open_quiet`] must then be
    /// taken for one, and looked at again by the engine itself: if it is closed without another
    /// write, no report comes.
    pub more_open: bool,
}

/// Where to look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scan {
    /// The whole sync folder.
    Everything,
    /// These places, sorted by path, none inside another's [`Depth::Tree`].
    Places(Vec<Place>),
}

/// One place to look at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The path, relative to the sync folder.
    pub path: PathBuf,
    /// How far to look.
    pub depth: Depth,
    /// The change was announced with [`crate::Watcher::announce`] and the place was exactly as
    /// announced when the report was made. Only a reason to look cheaply, by comparing the place
    /// with the base as it is now, never a reason not to look. Only set for [`Depth::Entry`].
    pub own: bool,
}

/// How far to look at a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Depth {
    /// This name and everything below it.
    Tree,
    /// The names directly in this folder (too many changed to list them).
    Folder,
    /// This name only: there or not, and what it is.
    Entry,
}

/// A file being written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFile {
    /// Its path, relative to the sync folder.
    pub path: PathBuf,
    /// How long ago it was last written to.
    pub quiet_for: Duration,
    /// Nobody wrote to it for [`crate::Timing::open_quiet`]. It may be uploaded as it is (checked,
    /// like every upload, to be the same before and after): a program may keep a file open for
    /// days, and one changed with `truncate` by its path is never closed at all.
    pub settled: bool,
}
