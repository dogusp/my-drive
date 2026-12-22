//! The queue of sign-ins to delete from the password store (DESIGN §9.4, "Remove anyway"):
//! sign-ins of accounts removed while the store could not be reached or showed none, of
//! additions and sign-outs cut short, and of sign-ins cancelled while the store was saving them.
//! The queue is in the account file, so it survives restarts; the worker works through it
//! whenever the store answers: at start, when an entry is added, when anything about the store
//! changes (a keyring unlocked or opened, a Secret Service started), after the user's own
//! **Unlock**, and after a wait for other failures. Every pass tries every entry, so one that
//! cannot be deleted never holds up the others.
//!
//! # When an entry ends
//!
//! In one way: its sign-in was found and deleted, at a moment when no prompt could still save
//! another one. No entry ends because of its age, nor because nothing is found (decided
//! 2026-12-22):
//!
//! - Finding nothing proves nothing: the keyring holding the sign-in may be closed while another
//!   one is the default (a KeePassXC database, a KWallet wallet), and the store does not say so.
//! - Nor does time make a hidden sign-in harmless. Microsoft documents 90 days without use as the
//!   end of a refresh token for its organisations' accounts, gives no figure for personal ones,
//!   and calls the lifetime for apps like this one unspecified
//!   (<https://learn.microsoft.com/entra/identity-platform/refresh-tokens#token-lifetime>,
//!   <https://learn.microsoft.com/entra/identity-platform/v2-oauth2-auth-code-flow>).
//! - An entry costs one search of the store now and then and a line in the file, and the queue is
//!   bounded ([`crate::file::MAX_QUEUED`]): keeping one for good is cheaper than losing track of a
//!   sign-in that still works.
//! - A sign-in deleted while the store may still have a prompt open that saves another
//!   ([`crate::saving`]) keeps its entry. Such a prompt is over for certain once the service that
//!   showed it left the bus, at the latest when the user logs out; whether it is still there is
//!   asked before each deletion, so what it saved until then is found by that one or the next.
//!   When nothing more is found after that, the entry stays, like any other.
//!
//! # Prompts
//!
//! The worker never prompts by itself: a locked keyring is waited for, not unlocked; when the
//! store asks to show a prompt to allow a deletion, the worker waits for the user's next own
//! dealing with the store (an unlock they asked for, a sign-in or sign-out) and only then lets
//! the prompts show, one after another, until the user dismisses one. A new entry ends the wait
//! for an open prompt, and so does everything the user starts with the store themselves (a
//! sign-in, a sign-out, an **Unlock**): the store shows one prompt at a time, so it would wait
//! behind a window the user left ([`Shared::user_work`]). No prompt opens while such work runs.

use std::{collections::HashSet, sync::Arc};

use my_drive_log::chain;
use my_drive_secrets::{AccountKey, Error as StoreError};
use tracing::{debug, warn};

use crate::{
    saving,
    shared::Shared,
    waiting::{StoreWait, after_error, backoff},
};

/// What a pass left in the queue, and so what to wait for.
#[derive(Debug, Default)]
struct Left {
    /// Something is behind a lock.
    locked: bool,
    /// Something failed in a way time may change.
    failed: bool,
    /// These can only be deleted with a prompt.
    prompts: Vec<String>,
}

/// How one deletion went.
enum Tried {
    /// The entry left the queue.
    Done,
    /// It stays, and there is nothing to do for it now: nothing of it was found, or what was is
    /// deleted and a prompt may still save another.
    Waits,
    /// It stays.
    Failed(StoreError),
    /// The deletion was cancelled: the daemon stops, or something new came up.
    Cancelled,
}

