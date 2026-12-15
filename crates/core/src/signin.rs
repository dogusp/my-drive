//! A sign-in, from the password store check to the stored account (DESIGN §7.3, §7.8).
//!
//! 1. The password store is made ready before any browser opens: unlocked (`waiting_for_keyring`),
//!    or asked to create its keyring (`creating_keyring`); a store that is missing, has no
//!    default keyring or stays locked ends the attempt with its row.
//! 2. The browser opens the sign-in page (`browser_opened`, or `browser_failed` with the address
//!    for **Copy sign-in address**); the daemon waits for Microsoft to send the browser back.
//! 3. The identity is read from Microsoft Graph. A new account that is already added ends as
//!    `already_added`; signing an account in again must be the same account (ARCHITECTURE §5):
//!    another one ends as `different_account`, and the same person with another drive is taken.
//!    The tokens of a refused sign-in are dropped (they zeroise), never stored.
//! 4. A new account is written to the account file marked as being added, its sign-in stored in
//!    the password store (labelled "my-drive: OneDrive sign-in for {email}"), then the mark
//!    removed: a crash in between never leaves half an account (see `crate::file`). Signing in
//!    again replaces the stored sign-in, and with it the client id when it changed.
//!
//! When the attempt is cancelled while the store saves the sign-in, or the save fails, the
//! sign-in is queued for deletion: if the store saved it after all, it is deleted again
//! (DESIGN §7.3, "Cancel while the desktop's window is open").

use std::{pin::pin, sync::Arc};

use my_drive_ipc::{Event, types::SignInStep};
use my_drive_onedrive::{
    AccountIdentity, BrowserSignInOptions, ClientId, Error as ProviderError, Graph, Session,
};
use my_drive_secrets::{AccountKey, Availability, Error as StoreError, ItemLabel, SecretString};
use tracing::{debug, info};
use zbus::names::OwnedUniqueName;

use crate::{
    account,
    cancel::{Cancel, either},
    errors::{self, Failure},
    file::{AccountRecord, Pending},
    ids,
    names::default_name,
    shared::{Live, Shared},
};

/// What a sign-in is for.
#[derive(Debug, Clone)]
pub(crate) enum Kind {
    /// A new account.
    New {
        /// The client id to sign in with.
        client_id: ClientId,
    },
    /// An account already added, signed in again (`ReauthenticateAccount`), maybe with another
    /// client id (`SetClientId`).
    Again {
        /// The account.
        account: String,
        /// Its stored identity.
        identity: Box<AccountIdentity>,
        /// The client id to sign in with.
        client_id: ClientId,
    },
}

impl Kind {
    fn client_id(&self) -> ClientId {
        match self {
            Self::New { client_id } | Self::Again { client_id, .. } => *client_id,
        }
    }
}

/// A sign-in's id, caller and cancel flag.
#[derive(Debug, Clone)]
pub(crate) struct Attempt {
    pub(crate) id: String,
    pub(crate) caller: OwnedUniqueName,
    pub(crate) cancel: Cancel,
}

impl Attempt {
    fn progress(&self, shared: &Shared, step: SignInStep) {
        shared.emit(Event::SignInProgress {
            to: self.caller.clone(),
            id: self.id.clone(),
            step,
        });
    }

    /// Ends when the attempt is cancelled or the daemon stops.
    async fn cancelled(&self, shared: &Shared) {
        either(&self.cancel, &shared.stop).await;
    }
}

/// Runs the sign-in and reports how it ended.
pub(crate) async fn run(shared: Arc<Shared>, attempt: Attempt, kind: Kind) {
    let result = sign_in(&shared, &attempt, &kind).await;
    shared.with(|state| state.sign_ins.remove(&attempt.id));
    match result {
        Ok(account) => {
            info!(account = %account, "signed in");
            attempt.progress(&shared, SignInStep::Succeeded { account });
        }
        Err(error) => {
            info!(code = %error.code, "a sign-in ended without signing in");
            attempt.progress(&shared, SignInStep::Failed(*error));
        }
    }
}

