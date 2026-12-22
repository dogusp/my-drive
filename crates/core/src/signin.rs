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
//! (DESIGN §7.3, "Cancel while the desktop's window is open"). For an account signed in again, the
//! prompt left open is remembered with it, for when it is signed out (`crate::saving`).

use std::{pin::pin, sync::Arc};

use my_drive_ipc::{Event, types::SignInStep};
use my_drive_onedrive::{
    AccountIdentity, BrowserSignIn, BrowserSignInOptions, ClientId, Error as ProviderError, Graph,
    Session, TokenSet,
};
use my_drive_secrets::{
    AccountKey, Availability, Error as StoreError, ExposeSecret as _, ItemLabel, SecretString,
};
use tracing::{debug, info};
use zbus::names::OwnedUniqueName;

use crate::{
    account::{self, SignedIn},
    cancel::{Cancel, either},
    details::Known,
    errors::{self, Failure},
    file::{AccountRecord, MAX_OTHER_CLIENT_IDS, Pending},
    ids,
    names::Names,
    saving,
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
    // The secrets of this sign-in so far, which no error may show.
    let mut known = Known::default();
    let provider_error = |error: ProviderError, known: &Known| {
        let error = match kind {
            Kind::Again { identity, .. } => error.with_known_account(identity),
            Kind::New { .. } => error,
        };
        errors::from_provider(&error, &client_id, known)
    };
    let oauth = shared
        .env
        .microsoft
        .client(client_id)
        .map_err(|error| provider_error(error, &known))?;
    let options = BrowserSignInOptions {
        login_hint: match kind {
            Kind::Again { identity, .. } => Some(identity.email().to_owned()),
            Kind::New { .. } => None,
        },
    };
    let browser_sign_in = or_abort(shared, attempt, oauth.start_browser_sign_in(&options))
        .await?
        .map_err(|error| provider_error(error, &known))?;
    let address = browser_sign_in.sign_in_url().as_str().to_owned();
    if let Some(state) = state_of(&address) {
        known.add(state);
    }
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
    let tokens = browse(shared, attempt, browser_sign_in, &address, host)
        .await
        .map_err(|error| provider_error(error, &known))?;

    // The tokens go into the session; the refresh token is kept to be stored.
    let refresh = SecretString::from(tokens.refresh_token().expose_secret().to_owned());
    known.add(refresh.expose_secret());
    known.add(tokens.access_token().expose_secret());
    let (callback, rotated) = account::rotation_channel();
    let session = Session::new(tokens, callback);
    let identity = or_abort(
        shared,
        attempt,
        Graph::new(session.clone()).account_identity(),
    )
    .await?
    .map_err(|error| provider_error(error, &known))?;
    let signed_in = SignedIn {
        session,
        rotated,
        refresh,
    };

    match kind {
        Kind::New { client_id } => add(shared, attempt, *client_id, identity, signed_in).await,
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
                Err(error) => return Err(provider_error(error, &known)),
            }
            again(shared, attempt, account, *client_id, identity, signed_in).await
        }
    }
}

