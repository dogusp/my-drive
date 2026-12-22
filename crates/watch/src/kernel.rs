//! The kernel's side: one inotify instance, its events and its limits, behind a trait so tests
//! can lose events and run into limits.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::ffi::OsStrExt,
    },
};

use rustix::{
    fs::{
        AtFlags, FileType, RawDir,
        inotify::{self, CreateFlags, ReadFlags, WatchFlags},
    },
    io::Errno,
};

/// Room for about 2,000 events with short names.
const BUFFER: usize = 64 * 1024;

/// `IN_EXCL_UNLINK`: a file deleted while a program still writes to it is nobody's change.
/// `IN_MODIFY` is there only to know which files are still being written.
fn mask() -> WatchFlags {
    WatchFlags::CREATE
        | WatchFlags::DELETE
        | WatchFlags::MOVED_FROM
        | WatchFlags::MOVED_TO
        | WatchFlags::CLOSE_WRITE
        | WatchFlags::MODIFY
        | WatchFlags::ATTRIB
        | WatchFlags::DELETE_SELF
        | WatchFlags::MOVE_SELF
        | WatchFlags::ONLYDIR
        | WatchFlags::EXCL_UNLINK
}

/// One inotify event.
#[derive(Clone, Debug)]
pub(crate) struct Event {
    pub(crate) watch: i32,
    pub(crate) flags: ReadFlags,
    pub(crate) cookie: u32,
    /// The name inside the watched folder; `None` when the event is about the folder itself.
    pub(crate) name: Option<OsString>,
}

/// An inotify instance.
pub(crate) trait Kernel: Send {
    /// Watches an open folder. A folder already watched gives the same number again, which is
    /// how a folder is recognised after a move.
    fn add(&mut self, folder: BorrowedFd<'_>) -> Result<i32, Errno>;
    /// Ends a watch; one that is already gone is no error.
    fn remove(&mut self, watch: i32);
    /// Reads one batch of waiting events; adds nothing when none wait.
    fn read(&mut self, events: &mut Vec<Event>) -> Result<(), Errno>;
    /// Calls `found` for the name of everything in an open folder that is a folder. After an
    /// error some may be missing.
    fn folders_in(
        &mut self,
        folder: BorrowedFd<'_>,
        found: &mut dyn FnMut(&OsStr),
    ) -> Result<(), Errno> {
        subfolders(folder, found)
    }
    /// The descriptor to poll.
    fn fd(&self) -> BorrowedFd<'_>;
}

/// Opens an instance; called again when a limit was raised.
pub(crate) type Opener = Box<dyn FnMut() -> Result<Box<dyn Kernel>, Errno> + Send>;

/// The folders in an open folder.
pub(crate) fn subfolders(
    folder: BorrowedFd<'_>,
    found: &mut dyn FnMut(&OsStr),
) -> Result<(), Errno> {
    let mut buffer = [MaybeUninit::uninit(); 16 * 1024];
    let mut entries = RawDir::new(folder, &mut buffer);
    while let Some(entry) = entries.next() {
        let entry = entry?;
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let is_folder = match entry.file_type() {
            FileType::Directory => true,
            // Some file systems do not say.
            FileType::Unknown => rustix::fs::statat(folder, name, AtFlags::SYMLINK_NOFOLLOW)
                .is_ok_and(|stat| FileType::from_raw_mode(stat.st_mode).is_dir()),
            _ => false,
        };
        if is_folder {
            found(OsStr::from_bytes(name.to_bytes()));
        }
    }
    Ok(())
}

/// The real thing.
pub(crate) struct Inotify {
    fd: OwnedFd,
    buffer: Box<[MaybeUninit<u8>]>,
}

impl Inotify {
    pub(crate) fn open() -> Result<Self, Errno> {
        Ok(Self {
            fd: inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?,
            buffer: vec![MaybeUninit::uninit(); BUFFER].into_boxed_slice(),
        })
    }
}

impl Kernel for Inotify {
    fn add(&mut self, folder: BorrowedFd<'_>) -> Result<i32, Errno> {
        // inotify takes only paths. The descriptor's own entry in /proc leads to exactly the
        // folder that was opened, whatever happened to its path since.
        let path = format!("/proc/self/fd/{}", folder.as_raw_fd());
        inotify::add_watch(&self.fd, path, mask())
    }

    fn remove(&mut self, watch: i32) {
        // EINVAL: the folder is gone and its watch with it.
        let _ = inotify::remove_watch(&self.fd, watch);
    }

    fn read(&mut self, events: &mut Vec<Event>) -> Result<(), Errno> {
        let mut reader = inotify::Reader::new(&self.fd, &mut self.buffer);
        loop {
            match reader.next() {
                Ok(event) => events.push(Event {
                    watch: event.wd(),
                    flags: event.events(),
                    cookie: event.cookie(),
                    name: event
                        .file_name()
                        .map(|name| OsStr::from_bytes(name.to_bytes()).to_owned()),
                }),
                Err(Errno::AGAIN) => return Ok(()),
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error),
            }
            if reader.is_buffer_empty() {
                return Ok(());
            }
        }
    }

    fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

/// A limit of the system that keeps a sync folder from being watched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limit {
    /// Which limit.
    pub kind: LimitKind,
    /// Its value now, when it could be read.
    pub current: Option<u64>,
    /// How many folders this sync folder holds, itself included: the watches it needs.
    pub folders: u64,
    /// A value that is enough for this folder and everything else in use now.
    pub suggested: u64,
}

/// The two limits inotify has, each per user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitKind {
    /// Watches: one for each folder.
    Watches,
    /// Instances: one for each sync folder, and for each program that watches files.
    Instances,
}

impl LimitKind {
    /// The name of the `sysctl` setting to raise.
    #[must_use]
    pub fn setting(self) -> &'static str {
        match self {
            Self::Watches => "fs.inotify.max_user_watches",
            Self::Instances => "fs.inotify.max_user_instances",
        }
    }

    /// The limit's value now.
    pub(crate) fn current(self) -> Option<u64> {
        let path = format!("/proc/sys/{}", self.setting().replace('.', "/"));
        fs::read_to_string(path).ok()?.trim().parse().ok()
    }
}

impl Limit {
    /// `granted` is how many watches this folder got before the limit.
    pub(crate) fn new(kind: LimitKind, current: Option<u64>, folders: u64, granted: u64) -> Self {
        let suggested = match kind {
            LimitKind::Watches => {
                let others = current.unwrap_or(0).saturating_sub(granted);
                let needed = others.saturating_add(folders);
                // The value distributions and editors commonly set, or a quarter to spare.
                needed.saturating_add(needed / 4).max(524_288)
            }
            LimitKind::Instances => current.unwrap_or(0).saturating_mul(2).max(512),
        };
        Self {
            kind,
            current,
            folders,
            suggested: suggested.checked_next_power_of_two().unwrap_or(suggested),
        }
    }
}

/// Whether "too many open files" from `inotify_init1` is the limit of instances (true) or this
/// process's own limit of descriptors.
pub(crate) fn is_instance_limit(error: Errno) -> bool {
    error == Errno::MFILE && rustix::event::eventfd(0, rustix::event::EventfdFlags::CLOEXEC).is_ok()
}

/// An error of the system as the standard library's.
pub(crate) fn io_error(error: Errno) -> io::Error {
    error.into()
}
