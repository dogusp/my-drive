//! The password store in the states the reviews probed (ARCHITECTURE §8; DESIGN §9.4): a
//! keyring that is not open is never taken for one without the sign-in, work the user did not
//! start never shows a prompt, and a sign-out that races a rotation or a sign-in again leaves
//! nothing behind. Against a real GNOME Keyring on a private bus (its keyring file hidden to
//! close it) and against the programmable Secret Service of `crates/secrets`' tests, for what
//! GNOME Keyring cannot be made to do.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

#[allow(
    dead_code,
    unreachable_pub,
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "the fake Secret Service of crates/secrets' tests; this file uses part of it"
)]
#[path = "../../secrets/tests/support/mod.rs"]
mod fake_service;

use std::time::Duration;

use common::{Account, Daemon, OWN_CLIENT_ID, World, caller, eventually, stored_sign_ins};
use fake_service::{Behaviour, ChangeMode, FakeService};
use my_drive_ipc::{
    Backend as _,
    types::{
        AccountState, AccountSummary, SignOutResult, SignOutStep, WhenStoreUnreachable, codes,
    },
};
use my_drive_test_bus::keyring::{FakePrompter, KeyringState, PromptAnswer};

/// Signs `account` in as a new account; returns its id once its first check ended.
async fn add(world: &World, daemon: &mut Daemon, account: Account) -> String {
    world.microsoft.script(|script| script.sign_in_as = account);
    let id = daemon
        .core
        .begin_sign_in(caller(1), "onedrive".to_owned(), None)
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    let account = end.unwrap();
    let core = daemon.core.clone();
    let checked = account.clone();
    eventually(|| {
        let core = core.clone();
        let account = checked.clone();
        async move {
            let storage = core.account_storage(account).await.unwrap();
            storage.updated_at.is_some() && !storage.checking
        }
    })
    .await;
    account
}

/// Waits until the account is in `state`.
async fn wait_state(daemon: &Daemon, account: &str, state: AccountState) {
    let core = daemon.core.clone();
    let account = account.to_owned();
    eventually(|| {
        let core = core.clone();
        let account = account.clone();
        async move { core.account_status(account).await.unwrap().state == state }
    })
    .await;
}

/// Signs `account` out and returns how it ended, with its steps.
async fn sign_out(
    daemon: &mut Daemon,
    account: &str,
    when: WhenStoreUnreachable,
) -> (SignOutResult, Vec<SignOutStep>) {
    let id = daemon
        .core
        .sign_out(caller(1), account.to_owned(), when)
        .await
        .unwrap();
    let steps = daemon.events.sign_out(&id).await;
    let Some(SignOutStep::Finished { result, .. }) = steps.last().cloned() else {
        panic!("no end: {steps:?}");
    };
    (result, steps)
}

/// Closes the test keyring the way a keyring file that is not there does: the daemon restarts
/// without its files, so it shows no keyring at all. Returns where the files were moved.
async fn hide_keyring_files(world: &mut World) -> std::path::PathBuf {
    let keyring = world.keyring.as_mut().unwrap();
    keyring.kill();
    let folder = keyring.keyring_folder();
    let hidden = folder.with_file_name("keyrings.hidden");
    std::fs::rename(&folder, &hidden).unwrap();
    keyring.restart(&world.bus, false).await.unwrap();
    hidden
}

/// Puts the keyring files back and starts the keyring again, unlocked.
async fn restore_keyring_files(world: &mut World, hidden: &std::path::Path) {
    let keyring = world.keyring.as_mut().unwrap();
    keyring.kill();
    let folder = keyring.keyring_folder();
    if folder.exists() {
        std::fs::remove_dir_all(&folder).unwrap();
    }
    std::fs::rename(hidden, &folder).unwrap();
    keyring.restart(&world.bus, true).await.unwrap();
}

/// A world on the fake Secret Service, with an unlocked default keyring.
async fn fake_world() -> (World, FakeService) {
    let world = World::new(None).await;
    let service = FakeService::with_default_keyring(&world.bus, Behaviour::default()).await;
    (world, service)
}

/// Probe: a sign-out while the keyring holding the sign-in is not open. Nothing found is not
/// "deleted": the daemon asks the store to open a keyring, the user dismisses it, and the
/// account and its sign-in stay.
#[tokio::test]
async fn a_sign_out_never_takes_a_closed_keyring_for_an_empty_one() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    let hidden = hide_keyring_files(&mut world).await;
    let prompter = FakePrompter::serve(&world.bus, [], PromptAnswer::Dismiss)
        .await
        .unwrap();
    let mut daemon = world.core().await;
    let (result, steps) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::KeyringStillLocked, "{steps:?}");
    assert!(steps.contains(&SignOutStep::WaitingForKeyring), "{steps:?}");
    assert!(
        !prompter.log().asked.is_empty(),
        "the store was asked to open a keyring"
    );
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1);
    let file = world.account_file_json();
    assert_eq!(file["accounts"].as_array().unwrap().len(), 1);
    assert!(file["accounts"][0].get("pending").is_none());
    daemon.stop().await;

    restore_keyring_files(&mut world, &hidden).await;
    assert!(
        stored_sign_ins(world.keyring())
            .await
            .contains_key(&account)
    );
}

