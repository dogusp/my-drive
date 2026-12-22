//! `SecretStore` against a real Secret Service: GNOME Keyring on a private bus, with a throw-away
//! home folder and a fake password dialog (`my_drive_test_bus::keyring`). Nothing here reaches
//! the user's session bus or keyrings: the store only ever uses the connection it is given, which
//! is to the private bus.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

use std::{collections::HashMap, future::pending, time::Duration};

use my_drive_secrets::{
    APPLICATION, AccountKey, Availability, Error, ExposeSecret, ItemLabel, SCHEMA, SecretStore,
    SecretString, Unlocked,
};
use my_drive_test_bus::{
    TestBus,
    keyring::{FakePrompter, KeyringState, PromptAnswer, PromptWatch, TestKeyring},
};
use tokio::sync::oneshot;

fn account(key: &str) -> AccountKey {
    AccountKey::new(key).unwrap()
}

fn token(text: &str) -> SecretString {
    SecretString::from(text.to_owned())
}

fn label(email: &str) -> ItemLabel {
    ItemLabel::sign_in("OneDrive", email)
}

fn attributes(account: &str) -> HashMap<&str, &str> {
    HashMap::from([
        ("xdg:schema", SCHEMA),
        ("application", APPLICATION),
        ("account", account),
    ])
}

async fn store_on(bus: &TestBus) -> SecretStore {
    SecretStore::new(bus.connect().await.unwrap())
}

