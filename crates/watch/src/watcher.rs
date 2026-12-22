//! The watcher's thread and the two handles the engine holds.

use std::{
    ffi::OsStr,
    fmt, io,
    os::fd::{AsFd, OwnedFd},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rustix::{
    event::{EventfdFlags, PollFd, PollFlags, Timespec},
    io::Errno,
};
use tokio::sync::mpsc;

use crate::{
    error::{StartError, Stopped},
    kernel::{Inotify, Kernel, Opener, io_error},
    own::{Expected, Own},
    report::Update,
    worker::Worker,
};

/// After a few events, how long to let more gather: a file written without a pause would
/// otherwise wake the watcher for every write. Far too short for the kernel's queue to fill.
const GATHER: Duration = Duration::from_millis(20);
/// As many events as this at once are a burst: read on without a pause.
const BURST: usize = 500;

/// What a name to skip is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A folder: it is not watched, nor anything below it.
    Folder,
    /// Anything else.
    Other,
}

/// Decides by its name whether something is skipped.
pub type SkipName = Arc<dyn Fn(&OsStr, Kind) -> bool + Send + Sync>;

/// What to watch, and how.
#[derive(Clone)]
#[non_exhaustive]
pub struct Options {
    /// The sync folder's path.
    pub path: PathBuf,
    /// Names nothing is reported about. Only what the engine's scan skips too may be skipped
    /// here (our temporary files, the ignore list); after a change of the list, start a new
    /// watcher.
    pub skip: SkipName,
    /// How long things may take.
    pub timing: Timing,
}

impl Options {
    /// Watches everything below `path`, with the default times.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            skip: Arc::new(|_, _| false),
            timing: Timing::default(),
        }
    }
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Options")
            .field("path", &self.path)
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

/// How long reports are put off.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// A change is reported once nothing changed for this long (1 s): an editor's save or a
    /// move then arrives as one.
    pub settle: Duration,
    /// Yet never later than this after the first change (10 s), however much goes on.
    pub longest: Duration,
    /// The same while new folders are still being added to the watch (60 s).
    pub walk_longest: Duration,
    /// A file never seen closed is reported when nobody wrote to it for this long (10 s), and
    /// from then on counts as [`crate::OpenFile::settled`].
    pub open_quiet: Duration,
    /// While it is written to it is reported this often (60 s).
    pub open_longest: Duration,
    /// Between two scans of everything while a limit keeps the folder from being watched
    /// (5 min), and between two tries to read what was refused before.
    pub timed_scan: Duration,
    /// How often watching is tried again then, though the limit was not raised (1 h): another
    /// program may have ended.
    pub retry: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            settle: Duration::from_secs(1),
            longest: Duration::from_secs(10),
            walk_longest: Duration::from_secs(60),
            open_quiet: Duration::from_secs(10),
            open_longest: Duration::from_secs(60),
            timed_scan: Duration::from_secs(5 * 60),
            retry: Duration::from_secs(60 * 60),
        }
    }
}

/// Wakes the watcher's thread.
#[derive(Debug)]
struct Wake(OwnedFd);

impl Wake {
    fn new() -> Result<Self, Errno> {
        rustix::event::eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK).map(Self)
    }

    fn ring(&self) {
        // It can fail only when it was rung 2⁶⁴ times and not heard: then it is ringing.
        let _ = rustix::io::write(&self.0, &1_u64.to_ne_bytes());
    }

    fn quiet(&self) {
        let _ = rustix::io::read(&self.0, &mut [0_u8; 8]);
    }
}

/// What the handles and the thread share.
#[derive(Debug)]
struct Shared {
    wake: Wake,
    stop: Arc<AtomicBool>,
    own: Arc<Mutex<Own>>,
}

