//! my-drive's local watcher (ARCHITECTURE §6, "Watching the local side"): inotify over a whole
//! sync folder, turned into "look here again" for the engine.
//!
//! What it says is a **hint**, never a source of truth. It never says what happened, only where:
//! the engine looks at the disk itself, compares with its base and decides. A report too many
//! costs a look; whatever the watcher cannot be sure of becomes a wider place to look at, up to
//! [`Scan::Everything`]. The engine still scans everything at start and from time to time: some
//! changes never reach inotify (writes through a memory map before the file is closed, through a
//! hard link outside the folder or one already gone again, or by another machine).
//!
//! # For the engine
//!
//! [`Watcher::start`] gives a handle and the [`Updates`] to read. The first report is always
//! [`Scan::Everything`], and it comes once every folder is watched, so nothing falls between that
//! scan and the reports after it. If watching them all takes longer than
//! [`Timing::walk_longest`], it comes then, and again at the end.
//!
//! - **A report covers everything up to the moment it was made.** What changes while the engine
//!   looks comes in the next one. Changes are gathered while the engine is slow to take a report.
//! - **[`Report::open`] names files not closed since they were written to**, in every report until
//!   they are. One that is not [`OpenFile::settled`] must not be uploaded, however the scan came
//!   across it; a report names it as a place once it settles or is closed. inotify does not say
//!   who closed a file: of two programs writing to one, the first to finish closes it.
//!   [`Report::more_open`] says that there may be others.
//! - **[`Update::Stopped`] says the folder is no longer there.** That is a fault, never a
//!   deletion of its content: nothing may be planned from it.
//! - **[`Mode::Timed`]** says a limit of the system was reached: the watcher holds no watches and
//!   asks for a scan of everything at an interval, until the limit is raised.
//! - **Our own writes** are announced with [`Watcher::announce`] and come back marked
//!   [`Place::own`], never left out. The mark only says that the place was as announced: the
//!   engine leaves a place alone only when the disk equals its base as it is now.
//! - **Hard links are the engine's to follow.** inotify tells of a write only under the name it
//!   was made through. When a file at a reported place or below it has, or had in the base,
//!   other names in the sync folder (the same identity), the engine looks at those too; and a file named as
//!   open is open under all its names.
//!
//! No descriptor inside the folder stays open between two events, so a disk can be unmounted.

mod error;
mod folders;
mod kernel;
mod mounts;
mod own;
mod pending;
mod report;
mod root;
mod watcher;
mod worker;

pub use error::{RootLost, StartError, Stopped};
pub use kernel::{Limit, LimitKind};
pub use own::{Expected, Stamp};
pub use report::{Depth, Mode, OpenFile, Place, Report, Scan, Update};
pub use watcher::{Kind, Options, SkipName, Timing, Updates, Watcher};
