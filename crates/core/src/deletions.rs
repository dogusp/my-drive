//! The queue of sign-ins to delete from the password store (DESIGN §9.4, "Remove anyway"):
//! sign-ins of accounts removed while the store could not be reached, of additions and
//! sign-outs cut short, and of sign-ins cancelled while the store was saving them. The queue is
//! in the account file, so it survives restarts; the worker works through it whenever the store
//! answers: at start, when a keyring unlocks or a keyring or Secret Service appears, and after a
//! wait for other failures.
//!
//! It never prompts by itself: a locked keyring is waited for, not unlocked; when the store asks
//! to show a prompt to allow a deletion, the worker waits for the user's next own dealing with
//! the store (an unlock they asked for, a sign-in or sign-out) and only then makes the one call
//! that may show it. A deletion that finds nothing while the store has no keyring open is not
//! counted as done: the keyring holding the sign-in may just be closed, so the entry stays.

use std::sync::Arc;

use my_drive_log::chain;
use my_drive_secrets::{AccountKey, Error as StoreError};
use tracing::{debug, warn};

use crate::{
    shared::Shared,
    waiting::{StoreWait, after_error, backoff, wait_for_store},
};

/// Works through the queue until the daemon stops.
pub(crate) async fn run(shared: Arc<Shared>) {
    let store = &shared.env.store;
    let mut failures = 0_u32;
    // The user just dealt with the store after a prompt was needed: the next call may show it.
    let mut may_prompt = false;
    loop {
        if shared.stop.is_cancelled() {
            return;
        }
        let Some(id) = shared.with(|state| state.pending_deletions.first().cloned()) else {
            tokio::select! {
                () = shared.deletions.notified() => {}
                () = shared.stop.cancelled() => return,
            }
            continue;
        };
        let Ok(key) = AccountKey::new(id.as_str()) else {
            // Only ids are queued, and an id is a valid key: drop what is not.
            shared.with(|state| state.pending_deletions.retain(|queued| *queued != id));
            continue;
        };
        let lock = shared.secret_lock(&id);
        let result = {
            let _guard = tokio::select! {
                guard = lock.lock() => guard,
                () = shared.stop.cancelled() => return,
            };
            if std::mem::take(&mut may_prompt) {
                store.delete(&key, shared.stop.cancelled()).await
            } else {
                store
                    .delete_without_prompt(&key, shared.stop.cancelled())
                    .await
            }
        };
        drop(lock);
        let error = match result {
            Ok(found) => {
                debug!(account = %id, found, "deleted a queued sign-in");
                shared.with(|state| state.pending_deletions.retain(|queued| *queued != id));
                shared.persist_or_log().await;
                shared.release_secret_lock(&id);
                failures = 0;
                continue;
            }
            Err(StoreError::Cancelled) => return,
            Err(error) => error,
        };
        let what = after_error(&error);
        if what == StoreWait::Time {
            warn!(error = %chain(&error), "cannot delete a queued sign-in yet; trying again later");
        } else {
            debug!(?what, error = %chain(&error), "queued sign-ins wait for the password store");
        }
        let delay = backoff(&shared, failures);
        failures = failures.saturating_add(1);
        wait_for_store(&shared, what, delay, shared.stop.cancelled()).await;
        may_prompt = what == StoreWait::UserAction;
    }
}
