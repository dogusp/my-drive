//! An account's folder tree in this run: its state database (`crates/state`), opened once per
//! account and kept while the account exists, and what the interface shows of it.
//!
//! # Three connections
//!
//! The database is blocking, so every use of it runs in `spawn_blocking`, holding the lock of the
//! connection it uses: the one that writes (the change feed, the excluded folders), one that
//! reads for the calls, and one that works out the totals of the whole tree, which can take
//! seconds and holds up only other calls that need them. The locks are taken in this order.
//!
//! On a file system without a write-ahead log (a home folder on a network) a write holds up the
//! readers. How far the tree is (`FolderTreeStatus`) is kept in memory and never waits; the
//! totals are then the last ones worked out; and a read that cannot be answered in time is `Busy`,
//! not a failure of the database.
//!
//! # The database's id
//!
//! The account file keeps the id of the database (`AccountRecord::database_id`), and every
//! opening is given it: a database that was lost, replaced or exchanged is told from a new
//! account's, and the user is told (`AccountRecord::tree_notice`). A new id is written before
//! anything of the user's own (the excluded folders) goes into the database. Should the daemon
//! stop before that write, the next opening finds the exchange and says so then.

use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use my_drive_ipc::{
    DaemonError, Event,
    types::{FolderTreeStatus, StorageError, TreeProblem},
};
use my_drive_log::chain;
use my_drive_state::{
    AccountKey, Answer, Answered, Applied, Cursor, DatabaseId, DeltaPage, DriveId, DriveKey,
    Error as StateError, Failure, FolderListing, HashKind, ItemId, OpenEvent, Origin, Outline,
    Question, Reader, Recovery, Store, Tree, TreePhase, TreeStatus,
};
use tokio::sync::{OwnedMutexGuard, oneshot};
use tracing::{error, info, warn};

use crate::{
    file::{DatabaseEvent, TreeNoticeRecord},
    shared::{Live, Shared},
    status,
};

/// The folder of the state databases in the state folder.
const FOLDER: &str = "state";

/// How many questions are read from the database at a time.
const QUESTIONS_AT_ONCE: usize = 1000;

/// The time `delay` from now, in seconds since 1970.
pub(crate) fn unix_at(delay: Duration) -> i64 {
    crate::unix_now().saturating_add(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX))
}

/// Where the accounts' state databases are.
pub(crate) fn folder(shared: &Shared) -> PathBuf {
    shared.env.state_folder.join(FOLDER)
}

/// Why the tree could not be used.
#[derive(Debug, thiserror::Error)]
pub(crate) enum TreeError {
    /// The account is gone or going.
    #[error("the account was removed")]
    Gone,
    /// The daemon is stopping.
    #[error("the daemon is stopping")]
    Stopping,
    /// The database is not open: the last try to open it again failed. The next use tries again.
    #[error("the state database is not open")]
    NotOpen,
    /// The drive has nothing in the database yet.
    #[error("nothing of the drive was read yet")]
    NotReady,
    /// A read could not be made because of a write; asking again may work.
    #[error("the state database is being written")]
    Busy,
    /// The database.
    #[error(transparent)]
    State(#[from] StateError),
    /// Something else on this computer.
    #[error("{0}")]
    Local(String),
}

impl TreeError {
    /// What the interface answers.
    pub(crate) fn reply(self) -> DaemonError {
        match self {
            Self::Gone => crate::unknown_account(),
            Self::NotReady => {
                DaemonError::TreeNotReady("nothing of the drive was read yet".to_owned())
            }
            Self::Stopping => DaemonError::Failed("the daemon is stopping".to_owned()),
            Self::Busy => DaemonError::Busy(
                "the folder tree is being written; ask again in a moment".to_owned(),
            ),
            Self::State(StateError::NotAFolder(_)) => {
                DaemonError::UnknownFolder("the drive has no folder with this id".to_owned())
            }
            error => {
                error!(error = %chain(&error), "cannot use an account's state database");
                DaemonError::Failed(
                    "the state database cannot be used; the daemon's log says why".to_owned(),
                )
            }
        }
    }

