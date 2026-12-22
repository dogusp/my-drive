//! The watcher's state: events in, places to look at out. It never blocks and takes the time as
//! an argument; the thread around it (`watcher.rs`) waits.
//!
//! Three rules keep the hint complete:
//!
//! 1. **Watch, then list, through one descriptor.** A folder is opened, watched and listed as
//!    the same open folder, so what is created in it meanwhile is in the listing or in an event.
//! 2. **The disk is asked, not the event.** An event about a folder makes the worker look at
//!    what is at that name now. A folder already watched is recognised by its watch, so a move
//!    keeps the watches below it, and an event that is out of date does no harm: the last event
//!    about a name comes after the last change to it.
//! 3. **What cannot be resolved is tried again** once the queue is empty, and what was lost
//!    (an overflow) makes a new walk over everything.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ffi::{OsStr, OsString},
    os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use rustix::{
    fs::{FileType, OFlags, inotify::ReadFlags},
    io::Errno,
};

use crate::{
    error::{RootLost, StartError, Stopped},
    folders::Folders,
    kernel::{Event, Kernel, Limit, LimitKind, Opener, io_error, is_instance_limit, subfolders},
    mounts::Mounts,
    own::Own,
    pending::{Names, Open, Pending, after},
    report::{Depth, Mode, OpenFile, Place, Report, Scan, Update},
    root::{self, NotOpened, Root},
    watcher::{Kind, Options},
};

/// Folders listed in one turn, before events are read again.
const WALK: usize = 256;
/// Batches of events read in one turn, before the walk goes on.
const READS: usize = 64;
/// Folders waiting to be tried again; more make a new walk.
const MOST_LATER: usize = 4_096;
/// Folders without permission that are remembered by name, and paths and open files named to
/// the engine.
const MOST_NAMED: usize = 1_000;
/// The two halves of a move come one right after the other; how long to wait for the second.
const HALF_MOVE: Duration = Duration::from_millis(100);

/// Why a turn could not be finished.
enum Fault {
    Stop(Stopped),
    /// No more watches.
    Limit,
    /// Out of descriptors or memory for now: the turn is left and taken again later.
    Busy(Errno),
}

impl From<RootLost> for Fault {
    fn from(lost: RootLost) -> Self {
        Self::Stop(lost.into())
    }
}

impl From<Errno> for Fault {
    fn from(error: Errno) -> Self {
        if root::is_shortage(error) {
            Self::Busy(error)
        } else {
            Self::Stop(io_error(error).into())
        }
    }
}

impl From<NotOpened> for Fault {
    fn from(not_opened: NotOpened) -> Self {
        match not_opened {
            NotOpened::Lost(lost) => lost.into(),
            NotOpened::Busy(error) => Self::Busy(error),
        }
    }
}

/// Something to try again once every waiting event was read.
#[derive(Debug)]
enum Later {
    /// Look at the folder of this name; its parent was not where it was thought to be.
    Attach(i32, Box<OsStr>),
    /// List this folder (the second is the place that covers it).
    List(i32, i32),
    /// This folder said it was moved: is it still in the sync folder?
    Verify(i32),
}

/// What opening a known folder by its path gave.
enum Opened {
    Is(OwnedFd),
    /// Another folder is there, or none.
    Not,
    Denied,
    /// Out of descriptors or memory for now.
    Busy,
}

/// Watching given up because of a limit.
#[derive(Debug)]
struct Timed {
    limit: Limit,
    next_scan: Instant,
    next_retry: Instant,
}

/// The first half of a move.
#[derive(Debug)]
struct HalfMove {
    cookie: u32,
    at: Instant,
    open: Option<Open>,
    /// Where it left; none when that name is skipped.
    from: Option<(i32, Box<OsStr>)>,
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts, not states of one machine"
)]
pub(crate) struct Worker {
    root: Root,
    options: Options,
    opener: Opener,
    own: Arc<Mutex<Own>>,
    stop: Arc<AtomicBool>,
    kernel: Option<Box<dyn Kernel>>,
    folders: Folders,
    pending: Pending,
    /// Folders to list, each with the place that covers it in a report.
    queue: Vec<(i32, i32)>,
    later: Vec<Later>,
    later_at: Instant,
    /// Events were read since `later` was last tried.
    moved_on: bool,
    /// Something in `later` waits for descriptors or memory, not for an event.
    busy: bool,
    unreadable: BTreeSet<(i32, Box<OsStr>)>,
    /// Folders that said they were moved, and permissions keep from finding out where to.
    unverified: BTreeSet<i32>,
    /// Names in watched folders where a known folder may be no more, to verify when every event
    /// was read; and how many were added.
    doubted: HashMap<i32, HashSet<Box<OsStr>>>,
    doubted_count: usize,
    /// There were more than are remembered.
    more_unreadable: bool,
    retry_unreadable: bool,
    /// Folders the disk could not list to the end.
    broken: BTreeSet<i32>,
    /// When to try what was refused again though nothing said it changed: the `broken` ones,
    /// and everything when there are more than are remembered.
    refused_at: Option<Instant>,
    /// Which folders cannot be read may have changed since the engine was told.
    tell_unreadable: bool,
    /// The number of the current walk over everything, and whether it still goes on.
    round: u32,
    sweeping: bool,
    /// Since when a new walk over everything is wanted.
    resync: Option<Instant>,
    last_event: Instant,
    half_move: Option<HalfMove>,
    timed: Option<Timed>,
    mode: Option<Mode>,
    mode_changed: bool,
    mounts: Option<Mounts>,
    mounted: BTreeSet<PathBuf>,
    mounts_changed: bool,
    /// Out of descriptors or memory: nothing is tried before this.
    rest_until: Option<Instant>,
    /// The first report was made: everything.
    begun: bool,
    /// The sync folder, open only during a turn so its disk can be unmounted.
    open_root: Option<Arc<OwnedFd>>,
    events: Vec<Event>,
}

