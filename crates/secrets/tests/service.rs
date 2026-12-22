//! `SecretStore` against a programmable Secret Service on a private bus (`support`): the
//! behaviours of other services that GNOME Keyring cannot show. KeePassXC hides a locked
//! database, KWallet and the spec allow items locked one by one, some services unlock without a
//! prompt or in a window of their own, ask for prompts to create or delete an item, lose items
//! to another program between two calls, refuse encrypted sessions, answer with the wrong shape
//! or not at all. Nothing here reaches the user's session bus or keyrings.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

mod support;

use std::{future::pending, time::Duration};

use my_drive_secrets::{
    APPLICATION, AccountKey, Availability, Error, ExposeSecret, ItemLabel, PromptOwner, SCHEMA,
    SecretStore, SecretString, StoreChanges, Unlocked,
};
use my_drive_test_bus::TestBus;
use support::{Behaviour, ChangeMode, FakeService, ROOT, SessionMode, UnlockMode};

const LOGIN: &str = "/org/freedesktop/secrets/collection/login";

fn account(key: &str) -> AccountKey {
    AccountKey::new(key).unwrap()
}

fn token(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

fn label() -> ItemLabel {
    ItemLabel::sign_in("OneDrive", "ada@example.com")
}

fn ours(key: &str) -> [(&str, &str); 3] {
    [
        ("xdg:schema", SCHEMA),
        ("application", APPLICATION),
        ("account", key),
    ]
}

async fn store_on(bus: &TestBus) -> SecretStore {
    SecretStore::new(bus.connect().await.unwrap()).with_call_timeout(Duration::from_secs(5))
}

async fn read_text(store: &SecretStore, key: &str) -> Option<String> {
    store
        .read(&account(key))
        .await
        .unwrap()
        .map(|token| token.expose_secret().to_owned())
}

async fn store_token(store: &SecretStore, key: &str, text: &str) -> Result<(), Error> {
    store
        .store(&account(key), &label(), &token(text), pending())
        .await
}

/// Completes after `millis` milliseconds: a cancel future.
async fn after(millis: u64) {
    tokio::time::sleep(Duration::from_millis(millis)).await;
}

/// Waits until `check` holds, for at most five seconds.
async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..250 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the condition did not hold within five seconds");
}

// Locked keyrings that do not show their items.

#[tokio::test]
async fn a_locked_database_that_hides_its_items_is_locked_not_empty() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            hide_locked: true,
            ..Behaviour::default()
        },
    )
    .await;
    service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    service.set_collection_locked(LOGIN, true);
    let store = store_on(&bus).await;

    assert_eq!(store.availability().await.unwrap(), Availability::Locked);
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::Locked)
    ));
    assert!(matches!(
        store.read(&account("never-stored")).await,
        Err(Error::Locked)
    ));
    assert!(matches!(
        store.delete(&account("acc"), pending()).await,
        Err(Error::Locked)
    ));
    assert!(matches!(
        store_token(&store, "acc", "new").await,
        Err(Error::Locked)
    ));
    assert_eq!(service.secrets_of("acc"), [b"kept".to_vec()]);

    assert_eq!(store.unlock(pending()).await.unwrap(), Unlocked::Unlocked);
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("kept"));
    // Unlocked and searched: now "nothing stored" is the truth.
    assert_eq!(read_text(&store, "never-stored").await, None);
    assert_eq!(
        store
            .delete(&account("never-stored"), pending())
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn an_item_locked_on_its_own_is_locked_until_unlocked() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    let item = service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    service.set_item_locked(&item, true, None);
    let store = store_on(&bus).await;

    assert_eq!(store.availability().await.unwrap(), Availability::Locked);
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::Locked)
    ));
    assert!(matches!(
        store.delete(&account("acc"), pending()).await,
        Err(Error::Locked)
    ));

    assert_eq!(store.unlock(pending()).await.unwrap(), Unlocked::Unlocked);
    let unlock = service
        .calls()
        .into_iter()
        .find(|call| call.starts_with("Unlock "))
        .unwrap();
    assert_eq!(unlock, format!("Unlock {ROOT}"));
    assert_eq!(store.availability().await.unwrap(), Availability::Unlocked);
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("kept"));
}

