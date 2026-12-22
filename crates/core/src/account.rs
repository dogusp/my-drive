//! An account's own task: it loads the account's sign-in from the password store, checks the
//! account and reads its storage (DESIGN §5.5: at start, every 30 minutes, on request), and
//! stores the refresh tokens Microsoft rotates.
//!
//! # The identity comes first
//!
//! Every check renews the access token when it is due, then reads the account's identity from
//! Microsoft Graph and compares it with the stored one before the token is used for anything
//! else (ARCHITECTURE §5, §8): another account's sign-in signs the account out
//! (`account_mismatch`, kept in the account file) and nothing of it is used; the same person
//! with another drive is taken without asking, since an account without a folder has nothing to
//! confuse (DESIGN §5.2). The session itself refuses a refresh whose ID token names another
//! account (`AccountMismatch`). A refresh token Microsoft rotates to is held in memory until the
//! session's identity check passed, and dropped when it does not: a personal account's ID token
//! cannot name the account, so before the check nothing proves the token is the account's.
//!
//! # Answers that stop the session
//!
//! An answer of Microsoft's that asking again cannot change signs the account out with its
//! reason, kept in the account file, and the session is dropped: the sign-in ended
//! (`sign_in_again`), another account, the organisation requires approval or a policy blocks
//! it, a permission is no longer granted, and any other refresh error Microsoft sends as a
//! client error (`invalid_client`, `unauthorized_client`). It is the session's own rule (see
//! `my_drive_onedrive::Session`), applied here to what each stage returned. Offline, throttled
//! and server errors are waited out, doubling the wait each time.
//!
//! # Background work never prompts
//!
//! The task waits for a locked keyring instead of unlocking it, and the writer of rotated
//! sign-ins stores without a prompt: when the store asks to show one, the account reads as
//! "keyring locked" until the user deals with the store themselves (`crate::waiting`). A prompt
//! the writer then shows is let go of when the user starts something of their own with the store,
//! which would wait behind it, and shown again after it.
//!
//! # A stopped task writes nothing
//!
//! The task is stopped by whoever is about to change the account (a sign-in again, a sign-out),
//! under the state lock. Every change the task makes to the account goes through
//! [`Task::update`], which looks under the same lock whether it was stopped, so what an old
//! session found is never written over what stopped it.
//!
//! # A change of client id cut short
//!
//! A change of client id writes the new id, with the old one among `other_client_ids`, before
//! the new sign-in is stored, and removes the others after. If the daemon stopped in between,
//! or the store was cut short, the stored sign-in may be for either; when several changes were
//! cut short one after another, for any of them. The task tries the current id, and when
//! Microsoft's answer stops the session (but for another account's sign-in), each of the others,
//! and keeps the one that works. When none does, the account is signed out with the answer the
//! first one got, and keeps that one.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use my_drive_ipc::types::StorageError;
use my_drive_log::chain;
use my_drive_onedrive::{
    AccountIdentity, ClientId, Error as ProviderError, Graph, IdentityParts, Quota, RefreshToken,
    Session,
};
use my_drive_secrets::{
    AccountKey, Availability, Error as StoreError, ExposeSecret as _, ItemLabel, SecretString,
};
use tokio::sync::watch;
use tracing::{debug, info, warn};

use crate::{
    cancel::{Cancel, either},
    details::Known,
    errors::{self, missing_reason},
    feed,
    file::{AccountRecord, SignedOut, SignedOutRecord, StoredStorage},
    saving,
    shared::{Live, Runtime, Shared},
    status::StoreBlock,
    waiting::{Before, StoreWait, after_error, backoff},
};

/// The newest refresh token Microsoft rotated to, waiting to be stored.
pub(crate) type Rotated = watch::Receiver<Option<Arc<SecretString>>>;

/// A session's rotation callback and the receiver of what it hands over.
pub(crate) fn rotation_channel() -> (impl Fn(&RefreshToken) + Send + Sync + 'static, Rotated) {
    let (sender, receiver) = watch::channel(None);
    let callback = move |token: &RefreshToken| {
        sender.send_replace(Some(Arc::new(SecretString::from(
            token.expose_secret().to_owned(),
        ))));
    };
    (callback, receiver)
}

