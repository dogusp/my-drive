//! Cancelling a sign-in attempt from outside (the window's **Cancel**, a sign-out, the daemon
//! stopping).

use std::sync::Arc;

use tokio::sync::watch;

/// Cancels the sign-in attempt it came from. Cloning gives another handle to the same attempt;
/// cancelling twice, or after the attempt ended, does nothing.
#[derive(Clone, Debug)]
pub struct CancelHandle {
    sender: Arc<watch::Sender<bool>>,
}

impl CancelHandle {
    /// Stops the attempt: its `finish` returns [`Error::Aborted`](crate::Error::Aborted), the
    /// loopback listener closes, and tokens that arrive afterwards are dropped (zeroised).
    pub fn cancel(&self) {
        self.sender.send_replace(true);
    }

    /// Whether [`cancel`](Self::cancel) was called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.sender.borrow()
    }
}

/// The attempt's side: waits for a cancellation.
#[derive(Debug)]
pub(crate) struct CancelWaiter {
    receiver: watch::Receiver<bool>,
    /// Keeps the channel open while the attempt runs, even when the caller dropped every handle.
    _sender: Arc<watch::Sender<bool>>,
}

impl CancelWaiter {
    /// Returns once the attempt is cancelled; never, if it is not.
    pub(crate) async fn cancelled(&mut self) {
        if self
            .receiver
            .wait_for(|cancelled| *cancelled)
            .await
            .is_err()
        {
            std::future::pending::<()>().await;
        }
    }
}

/// A new handle and its waiter.
pub(crate) fn cancel_pair() -> (CancelHandle, CancelWaiter) {
    let (sender, receiver) = watch::channel(false);
    let sender = Arc::new(sender);
    (
        CancelHandle {
            sender: Arc::clone(&sender),
        },
        CancelWaiter {
            receiver,
            _sender: sender,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[tokio::test]
    async fn cancelling_wakes_the_waiter_once_and_for_all() {
        let (handle, mut waiter) = cancel_pair();
        assert!(!handle.is_cancelled());
        let other = handle.clone();
        other.cancel();
        other.cancel();
        assert!(handle.is_cancelled());
        tokio::time::timeout(Duration::from_secs(5), waiter.cancelled())
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), waiter.cancelled())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn dropped_handles_never_cancel() {
        let (handle, mut waiter) = cancel_pair();
        drop(handle);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), waiter.cancelled())
                .await
                .is_err()
        );
    }
}