async fn read_text(store: &SecretStore, key: &str) -> Option<String> {
    store
        .read(&account(key))
        .await
        .unwrap()
        .map(|token| token.expose_secret().to_owned())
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

#[tokio::test]
async fn store_read_replace_and_delete() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let store = store_on(&bus).await;

    assert_eq!(store.availability().await.unwrap(), Availability::Unlocked);
    assert_eq!(read_text(&store, "acc-1").await, None);

    store
        .store(
            &account("acc-1"),
            &label("ada@example.com"),
            &token("first"),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(read_text(&store, "acc-1").await.as_deref(), Some("first"));

    // What people and other programs see: our label, our three attributes, the token only as
    // the secret.
    let (items, locked) = keyring.search(&attributes("acc-1")).await.unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(locked.len(), 0);
    assert_eq!(
        keyring.label(&items[0]).await.unwrap(),
        "my-drive: OneDrive sign-in for ada@example.com"
    );
    let stored = keyring.attributes(&items[0]).await.unwrap();
    assert_eq!(stored.get("xdg:schema").map(String::as_str), Some(SCHEMA));
    assert_eq!(
        stored.get("application").map(String::as_str),
        Some(APPLICATION)
    );
    assert_eq!(stored.get("account").map(String::as_str), Some("acc-1"));
    assert!(stored.values().all(|value| !value.contains("first")));
    assert_eq!(keyring.secret(&items[0]).await.unwrap(), b"first");

    // Replacing keeps one item.
    store
        .store(
            &account("acc-1"),
            &label("ada@example.com"),
            &token("second"),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(read_text(&store, "acc-1").await.as_deref(), Some("second"));
    assert_eq!(
        keyring.search(&attributes("acc-1")).await.unwrap().0.len(),
        1
    );

    assert_eq!(store.delete(&account("acc-1"), pending()).await.unwrap(), 1);
    assert_eq!(read_text(&store, "acc-1").await, None);
    assert_eq!(store.delete(&account("acc-1"), pending()).await.unwrap(), 0);

    // The keyring lives in the test's own folder, never in the user's.
    assert!(keyring.keyring_folder().starts_with(keyring.home()));
    assert!(keyring.keyring_folder().join("login.keyring").is_file());
}

#[tokio::test]
async fn two_accounts_are_kept_apart() {
    let bus = TestBus::builder().start_or_fail();
    let _keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let store = store_on(&bus).await;

    store
        .store(
            &account("personal"),
            &label("a@example.com"),
            &token("token-a"),
            pending(),
        )
        .await
        .unwrap();
    store
        .store(
            &account("work"),
            &label("b@example.org"),
            &token("token-b"),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(
        read_text(&store, "personal").await.as_deref(),
        Some("token-a")
    );
    assert_eq!(read_text(&store, "work").await.as_deref(), Some("token-b"));

    assert_eq!(
        store.delete(&account("personal"), pending()).await.unwrap(),
        1
    );
    assert_eq!(read_text(&store, "personal").await, None);
    assert_eq!(read_text(&store, "work").await.as_deref(), Some("token-b"));
}

#[tokio::test]
async fn items_with_other_attributes_are_ignored() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let store = store_on(&bus).await;

    // Ours for another account, another program's item for the same account name, and one of
    // ours without the schema: none of them is the sign-in of "acc".
    let planted = [
        attributes("other"),
        HashMap::from([
            ("xdg:schema", SCHEMA),
            ("application", "someone-else"),
            ("account", "acc"),
        ]),
        HashMap::from([("application", APPLICATION), ("account", "acc")]),
        HashMap::from([("account", "acc")]),
    ];
    let mut paths = Vec::new();
    for attributes in &planted {
        paths.push(
            keyring
                .create_item("not ours", attributes, b"not-our-token")
                .await
                .unwrap(),
        );
    }
    assert_eq!(read_text(&store, "acc").await, None);
    assert_eq!(store.delete(&account("acc"), pending()).await.unwrap(), 0);
    // `SearchItems` matches a subset of attributes, so each planted item is looked for by its
    // own attributes and path.
    let survived = async |paths: &[zbus::OwnedObjectPath]| {
        for (attributes, path) in planted.iter().zip(paths) {
            let (found, _) = keyring.search(attributes).await.unwrap();
            assert!(found.contains(path), "{path:?} was removed");
            assert_eq!(keyring.secret(path).await.unwrap(), b"not-our-token");
        }
    };
    survived(&paths).await;

    // An item with our attributes plus extra ones (as some services add) is ours.
    let mut extra = attributes("acc");
    extra.insert("Title", "added by the password manager");
    keyring
        .create_item("ours", &extra, b"planted")
        .await
        .unwrap();
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("planted"));

    // Storing replaces what was ours and leaves the rest alone.
    store
        .store(
            &account("acc"),
            &label("c@example.com"),
            &token("stored"),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("stored"));
    survived(&paths).await;
}

#[tokio::test]
async fn tokens_of_every_shape_survive_the_round_trip() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let store = store_on(&bus).await;
    let mut samples = vec![
        String::new(),
        "x".to_owned(),
        "a".repeat(15),
        "a".repeat(16),
        "a".repeat(17),
        "M.C5_BAY.0.U.-Cr3fr3shT0k3n!*$".to_owned(),
        "ünïcødé ✓ 東京 🔑".to_owned(),
        "line\nbreak\0nul".to_owned(),
        "t".repeat(4096),
    ];
    // Random printable tokens of random lengths: the property that any UTF-8 text comes back
    // unchanged, through the real service and the encrypted session.
    for length in [1, 31, 32, 33, 255, 1000] {
        let mut bytes = vec![0_u8; length];
        getrandom::fill(&mut bytes).unwrap();
        samples.push(
            bytes
                .iter()
                .map(|byte| char::from(b'!' + byte % 94))
                .collect(),
        );
    }
    for (index, sample) in samples.iter().enumerate() {
        let key = format!("acc-{index}");
        store
            .store(
                &account(&key),
                &label("ada@example.com"),
                &token(sample),
                pending(),
            )
            .await
            .unwrap();
        assert_eq!(
            read_text(&store, &key).await.as_deref(),
            Some(sample.as_str())
        );
        // Another client (a plain session) reads the same bytes: the encryption is the spec's.
        let (items, _) = keyring.search(&attributes(&key)).await.unwrap();
        assert_eq!(keyring.secret(&items[0]).await.unwrap(), sample.as_bytes());
    }
}

#[tokio::test]
async fn a_stored_secret_that_is_not_text_is_a_protocol_error() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let store = store_on(&bus).await;
    keyring
        .create_item("ours", &attributes("acc"), &[0xff, 0xfe, 0x00])
        .await
        .unwrap();
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::Protocol(_))
    ));
}