/// `future`, or [`errors::aborted`] when the attempt is cancelled first.
async fn or_abort<T>(
    shared: &Shared,
    attempt: &Attempt,
    future: impl Future<Output = T>,
) -> Result<T, Failure> {
    tokio::select! {
        value = future => Ok(value),
        () = attempt.cancelled(shared) => Err(errors::aborted()),
    }
}

async fn sign_in(shared: &Arc<Shared>, attempt: &Attempt, kind: &Kind) -> Result<String, Failure> {
    attempt.progress(shared, SignInStep::CheckingStore);
    ready_store(shared, attempt).await?;

    let client_id = kind.client_id();
    let provider_error = |error: ProviderError| {
        let error = match kind {
            Kind::Again { identity, .. } => error.with_known_account(identity),
            Kind::New { .. } => error,
        };
        errors::from_provider(&error, &client_id)
    };
    let oauth = shared
        .env
        .microsoft
        .client(client_id)
        .map_err(provider_error)?;
    let options = BrowserSignInOptions {
        login_hint: match kind {
            Kind::Again { identity, .. } => Some(identity.email().to_owned()),
            Kind::New { .. } => None,
        },
    };
    let browser_sign_in = or_abort(shared, attempt, oauth.start_browser_sign_in(&options))
        .await?
        .map_err(provider_error)?;
    let address = browser_sign_in.sign_in_url().as_str().to_owned();
    let host = browser_sign_in.sign_in_url().host().to_owned();
    shared.with(|state| {
        if let Some(op) = state.sign_ins.get_mut(&attempt.id) {
            op.address = Some(address.clone());
            op.provider_cancel = Some(browser_sign_in.cancel_handle());
        }
    });
    if attempt.cancel.is_cancelled() || shared.stop.is_cancelled() {
        return Err(errors::aborted());
    }
    let provider_cancel = browser_sign_in.cancel_handle();
    let mut finish = pin!(browser_sign_in.finish());
    let early = tokio::select! {
        biased;
        tokens = &mut finish => Some(tokens),
        opened = shared.env.browser.open(&address) => {
            attempt.progress(shared, if opened {
                SignInStep::BrowserOpened { host }
            } else {
                SignInStep::BrowserFailed
            });
            None
        }
    };
    let tokens = match early {
        Some(tokens) => tokens,
        None => {
            tokio::select! {
                tokens = &mut finish => tokens,
                () = shared.stop.cancelled() => {
                    provider_cancel.cancel();
                    finish.await
                }
            }
        }
    }
    .map_err(provider_error)?;

    // The tokens go into the session; the refresh token is kept to be stored.
    let refresh = SecretString::from(tokens.refresh_token().expose_secret().to_owned());
    let (callback, rotated) = account::rotation_channel();
    let session = Session::new(tokens, callback);
    let identity = or_abort(
        shared,
        attempt,
        Graph::new(session.clone()).account_identity(),
    )
    .await?
    .map_err(provider_error)?;

    match kind {
        Kind::New { client_id } => {
            add(
                shared, attempt, *client_id, identity, &refresh, session, rotated,
            )
            .await
        }
        Kind::Again {
            account,
            identity: stored,
            client_id,
        } => {
            match stored.ensure_same_account(&identity) {
                Ok(()) => {}
                Err(ProviderError::DriveReplaced { .. }) => {
                    info!(account = %account, "signed in again to a replaced OneDrive; an account without a folder takes the new one");
                }
                Err(error) => return Err(provider_error(error)),
            }
            again(
                shared, attempt, account, *client_id, identity, &refresh, session, rotated,
            )
            .await
        }
    }
}

