//! The engine of one root as the daemon has it: a thread that runs cycles, what it shows, and what
//! it is told.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{self, RecvTimeoutError},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use my_drive_state::{DriveKey, RootKey};
use my_drive_sync::{Choice, Decision, RemoteId, Side};
use my_drive_watch::{Kind, Options, Update, Watcher};
use tokio::{runtime::Handle, sync::watch};

use crate::{
    Settings,
    database::Database,
    drive::{Drive, DriveError},
    execute::Brought,
    journal::{Journal, JournalError},
    view::{Answered, State, Stop, StopFile, StopReason, Verdict, View},
    worker::{Halt, Next, Parts, Worker, halted},
};

/// The first pause after something was in the way, and the longest.
const SOON: Duration = Duration::from_secs(1);
const LONGEST_SOON: Duration = Duration::from_secs(60);
/// The same while the drive cannot be asked.
const RETRY: Duration = Duration::from_secs(5);
const LONGEST_RETRY: Duration = Duration::from_secs(5 * 60);
/// How often a full disk, a folder that cannot be used and a database that fails are looked at.
const TROUBLE: Duration = Duration::from_secs(60);
const FOLDER: Duration = Duration::from_secs(10);
/// How long it takes to look again whatever the watcher says: some changes reach nobody.
const REST: Duration = Duration::from_secs(60 * 60);
/// A watcher that ended is not started again before this.
const WATCH_AGAIN: Duration = Duration::from_secs(60);

/// What the engine's thread is told.
#[derive(Debug)]
pub(crate) enum Message {
    /// Look at both sides now.
    Look,
    /// The change feed brought something.
    TreeChanged,
    /// Try again what failed.
    Retry,
    /// The watcher, by its number.
    Watch(u64, Update),
    /// What the step with this index waited for.
    Brought(usize, Box<Brought>),
    Stop,
}

/// The safety stop that is shown and the user's answers.
#[derive(Debug)]
pub(crate) struct Desk {
    next: u64,
    pub(crate) stop: Option<Stop>,
    pub(crate) decisions: Vec<Decision>,
    /// The user answered, and the database does not know yet.
    pub(crate) answered: bool,
}

impl Desk {
    /// What is shown of `stop`. While every file of the one shown before would still be deleted,
    /// that one stays as it is.
    pub(crate) fn stop_for(
        &mut self,
        stop: Option<&my_drive_sync::Stop>,
        files: impl FnOnce(&[RemoteId]) -> Vec<StopFile>,
    ) -> Option<Stop> {
        let Some(stop) = stop else {
            self.stop = None;
            return None;
        };
        let reason = StopReason::from(stop.reason);
        let stays = self.stop.as_ref().is_some_and(|shown| {
            let now: std::collections::HashSet<&str> =
                stop.files.iter().map(RemoteId::as_str).collect();
            shown.reason == reason
                && shown
                    .files
                    .iter()
                    .all(|file| now.contains(file.id.as_str()))
        });
        if !stays {
            self.stop = Some(Stop {
                id: self.next,
                reason,
                files: Arc::new(files(&stop.files)),
                synced: stop.synced,
            });
            self.next += 1;
        }
        self.stop.clone()
    }

    pub(crate) fn answer(&mut self, id: u64, verdict: Verdict) -> Answered {
        let Some(stop) = self.stop.as_ref().filter(|stop| stop.id == id) else {
            return Answered::Changed;
        };
        if stop.reason == StopReason::LooksEmpty {
            return Answered::NotOffered;
        }
        let choice = match verdict {
            Verdict::Delete => Choice::Delete,
            Verdict::KeepHere => Choice::BringBack,
        };
        let files = Arc::clone(&stop.files);
        self.decisions.extend(files.iter().map(|file| Decision {
            side: Side::Local,
            id: RemoteId::new(file.id.as_str()),
            choice,
        }));
        self.stop = None;
        self.answered = true;
        Answered::Accepted
    }
}

/// What the engine's thread and its handle share.
#[derive(Debug)]
pub(crate) struct Shared {
    desk: Mutex<Desk>,
    view: watch::Sender<Arc<View>>,
}

impl Shared {
    pub(crate) fn new() -> (Self, watch::Receiver<Arc<View>>) {
        let (view, seen) = watch::channel(Arc::new(View::new()));
        let desk = Desk {
            // Not the number of a stop of an earlier run.
            next: crate::now_nanos(),
            stop: None,
            decisions: Vec::new(),
            answered: false,
        };
        let shared = Self {
            desk: Mutex::new(desk),
            view,
        };
        (shared, seen)
    }