#[tokio::test]
async fn a_locked_keyring_is_reported_and_unlocked_at_the_prompt() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let prompter = FakePrompter::serve(
        &bus,
        [PromptAnswer::keyring_password()],
        PromptAnswer::Dismiss,
    )
    .await
    .unwrap();
    let store = store_on(&bus).await;
    store
        .store(
            &account("acc"),
            &label("ada@example.com"),
            &token("kept"),
            pending(),
        )
        .await
        .unwrap();
    keyring.lock().await.unwrap();

    assert_eq!(store.availability().await.unwrap(), Availability::Locked);
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::Locked)
    ));
    assert!(matches!(
        store
            .store(
                &account("acc"),
                &label("ada@example.com"),
                &token("new"),
                pending()
            )
            .await,
        Err(Error::Locked)
    ));
    assert!(matches!(
        store.delete(&account("acc"), pending()).await,
        Err(Error::Locked)
    ));
    // Nothing above prompted.
    assert_eq!(prompter.log().asked.len(), 0);

    assert_eq!(store.unlock(pending()).await.unwrap(), Unlocked::Unlocked);
    assert_eq!(prompter.log().asked, ["password"]);
    assert!(!keyring.is_locked().await.unwrap());
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("kept"));
    assert_eq!(
        store.unlock(pending()).await.unwrap(),
        Unlocked::AlreadyUnlocked
    );
    assert_eq!(prompter.log().asked.len(), 1);
}

#[tokio::test]
async fn a_keyring_locked_since_start_is_unlocked_after_a_wrong_password() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let prompter = FakePrompter::serve(
        &bus,
        [
            PromptAnswer::Password("not the password".to_owned()),
            PromptAnswer::keyring_password(),
        ],
        PromptAnswer::Dismiss,
    )
    .await
    .unwrap();
    let store = store_on(&bus).await;
    assert_eq!(store.availability().await.unwrap(), Availability::Locked);
    assert_eq!(store.unlock(pending()).await.unwrap(), Unlocked::Unlocked);
    // GNOME Keyring asked again after the wrong one.
    assert_eq!(prompter.log().asked, ["password", "password"]);
    assert!(!keyring.is_locked().await.unwrap());
}

#[tokio::test]
async fn a_dismissed_prompt_leaves_the_keyring_locked() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let prompter = FakePrompter::serve(&bus, [], PromptAnswer::Dismiss)
        .await
        .unwrap();
    let store = store_on(&bus).await;
    assert!(matches!(
        store.unlock(pending()).await,
        Err(Error::Dismissed)
    ));
    assert_eq!(prompter.log().asked, ["password"]);
    assert!(keyring.is_locked().await.unwrap());
    assert_eq!(store.availability().await.unwrap(), Availability::Locked);
}

#[tokio::test]
async fn cancelling_stops_waiting_and_leaves_the_dialog_to_the_user() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let prompter = FakePrompter::serve(&bus, [], PromptAnswer::Hang)
        .await
        .unwrap();
    let mut watch = PromptWatch::start(&bus).await.unwrap();
    let store = store_on(&bus).await;
    let (stop, stopped) = oneshot::channel::<()>();
    let unlock = store.unlock(async {
        let _ = stopped.await;
    });
    let user = async {
        eventually(|| !prompter.log().asked.is_empty()).await;
        stop.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(unlock, user);
    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");

    // Not dismissed: GNOME Keyring before 51 aborts on that (the store's documentation). The
    // service keeps running and the dialog stays open.
    assert_eq!(watch.next(Duration::from_secs(1)).await, None);
    assert_eq!(prompter.log().stopped, 0);
    assert!(keyring.is_locked().await.unwrap(), "{}", keyring.log());

    // The user answers the dialog later: the keyring is unlocked, and a store waiting for that
    // sees it.
    let wait = store.wait_until_unlocked(pending());
    let answer = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            prompter
                .answer_open(&PromptAnswer::keyring_password())
                .unwrap()
        );
    };
    let (waited, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(wait, answer)
    })
    .await
    .expect("the unlock in the open dialog was not noticed");
    waited.unwrap();
    assert_eq!(watch.next(Duration::from_secs(5)).await, Some(false));
    assert!(!keyring.is_locked().await.unwrap());
}