impl Shared {
    fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        self.wake.ring();
    }

    /// Whether to stop, looked at between two waits. The bell is silenced **before** looking:
    /// the other way round, a stop in between would be silenced unseen, and the thread would
    /// wait for ever. `between` is that moment, for the test.
    fn stopping(&self, between: impl FnOnce()) -> bool {
        self.wake.quiet();
        between();
        self.stop.load(Ordering::Acquire)
    }
}

/// A sync folder being watched, on a thread of its own. Dropping it ends the thread soon after;
/// [`Watcher::stop`] waits for that.
#[derive(Debug)]
pub struct Watcher {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

/// What the watcher says, in order. Dropping it ends the watcher.
#[derive(Debug)]
pub struct Updates {
    receiver: mpsc::Receiver<Update>,
    shared: Arc<Shared>,
}

impl Watcher {
    /// Starts watching. `folder` is the open sync folder, checked by the caller; the watcher
    /// keeps only its identity, and stops when another folder is at the path.
    ///
    /// A limit of inotify is no error: the watcher starts and says [`crate::Mode::Timed`].
    ///
    /// # Errors
    ///
    /// When the path does not lead to `folder`, or the system refuses a descriptor or a thread.
    pub fn start(options: Options, folder: impl AsFd) -> Result<(Self, Updates), StartError> {
        let opener: Opener = Box::new(|| Ok(Box::new(Inotify::open()?) as Box<dyn Kernel>));
        let shared = Arc::new(Shared {
            wake: Wake::new().map_err(io_error)?,
            stop: Arc::default(),
            own: Arc::default(),
        });
        let worker = Worker::new(
            options,
            folder.as_fd(),
            opener,
            Arc::clone(&shared.own),
            Arc::clone(&shared.stop),
        )?;
        // One message: while the engine has not taken it, changes gather in the worker, bounded.
        let (sender, receiver) = mpsc::channel(1);
        let thread = thread::Builder::new().name("watch".into()).spawn({
            let shared = Arc::clone(&shared);
            move || run(worker, &sender, &shared)
        })?;
        Ok((
            Self {
                shared: Arc::clone(&shared),
                thread: Some(thread),
            },
            Updates { receiver, shared },
        ))
    }

    /// Announces what `path` (relative to the sync folder) will be once an operation of ours is
    /// done. Call it **before** the operation, and [`Watcher::withdraw`] when that fails.
    ///
    /// The next report that covers the path spends the announcement, whatever it finds; if the
    /// path is then exactly as announced, it is marked [`crate::Place::own`]. The mark says only
    /// that: not that nobody else touched the path meanwhile, nor that the engine's base is up to
    /// date. **The engine leaves a path alone only when the disk equals its base as it is now**;
    /// the mark is a reason to make that comparison cheaply, never to do without it.
    pub fn announce(&self, path: PathBuf, expected: Expected) {
        self.own().announce(path, expected, Instant::now());
    }

    /// Takes an announcement back: the operation failed or was not done.
    pub fn withdraw(&self, path: &Path) {
        self.own().withdraw(path);
    }