/// Works through the queue until the daemon stops.
pub(crate) async fn run(shared: Arc<Shared>) {
    let mut failures = 0_u32;
    // The user just dealt with the store after a prompt was needed: prompts may show.
    let mut may_prompt = false;
    // Entries whose prompt was let go of for something new: not shown again before the user's
    // next dealing with the store.
    let mut let_go = HashSet::new();
    // Entries the store did not answer for in time are tried last, so they hold up nothing.
    let mut slow = HashSet::new();
    // One for as long as the worker runs: an action between two passes is seen by the next.
    let mut user = shared.user_actions();
    loop {
        if user.take() {
            may_prompt = true;
            let_go.clear();
        }
        // Before the store is asked, so nothing that changes meanwhile is missed.
        let mut before = shared.before();
        let Some(mut left) = pass(&shared, &mut slow).await else {
            return;
        };
        if may_prompt && !left.prompts.is_empty() {
            // Something new since the pass began is tried before any prompt opens, and the user's
            // own work with the store is waited for.
            let user_works = shared.user_works();
            tokio::select! {
                biased;
                () = shared.stop.cancelled() => return,
                () = shared.deletions.notified() => continue,
                () = std::future::ready(()), if !user_works => {}
                () = shared.user_work_ends() => continue,
            }
            match prompt(&shared, &mut left, &let_go).await {
                Prompted::Ended => {}
                Prompted::Interrupted(id) => {
                    let_go.insert(id);
                    continue;
                }
                Prompted::Stopped => return,
            }
        }
        may_prompt = false;
        if shared.with(|state| state.pending_deletions.is_empty()) {
            failures = 0;
            // An action while there is nothing to delete allows nothing later.
            tokio::select! {
                biased;
                () = shared.stop.cancelled() => return,
                () = shared.deletions.notified() => continue,
                () = user.next() => continue,
            }
        }
        // Nothing found, or a prompt needed: only a change of the store or the user helps, and
        // a look now and then for a store that announces nothing.
        let (what, delay) = if left.locked || left.failed {
            let delay = backoff(&shared, failures);
            failures = failures.saturating_add(1);
            let what = if left.locked && !left.failed {
                StoreWait::Unlocked
            } else {
                StoreWait::Change
            };
            (what, delay)
        } else {
            failures = 0;
            (StoreWait::Change, shared.env.timing.retry_max)
        };
        tokio::select! {
            () = shared.deletions.notified() => {}
            // Also when nothing needed a prompt: behind a lock the user just opened, it may now.
            () = user.next() => {
                may_prompt = true;
                let_go.clear();
            }
            () = before.wait(&shared, what, delay, std::future::pending()) => {}
            () = shared.stop.cancelled() => return,
        }
    }
}

/// Tries every entry once, without a prompt; `None` when the daemon stops.
async fn pass(shared: &Shared, slow: &mut HashSet<String>) -> Option<Left> {
    let mut queue: Vec<String> = shared.with(|state| {
        state
            .pending_deletions
            .iter()
            .map(|entry| entry.account.clone())
            .collect()
    });
    slow.retain(|id| queue.contains(id));
    queue.sort_by_key(|id| slow.contains(id));
    let mut left = Left::default();
    let mut changed = false;
    for id in queue {
        match try_one(shared, &id, false).await {
            Tried::Done => {
                slow.remove(&id);
                changed = true;
            }
            Tried::Waits => {}
            Tried::Cancelled => return None,
            Tried::Failed(error) => {
                match after_error(&error) {
                    StoreWait::Unlocked => left.locked = true,
                    StoreWait::UserAction => left.prompts.push(id),
                    StoreWait::Change => {
                        // The service itself is gone or does not answer: the rest would meet
                        // the same, each after its own time limit.
                        debug!(error = %chain(&error), "queued sign-ins wait for the password store");
                        left.failed = true;
                        if matches!(error, StoreError::TimedOut) {
                            slow.insert(id);
                        }
                        if !matches!(error, StoreError::NoKeyring) {
                            break;
                        }
                    }
                    StoreWait::Time => {
                        warn!(account = %id, error = %chain(&error), "cannot delete a queued sign-in yet; trying again later");
                        left.failed = true;
                    }
                }
            }
        }
    }
    if changed {
        shared.persist_or_log().await;
    }
    Some(left)
}

