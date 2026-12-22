//! Saving a sign-in when the password store may ask the user first, and remembering the prompts
//! nobody waits for any more.
//!
//! A prompt the store showed is never closed by my-drive (ARCHITECTURE §8), so one left behind by
//! a cancelled sign-in, a sign-out or the end of the daemon can still be accepted, and the store
//! then saves the sign-in, maybe long after the account was signed out and its sign-in deleted.
//! So every prompt is counted on the account's record, and the account file written, before the
//! user can see it; it is taken off once the store says it was answered, and when the service that
//! showed it left the bus ([`left_open`]). What is left when the account goes is queued with its
//! sign-in, which is then deleted again until no prompt can save another one
//! ([`crate::deletions`]; decided 2026-12-22).

use std::sync::{Mutex, PoisonError};

use my_drive_secrets::{AccountKey, Error as StoreError, ItemLabel, PromptOwner, SecretString};
use tracing::debug;

use crate::{
    file::LeftPrompts,
    shared::{Shared, State},
};

/// Stores `token` as account `id`'s sign-in under `key`, with a prompt when the store wants one.
/// The caller holds the account's secret lock.
pub(crate) async fn store(
    shared: &Shared,
    id: &str,
    key: &AccountKey,
    label: &ItemLabel,
    token: &SecretString,
    cancel: impl Future<Output = ()>,
) -> Result<(), StoreError> {
    let asked: Mutex<Option<PromptOwner>> = Mutex::new(None);
    let before_prompt = |owner: PromptOwner| {
        *asked.lock().unwrap_or_else(PoisonError::into_inner) = Some(owner.clone());
        opened(shared, id, owner)
    };
    let result = shared
        .env
        .store
        .store_telling(key, label, token, before_prompt, cancel)
        .await;
    let asked = asked.into_inner().unwrap_or_else(PoisonError::into_inner);
    if let Some(owner) = asked
        && matches!(result, Ok(()) | Err(StoreError::Dismissed))
    {
        shared.with(|state| {
            if let Some(prompts) = prompts_of(state, id) {
                LeftPrompts::answered(prompts, &owner);
            }
        });
        // Not written down, it only makes a later sign-out look for longer than it needs to.
        shared.persist_or_log().await;
    }
    result
}

/// Counts a prompt `owner` is about to show for account `id`, in memory and in the file.
async fn opened(shared: &Shared, id: &str, owner: PromptOwner) {
    let known = shared.with(|state| prompts_of(state, id).cloned().unwrap_or_default());
    let mut prompts = left_open(shared, known).await;
    LeftPrompts::opened(&mut prompts, &owner);
    shared.with(|state| {
        if let Some(known) = prompts_of(state, id) {
            *known = prompts;
        }
    });
    // When it cannot be written (a full disk), the daemon still knows of it as long as it runs.
    shared.persist_or_log().await;
}

/// Where the prompts of account `id` are kept: on its record, or with its queued sign-in when
/// the account was removed.
fn prompts_of<'a>(state: &'a mut State, id: &str) -> Option<&'a mut Vec<LeftPrompts>> {
    if let Some(at) = state.accounts.iter().position(|live| live.record.id == id) {
        return Some(&mut state.accounts[at].record.prompts);
    }
    state
        .pending_deletions
        .iter_mut()
        .find(|entry| entry.account == id)
        .map(|entry| &mut entry.prompts)
}

/// Those of `prompts` the user may still answer: their service is still on the bus. When the bus
/// cannot tell, they may.
pub(crate) async fn left_open(shared: &Shared, prompts: Vec<LeftPrompts>) -> Vec<LeftPrompts> {
    let mut open = Vec::with_capacity(prompts.len());
    for left in prompts {
        let Some(owner) = left.owner() else {
            continue;
        };
        match shared.env.store.may_still_ask(&owner).await {
            Ok(false) => {
                debug!(
                    "the password store that left a prompt open is gone, and the prompt with it"
                );
            }
            Ok(true) => open.push(left),
            Err(error) => {
                debug!(%error, "cannot tell whether a prompt is still open");
                open.push(left);
            }
        }
    }
    open
}