    pub(crate) fn desk(&self) -> MutexGuard<'_, Desk> {
        self.desk.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(crate) fn shown(&self) -> Arc<View> {
        Arc::clone(&self.view.borrow())
    }

    pub(crate) fn show(&self, view: &View) {
        self.view.send_if_modified(|shown| {
            let is_new = **shown != *view;
            if is_new {
                *shown = Arc::new(view.clone());
            }
            is_new
        });
    }
}

/// Why an engine cannot start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StartError {
    /// Its journal cannot be opened.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// The system gives no thread.
    #[error("the engine's thread cannot be started")]
    Thread(#[source] std::io::Error),
}

/// The engine of one root, running. Dropping it tells it to stop; [`stop`](Self::stop) waits for
/// that.
#[derive(Debug)]
pub struct Engine {
    sender: mpsc::Sender<Message>,
    stopping: watch::Sender<bool>,
    shared: Arc<Shared>,
    view: watch::Receiver<Arc<View>>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    /// Starts syncing `root`, a root of `drive_key` in `database`, with `drive`. Requests run on
    /// `runtime`, which has to outlive the engine and needs its I/O and time drivers. Nothing else
    /// may write to the root's base, nor open its journal.
    ///
    /// # Errors
    ///
    /// [`StartError`].
    pub fn start<D: Drive>(
        database: Arc<Database>,
        drive: D,
        (drive_key, root): (DriveKey, RootKey),
        settings: Settings,
        runtime: Handle,
    ) -> Result<Self, StartError> {
        let journal = Journal::open(&settings.journal)?;
        let (shared, view) = Shared::new();
        let shared = Arc::new(shared);
        let (sender, receiver) = mpsc::channel();
        let (stopping, stop) = watch::channel(false);
        let worker = Worker::new(Parts {
            database,
            drive: Arc::new(drive),
            runtime,
            key: (drive_key, root),
            settings,
            journal,
            shared: Arc::clone(&shared),
            sender: sender.clone(),
            receiver,
            stopping: stop,
        });
        let thread = std::thread::Builder::new()
            .name("engine".to_owned())
            .spawn(move || Running::new(worker).run())
            .map_err(StartError::Thread)?;
        Ok(Self {
            sender,
            stopping,
            shared,
            view,
            thread: Some(thread),
        })
    }

    /// What there is to show, now and each time it changes.
    #[must_use]
    pub fn view(&self) -> watch::Receiver<Arc<View>> {
        self.view.clone()
    }

    fn tell(&self, message: Message) {
        // The thread is only gone when it ended, and then nothing is left to tell.
        let _ = self.sender.send(message);
    }

    /// Looks at both sides now: the user asks for it, the network is back, the account signed in
    /// again, the disk was mounted.
    pub fn look(&self) {
        self.tell(Message::Look);
    }

    /// The change feed applied something, or came to its end.
    pub fn tree_changed(&self) {
        self.tell(Message::TreeChanged);
    }

    /// Tries again now what failed and waits for its time.
    pub fn retry(&self) {
        self.tell(Message::Retry);
    }

    /// The user's answer to the safety stop `id`. It holds for the files that stop shows, and no
    /// others.
    #[must_use]
    pub fn answer(&self, id: u64, verdict: Verdict) -> Answered {
        let answered = self.shared.desk().answer(id, verdict);
        if answered == Answered::Accepted {
            self.tell(Message::Look);
        }
        answered
    }

    /// Stops, and waits until what was begun is recorded or left for the next start: a moment, or as
    /// long as one step of the disk takes. **This blocks.**
    pub fn stop(mut self) {
        self.tell_to_stop();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("the engine's thread had panicked");
        }
    }

    fn tell_to_stop(&self) {
        self.stopping.send_replace(true);
        self.tell(Message::Stop);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.tell_to_stop();
    }
}

/// How long until the next cycle, growing while it stays the same.
#[derive(Debug, Default)]
struct Pause {
    times: u32,
}

impl Pause {
    fn next(&mut self, first: Duration, longest: Duration) -> Duration {
        let pause = first
            .saturating_mul(1_u32.checked_shl(self.times).unwrap_or(u32::MAX))
            .min(longest);
        self.times = self.times.saturating_add(1);
        pause
    }
}

/// The engine's thread.
struct Running<D: Drive> {
    worker: Worker<D>,
    watcher: Option<Watcher>,
    /// The number of the watcher that counts; the messages of an earlier one do not.
    watching: u64,
    watch_after: Instant,
    soon: Pause,
    retry: Pause,
}

impl<D: Drive> Drop for Running<D> {
    fn drop(&mut self) {
        // Also after a panic, so that nobody waits for a thread that is gone.
        self.worker.view.state = State::Stopped;
        self.worker.show();
    }
}