/// Makes the password store ready to take a sign-in, before any browser opens.
async fn ready_store(shared: &Shared, attempt: &Attempt) -> Result<(), Failure> {
    let store = &shared.env.store;
    // Unlocking once, or creating a keyring and then unlocking it, is all a store can need.
    for _ in 0..3 {
        match or_abort(shared, attempt, store.availability()).await? {
            Ok(Availability::Unlocked) => return Ok(()),
            Ok(Availability::Locked) => {
                attempt.progress(shared, SignInStep::WaitingForKeyring);
                unlock(shared, attempt, false).await?;
            }
            Ok(Availability::NoKeyring) => {
                attempt.progress(shared, SignInStep::CreatingKeyring);
                unlock(shared, attempt, true).await?;
            }
            Ok(Availability::NoDefaultKeyring) => {
                return Err(errors::from_store(&StoreError::NoKeyring, false));
            }
            Err(error) => return Err(errors::from_store(&error, false)),
        }
    }
    Err(errors::from_store(&StoreError::Locked, false))
}

/// Asks the store to unlock its keyring, or to create one (`creating`), and waits for the user.
async fn unlock(shared: &Shared, attempt: &Attempt, creating: bool) -> Result<(), Failure> {
    shared
        .env
        .store
        .unlock(attempt.cancelled(shared))
        .await
        .map(|_| shared.user_acted())
        .map_err(|error| errors::from_store(&error, creating))
}

/// Stores `refresh` as account `id`'s sign-in, unlocking the store when it locked meanwhile.
/// The caller holds the account's secret lock.
async fn store_token(
    shared: &Shared,
    attempt: &Attempt,
    id: &str,
    email: &str,
    refresh: &SecretString,
) -> Result<(), Failure> {
    let key = AccountKey::new(id)
        .map_err(|error| errors::local("making the password store's key", &error))?;
    let label = ItemLabel::sign_in("OneDrive", email);
    let store = &shared.env.store;
    for _ in 0..3 {
        match store
            .store(&key, &label, refresh, attempt.cancelled(shared))
            .await
        {
            Ok(()) => {
                shared.user_acted();
                return Ok(());
            }
            Err(StoreError::Locked) => {
                attempt.progress(shared, SignInStep::WaitingForKeyring);
                unlock(shared, attempt, false).await?;
            }
            Err(StoreError::NoKeyring) => match store.availability().await {
                Ok(Availability::NoKeyring) => {
                    attempt.progress(shared, SignInStep::CreatingKeyring);
                    unlock(shared, attempt, true).await?;
                }
                Ok(Availability::Locked) => {
                    attempt.progress(shared, SignInStep::WaitingForKeyring);
                    unlock(shared, attempt, false).await?;
                }
                Ok(Availability::Unlocked) => {}
                Ok(Availability::NoDefaultKeyring) => {
                    return Err(errors::from_store(&StoreError::NoKeyring, false));
                }
                Err(error) => return Err(errors::from_store(&error, false)),
            },
            Err(error) => return Err(errors::from_store(&error, false)),
        }
    }
    Err(errors::from_store(&StoreError::Locked, false))
}

/// Adds a new account.
async fn add(
    shared: &Arc<Shared>,
    attempt: &Attempt,
    client_id: ClientId,
    identity: AccountIdentity,
    refresh: &SecretString,
    session: Session,
    rotated: account::Rotated,
) -> Result<String, Failure> {
    let id = ids::new_id().map_err(|error| errors::local("making an account id", &error))?;
    let email = identity.email().to_owned();
    let existing = shared.with(|state| {
        if let Some(existing) = state
            .accounts
            .iter()
            .find(|live| live.record.identity.same_user(&identity))
        {
            return Some(existing.record.id.clone());
        }
        let name = default_name(&identity, |name| {
            state.accounts.iter().any(|live| live.record.name == name)
        });
        state.accounts.push(Live::new(AccountRecord {
            id: id.clone(),
            provider: my_drive_ipc::types::PROVIDER_ONEDRIVE.to_owned(),
            name,
            identity,
            client_id,
            previous_client_id: None,
            signed_out: None,
            storage: None,
            pending: Some(Pending::Adding),
        }));
        None
    });
    if let Some(existing) = existing {
        return Err(errors::already_added(&existing));
    }
    let forget = || async {
        shared.with(|state| {
            state.accounts.retain(|live| live.record.id != id);
            Shared::queue_deletion(state, &id);
        });
        shared.persist_or_log().await;
        shared.deletions.notify_one();
    };
    if let Err(error) = shared.persist().await {
        shared.with(|state| state.accounts.retain(|live| live.record.id != id));
        shared.release_secret_lock(&id);
        return Err(errors::local("writing the account file", &error));
    }
    let lock = shared.secret_lock(&id);
    let stored = {
        let _guard = lock.lock().await;
        store_token(shared, attempt, &id, &email, refresh).await
    };
    if let Err(error) = stored {
        forget().await;
        return Err(error);
    }
    shared.with(|state| {
        if let Some(live) = state.live_mut(&id) {
            live.record.pending = None;
        }
    });
    if let Err(error) = shared.persist().await {
        forget().await;
        return Err(errors::local("writing the account file", &error));
    }
    debug!(account = %id, "a new account was added");
    shared.accounts_changed();
    account::start(shared, &id, Some((session, rotated)));
    Ok(id)
}

