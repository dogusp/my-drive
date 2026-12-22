//! The my-drive daemon's core (ARCHITECTURE §3, "the engine host"): its accounts, signing in and
//! out, checking each account's sign-in and storage, and the queue of sign-ins to delete. It
//! takes commands through [`my_drive_ipc::Backend`], which the daemon's D-Bus object calls after
//! checking the caller and the arguments, and sends [`my_drive_ipc::Event`]s out for the daemon
//! to turn into signals. It holds no Qt and no bus object of its own.
//!
//! What it keeps between runs is the account file (`file`, `$XDG_STATE_HOME/my-drive/accounts.json`):
//! never a token, which lives only in the Secret Service (ARCHITECTURE §8).
//!
//! # Tasks
//!
//! - One task per account (`account`): loads its sign-in, checks its identity before anything
//!   else, reads its storage at start, every 30 minutes and on request, and stores the refresh
//!   tokens Microsoft rotates, one store at a time per account.
//! - One task per sign-in (`signin`) and per sign-out (`signout`), bound to the bus connection
//!   that started it: only that connection sees its progress, may cancel it, or read its
//!   address; it is cancelled when that connection leaves the bus.
//! - One change feed per account (`feed`), beside its task: reads the drive's changes into the
//!   account's state database (`tree`), once the task's identity check passed.
//! - One worker for the sign-ins to delete (`deletions`) and one for the state databases of
//!   removed accounts (`databases`).

mod account;
mod cancel;
mod databases;
mod deletions;
mod details;
mod env;
mod errors;
mod feed;
mod file;
mod folders;
mod ids;
mod names;
mod remote;
mod saving;
mod shared;
mod signin;
mod signout;
mod status;
mod tree;
mod waiting;

use std::{sync::Arc, time::Duration};

use my_drive_ipc::{
    Backend, BoxFuture, DaemonError, Event,
    types::{
        AccountDetails, AccountProblem, AccountStatus, AccountStorage, AccountSummary,
        FolderTreeStatus, FolderTreeSummary, FoundFolder, PROVIDER_ONEDRIVE, Page,
        RemoteFolderPage, RenameResult, SecretStoreAvailability, SecretStoreState, Selection,
        UnusableItemPage, WhenStoreUnreachable,
    },
};
use my_drive_onedrive::ClientId;
use my_drive_secrets::Availability;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};
use zbus::names::OwnedUniqueName;

/// The entry point of the fuzz target (`fuzz/`) and its property tests: the account file's
/// parser, which reads whatever is in the user's state folder at every start.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing {
    use crate::file::{Parsed, parse, render_for_fuzzing};

    /// Parses `bytes` as the account file and returns how many accounts it read. Never panics
    /// on any input, except to report a broken promise: what it reads, written again and read
    /// back, is the same and needs no cleaning.
    ///
    /// # Panics
    ///
    /// When a cleaned file does not read back as itself: that is the bug the fuzzer looks for.
    #[must_use]
    pub fn account_file(bytes: &[u8]) -> usize {
        let Parsed::Read(stored, _) = parse(bytes) else {
            return 0;
        };
        let Ok(text) = render_for_fuzzing(&stored) else {
            return 0;
        };
        match parse(text.as_bytes()) {
            Parsed::Read(again, changed) => {
                assert!(!changed.changed, "a cleaned file needed cleaning again");
                assert_eq!(again, stored, "a cleaned file did not read back as itself");
            }
            other => panic!("a cleaned file did not read back: {other:?}"),
        }
        stored.accounts.len()
    }
}

pub use env::{
    DesktopBrowser, Environment, Microsoft, MicrosoftOnline, OpenBrowser, Timing, state_folder,
};
pub use file::FileError;

use crate::{
    cancel::Cancel,
    errors::missing_reason,
    file::AccountFile,
    shared::{Shared, SignInOp, SignOutOp, View},
};

/// The most sign-ins that may run at once, for all connections together.
pub const MAX_SIGN_INS: usize = 4;

/// How long [`Core::shutdown`] waits for the core's work to stop.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