impl<D: Drive> Running<D> {
    fn new(worker: Worker<D>) -> Self {
        Self {
            worker,
            watcher: None,
            watching: 0,
            watch_after: Instant::now(),
            soon: Pause::default(),
            retry: Pause::default(),
        }
    }

    fn run(mut self) {
        while !self.worker.is_stopping() {
            self.watch();
            let result = self.worker.cycle();
            let wait = match result {
                Ok(next) => self.after(next),
                Err(Halt::Stop) => break,
                Err(halt) => self.halted(&halt),
            };
            self.worker.show();
            if !self.wait(wait) {
                break;
            }
        }
        if let Some(watcher) = self.watcher.take() {
            watcher.stop();
        }
    }

    fn after(&mut self, next: Next) -> Duration {
        self.retry = Pause::default();
        if self.worker.view.stop.is_some() {
            // Whether the drive is still empty is asked by its change feed.
            return REST;
        }
        let pause = match next {
            Next::Now => {
                self.soon = Pause::default();
                return Duration::ZERO;
            }
            Next::Soon => self.soon.next(SOON, LONGEST_SOON),
            Next::Rest => {
                self.soon = Pause::default();
                self.worker.view.state = State::UpToDate;
                self.worker.view.last_sync = Some(self.worker.now());
                REST
            }
        };
        let mut pause = pause;
        if self.worker.look_again {
            pause = pause.min(self.worker.settings.open_quiet + Duration::from_secs(1));
        }
        let retry = self.worker.issues.next_retry();
        if let Some(at) = retry.into_iter().chain(self.worker.stale_until()).min() {
            let left = u64::try_from(at.saturating_sub(self.worker.now())).unwrap_or(0);
            pause = pause.min(Duration::from_secs(left.max(1)));
        }
        pause
    }

    fn halted(&mut self, halt: &Halt) -> Duration {
        let pause = match halt {
            Halt::Drive(DriveError::Throttled(Some(asked))) => *asked,
            Halt::Drive(_) => self.retry.next(RETRY, LONGEST_RETRY),
            Halt::Folder(_) => {
                // It holds the folder's watches, or watches another one.
                self.watcher = None;
                FOLDER
            }
            Halt::DiskFull | Halt::Database(_) => TROUBLE,
            // Only the change feed, or the user, ends these.
            Halt::Feed | Halt::Stop => REST,
        };
        tracing::info!(?halt, ?pause, "syncing waits");
        self.worker.view.state = halted(halt, pause);
        if matches!(halt, Halt::Drive(DriveError::SignInAgain)) {
            return REST;
        }
        pause
    }

    /// Waits for `pause`, or until something is to be looked at; whether to go on.
    fn wait(&mut self, pause: Duration) -> bool {
        let until = Instant::now() + pause;
        let mut look = std::mem::take(&mut self.worker.again);
        loop {
            // Everything that is there already belongs to one look.
            let left = if look {
                Duration::ZERO
            } else {
                until.saturating_duration_since(Instant::now())
            };
            match self.worker.receiver.recv_timeout(left) {
                Ok(Message::Stop) | Err(RecvTimeoutError::Disconnected) => return false,
                Ok(message) => {
                    self.worker.note(message);
                    look |= std::mem::take(&mut self.worker.again);
                }
                Err(RecvTimeoutError::Timeout) => return true,
            }
        }
    }

    /// Starts watching the folder when nobody does.
    fn watch(&mut self) {
        if self.worker.watch_ended {
            self.worker.watch_ended = false;
            self.watcher = None;
        }
        if self.watcher.is_some()
            || !self.worker.settings.watch
            || Instant::now() < self.watch_after
        {
            return;
        }
        self.watch_after = Instant::now() + WATCH_AGAIN;
        let Some(path) = self.worker.local_path() else {
            return;
        };
        let mut options = Options::new(path.clone());
        options.skip = Arc::new(|name, kind| {
            kind == Kind::Other
                && my_drive_local::Name::from_disk(name).is_ok_and(|name| name.is_ours())
        });
        let started = std::fs::File::open(&path)
            .map_err(my_drive_watch::StartError::from)
            .and_then(|folder| Watcher::start(options, folder));
        match started {
            Ok((watcher, mut updates)) => {
                self.watching += 1;
                self.worker.watching = self.watching;
                let (number, sender) = (self.watching, self.worker.sender.clone());
                self.worker.runtime.spawn(async move {
                    while let Some(update) = updates.next().await {
                        if sender.send(Message::Watch(number, update)).is_err() {
                            break;
                        }
                    }
                });
                self.watcher = Some(watcher);
            }
            Err(error) => {
                tracing::info!(%error, "the sync folder is not watched");
            }
        }
    }
}