impl Worker {
    pub(crate) fn new(
        options: Options,
        folder: BorrowedFd<'_>,
        opener: Opener,
        own: Arc<Mutex<Own>>,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, StartError> {
        let root = Root::new(options.path.clone(), folder).map_err(io_error)?;
        drop(root.open().map_err(|error| match error {
            NotOpened::Lost(lost) => StartError::Root(lost),
            NotOpened::Busy(error) => StartError::Io(io_error(error)),
        })?);
        let now = Instant::now();
        let mut worker = Self {
            root,
            options,
            opener,
            own,
            stop,
            kernel: None,
            folders: Folders::default(),
            pending: Pending::default(),
            queue: Vec::new(),
            later: Vec::new(),
            later_at: now,
            moved_on: false,
            busy: false,
            unreadable: BTreeSet::new(),
            unverified: BTreeSet::new(),
            doubted: HashMap::new(),
            doubted_count: 0,
            more_unreadable: false,
            retry_unreadable: false,
            broken: BTreeSet::new(),
            refused_at: None,
            tell_unreadable: false,
            round: 0,
            sweeping: false,
            resync: None,
            last_event: now,
            half_move: None,
            timed: None,
            mode: None,
            mode_changed: false,
            mounts: None,
            mounted: BTreeSet::new(),
            mounts_changed: false,
            rest_until: None,
            begun: false,
            open_root: None,
            events: Vec::new(),
        };
        worker.watch_mounts(folder);
        Ok(worker)
    }

    /// Without the mount table only mounts inside the sync folder go unnoticed until the next
    /// full scan, so that is no reason not to start.
    fn watch_mounts(&mut self, folder: BorrowedFd<'_>) {
        let opened = std::fs::read_link(format!("/proc/self/fd/{}", folder.as_raw_fd()))
            .and_then(Mounts::open)
            .and_then(|mut mounts| {
                self.mounted = mounts.below_root()?;
                Ok(mounts)
            });
        match opened {
            Ok(mounts) => self.mounts = Some(mounts),
            Err(error) => tracing::warn!(%error, "mounts inside the sync folder are not watched"),
        }
    }

    /// Opens an inotify instance and begins the walk over everything.
    fn start(&mut self, now: Instant) -> Result<(), Fault> {
        let folder = self.root()?;
        let mut kernel = match (self.opener)() {
            Ok(kernel) => kernel,
            Err(error) if is_instance_limit(error) => {
                return self.give_up(LimitKind::Instances, now);
            }
            Err(error) => return Err(error.into()),
        };
        let root = match kernel.add(folder.as_fd()) {
            Ok(root) => root,
            Err(Errno::NOSPC) => return self.give_up(LimitKind::Watches, now),
            Err(error) => return Err(error.into()),
        };
        self.kernel = Some(kernel);
        self.folders = Folders::with_root(root);
        self.pending = Pending::with_root(root);
        self.last_event = now;
        self.sweep(now);
        Ok(())
    }

    /// Begins a walk over everything; what it does not come across is forgotten at its end.
    fn sweep(&mut self, now: Instant) {
        let root = self.folders.root();
        self.round = self.round.checked_add(1).unwrap_or(1);
        self.queue = vec![(root, root)];
        self.later.clear();
        self.unreadable.clear();
        self.unverified.clear();
        self.doubted.clear();
        self.doubted_count = 0;
        self.more_unreadable = false;
        self.broken.clear();
        self.sweeping = true;
        self.resync = None;
        self.pending.tree(root, now);
    }

    /// A limit was reached: gives every watch back, so other programs are not left without, and
    /// scans at an interval instead.
    fn give_up(&mut self, kind: LimitKind, now: Instant) -> Result<(), Fault> {
        let granted = self.folders.len() as u64;
        self.kernel = None;
        self.folders = Folders::default();
        self.pending = Pending::default();
        self.queue = Vec::new();
        self.later = Vec::new();
        self.unreadable.clear();
        self.unverified.clear();
        self.doubted.clear();
        self.doubted_count = 0;
        self.more_unreadable = false;
        self.broken.clear();
        self.sweeping = false;
        self.resync = None;
        self.half_move = None;
        let limit = Limit::new(kind, kind.current(), self.count_folders()?, granted);
        tracing::warn!(
            setting = kind.setting(),
            current = limit.current,
            folders = limit.folders,
            "a limit keeps the sync folder from being watched; scanning at an interval"
        );
        let next_scan = self.timed.as_ref().map_or(now, |timed| timed.next_scan);
        self.timed = Some(Timed {
            limit,
            next_scan,
            next_retry: after(now, self.options.timing.retry),
        });
        self.set_mode(Mode::Timed(limit));
        Ok(())
    }

    fn set_mode(&mut self, mode: Mode) {
        if self.mode.as_ref() != Some(&mode) {
            self.mode = Some(mode);
            self.mode_changed = true;
        }
    }

    /// The watches this sync folder needs.
    fn count_folders(&mut self) -> Result<u64, Fault> {
        let root = self.root()?;
        let mut waiting = vec![PathBuf::new()];
        let mut count = 0;
        while let Some(path) = waiting.pop() {
            count += 1;
            if self.stop.load(Ordering::Relaxed) {
                break;
            }
            // One that cannot be opened cannot be watched either; it is only counted.
            if let Ok(folder) = root::open_folder(root.as_fd(), &path) {
                let _ = subfolders(folder.as_fd(), &mut |name| {
                    if !(self.options.skip)(name, Kind::Folder) {
                        waiting.push(path.join(name));
                    }
                });
            }
        }
        Ok(count)
    }

    /// The sync folder, checked once a turn.
    fn root(&mut self) -> Result<Arc<OwnedFd>, NotOpened> {
        if let Some(root) = &self.open_root {
            return Ok(Arc::clone(root));
        }
        let root = Arc::new(self.root.open()?);
        self.open_root = Some(Arc::clone(&root));
        Ok(root)
    }

    fn finish_turn<T: Default>(
        &mut self,
        result: Result<T, Fault>,
        now: Instant,
    ) -> Result<T, Stopped> {
        let mut result = match result {
            Err(Fault::Limit) => self.give_up(LimitKind::Watches, now).map(|()| T::default()),
            other => other,
        };
        self.open_root = None;
        if let Err(Fault::Busy(error)) = result {
            tracing::warn!(%error, "out of resources; trying again soon");
            self.rest_until = Some(after(now, self.options.timing.settle));
            result = Ok(T::default());
        }
        result.map_err(|fault| match fault {
            Fault::Stop(stopped) => stopped,
            // Neither is left: giving up needs no watches, and a shortage was dealt with.
            Fault::Limit => io_error(Errno::NOSPC).into(),
            Fault::Busy(error) => io_error(error).into(),
        })
    }

    /// Reads events and walks on a little. Returns how many events there were.
    pub(crate) fn turn(&mut self, now: Instant) -> Result<usize, Stopped> {
        if self.rest_until.is_some_and(|until| now < until) {
            return Ok(0);
        }
        self.rest_until = None;
        let ready = if self.kernel.is_some() {
            Ok(())
        } else {
            self.try_start(now)
        };
        let result = ready.and_then(|()| {
            if self.kernel.is_some() {
                return self.watching_turn(now);
            }
            if std::mem::take(&mut self.mounts_changed) {
                self.look_at_mounts(now)?;
            }
            Ok(0)
        });
        self.finish_turn(result, now)
    }

    /// Starts watching: at first, and again when a limit may have been lifted.
    fn try_start(&mut self, now: Instant) -> Result<(), Fault> {
        let Some(timed) = &self.timed else {
            return self.start(now);
        };
        // Looked at with each scan, not more often.
        if now < timed.next_scan && now < timed.next_retry {
            return Ok(());
        }
        let raised = timed.limit.kind.current() > timed.limit.current;
        if raised || now >= timed.next_retry {
            self.start(now)?;
        }
        Ok(())
    }

    fn watching_turn(&mut self, now: Instant) -> Result<usize, Fault> {
        // First, and once for the whole turn: events that were read cannot be put back.
        if let Err(not_opened) = self.root() {
            return Err(match not_opened {
                NotOpened::Lost(lost) => self.why_lost(lost)?.into(),
                busy @ NotOpened::Busy(_) => busy.into(),
            });
        }
        let mut count = 0;
        let mut drained = false;
        for _ in 0..READS {
            let mut events = std::mem::take(&mut self.events);
            events.clear();
            if let Some(kernel) = &mut self.kernel {
                kernel.read(&mut events)?;
            }
            count += events.len();
            drained = events.is_empty();
            for event in events.drain(..) {
                self.event(event, now)?;
            }
            self.events = events;
            if drained {
                break;
            }
        }
        if count > 0 {
            self.last_event = now;
            self.moved_on = true;
        }
        if drained {
            if std::mem::take(&mut self.mounts_changed) {
                self.look_at_mounts(now)?;
            }
            self.verify_doubted(now)?;
            self.try_later(now)?;
            self.try_unreadable(now)?;
            self.resolve_unsure(now)?;
            if self.resync_due().is_some_and(|due| due <= now) {
                self.sweep(now);
            }
        }
        for _ in 0..WALK {
            let Some((folder, top)) = self.queue.pop() else {
                break;
            };
            self.list(folder, top, now)?;
        }
        if self.sweeping && self.queue.is_empty() && self.later.is_empty() {
            self.end_sweep();
        }
        if drained && !self.walking() && std::mem::take(&mut self.tell_unreadable) {
            self.say_watching();
        }
        Ok(count)
    }

    /// The sync folder is not at its path: the events may say more exactly why.
    fn why_lost(&mut self, lost: RootLost) -> Result<RootLost, Fault> {
        let mut events = Vec::new();
        for _ in 0..READS {
            events.clear();
            if let Some(kernel) = &mut self.kernel {
                kernel.read(&mut events)?;
            }
            for event in events.iter().filter(|e| e.watch == self.folders.root()) {
                if event.flags.contains(ReadFlags::UNMOUNT) {
                    return Ok(RootLost::Unmounted);
                }
                if event.flags.contains(ReadFlags::DELETE_SELF) {
                    return Ok(RootLost::Deleted);
                }
            }
            if events.is_empty() {
                break;
            }
        }
        Ok(lost)
    }

    fn end_sweep(&mut self) {
        self.sweeping = false;
        for folder in self.folders.not_in_round(self.round) {
            self.forget(folder);
        }
        if self.resync.is_none() {
            self.timed = None;
            tracing::debug!(folders = self.folders.len(), "every folder is watched");
            self.say_watching();
        }
    }

    fn say_watching(&mut self) {
        let unreadable = self
            .unreadable
            .iter()
            .filter_map(|(folder, name)| Some(self.folders.path(*folder)?.join(&**name)))
            .chain(
                self.broken
                    .iter()
                    .filter_map(|folder| self.folders.path(*folder)),
            )
            .take(MOST_NAMED)
            .collect();
        // The number of folders changes all the time and alone is no news.
        let known = match &self.mode {
            Some(Mode::Watching {
                unreadable: known, ..
            }) => *known == unreadable,
            _ => false,
        };
        if !known {
            self.set_mode(Mode::Watching {
                folders: self.folders.len(),
                unreadable,
            });
        }
    }

    /// Wants a new walk over everything.
    fn want_resync(&mut self, now: Instant) {
        self.resync.get_or_insert(now);
        self.pending.tree(self.folders.root(), now);
    }

    /// When it begins: after the burst that made it necessary, or it would only be lost again.
    fn resync_due(&self) -> Option<Instant> {
        let timing = &self.options.timing;
        self.resync
            .map(|since| after(self.last_event, timing.settle).min(after(since, timing.longest)))
    }

    // Events

    fn event(&mut self, event: Event, now: Instant) -> Result<(), Fault> {
        let flags = event.flags;
        if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
            tracing::info!("the kernel's queue overflowed; walking over the sync folder again");
            self.want_resync(now);
            self.pending.doubt_open();
            self.pending.open_unknown(now);
            return Ok(());
        }
        let Some(name) = event.name else {
            return self.folder_event(event.watch, flags, now);
        };
        let kind = if flags.contains(ReadFlags::ISDIR) {
            Kind::Folder
        } else {
            Kind::Other
        };
        // An unknown folder: left over from a watch already removed.
        if !self.folders.contains(event.watch) || (self.options.skip)(&name, kind) {
            // Nothing to report, but it is half of a move all the same.
            if flags.contains(ReadFlags::MOVED_FROM) {
                self.first_half(event.cookie, None, None, now);
            } else if flags.contains(ReadFlags::MOVED_TO) {
                self.second_half(event.cookie);
            }
            return Ok(());
        }
        match kind {
            Kind::Folder => {
                self.folder_changed(event.watch, &name, flags, event.cookie, now)?;
            }
            Kind::Other => self.file_changed(event.watch, &name, flags, event.cookie, now),
        }
        Ok(())
    }

