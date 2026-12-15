//! The state every task of the core shares: the accounts as they live in this run, the
//! operations in progress, the account file and the events going out.
//!
//! The state sits behind one synchronous lock that is never held across an `await`; the account
//! file is written by one writer at a time, each write taking a snapshot after it got its turn,
//! so the last write always holds the newest state.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Instant,
};

use my_drive_ipc::{
    Event,
    types::{
        AccountDetails, AccountKind, AccountStatus, AccountStorage, AccountSummary,
        PROVIDER_ONEDRIVE, Page, StatusReason, StorageError, StorageLevel,
    },
};
use my_drive_log::chain;
use my_drive_onedrive::{AccountKind as ProviderKind, CancelHandle};
use tokio::{
    sync::{Notify, mpsc, watch},
    task::JoinSet,
};
use tracing::warn;
use zbus::names::OwnedUniqueName;

use crate::{
    cancel::Cancel,
    env::Environment,
    file::{self, AccountFile, AccountRecord, FileError, Pending, Stored},
    status::{self, Facts, StoreBlock},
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
}

/// The handles of an account's task.
#[derive(Debug, Clone)]
pub(crate) struct Runtime {
    /// Wakes the task for a check now.
    pub(crate) wake: Arc<Notify>,
    /// Stops the task and its writer of rotated sign-ins.
    pub(crate) stop: Cancel,
}

impl Live {
    pub(crate) fn new(record: AccountRecord) -> Self {
        Self {
            record,
            block: None,
            token_missing: false,
            checking: false,
            last_check: None,
            last_wake: None,
            retry_at: None,
            writes_blocked: None,
            last_error: None,
            signing_out: false,
            runtime: None,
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
                .map(file::SignedOut::reason)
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
    pub(crate) pending_deletions: Vec<String>,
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
            || self.pending_deletions.iter().any(|queued| queued == id)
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
    file_turn: tokio::sync::Mutex<()>,
    events: mpsc::UnboundedSender<Event>,
    /// Stops everything: the daemon is stopping.
    pub(crate) stop: Cancel,
    /// Wakes the worker that deletes queued sign-ins.
    pub(crate) deletions: Notify,
    /// Whether an `UnlockKeyring` runs.
    pub(crate) unlocking: std::sync::atomic::AtomicBool,
    /// Renames run one at a time, so a failed write undoes only its own rename.
    pub(crate) renames: tokio::sync::Mutex<()>,
    /// Counts the user's own dealings with the password store (an unlock they asked for, a
    /// sign-in or sign-out that reached the store): background work that needs a prompt waits
    /// for the next one and only then may show it.
    user_acted: watch::Sender<u64>,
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
}

impl Seen {
    fn of(live: &Live) -> Option<Self> {
        live.visible().then(|| Self {
            summary: live.summary(),
            status: live.status(),
            storage: live.storage(),
            details: live.details(),
        })
    }
}

impl Shared {
    pub(crate) fn new(
        env: Environment,
        file: AccountFile,
        stored: Stored,
        events: mpsc::UnboundedSender<Event>,
    ) -> Self {
        Self {
            env,
            file,
            state: Mutex::new(State {
                accounts: stored.accounts.into_iter().map(Live::new).collect(),
                pending_deletions: stored.pending_key_deletions,
                ..State::default()
            }),
            file_turn: tokio::sync::Mutex::new(()),
            events,
            stop: Cancel::new(),
            deletions: Notify::new(),
            unlocking: std::sync::atomic::AtomicBool::new(false),
            renames: tokio::sync::Mutex::new(()),
            user_acted: watch::Sender::new(0),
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
        let (result, before, after) = {
            let mut state = self.lock();
            let live = state.live_mut(id)?;
            let before = Seen::of(live);
            let result = f(live);
            (result, before, Seen::of(live))
        };
        self.announce(id, before.as_ref(), after.as_ref());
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

    /// Waits for the next [`Shared::user_acted`] after this call.
    pub(crate) fn next_user_action(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut receiver = self.user_acted.subscribe();
        receiver.mark_unchanged();
        async move {
            // An error means the core is gone: nothing will ever come.
            if receiver.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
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
        let _turn = self.file_turn.lock().await;
        let stored = self.with(|state| Stored {
            accounts: state
                .accounts
                .iter()
                .map(|live| live.record.clone())
                .collect(),
            pending_key_deletions: state.pending_deletions.clone(),
        });
        let file = self.file.clone();
        tokio::task::spawn_blocking(move || file.save(&stored))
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

    /// Queues the sign-in of account `id` for deletion (the caller wakes the worker).
    pub(crate) fn queue_deletion(state: &mut State, id: &str) {
        file::queue_deletion(&mut state.pending_deletions, id);
    }

    /// Runs `task` until the daemon stops; [`Shared::join`] waits for it.
    pub(crate) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        // Finished tasks are collected as new ones start, so the set does not grow.
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    /// Waits for the tasks to end, at most `limit`; aborts what is left.
    pub(crate) async fn join(&self, limit: std::time::Duration) {
        let mut tasks =
            std::mem::take(&mut *self.tasks.lock().unwrap_or_else(PoisonError::into_inner));
        let all = async { while tasks.join_next().await.is_some() {} };
        if tokio::time::timeout(limit, all).await.is_err() {
            warn!("some of the daemon's work did not stop in time and was cut short");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_lock_is_forgotten_only_when_nothing_needs_it() {
        let mut state = State::default();
        let id = format!("{:032x}", 1);
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        state.secret_locks.insert(id.clone(), Arc::clone(&lock));
        state
            .accounts
            .push(Live::new(crate::file::tests::record(1)));
        // The account exists.
        state.release_secret_lock(&id);
        assert!(state.secret_locks.contains_key(&id));
        state.accounts.clear();
        // Someone holds or waits for it.
        state.release_secret_lock(&id);
        assert!(state.secret_locks.contains_key(&id));
        drop(lock);
        // Its sign-in waits to be deleted.
        state.pending_deletions.push(id.clone());
        state.release_secret_lock(&id);
        assert!(state.secret_locks.contains_key(&id));
        state.pending_deletions.clear();
        state.release_secret_lock(&id);
        assert!(state.secret_locks.is_empty());
    }
}
