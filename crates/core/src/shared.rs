//! The state every task of the core shares: the accounts as they live in this run, the
//! operations in progress, the account file and the events going out.
//!
//! The state sits behind one synchronous lock that is never held across an `await`; the account
//! file is written by one writer at a time, each write taking a snapshot after it got its turn,
//! so the last write always holds the newest state.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use my_drive_ipc::{
    Event,
    types::{
        AccountDetails, AccountKind, AccountProblem, AccountState, AccountStatus, AccountStorage,
        AccountSummary, PROVIDER_ONEDRIVE, Page, StatusReason, StorageError, StorageLevel,
        TreeProblem,
    },
};
use my_drive_log::chain;
use my_drive_onedrive::{AccountIdentity, AccountKind as ProviderKind, CancelHandle, Session};
use my_drive_secrets::StoreWatch;
use tokio::{
    sync::{Notify, mpsc, watch},
    task::JoinSet,
};
use tracing::warn;
use zbus::names::OwnedUniqueName;

use crate::{
    cancel::Cancel,
    env::Environment,
    errors,
    file::{
        self, AccountFile, AccountRecord, FileError, LeftPrompts, Pending, QueuedDeletion, Stored,
        TreeNoticeRecord,
    },
    status::{self, Facts, StoreBlock},
    tree::AccountTree,
    waiting::{Before, UserActions, backoff},
};

/// One account in this run.
#[derive(Debug)]
pub(crate) struct Live {
    /// What is kept between runs.
    pub(crate) record: AccountRecord,
    /// Why the password store cannot give its sign-in, when it cannot.
    pub(crate) block: Option<StoreBlock>,
    /// The password store answered and holds no sign-in for it (in this run only: it may come
    /// back, with the keyring that holds it set as the default again).
    pub(crate) token_missing: bool,
    /// What the password store said, as the text behind **Show details**, while `block` or
    /// `token_missing` holds.
    pub(crate) store_details: Option<String>,
    /// A check runs now.
    pub(crate) checking: bool,
    /// When the last check ended.
    pub(crate) last_check: Option<Instant>,
    /// When `CheckNow` last woke the task: the 30-second gap counts from it as well.
    pub(crate) last_wake: Option<Instant>,
    /// Microsoft asked to wait until then (throttled): no check is made sooner, on request or
    /// not.
    pub(crate) retry_at: Option<Instant>,
    /// A rotated sign-in cannot be stored without a prompt of the password store, which
    /// background work never shows: it waits for the user to unlock (shown as a locked keyring).
    /// The writer (by its number) that waits; `None` when none does.
    pub(crate) writes_blocked: Option<u64>,
    /// Why the last check of the storage failed (offline, throttled, Microsoft's error).
    pub(crate) last_error: Option<StorageError>,
    /// It is being signed out.
    pub(crate) signing_out: bool,
    /// Its task, while it runs.
    pub(crate) runtime: Option<Runtime>,
    /// Its folder tree. One for as long as the account exists: the state database can be open
    /// only once.
    pub(crate) tree: Arc<AccountTree>,
}

/// The handles of an account's task.
#[derive(Debug, Clone)]
pub(crate) struct Runtime {
    /// Wakes the task for a check now.
    pub(crate) wake: Arc<Notify>,
    /// Wakes the change feed for a look now.
    pub(crate) feed_wake: Arc<Notify>,
    /// The session the change feed may use: there once its identity check passed, gone when the
    /// task gives it up.
    pub(crate) session: Arc<watch::Sender<Option<Session>>>,
    /// Stops the task, its writer of rotated sign-ins and the change feed.
    pub(crate) stop: Cancel,
}

impl Runtime {
    pub(crate) fn new() -> Self {
        Self {
            wake: Arc::default(),
            feed_wake: Arc::default(),
            session: Arc::new(watch::Sender::new(None)),
            stop: Cancel::new(),
        }
    }
}