#[tokio::test]
async fn dropping_the_call_leaves_the_dialog_to_the_user() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let prompter = FakePrompter::serve(&bus, [], PromptAnswer::Hang)
        .await
        .unwrap();
    let mut watch = PromptWatch::start(&bus).await.unwrap();
    let store = store_on(&bus).await;
    {
        let unlock = store.unlock(pending());
        let waiter = async { eventually(|| !prompter.log().asked.is_empty()).await };
        tokio::select! {
            _ = unlock => panic!("the unlock ended although nobody answered"),
            () = waiter => {}
        }
    }
    assert_eq!(watch.next(Duration::from_secs(1)).await, None);
    assert!(keyring.is_locked().await.unwrap(), "{}", keyring.log());

    // The user closes the dialog: still locked, and the next unlock asks again.
    assert!(prompter.answer_open(&PromptAnswer::Dismiss).unwrap());
    assert_eq!(watch.next(Duration::from_secs(5)).await, Some(true));
    let next = tokio::spawn({
        let store = store_on(&bus).await;
        async move { store.unlock(pending()).await }
    });
    eventually(|| prompter.log().asked.len() == 2).await;
    assert!(
        prompter
            .answer_open(&PromptAnswer::keyring_password())
            .unwrap()
    );
    assert_eq!(next.await.unwrap().unwrap(), Unlocked::Unlocked);
}

#[tokio::test]
async fn an_unlock_after_a_cancelled_one_waits_behind_the_open_dialog() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let prompter = FakePrompter::serve(&bus, [], PromptAnswer::Hang)
        .await
        .unwrap();
    let store = store_on(&bus).await;
    let cancelled = store
        .unlock(async { eventually(|| !prompter.log().asked.is_empty()).await })
        .await;
    assert!(matches!(cancelled, Err(Error::Cancelled)));
    // GNOME Keyring queues the second unlock behind the dialog still open; when the user
    // unlocks there, the second call finds the keyring unlocked without a dialog of its own.
    let second = store.unlock(pending());
    let answer = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(prompter.log().asked.len(), 1);
        assert!(
            prompter
                .answer_open(&PromptAnswer::keyring_password())
                .unwrap()
        );
    };
    let (second, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(second, answer)
    })
    .await
    .expect("the second unlock did not finish");
    assert_eq!(second.unwrap(), Unlocked::Unlocked);
    assert_eq!(prompter.log().asked.len(), 1);
    assert!(!keyring.is_locked().await.unwrap());
}

#[tokio::test]
async fn one_prompt_at_a_time() {
    let bus = TestBus::builder().start_or_fail();
    let _keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let prompter = FakePrompter::serve(
        &bus,
        [PromptAnswer::keyring_password()],
        PromptAnswer::Dismiss,
    )
    .await
    .unwrap();
    let store = store_on(&bus).await;
    // The second call waits for the first prompt instead of opening another, then finds the
    // keyring unlocked.
    let (first, second) = tokio::join!(store.unlock(pending()), store.unlock(pending()));
    let mut outcomes = [first.unwrap(), second.unwrap()];
    outcomes.sort_by_key(|outcome| *outcome == Unlocked::AlreadyUnlocked);
    assert_eq!(outcomes, [Unlocked::Unlocked, Unlocked::AlreadyUnlocked]);
    assert_eq!(prompter.log().opened, 1);
}

#[tokio::test]
async fn waiting_until_the_user_unlocks_it_elsewhere() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let _prompter = FakePrompter::serve(
        &bus,
        [PromptAnswer::keyring_password()],
        PromptAnswer::Dismiss,
    )
    .await
    .unwrap();
    let waiting = store_on(&bus).await;
    // The user's own password manager, another client of the same service.
    let elsewhere = store_on(&bus).await;
    let wait = waiting.wait_until_unlocked(pending());
    let unlock = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        elsewhere.unlock(pending()).await
    };
    let (waited, unlocked) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(wait, unlock)
    })
    .await
    .expect("the wait did not notice the unlock");
    waited.unwrap();
    assert_eq!(unlocked.unwrap(), Unlocked::Unlocked);
    assert!(!keyring.is_locked().await.unwrap());
    // Already unlocked: returns at once.
    waiting.wait_until_unlocked(pending()).await.unwrap();
}