/// Signs account `id` in again: replaces its sign-in, its client id when it changed, and its
/// identity when the same person's drive was replaced.
#[expect(
    clippy::too_many_arguments,
    reason = "one call site, each argument a distinct part of the sign-in"
)]
async fn again(
    shared: &Arc<Shared>,
    attempt: &Attempt,
    id: &str,
    client_id: ClientId,
    identity: AccountIdentity,
    refresh: &SecretString,
    session: Session,
    rotated: account::Rotated,
) -> Result<String, Failure> {
    let old = shared.with(|state| {
        state
            .live(id)
            .filter(|live| live.visible() && !live.signing_out)
            .map(|live| live.record.client_id)
    });
    let Some(old_client_id) = old else {
        // Signed out or removed while the browser was open.
        return Err(errors::aborted());
    };
    // The running task stops first, so it stores nothing of the old sign-in after the new one.
    account::stop(shared, id);
    let restart = || account::start(shared, id, None);
    if client_id != old_client_id {
        shared.with(|state| {
            if let Some(live) = state.live_mut(id) {
                live.record.previous_client_id = Some(old_client_id);
                live.record.client_id = client_id;
            }
        });
        if let Err(error) = shared.persist().await {
            shared.with(|state| {
                if let Some(live) = state.live_mut(id) {
                    live.record.client_id = old_client_id;
                    live.record.previous_client_id = None;
                }
            });
            restart();
            return Err(errors::local("writing the account file", &error));
        }
    }
    let lock = shared.secret_lock(id);
    let stored = 'stored: {
        let guard = tokio::select! {
            guard = lock.lock() => guard,
            () = attempt.cancelled(shared) => break 'stored Err(errors::aborted()),
        };
        let stored = store_token(shared, attempt, id, identity.email(), refresh).await;
        // Decided under the secret lock: a sign-out that began meanwhile deletes what was
        // stored once it gets the lock, and nothing of this sign-in may start after it.
        let out = stored.is_ok()
            && shared
                .update(id, |live| {
                    if !live.startable() {
                        return true;
                    }
                    live.record.identity = identity;
                    live.record.signed_out = None;
                    live.record.previous_client_id = None;
                    live.token_missing = false;
                    live.block = None;
                    live.last_error = None;
                    live.retry_at = None;
                    false
                })
                .unwrap_or(true);
        drop(guard);
        if out {
            return Err(errors::aborted());
        }
        stored
    };
    if let Err(error) = stored {
        if client_id != old_client_id {
            // The store may have saved the new sign-in after all (cancelled, or no answer in
            // time): the old client id comes first again, and the new one stays beside it, so
            // the task tries both (see `crate::account`).
            shared.with(|state| {
                if let Some(live) = state.live_mut(id) {
                    live.record.client_id = old_client_id;
                    live.record.previous_client_id = Some(client_id);
                }
            });
            shared.persist_or_log().await;
        }
        restart();
        return Err(error);
    }
    // Should this write fail, the file keeps the previous client id beside the new one, and the
    // next start tries both (see `crate::account`).
    shared.persist_or_log().await;
    account::start(shared, id, Some((session, rotated)));
    Ok(id.to_owned())
}