impl Live {
    pub(crate) fn new(record: AccountRecord) -> Self {
        Self {
            record,
            block: None,
            token_missing: false,
            store_details: None,
            checking: false,
            last_check: None,
            last_wake: None,
            retry_at: None,
            writes_blocked: None,
            last_error: None,
            signing_out: false,
            runtime: None,
            tree: Arc::default(),
        }
    }

    /// Whether the window may see it: not while it is being added.
    pub(crate) fn visible(&self) -> bool {
        self.record.pending != Some(Pending::Adding)
    }

    /// Whether its task may run: not while it is being added or signed out.
    pub(crate) fn startable(&self) -> bool {
        !self.signing_out && self.record.pending.is_none()
    }

    pub(crate) fn facts(&self) -> Facts {
        Facts {
            block: self
                .block
                .or(self.writes_blocked.map(|_| StoreBlock::Locked)),
            signed_out: self
                .record
                .signed_out
                .as_ref()
                .map(|signed_out| signed_out.reason.reason())
                .or(self.token_missing.then_some(StatusReason::Missing)),
        }
    }

    pub(crate) fn summary(&self) -> AccountSummary {
        let identity = &self.record.identity;
        AccountSummary {
            id: self.record.id.clone(),
            name: self.record.name.clone(),
            provider: PROVIDER_ONEDRIVE.to_owned(),
            kind: match identity.kind() {
                ProviderKind::Personal => AccountKind::Personal,
                ProviderKind::WorkOrSchool => AccountKind::Work,
            },
            email: identity.email().to_owned(),
            state: status::state(self.facts()).0,
            setup_finished: false,
        }
    }

    pub(crate) fn status(&self) -> AccountStatus {
        let (state, reason) = status::state(self.facts());
        AccountStatus {
            state,
            reason,
            email: self.record.identity.email().to_owned(),
        }
    }

    pub(crate) fn storage(&self) -> AccountStorage {
        let stored = self.record.storage.as_ref();
        AccountStorage {
            used: stored.and_then(|storage| storage.used),
            total: stored.and_then(|storage| storage.total),
            level: stored.map_or(StorageLevel::Normal, |storage| {
                status::level(&storage.quota())
            }),
            updated_at: stored.map(|storage| storage.checked_at),
            checking: self.checking,
            last_error: status::storage_blocked(self.facts()).or(self.last_error),
        }
    }

    /// Records what the password store said when the sign-in was needed: `block` (`None`: it
    /// holds no sign-in for the account), with the text behind **Show details**.
    pub(crate) fn store_refused(&mut self, block: Option<StoreBlock>, details: String) {
        self.token_missing = block.is_none();
        self.block = block;
        self.store_details = Some(details);
    }

    /// The password store gave the sign-in.
    pub(crate) fn store_answered(&mut self) {
        self.token_missing = false;
        self.block = None;
        self.store_details = None;
    }

    /// What stands behind the state shown (DESIGN §5.4).
    pub(crate) fn problem(&self) -> AccountProblem {
        let identity = &self.record.identity;
        let signed_out = self.record.signed_out.as_ref();
        let (state, reason) = status::state(self.facts());
        let details = match state {
            AccountState::SignedOut if reason != Some(StatusReason::Missing) => {
                signed_out.and_then(|signed_out| signed_out.details.clone())
            }
            AccountState::KeyringLocked if self.block.is_none() => {
                Some(errors::renewed_sign_in_waits())
            }
            AccountState::SetupNotFinished => None,
            _ => self.store_details.clone(),
        };
        let needs_consent = reason == Some(StatusReason::AdminConsentRequired);
        AccountProblem {
            details,
            organisation: identity.organisation().map(str::to_owned),
            admin_consent_address: identity
                .tenant_id()
                .filter(|_| needs_consent)
                .and_then(|tenant| tenant.admin_consent_address(&self.record.client_id)),
        }
    }