#[tokio::test]
async fn waiting_for_an_unlock_waits_for_locked_items_too() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    let item = service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    service.set_item_locked(&item, true, Some(&ours("acc")));
    let store = store_on(&bus).await;
    let wait = store.wait_until_unlocked(pending());
    let unlock = async {
        after(300).await;
        service.unlock_everything().await;
    };
    let (waited, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(wait, unlock)
    })
    .await
    .unwrap();
    waited.unwrap();
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("kept"));
}

#[tokio::test]
async fn a_locked_item_that_shows_another_owner_is_not_ours() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    // A service that matched loosely: while locked, the item shows another application.
    let item = service.add_item(LOGIN, &ours("acc"), b"theirs", 0);
    service.set_item_locked(
        &item,
        true,
        Some(&[
            ("xdg:schema", SCHEMA),
            ("application", "someone-else"),
            ("account", "acc"),
        ]),
    );
    let store = store_on(&bus).await;

    assert_eq!(store.availability().await.unwrap(), Availability::Unlocked);
    assert_eq!(read_text(&store, "acc").await, None);
    assert_eq!(store.delete(&account("acc"), pending()).await.unwrap(), 0);
    assert_eq!(
        store.unlock(pending()).await.unwrap(),
        Unlocked::AlreadyUnlocked
    );
    assert_eq!(service.count("Unlock"), 0);
}

#[tokio::test]
async fn a_locked_item_of_another_account_of_ours_is_unlocked_but_not_read() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    let item = service.add_item(LOGIN, &ours("acc"), b"other", 0);
    service.set_item_locked(&item, true, Some(&ours("other")));
    let store = store_on(&bus).await;
    // The account shown is not "acc": reading "acc" finds nothing of it.
    assert_eq!(read_text(&store, "acc").await, None);
    // But it is one of ours: the keyring is not ready until it is unlocked.
    assert_eq!(store.availability().await.unwrap(), Availability::Locked);
}

#[tokio::test]
async fn a_locked_item_that_shows_nothing_may_be_ours() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    // GNOME Keyring's view of an item it loaded locked: hashed attributes, a generic schema.
    let item = service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    service.set_item_locked(
        &item,
        true,
        Some(&[
            ("xdg:schema", "org.freedesktop.Secret.Generic"),
            ("gkr:compat:hashed:account", "4f9a"),
        ]),
    );
    let store = store_on(&bus).await;
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::Locked)
    ));
    assert_eq!(store.unlock(pending()).await.unwrap(), Unlocked::Unlocked);
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("kept"));
}

// Unlocking.

#[tokio::test]
async fn an_unlock_without_a_prompt_waits_until_the_service_unlocks() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            unlock: UnlockMode::Elsewhere,
            ..Behaviour::default()
        },
    )
    .await;
    service.set_collection_locked(LOGIN, true);
    let store = store_on(&bus).await;
    let unlock = store.unlock(pending());
    let elsewhere = async {
        after(400).await;
        service.unlock_everything().await;
    };
    let (unlocked, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(unlock, elsewhere)
    })
    .await
    .unwrap();
    assert_eq!(unlocked.unwrap(), Unlocked::Unlocked);
}

#[tokio::test]
async fn an_unlock_without_a_prompt_is_cancelled_not_dismissed() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            unlock: UnlockMode::Elsewhere,
            ..Behaviour::default()
        },
    )
    .await;
    service.set_collection_locked(LOGIN, true);
    let store = store_on(&bus).await;
    let result = store.unlock(after(300)).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(service.count("Dismiss"), 0);
}

#[tokio::test]
async fn an_unlock_at_once_needs_no_prompt() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            unlock: UnlockMode::AtOnce,
            ..Behaviour::default()
        },
    )
    .await;
    service.set_collection_locked(LOGIN, true);
    let store = store_on(&bus).await;
    assert_eq!(store.unlock(pending()).await.unwrap(), Unlocked::Unlocked);
    assert_eq!(service.count("Prompt"), 0);
}

#[tokio::test]
async fn a_prompt_that_ends_with_the_keyring_still_locked_is_locked_not_dismissed() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            unlock: UnlockMode::PromptUnlockingNothing,
            ..Behaviour::default()
        },
    )
    .await;
    service.set_collection_locked(LOGIN, true);
    let store = store_on(&bus).await;
    let result = store.unlock(pending()).await;
    assert!(matches!(result, Err(Error::Locked)), "{result:?}");
}