    /// The problem `FolderTreeStatus` shows.
    pub(crate) fn problem(&self) -> TreeProblem {
        match self {
            Self::State(StateError::Newer { .. }) => TreeProblem::DatabaseNewer,
            _ => TreeProblem::Database,
        }
    }
}

/// The connection that writes.
#[derive(Default)]
struct Writer {
    store: Option<Store>,
    /// The account file could not be written with the database's id yet.
    unsaved: bool,
}

/// The connection that reads, and the level of the tree it is giving in pages.
#[derive(Default)]
struct Reading {
    reader: Option<Reader>,
    level: Option<Level>,
}

/// One folder's level as it was at a revision, kept from its first page to its last.
struct Level {
    drive: DriveId,
    folder: ItemId,
    revision: u64,
    listing: Arc<FolderListing>,
}

/// One page of a level, from [`AccountTree::level`].
pub(crate) struct LevelPage {
    pub(crate) folder: ItemId,
    pub(crate) listing: Arc<FolderListing>,
    /// Which of the listing's subfolders are the page.
    pub(crate) range: std::ops::Range<usize>,
    /// The folder is excluded, by itself or by one above.
    pub(crate) excluded: bool,
    /// Every excluded folder.
    pub(crate) exclusions: HashSet<ItemId>,
}

/// The totals, as [`AccountTree::outline`] gives them.
#[derive(Clone)]
pub(crate) struct Figures {
    pub(crate) outline: Arc<Outline>,
    /// The excluded folders changed since: what is kept is another sum now.
    pub(crate) old_selection: bool,
}

/// The connection for the totals, and the last ones worked out.
#[derive(Default)]
struct Totals {
    reader: Option<Reader>,
    outline: Option<(DriveId, Arc<Outline>)>,
    /// The excluded folders changed since: the figures of what is kept are wrong.
    stale: bool,
}

/// What is known of the tree without asking the database.
#[derive(Debug, Default)]
pub(crate) struct View {
    /// The database is open and can be used.
    ready: bool,
    /// How far the tree is.
    pub(crate) status: Option<TreeStatus>,
    /// The feed that is reading the drive now, by its number.
    pub(crate) reading: Option<u64>,
    pub(crate) checked_at: Option<i64>,
    /// Why the last round failed, until one succeeds.
    pub(crate) problem: Option<TreeProblem>,
    /// When the next round starts by itself, in seconds since 1970.
    pub(crate) retry_at: Option<i64>,
    /// No round starts before, whoever asks: Microsoft asked to wait, or the feed rests. Kept
    /// here, so a sign-in again or a sign-out that failed does not end it.
    pub(crate) not_before: Option<Instant>,
    /// When the next round is due after a rest.
    pub(crate) rest_until: Option<Instant>,
    /// What `not_before` and `rest_until` are for.
    pub(crate) held_for: Option<TreeProblem>,
    /// When the last signal of a change went out.
    signalled: Option<Instant>,
}

/// What a listener would read again for, but the revision.
type Shown = (
    Option<TreePhase>,
    bool,
    Option<i64>,
    Option<TreeProblem>,
    Option<i64>,
);

impl View {
    fn shown(&self) -> Shown {
        (
            self.status.map(|status| status.phase),
            self.reading.is_some(),
            self.checked_at,
            self.problem,
            self.retry_at,
        )
    }

    /// The database can be used: a trouble with it is over, and what the feed waits for, if
    /// anything, is the trouble again.
    pub(crate) fn database_works(&mut self) {
        if matches!(
            self.problem,
            Some(TreeProblem::Database | TreeProblem::DatabaseNewer)
        ) {
            self.problem = self.held_for;
            self.retry_at = self
                .not_before
                .max(self.rest_until)
                .filter(|_| self.held_for.is_some())
                .map(|at| unix_at(at.saturating_duration_since(Instant::now())));
        }
    }

    /// Ends the wait and the rest.
    pub(crate) fn let_go(&mut self) {
        self.not_before = None;
        self.rest_until = None;
        self.held_for = None;
    }

    fn revision(&self) -> Option<u64> {
        self.status.map(|status| status.revision)
    }
}

/// Why a database is closed for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Closed {
    /// The account was removed.
    Removed,
    /// The daemon stops.
    Stopping,
}

impl From<Closed> for TreeError {
    fn from(closed: Closed) -> Self {
        match closed {
            Closed::Removed => Self::Gone,
            Closed::Stopping => Self::Stopping,
        }
    }
}

/// An account's folder tree.
#[derive(Default)]
pub(crate) struct AccountTree {
    writer: Arc<tokio::sync::Mutex<Writer>>,
    reader: Arc<tokio::sync::Mutex<Reading>>,
    totals: Arc<tokio::sync::Mutex<Totals>>,
    view: Mutex<View>,
    /// Why the database was closed for good: nothing is opened again.
    closed: OnceLock<Closed>,
    /// Counts the writes as they begin.
    writes: AtomicU64,
}

impl std::fmt::Debug for AccountTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountTree")
            .field("view", &*self.view())
            .finish_non_exhaustive()
    }
}

/// Runs blocking work with the database.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, TreeError> + Send + 'static,
) -> Result<T, TreeError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| TreeError::Local(error.to_string()))?
}

/// What an opening found, for the account file.
struct Found {
    database_id: DatabaseId,
    notice: Option<DatabaseEvent>,
    status: Option<TreeStatus>,
}