    /// Whether the account's task may be woken for a check at `now`, for any caller's request:
    /// not while a check runs, nor when the last check or wake-up was less than `gap` ago, nor
    /// before the time Microsoft asked to wait for (throttled). However often it is asked, the
    /// task wakes at most once per gap.
    pub(crate) fn may_check(&self, now: Instant, gap: Duration) -> bool {
        let recent =
            |at: Option<Instant>| at.is_some_and(|at| now.saturating_duration_since(at) < gap);
        !self.checking
            && !recent(self.last_check)
            && !recent(self.last_wake)
            && self.retry_at.is_none_or(|at| now >= at)
    }

    /// Wakes the account's task for a check, when it has one; with `changes`, its change feed too,
    /// which ends a rest of the feed: only for what the user asked for.
    pub(crate) fn wake(&mut self, now: Instant, changes: bool) {
        if let Some(runtime) = &self.runtime {
            self.last_wake = Some(now);
            runtime.wake.notify_one();
            if changes {
                runtime.feed_wake.notify_one();
            }
        }
    }

    /// Takes the account's identity as Microsoft gives it now; whether it has another drive.
    pub(crate) fn set_identity(&mut self, identity: AccountIdentity) -> bool {
        let old = self.record.identity.drive_id().to_owned();
        let moved = identity.drive_id() != old;
        self.record.identity = identity;
        if moved {
            let new = self.record.identity.drive_id();
            let replaced = &mut self.record.replaced_drives;
            replaced.retain(|drive| drive != new && *drive != old);
            replaced.push(old);
            self.tree.drive_changed();
        }
        moved
    }

    pub(crate) fn details(&self) -> AccountDetails {
        AccountDetails {
            client_id: self.record.client_id.to_string(),
            builtin_client_id: self.record.client_id.is_builtin(),
        }
    }
}

/// A sign-in in progress.
#[derive(Debug)]
pub(crate) struct SignInOp {
    /// The connection that started it: the only one that sees it.
    pub(crate) caller: OwnedUniqueName,
    /// The account it signs in again, `None` for a new one.
    pub(crate) account: Option<String>,
    /// Stops it.
    pub(crate) cancel: Cancel,
    /// Stops its browser sign-in, once it has one.
    pub(crate) provider_cancel: Option<CancelHandle>,
    /// The sign-in page's address, once it has one.
    pub(crate) address: Option<String>,
}

impl SignInOp {
    pub(crate) fn cancel(&self) {
        self.cancel.cancel();
        if let Some(handle) = &self.provider_cancel {
            handle.cancel();
        }
    }
}

/// A sign-out in progress.
#[derive(Debug)]
pub(crate) struct SignOutOp {
    pub(crate) caller: OwnedUniqueName,
    pub(crate) cancel: Cancel,
}

/// What a connection's window shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct View {
    pub(crate) account: Option<String>,
    pub(crate) page: Page,
    pub(crate) focused: bool,
}

/// Everything behind the lock.
#[derive(Debug, Default)]
pub(crate) struct State {
    pub(crate) accounts: Vec<Live>,
    pub(crate) pending_deletions: Vec<QueuedDeletion>,
    /// The removed accounts whose state databases are still to delete.
    pub(crate) pending_databases: Vec<String>,
    /// Those of them the worker may delete now: the removal is in the account file, so no failed
    /// write brings the account back, and the database is closed.
    pub(crate) deletable_databases: Vec<String>,
    pub(crate) sign_ins: HashMap<String, SignInOp>,
    pub(crate) sign_outs: HashMap<String, SignOutOp>,
    pub(crate) views: HashMap<OwnedUniqueName, View>,
    /// One lock per account for its sign-in in the password store: stores and deletions of one
    /// account never overlap (ARCHITECTURE §8).
    pub(crate) secret_locks: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

impl State {
    pub(crate) fn live(&self, id: &str) -> Option<&Live> {
        self.accounts.iter().find(|live| live.record.id == id)
    }

    pub(crate) fn live_mut(&mut self, id: &str) -> Option<&mut Live> {
        self.accounts.iter_mut().find(|live| live.record.id == id)
    }