#[tokio::test]
async fn a_dismissed_prompt_is_dismissed() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            unlock: UnlockMode::PromptDismissed,
            ..Behaviour::default()
        },
    )
    .await;
    service.set_collection_locked(LOGIN, true);
    let store = store_on(&bus).await;
    let result = store.unlock(pending()).await;
    assert!(matches!(result, Err(Error::Dismissed)), "{result:?}");
}

#[tokio::test]
async fn waiting_looks_again_when_the_service_sends_no_signal() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            signals: false,
            ..Behaviour::default()
        },
    )
    .await;
    service.set_collection_locked(LOGIN, true);
    let store = store_on(&bus)
        .await
        .with_recheck_interval(Duration::from_millis(200));
    let wait = store.wait_until_unlocked(pending());
    let unlock = async {
        after(300).await;
        service.unlock_everything().await;
    };
    let (waited, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(wait, unlock)
    })
    .await
    .expect("the wait did not look again");
    waited.unwrap();
}

// Services with no keyring, or no default one.

#[tokio::test]
async fn keyrings_without_a_default_are_not_joined_by_another() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::serve(&bus, Behaviour::default()).await;
    service.add_collection("work", false);
    service.add_collection("personal", true);
    let store = store_on(&bus).await;
    assert_eq!(
        store.availability().await.unwrap(),
        Availability::NoDefaultKeyring
    );
    assert!(matches!(
        store.unlock(pending()).await,
        Err(Error::NoKeyring)
    ));
    assert!(matches!(
        store_token(&store, "acc", "t").await,
        Err(Error::NoKeyring)
    ));
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::NoKeyring)
    ));
    assert!(matches!(
        store.delete(&account("acc"), pending()).await,
        Err(Error::NoKeyring)
    ));
    assert_eq!(service.count("CreateCollection"), 0);
}

#[tokio::test]
async fn a_service_with_only_the_session_keyring_gets_a_default_one() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::serve(&bus, Behaviour::default()).await;
    let session = service.add_collection("session", false);
    service.set_alias("session", &session);
    let store = store_on(&bus).await;
    assert_eq!(store.availability().await.unwrap(), Availability::NoKeyring);
    assert!(matches!(
        store_token(&store, "acc", "t").await,
        Err(Error::NoKeyring)
    ));
    assert_eq!(
        store.unlock(pending()).await.unwrap(),
        Unlocked::KeyringCreated
    );
    assert_eq!(service.count("CreateCollection"), 1);
    assert_eq!(store.availability().await.unwrap(), Availability::Unlocked);
    store_token(&store, "acc", "t").await.unwrap();
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("t"));
    // The token went to the new default keyring, not the session's.
    assert!(
        service
            .items()
            .iter()
            .all(|item| item.collection != session)
    );
}

#[tokio::test]
async fn a_service_with_no_collection_at_all_gets_a_default_one() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::serve(&bus, Behaviour::default()).await;
    let store = store_on(&bus).await;
    assert_eq!(store.availability().await.unwrap(), Availability::NoKeyring);
    assert_eq!(
        store.unlock(pending()).await.unwrap(),
        Unlocked::KeyringCreated
    );
    assert_eq!(service.count("CreateCollection"), 1);
}

// Prompts to allow a change.

#[tokio::test]
async fn storing_through_a_prompt() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            create_item: ChangeMode::Prompt,
            ..Behaviour::default()
        },
    )
    .await;
    let store = store_on(&bus).await;
    store_token(&store, "acc", "through a prompt")
        .await
        .unwrap();
    assert_eq!(service.count("Prompt"), 1);
    assert_eq!(
        read_text(&store, "acc").await.as_deref(),
        Some("through a prompt")
    );

    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptDismissed);
    let result = store_token(&store, "acc", "refused").await;
    assert!(matches!(result, Err(Error::Dismissed)), "{result:?}");
    assert_eq!(
        read_text(&store, "acc").await.as_deref(),
        Some("through a prompt")
    );
}

#[tokio::test]
async fn deleting_through_a_prompt() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            delete: ChangeMode::Prompt,
            ..Behaviour::default()
        },
    )
    .await;
    service.add_item(LOGIN, &ours("acc"), b"one", 0);
    service.add_item(LOGIN, &ours("acc"), b"two", 0);
    let store = store_on(&bus).await;
    assert_eq!(store.delete(&account("acc"), pending()).await.unwrap(), 2);
    assert_eq!(service.secrets_of("acc"), Vec::<Vec<u8>>::new());

    service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    service.behaviour(|behaviour| behaviour.delete = ChangeMode::PromptDismissed);
    let result = store.delete(&account("acc"), pending()).await;
    assert!(matches!(result, Err(Error::Dismissed)), "{result:?}");
    assert_eq!(service.secrets_of("acc"), [b"kept".to_vec()]);
}