    /// An event about a watched folder itself.
    fn folder_event(&mut self, folder: i32, flags: ReadFlags, now: Instant) -> Result<(), Fault> {
        if folder == self.folders.root() {
            if flags.contains(ReadFlags::UNMOUNT) {
                return Err(RootLost::Unmounted.into());
            }
            if flags.intersects(ReadFlags::DELETE_SELF | ReadFlags::IGNORED) {
                return Err(RootLost::Deleted.into());
            }
            if flags.contains(ReadFlags::MOVE_SELF) {
                // Moved away and back again is no loss. Looked at anew, not from this turn.
                let known = self.open_root.take();
                match self.root() {
                    // Asked again before the report this makes; the turn goes on, or the events
                    // read with this one were lost.
                    Err(NotOpened::Busy(_)) => {
                        self.open_root = known;
                        self.pending.tree(folder, now);
                    }
                    other => drop(other?),
                }
            }
            if flags.contains(ReadFlags::ATTRIB) {
                self.retry_unreadable = true;
                self.pending.tree(folder, now);
            }
        } else if self.folders.contains(folder) {
            if flags.intersects(ReadFlags::IGNORED | ReadFlags::UNMOUNT) {
                self.forget(folder);
            } else if flags.contains(ReadFlags::MOVE_SELF) {
                self.try_again(Later::Verify(folder), now);
            } else if flags.contains(ReadFlags::ATTRIB) {
                // It may have become readable: then what is in it was never seen.
                self.retry_unreadable = true;
                self.pending.tree(folder, now);
            }
        }
        Ok(())
    }