    /// The account the window may see.
    pub(crate) fn visible(&self, id: &str) -> Option<&Live> {
        self.live(id).filter(|live| live.visible())
    }

    /// Forgets the secret lock of account `id` when nothing needs it any more: the account is
    /// gone, its sign-in is not queued, and nobody holds or waits for the lock (whoever does
    /// holds a clone of it).
    pub(crate) fn release_secret_lock(&mut self, id: &str) {
        let needed = self.live(id).is_some()
            || self
                .pending_deletions
                .iter()
                .any(|queued| queued.account == id)
            || self
                .secret_locks
                .get(id)
                .is_some_and(|lock| Arc::strong_count(lock) > 1);
        if !needed {
            self.secret_locks.remove(id);
        }
    }
}

/// The core's shared parts.
pub(crate) struct Shared {
    pub(crate) env: Environment,
    file: AccountFile,
    state: Mutex<State>,
    /// Whose turn it is to write the account file; held until the write is done, also when the
    /// caller stopped waiting for it.
    file_turn: Arc<tokio::sync::Mutex<()>>,
    events: mpsc::UnboundedSender<Event>,
    /// Stops everything: the daemon is stopping.
    pub(crate) stop: Cancel,
    /// Wakes the worker that deletes queued sign-ins.
    pub(crate) deletions: Notify,
    /// Wakes the worker that deletes the state databases of removed accounts.
    pub(crate) databases: Notify,
    /// The changes of the password store; `None` when it cannot be watched.
    store_watch: Option<StoreWatch>,
    /// Whether an `UnlockKeyring` runs.
    pub(crate) unlocking: std::sync::atomic::AtomicBool,
    /// Renames run one at a time, so a failed write undoes only its own rename.
    pub(crate) renames: tokio::sync::Mutex<()>,
    /// Counts the user's own dealings with the password store (an unlock they asked for, a
    /// sign-in or sign-out that reached the store): background work that needs a prompt waits
    /// for the next one and only then may show it.
    user_acted: watch::Sender<u64>,
    /// How much of the user's own work with the password store runs now ([`UserWork`]).
    user_works: watch::Sender<usize>,
    tasks: Mutex<JoinSet<()>>,
}

impl std::fmt::Debug for Shared {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shared")
            .field("env", &self.env)
            .finish_non_exhaustive()
    }
}

/// What the window sees of one account, to tell which events a change needs.
#[derive(PartialEq)]
struct Seen {
    summary: AccountSummary,
    status: AccountStatus,
    storage: AccountStorage,
    details: AccountDetails,
    problem: AccountProblem,
}

/// What the account itself says about its folder tree: why it cannot be read, and what happened
/// to its state database.
type SeenOfTree = (Option<TreeProblem>, Option<TreeNoticeRecord>);

impl Seen {
    fn of(live: &Live) -> Option<Self> {
        live.visible().then(|| Self {
            summary: live.summary(),
            status: live.status(),
            storage: live.storage(),
            details: live.details(),
            problem: live.problem(),
        })
    }
}