/// How the deletions that need a prompt went.
enum Prompted {
    /// All were asked for, or the user dismissed one.
    Ended,
    /// A new entry or work of the user's own came while the prompt for this entry was open.
    Interrupted(String),
    /// The daemon stops.
    Stopped,
}

/// Deletes the entries that need a prompt, but those of `let_go`, showing them one after
/// another; what is left of them stays in `left`.
async fn prompt(shared: &Shared, left: &mut Left, let_go: &HashSet<String>) -> Prompted {
    let mut changed = false;
    let mut ended = Prompted::Ended;
    for id in left.prompts.clone() {
        if let_go.contains(&id) {
            continue;
        }
        match try_one(shared, &id, true).await {
            Tried::Done => changed = true,
            Tried::Waits => {}
            Tried::Cancelled => {
                ended = if shared.stop.is_cancelled() {
                    Prompted::Stopped
                } else {
                    Prompted::Interrupted(id)
                };
                break;
            }
            Tried::Failed(StoreError::Dismissed) => {
                debug!(
                    "the user refused to have a queued sign-in deleted; asking again after their next dealing with the store"
                );
                break;
            }
            Tried::Failed(error) => {
                warn!(account = %id, error = %chain(&error), "cannot delete a queued sign-in yet; trying again later");
                left.failed = true;
            }
        }
        left.prompts.retain(|other| *other != id);
    }
    if changed {
        shared.persist_or_log().await;
    }
    ended
}

/// Deletes the sign-in of entry `id`, and takes the entry out of the queue when it is done with.
/// Only a call that may show a prompt ends early for a new entry or work of the user's own.
async fn try_one(shared: &Shared, id: &str, may_prompt: bool) -> Tried {
    let store = &shared.env.store;
    let forget = |shared: &Shared| {
        shared.with(|state| state.pending_deletions.retain(|entry| entry.account != id));
        shared.release_secret_lock(id);
    };
    let Ok(key) = AccountKey::new(id) else {
        // Only ids are queued, and an id is a valid key: drop what is not.
        forget(shared);
        return Tried::Done;
    };
    let mut open = Vec::new();
    let result = {
        let lock = shared.secret_lock(id);
        let _guard = tokio::select! {
            guard = lock.lock() => guard,
            () = shared.stop.cancelled() => return Tried::Cancelled,
        };
        // Before the deletion, which finds what the services now gone saved.
        let prompts = shared.with(|state| {
            let mut queued = state.pending_deletions.iter();
            queued
                .find(|entry| entry.account == id)
                .map(|entry| entry.prompts.clone())
        });
        if let Some(prompts) = prompts.filter(|prompts| !prompts.is_empty()) {
            open = saving::left_open(shared, prompts.clone()).await;
            // Those that are over need not be asked about again.
            shared.with(|state| {
                let mut queued = state.pending_deletions.iter_mut();
                if let Some(entry) = queued.find(|entry| entry.account == id) {
                    entry
                        .prompts
                        .retain(|left| open.contains(left) || !prompts.contains(left));
                }
            });
        }
        if may_prompt {
            let interrupted = async {
                tokio::select! {
                    () = shared.stop.cancelled() => {}
                    () = shared.deletions.notified() => {}
                    () = shared.user_work_begins() => {}
                }
            };
            store.delete(&key, interrupted).await
        } else {
            store
                .delete_without_prompt(&key, shared.stop.cancelled())
                .await
        }
    };
    match result {
        Ok(0) => Tried::Waits,
        Ok(found) if !open.is_empty() => {
            debug!(account = %id, found, "deleted a queued sign-in; the password store may still save another");
            Tried::Waits
        }
        Ok(found) => {
            debug!(account = %id, found, "deleted a queued sign-in");
            forget(shared);
            Tried::Done
        }
        Err(StoreError::Cancelled) => Tried::Cancelled,
        Err(error) => Tried::Failed(error),
    }
}