/// Work the user did not start never shows a prompt: it is told one is needed, and nothing
/// changes.
#[tokio::test]
async fn calls_without_prompts_show_none() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            create_item: ChangeMode::Prompt,
            delete: ChangeMode::Prompt,
            ..Behaviour::default()
        },
    )
    .await;
    service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    let store = store_on(&bus).await;
    let result = store
        .store_without_prompt(&account("acc"), &label(), &token("new"), pending())
        .await;
    assert!(matches!(result, Err(Error::PromptNeeded)), "{result:?}");
    let result = store
        .delete_without_prompt(&account("acc"), pending())
        .await;
    assert!(matches!(result, Err(Error::PromptNeeded)), "{result:?}");
    assert_eq!(service.count("Prompt"), 0);
    // The prompts were handed back, not left with the service.
    assert_eq!(service.count("Dismiss"), 2);
    assert_eq!(service.secrets_of("acc"), [b"kept".to_vec()]);

    // Without a prompt asked for, they do their work.
    service.behaviour(|behaviour| {
        behaviour.create_item = ChangeMode::AtOnce;
        behaviour.delete = ChangeMode::AtOnce;
    });
    store
        .store_without_prompt(&account("acc"), &label(), &token("new"), pending())
        .await
        .unwrap();
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("new"));
    assert_eq!(
        store
            .delete_without_prompt(&account("acc"), pending())
            .await
            .unwrap(),
        1
    );
    assert_eq!(service.count("Prompt"), 0);
}

/// A watch sees the service's signals and the service starting and quitting, and never starts
/// one; it follows a service that comes later.
#[tokio::test]
async fn a_watch_sees_every_change_of_the_service() {
    async fn soon(changes: &mut StoreChanges) {
        tokio::time::timeout(Duration::from_secs(10), changes.next())
            .await
            .expect("the change was not seen")
            .unwrap();
    }
    async fn quiet(changes: &mut StoreChanges) {
        let waited = tokio::time::timeout(Duration::from_millis(200), changes.next()).await;
        assert!(waited.is_err(), "{waited:?}");
    }
    let bus = TestBus::builder().start_or_fail();
    let store = store_on(&bus).await;
    let watch = store.watch().await.unwrap();
    let mut changes = watch.changes();
    quiet(&mut changes).await;
    // One starts.
    let service = FakeService::serve(&bus, Behaviour::default()).await;
    soon(&mut changes).await;
    quiet(&mut changes).await;
    // A keyring created.
    service.add_collection("login", false);
    service.announce().await;
    soon(&mut changes).await;
    quiet(&mut changes).await;
    // It quits, and another takes its place.
    service.quit().await;
    soon(&mut changes).await;
    let service = FakeService::serve(&bus, Behaviour::default()).await;
    soon(&mut changes).await;
    quiet(&mut changes).await;
    service.announce().await;
    soon(&mut changes).await;
}

/// A change between taking the changes and waiting for the next one is not missed, and signals
/// nobody waits for do not hold up the connection.
#[tokio::test]
async fn a_change_before_the_wait_is_not_missed() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    let store = store_on(&bus).await;
    let watch = store.watch().await.unwrap();
    let mut changes = watch.changes();
    for _ in 0..500 {
        service.announce().await;
    }
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(10), store.availability())
            .await
            .expect("unread signals held up the connection")
            .unwrap(),
        Availability::Unlocked
    );
    tokio::time::timeout(Duration::from_secs(10), changes.next())
        .await
        .expect("a change before the wait was missed")
        .unwrap();
    // Only changes after it was given out count.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut later = watch.changes();
    let waited = tokio::time::timeout(Duration::from_millis(200), later.next()).await;
    assert!(waited.is_err(), "{waited:?}");
    drop(watch);
    assert!(matches!(later.next().await, Err(Error::BusClosed(_))));
}