/// The seconds since 1970 now (0 before 1970, which no clock this runs on shows).
pub(crate) fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Why the core could not start.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StartError {
    /// The account file cannot be used.
    #[error(transparent)]
    File(#[from] FileError),
    /// [`Core::start`] was called twice.
    #[error("the core was started already")]
    Started,
}

/// Where the core is in its start.
#[derive(Debug, Clone)]
enum Phase {
    /// [`Core::new`] made it; [`Core::start`] has not finished.
    Waiting,
    /// Running.
    Running(Arc<Shared>),
    /// [`Core::start`] failed, or the core was shut down before it started.
    Failed,
}

/// What [`Core::start`] needs, kept from [`Core::new`] until then.
#[derive(Debug)]
struct Pending {
    env: Environment,
    events: mpsc::UnboundedSender<Event>,
}

/// The daemon's core. Cloning shares it.
///
/// It is made in two steps so that nothing is read or written before the daemon owns its bus
/// name: [`Core::new`] touches nothing, and [`Core::start`] reads the account file and starts
/// the work. Calls that come in between wait for the start to end.
#[derive(Debug, Clone)]
pub struct Core {
    phase: Arc<watch::Sender<Phase>>,
    pending: Arc<std::sync::Mutex<Option<Pending>>>,
}

impl Core {
    /// A core that will run in `env`, and the receiver of its events. Nothing is read, written
    /// or started until [`Core::start`].
    #[must_use]
    pub fn new(env: Environment) -> (Self, mpsc::UnboundedReceiver<Event>) {
        let (events, receiver) = mpsc::unbounded_channel();
        let core = Self {
            phase: Arc::new(watch::Sender::new(Phase::Waiting)),
            pending: Arc::new(std::sync::Mutex::new(Some(Pending { env, events }))),
        };
        (core, receiver)
    }

    /// Loads the account file, finishes the changes a crash cut short, and starts each
    /// account's task and the deletion worker.
    ///
    /// # Errors
    ///
    /// [`StartError::File`] when the account file is of a newer format or the state folder
    /// cannot be used; [`StartError::Started`] when called before. Calls waiting for the start
    /// then fail with `Failed`.
    pub async fn start(&self) -> Result<(), StartError> {
        let result = self.load().await;
        match &result {
            Ok(shared) => {
                self.phase.send_replace(Phase::Running(Arc::clone(shared)));
            }
            Err(StartError::Started) => {}
            Err(_) => {
                self.phase.send_replace(Phase::Failed);
            }
        }
        result.map(drop)
    }

    async fn load(&self) -> Result<Arc<Shared>, StartError> {
        let pending = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .ok_or(StartError::Started)?;
        let file = AccountFile::new(pending.env.state_folder.clone());
        let loading = file.clone();
        let (stored, cleaned) = tokio::task::spawn_blocking(move || loading.load())
            .await
            .map_err(|error| FileError::Io {
                what: "read",
                path: file.path(),
                source: std::io::Error::other(error.to_string()),
            })??;
        let ids: Vec<String> = stored.accounts.iter().map(|a| a.id.clone()).collect();
        info!(
            accounts = ids.len(),
            queued_deletions = stored.pending_key_deletions.len(),
            "the account file was read"
        );
        let watch = match pending.env.store.watch().await {
            Ok(watch) => Some(watch),
            Err(error) => {
                warn!(error = %my_drive_log::chain(&error), "cannot watch the password store; only looking at it now and then");
                None
            }
        };
        let shared = Arc::new(Shared::new(
            pending.env,
            file,
            stored,
            watch,
            pending.events,
        ));
        if cleaned.set_aside {
            // What could not be read is only in the copy now: start only with both written, or
            // the next start would meet it again.
            shared.persist().await?;
        } else if cleaned.changed {
            // A change cut short or an older format: the file is whole, and the next start does
            // the same with it should it not be written now (a full disk).
            shared.persist_or_log().await;
        }
        shared.spawn(remove_old_copies(Arc::clone(&shared)));
        shared.spawn(deletions::run(Arc::clone(&shared)));
        shared.spawn(databases::run(Arc::clone(&shared)));
        for id in &ids {
            account::start(&shared, id, None);
        }
        Ok(shared)
    }

    /// The running core, `None` before the start or after a failed one.
    fn running(&self) -> Option<Running> {
        match &*self.phase.borrow() {
            Phase::Running(shared) => Some(Running {
                shared: Arc::clone(shared),
            }),
            Phase::Waiting | Phase::Failed => None,
        }
    }

    /// The running core, once the start ended.
    async fn ready(&self) -> Result<Running, DaemonError> {
        let mut phase = self.phase.subscribe();
        let phase = phase
            .wait_for(|phase| !matches!(phase, Phase::Waiting))
            .await
            .map(|phase| phase.clone());
        match phase {
            Ok(Phase::Running(shared)) => Ok(Running { shared }),
            _ => Err(DaemonError::Failed(
                "the daemon could not start; its log says why".to_owned(),
            )),
        }
    }

    /// Forgets what bus connection `name` started: its sign-ins are cancelled (their tokens
    /// dropped) and its view forgotten. Its sign-outs go on, as the user asked for them.
    pub fn connection_closed(&self, name: &OwnedUniqueName) {
        if let Some(running) = self.running() {
            running.shared.with(|state| {
                state.views.remove(name);
                for op in state.sign_ins.values().filter(|op| op.caller == *name) {
                    op.cancel();
                }
            });
        }
    }

    /// Stops everything: running sign-ins and sign-outs are cancelled, the accounts' tasks
    /// stop, and the call waits up to five seconds for all of it to end. A core that has not
    /// started will not.
    pub async fn shutdown(&self) {
        let Some(running) = self.running() else {
            self.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            self.phase.send_replace(Phase::Failed);
            return;
        };
        let shared = running.shared;
        shared.stop.cancel();
        let trees: Vec<_> = shared.with(|state| {
            for op in state.sign_ins.values() {
                op.cancel();
            }
            for op in state.sign_outs.values() {
                op.cancel.cancel();
            }
            for live in &mut state.accounts {
                if let Some(runtime) = live.runtime.take() {
                    runtime.stop.cancel();
                }
            }
            let trees = state.accounts.iter();
            trees.map(|live| Arc::clone(&live.tree)).collect()
        });
        let started = std::time::Instant::now();
        shared.join(SHUTDOWN_LIMIT).await;
        // What is committed is safe without it: closing only tidies SQLite's log away.
        let close = async {
            for tree in trees {
                tree.close(tree::Closed::Stopping).await;
            }
        };
        let left = SHUTDOWN_LIMIT.saturating_sub(started.elapsed());
        if tokio::time::timeout(left, close).await.is_err() {
            warn!("the state databases were not closed in time; nothing of them is lost");
        }
    }
}

/// Removes the account files set aside too long ago, once a day: the daemon may run for months.
/// The start did it for today.
async fn remove_old_copies(shared: Arc<Shared>) {
    const DAY: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);
    loop {
        tokio::select! {
            () = tokio::time::sleep(DAY) => {}
            () = shared.stop.cancelled() => return,
        }
        shared.remove_old_copies().await;
    }
}