/// What the user is told of how a database was found. One that was exchanged says itself when it
/// is a replacement the account file was never told of.
fn notice(event: &OpenEvent, origin: &Origin) -> Option<DatabaseEvent> {
    match (event, origin) {
        (OpenEvent::Replaced { .. }, _)
        | (OpenEvent::Exchanged, Origin::ReplacedUnreadable { .. }) => {
            Some(DatabaseEvent::Replaced)
        }
        (OpenEvent::Lost, _) | (OpenEvent::Exchanged, Origin::Lost) => Some(DatabaseEvent::Lost),
        (OpenEvent::Exchanged, Origin::New) => Some(DatabaseEvent::Exchanged),
        _ => None,
    }
}

/// Opens the database and its readers, in place of the ones there were.
fn open(
    writer: &mut Writer,
    reader: &mut Reading,
    totals: &mut Totals,
    folder: &std::path::Path,
    account: &AccountKey,
    known: Option<&DatabaseId>,
    drive: &DriveId,
) -> Result<Found, TreeError> {
    *reader = Reading::default();
    *totals = Totals::default();
    // Before the account's lock is taken again.
    drop(writer.store.take());
    let opened = Store::open(folder, account, known)?;
    let store = opened.store;
    let info = store.info();
    let found = Found {
        database_id: info.database_id.clone(),
        notice: notice(&opened.event, &info.origin),
        status: match store.drive(drive)? {
            Some(key) => Some(store.tree(key).status()?),
            None => None,
        },
    };
    let (first, second) = (store.reader()?, store.reader()?);
    reader.reader = Some(first);
    totals.reader = Some(second);
    writer.store = Some(store);
    Ok(found)
}

/// The key of `drive` in the store, which it is added to when it is new.
fn drive_key(store: &mut Store, drive: &DriveId) -> Result<DriveKey, StateError> {
    match store.drive(drive)? {
        Some(key) => Ok(key),
        // OneDrive's hash, for personal and work drives (ARCHITECTURE §5).
        None => store.add_drive(drive, HashKind::QuickXor),
    }
}

/// What went on after a page was applied or refused.
pub(crate) enum Step {
    /// The page was applied.
    Applied(Applied),
    /// It failed, and the feed goes on from elsewhere, now or much later.
    Recovered(Recovery),
}

impl AccountTree {
    /// What is known without asking the database.
    pub(crate) fn view(&self) -> MutexGuard<'_, View> {
        // Every change is made in one step under the lock, so a panic leaves a valid state.
        self.view.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Changes what is known, and signals it when a listener has something to read again. A
    /// change of the revision alone (a page of a long listing) is signalled at most once per
    /// [`crate::Timing::tree_signal_gap`]; the round's end always is one of the others.
    pub(crate) fn set(&self, shared: &Shared, id: &str, change: impl FnOnce(&mut View)) {
        let now = Instant::now();
        let gap = shared.env.timing.tree_signal_gap;
        let signal = {
            let mut view = self.view();
            let (shown, revision) = (view.shown(), view.revision());
            change(&mut view);
            let due = view
                .signalled
                .is_none_or(|at| now.saturating_duration_since(at) >= gap);
            let signal = view.shown() != shown || (due && view.revision() != revision);
            if signal {
                view.signalled = Some(now);
            }
            signal
        };
        if signal {
            shared.emit(Event::FolderTreeChanged(id.to_owned()));
        }
    }

    /// Opens the database unless it is open. Runs to its end even when the caller stops waiting
    /// for it, so what it found is always written down.
    pub(crate) async fn open(
        self: &Arc<Self>,
        shared: &Arc<Shared>,
        id: &str,
    ) -> Result<(), TreeError> {
        if self.view().ready {
            return Ok(());
        }
        let (sender, receiver) = oneshot::channel();
        let (tree, core, account) = (Arc::clone(self), Arc::clone(shared), id.to_owned());
        shared.spawn(async move {
            // Nobody may be waiting any more.
            let _ = sender.send(tree.open_now(&core, &account).await);
        });
        receiver.await.unwrap_or(Err(TreeError::Stopping))
    }