    fn own(&self) -> MutexGuard<'_, Own> {
        self.shared
            .own
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the watcher and waits until its thread is gone and every watch with it.
    ///
    /// **This blocks**: until the turn at hand is done, and until the kernel freed the watches,
    /// which took 0.7 s for 500,000 folders. From async code call it with `spawn_blocking`, or
    /// just drop the watcher.
    pub fn stop(mut self) {
        self.shared.stop();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("the watcher's thread had panicked");
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

impl Updates {
    /// The next message; `None` once the watcher ended. Safe to cancel.
    pub async fn next(&mut self) -> Option<Update> {
        let update = self.receiver.recv().await;
        self.shared.wake.ring();
        update
    }

    /// The same for a plain thread.
    ///
    /// # Panics
    ///
    /// When called from async code.
    pub fn blocking_next(&mut self) -> Option<Update> {
        let update = self.receiver.blocking_recv();
        self.shared.wake.ring();
        update
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        self.shared.stop();
    }
}

fn run(worker: Worker, sender: &mpsc::Sender<Update>, shared: &Shared) {
    // The worker, and its watches, are gone when this returns, also after a panic.
    let stopped = match panic::catch_unwind(AssertUnwindSafe(|| work(worker, sender, shared))) {
        Ok(None) => return,
        Ok(Some(stopped)) => stopped,
        Err(_) => Stopped::Internal,
    };
    tracing::info!(reason = %stopped, "watching ended");
    // The last message may have to wait for the engine.
    let mut last = Update::Stopped(stopped);
    while let Err(mpsc::error::TrySendError::Full(back)) = sender.try_send(last) {
        last = back;
        let _ = wait(&mut [PollFd::new(&shared.wake.0, PollFlags::IN)], None);
        if shared.stopping(|| {}) {
            return;
        }
    }
}

/// Works until it is told to stop (`None`) or cannot go on.
fn work(mut worker: Worker, sender: &mpsc::Sender<Update>, shared: &Shared) -> Option<Stopped> {
    while !shared.stopping(|| {}) {
        if let Err(stopped) = step(&mut worker, sender, shared) {
            return Some(stopped);
        }
    }
    None
}

/// One turn of the worker, then a wait for something to do.
fn step(
    worker: &mut Worker,
    sender: &mpsc::Sender<Update>,
    shared: &Shared,
) -> Result<(), Stopped> {
    let events = worker.turn(Instant::now())?;
    let room = sender.capacity() > 0;
    if room && let Some(update) = worker.update(Instant::now())? {
        // There is room, and nobody else sends; a receiver that is gone also rang.
        let _ = sender.try_send(update);
        return Ok(());
    }
    let mut timeout = worker
        .deadline(room)
        .map(|at| at.saturating_duration_since(Instant::now()));
    let gather = (1..BURST).contains(&events) && timeout != Some(Duration::ZERO);
    if gather {
        timeout = Some(timeout.map_or(GATHER, |timeout| timeout.min(GATHER)));
    }
    let mounts_changed = {
        let mut polled = vec![PollFd::new(&shared.wake.0, PollFlags::IN)];
        // In every wait, also while events keep coming.
        let mounts = worker.mounts_fd().map(|fd| {
            // The table is always readable; only a change of it counts.
            polled.push(PollFd::from_borrowed_fd(fd, PollFlags::PRI));
            polled.len() - 1
        });
        if !gather && let Some(fd) = worker.events_fd() {
            polled.push(PollFd::from_borrowed_fd(fd, PollFlags::IN));
        }
        wait(&mut polled, timeout)?;
        mounts.is_some_and(|at| !polled[at].revents().is_empty())
    };
    if mounts_changed {
        worker.mounts_changed();
    }
    Ok(())
}

fn wait(polled: &mut [PollFd<'_>], timeout: Option<Duration>) -> io::Result<()> {
    // Rounded up, to never wake a little too early and turn in circles.
    let timeout = timeout.and_then(|timeout| {
        Timespec::try_from(timeout.saturating_add(Duration::from_micros(100))).ok()
    });
    match rustix::event::poll(polled, timeout.as_ref()) {
        Ok(_) | Err(Errno::INTR) => Ok(()),
        Err(error) => Err(io_error(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shared() -> Shared {
        Shared {
            wake: Wake::new().unwrap(),
            stop: Arc::default(),
            own: Arc::default(),
        }
    }

    #[test]
    fn a_stop_is_heard_whenever_it_comes() {
        // While the thread makes up its mind.
        let during = shared();
        assert!(during.stopping(|| during.stop()));

        // Right after: then the wait that follows ends at once.
        let after = shared();
        assert!(!after.stopping(|| {}));
        after.stop();
        let mut polled = [PollFd::new(&after.wake.0, PollFlags::IN)];
        let none = Timespec::try_from(Duration::ZERO).unwrap();
        assert_eq!(rustix::event::poll(&mut polled, Some(&none)), Ok(1));
        assert!(after.stopping(|| {}));
    }
}
