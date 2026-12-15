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
//! "keyring locked" until the user deals with the store themselves (`crate::waiting`).
//!
//! # A change of client id cut short
//!
//! A change of client id writes the new id, with the old one as `previous_client_id`, before
//! the new sign-in is stored, and removes the old one after. If the daemon stopped in between,
//! or the store was cut short, the stored sign-in may be for either: the task tries the current
//! id, and when Microsoft's answer stops the session (but for another account's sign-in), the
//! other one, and keeps whichever works.

use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use my_drive_ipc::types::{StatusReason, StorageError};
use my_drive_log::chain;
use my_drive_onedrive::{
    AccountIdentity, Error as ProviderError, Graph, IdentityParts, ProviderDetails, Quota,
    RefreshToken, Session,
};
use my_drive_secrets::{
    AccountKey, Availability, Error as StoreError, ExposeSecret as _, ItemLabel, SecretString,
};
use tokio::sync::{Notify, watch};
use tracing::{debug, info, warn};

use crate::{
    cancel::{Cancel, either},
    errors::missing_reason,
    file::{AccountRecord, SignedOut, StoredStorage},
    shared::{Runtime, Shared},
    status::StoreBlock,
    waiting::{StoreWait, after_error, backoff, wait_for_store},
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

/// A session the task uses, with the writer storing what it rotates.
struct Held {
    session: Session,
    /// Set once the session's identity check passed; the writer stores nothing before.
    verified: watch::Sender<bool>,
    /// Stops the writer; what it holds is dropped.
    writer: Cancel,
}

impl Drop for Held {
    /// A session given up takes its unstored rotations with it: they are either another
    /// account's, or of a session that is being replaced by one that stores its own.
    fn drop(&mut self) {
        self.writer.cancel();
    }
}

/// Starts the writer of `session`'s rotations; `verified` when its identity was checked
/// already (a sign-in that just compared it).
fn hold(
    shared: &Arc<Shared>,
    id: &str,
    session: Session,
    rotated: Rotated,
    verified: bool,
    task: &Cancel,
) -> Held {
    let (sender, receiver) = watch::channel(verified);
    let writer = Cancel::new();
    shared.spawn(write_rotations(
        Arc::clone(shared),
        id.to_owned(),
        rotated,
        receiver,
        [writer.clone(), task.clone()],
    ));
    Held {
        session,
        verified: sender,
        writer,
    }
}

/// Starts account `id`'s task, with a session when a sign-in just made one (its identity
/// checked); stops a task it had. Nothing starts for an account being added or signed out:
/// checked under the state lock, so a sign-out that begins at the same time either sees the new
/// task (and stops it) or prevents it.
pub(crate) fn start(shared: &Arc<Shared>, id: &str, session: Option<(Session, Rotated)>) {
    let runtime = Runtime {
        wake: Arc::new(Notify::new()),
        stop: Cancel::new(),
    };
    let previous = shared.with(|state| {
        let live = state.live_mut(id)?;
        if !live.startable() {
            return None;
        }
        Some(live.runtime.replace(runtime.clone()))
    });
    let Some(previous) = previous else {
        debug!(account = %id, "an account's task is not started: it is being added, signed out or removed");
        return;
    };
    if let Some(previous) = previous {
        previous.stop.cancel();
    }
    let held =
        session.map(|(session, rotated)| hold(shared, id, session, rotated, true, &runtime.stop));
    shared.spawn(run(Arc::clone(shared), id.to_owned(), runtime, held));
}

/// Stops account `id`'s task and its writer of rotated sign-ins; a rotation not stored yet is
/// dropped (the account is being signed out, or signed in again).
pub(crate) fn stop(shared: &Shared, id: &str) {
    let runtime = shared.with(|state| state.live_mut(id).and_then(|live| live.runtime.take()));
    if let Some(runtime) = runtime {
        runtime.stop.cancel();
    }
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
    Session(Session, Rotated),
    /// The store answered and holds no sign-in for the account.
    Missing,
    Blocked(StoreBlock),
    /// The client could not be made (a failure on this computer).
    Failed(ProviderError),
}

/// What the task does next.
enum Next {
    /// Look again at once (a session was loaded, or the client id swapped).
    Again,
    /// Wait for this long, for a wake-up or the stop; `None`: no time limit.
    Wait(Option<Duration>),
    /// Wait until the password store may give the sign-in, at most this long.
    WaitForStore(StoreBlock, Duration),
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
    /// The other client id was tried after the current one's sign-in was refused.
    tried_previous: bool,
}

async fn run(shared: Arc<Shared>, id: String, runtime: Runtime, held: Option<Held>) {
    Task {
        shared,
        id,
        runtime,
        held,
        failures: 0,
        tried_previous: false,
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
                Next::Wait(None)
            } else if self.held.is_some() {
                self.check(&record).await
            } else {
                self.load(&record).await
            };
            let go_on = match next {
                Next::Again => true,
                Next::Wait(delay) => wait(&self.runtime, &self.shared, delay).await,
                Next::WaitForStore(block, delay) => {
                    let what = match block {
                        StoreBlock::Locked => StoreWait::Unlocked,
                        StoreBlock::Missing(StatusReason::NotRunning) => StoreWait::Service,
                        StoreBlock::Missing(_) | StoreBlock::NoDefaultKeyring => StoreWait::Change,
                    };
                    tokio::select! {
                        () = wait_for_store(&self.shared, what, delay, std::future::pending()) => true,
                        () = self.runtime.wake.notified() => true,
                        () = either(&self.runtime.stop, &self.shared.stop) => false,
                    }
                }
                Next::Stop => false,
            };
            if !go_on {
                return;
            }
        }
    }

    /// The wait after one more failure.
    fn next_backoff(&mut self) -> Duration {
        let delay = backoff(&self.shared, self.failures);
        self.failures = self.failures.saturating_add(1);
        delay
    }

    /// Loads the sign-in from the password store.
    async fn load(&mut self, record: &AccountRecord) -> Next {
        let loaded = tokio::select! {
            loaded = load(&self.shared, record) => loaded,
            () = either(&self.runtime.stop, &self.shared.stop) => return Next::Stop,
        };
        match loaded {
            Loaded::Session(session, rotated) => {
                self.held = Some(hold(
                    &self.shared,
                    &self.id,
                    session,
                    rotated,
                    false,
                    &self.runtime.stop,
                ));
                Next::Again
            }
            Loaded::Missing => {
                info!(account = %self.id, "the password store holds no sign-in for an account; it shows as signed out");
                self.shared.update(&self.id, |live| {
                    live.token_missing = true;
                    live.block = None;
                });
                // It may come back with its keyring: a wake-up (Try again) looks again.
                Next::Wait(None)
            }
            Loaded::Blocked(block) => {
                self.shared.update(&self.id, |live| {
                    live.block = Some(block);
                    live.token_missing = false;
                });
                Next::WaitForStore(block, self.next_backoff())
            }
            Loaded::Failed(error) => {
                warn!(account = %self.id, error = %chain(&error), "cannot set up the sign-in of an account");
                self.shared.update(&self.id, |live| {
                    live.last_error = Some(StorageError::Provider);
                });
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
        let id = self.id.clone();
        self.shared.update(&id, |live| {
            live.block = None;
            live.token_missing = false;
            live.checking = true;
        });
        let outcome = tokio::select! {
            outcome = check(&session, &record.identity, &verified) => outcome,
            () = either(&self.runtime.stop, &self.shared.stop) => return Next::Stop,
        };
        drop(session);
        let ended = |live: &mut crate::shared::Live| {
            live.checking = false;
            live.last_check = Some(Instant::now());
        };
        let failure = match outcome {
            Ok((identity, quota)) => {
                if let Some(identity) = &identity
                    && !identity.same_account(&record.identity)
                {
                    info!(account = %id, "the account's OneDrive was replaced; an account without a folder takes the new one");
                }
                let now = crate::unix_now();
                self.shared.update(&id, |live| {
                    if let Some(identity) = identity {
                        live.record.identity = identity;
                    }
                    live.record.storage = Some(StoredStorage::new(&quota, now));
                    live.record.previous_client_id = None;
                    live.last_error = None;
                    live.retry_at = None;
                    ended(live);
                });
                self.shared.persist_or_log().await;
                self.failures = 0;
                self.tried_previous = false;
                return Next::Wait(Some(self.shared.env.timing.refresh));
            }
            Err(failure) => failure,
        };
        let Some(reason) = stops(&failure.error, failure.refreshing) else {
            return self.wait_out(&failure.error, ended);
        };
        if reason != SignedOut::AccountMismatch
            && record.previous_client_id.is_some()
            && !self.tried_previous
        {
            info!(account = %id, code = failure.error.code(), "the sign-in did not work with this client id; trying the other one");
            self.tried_previous = true;
            self.held = None;
            self.shared.update(&id, |live| {
                if let Some(other) = live.record.previous_client_id.take() {
                    live.record.previous_client_id = Some(live.record.client_id);
                    live.record.client_id = other;
                }
                live.checking = false;
            });
            self.shared.persist_or_log().await;
            return Next::Again;
        }
        info!(account = %id, code = failure.error.code(), ?reason, "the account is signed out; its sign-in is not used again");
        self.held = None;
        self.shared.update(&id, |live| {
            live.record.signed_out = Some(reason);
            live.record.previous_client_id = None;
            live.last_error = None;
            live.retry_at = None;
            ended(live);
        });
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
        self.shared.update(&self.id, |live| {
            live.last_error = Some(last_error);
            // Nothing asks Microsoft before the time it gave, `CheckNow` included.
            live.retry_at = throttled.then(|| Instant::now() + delay);
            ended(live);
        });
        Next::Wait(Some(delay))
    }
}

/// A check that failed, and whether it failed renewing the token.
struct CheckFailure {
    error: ProviderError,
    /// The error came from the token endpoint, not from Graph.
    refreshing: bool,
}

/// Why the account is signed out after `error`, or `None` when asking again may change it.
/// The session's own rule (it stops on these and replays them); a refresh error Microsoft sends
/// as a client error stops it only when it came from the token endpoint (`refreshing`), as
/// Graph's client errors (a 403 on one call) say nothing of the sign-in.
fn stops(error: &ProviderError, refreshing: bool) -> Option<SignedOut> {
    match error {
        ProviderError::SignInAgain { .. } => Some(SignedOut::Ended),
        ProviderError::AccountMismatch | ProviderError::DifferentAccount { .. } => {
            Some(SignedOut::AccountMismatch)
        }
        ProviderError::AdminConsentRequired { .. } => Some(SignedOut::AdminConsentRequired),
        ProviderError::BlockedByPolicy { .. } => Some(SignedOut::BlockedByPolicy),
        ProviderError::PermissionsNotGranted { .. } => Some(SignedOut::PermissionsNotGranted),
        ProviderError::Provider { details } if refreshing && is_lasting(details) => {
            Some(SignedOut::ClientRefused)
        }
        _ => None,
    }
}

/// Whether Microsoft's OAuth error to a refresh will be the same next time: a client error
/// (`4xx` but 408 and 429) it does not document as temporary. The same rule as the session's.
fn is_lasting(details: &ProviderDetails) -> bool {
    details
        .http_status
        .is_some_and(|status| (400..500).contains(&status) && status != 408 && status != 429)
        && !matches!(
            details.code.as_str(),
            "temporarily_unavailable" | "server_error"
        )
}

/// Renews the access token when due, reads the identity, compares it, then reads the storage.
/// Marks the session `verified` once the identity matched. Returns the identity when Microsoft
/// gives it differently from the stored one (the same account with a changed e-mail address or
/// name, or the same person with a new drive).
async fn check(
    session: &Session,
    stored: &AccountIdentity,
    verified: &watch::Sender<bool>,
) -> Result<(Option<AccountIdentity>, Quota), CheckFailure> {
    let graph_failure = |error| CheckFailure {
        error,
        refreshing: false,
    };
    session.access_token().await.map_err(|error| CheckFailure {
        error,
        refreshing: true,
    })?;
    let graph = Graph::new(session.clone());
    let identity = graph.account_identity().await.map_err(graph_failure)?;
    match stored.ensure_same_account(&identity) {
        Ok(()) | Err(ProviderError::DriveReplaced { .. }) => {}
        Err(other) => return Err(graph_failure(other)),
    }
    verified.send_replace(true);
    let quota = graph.quota().await.map_err(graph_failure)?;
    let changed = IdentityParts::from(identity.clone()) != IdentityParts::from(stored.clone());
    Ok((changed.then_some(identity), quota))
}

/// Loads the account's sign-in and builds its session.
async fn load(shared: &Arc<Shared>, record: &AccountRecord) -> Loaded {
    let store = &shared.env.store;
    let Ok(key) = AccountKey::new(record.id.as_str()) else {
        // An account id is always 32 hexadecimal digits, which is a valid key.
        return Loaded::Missing;
    };
    let token = match store.read(&key).await {
        Ok(Some(token)) => token,
        Ok(None) | Err(StoreError::NoKeyring) => {
            // Nothing found: the store may only be showing no keyring, or not the default one.
            return match store.availability().await {
                Ok(Availability::Unlocked) => Loaded::Missing,
                Ok(Availability::Locked | Availability::NoKeyring) => {
                    Loaded::Blocked(StoreBlock::Locked)
                }
                Ok(Availability::NoDefaultKeyring) => Loaded::Blocked(StoreBlock::NoDefaultKeyring),
                Err(error) => Loaded::Blocked(StoreBlock::Missing(missing_reason(&error))),
            };
        }
        Err(StoreError::Locked) => return Loaded::Blocked(StoreBlock::Locked),
        Err(error) => {
            debug!(account = %record.id, error = %chain(&error), "cannot read an account's sign-in");
            return Loaded::Blocked(StoreBlock::Missing(missing_reason(&error)));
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
        Ok(session) => Loaded::Session(session, rotated),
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
            let result = if std::mem::take(&mut may_prompt) {
                store.store(&key, &label, &token, stopped()).await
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
                Err(StoreError::Cancelled) => return,
                Err(error) => error,
            };
            let what = after_error(&error);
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
            wait_for_store(shared, what, delay, stopped()).await;
            if is_stopped() {
                return;
            }
            may_prompt = what == StoreWait::UserAction;
        }
    }
}

#[cfg(test)]
mod tests {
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
        for (code, status) in [
            ("temporarily_unavailable", 400),
            ("server_error", 400),
            ("anything", 408),
            ("anything", 429),
            ("anything", 500),
            ("anything", 503),
        ] {
            let error = ProviderError::Provider {
                details: details(code, status),
            };
            assert_eq!(stops(&error, true), None, "{code} {status}");
        }
        // Graph's client errors say nothing about the sign-in.
        let forbidden = ProviderError::Provider {
            details: details("accessDenied", 403),
        };
        assert_eq!(stops(&forbidden, false), None);
        assert_eq!(
            stops(&ProviderError::Throttled { retry_after: None }, true),
            None
        );
        assert_eq!(
            stops(&ProviderError::InvalidResponse { reason: "x" }, true),
            None
        );
    }
}