#[tokio::test]
async fn a_cancelled_deletion_that_happened_anyway_is_reported_done() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            delete: ChangeMode::PromptDoingItAndHanging,
            ..Behaviour::default()
        },
    )
    .await;
    service.add_item(LOGIN, &ours("acc"), b"gone", 0);
    let store = store_on(&bus).await;
    assert_eq!(store.delete(&account("acc"), after(300)).await.unwrap(), 1);
    assert_eq!(service.count("Dismiss"), 0);
}

#[tokio::test]
async fn a_cancelled_deletion_that_did_not_happen_is_cancelled() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            delete: ChangeMode::PromptHanging,
            ..Behaviour::default()
        },
    )
    .await;
    service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    let store = store_on(&bus).await;
    let result = store.delete(&account("acc"), after(300)).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert_eq!(service.secrets_of("acc"), [b"kept".to_vec()]);
    assert_eq!(service.count("Dismiss"), 0);
}

#[tokio::test]
async fn a_cancelled_store_closes_its_session_and_frees_the_prompt() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            create_item: ChangeMode::PromptHanging,
            ..Behaviour::default()
        },
    )
    .await;
    let store = store_on(&bus).await;
    let result = store
        .store(&account("acc"), &label(), &token("t"), after(300))
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    eventually(|| service.open_sessions() == 0).await;
    // The prompt lock is free: the next store with a prompt is not stuck behind the first.
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::Prompt);
    tokio::time::timeout(Duration::from_secs(10), store_token(&store, "acc", "t"))
        .await
        .expect("the prompt lock was not released")
        .unwrap();
    assert_eq!(service.count("Dismiss"), 0);
}

// Calls that never return.

#[tokio::test]
async fn a_call_the_service_never_answers_times_out() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    service.add_item(LOGIN, &ours("acc"), b"kept", 0);
    service.behaviour(|behaviour| {
        behaviour.silent.insert("SearchItems");
    });
    let store = store_on(&bus)
        .await
        .with_call_timeout(Duration::from_millis(300));
    let result = store.read(&account("acc")).await;
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
    let result = store.delete(&account("acc"), pending()).await;
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
    let result = store.availability().await;
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
    // The read's session was closed even though the read failed.
    eventually(|| service.open_sessions() == 0).await;
}

#[tokio::test]
async fn cancelling_stops_a_call_the_service_never_answers() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    service.set_collection_locked(LOGIN, true);
    service.behaviour(|behaviour| {
        behaviour.silent.insert("Unlock");
    });
    let store = store_on(&bus)
        .await
        .with_call_timeout(Duration::from_secs(60));
    let started = std::time::Instant::now();
    let result = store.unlock(after(300)).await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
    // The one-prompt lock was released with the cancelled call.
    service.behaviour(|behaviour| {
        behaviour.silent.clear();
        behaviour.unlock = UnlockMode::AtOnce;
    });
    let unlocked = tokio::time::timeout(Duration::from_secs(10), store.unlock(pending()))
        .await
        .expect("the prompt lock was not released");
    assert_eq!(unlocked.unwrap(), Unlocked::Unlocked);

    service.behaviour(|behaviour| {
        behaviour.silent.insert("CreateItem");
    });
    let result = store
        .store(&account("acc"), &label(), &token("t"), after(300))
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    eventually(|| service.open_sessions() == 0).await;
    let result = store.wait_for_service(after(100)).await;
    assert!(result.is_ok(), "{result:?}");
}

// Items that go away between two calls.

#[tokio::test]
async fn an_item_deleted_before_it_is_read_is_skipped_for_the_next_copy() {
    for gone in [
        "org.freedesktop.Secret.Error.NoSuchObject",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.UnknownMethod",
    ] {
        let bus = TestBus::builder().start_or_fail();
        let service = FakeService::with_default_keyring(
            &bus,
            Behaviour {
                gone_error: gone,
                ..Behaviour::default()
            },
        )
        .await;
        service.add_item(LOGIN, &ours("acc"), b"older", 1);
        let newer = service.add_item(LOGIN, &ours("acc"), b"newer", 2);
        let store = store_on(&bus).await;
        // The newer copy disappears just before its secret is asked for.
        service.behaviour(|behaviour| behaviour.vanish_before = Some("GetSecret"));
        assert_eq!(
            read_text(&store, "acc").await.as_deref(),
            Some("older"),
            "{gone}"
        );
        assert!(service.items().iter().all(|item| item.path != newer));
        // The last copy disappears just before its attributes are read: nothing stored.
        service.behaviour(|behaviour| behaviour.vanish_before = Some("Get"));
        assert_eq!(read_text(&store, "acc").await, None, "{gone}");
    }
}