/// Opens the sign-in page at `address` (of `host`) and waits for Microsoft to send the browser back.
async fn browse(
    shared: &Shared,
    attempt: &Attempt,
    browser_sign_in: BrowserSignIn,
    address: &str,
    host: String,
) -> Result<TokenSet, ProviderError> {
    let provider_cancel = browser_sign_in.cancel_handle();
    let mut finish = pin!(browser_sign_in.finish());
    let early = tokio::select! {
        biased;
        tokens = &mut finish => Some(tokens),
        opened = shared.env.browser.open(address) => {
            attempt.progress(shared, if opened {
                SignInStep::BrowserOpened { host }
            } else {
                SignInStep::BrowserFailed
            });
            None
        }
    };
    match early {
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
}

/// The `state` in the sign-in page's address, as it stands there.
fn state_of(address: &str) -> Option<&str> {
    let (_, query) = address.split_once('?')?;
    query
        .split('&')
        .find_map(|parameter| parameter.strip_prefix("state="))
}

/// Makes the password store ready to take a sign-in, before any browser opens.
async fn ready_store(shared: &Shared, attempt: &Attempt) -> Result<(), Failure> {
    let store = &shared.env.store;
    let _work = shared.user_work();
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
        match saving::store(shared, id, &key, &label, refresh, attempt.cancelled(shared)).await {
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
    signed_in: SignedIn,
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
        let name = state
            .accounts
            .iter()
            .map(|live| live.record.name.as_str())
            .collect::<Names>()
            .take_default(&identity);
        state.accounts.push(Live::new(AccountRecord {
            id: id.clone(),
            provider: my_drive_ipc::types::PROVIDER_ONEDRIVE.to_owned(),
            name,
            identity,
            client_id,
            other_client_ids: Vec::new(),
            signed_out: None,
            prompts: Vec::new(),
            storage: None,
            database_id: None,
            tree_notice: None,
            replaced_drives: Vec::new(),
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
            // Without the prompt it may have left open: see `Pending::left_prompts`.
            Shared::queue_deletion(state, &id, Vec::new());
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
        let _work = shared.user_work();
        let _guard = lock.lock().await;
        store_token(shared, attempt, &id, &email, &signed_in.refresh).await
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
    account::start(shared, &id, Some(signed_in));
    Ok(id)
}

/// Signs account `id` in again: replaces its sign-in, its client id when it changed, and its
/// identity when the same person's drive was replaced.
async fn again(
    shared: &Arc<Shared>,
    attempt: &Attempt,
    id: &str,
    client_id: ClientId,
    identity: AccountIdentity,
    signed_in: SignedIn,
) -> Result<String, Failure> {
    let old = shared.with(|state| {
        state
            .live(id)
            .filter(|live| live.visible() && !live.signing_out)
            .map(|live| (live.record.client_id, live.record.other_client_ids.clone()))
    });
    let Some((old_client_id, old_others)) = old else {
        // Signed out or removed while the browser was open.
        return Err(errors::aborted());
    };
    // Until the new sign-in is stored, the stored one may be for any id it could be for before.
    let mut others = old_others.clone();
    others.insert(0, old_client_id);
    others.retain(|other| *other != client_id);
    if client_id != old_client_id && others.len() > MAX_OTHER_CLIENT_IDS {
        return Err(errors::local(
            "changing the client id",
            &std::io::Error::other(
                "too many changes of the client id were cut short; sign in with the current one first",
            ),
        ));
    }
    let set_client_ids = |current: ClientId, others: &[ClientId]| {
        shared.with(|state| {
            if let Some(live) = state.live_mut(id) {
                live.record.client_id = current;
                live.record.other_client_ids = others.to_vec();
            }
        });
    };
    // The running task stops first, so it stores nothing of the old sign-in after the new one.
    account::stop(shared, id);
    let restart = || account::start(shared, id, None);
    if client_id != old_client_id {
        set_client_ids(client_id, &others);
        if let Err(error) = shared.persist().await {
            set_client_ids(old_client_id, &old_others);
            restart();
            return Err(errors::local("writing the account file", &error));
        }
    }
    let lock = shared.secret_lock(id);
    let stored = 'stored: {
        let _work = shared.user_work();
        let guard = tokio::select! {
            guard = lock.lock() => guard,
            () = attempt.cancelled(shared) => break 'stored Err(errors::aborted()),
        };
        let stored = store_token(shared, attempt, id, identity.email(), &signed_in.refresh).await;
        // Decided under the secret lock: a sign-out that began meanwhile deletes what was
        // stored once it gets the lock, and nothing of this sign-in may start after it.
        let out = stored.is_ok()
            && shared
                .update(id, |live| {
                    if !live.startable() {
                        return true;
                    }
                    live.set_identity(identity);
                    live.record.signed_out = None;
                    live.record.client_id = client_id;
                    live.record.other_client_ids.clear();
                    live.store_answered();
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
            // time): the old client id comes first again, and the new one joins those the
            // stored sign-in may be for, so the task tries them all (see `crate::account`).
            others.retain(|other| *other != old_client_id);
            others.push(client_id);
            set_client_ids(old_client_id, &others);
            shared.persist_or_log().await;
        }
        restart();
        return Err(error);
    }
    // Should this write fail, the file keeps the other client ids beside the new one, and the
    // next start tries them all (see `crate::account`).
    shared.persist_or_log().await;
    account::start(shared, id, Some(signed_in));
    Ok(id.to_owned())
}
