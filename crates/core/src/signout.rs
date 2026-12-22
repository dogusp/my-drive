//! Signing an account out (DESIGN §9.4, §9.7): its task stops, its sign-in is deleted from the
//! password store, then its record. Nothing at Microsoft is revoked: Microsoft offers no
//! per-app revocation for a public client, and revoking sign-in sessions would sign the user out
//! on every device.
//!
//! With `refuse`, the account is marked as signing out in the account file before the deletion
//! and removed after it, so a sign-out cut short finishes at the next start; when the store
//! cannot delete (the keyring stays locked, the store is missing or has no default keyring, the
//! user cancels), the mark is removed and the account stays as it was. A store that shows no
//! keyring at all is never taken for one that holds nothing: the keyring holding the sign-in may
//! just be closed (KeePassXC with its database closed), so the daemon asks the store to open
//! one, as for a locked keyring (DESIGN §9.4), and deletes only once it answers. Should the
//! user create a new keyring at that prompt instead, a sign-in kept in an old keyring the store
//! no longer opens cannot be reached by any program; it stays there.
//!
//! A store that is open and finds nothing proves nothing either: the sign-in may be in a keyring
//! that is closed while another one is the default, which the store does not say. The account is
//! then removed, as the user asked, and its sign-in queued like a deferred one, so it is deleted
//! should its keyring open. The user is told nothing of it: there is nothing for them to do, and
//! most often the sign-in is simply gone (decided 2026-12-22).
//!
//! A prompt the store left open for this account (a sign-in again that was cancelled, or that
//! this sign-out cancels; a rotated sign-in) can still save a sign-in after the deletion, should
//! the user accept it later. Then the sign-in is queued too, whatever the deletion found, and
//! looked for until no such prompt can be left (`crate::saving`, decided 2026-12-22).
//!
//! The record is removed while the account's secret lock is still held, so a writer of rotated
//! sign-ins waiting for the lock finds the account gone and stores nothing after the deletion.
//!
//! With `defer` (**Remove anyway**) the account is removed at once, in the same write that queues
//! its sign-in for deletion; the worker deletes it whenever the store answers
//! (`crate::deletions`). With the queue full (10,000 sign-ins a store never let go of) it is
//! refused and the account stays: giving up an older entry would leave that sign-in behind with
//! nothing that remembers it.

use std::sync::Arc;

use my_drive_ipc::{
    Event,
    types::{SignOutResult, SignOutStep, StatusReason, WhenStoreUnreachable},
};
use my_drive_secrets::{AccountKey, Availability, Error as StoreError};
use tracing::{debug, info, warn};
use zbus::names::OwnedUniqueName;

use crate::{
    account,
    cancel::{Cancel, either},
    errors::{self, missing_reason},
    file::{MAX_QUEUED, Pending},
    saving,
    shared::Shared,
};

/// A sign-out's id, caller and cancel flag.
#[derive(Debug, Clone)]
pub(crate) struct Attempt {
    pub(crate) id: String,
    pub(crate) caller: OwnedUniqueName,
    pub(crate) cancel: Cancel,
}

/// How a sign-out ended.
struct Outcome {
    result: SignOutResult,
    reason: Option<StatusReason>,
    details: Option<String>,
}

impl Outcome {
    fn of(result: SignOutResult) -> Self {
        Self {
            result,
            reason: None,
            details: None,
        }
    }
}

/// Runs the sign-out of `account` and reports how it ended. The caller marked the account as
/// signing out and stopped the sign-ins running for it.
pub(crate) async fn run(
    shared: Arc<Shared>,
    attempt: Attempt,
    account: String,
    when: WhenStoreUnreachable,
) {
    let outcome = sign_out(&shared, &attempt, &account, when).await;
    shared.with(|state| state.sign_outs.remove(&attempt.id));
    if outcome.result != SignOutResult::Ok {
        // The account stays as it was.
        shared.update(&account, |live| live.signing_out = false);
        account::start(&shared, &account, None);
    }
    info!(account = %account, result = ?outcome.result, "a sign-out ended");
    shared.emit(Event::SignOutProgress {
        to: attempt.caller,
        id: attempt.id,
        step: SignOutStep::Finished {
            result: outcome.result,
            reason: outcome.reason,
            details: outcome.details,
        },
    });
}