#[tokio::test]
async fn an_item_deleted_by_someone_else_first_counts_as_deleted() {
    for gone in [
        "org.freedesktop.Secret.Error.NoSuchObject",
        "org.freedesktop.DBus.Error.UnknownObject",
        "org.freedesktop.DBus.Error.UnknownMethod",
    ] {
        let bus = TestBus::builder().start_or_fail();
        let service = FakeService::with_default_keyring(
            &bus,
            Behaviour {
                gone_error: gone,
                vanish_before: Some("Delete"),
                ..Behaviour::default()
            },
        )
        .await;
        service.add_item(LOGIN, &ours("acc"), b"one", 0);
        service.add_item(LOGIN, &ours("acc"), b"two", 0);
        let store = store_on(&bus).await;
        assert_eq!(
            store.delete(&account("acc"), pending()).await.unwrap(),
            2,
            "{gone}"
        );
        assert_eq!(service.secrets_of("acc"), Vec::<Vec<u8>>::new());
    }
}

#[tokio::test]
async fn deletions_and_reads_at_the_same_time() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    let first = store_on(&bus).await;
    let second = store_on(&bus).await;
    let reader = store_on(&bus).await;
    for round in 0..20 {
        for copy in 0..3 {
            service.add_item(LOGIN, &ours("acc"), format!("{round}-{copy}").as_bytes(), 0);
        }
        let key = account("acc");
        let (a, b, read) = tokio::join!(
            first.delete(&key, pending()),
            second.delete(&key, pending()),
            reader.read(&key),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!((3..=6).contains(&(a + b)), "round {round}: {a} + {b}");
        assert!(read.is_ok(), "round {round}: {read:?}");
        assert_eq!(service.secrets_of("acc"), Vec::<Vec<u8>>::new());
    }
}

// Several copies of one account.

#[tokio::test]
async fn the_newest_copy_is_read_and_a_store_leaves_one() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    service.add_item(LOGIN, &ours("acc"), b"old", 10);
    service.add_item(LOGIN, &ours("acc"), b"newest", 30);
    service.add_item(LOGIN, &ours("acc"), b"middle", 20);
    let store = store_on(&bus).await;
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("newest"));
    store_token(&store, "acc", "stored").await.unwrap();
    assert_eq!(service.secrets_of("acc"), [b"stored".to_vec()]);
}

#[tokio::test]
async fn copies_modified_in_the_same_second_go_by_item_number() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    // Items 1 to 12; only 9 and 12 are the account's, both modified at the same second.
    for number in 1..=12 {
        let key = match number {
            9 | 12 => "acc",
            _ => "filler",
        };
        service.add_item(LOGIN, &ours(key), format!("item {number}").as_bytes(), 50);
    }
    let store = store_on(&bus).await;
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("item 12"));
}

// What a broken or limited service answers.