/// The core once it runs: what the calls work on.
struct Running {
    shared: Arc<Shared>,
}

pub(crate) fn unknown_account() -> DaemonError {
    DaemonError::UnknownAccount("no account has this id".to_owned())
}

fn unknown_sign_in() -> DaemonError {
    DaemonError::UnknownSignIn("no sign-in has this id".to_owned())
}

/// Parses a client id from the interface: `None` is the built-in one.
fn parse_client_id(text: Option<&str>) -> Result<ClientId, DaemonError> {
    match text {
        None => Ok(ClientId::builtin()),
        Some(text) => ClientId::parse(text)
            .map_err(|_| DaemonError::InvalidArgument("that isn't a client id".to_owned())),
    }
}

fn new_operation_id() -> Result<String, DaemonError> {
    ids::new_id().map_err(|error| DaemonError::Failed(format!("cannot make an id: {error}")))
}

impl Running {
    fn visible<T>(
        &self,
        account: &str,
        pick: impl FnOnce(&shared::Live) -> T,
    ) -> Result<T, DaemonError> {
        self.shared
            .with(|state| state.visible(account).map(pick))
            .ok_or_else(unknown_account)
    }

    fn accounts(&self) -> Vec<AccountSummary> {
        self.shared.with(|state| {
            state
                .accounts
                .iter()
                .filter(|live| live.visible())
                .map(shared::Live::summary)
                .collect()
        })
    }

