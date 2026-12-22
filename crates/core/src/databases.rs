//! The queue of state databases to delete: those of accounts that were removed (`file`, "The
//! queue of state databases to delete"). They hold the names of the user's files, so none is left
//! behind: an entry leaves the queue only once everything of the account's is deleted, and the
//! queue is in the account file, so a crash or a full disk only delays it. The one exception is a
//! file that proves to be another account's or another program's: it is left alone for good.
//!
//! Only queued databases are ever deleted. A database no account is known for is left alone: the
//! account file may have been set aside as unreadable, and be put back. And one queued by a sign-out
//! is deleted only once the account file says that the account is gone: until then a failed write
//! may bring the account back, and it needs its database.

use std::sync::Arc;

use my_drive_log::chain;
use my_drive_state::{AccountKey, Error as StateError, Store};
use tracing::{debug, warn};

use crate::{shared::Shared, tree, waiting::backoff};

/// Works through the queue until the daemon stops.
pub(crate) async fn run(shared: Arc<Shared>) {
    let mut failures = 0_u32;
    loop {
        let failed = pass(&shared).await;
        let wait = async {
            if failed {
                tokio::time::sleep(backoff(&shared, failures)).await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = shared.databases.notified() => {}
            () = wait => {}
            () = shared.stop.cancelled() => return,
        }
        failures = if failed {
            failures.saturating_add(1)
        } else {
            0
        };
    }
}

/// Tries every entry once; whether one is left.
async fn pass(shared: &Shared) -> bool {
    let queue = shared.with(|state| state.deletable_databases.clone());
    let mut failed = false;
    let mut done = Vec::new();
    for id in queue {
        if shared.stop.is_cancelled() {
            return false;
        }
        let folder = tree::folder(shared);
        let account = id.clone();
        let deleted = tokio::task::spawn_blocking(move || match AccountKey::new(&account) {
            Ok(key) => match Store::delete(&folder, &key) {
                // Not the account's file at all, whatever its name: it stays, and will not be
                // another one later, so trying again would never end.
                Err(error @ (StateError::OtherAccount { .. } | StateError::Foreign { .. })) => {
                    warn!(%account, error = %chain(&error), "what has the name of a removed account's state database is not its own; it is left alone");
                    Ok(false)
                }
                deleted => deleted.map(|()| true).map_err(|error| {
                    let busy = matches!(error, StateError::InUse { .. });
                    (busy, chain(&error))
                }),
            },
            // The queue holds only account ids, which are keys.
            Err(_) => Ok(false),
        })
        .await
        .unwrap_or_else(|error| Err((false, error.to_string())));
        match deleted {
            Ok(deleted) => {
                if deleted {
                    debug!(account = %id, "deleted the state database of a removed account");
                }
                done.push(id);
            }
            Err((busy, error)) => {
                if busy {
                    debug!(account = %id, "a removed account's state database is still in use");
                } else {
                    warn!(account = %id, %error, "cannot delete the state database of a removed account yet; trying again later");
                }
                failed = true;
            }
        }
    }
    if !done.is_empty() {
        shared.with(|state| {
            state.pending_databases.retain(|id| !done.contains(id));
            state.deletable_databases.retain(|id| !done.contains(id));
        });
        // Should this fail, the next start deletes what is not there, which succeeds.
        shared.persist_or_log().await;
    }
    failed
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "a panic is how a test fails"
)]
mod tests {
    use super::*;

    struct NoBrowser;

    impl crate::OpenBrowser for NoBrowser {
        fn open<'a>(&'a self, _: &'a str) -> my_drive_ipc::BoxFuture<'a, bool> {
            Box::pin(std::future::ready(false))
        }
    }

    /// A daemon's shared state over an empty folder.
    async fn shared(bus: &my_drive_test_bus::TestBus, folder: &std::path::Path) -> Arc<Shared> {
        let env = crate::Environment {
            store: my_drive_secrets::SecretStore::new(bus.connect().await.unwrap()),
            browser: Arc::new(NoBrowser),
            microsoft: Arc::new(crate::MicrosoftOnline),
            state_folder: folder.to_owned(),
            timing: crate::Timing::default(),
        };
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        Arc::new(Shared::new(
            env,
            crate::file::AccountFile::new(folder.to_owned()),
            crate::file::Stored::default(),
            None,
            events,
        ))
    }

    /// A sign-out whose write is still under way, and may fail, keeps its account's database,
    /// even when the worker comes by for another entry.
    #[tokio::test]
    async fn a_database_is_deleted_only_once_it_is_let_go() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let folder = tempfile::tempdir().unwrap();
        let shared = shared(&bus, folder.path()).await;
        let id = crate::file::tests::record(1).id;
        let key = AccountKey::new(&id).unwrap();
        let databases = tree::folder(&shared);
        let store = Store::open(&databases, &key, None).unwrap().store;
        store.close().unwrap();
        let database = databases.join(format!("{id}.sqlite3"));
        assert!(database.exists());

        shared.with(|state| crate::file::queue_database(&mut state.pending_databases, &id));
        assert!(!pass(&shared).await);
        assert!(database.exists());
        assert_eq!(shared.with(|state| state.pending_databases.len()), 1);

        shared.with(|state| state.deletable_databases.push(id.clone()));
        assert!(!pass(&shared).await);
        assert!(!database.exists());
        assert!(shared.with(|state| {
            state.pending_databases.is_empty() && state.deletable_databases.is_empty()
        }));
    }

    /// A file that is not the account's never becomes it: it stays, and the queue goes on
    /// without it.
    #[tokio::test]
    async fn a_file_that_is_not_the_accounts_is_let_go() {
        let bus = my_drive_test_bus::TestBus::builder().start_or_fail();
        let folder = tempfile::tempdir().unwrap();
        let shared = shared(&bus, folder.path()).await;
        let databases = tree::folder(&shared);
        let [other, renamed, foreign] = [1, 2, 3].map(|n| crate::file::tests::record(n).id);
        let file = |id: &str| databases.join(format!("{id}.sqlite3"));
        let key = AccountKey::new(&other).unwrap();
        let store = Store::open(&databases, &key, None).unwrap().store;
        store.close().unwrap();
        let whole = std::fs::read(file(&other)).unwrap();
        std::fs::write(file(&renamed), &whole).unwrap();
        // The application id, at its place in SQLite's header.
        let mut theirs = whole;
        theirs[68..72].copy_from_slice(&42_u32.to_be_bytes());
        std::fs::write(file(&foreign), &theirs).unwrap();

        shared.with(|state| {
            state.deletable_databases = vec![renamed.clone(), foreign.clone(), other.clone()];
            state
                .pending_databases
                .clone_from(&state.deletable_databases);
        });
        assert!(!pass(&shared).await, "nothing is tried again");
        assert!(file(&renamed).exists() && file(&foreign).exists());
        assert!(!file(&other).exists());
        assert!(shared.with(|state| {
            state.pending_databases.is_empty() && state.deletable_databases.is_empty()
        }));
    }
}