impl<D: Drive> Worker<D> {
    /// Takes in what a message says, for the next cycle.
    pub(crate) fn note(&mut self, message: Message) {
        match message {
            Message::Look | Message::TreeChanged | Message::Stop => self.again = true,
            Message::Retry => {
                self.issues.retry_now();
                self.again = true;
            }
            Message::Watch(number, update) => {
                if number != self.watching {
                    return;
                }
                match update {
                    Update::Look(report) => {
                        self.open.paths = report
                            .open
                            .into_iter()
                            .filter(|file| !file.settled)
                            .map(|file| file.path)
                            .collect();
                        self.open.recent = report.more_open.then_some(self.settings.open_quiet);
                        self.issues.maybe_closed();
                        self.again = true;
                    }
                    Update::Mode(mode) => tracing::info!(?mode, "watching the sync folder"),
                    Update::Stopped(reason) => {
                        tracing::info!(%reason, "the sync folder is not watched any more");
                        self.watch_ended = true;
                        self.open.recent = Some(self.settings.open_quiet);
                        self.again = true;
                    }
                }
            }
            // A step's answer that comes after its plan: the plan waits for all of them.
            Message::Brought(..) => tracing::error!("an answer nobody waits for"),
        }
    }

    fn local_path(&self) -> Option<std::path::PathBuf> {
        let roots = self.database.store().sync_roots(self.key.0).ok()?;
        roots
            .into_iter()
            .find(|root| root.key == self.root)
            .map(|root| root.local_path)
    }
}

#[cfg(test)]
mod tests {
    use my_drive_sync::StopReason as Why;

    use super::*;

    fn stop(files: &[&str], reason: Why) -> my_drive_sync::Stop {
        my_drive_sync::Stop {
            side: Side::Local,
            reason,
            files: files.iter().map(|id| RemoteId::new(id)).collect(),
            synced: 10,
        }
    }

    fn files(ids: &[RemoteId]) -> Vec<StopFile> {
        ids.iter()
            .map(|id| StopFile {
                id: my_drive_state::ItemId::new(id.as_str()).unwrap(),
                path: id.as_str().into(),
            })
            .collect()
    }

    #[test]
    fn a_stop_keeps_its_number_and_an_answer_is_for_the_files_it_shows() {
        let (shared, _) = Shared::new();
        let mut desk = shared.desk();
        let first = desk
            .stop_for(Some(&stop(&["a", "b"], Why::TooMany)), files)
            .unwrap();
        let more = desk
            .stop_for(Some(&stop(&["a", "b", "c"], Why::TooMany)), files)
            .unwrap();
        assert_eq!(first, more, "what came later is not in it");
        assert_eq!(desk.answer(first.id, Verdict::Delete), Answered::Accepted);
        let decided: Vec<&str> = desk.decisions.iter().map(|one| one.id.as_str()).collect();
        assert_eq!(decided, ["a", "b"]);
        assert_eq!(desk.answer(first.id, Verdict::Delete), Answered::Changed);

        let next = desk
            .stop_for(Some(&stop(&["b"], Why::TooMany)), files)
            .unwrap();
        let other = desk
            .stop_for(Some(&stop(&["c"], Why::TooMany)), files)
            .unwrap();
        assert_ne!(next.id, other.id);
        assert_eq!(desk.answer(next.id, Verdict::KeepHere), Answered::Changed);
        assert!(desk.stop_for(None, files).is_none());
        assert_eq!(desk.answer(other.id, Verdict::KeepHere), Answered::Changed);
    }

    #[test]
    fn an_empty_drive_offers_no_deleting() {
        let (shared, _) = Shared::new();
        let mut desk = shared.desk();
        let shown = desk
            .stop_for(Some(&stop(&["a"], Why::LooksEmpty)), files)
            .unwrap();
        assert_eq!(desk.answer(shown.id, Verdict::Delete), Answered::NotOffered);
        assert_eq!(desk.decisions, Vec::new());
    }

    #[test]
    fn pauses_grow_to_the_longest() {
        let mut pause = Pause::default();
        let waited: Vec<u64> = (0..8)
            .map(|_| pause.next(SOON, LONGEST_SOON).as_secs())
            .collect();
        assert_eq!(waited, [1, 2, 4, 8, 16, 32, 60, 60]);
        pause.times = 40;
        assert_eq!(pause.next(RETRY, LONGEST_RETRY), LONGEST_RETRY);
    }
}