#[tokio::test]
async fn a_service_without_encrypted_sessions_is_told_apart() {
    let bus = TestBus::builder().start_or_fail();
    let _service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            session: SessionMode::NotSupported,
            ..Behaviour::default()
        },
    )
    .await;
    let store = store_on(&bus).await;
    let result = store_token(&store, "acc", "t").await;
    assert!(
        matches!(result, Err(Error::EncryptionUnsupported(_))),
        "{result:?}"
    );
    let result = store.read(&account("acc")).await;
    assert!(
        matches!(result, Err(Error::EncryptionUnsupported(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn an_invalid_public_key_from_the_service_is_refused() {
    let prime_minus_one = {
        let mut key = vec![0xff_u8; 128];
        // The prime ends in 64 one bits; p - 1 ends in ...FE.
        key[127] = 0xfe;
        let prime_head = "FFFFFFFFFFFFFFFFC90FDAA22168C234C4C6628B80DC1CD129024E088A67CC74020BBEA63B139B22514A08798E3404DDEF9519B3CD3A431B302B0A6DF25F14374FE1356D6D51C245E485B576625E7EC6F44C42E9A637ED6B0BFF5CB6F406B7EDEE386BFB5A899FA5AE9F24117C4B1FE649286651ECE65381";
        for (index, pair) in prime_head.as_bytes().chunks(2).enumerate() {
            key[index] = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
        }
        key
    };
    for key in [
        Vec::new(),
        vec![0; 128],
        vec![1],
        prime_minus_one,
        vec![0xff; 129],
    ] {
        let bus = TestBus::builder().start_or_fail();
        let service = FakeService::with_default_keyring(
            &bus,
            Behaviour {
                session: SessionMode::PublicKey(key.clone()),
                ..Behaviour::default()
            },
        )
        .await;
        let store = store_on(&bus).await;
        let result = store_token(&store, "acc", "t").await;
        assert!(
            matches!(result, Err(Error::Crypto(_))),
            "{key:?}: {result:?}"
        );
        assert_eq!(service.count("CreateItem"), 0);
        // The session the service opened is closed again.
        eventually(|| service.open_sessions() == 0).await;
    }
    let bus = TestBus::builder().start_or_fail();
    let _service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            session: SessionMode::NotBytes,
            ..Behaviour::default()
        },
    )
    .await;
    let store = store_on(&bus).await;
    let result = store.read(&account("acc")).await;
    assert!(matches!(result, Err(Error::Protocol(_))), "{result:?}");
}

#[tokio::test]
async fn replies_of_the_wrong_shape_are_protocol_errors() {
    for member in [
        "ReadAlias",
        "OpenSession",
        "SearchItems",
        "Get",
        "GetSecret",
        "CreateItem",
        "Delete",
        "Unlock",
    ] {
        let bus = TestBus::builder().start_or_fail();
        let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
        service.add_item(LOGIN, &ours("acc"), b"kept", 0);
        service.add_item(LOGIN, &ours("other"), b"locked", 0);
        let store = store_on(&bus).await;
        service.behaviour(|behaviour| {
            behaviour.wrong_shape.insert(member);
        });
        let result = match member {
            "CreateItem" => store_token(&store, "acc", "t").await.map(|()| 0),
            "Delete" => store.delete(&account("acc"), pending()).await,
            "ReadAlias" => store.availability().await.map(|_| 0),
            "Unlock" => {
                service.set_collection_locked(LOGIN, true);
                store.unlock(pending()).await.map(|_| 0)
            }
            _ => store.read(&account("acc")).await.map(|_| 0),
        };
        assert!(
            matches!(result, Err(Error::Protocol(_))),
            "{member}: {result:?}"
        );
    }
}

#[tokio::test]
async fn an_item_that_does_not_hold_what_was_stored_is_removed() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            corrupt_stored: true,
            ..Behaviour::default()
        },
    )
    .await;
    let store = store_on(&bus).await;
    let result = store_token(&store, "acc", "the token").await;
    assert!(matches!(result, Err(Error::Protocol(_))), "{result:?}");
    assert_eq!(service.secrets_of("acc"), Vec::<Vec<u8>>::new());
}

// The bus itself going away.

#[tokio::test]
async fn a_closed_bus_is_told_from_a_vanished_service() {
    let mut bus = Some(TestBus::builder().start_or_fail());
    let service =
        FakeService::with_default_keyring(bus.as_ref().unwrap(), Behaviour::default()).await;
    service.set_collection_locked(LOGIN, true);
    let store = store_on(bus.as_ref().unwrap()).await;
    let wait = store.wait_until_unlocked(pending());
    let close = async {
        after(300).await;
        bus.take();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(wait, close) })
            .await
            .unwrap();
    assert!(matches!(result, Err(Error::BusClosed(_))), "{result:?}");
}

#[tokio::test]
async fn waiting_for_a_service_ends_when_the_bus_closes() {
    let mut bus = Some(TestBus::builder().start_or_fail());
    let store = store_on(bus.as_ref().unwrap()).await;
    let wait = store.wait_for_service(pending());
    let close = async {
        after(300).await;
        bus.take();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(10), async { tokio::join!(wait, close) })
            .await
            .unwrap();
    assert!(matches!(result, Err(Error::BusClosed(_))), "{result:?}");
}

#[tokio::test]
async fn a_service_replaced_during_a_wait_is_reported() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
    service.set_collection_locked(LOGIN, true);
    let first = service.unique_name();
    let store = store_on(&bus).await;
    let wait = store.wait_until_unlocked(pending());
    let replace = async {
        after(300).await;
        service.quit().await;
        let successor = FakeService::with_default_keyring(&bus, Behaviour::default()).await;
        assert_ne!(successor.unique_name(), first);
        successor
    };
    let (result, _successor) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(wait, replace)
    })
    .await
    .unwrap();
    assert!(
        matches!(result, Err(Error::ServiceVanished(_))),
        "{result:?}"
    );
}