#[tokio::test]
async fn waiting_can_be_cancelled() {
    let bus = TestBus::builder().start_or_fail();
    let _keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let store = store_on(&bus).await;
    let result = store
        .wait_until_unlocked(tokio::time::sleep(Duration::from_millis(200)))
        .await;
    assert!(matches!(result, Err(Error::Cancelled)));
}

#[tokio::test]
async fn no_keyring_is_created_at_the_prompt() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Empty).await;
    let prompter = FakePrompter::serve(
        &bus,
        [PromptAnswer::keyring_password()],
        PromptAnswer::Dismiss,
    )
    .await
    .unwrap();
    let store = store_on(&bus).await;
    assert_eq!(store.availability().await.unwrap(), Availability::NoKeyring);
    assert!(matches!(
        store
            .store(
                &account("acc"),
                &label("ada@example.com"),
                &token("t"),
                pending()
            )
            .await,
        Err(Error::NoKeyring)
    ));
    // With no keyring open, "nothing found" is not "no sign-in": the keyring may be closed.
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::NoKeyring)
    ));
    assert!(matches!(
        store.delete(&account("acc"), pending()).await,
        Err(Error::NoKeyring)
    ));

    assert_eq!(
        store.unlock(pending()).await.unwrap(),
        Unlocked::KeyringCreated
    );
    assert_eq!(prompter.log().asked, ["password"]);
    assert!(keyring.default_collection().await.unwrap().is_some());
    assert_eq!(store.availability().await.unwrap(), Availability::Unlocked);
    store
        .store(
            &account("acc"),
            &label("ada@example.com"),
            &token("t"),
            pending(),
        )
        .await
        .unwrap();
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("t"));
}

#[tokio::test]
async fn creating_a_keyring_can_be_dismissed() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Empty).await;
    let _prompter = FakePrompter::serve(&bus, [], PromptAnswer::Dismiss)
        .await
        .unwrap();
    let store = store_on(&bus).await;
    assert!(matches!(
        store.unlock(pending()).await,
        Err(Error::Dismissed)
    ));
    assert!(keyring.default_collection().await.unwrap().is_none());
}

#[tokio::test]
async fn without_a_secret_service_every_call_says_so() {
    let bus = TestBus::builder().start_or_fail();
    let store = store_on(&bus).await;
    assert!(matches!(
        store.availability().await,
        Err(Error::NoService(_))
    ));
    assert!(matches!(
        store.read(&account("acc")).await,
        Err(Error::NoService(_))
    ));
    assert!(matches!(
        store
            .store(
                &account("acc"),
                &label("a@example.com"),
                &token("t"),
                pending()
            )
            .await,
        Err(Error::NoService(_))
    ));
    assert!(matches!(
        store.delete(&account("acc"), pending()).await,
        Err(Error::NoService(_))
    ));
    assert!(matches!(
        store.unlock(pending()).await,
        Err(Error::NoService(_))
    ));
    assert!(matches!(
        store.wait_until_unlocked(pending()).await,
        Err(Error::NoService(_))
    ));
}

#[tokio::test]
async fn waiting_for_a_secret_service_to_appear() {
    let bus = TestBus::builder().start_or_fail();
    let store = store_on(&bus).await;
    assert!(matches!(
        store
            .wait_for_service(tokio::time::sleep(Duration::from_millis(100)))
            .await,
        Err(Error::Cancelled)
    ));
    let wait = store.wait_for_service(pending());
    let start = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await
    };
    let (waited, _keyring) =
        tokio::time::timeout(Duration::from_secs(30), async { tokio::join!(wait, start) })
            .await
            .expect("the wait did not notice the service");
    waited.unwrap();
    assert_eq!(store.availability().await.unwrap(), Availability::Unlocked);
    // Already there: returns at once.
    store.wait_for_service(pending()).await.unwrap();
}

