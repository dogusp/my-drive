//! The account's state database, shared by the change feed and the engines of its roots.

use std::sync::{Mutex, MutexGuard, PoisonError};

use my_drive_state::Store;

/// One account's [`Store`] behind a lock, and whose turn it is to talk with the drive about what is
/// in it.
#[derive(Debug)]
pub struct Database {
    store: Mutex<Store>,
    turn: tokio::sync::Mutex<()>,
}

/// While this is held no page of the change feed is applied.
#[derive(Debug)]
pub struct FeedTurn<'a> {
    _turn: tokio::sync::MutexGuard<'a, ()>,
}

impl Database {
    /// Shares `store`.
    #[must_use]
    pub fn new(store: Store) -> Self {
        Self {
            store: Mutex::new(store),
            turn: tokio::sync::Mutex::new(()),
        }
    }

    /// The database, for one short piece of work. **This blocks**, on the disk too: from async code
    /// use it in `spawn_blocking`.
    pub fn store(&self) -> MutexGuard<'_, Store> {
        // Every write is a transaction of its own, so a panic left nothing half done.
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The change feed holds this from before it asks for a page until that page is applied; the
    /// engine from before it asks about an item until the answer is recorded. An answer older than
    /// a page applied since would not be used.
    pub async fn feed_turn(&self) -> FeedTurn<'_> {
        FeedTurn {
            _turn: self.turn.lock().await,
        }
    }

    /// The store again, once nobody else has this.
    #[must_use]
    pub fn into_store(self) -> Store {
        self.store
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner)
    }
}