/// A session that was just made, by a sign-in or from the stored one.
pub(crate) struct SignedIn {
    pub(crate) session: Session,
    pub(crate) rotated: Rotated,
    /// The refresh token it was made with.
    pub(crate) refresh: SecretString,
}

/// A session the task uses, with the writer storing what it rotates.
struct Held {
    session: Session,
    /// The refresh token it was made with, and the newest one it rotated to: what no error may
    /// show.
    refresh: SecretString,
    rotated: Rotated,
    /// Set once the session's identity check passed; the writer stores nothing before.
    verified: watch::Sender<bool>,
    /// Stops the writer; what it holds is dropped.
    writer: Cancel,
}

impl Held {
    /// The refresh tokens an error of this session might show.
    fn known(&self) -> Known {
        let mut known = Known::default();
        known.add(self.refresh.expose_secret());
        if let Some(newest) = self.rotated.borrow().as_ref() {
            known.add(newest.expose_secret());
        }
        known
    }
}

impl Drop for Held {
    /// A session given up takes its unstored rotations with it: they are either another
    /// account's, or of a session that is being replaced by one that stores its own.
    fn drop(&mut self) {
        self.writer.cancel();
    }
}

/// Starts the writer of the session's rotations; `verified` when its identity was checked
/// already (a sign-in that just compared it).
fn hold(
    shared: &Arc<Shared>,
    id: &str,
    signed_in: SignedIn,
    verified: bool,
    task: &Cancel,
) -> Held {
    let (sender, receiver) = watch::channel(verified);
    let writer = Cancel::new();
    shared.spawn(write_rotations(
        Arc::clone(shared),
        id.to_owned(),
        signed_in.rotated.clone(),
        receiver,
        [writer.clone(), task.clone()],
    ));
    Held {
        session: signed_in.session,
        refresh: signed_in.refresh,
        rotated: signed_in.rotated,
        verified: sender,
        writer,
    }
}

/// Starts account `id`'s task, with a session when a sign-in just made one (its identity
/// checked); stops a task it had. Nothing starts for an account being added or signed out:
/// checked under the state lock, so a sign-out that begins at the same time either sees the new
/// task (and stops it) or prevents it.
pub(crate) fn start(shared: &Arc<Shared>, id: &str, signed_in: Option<SignedIn>) {
    let runtime = Runtime::new();
    let started = shared.update(id, |live| {
        live.startable().then(|| {
            end_task(live);
            live.runtime = Some(runtime.clone());
            Arc::clone(&live.tree)
        })
    });
    let Some(tree) = started.flatten() else {
        debug!(account = %id, "an account's task is not started: it is being added, signed out or removed");
        return;
    };
    shared.spawn(feed::run(
        Arc::clone(shared),
        id.to_owned(),
        runtime.clone(),
        tree,
    ));
    let held = signed_in.map(|signed_in| hold(shared, id, signed_in, true, &runtime.stop));
    shared.spawn(run(Arc::clone(shared), id.to_owned(), runtime, held));
}

/// Stops account `id`'s task and its writer of rotated sign-ins; a rotation not stored yet is
/// dropped (the account is being signed out, or signed in again).
pub(crate) fn stop(shared: &Shared, id: &str) {
    shared.update(id, end_task);
}

/// Stops the task `live` has, and with it a check it is in the middle of. Under the state lock,
/// where the task marks a check as running only when it was not stopped: no mark outlives it.
fn end_task(live: &mut Live) {
    if let Some(runtime) = live.runtime.take() {
        runtime.stop.cancel();
    }
    live.checking = false;
}