/// A service that answers `IsLocked` for a collection it says is unlocked: the store reports
/// both as they are, and it is up to the caller not to ask in a loop.
#[tokio::test]
async fn a_service_that_contradicts_itself_reads_as_locked_and_unlocked() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            create_item: ChangeMode::ClaimsLocked,
            ..Behaviour::default()
        },
    )
    .await;
    let store = store_on(&bus).await;
    let error = store
        .store_without_prompt(&account("acc"), &label(), &token("new"), pending())
        .await
        .unwrap_err();
    assert!(matches!(error, Error::Locked), "{error:?}");
    assert_eq!(store.availability().await.unwrap(), Availability::Unlocked);
    assert_eq!(service.count("Prompt"), 0);
}

/// A prompt left by a cancelled store still stores the token when the user accepts it later, and
/// the store says who may do so until that service is gone.
#[tokio::test]
async fn a_prompt_left_open_is_told_and_may_store_later() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            create_item: ChangeMode::PromptHanging,
            ..Behaviour::default()
        },
    )
    .await;
    let store = store_on(&bus).await;
    let told = std::sync::Mutex::new(None);
    let result = store
        .store_telling(
            &account("a"),
            &label(),
            &token("late"),
            |owner| {
                // Told before the user can see anything.
                assert_eq!(service.count("Prompt"), 0);
                *told.lock().unwrap() = Some(owner);
                std::future::ready(())
            },
            async {
                while service.open_prompts() == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            },
        )
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    let owner = told.lock().unwrap().take().unwrap();
    assert_eq!(owner.service(), service.unique_name().as_str());
    assert_eq!(
        PromptOwner::new(owner.bus(), owner.service()).as_ref(),
        Some(&owner)
    );
    assert!(store.may_still_ask(&owner).await.unwrap());
    assert_eq!(service.secrets_of("a"), Vec::<Vec<u8>>::new());
    service.answer_newest_prompt(true).await;
    assert_eq!(service.secrets_of("a"), [b"late".to_vec()]);

    // One the user turns down in the end stores nothing.
    let shown = async {
        while service.open_prompts() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    let result = store
        .store(&account("b"), &label(), &token("never"), shown)
        .await;
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    service.answer_open_prompts(false).await;
    assert_eq!(service.secrets_of("b"), Vec::<Vec<u8>>::new());
    assert!(store.may_still_ask(&owner).await.unwrap());

    // Another bus is another session, even with a service of the same name.
    let elsewhere = PromptOwner::new(&"0".repeat(32), owner.service()).unwrap();
    assert!(!store.may_still_ask(&elsewhere).await.unwrap());
    service.quit().await;
    let mut alive = true;
    for _ in 0..200 {
        alive = store.may_still_ask(&owner).await.unwrap();
        if !alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!alive);
    assert_eq!(PromptOwner::new("short", ":1.1"), None);
    assert_eq!(PromptOwner::new(owner.bus(), "org.example.Name"), None);
}

/// The clean-up after a store shows nothing and leaves no prompt behind in the service: a
/// deletion the service wants to ask about is taken back.
#[tokio::test]
async fn cleaning_up_takes_back_the_prompts_of_its_deletions() {
    let bus = TestBus::builder().start_or_fail();
    let service = FakeService::with_default_keyring(
        &bus,
        Behaviour {
            delete: ChangeMode::Prompt,
            ..Behaviour::default()
        },
    )
    .await;
    // An older copy, in another collection so the store does not replace it.
    let other = service.add_collection("other", false);
    service.add_item(&other, &ours("a"), b"old", 0);
    let store = store_on(&bus).await;
    store_token(&store, "a", "new").await.unwrap();
    assert_eq!(service.secrets_of("a").len(), 2);
    assert_eq!(service.count("Delete"), 1);
    assert_eq!(service.count("Prompt"), 0);
    assert_eq!(service.count("Dismiss"), 1);

    // An item that does not hold what was stored.
    service.behaviour(|behaviour| behaviour.corrupt_stored = true);
    let result = store_token(&store, "b", "x").await;
    assert!(matches!(result, Err(Error::Protocol(_))), "{result:?}");
    assert_eq!(service.count("Prompt"), 0);
    assert_eq!(service.count("Dismiss"), 2);
}