    /// Wakes the account's task, unless [`shared::Live::may_check`] says it is too soon.
    fn check_now(&self, account: &str) -> Result<(), DaemonError> {
        let gap = self.shared.env.timing.check_now_gap;
        let now = std::time::Instant::now();
        self.shared.with(|state| {
            let live = state
                .live_mut(account)
                .filter(|live| live.visible())
                .ok_or_else(unknown_account)?;
            if live.may_check(now, gap) {
                live.wake(now, true);
            } else {
                debug!(account = %account, "CheckNow ignored: a check runs or just ran, or Microsoft asked to wait");
            }
            Ok(())
        })
    }

    async fn check_secret_store(&self) -> SecretStoreState {
        let (state, reason) = match self.shared.env.store.availability().await {
            Ok(Availability::Unlocked) => (SecretStoreAvailability::Available, None),
            Ok(Availability::Locked) => (SecretStoreAvailability::Locked, None),
            Ok(Availability::NoKeyring) => (SecretStoreAvailability::NoKeyring, None),
            Ok(Availability::NoDefaultKeyring) => (SecretStoreAvailability::NoDefaultKeyring, None),
            Err(error) => (
                SecretStoreAvailability::Missing,
                Some(missing_reason(&error)),
            ),
        };
        SecretStoreState { state, reason }
    }

    fn unlock_keyring(&self) {
        use std::sync::atomic::Ordering;
        if self.shared.unlocking.swap(true, Ordering::SeqCst) {
            debug!("UnlockKeyring ignored: an unlock runs");
            return;
        }
        let shared = Arc::clone(&self.shared);
        self.shared.spawn(async move {
            // Background work lets go of a prompt it left open, which would hold this one up.
            let work = shared.user_work();
            match shared.env.store.unlock(shared.stop.cancelled()).await {
                Ok(how) => {
                    info!(?how, "the keyring was unlocked on request");
                    shared.user_acted();
                }
                Err(error) => {
                    info!(error = %my_drive_log::chain(&error), "the keyring was not unlocked");
                }
            }
            drop(work);
            shared.unlocking.store(false, Ordering::SeqCst);
            // The accounts waiting for the keyring see the unlock themselves; one that was not
            // waiting (the store missing a moment ago) looks again now.
            shared.with(|state| {
                for live in &state.accounts {
                    if let (Some(runtime), Some(_)) = (&live.runtime, live.block) {
                        runtime.wake.notify_one();
                    }
                }
            });
        });
    }

    /// Starts a sign-in of `kind` for `caller`.
    fn begin(
        &self,
        caller: OwnedUniqueName,
        kind: signin::Kind,
        account: Option<String>,
    ) -> Result<String, DaemonError> {
        let id = new_operation_id()?;
        let cancel = Cancel::new();
        self.shared.with(|state| {
            if state.sign_ins.len() >= MAX_SIGN_INS {
                return Err(DaemonError::TooManySignIns(format!(
                    "{MAX_SIGN_INS} sign-ins run already; finish or cancel one first"
                )));
            }
            let adding = state
                .sign_ins
                .values()
                .filter(|op| op.account.is_none())
                .count();
            if account.is_none() && state.accounts.len() + adding >= file::MAX_ACCOUNTS {
                return Err(DaemonError::TooManyAccounts(format!(
                    "my-drive keeps at most {} accounts; remove one first",
                    file::MAX_ACCOUNTS
                )));
            }
            // An addition cut short queues its sign-in for deletion, and there must be room.
            if account.is_none() && state.pending_deletions.len() >= file::MAX_QUEUED {
                return Err(DaemonError::Failed(
                    "the password store has not let my-drive delete thousands of sign-ins of \
                     removed accounts; no account can be added until it does"
                        .to_owned(),
                ));
            }
            if let Some(account) = &account {
                let live = state.visible(account).ok_or_else(unknown_account)?;
                if live.signing_out {
                    return Err(DaemonError::Busy(
                        "the account is being signed out".to_owned(),
                    ));
                }
                if state
                    .sign_ins
                    .values()
                    .any(|op| op.account.as_deref() == Some(account.as_str()))
                {
                    return Err(DaemonError::Busy(
                        "the account is signing in already".to_owned(),
                    ));
                }
            }
            state.sign_ins.insert(
                id.clone(),
                SignInOp {
                    caller: caller.clone(),
                    account,
                    cancel: cancel.clone(),
                    provider_cancel: None,
                    address: None,
                },
            );
            Ok(())
        })?;
        debug!(sign_in = %id, "a sign-in starts");
        self.shared.spawn(signin::run(
            Arc::clone(&self.shared),
            signin::Attempt {
                id: id.clone(),
                caller,
                cancel,
            },
            kind,
        ));
        Ok(id)
    }