    async fn open_now(&self, shared: &Shared, id: &str) -> Result<(), TreeError> {
        let mut writer = Arc::clone(&self.writer).lock_owned().await;
        if let Some(&closed) = self.closed.get() {
            return Err(closed.into());
        }
        if shared.stop.is_cancelled() {
            return Err(TreeError::Stopping);
        }
        if self.view().ready {
            return Ok(());
        }
        let mut reader = Arc::clone(&self.reader).lock_owned().await;
        let mut totals = Arc::clone(&self.totals).lock_owned().await;
        let (known, drive) = shared
            .with(|state| {
                state.live(id).map(|live| {
                    let record = &live.record;
                    (
                        record.database_id.clone(),
                        record.identity.drive_id().to_owned(),
                    )
                })
            })
            .ok_or(TreeError::Gone)?;
        let invalid = |error: my_drive_state::InvalidValue| TreeError::Local(error.to_string());
        let account = AccountKey::new(id).map_err(invalid)?;
        let known = known
            .as_deref()
            .map(DatabaseId::new)
            .transpose()
            .map_err(invalid)?;
        let drive = DriveId::new(&drive).map_err(invalid)?;
        let folder = folder(shared);
        let was_known = known.clone();
        let (found, mut writer) = blocking(move || {
            let found = open(
                &mut writer,
                &mut reader,
                &mut totals,
                &folder,
                &account,
                known.as_ref(),
                &drive,
            )?;
            Ok((found, writer))
        })
        .await?;
        let at = crate::unix_now();
        let is_new = was_known.as_ref() != Some(&found.database_id);
        if is_new || found.notice.is_some() {
            if let Some(what) = found.notice {
                warn!(account = %id, ?what, "an account's state database is not the one it had; the user is told");
            } else {
                info!(account = %id, "an account has a new state database");
            }
            shared.update(id, |live| {
                live.record.database_id = Some(found.database_id.as_str().to_owned());
                if let Some(what) = found.notice {
                    live.record.tree_notice = Some(TreeNoticeRecord { what, at });
                }
            });
            writer.unsaved = true;
        }
        self.set(shared, id, |view| {
            view.ready = true;
            view.status = found.status;
            view.database_works();
        });
        if writer.unsaved {
            // Tried again before anything of the user's is stored in the database.
            if let Err(error) = shared.persist().await {
                warn!(account = %id, error = %chain(&error), "cannot write an account's new state database into the account file yet");
            } else {
                writer.unsaved = false;
            }
        }
        Ok(())
    }

    /// Closes the database for good, once the work running on it is done.
    pub(crate) async fn close(&self, why: Closed) {
        let mut writer = Arc::clone(&self.writer).lock_owned().await;
        // Closed before already: the first reason stays.
        let _ = self.closed.set(why);
        let mut reader = Arc::clone(&self.reader).lock_owned().await;
        let mut totals = Arc::clone(&self.totals).lock_owned().await;
        self.view().ready = false;
        let closed = blocking(move || {
            *reader = Reading::default();
            *totals = Totals::default();
            match writer.store.take() {
                Some(store) => Ok(store.close()?),
                None => Ok(()),
            }
        })
        .await;
        if let Err(error) = closed {
            // What was committed is safe either way.
            warn!(error = %chain(&error), "a state database was not closed cleanly");
        }
    }

    /// Leaves everything as a try to open it again that failed.
    #[cfg(test)]
    pub(crate) async fn leave_closed(&self) {
        self.writer.lock().await.store = None;
        *self.reader.lock().await = Reading::default();
        *self.totals.lock().await = Totals::default();
    }

    /// Notes what an error means for the next use: a damaged database is opened again, which
    /// checks it and sets it aside, and so is one that an earlier try left closed.
    fn noted<T>(&self, result: Result<T, TreeError>) -> Result<T, TreeError> {
        if let (Err(TreeError::NotOpen), Some(&closed)) = (&result, self.closed.get()) {
            return Err(closed.into());
        }
        match result {
            Err(error @ (TreeError::NotOpen | TreeError::State(StateError::Corrupt { .. }))) => {
                self.view().ready = false;
                Err(error)
            }
            result => result,
        }
    }

    /// The account has another drive: what is known is of the old one. A wait Microsoft asked for
    /// stays, as it is for the person, not the drive.
    pub(crate) fn drive_changed(&self) {
        let mut view = self.view();
        view.status = None;
        view.checked_at = None;
        if view.held_for != Some(TreeProblem::Throttled) {
            view.let_go();
            view.problem = None;
            view.retry_at = None;
        }
    }