/// Waits for `delay` (forever with `None`), a wake-up or the stop; `false` when stopped.
async fn wait(runtime: &Runtime, shared: &Shared, delay: Option<Duration>) -> bool {
    let sleep = async {
        match delay {
            Some(delay) => tokio::time::sleep(delay).await,
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        () = sleep => true,
        () = runtime.wake.notified() => true,
        () = either(&runtime.stop, &shared.stop) => false,
    }
}

/// How loading the sign-in went.
enum Loaded {
    Session(SignedIn),
    /// The password store did not give it: its state (`None`: it answered, and holds no sign-in
    /// for the account), and the text behind **Show details**.
    Refused(Option<StoreBlock>, String),
    /// The client could not be made (a failure on this computer).
    Failed(ProviderError),
}

/// What the task does next.
enum Next {
    /// Look again at once (a session was loaded, or the client id swapped).
    Again,
    /// Wait for this long, for a wake-up or the stop; `None`: no time limit.
    Wait(Option<Duration>),
    /// Wait until the password store may give the sign-in, at most this long; with where it
    /// stood before it was asked.
    WaitForStore(Before, StoreWait, Duration),
    /// The task ends.
    Stop,
}

/// An account's task.
struct Task {
    shared: Arc<Shared>,
    id: String,
    runtime: Runtime,
    /// The account's session, once loaded.
    held: Option<Held>,
    /// Failures in a row, for the waits after them.
    failures: u32,
    /// How many of the other client ids were tried after the current one's sign-in was
    /// refused.
    tried_others: usize,
    /// The client id tried first, and why its sign-in was refused.
    first_refusal: Option<(ClientId, SignedOutRecord)>,
}

async fn run(shared: Arc<Shared>, id: String, runtime: Runtime, held: Option<Held>) {
    Task {
        shared,
        id,
        runtime,
        held,
        failures: 0,
        tried_others: 0,
        first_refusal: None,
    }
    .run()
    .await;
}

impl Task {
    async fn run(mut self) {
        loop {
            if self.runtime.stop.is_cancelled() || self.shared.stop.is_cancelled() {
                return;
            }
            let Some(record) = self
                .shared
                .with(|state| state.live(&self.id).map(|live| live.record.clone()))
            else {
                return;
            };
            let next = if record.signed_out.is_some() {
                self.held = None;
                self.take_back();
                Next::Wait(None)
            } else if self.held.is_some() {
                self.check(&record).await
            } else {
                self.load(&record).await
            };
            let go_on = match next {
                Next::Again => true,
                Next::Wait(delay) => wait(&self.runtime, &self.shared, delay).await,
                Next::WaitForStore(mut before, what, delay) => tokio::select! {
                    () = before.wait(&self.shared, what, delay, std::future::pending()) => true,
                    () = self.runtime.wake.notified() => true,
                    () = either(&self.runtime.stop, &self.shared.stop) => false,
                },
                Next::Stop => false,
            };
            if !go_on {
                return;
            }
        }
    }

    /// Changes the account with `f`, unless the task was stopped or the account is gone: `None`
    /// then, and nothing was changed.
    fn update<T>(&self, f: impl FnOnce(&mut Live) -> T) -> Option<T> {
        self.shared
            .update(&self.id, |live| {
                // Whoever stops the task does it under this lock: see `end_task`.
                (!self.runtime.stop.is_cancelled()).then(|| f(live))
            })
            .flatten()
    }

    /// Lets the change feed use the session, whose identity check passed.
    fn hand_over(&self, session: &Session) {
        let given = self.runtime.session.send_if_modified(|given| {
            let new = given.is_none();
            if new {
                *given = Some(session.clone());
            }
            new
        });
        if given {
            // Until now what was wrong with the check was what the tree showed.
            self.shared
                .emit(my_drive_ipc::Event::FolderTreeChanged(self.id.clone()));
        }
    }

    /// Takes the session back from the change feed: it is given up.
    fn take_back(&self) {
        self.runtime
            .session
            .send_if_modified(|given| given.take().is_some());
    }

    /// The wait after one more failure.
    fn next_backoff(&mut self) -> Duration {
        let delay = backoff(&self.shared, self.failures);
        self.failures = self.failures.saturating_add(1);
        delay
    }

    /// Loads the sign-in from the password store.
    async fn load(&mut self, record: &AccountRecord) -> Next {
        let before = self.shared.before();
        let loaded = tokio::select! {
            loaded = load(&self.shared, record) => loaded,
            () = either(&self.runtime.stop, &self.shared.stop) => return Next::Stop,
        };
        match loaded {
            Loaded::Session(signed_in) => {
                self.held = Some(hold(
                    &self.shared,
                    &self.id,
                    signed_in,
                    false,
                    &self.runtime.stop,
                ));
                Next::Again
            }
            Loaded::Refused(None, details) => {
                let known = self.update(|live| {
                    let known = live.token_missing;
                    live.store_refused(None, details);
                    known
                });
                let Some(known) = known else {
                    return Next::Stop;
                };
                if !known {
                    info!(account = %self.id, "the password store holds no sign-in for an account; it shows as signed out");
                }
                // It may come back with its keyring (opened, or made the default again): any
                // change of the store looks again, as does Try again, and a look now and then
                // for a store that announces nothing.
                Next::WaitForStore(before, StoreWait::Change, self.shared.env.timing.retry_max)
            }
            Loaded::Refused(Some(block), details) => {
                if self
                    .update(|live| live.store_refused(Some(block), details))
                    .is_none()
                {
                    return Next::Stop;
                }
                let what = if block == StoreBlock::Locked {
                    StoreWait::Unlocked
                } else {
                    StoreWait::Change
                };
                Next::WaitForStore(before, what, self.next_backoff())
            }
            Loaded::Failed(error) => {
                warn!(account = %self.id, error = %chain(&error), "cannot set up the sign-in of an account");
                let shown = self.update(|live| live.last_error = Some(StorageError::Provider));
                if shown.is_none() {
                    return Next::Stop;
                }
                Next::Wait(Some(self.next_backoff()))
            }
        }
    }

    /// Renews the token when due, checks the account's identity, then reads its storage.
    async fn check(&mut self, record: &AccountRecord) -> Next {
        let Some(held) = &self.held else {
            return Next::Again;
        };
        let session = held.session.clone();
        let verified = held.verified.clone();
        let mut access = Known::default();
        let begun = self.update(|live| {
            live.store_answered();
            live.checking = true;
        });
        if begun.is_none() {
            return Next::Stop;
        }
        let outcome = tokio::select! {
            outcome = check(&session, &record.identity, &verified, &mut access) => outcome,
            () = either(&self.runtime.stop, &self.shared.stop) => return Next::Stop,
        };
        // The identity first, whatever became of the quota: the feed reads its drive.
        let quota = match outcome {
            Ok((None, quota)) => quota,
            Ok((Some(identity), quota)) => {
                if !self.take_identity(record, identity).await {
                    return Next::Stop;
                }
                quota
            }
            Err(error) => Err(error),
        };
        let error = match quota {
            Ok(quota) => {
                let now = crate::unix_now();
                let written = self.update(|live| {
                    live.record.storage = Some(StoredStorage::new(&quota, now));
                    live.record.other_client_ids.clear();
                    live.last_error = None;
                    live.retry_at = None;
                    ended(live);
                });
                if written.is_none() {
                    return Next::Stop;
                }
                self.hand_over(&session);
                self.shared.persist_or_log().await;
                self.failures = 0;
                self.tried_others = 0;
                self.first_refusal = None;
                return Next::Wait(Some(self.shared.env.timing.refresh));
            }
            Err(error) => error,
        };
        // A personal account has no organisation to approve anything.
        let error = error.with_known_account(&record.identity);
        let Some(reason) = stops(&error, session.is_stopped().await) else {
            if *verified.borrow() {
                self.hand_over(&session);
            }
            return self.wait_out(&error, ended);
        };
        // Taken now, so it knows what the session rotated to in this check.
        let mut known = access;
        self.take_back();
        if let Some(held) = self.held.take() {
            known.extend(held.known());
        }
        let refusal = SignedOutRecord::new(reason, &errors::signed_out(&error, &known));
        self.refused(record, &error, refusal).await
    }

    /// Stores the identity Microsoft gives the account now; `false` when the task was stopped.
    async fn take_identity(&self, record: &AccountRecord, identity: AccountIdentity) -> bool {
        if !identity.same_account(&record.identity) {
            info!(account = %self.id, "the account's OneDrive was replaced; an account without a folder takes the new one");
        }
        let Some(moved) = self.update(|live| live.set_identity(identity)) else {
            return false;
        };
        if moved {
            self.runtime.feed_wake.notify_one();
            self.shared
                .emit(my_drive_ipc::Event::FolderTreeChanged(self.id.clone()));
        }
        self.shared.persist_or_log().await;
        true
    }

    /// Microsoft's answer `error` stopped the session, for the reason in `refusal`: another client
    /// id is tried when the sign-in may be for one, otherwise the account is signed out.
    async fn refused(
        &mut self,
        record: &AccountRecord,
        error: &ProviderError,
        refusal: SignedOutRecord,
    ) -> Next {
        let id = self.id.clone();
        let reason = refusal.reason;
        if reason != SignedOut::AccountMismatch && self.tried_others < record.other_client_ids.len()
        {
            info!(account = %id, code = error.code(), "the sign-in did not work with this client id; trying another it may be for");
            self.tried_others += 1;
            self.first_refusal
                .get_or_insert((record.client_id, refusal));
            let swapped = self.update(|live| {
                let record = &mut live.record;
                if !record.other_client_ids.is_empty() {
                    let next = record.other_client_ids.remove(0);
                    let refused = std::mem::replace(&mut record.client_id, next);
                    record.other_client_ids.push(refused);
                }
                live.checking = false;
            });
            if swapped.is_none() {
                return Next::Stop;
            }
            self.shared.persist_or_log().await;
            return Next::Again;
        }
        let (client_id, refusal) = match self.first_refusal.take() {
            // None of the ids worked: the first one's answer is the account's.
            Some(first) if reason != SignedOut::AccountMismatch => first,
            _ => (record.client_id, refusal),
        };
        self.tried_others = 0;
        let written = self.update(|live| {
            live.record.client_id = client_id;
            live.record.signed_out = Some(refusal);
            live.record.other_client_ids.clear();
            live.last_error = None;
            live.retry_at = None;
            ended(live);
        });
        if written.is_none() {
            return Next::Stop;
        }
        info!(account = %id, code = error.code(), ?reason, "the account is signed out; its sign-in is not used again");
        self.shared.persist_or_log().await;
        Next::Again
    }

    /// An error that asking again may change: shown, and waited out.
    fn wait_out(
        &mut self,
        error: &ProviderError,
        ended: impl FnOnce(&mut crate::shared::Live),
    ) -> Next {
        let (last_error, delay, throttled) = match error {
            ProviderError::Offline { .. } => (StorageError::Offline, self.next_backoff(), false),
            // Never sooner than the doubling wait: the client already waited out the short
            // times Microsoft asked for, a few times, before it gave up.
            ProviderError::Throttled { retry_after } => (
                StorageError::Throttled,
                retry_after
                    .unwrap_or(self.shared.env.timing.throttled)
                    .max(self.next_backoff()),
                true,
            ),
            _ => (StorageError::Provider, self.next_backoff(), false),
        };
        debug!(account = %self.id, error = %chain(error), "the account's check failed");
        let shown = self.update(|live| {
            live.last_error = Some(last_error);
            // Nothing asks Microsoft before the time it gave, `CheckNow` included.
            live.retry_at = throttled.then(|| Instant::now() + delay);
            ended(live);
        });
        if shown.is_none() {
            return Next::Stop;
        }
        Next::Wait(Some(delay))
    }
}

/// Records that a check ended now.
fn ended(live: &mut Live) {
    live.checking = false;
    live.last_check = Some(Instant::now());
}

/// Why the account is signed out after `error`, or `None` when asking again may change it.
/// `stopped` is the session's own word on whether Microsoft's answer ended it
/// ([`Session::is_stopped`]): of the errors without a reason of their own only the session
/// knows, as the same error on one of Graph's calls (a 403) says nothing of the sign-in.
fn stops(error: &ProviderError, stopped: bool) -> Option<SignedOut> {
    match error {
        ProviderError::SignInAgain { .. } => Some(SignedOut::Ended),
        ProviderError::AccountMismatch | ProviderError::DifferentAccount { .. } => {
            Some(SignedOut::AccountMismatch)
        }
        ProviderError::AdminConsentRequired { .. } => Some(SignedOut::AdminConsentRequired),
        ProviderError::BlockedByPolicy { .. } => Some(SignedOut::BlockedByPolicy),
        ProviderError::PermissionsNotGranted { .. } => Some(SignedOut::PermissionsNotGranted),
        _ => stopped.then_some(SignedOut::ClientRefused),
    }
}

/// Renews the access token when due, reads the identity, compares it, then reads the storage.
/// Adds the access token it uses to `known`, and marks the session `verified` once the identity
/// matched. Returns the storage, or why it could not be read, and the identity when Microsoft gives it differently from the stored one (the same account with a changed e-mail address or
/// name, or the same person with a new drive).
async fn check(
    session: &Session,
    stored: &AccountIdentity,
    verified: &watch::Sender<bool>,
    known: &mut Known,
) -> Result<(Option<AccountIdentity>, Result<Quota, ProviderError>), ProviderError> {
    known.add(session.access_token().await?.expose_secret());
    let graph = Graph::new(session.clone());
    let identity = graph.account_identity().await?;
    match stored.ensure_same_account(&identity) {
        Ok(()) | Err(ProviderError::DriveReplaced { .. }) => {}
        Err(other) => return Err(other),
    }
    verified.send_replace(true);
    let quota = graph.quota().await;
    let changed = IdentityParts::from(identity.clone()) != IdentityParts::from(stored.clone());
    Ok((changed.then_some(identity), quota))
}

/// Loads the account's sign-in and builds its session.
async fn load(shared: &Arc<Shared>, record: &AccountRecord) -> Loaded {
    let refused = |block, error: Option<&StoreError>| {
        Loaded::Refused(block, errors::store_state(block, error))
    };
    let Ok(key) = AccountKey::new(record.id.as_str()) else {
        // An account id is always 32 hexadecimal digits, which is a valid key.
        return refused(None, None);
    };
    let store = &shared.env.store;
    let mut token = store.read(&key).await;
    if matches!(token, Ok(None) | Err(StoreError::NoKeyring)) {
        // Nothing found: the store may only be showing no keyring, or not the default one.
        match store.availability().await {
            // It may have opened its keyring since the search: only a search made after it said
            // so proves that nothing is there.
            Ok(Availability::Unlocked) => token = store.read(&key).await,
            Ok(Availability::Locked | Availability::NoKeyring) => {
                return refused(Some(StoreBlock::Locked), None);
            }
            Ok(Availability::NoDefaultKeyring) => {
                return refused(Some(StoreBlock::NoDefaultKeyring), None);
            }
            Err(error) => {
                let block = StoreBlock::Missing(missing_reason(&error));
                return refused(Some(block), Some(&error));
            }
        }
    }
    let token = match token {
        Ok(Some(token)) => token,
        Ok(None) => return refused(None, None),
        // Closed again already: as good as locked, and the next change looks again.
        Err(StoreError::Locked | StoreError::NoKeyring) => {
            return refused(Some(StoreBlock::Locked), None);
        }
        Err(error) => {
            debug!(account = %record.id, error = %chain(&error), "cannot read an account's sign-in");
            let block = StoreBlock::Missing(missing_reason(&error));
            return refused(Some(block), Some(&error));
        }
    };
    let oauth = match shared.env.microsoft.client(record.client_id) {
        Ok(oauth) => oauth,
        Err(error) => return Loaded::Failed(error),
    };
    let (callback, rotated) = rotation_channel();
    let refresh = RefreshToken::new(token.expose_secret().to_owned());
    match Session::from_refresh_token(
        oauth,
        &record.client_id,
        refresh,
        &record.identity,
        callback,
    ) {
        Ok(session) => Loaded::Session(SignedIn {
            session,
            rotated,
            refresh: token,
        }),
        Err(error) => Loaded::Failed(error),
    }
}

/// Numbers the writers, so one clears only the "keyring locked" it set.
static WRITERS: AtomicU64 = AtomicU64::new(1);

/// Stores each refresh token Microsoft rotates to, the newest first, once the session's
/// identity check passed (`verified`): one store at a time for the account, never with a prompt
/// (a store that wants one shows the account as "keyring locked" until the user deals with the
/// store), waiting for a locked keyring, and retrying failures. Ends when either of `stops` is
/// cancelled or the daemon stops; a token not stored by then is dropped (the account is signed
/// out, signed in again, or the session was given up). Nothing is stored for an account being
/// signed out: checked under the account's secret lock, which the sign-out holds while it
/// deletes and until the record is gone.
async fn write_rotations(
    shared: Arc<Shared>,
    id: String,
    mut rotated: Rotated,
    mut verified: watch::Receiver<bool>,
    stops: [Cancel; 2],
) {
    let writer = WRITERS.fetch_add(1, Ordering::Relaxed);
    write(&shared, &id, &mut rotated, &mut verified, &stops, writer).await;
    shared.update(&id, |live| {
        if live.writes_blocked == Some(writer) {
            live.writes_blocked = None;
        }
    });
}

/// Ends with the first of the two.
async fn either_ends(a: impl Future<Output = ()>, b: impl Future<Output = ()>) {
    tokio::select! {
        () = a => {}
        () = b => {}
    }
}

async fn write(
    shared: &Arc<Shared>,
    id: &str,
    rotated: &mut Rotated,
    verified: &mut watch::Receiver<bool>,
    stops: &[Cancel; 2],
    writer: u64,
) {
    let Ok(key) = AccountKey::new(id) else {
        return;
    };
    let store = &shared.env.store;
    let [one, two] = stops;
    let stopped = || async {
        tokio::select! {
            () = either(one, two) => {}
            () = shared.stop.cancelled() => {}
        }
    };
    let is_stopped = || one.is_cancelled() || two.is_cancelled() || shared.stop.is_cancelled();
    loop {
        tokio::select! {
            changed = rotated.changed() => if changed.is_err() { return },
            () = stopped() => return,
        }
        tokio::select! {
            checked = verified.wait_for(|verified| *verified) => if checked.is_err() { return },
            () = stopped() => return,
        }
        let mut failures = 0_u32;
        let mut may_prompt = false;
        loop {
            let Some(token) = rotated.borrow_and_update().clone() else {
                break;
            };
            let lock = shared.secret_lock(id);
            let guard = tokio::select! {
                guard = lock.lock_owned() => guard,
                () = stopped() => return,
            };
            if is_stopped() {
                return;
            }
            let Some(email) = shared.with(|state| {
                state
                    .live(id)
                    .filter(|live| live.startable())
                    .map(|live| live.record.identity.email().to_owned())
            }) else {
                return;
            };
            let label = ItemLabel::sign_in("OneDrive", &email);
            let mut before = shared.before();
            let result = if std::mem::take(&mut may_prompt) {
                let let_go = either_ends(stopped(), shared.user_work_begins());
                saving::store(shared, id, &key, &label, &token, let_go).await
            } else {
                store
                    .store_without_prompt(&key, &label, &token, stopped())
                    .await
            };
            drop(guard);
            let error = match result {
                Ok(()) => {
                    debug!(account = %id, "stored a rotated sign-in");
                    shared.update(id, |live| {
                        if live.writes_blocked == Some(writer) {
                            live.writes_blocked = None;
                        }
                    });
                    break;
                }
                Err(StoreError::Cancelled) if is_stopped() => return,
                Err(error) => error,
            };
            let what = match &error {
                // Let go of for something the user started: asked for again after it.
                StoreError::Cancelled => StoreWait::UserAction,
                error => after_error(error),
            };
            match what {
                StoreWait::UserAction => {
                    info!(account = %id, "a rotated sign-in waits for the user to unlock the password store; nothing is shown without them");
                    shared.update(id, |live| live.writes_blocked = Some(writer));
                }
                StoreWait::Time => {
                    warn!(account = %id, error = %chain(&error), "cannot store a rotated sign-in; trying again");
                }
                _ => debug!(account = %id, ?what, "a rotated sign-in waits for the password store"),
            }
            let delay = backoff(shared, failures);
            failures = failures.saturating_add(1);
            before.wait(shared, what, delay, stopped()).await;
            if is_stopped() {
                return;
            }
            may_prompt = what == StoreWait::UserAction;
            if may_prompt {
                // What the user did may not be over: their own prompts come first.
                either_ends(shared.user_work_ends(), stopped()).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use my_drive_onedrive::ProviderDetails;

    use super::*;

    fn details(code: &str, status: u16) -> Box<ProviderDetails> {
        let mut details = ProviderDetails::default();
        details.code = code.to_owned();
        details.http_status = Some(status);
        Box::new(details)
    }

    #[test]
    fn answers_that_stop_the_session_sign_the_account_out_with_their_reason() {
        let cases = [
            (
                ProviderError::SignInAgain { details: None },
                SignedOut::Ended,
            ),
            (ProviderError::AccountMismatch, SignedOut::AccountMismatch),
            (
                ProviderError::BlockedByPolicy {
                    details: details("invalid_grant", 400),
                },
                SignedOut::BlockedByPolicy,
            ),
            (
                ProviderError::AdminConsentRequired {
                    tenant_id: None,
                    organisation: None,
                    details: details("invalid_grant", 400),
                },
                SignedOut::AdminConsentRequired,
            ),
            (
                ProviderError::PermissionsNotGranted {
                    missing: vec!["Files.ReadWrite.All"],
                },
                SignedOut::PermissionsNotGranted,
            ),
            (
                ProviderError::Provider {
                    details: details("unauthorized_client", 400),
                },
                SignedOut::ClientRefused,
            ),
            (
                ProviderError::Provider {
                    details: details("invalid_client", 401),
                },
                SignedOut::ClientRefused,
            ),
        ];
        for (error, reason) in cases {
            assert_eq!(stops(&error, true), Some(reason), "{error:?}");
        }
    }

    #[test]
    fn answers_that_may_change_are_waited_out() {
        // Which errors end the session is the session's rule and tested there; one that did not
        // is waited out, whatever its status.
        for (code, status) in [("server_error", 500), ("accessDenied", 403)] {
            let error = ProviderError::Provider {
                details: details(code, status),
            };
            assert_eq!(stops(&error, false), None, "{code} {status}");
        }
        for error in [
            ProviderError::Throttled { retry_after: None },
            ProviderError::InvalidResponse { reason: "x" },
        ] {
            assert_eq!(stops(&error, false), None, "{error:?}");
        }
    }

    struct NoBrowser;

    impl crate::OpenBrowser for NoBrowser {
        fn open<'a>(&'a self, _: &'a str) -> my_drive_ipc::BoxFuture<'a, bool> {
            Box::pin(std::future::ready(false))
        }
    }

    /// What an old session found is never written over what stopped its task, wherever the task
    /// was: every change it makes looks for the stop under the lock it is made in.
    #[tokio::test]
    async fn a_stopped_task_changes_nothing() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let folder = tempfile::tempdir().unwrap();
        let env = crate::Environment {
            store: my_drive_secrets::SecretStore::new(bus.connect().await.unwrap()),
            browser: Arc::new(NoBrowser),
            microsoft: Arc::new(crate::MicrosoftOnline),
            state_folder: folder.path().to_owned(),
            timing: crate::Timing::default(),
        };
        let record = crate::file::tests::record(1);
        let id = record.id.clone();
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let shared = Arc::new(Shared::new(
            env,
            crate::file::AccountFile::new(folder.path().to_owned()),
            crate::file::Stored {
                accounts: vec![record],
                pending_key_deletions: Vec::new(),
                pending_database_deletions: Vec::new(),
            },
            None,
            events,
        ));
        let runtime = Runtime::new();
        shared.update(&id, |live| live.runtime = Some(runtime.clone()));
        let mut task = Task {
            shared: Arc::clone(&shared),
            id: id.clone(),
            runtime,
            held: None,
            failures: 0,
            tried_others: 0,
            first_refusal: None,
        };
        let last_error = || shared.with(|state| state.live(&id).and_then(|live| live.last_error));

        let error = ProviderError::Throttled { retry_after: None };
        assert!(matches!(task.wait_out(&error, |_| ()), Next::Wait(Some(_))));
        assert_eq!(last_error(), Some(StorageError::Throttled));

        // A sign-in again stops the task and starts afresh.
        stop(&shared, &id);
        shared.update(&id, |live| live.last_error = None);
        assert!(matches!(task.wait_out(&error, |_| ()), Next::Stop));
        assert_eq!(last_error(), None);
        assert_eq!(task.update(|live| live.token_missing = true), None);
        assert_eq!(
            shared.with(|state| state.live(&id).map(|live| live.token_missing)),
            Some(false)
        );
    }
}