    /// A folder in a watched folder came, went or changed its permissions.
    fn folder_changed(
        &mut self,
        parent: i32,
        name: &OsStr,
        flags: ReadFlags,
        cookie: u32,
        now: Instant,
    ) -> Result<(), Fault> {
        self.pending.entry(parent, name, now);
        if flags.contains(ReadFlags::MOVED_FROM) {
            self.first_half(cookie, None, Some((parent, Box::from(name))), now);
        }
        if flags.contains(ReadFlags::MOVED_TO) {
            self.second_half(cookie);
        }
        if flags.intersects(ReadFlags::MOVED_FROM | ReadFlags::DELETE) {
            // Its own watch says the rest of a move.
            self.tell_unreadable |= self.unreadable.remove(&(parent, Box::from(name)));
        }
        if flags.contains(ReadFlags::DELETE) || !self.unverified.is_empty() {
            // A deleted folder says so itself only once nobody has a file open that was in it,
            // and until then its files would be told under a path that may be another's by now.
            // And one that could not be verified may be now.
            self.doubted.entry(parent).or_default().insert(name.into());
            self.doubted_count += 1;
            if self.doubted_count >= MOST_LATER {
                self.verify_doubted(now)?;
            }
        }
        if !flags.contains(ReadFlags::DELETE) {
            // Also when it moved away: two names exchanged (`RENAME_EXCHANGE`) are told as two moves,
            // the second one away from a name where the first one just put something. And also
            // when its permissions changed, which it cannot say itself while it is not watched.
            self.attach(parent, name, now)?;
        }
        Ok(())
    }

    /// Anything but a folder came, went or changed.
    fn file_changed(
        &mut self,
        folder: i32,
        name: &OsStr,
        flags: ReadFlags,
        cookie: u32,
        now: Instant,
    ) {
        if flags.contains(ReadFlags::CREATE) {
            self.pending.closed(folder, name);
            self.pending
                .written(folder, name, true, &self.options.timing, now);
        } else if flags.contains(ReadFlags::MODIFY) {
            self.pending
                .written(folder, name, false, &self.options.timing, now);
        } else if flags.contains(ReadFlags::MOVED_FROM) {
            let mut open = self.pending.closed(folder, name);
            if let Some(open) = &mut open
                && open
                    .moved_in
                    .is_some_and(|at| now.saturating_duration_since(at) < HALF_MOVE)
            {
                // Perhaps the second move of an exchange: then it is still here, and what moves
                // on is another file. Nobody says which, so both are open until quiet.
                *open = open.doubted();
                let here = Open {
                    moved_in: None,
                    ..*open
                };
                self.pending.put_open(folder, name, here);
            }
            self.first_half(cookie, open, Some((folder, Box::from(name))), now);
            self.pending.entry(folder, name, now);
        } else if flags.contains(ReadFlags::MOVED_TO) {
            // Still being written under its new name. The move is reported with the rest. In an
            // exchange the file that was here moves on next, so what is known of it stays too.
            let replaced = self.pending.closed(folder, name).map(Open::doubted);
            // From outside the sync folder, or from a name nothing is known about.
            let from_unknown = self
                .half_move
                .as_ref()
                .is_none_or(|half| half.cookie != cookie || half.from.is_none());
            if from_unknown {
                // Perhaps a program is writing to it.
                self.pending.open_unknown(now);
            }
            if let Some(open) = self.second_half(cookie).or(replaced) {
                self.pending.put_open(
                    folder,
                    name,
                    Open {
                        moved_in: Some(now),
                        ..open
                    },
                );
            }
            self.pending.entry(folder, name, now);
        } else if flags.intersects(ReadFlags::CLOSE_WRITE | ReadFlags::DELETE) {
            self.pending.closed(folder, name);
            self.pending.entry(folder, name, now);
        } else if flags.contains(ReadFlags::ATTRIB) && !self.pending.is_due_later(folder, name) {
            self.pending.entry(folder, name, now);
        }
    }

