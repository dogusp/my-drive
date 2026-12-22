//! Waiting for the password store to come back, for the work the user did not start (an
//! account's task, the writer of rotated sign-ins, the deletion worker). None of it ever shows
//! a prompt: a locked keyring is waited for, not unlocked, and a change that needs the user's
//! permission waits until the user deals with the store themselves (ARCHITECTURE §8).
//!
//! Each round of that work takes a [`Before`] first, then asks the store, then waits with it: a
//! change that comes between the store's answer and the wait ends the wait at once, instead of
//! being missed.

use std::time::Duration;

use my_drive_secrets::{Availability, Error as StoreError, StoreChanges};
use tokio::sync::watch;

use crate::shared::Shared;

/// What to wait for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoreWait {
    /// The keyring unlocked.
    Unlocked,
    /// Anything about the service: a keyring created or opened, a service started, quit or
    /// replaced. For no service, no keyring, no default one, and a service that does not
    /// answer.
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

/// How often a locked keyring is looked at when the service sends no signal: a backstop for
/// services that do not announce an unlock.
const LOOK_AGAIN: Duration = Duration::from_secs(30);

/// The user's own dealings with the password store since this was made.
#[derive(Debug)]
pub(crate) struct UserActions(pub(crate) watch::Receiver<u64>);

impl UserActions {
    /// Whether there was one since the last call or [`UserActions::next`]; it counts once.
    pub(crate) fn take(&mut self) -> bool {
        let any = self.0.has_changed().unwrap_or(false);
        if any {
            // Only then, so one that comes just now is not lost.
            self.0.mark_unchanged();
        }
        any
    }

    /// Waits for one; at once when there was one already.
    pub(crate) async fn next(&mut self) {
        // An error means the core is gone: nothing will ever come.
        if self.0.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Where the store's changes and the user's actions stood before the store was asked.
#[derive(Debug)]
pub(crate) struct Before {
    /// `None` when the store cannot be watched: then only time ends a wait.
    pub(crate) changes: Option<StoreChanges>,
    pub(crate) user: UserActions,
}

impl Before {
    /// Waits for `what`, or `delay` at most (but for [`StoreWait::Unlocked`], which looks again
    /// every 30 seconds, and [`StoreWait::UserAction`], which only the user ends); returns when
    /// it may be worth trying again. `stop` ends the wait (the caller sees its own flag).
    pub(crate) async fn wait(
        &mut self,
        shared: &Shared,
        what: StoreWait,
        delay: Duration,
        stop: impl Future<Output = ()> + Send,
    ) {
        let settle = SETTLE.min(shared.env.timing.retry_min);
        let changes = &mut self.changes;
        let any_change = async {
            if let Some(changes) = changes.as_mut()
                && changes.next().await.is_ok()
            {
                tokio::time::sleep(settle).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let event = async {
            match what {
                StoreWait::UserAction => self.user.next().await,
                StoreWait::Time => tokio::time::sleep(delay).await,
                StoreWait::Change => tokio::select! {
                    () = any_change => {}
                    () = tokio::time::sleep(delay) => {}
                },
                StoreWait::Unlocked => tokio::select! {
                    () = any_change => {}
                    () = unlocked(shared, delay) => {}
                },
            }
        };
        tokio::select! {
            () = event => {}
            () = stop => {}
        }
    }
}

/// Waits until the store says it is unlocked, looking every [`LOOK_AGAIN`]. A store that says so
/// from the start contradicts the "locked" it just answered: asking it again at once would
/// spin, so that is waited out (`delay`, which doubles).
async fn unlocked(shared: &Shared, delay: Duration) {
    let is_unlocked = async || {
        matches!(
            shared.env.store.availability().await,
            Ok(Availability::Unlocked)
        )
    };
    if is_unlocked().await {
        tokio::time::sleep(delay).await;
        return;
    }
    loop {
        tokio::time::sleep(LOOK_AGAIN.min(shared.env.timing.retry_max)).await;
        if is_unlocked().await {
            return;
        }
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
        StoreError::NoService(_)
        | StoreError::NoKeyring
        | StoreError::ServiceVanished(_)
        | StoreError::TimedOut => StoreWait::Change,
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