    fn begin_sign_in(
        &self,
        caller: OwnedUniqueName,
        provider: &str,
        client_id: Option<&str>,
    ) -> Result<String, DaemonError> {
        if provider != PROVIDER_ONEDRIVE {
            return Err(DaemonError::InvalidArgument("unknown provider".to_owned()));
        }
        let client_id = parse_client_id(client_id)?;
        self.begin(caller, signin::Kind::New { client_id }, None)
    }

    /// Starts signing `account` in again with `client_id` (`None`: the one it has).
    fn begin_again(
        &self,
        caller: OwnedUniqueName,
        account: String,
        client_id: Option<ClientId>,
    ) -> Result<String, DaemonError> {
        let (identity, current) = self.visible(&account, |live| {
            (live.record.identity.clone(), live.record.client_id)
        })?;
        let kind = signin::Kind::Again {
            account: account.clone(),
            identity: Box::new(identity),
            client_id: client_id.unwrap_or(current),
        };
        self.begin(caller, kind, Some(account))
    }

    fn cancel_sign_in(&self, caller: &OwnedUniqueName, id: &str) -> Result<(), DaemonError> {
        self.shared.with(|state| {
            let op = state
                .sign_ins
                .get(id)
                .filter(|op| op.caller == *caller)
                .ok_or_else(unknown_sign_in)?;
            op.cancel();
            Ok(())
        })
    }

    fn sign_in_address(&self, caller: &OwnedUniqueName, id: &str) -> Result<String, DaemonError> {
        self.shared.with(|state| {
            let op = state
                .sign_ins
                .get(id)
                .filter(|op| op.caller == *caller)
                .ok_or_else(unknown_sign_in)?;
            op.address
                .clone()
                .ok_or_else(|| DaemonError::Busy("the sign-in page is not ready yet".to_owned()))
        })
    }

    async fn rename_account(
        &self,
        account: &str,
        name: String,
    ) -> Result<RenameResult, DaemonError> {
        let _turn = self.shared.renames.lock().await;
        let previous = self
            .shared
            .update(account, |live| {
                live.visible()
                    .then(|| std::mem::replace(&mut live.record.name, name.clone()))
            })
            .flatten()
            .ok_or_else(unknown_account)?;
        if previous == name {
            return Ok(RenameResult::Ok);
        }
        if let Err(error) = self.shared.persist().await {
            // Only this rename is undone: a later one that came in meanwhile stays.
            self.shared.update(account, |live| {
                if live.record.name == name {
                    live.record.name = previous;
                }
            });
            return Err(DaemonError::Failed(format!(
                "cannot write the account file: {}",
                my_drive_log::chain(&error)
            )));
        }
        Ok(RenameResult::Ok)
    }