/// Probe: a sign-out cut short (the `signing_out` mark in the file) finishes at start by
/// queueing the deletion; while the keyring is not open the entry stays, and it is deleted as
/// soon as the keyring comes back, without a prompt and without waiting for a timer.
#[tokio::test]
async fn a_sign_out_cut_short_waits_for_the_closed_keyring() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    let mut file = world.account_file_json();
    file["accounts"][0]["pending"] = "signing_out".into();
    std::fs::write(world.account_file(), file.to_string()).unwrap();

    let hidden = hide_keyring_files(&mut world).await;
    // Long waits, so only the keyring's return can explain a prompt deletion.
    world.timing.retry_min = Duration::from_secs(60);
    world.timing.retry_max = Duration::from_secs(60);
    let daemon = world.core().await;
    assert_eq!(
        daemon.core.list_accounts().await.unwrap(),
        Vec::<AccountSummary>::new()
    );
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(
        world.account_file_json()["pending_key_deletions"],
        serde_json::json!([account])
    );

    restore_keyring_files(&mut world, &hidden).await;
    eventually(|| {
        let empty = world.account_file_json()["pending_key_deletions"]
            .as_array()
            .unwrap()
            .is_empty();
        async move { empty }
    })
    .await;
    assert_eq!(stored_sign_ins(world.keyring()).await.len(), 0);
    daemon.stop().await;
}

/// A rotated sign-in the store wants a prompt for is not stored behind the user's back: the
/// account reads "keyring locked" until the user unlocks, and only then is the prompt shown.
#[tokio::test]
async fn a_rotation_waits_for_the_user_instead_of_prompting() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    let before = service.secrets_of(&account);

    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::Prompt);
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::KeyringLocked).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(service.count("Prompt"), 0);
    assert_eq!(service.secrets_of(&account), before);

    daemon.core.unlock_keyring().await;
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    eventually(|| {
        let changed = service.secrets_of(&account) != before;
        async move { changed }
    })
    .await;
    assert_eq!(service.count("Prompt"), 1);
    daemon.stop().await;
}

/// A queued deletion the store wants a prompt for waits for the user too.
#[tokio::test]
async fn a_queued_deletion_waits_for_the_user_instead_of_prompting() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    service.behaviour(|behaviour| behaviour.delete = ChangeMode::Prompt);
    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Defer).await;
    assert_eq!(result, SignOutResult::Ok);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(service.count("Prompt"), 0);
    assert_eq!(service.secrets_of(&account).len(), 1);
    assert_eq!(
        world.account_file_json()["pending_key_deletions"],
        serde_json::json!([account])
    );

    daemon.core.unlock_keyring().await;
    eventually(|| {
        let gone = service.secrets_of(&account).is_empty();
        async move { gone }
    })
    .await;
    assert_eq!(service.count("Prompt"), 1);
    eventually(|| {
        let empty = world.account_file_json()["pending_key_deletions"]
            .as_array()
            .unwrap()
            .is_empty();
        async move { empty }
    })
    .await;
    daemon.stop().await;
}

/// Probe: a rotation waiting to be stored, and a sign-in again whose sign-in the store saved
/// but whose prompt never ended, are both cut short by a sign-out. Nothing of either is stored
/// after the deletion, not even when the user unlocks afterwards.
#[tokio::test]
async fn a_sign_out_leaves_no_rotation_and_no_sign_in_again_behind() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    // A rotation waits: the store wants a prompt, which background work does not show.
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::Prompt);
    let mut daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::KeyringLocked).await;

    // A sign-in again reaches the store, which saves it and never ends its prompt.
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptDoingItAndHanging);
    let again = daemon
        .core
        .reauthenticate_account(caller(1), account.clone())
        .await
        .unwrap();
    eventually(|| {
        let prompted = service.count("Prompt") == 1;
        async move { prompted }
    })
    .await;

    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    let (_, end) = daemon.events.sign_in(&again).await;
    assert_eq!(end.unwrap_err().code, codes::ABORTED);
    let created = service.count("CreateItem");
    assert_eq!(service.secrets_of(&account), Vec::<Vec<u8>>::new());

    // The user unlocks: what waited was given up with the account.
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::AtOnce);
    daemon.core.unlock_keyring().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(service.secrets_of(&account), Vec::<Vec<u8>>::new());
    assert_eq!(service.count("CreateItem"), created);
    assert_eq!(
        daemon.core.list_accounts().await.unwrap(),
        Vec::<AccountSummary>::new()
    );
    daemon.stop().await;
}