#[tokio::test]
async fn a_service_that_dies_during_the_prompt_is_reported() {
    let bus = TestBus::builder().start_or_fail();
    let mut keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let prompter = FakePrompter::serve(&bus, [], PromptAnswer::Hang)
        .await
        .unwrap();
    let store = store_on(&bus).await;
    let unlock = store.unlock(pending());
    let kill = async {
        eventually(|| !prompter.log().asked.is_empty()).await;
        keyring.kill();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(unlock, kill)
    })
    .await
    .expect("the unlock did not notice the service died");
    assert!(
        matches!(result, Err(Error::ServiceVanished(_))),
        "{result:?}"
    );
    // And afterwards there is no service.
    assert!(matches!(
        store.availability().await,
        Err(Error::NoService(_))
    ));
}

#[tokio::test]
async fn a_service_that_dies_while_waiting_for_an_unlock_is_reported() {
    let bus = TestBus::builder().start_or_fail();
    let mut keyring = TestKeyring::start_or_fail(&bus, KeyringState::Locked).await;
    let store = store_on(&bus).await;
    let wait = store.wait_until_unlocked(pending());
    let kill = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        keyring.kill();
    };
    let (result, ()) =
        tokio::time::timeout(Duration::from_secs(20), async { tokio::join!(wait, kill) })
            .await
            .expect("the wait did not notice the service died");
    assert!(
        matches!(result, Err(Error::ServiceVanished(_))),
        "{result:?}"
    );
}

/// A Secret Service that takes calls and never answers them, until it is closed.
struct Silent;

#[zbus::interface(name = "org.freedesktop.Secret.Service")]
impl Silent {
    async fn read_alias(&self, name: String) -> zbus::OwnedObjectPath {
        drop(name);
        pending().await
    }

    async fn open_session(
        &self,
        algorithm: String,
        input: zbus::OwnedVariant,
    ) -> (zbus::OwnedVariant, zbus::OwnedObjectPath) {
        drop((algorithm, input));
        pending().await
    }
}