/// The record's position and the record, removed from the state; its state database is queued for
/// deletion and, with `queue`, so are its sign-in and the prompts left open for it.
fn remove(shared: &Shared, account: &str, queue: bool) -> Option<(usize, crate::shared::Live)> {
    shared.with(|state| {
        let index = state
            .accounts
            .iter()
            .position(|live| live.record.id == account)?;
        let live = state.accounts.remove(index);
        crate::file::queue_database(&mut state.pending_databases, account);
        if queue {
            Shared::queue_deletion(state, account, live.record.prompts.clone());
        }
        Some((index, live))
    })
}

/// Closes the state database of the removed account `live`, then lets the worker delete it. Called
/// once nothing can bring the account back.
fn delete_database(shared: &Arc<Shared>, live: &crate::shared::Live) {
    let (tree, shared_after) = (Arc::clone(&live.tree), Arc::clone(shared));
    let id = live.record.id.clone();
    shared.spawn(async move {
        tree.close(crate::tree::Closed::Removed).await;
        shared_after.with(|state| state.deletable_databases.push(id));
        shared_after.databases.notify_one();
    });
}

fn failed(what: &str, error: &str) -> Outcome {
    Outcome {
        result: SignOutResult::Failed,
        reason: None,
        details: Some(errors::sign_out_failed(what, error)),
    }
}

fn not_written(error: &crate::file::FileError) -> Outcome {
    failed("writing the account file", &my_drive_log::chain(error))
}

async fn sign_out(
    shared: &Arc<Shared>,
    attempt: &Attempt,
    account: &str,
    when: WhenStoreUnreachable,
) -> Outcome {
    account::stop(shared, account);
    if when == WhenStoreUnreachable::Defer {
        if shared.with(|state| state.pending_deletions.len() >= MAX_QUEUED) {
            return failed(
                "putting the sign-in on the list of those to delete later",
                "the list is full: the password store has not let my-drive delete thousands of \
                 sign-ins",
            );
        }
        let Some((index, live)) = remove(shared, account, true) else {
            return Outcome::of(SignOutResult::Ok);
        };
        if let Err(error) = shared.persist().await {
            shared.with(|state| {
                state
                    .pending_deletions
                    .retain(|queued| queued.account != account);
                state.pending_databases.retain(|queued| queued != account);
                state.accounts.insert(index.min(state.accounts.len()), live);
            });
            // Whatever the file holds after the failure, it gets the account back.
            shared.persist_until_written();
            return not_written(&error);
        }
        delete_database(shared, &live);
        shared.deletions.notify_one();
        shared.accounts_changed();
        debug!(account = %account, "an account was removed; its sign-in is queued for deletion");
        return Outcome::of(SignOutResult::Ok);
    }

    shared.with(|state| {
        if let Some(live) = state.live_mut(account) {
            live.record.pending = Some(Pending::SigningOut);
        }
    });
    let unmark = || async {
        shared.with(|state| {
            if let Some(live) = state.live_mut(account) {
                live.record.pending = None;
            }
        });
        // With the mark left in the file, the next start would finish the sign-out and take the
        // account's database too.
        if let Err(error) = shared.persist().await {
            warn!(error = %my_drive_log::chain(&error), "cannot take a sign-out back in the account file; trying again");
            shared.persist_until_written();
        }
    };
    if let Err(error) = shared.persist().await {
        unmark().await;
        return not_written(&error);
    }
    let Ok(key) = AccountKey::new(account) else {
        unmark().await;
        return Outcome::of(SignOutResult::Failed);
    };
    delete(shared, attempt, account, &key, unmark).await
}