    /// Runs `work` with the connection that writes, on `drive`.
    async fn write<T: Send + 'static>(
        &self,
        drive: DriveId,
        work: impl FnOnce(&mut Store, DriveKey) -> Result<T, StateError> + Send + 'static,
    ) -> Result<T, TreeError> {
        let writer = Arc::clone(&self.writer).lock_owned().await;
        self.write_with(writer, drive, work).await
    }

    async fn write_with<T: Send + 'static>(
        &self,
        writer: OwnedMutexGuard<Writer>,
        drive: DriveId,
        work: impl FnOnce(&mut Store, DriveKey) -> Result<T, StateError> + Send + 'static,
    ) -> Result<T, TreeError> {
        self.on_store(writer, move |store| {
            let key = drive_key(store, &drive)?;
            work(store, key)
        })
        .await
    }

    async fn on_store<T: Send + 'static>(
        &self,
        mut writer: OwnedMutexGuard<Writer>,
        work: impl FnOnce(&mut Store) -> Result<T, StateError> + Send + 'static,
    ) -> Result<T, TreeError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        let result = blocking(move || {
            let store = writer.store.as_mut().ok_or(TreeError::NotOpen)?;
            Ok(work(store)?)
        })
        .await;
        self.noted(result)
    }

    /// Where the change feed of `drive` stands.
    pub(crate) async fn cursor(&self, drive: DriveId) -> Result<(Cursor, TreeStatus), TreeError> {
        self.write(drive, |store, key| {
            Ok((store.cursor(key)?, store.tree(key).status()?))
        })
        .await
    }

    /// Applies `page`, fetched at `cursor`, or records why it (or the answer in its place) cannot
    /// be used.
    pub(crate) async fn apply(
        &self,
        drive: DriveId,
        cursor: Cursor,
        page: Result<DeltaPage, Failure>,
    ) -> Result<(Step, TreeStatus), TreeError> {
        self.write(drive, move |store, key| {
            let failure = match page {
                Ok(page) => match store.apply_delta_page(key, &cursor, &page) {
                    Ok(applied) => {
                        return Ok((Step::Applied(applied), store.tree(key).status()?));
                    }
                    Err(StateError::InvalidPage(reason)) => {
                        warn!(%reason, "a page of a drive's changes was refused");
                        Failure::PageRefused
                    }
                    Err(StateError::Endless) => Failure::LinkRefused,
                    Err(StateError::RootReplaced) => Failure::RootReplaced,
                    Err(error) => return Err(error),
                },
                Err(failure) => failure,
            };
            let recovery = store.recover(key, &cursor, failure)?;
            Ok((Step::Recovered(recovery), store.tree(key).status()?))
        })
        .await
    }

    /// At most `limit` of the items `drive` has to be asked about, without those in `resting`; none
    /// while its changes are being read.
    pub(crate) async fn questions(
        &self,
        drive: DriveId,
        resting: HashSet<ItemId>,
        limit: usize,
    ) -> Result<Vec<Question>, TreeError> {
        self.write(drive, move |store, key| {
            let found = store.tree(key).settled(|tree| {
                let mut found: Vec<Question> = Vec::new();
                let mut after: Option<ItemId> = None;
                loop {
                    let page = tree.questions(after.as_ref(), QUESTIONS_AT_ONCE)?;
                    let is_last = page.len() < QUESTIONS_AT_ONCE;
                    after = page.last().map(|question| question.id().clone());
                    found.extend(
                        page.into_iter()
                            .filter(|question| !resting.contains(question.id())),
                    );
                    if is_last || found.len() >= limit {
                        found.truncate(limit);
                        return Ok(found);
                    }
                }
            });
            match found {
                Err(StateError::NotSettled) => Ok(Vec::new()),
                found => found,
            }
        })
        .await
    }

    /// Records what `drive` said about them, all of it at once.
    pub(crate) async fn answered(
        &self,
        drive: DriveId,
        answers: Vec<(Question, Answer)>,
    ) -> Result<(Answered, TreeStatus), TreeError> {
        self.write(drive, move |store, key| {
            let answered = store.record_answers(key, &answers)?;
            Ok((answered, store.tree(key).status()?))
        })
        .await
    }

    /// Removes what the database has of the drives account `id` had before the one it has now.
    /// Only once the account file names the new one: should the daemon start with the old one
    /// again, it needs its tree and its excluded folders. What cannot be done now is left for the
    /// next round.
    pub(crate) async fn forget_replaced(&self, shared: &Arc<Shared>, id: &str) {
        let replaced = shared
            .with(|state| {
                state
                    .live(id)
                    .map(|live| live.record.replaced_drives.clone())
            })
            .unwrap_or_default();
        if replaced.is_empty() {
            return;
        }
        if let Err(error) = shared.persist().await {
            warn!(account = %id, error = %chain(&error), "cannot write the account file; the tree of a replaced drive stays until it is written");
            return;
        }
        let mut forgotten = Vec::new();
        for old in replaced {
            let Ok(drive) = DriveId::new(&old) else {
                // The database cannot have one like that.
                forgotten.push(old);
                continue;
            };
            let writer = Arc::clone(&self.writer).lock_owned().await;
            let (core, account) = (Arc::clone(shared), id.to_owned());
            let removed = self
                .on_store(writer, move |store| {
                    let is_current = core.with(|state| {
                        state
                            .live(&account)
                            .is_none_or(|live| live.record.identity.drive_id() == drive.as_str())
                    });
                    if is_current {
                        return Ok(());
                    }
                    match store.drive(&drive)? {
                        Some(key) => store.remove_drive(key),
                        None => Ok(()),
                    }
                })
                .await;
            match removed {
                Ok(()) => forgotten.push(old),
                // What becomes of the folder is decided first.
                Err(TreeError::State(StateError::DriveHasRoots)) => {}
                Err(error) => {
                    warn!(account = %id, error = %chain(&error), "cannot remove the tree of a replaced drive yet");
                    break;
                }
            }
        }
        if !forgotten.is_empty() {
            shared.update(id, |live| {
                live.record
                    .replaced_drives
                    .retain(|drive| !forgotten.contains(drive));
            });
            // Should this fail, the next start looks for what is not there.
            shared.persist_or_log().await;
        }
    }

    /// Replaces the excluded folders of `drive`.
    pub(crate) async fn exclude(
        &self,
        shared: &Shared,
        id: &str,
        drive: DriveId,
        folders: Vec<ItemId>,
    ) -> Result<(), TreeError> {
        let mut writer = Arc::clone(&self.writer).lock_owned().await;
        if writer.unsaved {
            // Without the id in the account file nobody would notice that the choice was lost.
            shared
                .persist()
                .await
                .map_err(|error| TreeError::Local(chain(&error)))?;
            writer.unsaved = false;
        }
        // Held through the write: no totals are worked out, or given, between the new choice and the
        // note that the old figures are not of it.
        let mut totals = Arc::clone(&self.totals).lock_owned().await;
        let status = self
            .write_with(writer, drive, move |store, key| {
                store.set_exclusions(key, &folders)?;
                store.tree(key).status()
            })
            .await?;
        totals.stale = true;
        drop(totals);
        // The choice changed though nothing else did: always signalled.
        self.set(shared, id, |view| {
            view.status = Some(status);
            view.signalled = None;
        });
        Ok(())
    }

    /// What tells whether a write ran during a read that begins now.
    fn write_mark(&self) -> (bool, u64) {
        // The count first: a write that begins in between shows in one of the two.
        let begun = self.writes.load(Ordering::SeqCst);
        (self.writer.try_lock().is_err(), begun)
    }

    /// Whether `error` came of a write that ran at some moment since `mark`, on a disk where it holds
    /// up the readers. The write may have ended since the read gave up.
    fn read_error(&self, error: TreeError, mark: (bool, u64)) -> TreeError {
        let written = || mark.0 || self.write_mark() != mark;
        match error {
            TreeError::State(StateError::Unavailable { .. }) if written() => TreeError::Busy,
            error => error,
        }
    }

    /// Runs `read` on the tree of `drive`.
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        drive: DriveId,
        read: impl FnOnce(&Tree<'_>) -> Result<T, StateError> + Send + 'static,
    ) -> Result<T, TreeError> {
        self.read_with(drive, |tree, _| read(tree)).await
    }

    async fn read_with<T: Send + 'static>(
        &self,
        drive: DriveId,
        read: impl FnOnce(&Tree<'_>, &mut Option<Level>) -> Result<T, StateError> + Send + 'static,
    ) -> Result<T, TreeError> {
        let mark = self.write_mark();
        let mut reading = Arc::clone(&self.reader).lock_owned().await;
        let result = blocking(move || {
            let Reading { reader, level } = &mut *reading;
            let reader = reader.as_ref().ok_or(TreeError::NotOpen)?;
            let key = reader.drive(&drive)?.ok_or(TreeError::NotReady)?;
            Ok(reader.tree(key).consistent(|tree| read(tree, level))?)
        })
        .await
        .map_err(|error| self.read_error(error, mark));
        self.noted(result)
    }

    /// At most `limit` subfolders of `folder` (the top one when `None`) after the one with this
    /// name and id; `None` when the drive has no top folder yet. The level is read once for all of
    /// its pages, and again when the tree changed between them.
    pub(crate) async fn level(
        &self,
        drive: DriveId,
        folder: Option<ItemId>,
        after: Option<(String, String)>,
        limit: usize,
    ) -> Result<Option<LevelPage>, TreeError> {
        self.read_with(drive.clone(), move |tree, kept| {
            let folder = match folder {
                Some(folder) => folder,
                None => match tree.root()? {
                    Some(root) => root.id,
                    None => return Ok(None),
                },
            };
            let revision = tree.status()?.revision;
            let listing = match kept.take() {
                Some(level)
                    if level.revision == revision
                        && level.folder == folder
                        && level.drive == drive =>
                {
                    level.listing
                }
                _ => Arc::new(tree.folder(&folder)?),
            };
            let from = after.map_or(0, |after| {
                listing.subfolders.partition_point(|subfolder| {
                    (subfolder.name.as_str(), subfolder.id.as_str())
                        <= (after.0.as_str(), after.1.as_str())
                })
            });
            let end = from.saturating_add(limit).min(listing.subfolders.len());
            if end < listing.subfolders.len() {
                *kept = Some(Level {
                    drive,
                    folder: folder.clone(),
                    revision,
                    listing: Arc::clone(&listing),
                });
            }
            Ok(Some(LevelPage {
                excluded: tree.is_excluded(&folder)?.unwrap_or(false),
                exclusions: tree.exclusions()?.into_iter().collect(),
                folder,
                listing,
                range: from..end,
            }))
        })
        .await
    }

    /// What the whole tree of `drive` holds; `None` until it was listed whole once, and after a
    /// start in the middle of a change. Worked out once per revision, by one caller for all, and
    /// only of a settled tree: while it is a mixture of old and new, the last figures are given.
    pub(crate) async fn outline(&self, drive: DriveId) -> Result<Option<Figures>, TreeError> {
        let mark = self.write_mark();
        let mut totals = Arc::clone(&self.totals).lock_owned().await;
        let result = blocking(move || {
            let old_selection = totals.stale;
            let kept =
                totals
                    .outline
                    .as_ref()
                    .filter(|(of, _)| *of == drive)
                    .map(|(_, outline)| Figures {
                        outline: Arc::clone(outline),
                        old_selection,
                    });
            let work = || -> Result<Option<Figures>, TreeError> {
                let reader = totals.reader.as_ref().ok_or(TreeError::NotOpen)?;
                let Some(key) = reader.drive(&drive)? else {
                    return Ok(None);
                };
                // One state of the database: no page comes between the look and the sums.
                let tree = reader.tree(key);
                Ok(tree.consistent(|tree| {
                    let status = tree.status()?;
                    let current = kept.as_ref().is_some_and(|kept| {
                        !kept.old_selection && kept.outline.revision() == status.revision
                    });
                    if !status.complete() {
                        Ok(None)
                    } else if current || !status.settled() {
                        Ok(kept.clone())
                    } else {
                        Ok(Some(Figures {
                            outline: Arc::new(tree.outline()?),
                            old_selection: false,
                        }))
                    }
                })?)
            };
            match work() {
                Ok(figures) => {
                    totals.stale = figures
                        .as_ref()
                        .is_some_and(|figures| figures.old_selection);
                    totals.outline = figures
                        .as_ref()
                        .map(|figures| (drive, Arc::clone(&figures.outline)));
                    Ok(figures)
                }
                // Held up by a write: the last figures are better than none.
                Err(TreeError::State(StateError::Unavailable { .. })) if kept.is_some() => Ok(kept),
                Err(error) => Err(error),
            }
        })
        .await
        .map_err(|error| self.read_error(error, mark));
        self.noted(result)
    }
}