    fn sign_out(
        &self,
        caller: OwnedUniqueName,
        account: String,
        when_store_unreachable: WhenStoreUnreachable,
    ) -> Result<String, DaemonError> {
        let id = new_operation_id()?;
        let cancel = Cancel::new();
        self.shared.with(|state| {
            let live = state
                .accounts
                .iter_mut()
                .find(|live| live.record.id == account && live.visible())
                .ok_or_else(unknown_account)?;
            if live.signing_out {
                return Err(DaemonError::Busy(
                    "the account is being signed out already".to_owned(),
                ));
            }
            live.signing_out = true;
            // "Signing out ... stops any sign-in running for it" (DESIGN §9.4).
            for op in state
                .sign_ins
                .values()
                .filter(|op| op.account.as_deref() == Some(account.as_str()))
            {
                op.cancel();
            }
            state.sign_outs.insert(
                id.clone(),
                SignOutOp {
                    caller: caller.clone(),
                    cancel: cancel.clone(),
                },
            );
            Ok(())
        })?;
        debug!(sign_out = %id, account = %account, "a sign-out starts");
        self.shared.spawn(signout::run(
            Arc::clone(&self.shared),
            signout::Attempt {
                id: id.clone(),
                caller,
                cancel,
            },
            account,
            when_store_unreachable,
        ));
        Ok(id)
    }

    fn cancel_sign_out(&self, caller: &OwnedUniqueName, id: &str) -> Result<(), DaemonError> {
        self.shared.with(|state| {
            let op = state
                .sign_outs
                .get(id)
                .filter(|op| op.caller == *caller)
                .ok_or_else(|| DaemonError::UnknownSignOut("no sign-out has this id".to_owned()))?;
            op.cancel.cancel();
            Ok(())
        })
    }

    fn report_view(
        &self,
        caller: OwnedUniqueName,
        account: Option<String>,
        page: Page,
        focused: bool,
    ) -> Result<(), DaemonError> {
        let timing = self.shared.env.timing;
        self.shared.with(|state| {
            if let Some(account) = &account
                && state.visible(account).is_none()
            {
                return Err(unknown_account());
            }
            let shown = |view: Option<&View>| {
                view.filter(|view| view.page == Page::Account)
                    .and_then(|view| view.account.clone())
            };
            let view = View {
                account,
                page,
                focused,
            };
            let now_shown = shown(Some(&view));
            let previous = state.views.insert(caller, view);
            // The storage is refreshed when the window starts showing the account and its
            // figure is older than five minutes (DESIGN §5.5).
            if let Some(account) = now_shown
                && shown(previous.as_ref()).as_deref() != Some(account.as_str())
                && let Some(live) = state.live_mut(&account)
            {
                let stale_seconds = i64::try_from(timing.stale.as_secs()).unwrap_or(i64::MAX);
                let old = live.record.storage.as_ref().is_none_or(|storage| {
                    unix_now().saturating_sub(storage.checked_at) >= stale_seconds
                });
                let now = std::time::Instant::now();
                // The same gate as `CheckNow`: showing the account again and again, or a
                // figure that stays old because every check fails, asks no more often.
                if old && live.block.is_none() && live.may_check(now, timing.check_now_gap) {
                    live.wake(now, false);
                }
            }
            Ok(())
        })
    }
}