    /// Something was moved away; where to is said next, if it stayed in the sync folder.
    fn first_half(
        &mut self,
        cookie: u32,
        open: Option<Open>,
        from: Option<(i32, Box<OsStr>)>,
        now: Instant,
    ) {
        self.half_move = Some(HalfMove {
            cookie,
            at: now,
            open,
            from,
        });
    }

    /// Ends the wait for the second half of a move.
    fn second_half(&mut self, cookie: u32) -> Option<Open> {
        self.half_move
            .take_if(|half| half.cookie == cookie)
            .and_then(|half| half.open)
    }

    // The tree of watches

    /// Opens a known folder by its path and makes sure it is the one that is watched.
    fn open_known(&mut self, folder: i32) -> Result<Opened, Fault> {
        let Some(path) = self.folders.path(folder) else {
            return Ok(Opened::Not);
        };
        let root = self.root()?;
        let opened = match root::open_folder(root.as_fd(), &path) {
            Ok(opened) => opened,
            Err(error) => return self.refused_known(folder, error),
        };
        Ok(match self.watch(opened.as_fd())? {
            Ok(watch) if watch == folder => Opened::Is(opened),
            Ok(watch) => {
                self.unwatch_stranger(watch);
                Opened::Not
            }
            Err(error) => return self.refused_known(folder, error),
        })
    }

    /// The sync folder itself just let itself be opened by its path. If it cannot be used the way
    /// everything below it is (`openat2` missing or forbidden), nothing can be watched.
    fn refused_known(&self, folder: i32, error: Errno) -> Result<Opened, Fault> {
        match refused(error) {
            Opened::Busy => Ok(Opened::Busy),
            _ if folder == self.folders.root() => Err(root::unreachable(error).into()),
            other => Ok(other),
        }
    }

    /// Watches an open folder. The outer error ends the turn.
    fn watch(&mut self, folder: BorrowedFd<'_>) -> Result<Result<i32, Errno>, Fault> {
        match self.kernel.as_mut().map(|kernel| kernel.add(folder)) {
            Some(Err(Errno::NOSPC)) => Err(Fault::Limit),
            Some(result) => Ok(result),
            None => Ok(Err(Errno::BADF)),
        }
    }

    /// Asking which folder it is watched it; if it is nobody we know, its own event will come.
    fn unwatch_stranger(&mut self, watch: i32) {
        if !self.folders.contains(watch)
            && let Some(kernel) = &mut self.kernel
        {
            kernel.remove(watch);
        }
    }

    /// Looks at the folder that is at this name now, after an event about it.
    fn attach(&mut self, parent: i32, name: &OsStr, now: Instant) -> Result<(), Fault> {
        match self.open_known(parent)? {
            Opened::Is(folder) => self.attach_in(folder.as_fd(), parent, name, None, now),
            Opened::Not => {
                self.try_again(Later::Attach(parent, Box::from(name)), now);
                Ok(())
            }
            Opened::Denied => {
                self.not_readable(parent, name);
                Ok(())
            }
            Opened::Busy => {
                self.busy = true;
                self.try_again(Later::Attach(parent, Box::from(name)), now);
                Ok(())
            }
        }
    }