impl Live {
    /// Why the drive cannot be read, as far as the account itself says.
    pub(crate) fn tree_blocked(&self) -> Option<TreeProblem> {
        status::storage_blocked(self.facts())
            .or_else(|| {
                // The feed starts only once a check passed: until then the check's trouble is the
                // tree's.
                let started = self
                    .runtime
                    .as_ref()
                    .is_some_and(|runtime| runtime.session.borrow().is_some());
                self.last_error.filter(|_| !started)
            })
            .map(|error| match error {
                StorageError::Offline => TreeProblem::Offline,
                StorageError::Throttled => TreeProblem::Throttled,
                StorageError::NeedsSignIn => TreeProblem::NeedsSignIn,
                StorageError::KeyringLocked => TreeProblem::KeyringLocked,
                StorageError::NoSecretStore => TreeProblem::NoSecretStore,
                StorageError::NoDefaultKeyring => TreeProblem::NoDefaultKeyring,
                _ => TreeProblem::Provider,
            })
    }

    /// What `FolderTreeStatus` answers.
    pub(crate) fn tree_status(&self) -> FolderTreeStatus {
        let blocked = self.tree_blocked();
        let notice = self.record.tree_notice;
        let view = self.tree.view();
        // A database that cannot be used is so whatever the account's sign-in is.
        let database = matches!(
            view.problem,
            Some(TreeProblem::Database | TreeProblem::DatabaseNewer)
        );
        let (problem, retry_at) = match blocked {
            Some(blocked) if !database => (Some(blocked), None),
            _ => (view.problem, view.problem.and(view.retry_at)),
        };
        FolderTreeStatus {
            complete: view.status.is_some_and(|status| status.complete()),
            up_to_date: view.status.is_some_and(|status| status.settled()),
            reading: view.reading.is_some(),
            checked_at: view.checked_at,
            problem,
            retry_at,
            notice: notice.map(|notice| notice.what.notice()),
            notice_at: notice.map(|notice| notice.at),
            revision: view.revision().unwrap_or(0),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a panic is how a test fails")]
mod tests {
    use super::*;

    #[test]
    fn a_replacement_nobody_was_told_of_is_told_as_what_it_was() {
        let aside = Origin::ReplacedUnreadable {
            set_aside_as: "x".to_owned(),
        };
        let replaced = OpenEvent::Replaced {
            set_aside: PathBuf::new(),
            reason: String::new(),
        };
        assert_eq!(notice(&replaced, &aside), Some(DatabaseEvent::Replaced));
        assert_eq!(
            notice(&OpenEvent::Exchanged, &aside),
            Some(DatabaseEvent::Replaced)
        );
        assert_eq!(
            notice(&OpenEvent::Lost, &Origin::Lost),
            Some(DatabaseEvent::Lost)
        );
        assert_eq!(
            notice(&OpenEvent::Exchanged, &Origin::Lost),
            Some(DatabaseEvent::Lost)
        );
        assert_eq!(
            notice(&OpenEvent::Exchanged, &Origin::New),
            Some(DatabaseEvent::Exchanged)
        );
        for origin in [Origin::New, aside, Origin::Lost] {
            assert_eq!(notice(&OpenEvent::Opened, &origin), None);
        }
        assert_eq!(notice(&OpenEvent::Created, &Origin::New), None);
    }

    fn unavailable() -> TreeError {
        TreeError::State(StateError::Unavailable {
            path: PathBuf::new(),
            source: "database is locked".into(),
        })
    }

    /// A read a write held up is `Busy`, also when the write ended before anyone looked; one that
    /// failed by itself is a failure.
    #[tokio::test]
    async fn a_read_held_up_by_a_write_is_busy() {
        let tree = AccountTree::default();
        let mark = tree.write_mark();
        assert!(matches!(
            tree.read_error(unavailable(), mark),
            TreeError::State(_)
        ));
        // Began and ended during the read.
        tree.writes.fetch_add(1, Ordering::SeqCst);
        let error = tree.read_error(unavailable(), mark);
        assert!(matches!(error, TreeError::Busy));
        assert!(matches!(error.reply(), DaemonError::Busy(_)));
        // Ran when the read began, and ended.
        let writer = tree.writer.lock().await;
        let mark = tree.write_mark();
        drop(writer);
        assert!(matches!(
            tree.read_error(unavailable(), mark),
            TreeError::Busy
        ));
        let mark = tree.write_mark();
        assert!(matches!(
            tree.read_error(TreeError::NotReady, mark),
            TreeError::NotReady
        ));
    }

    /// A database that a try left closed, or closed because the daemon stops, is no removed account.
    #[tokio::test]
    async fn a_closed_database_is_not_a_removed_account() {
        let drive = DriveId::new("0a1b2c3d4e5f6a7b").unwrap();
        for closed in [None, Some(Closed::Stopping), Some(Closed::Removed)] {
            let tree = AccountTree::default();
            tree.view().ready = true;
            if let Some(why) = closed {
                tree.close(why).await;
            }
            let errors = [
                tree.cursor(drive.clone()).await.unwrap_err(),
                tree.read(drive.clone(), |_| Ok(())).await.unwrap_err(),
                tree.outline(drive.clone()).await.err().unwrap(),
            ];
            for error in errors {
                let expected = match closed {
                    None => matches!(error, TreeError::NotOpen),
                    Some(Closed::Stopping) => matches!(error, TreeError::Stopping),
                    Some(Closed::Removed) => matches!(error, TreeError::Gone),
                };
                assert!(expected, "{closed:?}: {error:?}");
                assert_eq!(
                    matches!(error.reply(), DaemonError::UnknownAccount(_)),
                    closed == Some(Closed::Removed)
                );
            }
            assert!(!tree.view().ready);
        }
    }

    /// Nothing of the old drive is shown for the new one; only Microsoft's wait goes on.
    #[test]
    fn another_drive_starts_with_nothing_known() {
        let until = Instant::now() + Duration::from_secs(60);
        for held_for in [TreeProblem::Throttled, TreeProblem::ChangesUnreadable] {
            let tree = AccountTree::default();
            *tree.view() = View {
                status: Some(TreeStatus {
                    phase: TreePhase::Settled,
                    revision: 7,
                    resync: None,
                }),
                checked_at: Some(1),
                problem: Some(held_for),
                not_before: Some(until),
                held_for: Some(held_for),
                ..View::default()
            };
            tree.drive_changed();
            let view = tree.view();
            assert!(view.status.is_none() && view.checked_at.is_none());
            let stays = held_for == TreeProblem::Throttled;
            assert_eq!(view.not_before.is_some(), stays);
            assert_eq!(view.problem.is_some(), stays);
        }
    }
}