/// Deletes the account's sign-in and, once it is gone, the account; asks the store to unlock or
/// open a keyring when it shows none. `unmark` removes the signing-out mark when it cannot.
async fn delete<F: Future<Output = ()>>(
    shared: &Arc<Shared>,
    attempt: &Attempt,
    account: &str,
    key: &AccountKey,
    unmark: impl FnOnce() -> F,
) -> Outcome {
    let store = &shared.env.store;
    let cancelled = || either(&attempt.cancel, &shared.stop);
    let _work = shared.user_work();
    let lock = shared.secret_lock(account);
    let guard = tokio::select! {
        guard = lock.lock() => guard,
        () = cancelled() => {
            unmark().await;
            return Outcome::of(SignOutResult::Cancelled);
        }
    };
    let mut outcome = Outcome::of(SignOutResult::KeyringStillLocked);
    for _ in 0..3 {
        // Before the deletion: what a service saved before it left the bus is found by it. No
        // other prompt can come up meanwhile, as storing takes the lock.
        let prompts = shared.with(|state| {
            let live = state.live(account);
            live.map(|live| live.record.prompts.clone())
        });
        let prompts = saving::left_open(shared, prompts.unwrap_or_default()).await;
        let error = match store.delete(key, cancelled()).await {
            Ok(found) => {
                debug!(account = %account, found, prompts = prompts.len(), "deleted an account's sign-in");
                shared.user_acted();
                let queue = found == 0 || !prompts.is_empty();
                shared.with(|state| {
                    if let Some(live) = state.live_mut(account) {
                        live.record.prompts = prompts;
                    }
                });
                // Removed before the lock is let go: see the module documentation.
                let removed = remove(shared, account, queue);
                drop(guard);
                drop(lock);
                // Should this write fail, the file still marks the account as signing out, and
                // the next start finishes it.
                shared.persist_or_log().await;
                shared.release_secret_lock(account);
                if let Some((_, live)) = removed {
                    delete_database(shared, &live);
                }
                if queue {
                    shared.deletions.notify_one();
                }
                shared.accounts_changed();
                return Outcome::of(SignOutResult::Ok);
            }
            Err(error) => error,
        };
        let open = match error {
            StoreError::Locked => true,
            // Nothing found and no keyring open: it may hold the sign-in.
            StoreError::NoKeyring => match store.availability().await {
                Ok(Availability::NoKeyring | Availability::Locked) => true,
                // Opened meanwhile: delete again.
                Ok(Availability::Unlocked) => continue,
                Ok(Availability::NoDefaultKeyring) => {
                    outcome = Outcome::of(SignOutResult::NoDefaultKeyring);
                    break;
                }
                Err(error) => {
                    outcome = store_outcome(&error);
                    break;
                }
            },
            error => {
                outcome = store_outcome(&error);
                break;
            }
        };
        if open {
            shared.emit(Event::SignOutProgress {
                to: attempt.caller.clone(),
                id: attempt.id.clone(),
                step: SignOutStep::WaitingForKeyring,
            });
            match store.unlock(cancelled()).await {
                Ok(_) => shared.user_acted(),
                Err(error) => {
                    outcome = store_outcome(&error);
                    break;
                }
            }
        }
    }
    drop(guard);
    unmark().await;
    outcome
}

/// What a store error means for a sign-out with `refuse`.
fn store_outcome(error: &StoreError) -> Outcome {
    match error {
        StoreError::Cancelled => Outcome::of(SignOutResult::Cancelled),
        StoreError::Dismissed | StoreError::Locked | StoreError::NoKeyring => {
            Outcome::of(SignOutResult::KeyringStillLocked)
        }
        other => Outcome {
            result: SignOutResult::NoSecretStore,
            // A deletion needs no encryption: a store that has none cannot be "not running".
            reason: Some(match missing_reason(other) {
                StatusReason::NotRunning => StatusReason::NotRunning,
                _ => StatusReason::NotAnswering,
            }),
            details: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_errors_become_the_four_sentences() {
        assert_eq!(
            store_outcome(&StoreError::Cancelled).result,
            SignOutResult::Cancelled
        );
        assert_eq!(
            store_outcome(&StoreError::Dismissed).result,
            SignOutResult::KeyringStillLocked
        );
        // No keyring open is never "no default keyring": that is asked of the store itself.
        assert_eq!(
            store_outcome(&StoreError::NoKeyring).result,
            SignOutResult::KeyringStillLocked
        );
        let missing = store_outcome(&StoreError::TimedOut);
        assert_eq!(missing.result, SignOutResult::NoSecretStore);
        assert_eq!(missing.reason, Some(StatusReason::NotAnswering));
        let missing = store_outcome(&StoreError::Protocol("x"));
        assert_eq!(missing.reason, Some(StatusReason::NotAnswering));
    }
}
