//! Reading what is on the disk: everything below a folder, told item by item.
//!
//! The scan never says that something is absent; it says how well it read each folder
//! ([`ScanEvent::FolderEnd`]). That is not enough by itself: an item moved from a folder not read
//! yet into one that was read already is told in neither, though both were read completely. So each
//! folder is looked at once more after the last was read. When none has changed since its own
//! reading, there was a moment (between the last reading and the first of these looks) at which the
//! disk was exactly as it was told ([`Scanned::is_settled`]). Only from such a scan of the whole
//! root [`SyncRoot::absent`] concludes that something is gone. In a tree somebody works in, some
//! folder nearly always has: [`SyncRoot::scan_again`] then reads those folders once more, not all.
//!
//! Memory: for each folder its path and times, about 250 bytes, and for each item 8 bytes that tell
//! who it is, so that a moved one is never taken for deleted. A folder is read through one buffer,
//! and of all subfolders still to go into at most about [`ScanOptions::pending_folders`] names are
//! held at a time (a folder with more is read again for the next ones). Only one folder is open at a
//! time, however deep the tree.

use std::{
    collections::{BTreeMap, BTreeSet, BinaryHeap},
    mem::MaybeUninit,
    ops::ControlFlow,
    os::{
        fd::{AsFd, OwnedFd},
        unix::ffi::OsStrExt as _,
    },
};

use rustix::{
    fs::{FileType, RawDir},
    io::Errno,
};

use crate::{
    absent::{Folder, Scanned, Told, key},
    beneath::{Beneath, readable},
    error::{Error, Unexpected},
    item::{FileState, FolderState, Item, Stat, wait_past},
    name::{MARKER, Name, PATH_MAX, RelPath, TempName},
    root::SyncRoot,
    steps::step,
};

/// Why an item is not synced. It is there, so it is never absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SkipReason {
    /// A symbolic link.
    Link,
    /// A socket, a FIFO or a device.
    Special,
    /// Another file system is mounted here, or it is another Btrfs subvolume (a snapshot, for
    /// example): it is not entered.
    OtherFileSystem,
    /// A temporary file of ours, or a user's file on its way out of a replacement
    /// ([`Displaced`](crate::Displaced)). Wherever it is met, its name is looked for in the open
    /// records ([`SyncRoot::found_temp`]); one without a record is reported and never deleted.
    Temporary,
    /// The marker of a sync root: of a copy of one further down, or being written.
    Marker,
    /// The system's own, at the top of a disk: a trash folder, `lost+found`.
    System,
    /// Its full path is longer than programs can open.
    PathTooLong,
}

/// Why something could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Unreadable {
    /// The user has no permission.
    Denied,
    /// The disk or the system failed, with this error number.
    Failed(i32),
}

impl Unreadable {
    fn from_errno(errno: Errno) -> Self {
        match errno {
            Errno::ACCESS | Errno::PERM => Self::Denied,
            errno => Self::Failed(errno.raw_os_error()),
        }
    }
}

/// How well a folder was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reading {
    /// Every name in it was told, and none changed meanwhile. What was not told is absent only
    /// when [`SyncRoot::absent`] says so.
    Complete,
    /// It changed while it was read, so names may be missing: read it again before anything not
    /// told counts as absent.
    Changed,
    /// It could not be read, or not to its end.
    Unreadable(Unreadable),
}