impl Shared {
    pub(crate) fn new(
        env: Environment,
        file: AccountFile,
        stored: Stored,
        store_watch: Option<StoreWatch>,
        events: mpsc::UnboundedSender<Event>,
    ) -> Self {
        Self {
            env,
            file,
            state: Mutex::new(State {
                accounts: stored.accounts.into_iter().map(Live::new).collect(),
                pending_deletions: stored.pending_key_deletions,
                deletable_databases: stored.pending_database_deletions.clone(),
                pending_databases: stored.pending_database_deletions,
                ..State::default()
            }),
            file_turn: Arc::default(),
            events,
            stop: Cancel::new(),
            deletions: Notify::new(),
            databases: Notify::new(),
            store_watch,
            unlocking: std::sync::atomic::AtomicBool::new(false),
            renames: tokio::sync::Mutex::new(()),
            user_acted: watch::Sender::new(0),
            user_works: watch::Sender::new(0),
            tasks: Mutex::new(JoinSet::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves the state as it was at that point, which is
        // still a valid state: every change is made in one step under the lock.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `f` on the state.
    pub(crate) fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
        f(&mut self.lock())
    }

    /// Changes account `id` with `f` and sends the events the change needs; `None` when the
    /// account does not exist.
    pub(crate) fn update<T>(&self, id: &str, f: impl FnOnce(&mut Live) -> T) -> Option<T> {
        let of_tree = |live: &Live| -> Option<SeenOfTree> {
            live.visible()
                .then(|| (live.tree_blocked(), live.record.tree_notice))
        };
        let (result, before, after, tree_changed) = {
            let mut state = self.lock();
            let live = state.live_mut(id)?;
            let (before, tree) = (Seen::of(live), of_tree(live));
            let result = f(live);
            (result, before, Seen::of(live), of_tree(live) != tree)
        };
        self.announce(id, before.as_ref(), after.as_ref());
        if tree_changed {
            self.emit(Event::FolderTreeChanged(id.to_owned()));
        }
        Some(result)
    }

    /// Sends the events for a change of account `id` from `before` to `after`.
    fn announce(&self, id: &str, before: Option<&Seen>, after: Option<&Seen>) {
        if before == after {
            return;
        }
        let summary = |seen: Option<&Seen>| seen.map(|seen| seen.summary.clone());
        if summary(before) != summary(after) {
            self.emit(Event::AccountsChanged);
        }
        if after.is_some() {
            self.emit(Event::AccountChanged(id.to_owned()));
        }
    }

    /// Sends the events for an account that was added, shown or removed.
    pub(crate) fn accounts_changed(&self) {
        self.emit(Event::AccountsChanged);
    }

    pub(crate) fn emit(&self, event: Event) {
        // The receiver lives as long as the daemon serves; after it is gone nobody listens.
        let _ = self.events.send(event);
    }

    /// Records that the user just dealt with the password store, waking the background work
    /// that waits for it.
    pub(crate) fn user_acted(&self) {
        self.user_acted
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Marks work of the user's own with the password store (a sign-in or sign-out reaching it,
    /// an unlock) as running until the guard is dropped. Background work lets go of a prompt it
    /// has open and opens none meanwhile: the store shows one prompt at a time, and the user must
    /// never wait behind one they did not ask for and may have forgotten.
    pub(crate) fn user_work(&self) -> UserWork<'_> {
        self.user_works.send_modify(|count| *count += 1);
        UserWork(self)
    }

    /// Ends when work of the user's own runs; at once when some does.
    pub(crate) async fn user_work_begins(&self) {
        let mut works = self.user_works.subscribe();
        // The sender lives in `self`: there is no error.
        let _ = works.wait_for(|count| *count > 0).await;
    }

    /// Ends when no work of the user's own runs; at once when none does.
    pub(crate) async fn user_work_ends(&self) {
        let mut works = self.user_works.subscribe();
        let _ = works.wait_for(|count| *count == 0).await;
    }

    /// Whether work of the user's own runs now.
    pub(crate) fn user_works(&self) -> bool {
        *self.user_works.borrow() > 0
    }

    /// The user's dealings with the password store from now on.
    pub(crate) fn user_actions(&self) -> UserActions {
        UserActions(self.user_acted.subscribe())
    }

    /// Where the password store and the user stand now: taken before the store is asked, so
    /// nothing that changes meanwhile is missed ([`Before`]).
    pub(crate) fn before(&self) -> Before {
        Before {
            changes: self.store_watch.as_ref().map(StoreWatch::changes),
            user: self.user_actions(),
        }
    }

    /// [`State::release_secret_lock`].
    pub(crate) fn release_secret_lock(&self, id: &str) {
        self.with(|state| state.release_secret_lock(id));
    }

    /// The lock of account `id`'s sign-in in the password store.
    pub(crate) fn secret_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.with(|state| {
            Arc::clone(
                state
                    .secret_locks
                    .entry(id.to_owned())
                    .or_insert_with(Default::default),
            )
        })
    }

    /// Writes the account file with the state as it is once this write gets its turn.
    pub(crate) async fn persist(&self) -> Result<(), FileError> {
        let turn = Arc::clone(&self.file_turn).lock_owned().await;
        let stored = self.with(|state| Stored {
            accounts: state
                .accounts
                .iter()
                .map(|live| live.record.clone())
                .collect(),
            pending_key_deletions: state.pending_deletions.clone(),
            pending_database_deletions: state.pending_databases.clone(),
        });
        let file = self.file.clone();
        // The turn goes with the write: should the caller be cancelled, a later write, which holds
        // newer state, still comes after this one.
        let write = move || {
            let _turn = turn;
            file.save(&stored)
        };
        tokio::task::spawn_blocking(write)
            .await
            .map_err(|error| FileError::Io {
                what: "write",
                path: self.file.path(),
                source: std::io::Error::other(error.to_string()),
            })?
    }

    /// [`Shared::persist`], for changes that are already true in memory and whose loss in a
    /// crash the file's own rules repair (a pending mark finishes the change at the next
    /// start): a failure is logged.
    pub(crate) async fn persist_or_log(&self) {
        if let Err(error) = self.persist().await {
            warn!(error = %chain(&error), "cannot write the account file");
        }
    }

    /// [`Shared::persist`], tried again until it succeeds: for a change without which the file's
    /// rules would do harm at the next start. One last time when the daemon stops.
    pub(crate) fn persist_until_written(self: &Arc<Self>) {
        let shared = Arc::clone(self);
        self.spawn(async move {
            let mut failures = 0_u32;
            while let Err(error) = shared.persist().await {
                warn!(error = %chain(&error), "cannot write the account file; trying again");
                if shared.stop.is_cancelled() {
                    return;
                }
                tokio::select! {
                    () = tokio::time::sleep(backoff(&shared, failures)) => {}
                    () = shared.stop.cancelled() => {}
                }
                failures = failures.saturating_add(1);
            }
        });
    }

    /// Removes the account files set aside too long ago.
    pub(crate) async fn remove_old_copies(&self) {
        let file = self.file.clone();
        if let Err(error) = tokio::task::spawn_blocking(move || file.remove_old_copies()).await {
            warn!(%error, "cannot remove old account files set aside");
        }
    }

    /// Queues the sign-in of account `id` for deletion (the caller writes the file and wakes the
    /// worker); the password store may still save it through `prompts`.
    pub(crate) fn queue_deletion(state: &mut State, id: &str, prompts: Vec<LeftPrompts>) {
        file::queue_deletion(&mut state.pending_deletions, id, prompts);
    }

    /// Runs `task` until the daemon stops; [`Shared::join`] waits for it.
    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        // Finished tasks are collected as new ones start, so the set does not grow.
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    /// Waits for the tasks to end, at most `limit`; aborts what is left.
    pub(crate) async fn join(&self, limit: Duration) {
        let mut tasks =
            std::mem::take(&mut *self.tasks.lock().unwrap_or_else(PoisonError::into_inner));
        let all = async { while tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(limit, all).await.is_err() {
            warn!("some of the daemon's work did not stop in time and was cut short");
        }
    }
}

/// Work of the user's own with the password store, running until this is dropped
/// ([`Shared::user_work`]).
#[must_use]
pub(crate) struct UserWork<'a>(&'a Shared);

impl Drop for UserWork<'_> {
    fn drop(&mut self) {
        self.0
            .user_works
            .send_modify(|count| *count = count.saturating_sub(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file::{SignedOut, SignedOutRecord, tests::record};

    #[test]
    fn a_problem_belongs_to_the_state_shown() {
        let mut live = Live::new(record(1));
        let organisation = Some("Example".to_owned());
        let nothing = AccountProblem {
            organisation: organisation.clone(),
            ..AccountProblem::default()
        };
        assert_eq!(live.problem(), nothing);

        live.record.signed_out = Some(SignedOutRecord::new(
            SignedOut::Ended,
            "my-drive error: sign_in_again\nCodes: AADSTS700082\n",
        ));
        let problem = live.problem();
        assert_eq!(
            problem.details.as_deref(),
            Some("my-drive error: sign_in_again\nCodes: AADSTS700082\n")
        );
        assert_eq!(problem.admin_consent_address, None);

        // Only for this reason, built from the account's tenant and its client id.
        live.record.signed_out = Some(SignedOutRecord::new(SignedOut::AdminConsentRequired, "x"));
        let problem = live.problem();
        assert_eq!(problem.organisation, organisation);
        let address = problem.admin_consent_address.unwrap();
        assert!(
            address.starts_with(
                "https://login.microsoftonline.com/11111111-2222-3333-4444-555555555555/"
            ) && address.contains(&live.record.client_id.to_string()),
            "{address}"
        );

        // The password store's state is shown first, and so are its details.
        live.store_refused(Some(StoreBlock::Locked), "the store's".to_owned());
        assert_eq!(live.problem().details.as_deref(), Some("the store's"));
        assert_eq!(live.problem().admin_consent_address, None);
        live.store_answered();
        live.record.signed_out = None;
        assert_eq!(live.problem(), nothing);
        live.store_refused(None, "none found".to_owned());
        assert_eq!(live.status().reason, Some(StatusReason::Missing));
        assert_eq!(live.problem().details.as_deref(), Some("none found"));
        live.store_answered();
        live.writes_blocked = Some(1);
        assert_eq!(live.status().state, AccountState::KeyringLocked);
        let waiting = live.problem().details.unwrap();
        assert!(
            waiting.starts_with("my-drive error: keyring_locked\n"),
            "{waiting}"
        );
    }

    /// The gate every request for a check goes through.
    #[test]
    fn a_check_is_due_once_per_gap_and_never_before_microsofts_time() {
        let gap = Duration::from_secs(30);
        let long_ago = Instant::now();
        let just_now = long_ago + Duration::from_secs(2);
        let now = long_ago + Duration::from_secs(31);
        let mut live = Live::new(record(1));
        assert!(live.may_check(now, gap));
        live.last_check = Some(long_ago);
        live.last_wake = Some(long_ago);
        assert!(live.may_check(now, gap));
        live.last_check = Some(just_now);
        assert!(!live.may_check(now, gap));
        live.last_check = Some(long_ago);
        live.last_wake = Some(just_now);
        assert!(!live.may_check(now, gap));
        live.last_wake = Some(long_ago);
        live.retry_at = Some(now + Duration::from_secs(1));
        assert!(!live.may_check(now, gap));
        live.retry_at = Some(now);
        assert!(live.may_check(now, gap));
        live.checking = true;
        assert!(!live.may_check(now, gap));
    }

    #[test]
    fn a_secret_lock_is_forgotten_only_when_nothing_needs_it() {
        let mut state = State::default();
        let id = format!("{:032x}", 1);
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        state.secret_locks.insert(id.clone(), Arc::clone(&lock));
        state.accounts.push(Live::new(record(1)));
        // The account exists.
        state.release_secret_lock(&id);
        assert!(state.secret_locks.contains_key(&id));
        state.accounts.clear();
        // Someone holds or waits for it.
        state.release_secret_lock(&id);
        assert!(state.secret_locks.contains_key(&id));
        drop(lock);
        // Its sign-in waits to be deleted.
        file::queue_deletion(&mut state.pending_deletions, &id, Vec::new());
        state.release_secret_lock(&id);
        assert!(state.secret_locks.contains_key(&id));
        state.pending_deletions.clear();
        state.release_secret_lock(&id);
        assert!(state.secret_locks.is_empty());
    }
}