/// A new account whose sign-in is cancelled while the store saves it: the store did save it,
/// so it is deleted again, and no account is left.
#[tokio::test]
async fn cancelling_while_the_store_saves_a_new_sign_in_leaves_nothing() {
    let (world, service) = fake_world().await;
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptDoingItAndHanging);
    let mut daemon = world.core().await;
    let id = daemon
        .core
        .begin_sign_in(caller(1), "onedrive".to_owned(), None)
        .await
        .unwrap();
    eventually(|| {
        let prompted = service.count("Prompt") == 1;
        async move { prompted }
    })
    .await;
    assert_eq!(service.items().len(), 1);
    daemon
        .core
        .cancel_sign_in(caller(1), id.clone())
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    assert_eq!(end.unwrap_err().code, codes::ABORTED);
    eventually(|| {
        let gone = service.items().is_empty();
        async move { gone }
    })
    .await;
    assert_eq!(
        daemon.core.list_accounts().await.unwrap(),
        Vec::<AccountSummary>::new()
    );
    eventually(|| {
        let empty = world.account_file_json()["pending_key_deletions"]
            .as_array()
            .unwrap()
            .is_empty();
        async move { empty }
    })
    .await;
    daemon.stop().await;
}

/// A change of client id cancelled while the store saves the new sign-in: the store may have
/// saved it, so the new id stays beside the old one and the account tries both.
#[tokio::test]
async fn cancelling_a_change_of_client_id_while_storing_keeps_both_ids() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let builtin = world.account_file_json()["accounts"][0]["client_id"].clone();

    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptHanging);
    let id = daemon
        .core
        .set_client_id(caller(1), account.clone(), Some(OWN_CLIENT_ID.to_owned()))
        .await
        .unwrap();
    eventually(|| {
        let prompted = service.count("Prompt") == 1;
        async move { prompted }
    })
    .await;
    daemon
        .core
        .cancel_sign_in(caller(1), id.clone())
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    assert_eq!(end.unwrap_err().code, codes::ABORTED);
    eventually(|| {
        let file = world.account_file_json();
        let kept = file["accounts"][0]["client_id"] == builtin
            && file["accounts"][0]["previous_client_id"] == OWN_CLIENT_ID;
        async move { kept }
    })
    .await;
    daemon.stop().await;
}

/// Two sign-ins of the same new account at once end with one account and one stored sign-in.
#[tokio::test]
async fn two_sign_ins_of_the_same_new_account_add_it_once() {
    let (world, service) = fake_world().await;
    world
        .microsoft
        .script(|script| script.sign_in_as = Account::Personal);
    let mut daemon = world.core().await;
    let first = daemon
        .core
        .begin_sign_in(caller(1), "onedrive".to_owned(), None)
        .await
        .unwrap();
    let second = daemon
        .core
        .begin_sign_in(caller(2), "onedrive".to_owned(), None)
        .await
        .unwrap();
    let (_, one) = daemon.events.sign_in(&first).await;
    let (_, two) = daemon.events.sign_in(&second).await;
    let (added, refused) = match (one, two) {
        (Ok(added), Err(refused)) | (Err(refused), Ok(added)) => (added, refused),
        other => panic!("expected one account and one refusal: {other:?}"),
    };
    assert_eq!(refused.code, codes::ALREADY_ADDED);
    assert_eq!(refused.account_id.as_deref(), Some(added.as_str()));
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1);
    eventually(|| {
        let one_item = service.items().len() == 1;
        async move { one_item }
    })
    .await;
    assert_eq!(service.secrets_of(&added).len(), 1);
    daemon.stop().await;
}

/// `CheckNow` on an account waiting for the store wakes it at most once per gap: a program
/// calling it in a loop cannot make the daemon read the store in a loop.
#[tokio::test]
async fn check_now_on_a_blocked_account_reads_the_store_once_per_gap() {
    let (mut world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    service.behaviour(|behaviour| {
        behaviour.unlock = fake_service::UnlockMode::Elsewhere;
    });
    service.set_collection_locked("/org/freedesktop/secrets/collection/login", true);
    world.timing.check_now_gap = Duration::from_millis(500);
    world.timing.retry_min = Duration::from_secs(60);
    world.timing.retry_max = Duration::from_secs(60);
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::KeyringLocked).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let searches = service.count("SearchItems");
    for _ in 0..20 {
        daemon.core.check_now(account.clone()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        service.count("SearchItems") <= searches + 1,
        "{} searches after 20 requests",
        service.count("SearchItems") - searches
    );
    daemon.stop().await;
}