/// One thing a scan found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScanEvent<'a> {
    /// A folder; what is in it follows, and then its [`FolderEnd`](Self::FolderEnd). The folder
    /// the scan began at is told too.
    Folder {
        /// Its path.
        path: &'a RelPath,
        /// Its state before it was read.
        state: FolderState,
    },
    /// A regular file.
    File {
        /// The folder it is in.
        folder: &'a RelPath,
        /// Its name.
        name: &'a Name,
        /// Its state.
        state: FileState,
    },
    /// Something that is not synced.
    Skipped {
        /// The folder it is in.
        folder: &'a RelPath,
        /// Its name.
        name: &'a Name,
        /// Why.
        reason: SkipReason,
    },
    /// Something that is there but could not be looked at.
    Unreadable {
        /// The folder it is in.
        folder: &'a RelPath,
        /// Its name.
        name: &'a Name,
        /// Why.
        reason: Unreadable,
    },
    /// The end of a folder and all below it.
    FolderEnd {
        /// Its path.
        path: &'a RelPath,
        /// How well its own names were read; its subfolders each have an end of their own.
        reading: Reading,
    },
    /// Only from [`SyncRoot::scan_again`]: this folder is read again. What was told of the files
    /// and other items directly in it does not count any more; what was told of its subfolders
    /// does, until [`NoLonger`](Self::NoLonger) says otherwise. Its [`Folder`](Self::Folder), its
    /// items, its new subfolders and its end follow.
    Again {
        /// Its path.
        path: &'a RelPath,
    },
    /// Only from [`SyncRoot::scan_again`]: the folder told at this path is not there any more, or
    /// another one is. Nothing that was told of it, or of anything below it, counts any more.
    NoLonger {
        /// Its path.
        path: &'a RelPath,
    },
}

/// How to scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanOptions {
    /// About how many names of subfolders are held in memory, in all. Each folder on the way down
    /// may hold a few (64) all the same.
    pub pending_folders: usize,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            pending_folders: 8192,
        }
    }
}

/// What a scan found, in all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScanSummary {
    /// Regular files.
    pub files: u64,
    /// Folders, the one the scan began at not counted.
    pub folders: u64,
    /// What was skipped.
    pub skipped: u64,
    /// Items and folders that could not be read.
    pub unreadable: u64,
    /// Folders that changed while they were read.
    pub changed: u64,
    /// Folders not gone into, since their full path is too long (they are among
    /// [`skipped`](Self::skipped)).
    pub too_deep: u64,
}

impl ScanSummary {
    /// Whether everything was read, and no folder changed while it was read.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.unreadable == 0 && self.changed == 0 && self.too_deep == 0
    }
}

impl SyncRoot {
    /// Reads everything below `start` and tells `sink`, which may stop it.
    ///
    /// Subfolders come in the order of their names' bytes, files in the order the disk has them.
    ///
    /// # Errors
    ///
    /// [`Error::NotFound`], [`Error::NotAFolder`], [`Error::OtherFileSystem`], [`Error::Denied`]
    /// or [`Error::Io`] when `start` itself cannot be opened; [`Error::Stopped`] when `sink`
    /// stopped it. What cannot be read further down is told to `sink`.
    pub fn scan(
        &self,
        start: &RelPath,
        options: ScanOptions,
        sink: &mut dyn FnMut(ScanEvent<'_>) -> ControlFlow<()>,
    ) -> Result<Scanned, Error> {
        // Asked before too: a scan of what is mounted over the root would tell nothing of it.
        let was_there = start.is_root() && self.still_there().is_ok();
        let mut scanned = scan(&self.place_of_scan(), start, options, sink)?;
        scanned.root = Some(self.record().id);
        scanned.is_whole = was_there;
        Ok(scanned)
    }

    /// Goes on with a scan that is not settled: reads the folders that changed again, and new ones
    /// in them, until none has changed since its own reading, or ten times. Where files come and go
    /// all the time that settles in most cases, since only those folders have to keep still, for
    /// a few hundredths of a second. If the result is not settled either, it can be given here
    /// again, now or later.
    ///
    /// `sink` is told what replaces what it was told before ([`ScanEvent::Again`],
    /// [`ScanEvent::NoLonger`]), in the order in which it has to be taken in.
    ///
    /// # Errors
    ///
    /// [`Error::Changed`] when `scanned` is of another root; otherwise as for [`scan`](Self::scan):
    /// then scan from the beginning.
    pub fn scan_again(
        &self,
        scanned: Scanned,
        options: ScanOptions,
        sink: &mut dyn FnMut(ScanEvent<'_>) -> ControlFlow<()>,
    ) -> Result<Scanned, Error> {
        let root = scanned.root;
        if root != Some(self.record().id) {
            return Err(Error::Changed(Unexpected::Other));
        }
        let is_whole = scanned.is_whole && self.still_there().is_ok();
        let place = self.place_of_scan();
        let mut result = scanned;
        for _ in 0..PASSES {
            if result.is_settled() {
                break;
            }
            result = again(&place, result, options, sink)?;
        }
        result.root = root;
        result.is_whole = is_whole;
        Ok(result)
    }

    fn place_of_scan(&self) -> Place<'_> {
        Place {
            tree: &self.tree,
            fs_id: self.fs_id(),
            outer_len: self.full_len(&RelPath::root()),
            is_root: true,
        }
    }
}

/// How often the folders that changed are read again.
const PASSES: usize = 10;

/// Where a scan works.
pub(crate) struct Place<'a> {
    pub(crate) tree: &'a Beneath,
    pub(crate) fs_id: u64,
    /// The length of the full path of the tree's own folder, with a closing `/`.
    pub(crate) outer_len: usize,
    /// Whether the tree's own folder is a sync root, with its marker and maybe a disk's trash.
    pub(crate) is_root: bool,
}