    /// The same with the parent open. `top` is the place that covers it in a report, or none
    /// when it needs its own.
    fn attach_in(
        &mut self,
        folder: BorrowedFd<'_>,
        parent: i32,
        name: &OsStr,
        top: Option<i32>,
        now: Instant,
    ) -> Result<(), Fault> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
        let watched = match root::open_below(folder, name, flags) {
            Ok(child) => self.watch(child.as_fd())?,
            Err(error) => Err(error),
        };
        let watch = match watched {
            Ok(watch) => watch,
            Err(error) => {
                match refused(error) {
                    Opened::Denied => self.not_readable(parent, name),
                    Opened::Busy => {
                        self.busy = true;
                        self.try_again(Later::Attach(parent, Box::from(name)), now);
                    }
                    // Gone, or a mount: its event comes, or the mount table's.
                    Opened::Is(_) | Opened::Not => {}
                }
                return Ok(());
            }
        };
        self.tell_unreadable |= self.unreadable.remove(&(parent, Box::from(name)));
        match self.folders.place(watch) {
            Some((known, at)) if known == parent && at == name => {}
            Some(_) => {
                // Moved here. Its watch, and those below it, saw everything meanwhile.
                if self.folders.relocate(watch, parent, name).is_err() {
                    self.want_resync(now);
                    return Ok(());
                }
                // Until now what is in it was looked for at its old path, and whatever took that
                // may have refused.
                self.retry_unreadable |=
                    !(self.unreadable.is_empty() && self.unverified.is_empty());
                self.pending.tree(watch, now);
            }
            // The sync folder inside itself cannot be: nothing below it leads to it.
            None if self.folders.contains(watch) => return Ok(()),
            None => {
                self.folders.insert(watch, parent, name);
                self.pending.tree(top.unwrap_or(watch), now);
            }
        }
        if self.folders.round(watch) != Some(self.round) {
            self.queue.push((watch, top.unwrap_or(watch)));
        }
        Ok(())
    }

    /// Lists a watched folder and watches the folders in it.
    fn list(&mut self, folder: i32, top: i32, now: Instant) -> Result<(), Fault> {
        if self
            .folders
            .round(folder)
            .is_none_or(|round| round == self.round)
        {
            return Ok(());
        }
        // Moved out of the place that covered it, or that place is gone.
        let top = if self.folders.is_within(folder, top) {
            top
        } else {
            folder
        };
        let open = match self.open_known(folder)? {
            Opened::Is(open) => open,
            Opened::Denied => {
                if let Some((parent, name)) = self.folders.place(folder) {
                    let name: Box<OsStr> = Box::from(name);
                    self.not_readable(parent, &name);
                }
                return Ok(());
            }
            other => {
                self.busy |= matches!(other, Opened::Busy);
                self.try_again(Later::List(folder, top), now);
                return Ok(());
            }
        };
        self.pending.tree(top, now);
        // A file in it may have been opened before it was watched.
        self.pending.open_unknown(now);
        self.folders.set_round(folder, self.round);
        let mut names: Vec<OsString> = Vec::new();
        let listed = self.kernel.as_mut().map_or(Ok(()), |kernel| {
            kernel.folders_in(open.as_fd(), &mut |name| {
                if !(self.options.skip)(name, Kind::Folder) {
                    names.push(name.to_owned());
                }
            })
        });
        if let Err(error) = listed {
            // What was found is watched; the rest is tried again, and the user is told.
            tracing::warn!(%error, "a folder could not be listed to the end");
            if self.broken.len() < MOST_NAMED {
                self.tell_unreadable |= self.broken.insert(folder);
            } else {
                self.more_unreadable = true;
            }
            self.refuse_until_later(now);
        } else {
            self.tell_unreadable |= self.broken.remove(&folder);
        }
        for name in names {
            self.attach_in(open.as_fd(), folder, &name, Some(top), now)?;
        }
        Ok(())
    }

    fn forget(&mut self, folder: i32) {
        for watch in self.folders.remove(folder) {
            self.pending.forget(watch);
            self.broken.remove(&watch);
            if let Some(kernel) = &mut self.kernel {
                kernel.remove(watch);
            }
        }
    }

    fn not_readable(&mut self, parent: i32, name: &OsStr) {
        if self.unreadable.len() < MOST_NAMED {
            self.tell_unreadable |= self.unreadable.insert((parent, Box::from(name)));
        } else {
            self.more_unreadable = true;
        }
    }

    fn not_verifiable(&mut self, folder: i32) {
        if self.unverified.len() < MOST_NAMED {
            self.unverified.insert(folder);
        } else {
            self.more_unreadable = true;
        }
    }

    fn refuse_until_later(&mut self, now: Instant) {
        self.refused_at
            .get_or_insert(after(now, self.options.timing.timed_scan));
    }

    /// Permissions changed somewhere, or some time went by: perhaps a folder can be read now.
    fn try_unreadable(&mut self, now: Instant) -> Result<(), Fault> {
        if self.refused_at.is_some_and(|at| at <= now) {
            self.refused_at = None;
            if self.more_unreadable {
                self.want_resync(now);
                return Ok(());
            }
            for folder in std::mem::take(&mut self.broken) {
                self.folders.set_round(folder, 0);
                self.queue.push((folder, folder));
            }
            self.retry_unreadable = true;
        }
        if !std::mem::take(&mut self.retry_unreadable) {
            return Ok(());
        }
        if self.more_unreadable {
            // One whose own permissions changed was looked at when it said so. Among those not
            // remembered may be some below it: a walk finds them, but not one for every change.
            self.refuse_until_later(now);
        }
        for (parent, name) in std::mem::take(&mut self.unreadable) {
            if self.folders.contains(parent) {
                self.attach(parent, &name, now)?;
            }
        }
        for folder in std::mem::take(&mut self.unverified) {
            self.verify(folder, now)?;
        }
        self.tell_unreadable = true;
        Ok(())
    }

    fn try_again(&mut self, later: Later, now: Instant) {
        if self.later.is_empty() {
            self.later_at = after(now, self.options.timing.settle);
        }
        self.later.push(later);
        if self.later.len() > MOST_LATER {
            self.later.clear();
            self.want_resync(now);
        }
    }

    /// Every event was read, so the folders are where they are thought to be, unless something
    /// moved this very moment; then its event comes and this is called again. What still cannot
    /// be resolved, with nothing new for a while, is no longer in the sync folder.
    fn try_later(&mut self, now: Instant) -> Result<(), Fault> {
        if self.later.is_empty() || !(self.moved_on || now >= self.later_at) {
            return Ok(());
        }
        let settled = !self.moved_on && !self.busy;
        self.moved_on = false;
        self.busy = false;
        let items = std::mem::take(&mut self.later);
        let before = items.len();
        for item in items {
            match item {
                Later::Attach(parent, name) => {
                    if self.folders.contains(parent) {
                        self.attach(parent, &name, now)?;
                    }
                }
                Later::List(folder, top) => self.list(folder, top, now)?,
                Later::Verify(folder) => self.verify(folder, now)?,
            }
        }
        self.later_at = after(now, self.options.timing.settle);
        if settled && !self.busy && self.later.len() >= before {
            for item in std::mem::take(&mut self.later) {
                let (Later::Attach(folder, _) | Later::List(folder, _) | Later::Verify(folder)) =
                    item;
                if folder != self.folders.root() {
                    if let Some((parent, name)) = self.folders.place(folder) {
                        let name: Box<OsStr> = Box::from(name);
                        self.pending.entry(parent, &name, now);
                    }
                    self.forget(folder);
                }
            }
        }
        Ok(())
    }

    /// A folder that said it was moved: when it is not where the last event put it, it left the
    /// sync folder. (Were it to come back, that would be an event of its own.)
    fn verify(&mut self, folder: i32, now: Instant) -> Result<(), Fault> {
        let Some((parent, name)) = self.folders.place(folder) else {
            return Ok(());
        };
        let name: Box<OsStr> = Box::from(name);
        let open = match self.open_known(parent)? {
            Opened::Is(open) => open,
            Opened::Denied => {
                self.not_verifiable(folder);
                return Ok(());
            }
            other => {
                self.busy |= matches!(other, Opened::Busy);
                self.try_again(Later::Verify(folder), now);
                return Ok(());
            }
        };
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW;
        let watched = match root::open_below(open.as_fd(), &name, flags) {
            Ok(child) => self.watch(child.as_fd())?,
            Err(error) => Err(error),
        };
        match watched {
            Ok(watch) if watch == folder => {}
            Ok(watch) => {
                self.unwatch_stranger(watch);
                self.forget(folder);
            }
            Err(error) => match refused(error) {
                Opened::Denied => self.not_verifiable(folder),
                Opened::Busy => {
                    self.busy = true;
                    self.try_again(Later::Verify(folder), now);
                }
                Opened::Is(_) | Opened::Not => self.forget(folder),
            },
        }
        Ok(())
    }

    /// Checks the known folders at names where one was deleted. Most have said so themselves by
    /// now. The folders beside them are gone through once for all names, not for each.
    fn verify_doubted(&mut self, now: Instant) -> Result<(), Fault> {
        self.doubted_count = 0;
        for (parent, names) in std::mem::take(&mut self.doubted) {
            for folder in self.folders.children_named(parent, &names) {
                self.verify(folder, now)?;
            }
        }
        Ok(())
    }

    /// Of files only seen being created: links and pipes are nobody's to close, and a hard link
    /// is a file that was there before.
    fn resolve_unsure(&mut self, now: Instant) -> Result<(), Fault> {
        let due = self.pending.unsure_due(&self.options.timing, now);
        if due.is_empty() {
            return Ok(());
        }
        let root = self.root()?;
        for key in due {
            let being_written = self
                .folders
                .path(key.0)
                .and_then(|path| root::look(root.as_fd(), &path.join(&*key.1)).ok())
                .is_some_and(|stat| {
                    FileType::from_raw_mode(stat.stx_mode.into()).is_file() && stat.stx_nlink == 1
                });
            if being_written {
                if let Some(open) = self.pending.closed(key.0, &key.1) {
                    let open = Open {
                        unsure: false,
                        ..open
                    };
                    self.pending.put_open(key.0, &key.1, open);
                }
            } else if let Some(open) = self.pending.closed(key.0, &key.1) {
                self.pending.entry(key.0, &key.1, open.last);
            }
        }
        Ok(())
    }

    // Mounts

    pub(crate) fn mounts_fd(&self) -> Option<BorrowedFd<'_>> {
        self.mounts.as_ref().map(Mounts::fd)
    }

    /// None while a shortage is waited out: the events stay unread, and would wake it at once.
    pub(crate) fn events_fd(&self) -> Option<BorrowedFd<'_>> {
        self.kernel
            .as_ref()
            .filter(|_| self.rest_until.is_none())
            .map(|kernel| kernel.fd())
    }

    /// Something was mounted or unmounted, anywhere; the next turn looks.
    pub(crate) fn mounts_changed(&mut self) {
        self.mounts_changed = true;
    }

    fn look_at_mounts(&mut self, now: Instant) -> Result<(), Fault> {
        // Perhaps something was mounted over the sync folder itself.
        if let Err(not_opened) = self.root() {
            self.mounts_changed = true;
            return Err(not_opened.into());
        }
        let Some(mounts) = &mut self.mounts else {
            return Ok(());
        };
        match mounts.below_root() {
            Ok(below) => self.mounted_now(below, now),
            Err(error) => {
                tracing::warn!(%error, "the mount table could not be read");
                Ok(())
            }
        }
    }

    fn mounted_now(&mut self, below: BTreeSet<PathBuf>, now: Instant) -> Result<(), Fault> {
        let changed: Vec<PathBuf> = below.symmetric_difference(&self.mounted).cloned().collect();
        self.mounted = below;
        if self.kernel.is_none() {
            return Ok(());
        }
        for path in changed {
            let Some((parent, name)) = path.parent().zip(path.file_name()) else {
                continue;
            };
            // Not found: it is inside a mount, or no longer there.
            let Some(parent) = self.find(parent) else {
                continue;
            };
            self.pending.entry(parent, name, now);
            self.attach(parent, name, now)?;
            // The folder a disk was mounted on kept its watch, and is seen again.
            if let Some(folder) = self.folders.child(parent, name) {
                self.pending.tree(folder, now);
            }
        }
        Ok(())
    }

    fn find(&self, path: &Path) -> Option<i32> {
        path.iter().try_fold(self.folders.root(), |folder, name| {
            self.folders.child(folder, name)
        })
    }

    // Reports

    /// Folders are still being added to the watch.
    fn walking(&self) -> bool {
        self.sweeping || self.resync.is_some() || !self.queue.is_empty() || !self.later.is_empty()
    }

    fn report_due(&self) -> Option<Instant> {
        let due = self.pending.due(&self.options.timing, self.walking())?;
        Some(match &self.half_move {
            // One wait and no more: the next first half does not begin another.
            Some(half) => due.max((half.at + HALF_MOVE).min(due + HALF_MOVE)),
            None => due,
        })
    }

    /// When a file is to be reported because it is open for long or quiet. Not before the first
    /// report, which is of everything.
    fn open_due(&self) -> Option<Instant> {
        self.pending
            .open_due(&self.options.timing)
            .filter(|_| self.begun)
    }

    /// When to call [`Worker::turn`] again though no event came. `room`: a message could be
    /// taken now.
    pub(crate) fn deadline(&self, room: bool) -> Option<Instant> {
        if self.rest_until.is_some() {
            return self.rest_until;
        }
        if self.mounts_changed {
            return Some(self.last_event);
        }
        if let Some(timed) = self.timed.as_ref().filter(|_| self.kernel.is_none()) {
            return room.then_some(timed.next_scan.min(timed.next_retry));
        }
        if !self.queue.is_empty() {
            return Some(self.last_event);
        }
        let later = (!self.later.is_empty()).then_some(self.later_at);
        let timed = self.timed.as_ref().map(|timed| timed.next_scan);
        let reports = [self.report_due(), self.open_due(), timed];
        [later, self.resync_due(), self.refused_at]
            .into_iter()
            .chain(reports.into_iter().filter(|_| room))
            .flatten()
            .min()
    }

    /// The next message, if one is due. Call it only when it can be delivered.
    pub(crate) fn update(&mut self, now: Instant) -> Result<Option<Update>, Stopped> {
        if self.rest_until.is_some() {
            return Ok(None);
        }
        if std::mem::take(&mut self.mode_changed) {
            return Ok(self.mode.clone().map(Update::Mode));
        }
        let result = self.report(now);
        self.finish_turn(result.map(|report| report.map(Update::Look)), now)
    }

    fn report(&mut self, now: Instant) -> Result<Option<Report>, Fault> {
        // Also while watching is being tried again.
        if self
            .timed
            .as_ref()
            .is_some_and(|timed| now >= timed.next_scan)
        {
            self.root()?;
            if let Some(timed) = &mut self.timed {
                timed.next_scan = after(now, self.options.timing.timed_scan);
            }
            self.begun = true;
            self.own().spend_all();
            return Ok(Some(Report {
                scan: Scan::Everything,
                open: self.open_files(now).0,
                more_open: true,
            }));
        }
        if self.kernel.is_none() {
            return Ok(None);
        }
        let due = self.report_due().is_some_and(|due| due <= now);
        if !due && self.open_due().is_none_or(|due| now < due) {
            return Ok(None);
        }
        // Before anything is said about its content, and before anything is taken.
        let root = self.root()?;
        let (open, left_out) = self.open_files(now);
        let more_open = left_out || self.pending.more_open(&self.options.timing, now);
        let mut places = Vec::new();
        if self.begun {
            for ((folder, name), _) in self.pending.take_open(&self.options.timing, now) {
                let path = self.folders.path(folder).map(|path| path.join(&*name));
                places.extend(path.map(|path| (path, Depth::Entry)));
            }
        }
        let mut everything = false;
        if due {
            let held = self.hold_half_move(now);
            everything = self.pending.everything();
            let (trees, folders) = self.pending.take(self.walking(), now);
            self.collect(&trees, folders, &mut places);
            if let Some((folder, name)) = held {
                self.pending.entry(folder, &name, now);
            }
        }
        let scan = if everything {
            self.begun = true;
            self.own().spend_all();
            Scan::Everything
        } else {
            Scan::Places(self.places(places, root.as_fd(), now))
        };
        if matches!(&scan, Scan::Places(places) if places.is_empty()) {
            return Ok(None);
        }
        Ok(Some(Report {
            scan,
            open,
            more_open,
        }))
    }

    /// While moves never pause, a report may fall between the two halves of one. Alone the first
    /// would look like a deletion, so it is left for the next report.
    fn hold_half_move(&mut self, now: Instant) -> Option<(i32, Box<OsStr>)> {
        let half = self.half_move.take()?;
        if half.at + HALF_MOVE <= now {
            return None;
        }
        let from = half.from.clone();
        // Its second half may still come.
        self.half_move = Some(half);
        from.filter(|(folder, name)| self.pending.hold_back(*folder, name))
    }

    /// The files being written, those still written to first, and whether one of them had to be
    /// left out.
    fn open_files(&self, now: Instant) -> (Vec<OpenFile>, bool) {
        let mut files: Vec<OpenFile> = Vec::new();
        for (folder, open) in &self.pending.open {
            let Some(path) = self.folders.path(*folder) else {
                continue;
            };
            files.extend(open.iter().map(|(name, open)| OpenFile {
                path: path.join(&**name),
                quiet_for: now.saturating_duration_since(open.last),
                settled: open.is_quiet(&self.options.timing, now),
            }));
        }
        files.sort_unstable_by(|one, other| {
            (one.settled, &one.path).cmp(&(other.settled, &other.path))
        });
        let left_out = files.get(MOST_NAMED).is_some_and(|file| !file.settled);
        files.truncate(MOST_NAMED);
        (files, left_out)
    }

    fn own(&self) -> MutexGuard<'_, Own> {
        self.own.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Turns folders and names into paths. One that is no longer watched has none; what became
    /// of it was said about the folder it was in.
    fn collect(
        &self,
        trees: &HashSet<i32>,
        folders: HashMap<i32, Names>,
        places: &mut Vec<(PathBuf, Depth)>,
    ) {
        for tree in trees {
            places.extend(self.folders.path(*tree).map(|path| (path, Depth::Tree)));
        }
        for (folder, names) in folders {
            let Some(path) = self.folders.path(folder) else {
                continue;
            };
            match names {
                Names::All => places.push((path, Depth::Folder)),
                Names::These(names) => {
                    places.extend(names.iter().map(|name| (path.join(&**name), Depth::Entry)));
                }
            }
        }
    }

    /// Sorts the places, leaves out what is inside another, and marks what is ours.
    fn places(
        &self,
        mut places: Vec<(PathBuf, Depth)>,
        root: BorrowedFd<'_>,
        now: Instant,
    ) -> Vec<Place> {
        places.sort_unstable();
        places.dedup();
        let mut tree: Option<PathBuf> = None;
        places.retain(|(path, depth)| {
            if tree.as_ref().is_some_and(|tree| path.starts_with(tree)) {
                return false;
            }
            if *depth == Depth::Tree {
                tree = Some(path.clone());
            }
            true
        });
        // In a statement of its own: the engine must not wait for the disk to announce something.
        let announced = self.own().spend(&places, now);
        places
            .into_iter()
            .map(|(path, depth)| Place {
                own: depth == Depth::Entry
                    && announced
                        .get(&path)
                        .is_some_and(|expected| expected.is_at(root, &path)),
                path,
                depth,
            })
            .collect()
    }
}

/// What it means that a folder could not be opened or watched.
fn refused(error: Errno) -> Opened {
    match error {
        error if root::is_shortage(error) => Opened::Busy,
        // Gone, no folder, a link, a mount, or a path that no longer makes sense.
        Errno::NOENT | Errno::NOTDIR | Errno::LOOP | Errno::XDEV | Errno::NAMETOOLONG => {
            Opened::Not
        }
        // A broken disk, say: named to the user with the folders that may not be read.
        _ => Opened::Denied,
    }
}

#[cfg(test)]
mod tests;