impl Backend for Core {
    fn list_accounts(&self) -> BoxFuture<'_, Result<Vec<AccountSummary>, DaemonError>> {
        Box::pin(async move { Ok(self.ready().await?.accounts()) })
    }

    fn caller_left(&self, caller: &OwnedUniqueName) {
        self.connection_closed(caller);
    }

    fn account_status(&self, account: String) -> BoxFuture<'_, Result<AccountStatus, DaemonError>> {
        Box::pin(async move { self.ready().await?.visible(&account, shared::Live::status) })
    }

    fn account_storage(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountStorage, DaemonError>> {
        Box::pin(async move { self.ready().await?.visible(&account, shared::Live::storage) })
    }

    fn account_details(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountDetails, DaemonError>> {
        Box::pin(async move { self.ready().await?.visible(&account, shared::Live::details) })
    }

    fn account_problem(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<AccountProblem, DaemonError>> {
        Box::pin(async move { self.ready().await?.visible(&account, shared::Live::problem) })
    }

    fn check_now(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        Box::pin(async move { self.ready().await?.check_now(&account) })
    }

    fn check_secret_store(&self) -> BoxFuture<'_, SecretStoreState> {
        Box::pin(async move {
            match self.ready().await {
                Ok(running) => running.check_secret_store().await,
                Err(_) => SecretStoreState {
                    state: SecretStoreAvailability::Missing,
                    reason: Some(my_drive_ipc::types::StatusReason::NotAnswering),
                },
            }
        })
    }

    fn unlock_keyring(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if let Ok(running) = self.ready().await {
                running.unlock_keyring();
            }
        })
    }

    fn begin_sign_in(
        &self,
        caller: OwnedUniqueName,
        provider: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        Box::pin(async move {
            self.ready()
                .await?
                .begin_sign_in(caller, &provider, client_id.as_deref())
        })
    }

    fn cancel_sign_in(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        Box::pin(async move { self.ready().await?.cancel_sign_in(&caller, &id) })
    }

    fn sign_in_address(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        Box::pin(async move { self.ready().await?.sign_in_address(&caller, &id) })
    }

    fn reauthenticate_account(
        &self,
        caller: OwnedUniqueName,
        account: String,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        Box::pin(async move { self.ready().await?.begin_again(caller, account, None) })
    }

    fn set_client_id(
        &self,
        caller: OwnedUniqueName,
        account: String,
        client_id: Option<String>,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        Box::pin(async move {
            let running = self.ready().await?;
            let client_id = parse_client_id(client_id.as_deref())?;
            running.begin_again(caller, account, Some(client_id))
        })
    }

    fn rename_account(
        &self,
        account: String,
        name: String,
    ) -> BoxFuture<'_, Result<RenameResult, DaemonError>> {
        Box::pin(async move { self.ready().await?.rename_account(&account, name).await })
    }

    fn sign_out(
        &self,
        caller: OwnedUniqueName,
        account: String,
        when_store_unreachable: WhenStoreUnreachable,
    ) -> BoxFuture<'_, Result<String, DaemonError>> {
        Box::pin(async move {
            self.ready()
                .await?
                .sign_out(caller, account, when_store_unreachable)
        })
    }

    fn cancel_sign_out(
        &self,
        caller: OwnedUniqueName,
        id: String,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        Box::pin(async move { self.ready().await?.cancel_sign_out(&caller, &id) })
    }

    fn report_view(
        &self,
        caller: OwnedUniqueName,
        account: Option<String>,
        page: Page,
        focused: bool,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        Box::pin(async move {
            self.ready()
                .await?
                .report_view(caller, account, page, focused)
        })
    }

    fn folder_tree_status(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<FolderTreeStatus, DaemonError>> {
        Box::pin(async move { self.ready().await?.folder_tree_status(&account) })
    }

    fn folder_tree_summary(
        &self,
        account: String,
    ) -> BoxFuture<'_, Result<FolderTreeSummary, DaemonError>> {
        Box::pin(async move { self.ready().await?.folder_tree_summary(&account).await })
    }

    fn list_remote_folders(
        &self,
        account: String,
        folder: Option<String>,
        after: Option<(String, String)>,
        limit: u32,
    ) -> BoxFuture<'_, Result<RemoteFolderPage, DaemonError>> {
        Box::pin(async move {
            let running = self.ready().await?;
            running
                .list_remote_folders(&account, folder.as_deref(), after, limit)
                .await
        })
    }

    fn find_remote_folder(
        &self,
        account: String,
        path: Vec<String>,
    ) -> BoxFuture<'_, Result<FoundFolder, DaemonError>> {
        Box::pin(async move { self.ready().await?.find_remote_folder(&account, path).await })
    }

    fn list_unusable_items(
        &self,
        account: String,
        after: Option<String>,
        limit: u32,
    ) -> BoxFuture<'_, Result<UnusableItemPage, DaemonError>> {
        Box::pin(async move {
            let running = self.ready().await?;
            running
                .list_unusable_items(&account, after.as_deref(), limit)
                .await
        })
    }

    fn selection(&self, account: String) -> BoxFuture<'_, Result<Selection, DaemonError>> {
        Box::pin(async move { self.ready().await?.selection(&account).await })
    }

    fn set_selection(
        &self,
        account: String,
        excluded: Vec<String>,
    ) -> BoxFuture<'_, Result<(), DaemonError>> {
        Box::pin(async move { self.ready().await?.set_selection(&account, &excluded).await })
    }

    fn dismiss_tree_notice(&self, account: String) -> BoxFuture<'_, Result<(), DaemonError>> {
        Box::pin(async move { self.ready().await?.dismiss_tree_notice(&account).await })
    }
}