/// A folder being read.
struct Frame {
    path: RelPath,
    before: Stat,
    /// Names of subfolders still to go into, the last first.
    pending: Vec<Name>,
    /// The last subfolder's name of the last pass, when there are more after it.
    more_after: Option<Name>,
    changed: bool,
    failed: Option<Unreadable>,
    told: Told,
    /// When it was read before: its subfolders that are still there, or are now.
    seen: Option<BTreeSet<Name>>,
}

/// The fewest names of subfolders held for a folder, when it has as many.
const FEWEST: usize = 64;

struct Scanner<'a> {
    place: &'a Place<'a>,
    options: ScanOptions,
    sink: &'a mut dyn FnMut(ScanEvent<'_>) -> ControlFlow<()>,
    start: RelPath,
    folders: BTreeMap<RelPath, Folder>,
    /// 0 for the first reading.
    pass: u32,
    /// The folders read in this pass, in that order.
    read: Vec<RelPath>,
    /// Names of subfolders held by all frames.
    held: usize,
    #[cfg(any(test, feature = "testing"))]
    most_held: usize,
    buffer: Vec<MaybeUninit<u8>>,
}

pub(crate) fn scan(
    place: &Place<'_>,
    start: &RelPath,
    options: ScanOptions,
    sink: &mut dyn FnMut(ScanEvent<'_>) -> ControlFlow<()>,
) -> Result<Scanned, Error> {
    let nothing = Scanned::new(start.clone(), BTreeMap::new(), Vec::new(), 0);
    let mut scanner = Scanner::new(place, nothing, 0, options, sink);
    let folder = place
        .tree
        .folder(start)
        .map_err(|errno| Error::os("open a folder", errno))?;
    let first = scanner.enter(start.clone(), &folder, false)?;
    drop(folder);
    scanner.read_below(first)?;
    scanner.finish()
}

/// Reads those folders of `earlier` again that changed.
fn again(
    place: &Place<'_>,
    mut earlier: Scanned,
    options: ScanOptions,
    sink: &mut dyn FnMut(ScanEvent<'_>) -> ControlFlow<()>,
) -> Result<Scanned, Error> {
    let mut outdated = std::mem::take(&mut earlier.moved);
    outdated.extend(
        earlier
            .folders
            .iter()
            .filter(|(_, folder)| folder.is_changed)
            .map(|(path, _)| path.clone()),
    );
    // Folders before what is in them.
    outdated.sort_unstable();
    outdated.dedup();
    let pass = earlier.pass.saturating_add(1);
    let mut scanner = Scanner::new(place, earlier, pass, options, sink);
    for path in outdated {
        scanner.read_again(path)?;
    }
    scanner.finish()
}

impl<'a> Scanner<'a> {
    fn new(
        place: &'a Place<'a>,
        scanned: Scanned,
        pass: u32,
        options: ScanOptions,
        sink: &'a mut dyn FnMut(ScanEvent<'_>) -> ControlFlow<()>,
    ) -> Self {
        Self {
            place,
            options,
            sink,
            start: scanned.start,
            folders: scanned.folders,
            pass,
            read: Vec::new(),
            held: 0,
            #[cfg(any(test, feature = "testing"))]
            most_held: scanned.most_held,
            buffer: vec![MaybeUninit::uninit(); 64 * 1024],
        }
    }

    /// Reads everything below `first`, and ends it.
    fn read_below(&mut self, first: Frame) -> Result<(), Error> {
        let mut stack = vec![first];
        while let Some(frame) = stack.last_mut() {
            if let Some(name) = frame.pending.pop() {
                self.held -= 1;
                if let Some(child) = self.descend(frame, &name)? {
                    stack.push(child);
                }
            } else if let Some(after) = frame.more_after.take() {
                self.read_more(frame, &after)?;
            } else if let Some(frame) = stack.pop() {
                self.leave(frame)?;
            }
        }
        Ok(())
    }

    /// Reads the folder `path`, told before, again: its own names, and all of any subfolder that
    /// was not told yet.
    fn read_again(&mut self, path: RelPath) -> Result<(), Error> {
        // Gone with a folder above it, or already read as a new one.
        if self
            .folders
            .get(&path)
            .is_none_or(|folder| folder.pass == self.pass)
        {
            return Ok(());
        }
        step("open a folder again")?;
        match self.place.tree.folder(&path) {
            Ok(folder) => {
                self.folders.remove(&path);
                self.tell(ScanEvent::Again { path: &path })?;
                let frame = self.enter(path, &folder, true)?;
                drop(folder);
                self.read_below(frame)
            }
            Err(errno) if path == self.start => Err(Error::os("open a folder", errno)),
            Err(_) => {
                // The folder it was in tells what is there now, when it is read again.
                self.no_longer(&path)?;
                if let Some((above, _)) = path.split()
                    && let Some(above) = self.folders.get_mut(&above)
                {
                    above.is_changed = true;
                }
                Ok(())
            }
        }
    }

    /// Looks at every folder once more. Those that were read last, which are the ones that change,
    /// come first: they have to keep still for the shortest time.
    fn finish(self) -> Result<Scanned, Error> {
        step("look at every folder again")?;
        let earlier = self
            .folders
            .iter()
            .filter(|(_, folder)| folder.pass != self.pass)
            .map(|(path, _)| path);
        let mut moved: Vec<RelPath> = self
            .read
            .iter()
            .rev()
            .chain(earlier)
            .filter(|path| {
                self.folders.get(path).is_some_and(|folder| {
                    let now = self.place.tree.folder(path).and_then(Stat::of);
                    !now.is_ok_and(|now| now.brief() == folder.stat)
                })
            })
            .cloned()
            .collect();
        moved.sort_unstable();
        #[allow(unused_mut, reason = "a test asks for more")]
        let mut result = Scanned::new(self.start, self.folders, moved, self.pass);
        #[cfg(any(test, feature = "testing"))]
        {
            result.most_held = self.most_held;
        }
        Ok(result)
    }

    fn tell(&mut self, event: ScanEvent<'_>) -> Result<(), Error> {
        match (self.sink)(event) {
            ControlFlow::Continue(()) => Ok(()),
            ControlFlow::Break(()) => Err(Error::Stopped),
        }
    }

    /// Tells of an item that is no folder to go into, and counts it.
    fn tell_item(&mut self, told: &mut Told, event: ScanEvent<'_>) -> Result<(), Error> {
        let (folder, name) = match event {
            ScanEvent::File { folder, name, .. } => {
                told.files += 1;
                (folder, name)
            }
            ScanEvent::Skipped { folder, name, .. } => {
                told.skipped += 1;
                (folder, name)
            }
            ScanEvent::Unreadable { folder, name, .. } => {
                told.unreadable += 1;
                (folder, name)
            }
            _ => return self.tell(event),
        };
        if self.pass > 0 {
            // It may have been a folder before.
            self.no_longer(&folder.join(name))?;
        }
        self.tell(event)
    }

    /// Forgets the folder `path` and all below it, if it was told.
    fn no_longer(&mut self, path: &RelPath) -> Result<(), Error> {
        if !self.folders.contains_key(path) {
            return Ok(());
        }
        let below: Vec<RelPath> = self.below(path).cloned().collect();
        for path in &below {
            self.folders.remove(path);
        }
        self.folders.remove(path);
        self.tell(ScanEvent::NoLonger { path })
    }

    /// The folders told below `path`.
    fn below<'b>(&'b self, path: &'b RelPath) -> impl Iterator<Item = &'b RelPath> {
        self.folders
            .range(path.clone()..)
            .map(|(found, _)| found)
            // All that begin with the same bytes stand together; `a-b` among them, for `a`.
            .take_while(|found| found.bytes().starts_with(path.bytes()))
            .filter(|found| found.is_below(path))
    }

    /// Tells of the opened `folder` and reads its names.
    fn enter(&mut self, path: RelPath, folder: &OwnedFd, is_again: bool) -> Result<Frame, Error> {
        let before = Stat::of(folder).map_err(|errno| Error::os("read a folder", errno))?;
        let mut frame = Frame {
            path,
            before,
            pending: Vec::new(),
            more_after: None,
            changed: false,
            failed: None,
            told: Told::default(),
            seen: is_again.then(BTreeSet::new),
        };
        self.tell(ScanEvent::Folder {
            path: &frame.path,
            state: before.folder(self.place.fs_id),
        })?;
        wait_past(before.ctime);
        self.pass(&mut frame, folder, None)?;
        Ok(frame)
    }

    /// Goes into the subfolder `name`, or tells why not.
    fn descend(&mut self, frame: &mut Frame, name: &Name) -> Result<Option<Frame>, Error> {
        let path = frame.path.join(name);
        let folder = &frame.path;
        if self.place.outer_len + path.len() > PATH_MAX {
            // What is in it is not known, but who it is.
            if let Ok(stat) = self.place.tree.folder(&path).and_then(Stat::of) {
                let who = stat.identity(self.place.fs_id);
                frame.told.keys.push(key(&who));
            }
            frame.told.too_deep += 1;
            self.tell_item(
                &mut frame.told,
                ScanEvent::Skipped {
                    folder,
                    name,
                    reason: SkipReason::PathTooLong,
                },
            )?;
            return Ok(None);
        }
        step("open a subfolder")?;
        match self.place.tree.folder(&path) {
            Ok(fd) => {
                if let Some(seen) = &mut frame.seen {
                    seen.insert(name.clone());
                    let stat = Stat::of(&fd).map_err(|errno| Error::os("read a folder", errno))?;
                    let who = key(&stat.identity(self.place.fs_id));
                    if self.folders.get(&path).is_some_and(|told| told.key == who) {
                        // Told before. Whether it changed is asked at the end, as of all.
                        return Ok(None);
                    }
                    self.no_longer(&path)?;
                }
                self.enter(path, &fd, false).map(Some)
            }
            // It was a folder when its parent was read.
            Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {
                frame.changed = true;
                Ok(None)
            }
            Err(Errno::XDEV) => {
                self.tell_item(
                    &mut frame.told,
                    ScanEvent::Skipped {
                        folder,
                        name,
                        reason: SkipReason::OtherFileSystem,
                    },
                )?;
                Ok(None)
            }
            Err(errno) => {
                self.tell_item(
                    &mut frame.told,
                    ScanEvent::Unreadable {
                        folder,
                        name,
                        reason: Unreadable::from_errno(errno),
                    },
                )?;
                Ok(None)
            }
        }
    }

    /// Reads the folder again for the subfolders after `after`.
    fn read_more(&mut self, frame: &mut Frame, after: &Name) -> Result<(), Error> {
        if let Ok(folder) = self.place.tree.folder(&frame.path) {
            self.pass(frame, &folder, Some(after))
        } else {
            frame.changed = true;
            Ok(())
        }
    }

    fn leave(&mut self, frame: Frame) -> Result<(), Error> {
        let reading = match frame.failed {
            Some(reason) => Reading::Unreadable(reason),
            None if frame.changed => Reading::Changed,
            None => Reading::Complete,
        };
        let path = frame.path;
        if let Some(seen) = frame.seen {
            let is_gone = |found: &&RelPath| {
                found
                    .split()
                    .is_some_and(|(above, name)| above == path && !seen.contains(&name))
            };
            let gone: Vec<RelPath> = self.below(&path).filter(is_gone).cloned().collect();
            for path in gone {
                self.no_longer(&path)?;
            }
        }
        let mut told = frame.told;
        told.unreadable += u64::from(frame.failed.is_some());
        told.keys.shrink_to_fit();
        let folder = Folder {
            stat: frame.before.brief(),
            key: key(&frame.before.identity(self.place.fs_id)),
            is_changed: reading == Reading::Changed,
            told,
            pass: self.pass,
        };
        self.folders.insert(path.clone(), folder);
        self.read.push(path.clone());
        self.tell(ScanEvent::FolderEnd {
            path: &path,
            reading,
        })
    }

    /// Reads all names of `folder` once. The first time (`after` is `None`) everything but
    /// subfolders is told; each time the next subfolders are noted.
    fn pass(
        &mut self,
        frame: &mut Frame,
        folder: &OwnedFd,
        after: Option<&Name>,
    ) -> Result<(), Error> {
        let limit = self.options.pending_folders;
        let limit = limit
            .saturating_sub(self.held)
            .max(limit.min(FEWEST))
            .max(1);
        // The smallest names after `after`; the largest of them on top.
        let mut next: BinaryHeap<Name> = BinaryHeap::new();
        let mut more = false;
        let mut buffer = std::mem::take(&mut self.buffer);
        let result = self.names(frame, folder, &mut buffer, after.is_none(), |name| {
            if after.is_some_and(|after| name <= *after) {
                return;
            }
            next.push(name);
            if next.len() > limit {
                next.pop();
                more = true;
            }
        });
        self.buffer = buffer;
        result?;
        step("read a folder again")?;
        // The names are whole only if nothing was added, removed or renamed meanwhile.
        match Stat::of(folder) {
            Ok(now) => {
                let before = &frame.before;
                if now.brief() != before.brief() {
                    frame.changed = true;
                }
            }
            Err(errno) => frame.failed = Some(Unreadable::from_errno(errno)),
        }
        frame.pending = next.into_sorted_vec();
        self.held += frame.pending.len();
        #[cfg(any(test, feature = "testing"))]
        {
            self.most_held = self.most_held.max(self.held);
        }
        if more && frame.failed.is_none() {
            frame.more_after = frame.pending.last().cloned();
        }
        frame.pending.reverse();
        Ok(())
    }

    fn names(
        &mut self,
        frame: &mut Frame,
        folder: &OwnedFd,
        buffer: &mut [MaybeUninit<u8>],
        first: bool,
        mut subfolder: impl FnMut(Name),
    ) -> Result<(), Error> {
        let open = match readable(folder) {
            Ok(open) => open,
            Err(errno) => {
                frame.failed = Some(Unreadable::from_errno(errno));
                return Ok(());
            }
        };
        let mut entries = RawDir::new(&open, buffer);
        while let Some(entry) = entries.next() {
            let entry = match entry {
                Ok(entry) => entry,
                Err(Errno::INTR) => continue,
                Err(Errno::NOENT) => {
                    // The folder itself was deleted while it was read.
                    frame.changed = true;
                    return Ok(());
                }
                Err(errno) => {
                    frame.failed = Some(Unreadable::from_errno(errno));
                    return Ok(());
                }
            };
            let bytes = entry.file_name().to_bytes();
            if bytes == b"." || bytes == b".." {
                continue;
            }
            let Ok(name) = Name::from_disk(std::ffi::OsStr::from_bytes(bytes)) else {
                // No Linux file system gives such a name; whatever it is, the folder is not whole.
                frame.failed = Some(Unreadable::Failed(Errno::NAMETOOLONG.raw_os_error()));
                continue;
            };
            let top = self.place.is_root && frame.path.is_root();
            if top && name.as_os_str() == MARKER {
                continue;
            }
            let reason = if let Some(name) = TempName::from_name(&name) {
                if first {
                    frame.told.temporaries.push(name);
                }
                Some(SkipReason::Temporary)
            } else if name.is_marker() {
                Some(SkipReason::Marker)
            } else if top && name.is_system_at_top() {
                Some(SkipReason::System)
            } else {
                None
            };
            if let Some(reason) = reason {
                if first {
                    // A user's file on its way out of a replacement is there too.
                    if let Ok(Some(stat)) = self.place.tree.stat_at(folder, name.as_os_str()) {
                        let who = stat.identity(self.place.fs_id);
                        frame.told.keys.push(key(&who));
                    }
                    self.tell_item(
                        &mut frame.told,
                        ScanEvent::Skipped {
                            folder: &frame.path,
                            name: &name,
                            reason,
                        },
                    )?;
                }
                continue;
            }
            match entry.file_type() {
                FileType::Directory => subfolder(name),
                FileType::Unknown => {
                    if let Some(name) = self.other(frame, folder.as_fd(), name, first)? {
                        subfolder(name);
                    }
                }
                _ if first => {
                    if let Some(name) = self.other(frame, folder.as_fd(), name, first)? {
                        // It was no folder a moment ago.
                        frame.changed = true;
                        subfolder(name);
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Looks at the item `name` and tells what it is (`first`); gives the name back when it is a
    /// folder.
    fn other(
        &mut self,
        frame: &mut Frame,
        fd: std::os::fd::BorrowedFd<'_>,
        name: Name,
        first: bool,
    ) -> Result<Option<Name>, Error> {
        let folder = &frame.path;
        step("look at an item")?;
        let stat = match self.place.tree.stat_at(fd, name.as_os_str()) {
            Ok(None) => {
                if first {
                    self.tell_item(
                        &mut frame.told,
                        ScanEvent::Skipped {
                            folder,
                            name: &name,
                            reason: SkipReason::OtherFileSystem,
                        },
                    )?;
                }
                return Ok(None);
            }
            Ok(Some(stat)) => Ok(stat),
            Err(errno) => Err(errno),
        };
        let stat = match stat {
            Ok(stat) => stat,
            Err(Errno::NOENT) => {
                frame.changed = true;
                return Ok(None);
            }
            Err(_) if !first => return Ok(None),
            Err(errno) => {
                self.tell_item(
                    &mut frame.told,
                    ScanEvent::Unreadable {
                        folder,
                        name: &name,
                        reason: Unreadable::from_errno(errno),
                    },
                )?;
                return Ok(None);
            }
        };
        if stat.is_dir() {
            return Ok(Some(name));
        }
        if !first {
            return Ok(None);
        }
        let who = stat.identity(self.place.fs_id);
        frame.told.keys.push(key(&who));
        let full_len = self.place.outer_len + folder.len() + 1 + name.as_os_str().len();
        let reason = match stat.item(self.place.fs_id) {
            _ if stat.volume != self.place.tree.volume() => SkipReason::OtherFileSystem,
            Item::File(_) if full_len > PATH_MAX => SkipReason::PathTooLong,
            Item::File(state) => {
                self.tell_item(
                    &mut frame.told,
                    ScanEvent::File {
                        folder,
                        name: &name,
                        state,
                    },
                )?;
                return Ok(None);
            }
            Item::Link(_) => SkipReason::Link,
            Item::Special(_) | Item::Folder(_) => SkipReason::Special,
        };
        self.tell_item(
            &mut frame.told,
            ScanEvent::Skipped {
                folder,
                name: &name,
                reason,
            },
        )?;
        Ok(None)
    }
}