#[tokio::test]
async fn a_service_that_quits_in_the_middle_of_a_call_is_reported() {
    let bus = TestBus::builder().start_or_fail();
    let service = bus.connect().await.unwrap();
    service
        .object_server()
        .at("/org/freedesktop/secrets", Silent)
        .await
        .unwrap();
    service
        .request_name("org.freedesktop.secrets")
        .await
        .unwrap();
    let store = store_on(&bus).await;
    // The service disconnects while the call waits for its answer.
    let availability = store.availability();
    let quit = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        service.close().await.unwrap();
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(availability, quit)
    })
    .await
    .expect("the call did not end when the service quit");
    assert!(
        matches!(result, Err(Error::ServiceVanished(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_keyring_loaded_locked_hides_its_items_and_is_still_reported_locked() {
    let bus = TestBus::builder().start_or_fail();
    let mut keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let store = store_on(&bus).await;
    store
        .store(
            &account("acc"),
            &label("ada@example.com"),
            &token("kept"),
            pending(),
        )
        .await
        .unwrap();
    // A logout and a login without the keyring's password: GNOME Keyring loads the keyring
    // from disk locked, and then shows only hashed attributes and a generic schema.
    keyring.restart(&bus, false).await.unwrap();
    let prompter = FakePrompter::serve(
        &bus,
        [PromptAnswer::keyring_password()],
        PromptAnswer::Dismiss,
    )
    .await
    .unwrap();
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
    assert_eq!(prompter.log().asked.len(), 0);

    assert_eq!(store.unlock(pending()).await.unwrap(), Unlocked::Unlocked);
    assert_eq!(read_text(&store, "acc").await.as_deref(), Some("kept"));
    assert_eq!(read_text(&store, "never-stored").await, None);
}

#[tokio::test]
async fn deletions_and_reads_at_the_same_time_in_gnome_keyring() {
    let bus = TestBus::builder().start_or_fail();
    let keyring = TestKeyring::start_or_fail(&bus, KeyringState::Unlocked).await;
    let first = store_on(&bus).await;
    let second = store_on(&bus).await;
    let reader = store_on(&bus).await;
    let key = account("acc");
    for round in 0..10 {
        for copy in 0..3 {
            keyring
                .create_item(
                    "a copy",
                    &attributes("acc"),
                    format!("{round}-{copy}").as_bytes(),
                )
                .await
                .unwrap();
        }
        let (a, b, read) = tokio::join!(
            first.delete(&key, pending()),
            second.delete(&key, pending()),
            reader.read(&key),
        );
        let (a, b) = (a.unwrap(), b.unwrap());
        assert!((3..=6).contains(&(a + b)), "round {round}: {a} + {b}");
        assert!(read.is_ok(), "round {round}: {read:?}");
        let (left, locked) = keyring.search(&attributes("acc")).await.unwrap();
        assert!(left.is_empty() && locked.is_empty(), "round {round}");
    }
}

/// GNOME Keyring never answers a store or a deletion with a prompt, whatever state it is in: a
/// locked keyring is refused with `IsLocked`. So the calls that take a prompt back
/// (`Prompt.Dismiss`, only on a prompt that was never shown) never send one to it, and the crash
/// its releases before 51 have on dismissed prompts cannot be met (ARCHITECTURE §8). Run on
/// GNOME Keyring 48 (Debian 13) and 51 (Fedora 45).
#[tokio::test]
async fn gnome_keyring_never_hands_out_a_prompt_to_take_back() {
    for state in [
        KeyringState::Unlocked,
        KeyringState::Locked,
        KeyringState::Empty,
    ] {
        let bus = TestBus::builder().start_or_fail();
        let keyring = TestKeyring::start_or_fail(&bus, state).await;
        let prompter = FakePrompter::serve(&bus, [], PromptAnswer::Hang)
            .await
            .unwrap();
        let store = store_on(&bus).await;
        let refused = |error: &Error| match state {
            KeyringState::Unlocked => false,
            KeyringState::Locked => matches!(error, Error::Locked),
            KeyringState::Empty => matches!(error, Error::NoKeyring),
        };
        let tries = async |when: &str| {
            for key in ["one", "two"] {
                let stored = store
                    .store_without_prompt(
                        &account(key),
                        &label("a@example.com"),
                        &token("t"),
                        pending(),
                    )
                    .await;
                let deleted = store.delete_without_prompt(&account(key), pending()).await;
                match (&stored, &deleted) {
                    (Ok(()), Ok(1)) => assert_eq!(state, KeyringState::Unlocked, "{when}"),
                    (Err(stored), Err(deleted)) => assert!(
                        refused(stored) && refused(deleted),
                        "{state:?} {when}: {stored:?} {deleted:?}"
                    ),
                    other => panic!("{state:?} {when}: {other:?}"),
                }
            }
        };
        tries("at rest").await;
        if state == KeyringState::Unlocked {
            // Locked while it holds an item it had unlocked, then again unlocked by the user.
            store
                .store(
                    &account("kept"),
                    &label("a@example.com"),
                    &token("kept"),
                    pending(),
                )
                .await
                .unwrap();
            keyring.lock().await.unwrap();
            for result in [
                store
                    .store_without_prompt(
                        &account("kept"),
                        &label("a@example.com"),
                        &token("n"),
                        pending(),
                    )
                    .await,
                store
                    .delete_without_prompt(&account("kept"), pending())
                    .await
                    .map(drop),
            ] {
                assert!(matches!(result, Err(Error::Locked)), "{result:?}");
            }
        } else {
            // The same while the desktop's dialog for an unlock (or a new keyring) is open.
            let opened = store
                .unlock(async { eventually(|| !prompter.log().asked.is_empty()).await })
                .await;
            assert!(matches!(opened, Err(Error::Cancelled)), "{opened:?}");
            tries("with a dialog open").await;
            assert_eq!(prompter.log().asked.len(), 1);
            assert_eq!(prompter.log().stopped, 0);
        }
        // Still the same GNOME Keyring, answering.
        keyring.default_collection().await.unwrap();
    }
}
