//! Waiting for the password store to come back, for the work the user did not start (an
//! account's task, the writer of rotated sign-ins, the deletion worker). None of it ever shows
//! a prompt: a locked keyring is waited for, not unlocked, and a change that needs the user's
//! permission waits until the user deals with the store themselves (ARCHITECTURE §8).

use std::time::Duration;

use my_drive_secrets::Error as StoreError;

use crate::shared::Shared;

/// What to wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreWait {
    /// The default keyring unlocked (or the service replaced).
    Unlocked,
    /// A Secret Service started.
    Service,
    /// Anything about the service: a keyring created or opened, a service started, quit or
    /// replaced. For no keyring, no default one, and a service that does not answer.
    Change,
    /// The user's next own dealing with the store (an unlock they asked for, a sign-in or
    /// sign-out that reached the store): for a change the store wants a prompt for.
    UserAction,
    /// Nothing but time.
    Time,
}

/// How long a change settles before it is looked at: services send a burst of signals for one
/// change, and a chatty one must not make the daemon read the store in a loop.
const SETTLE: Duration = Duration::from_secs(1);

/// Waits for `what`, or `delay` at most; returns when it may be worth trying again. `stop` ends
/// the wait (the caller sees its own flag).
pub(crate) async fn wait_for_store(
    shared: &Shared,
    what: StoreWait,
    delay: Duration,
    stop: impl Future<Output = ()> + Send,
) {
    let store = &shared.env.store;
    let user_action = shared.next_user_action();
    let event = async {
        let waited = match what {
            StoreWait::Unlocked => store.wait_until_unlocked(std::future::pending()).await,
            StoreWait::Service => store.wait_for_service(std::future::pending()).await,
            StoreWait::Change => {
                let changed = store.wait_for_change(std::future::pending()).await;
                if changed.is_ok() {
                    tokio::time::sleep(SETTLE.min(shared.env.timing.retry_min)).await;
                }
                changed
            }
            StoreWait::UserAction => {
                // The user's action is the event; time alone never ends this wait.
                user_action.await;
                return;
            }
            StoreWait::Time => Err(StoreError::TimedOut),
        };
        match waited {
            // Done, or the service quit or was replaced: the new one may answer at once.
            Ok(()) | Err(StoreError::ServiceVanished(_)) => {}
            Err(StoreError::NoService(_)) => {
                if store
                    .wait_for_service(std::future::pending())
                    .await
                    .is_err()
                {
                    tokio::time::sleep(delay).await;
                }
            }
            // No keyring to wait on (closed, not created yet): any change of the service, or
            // the doubling wait.
            Err(StoreError::NoKeyring) => {
                let changed = async {
                    if store.wait_for_change(std::future::pending()).await.is_err() {
                        tokio::time::sleep(delay).await;
                    }
                };
                tokio::select! {
                    () = changed => {}
                    () = tokio::time::sleep(delay) => {}
                }
            }
            // The wait itself failed (a bus error): look again later.
            Err(_) => tokio::time::sleep(delay).await,
        }
    };
    tokio::select! {
        () = event => {}
        // A wait for any change is kept short of forever, in case a service sends no signal.
        () = tokio::time::sleep(delay), if what == StoreWait::Change => {}
        () = stop => {}
    }
}

/// The wait after `failures` failures in a row: `retry_min`, doubling up to `retry_max`.
pub(crate) fn backoff(shared: &Shared, failures: u32) -> Duration {
    let timing = shared.env.timing;
    timing
        .retry_min
        .saturating_mul(2_u32.saturating_pow(failures.min(16)))
        .min(timing.retry_max)
}

/// What a store error a background deletion or write met makes it wait for.
pub(crate) fn after_error(error: &StoreError) -> StoreWait {
    match error {
        StoreError::Locked => StoreWait::Unlocked,
        StoreError::PromptNeeded | StoreError::Dismissed => StoreWait::UserAction,
        StoreError::NoService(_) => StoreWait::Service,
        StoreError::NoKeyring | StoreError::ServiceVanished(_) | StoreError::TimedOut => {
            StoreWait::Change
        }
        _ => StoreWait::Time,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_work_never_waits_on_a_prompt_by_itself() {
        assert_eq!(after_error(&StoreError::Locked), StoreWait::Unlocked);
        assert_eq!(
            after_error(&StoreError::PromptNeeded),
            StoreWait::UserAction
        );
        assert_eq!(after_error(&StoreError::Dismissed), StoreWait::UserAction);
        assert_eq!(after_error(&StoreError::NoKeyring), StoreWait::Change);
        assert_eq!(
            after_error(&StoreError::ServiceVanished(None)),
            StoreWait::Change
        );
        assert_eq!(after_error(&StoreError::Protocol("x")), StoreWait::Time);
    }
}
