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
    Backend as _, DaemonError,
    types::{
        AccountState, AccountSummary, SignOutResult, SignOutStep, StatusReason,
        WhenStoreUnreachable, codes,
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
    assert_eq!(world.queued(), [account.as_str()]);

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
    assert_eq!(world.queued(), [account.as_str()]);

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
            && file["accounts"][0]["other_client_ids"] == serde_json::json!([OWN_CLIENT_ID]);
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

/// The test collection of the fake service.
const LOGIN: &str = "/org/freedesktop/secrets/collection/login";

/// Puts a sign-in of `account` in the service, as the store saves one.
fn plant(service: &FakeService, account: &str) {
    let attributes = [
        ("xdg:schema", my_drive_secrets::SCHEMA),
        ("application", my_drive_secrets::APPLICATION),
        ("account", account),
    ];
    service.add_item(LOGIN, &attributes, b"planted", 0);
}

/// Waits until the service has shown `count` prompts that wait for the user.
async fn wait_open_prompts(service: &FakeService, count: usize) {
    eventually(|| {
        let open = service.open_prompts() == count;
        async move { open }
    })
    .await;
}

/// The prompts the file says are open for the account, or for its queued sign-in.
fn prompts_in_file(world: &World, list: &str) -> serde_json::Value {
    world.account_file_json()[list][0]["prompts"].clone()
}

/// Starts signing `account` in again, up to the store's prompt, which stays open.
async fn sign_in_again_up_to_the_prompt(
    daemon: &Daemon,
    service: &FakeService,
    account: &str,
) -> String {
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptHanging);
    let id = daemon
        .core
        .reauthenticate_account(caller(1), account.to_owned())
        .await
        .unwrap();
    wait_open_prompts(service, 1).await;
    id
}

/// Accepts the prompt left open, and waits until what it saved is deleted again.
async fn accept_late(service: &FakeService, account: &str) {
    let deletions = service.count("Delete");
    service.answer_open_prompts(true).await;
    eventually(|| {
        let deleted = service.count("Delete") > deletions && service.secrets_of(account).is_empty();
        async move { deleted }
    })
    .await;
}

/// Waits until no sign-in is queued for deletion.
async fn wait_queue_empty(world: &World) {
    eventually(|| {
        let empty = world.queued().is_empty();
        async move { empty }
    })
    .await;
}

/// Waits long enough for the store: changes and new entries bring the daemon back, not time.
fn no_timers(world: &mut World) {
    world.timing.retry_min = Duration::from_secs(60);
    world.timing.retry_max = Duration::from_secs(60);
}

/// Closes the collection the sign-ins are in and shows nothing of it, with another, open one as
/// the default: a KeePassXC database closed while another one is open.
fn hide_behind_another_default(service: &FakeService) {
    service.behaviour(|behaviour| behaviour.hide_locked = true);
    service.set_collection_locked(LOGIN, true);
    let other = service.add_collection("other", false);
    service.set_alias("default", &other);
}

/// Finding nothing proves nothing: the sign-in is in a closed keyring while another one is the
/// open default. The account goes, its sign-in stays queued, across a restart, and is deleted
/// when its keyring opens.
#[tokio::test]
async fn a_sign_out_that_finds_nothing_deletes_the_sign_in_once_its_keyring_opens() {
    let (mut world, service) = fake_world().await;
    no_timers(&mut world);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    hide_behind_another_default(&service);

    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    assert_eq!(
        daemon.core.list_accounts().await.unwrap(),
        Vec::<AccountSummary>::new()
    );
    assert_eq!(
        service.secrets_of(&account).len(),
        1,
        "still in its keyring"
    );
    assert_eq!(world.queued(), [account.as_str()]);
    daemon.stop().await;

    let daemon = world.core().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(world.queued(), [account.as_str()]);
    service.unlock_everything().await;
    wait_queue_empty(&world).await;
    assert_eq!(service.secrets_of(&account), Vec::<Vec<u8>>::new());
    daemon.stop().await;
}

/// No entry ends because nothing of it is found, or because of its age or the clock: it is there
/// after any number of passes and restarts, and ends when its sign-in turns up.
#[tokio::test]
async fn a_queued_sign_in_never_found_stays_queued() {
    let (world, service) = fake_world().await;
    let account = format!("{:032x}", 1);
    let file = serde_json::json!({
        "version": 3,
        "accounts": [],
        "pending_key_deletions": [{ "account": account }],
    });
    std::fs::create_dir_all(world.state_folder()).unwrap();
    std::fs::write(world.account_file(), file.to_string()).unwrap();
    for _ in 0..2 {
        let searches = service.count("SearchItems");
        let daemon = world.core().await;
        eventually(|| {
            let passes = service.count("SearchItems") >= searches + 3;
            async move { passes }
        })
        .await;
        assert_eq!(world.queued(), [account.as_str()]);
        daemon.stop().await;
    }
    plant(&service, &account);
    let daemon = world.core().await;
    wait_queue_empty(&world).await;
    assert_eq!(service.items().len(), 0);
    daemon.stop().await;
}

/// The keyring opens just after the daemon searched it: the account must not stay "missing"
/// until something else happens.
#[tokio::test]
async fn a_keyring_that_opens_during_the_search_is_searched_again() {
    let (mut world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    no_timers(&mut world);
    service.behaviour(|behaviour| {
        behaviour.hide_locked = true;
        behaviour.unlock_before = Some("ReadAlias");
    });
    service.set_collection_locked(LOGIN, true);
    let daemon = world.core().await;
    let checks = world.microsoft.script(|script| script.quota_requests);
    eventually(|| {
        let read = world.microsoft.script(|script| script.quota_requests) > checks;
        async move { read }
    })
    .await;
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    daemon.stop().await;
}

/// A sign-in that is missing comes back when its keyring opens, without a timer.
#[tokio::test]
async fn a_missing_sign_in_comes_back_with_its_keyring() {
    let (mut world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    no_timers(&mut world);
    hide_behind_another_default(&service);
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_eq!(status.reason, Some(StatusReason::Missing));
    let problem = daemon.core.account_problem(account.clone()).await.unwrap();
    let details = problem.details.unwrap();
    assert!(
        details.starts_with("my-drive error: missing\n"),
        "{details}"
    );
    service.unlock_everything().await;
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    let problem = daemon.core.account_problem(account.clone()).await.unwrap();
    assert_eq!(problem.details, None);
    daemon.stop().await;
}

/// The race the sign-out's lock is for: a rotated sign-in waits to be stored, the user signs
/// out directly, and what waited is given up with the account, even once prompts are allowed.
#[tokio::test]
async fn a_rotation_waiting_on_a_prompt_is_never_stored_after_a_sign_out() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::Prompt);
    let mut daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::KeyringLocked).await;
    let created = service.count("CreateItem");
    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    assert_eq!(service.secrets_of(&account), Vec::<Vec<u8>>::new());

    // The sign-out itself was the user's dealing with the store the rotation waited for.
    daemon.core.unlock_keyring().await;
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(service.count("CreateItem"), created);
    assert_eq!(service.count("Prompt"), 0);
    assert_eq!(service.secrets_of(&account), Vec::<Vec<u8>>::new());
    assert_eq!(world.queued(), Vec::<String>::new());
    daemon.stop().await;
}

/// One sign-in that cannot be deleted holds up no other, and a new entry is tried at once.
#[tokio::test]
async fn one_undeletable_entry_does_not_block_the_queue() {
    let (mut world, service) = fake_world().await;
    no_timers(&mut world);
    let mut daemon = world.core().await;
    let stuck = add(&world, &mut daemon, Account::Personal).await;
    let free = add(&world, &mut daemon, Account::Work).await;
    let item = service
        .items()
        .into_iter()
        .find(|item| item.attributes["account"] == stuck)
        .unwrap();
    let attributes: Vec<(&str, &str)> = item
        .attributes
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    service.set_item_locked(&item.path, true, Some(&attributes));

    let (result, _) = sign_out(&mut daemon, &stuck, WhenStoreUnreachable::Defer).await;
    assert_eq!(result, SignOutResult::Ok);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (result, _) = sign_out(&mut daemon, &free, WhenStoreUnreachable::Defer).await;
    assert_eq!(result, SignOutResult::Ok);
    eventually(|| {
        let only_stuck = world.queued() == [stuck.as_str()];
        async move { only_stuck }
    })
    .await;
    assert_eq!(service.secrets_of(&free), Vec::<Vec<u8>>::new());
    assert_eq!(service.secrets_of(&stuck).len(), 1);
    daemon.stop().await;
}

/// A prompt the user leaves open for one queued sign-in does not hold up a new entry.
#[tokio::test]
async fn an_open_prompt_does_not_block_the_queue() {
    let (mut world, service) = fake_world().await;
    no_timers(&mut world);
    let mut daemon = world.core().await;
    let first = add(&world, &mut daemon, Account::Personal).await;
    let second = add(&world, &mut daemon, Account::Work).await;
    service.behaviour(|behaviour| behaviour.delete = ChangeMode::PromptHanging);
    sign_out(&mut daemon, &first, WhenStoreUnreachable::Defer).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    daemon.core.unlock_keyring().await;
    eventually(|| {
        let prompted = service.count("Prompt") == 1;
        async move { prompted }
    })
    .await;
    service.behaviour(|behaviour| behaviour.delete = ChangeMode::AtOnce);
    sign_out(&mut daemon, &second, WhenStoreUnreachable::Defer).await;
    wait_queue_empty(&world).await;
    assert_eq!(service.items().len(), 0);
    daemon.stop().await;
}

/// A store that answers `IsLocked` while it says it is unlocked is asked again with a growing
/// wait, not in a loop: reading, storing a rotation, and deleting.
#[tokio::test]
async fn a_store_that_contradicts_itself_is_not_asked_in_a_loop() {
    // One try a second: four in three seconds, and one for a change the service announces. A
    // loop makes more, however slow the machine: a try takes some milliseconds.
    const TRIES: usize = 5;
    const WINDOW: Duration = Duration::from_secs(3);
    let (mut world, service) = fake_world().await;
    world.timing.retry_min = Duration::from_secs(1);
    world.timing.retry_max = Duration::from_secs(1);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    // The writer of a rotation.
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::ClaimsLocked);
    let before = service.count("CreateItem");
    let daemon = world.core().await;
    tokio::time::sleep(WINDOW).await;
    let tries = service.count("CreateItem") - before;
    assert!((2..=TRIES).contains(&tries), "{tries} writes");
    daemon.stop().await;

    // Reading the sign-in.
    let item = service.items()[0].clone();
    let attributes: Vec<(&str, &str)> = item
        .attributes
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    service.set_item_locked(&item.path, true, Some(&attributes));
    let before = service.count("SearchItems");
    let mut daemon = world.core().await;
    tokio::time::sleep(WINDOW).await;
    let tries = service.count("SearchItems") - before;
    assert!((2..=TRIES).contains(&tries), "{tries} reads");

    // Deleting it.
    sign_out(&mut daemon, &account, WhenStoreUnreachable::Defer).await;
    let before = service.count("SearchItems");
    tokio::time::sleep(WINDOW).await;
    let tries = service.count("SearchItems") - before;
    assert!((2..=TRIES).contains(&tries), "{tries} deletions");
    assert_eq!(world.queued(), [account]);
    daemon.stop().await;
}

/// A check cut short by a change of the sign-in no longer reads as running.
#[tokio::test]
async fn a_check_cut_short_is_no_longer_running() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    // The check at start hangs at Microsoft.
    world
        .microsoft
        .script(|script| script.identity_delay = Duration::from_secs(60));
    let refreshes = world.microsoft.script(|script| script.refreshes.len());
    let daemon = world.core().await;
    eventually(|| {
        let asked = world.microsoft.script(|script| script.refreshes.len()) > refreshes;
        async move { asked }
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let storage = daemon.core.account_storage(account.clone()).await.unwrap();
    assert!(storage.checking);

    // Signing in again stops it, and waits for the user at the password store.
    world
        .microsoft
        .script(|script| script.identity_delay = Duration::ZERO);
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptHanging);
    daemon
        .core
        .reauthenticate_account(caller(1), account.clone())
        .await
        .unwrap();
    eventually(|| {
        let prompted = service.count("Prompt") == 1;
        async move { prompted }
    })
    .await;
    let storage = daemon.core.account_storage(account.clone()).await.unwrap();
    assert!(!storage.checking);
    daemon.stop().await;
}

/// Changes of client id cancelled one after another, each while the store saves the new
/// sign-in: any of them may be the one it saved, so none of the ids is lost, and the account
/// ends with the one that works.
#[tokio::test]
async fn several_changes_of_client_id_cut_short_lose_none_of_them() {
    const SECOND_OWN: &str = "22345678-90ab-cdef-1234-567890abcdef";
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let builtin = world.account_file_json()["accounts"][0]["client_id"].clone();
    // No check may settle the ids in between.
    world
        .microsoft
        .script(|script| script.refresh = common::RefreshAnswer::ServerError);

    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptDoingItAndHanging);
    for (n, client_id) in [OWN_CLIENT_ID, SECOND_OWN].into_iter().enumerate() {
        if n == 1 {
            service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptHanging);
        }
        let prompts = service.count("Prompt");
        let id = daemon
            .core
            .set_client_id(caller(1), account.clone(), Some(client_id.to_owned()))
            .await
            .unwrap();
        eventually(|| {
            let prompted = service.count("Prompt") > prompts;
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
    }
    eventually(|| {
        let file = world.account_file_json();
        let kept = file["accounts"][0]["client_id"] == builtin
            && file["accounts"][0]["other_client_ids"]
                == serde_json::json!([OWN_CLIENT_ID, SECOND_OWN]);
        async move { kept }
    })
    .await;
    daemon.stop().await;

    // The store saved the first change's sign-in, which works for that id alone.
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::AtOnce);
    world.microsoft.script(|script| {
        script.refresh = common::RefreshAnswer::Rotate;
        script.refuse_refresh_for =
            vec![builtin.as_str().unwrap().to_owned(), SECOND_OWN.to_owned()];
    });
    let daemon = world.core().await;
    eventually(|| {
        let file = world.account_file_json();
        let settled = file["accounts"][0]["client_id"] == OWN_CLIENT_ID
            && file["accounts"][0].get("other_client_ids").is_none();
        async move { settled }
    })
    .await;
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    daemon.stop().await;
}

/// With the queue full, a new "Remove anyway" and a new account are refused, and no entry is
/// given up.
#[tokio::test]
async fn a_full_queue_refuses_new_entries_and_keeps_the_old_ones() {
    let (mut world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    let mut file = world.account_file_json();
    let queue: Vec<_> = (0..10_000_u32)
        .map(|n| serde_json::json!({ "account": format!("f{n:031x}") }))
        .collect();
    file["pending_key_deletions"] = queue.into();
    std::fs::write(world.account_file(), file.to_string()).unwrap();
    // The store does not answer, so the queue stays as it is.
    no_timers(&mut world);
    service.behaviour(|behaviour| {
        behaviour.silent.insert("SearchItems");
    });

    let mut daemon = world.core().await;
    let id = daemon
        .core
        .sign_out(caller(1), account.clone(), WhenStoreUnreachable::Defer)
        .await
        .unwrap();
    let steps = daemon.events.sign_out(&id).await;
    let Some(SignOutStep::Finished {
        result, details, ..
    }) = steps.last()
    else {
        panic!("no end: {steps:?}");
    };
    assert_eq!(*result, SignOutResult::Failed);
    assert!(
        details.as_ref().unwrap().contains("the list is full"),
        "{details:?}"
    );
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1);
    let queued = world.queued();
    assert_eq!(queued.len(), 10_000);
    assert_eq!(queued[0], format!("f{:031x}", 0));
    assert!(matches!(
        daemon
            .core
            .begin_sign_in(caller(1), "onedrive".to_owned(), None)
            .await,
        Err(DaemonError::Failed(_))
    ));
    daemon.stop().await;
}

/// A sign-in again is cancelled at the store's prompt, the account is signed out, and only then
/// the user accepts the prompt: the store saves the sign-in, and it is deleted again. The entry
/// outlives its first deletion, a second late sign-in too, and a restart, until the service that
/// may still have a prompt open is gone.
#[tokio::test]
async fn a_prompt_accepted_after_the_sign_out_leaves_no_sign_in() {
    let (mut world, service) = fake_world().await;
    no_timers(&mut world);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let id = sign_in_again_up_to_the_prompt(&daemon, &service, &account).await;
    daemon
        .core
        .cancel_sign_in(caller(1), id.clone())
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    assert_eq!(end.unwrap_err().code, codes::ABORTED);

    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    assert_eq!(service.secrets_of(&account), Vec::<Vec<u8>>::new());
    assert_eq!(world.queued(), [account.as_str()]);
    accept_late(&service, &account).await;
    assert_eq!(world.queued(), [account.as_str()]);
    daemon.stop().await;

    let daemon = world.core().await;
    plant(&service, &account);
    service.announce().await;
    eventually(|| {
        let gone = service.secrets_of(&account).is_empty();
        async move { gone }
    })
    .await;
    assert_eq!(world.queued(), [account.as_str()]);

    // The password store is replaced: what it saved until then is found once more, and that is
    // the end of it.
    service.quit().await;
    let service = FakeService::with_default_keyring(&world.bus, Behaviour::default()).await;
    plant(&service, &account);
    service.announce().await;
    wait_queue_empty(&world).await;
    assert_eq!(service.items().len(), 0);
    daemon.stop().await;
}

/// The same when the sign-out itself cuts the sign-in again short, with **Remove anyway** and
/// without.
#[tokio::test]
async fn a_sign_out_that_cancels_a_sign_in_at_its_prompt_remembers_it() {
    for when in [WhenStoreUnreachable::Refuse, WhenStoreUnreachable::Defer] {
        let (world, service) = fake_world().await;
        let mut daemon = world.core().await;
        let account = add(&world, &mut daemon, Account::Personal).await;
        sign_in_again_up_to_the_prompt(&daemon, &service, &account).await;
        let (result, _) = sign_out(&mut daemon, &account, when).await;
        assert_eq!(result, SignOutResult::Ok);
        eventually(|| {
            let gone = service.secrets_of(&account).is_empty();
            async move { gone }
        })
        .await;
        accept_late(&service, &account).await;
        assert_eq!(world.queued(), [account.as_str()], "{when:?}");
        daemon.stop().await;
    }
}

/// The same for a rotated sign-in whose prompt the user left open.
#[tokio::test]
async fn a_rotation_accepted_after_the_sign_out_is_deleted_again() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptHanging);
    let mut daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::KeyringLocked).await;
    daemon.core.unlock_keyring().await;
    wait_open_prompts(&service, 1).await;
    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    accept_late(&service, &account).await;
    assert_eq!(world.queued(), [account.as_str()]);
    daemon.stop().await;
}

/// The prompt is in the file before the user can see it, so a daemon that stops there, or is
/// killed, still knows of it at its next start.
#[tokio::test]
async fn a_prompt_left_by_a_stopped_daemon_is_remembered() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    sign_in_again_up_to_the_prompt(&daemon, &service, &account).await;
    assert_eq!(prompts_in_file(&world, "accounts")[0]["open"], 1);
    assert_eq!(
        prompts_in_file(&world, "accounts")[0]["service"],
        service.unique_name().as_str()
    );
    daemon.stop().await;

    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::AtOnce);
    let mut daemon = world.core().await;
    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    assert_eq!(
        prompts_in_file(&world, "pending_key_deletions")[0]["open"],
        1
    );
    accept_late(&service, &account).await;
    daemon.stop().await;
}

/// A prompt the user answered, either way, or whose service is gone leaves nothing to remember:
/// the sign-out queues nothing.
#[tokio::test]
async fn an_answered_prompt_is_not_waited_for() {
    let (world, service) = fake_world().await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    for mode in [ChangeMode::Prompt, ChangeMode::PromptDismissed] {
        service.behaviour(|behaviour| behaviour.create_item = mode);
        let prompts = service.count("Prompt");
        let id = daemon
            .core
            .reauthenticate_account(caller(1), account.clone())
            .await
            .unwrap();
        let (_, end) = daemon.events.sign_in(&id).await;
        assert_eq!(end.is_ok(), mode == ChangeMode::Prompt, "{end:?}");
        assert!(service.count("Prompt") > prompts);
        service.behaviour(|behaviour| behaviour.create_item = ChangeMode::AtOnce);
        eventually(|| {
            let none = prompts_in_file(&world, "accounts").is_null();
            async move { none }
        })
        .await;
    }

    let id = sign_in_again_up_to_the_prompt(&daemon, &service, &account).await;
    daemon
        .core
        .cancel_sign_in(caller(1), id.clone())
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    assert_eq!(end.unwrap_err().code, codes::ABORTED);
    service.quit().await;
    let service = FakeService::with_default_keyring(&world.bus, Behaviour::default()).await;
    plant(&service, &account);
    let (result, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    assert_eq!(world.queued(), Vec::<String>::new());
    assert_eq!(service.items().len(), 0);
    daemon.stop().await;
}

/// What the user starts with the store.
#[derive(Debug, Clone, Copy)]
enum Starts {
    SignIn,
    SignOut,
    Unlock,
}

/// Lets the user start `what` with a prompt of its own; ends when it is done.
async fn start(
    world: &World,
    daemon: &mut Daemon,
    service: &FakeService,
    other: &str,
    what: Starts,
) {
    match what {
        Starts::SignIn => {
            service.behaviour(|behaviour| behaviour.create_item = ChangeMode::Prompt);
            add(world, daemon, Account::OtherPersonal).await;
        }
        Starts::SignOut => {
            service.behaviour(|behaviour| behaviour.delete = ChangeMode::Prompt);
            let (result, _) = sign_out(daemon, other, WhenStoreUnreachable::Refuse).await;
            assert_eq!(result, SignOutResult::Ok);
        }
        Starts::Unlock => {
            service.set_collection_locked(LOGIN, true);
            daemon.core.unlock_keyring().await;
            let store = world.store().await;
            eventually(|| {
                let availability = store.availability();
                async move {
                    availability.await.unwrap() == my_drive_secrets::Availability::Unlocked
                }
            })
            .await;
        }
    }
}

/// The deletion worker's prompt, left open, holds up nothing the user starts, and what the user
/// did allows it to ask once more afterwards.
#[tokio::test]
async fn the_users_own_work_never_waits_behind_a_forgotten_prompt() {
    for what in [Starts::SignIn, Starts::SignOut, Starts::Unlock] {
        let (mut world, service) = fake_world().await;
        no_timers(&mut world);
        let mut daemon = world.core().await;
        let removed = add(&world, &mut daemon, Account::Personal).await;
        let other = add(&world, &mut daemon, Account::Work).await;
        service.behaviour(|behaviour| behaviour.delete = ChangeMode::PromptHanging);
        sign_out(&mut daemon, &removed, WhenStoreUnreachable::Defer).await;
        daemon.core.unlock_keyring().await;
        wait_open_prompts(&service, 1).await;
        // From here on every new prompt is accepted at once; the open one stays open.
        service.behaviour(|behaviour| behaviour.delete = ChangeMode::Prompt);
        let started = start(&world, &mut daemon, &service, &other, what);
        tokio::time::timeout(Duration::from_secs(15), started)
            .await
            .unwrap_or_else(|_| panic!("{what:?} waits behind the worker's prompt"));
        wait_queue_empty(&world).await;
        assert_eq!(service.secrets_of(&removed), Vec::<Vec<u8>>::new());
        daemon.stop().await;
    }
}

/// The user's action counts although it comes while the worker, its own prompt let go of, waits
/// for the user's work to be over: the queued deletion is asked for again after it.
#[tokio::test]
async fn an_action_during_the_wait_for_the_users_work_counts() {
    let (mut world, service) = fake_world().await;
    no_timers(&mut world);
    let mut daemon = world.core().await;
    let removed = add(&world, &mut daemon, Account::Personal).await;
    let other = add(&world, &mut daemon, Account::Work).await;
    service.behaviour(|behaviour| behaviour.delete = ChangeMode::PromptHanging);
    sign_out(&mut daemon, &removed, WhenStoreUnreachable::Defer).await;
    daemon.core.unlock_keyring().await;
    wait_open_prompts(&service, 1).await;

    let out = daemon
        .core
        .sign_out(caller(1), other.clone(), WhenStoreUnreachable::Refuse)
        .await
        .unwrap();
    wait_open_prompts(&service, 2).await;
    // The worker has let go and waits.
    tokio::time::sleep(Duration::from_millis(500)).await;
    service.behaviour(|behaviour| behaviour.delete = ChangeMode::Prompt);
    service.answer_newest_prompt(true).await;
    daemon.events.sign_out(&out).await;
    wait_queue_empty(&world).await;
    assert_eq!(service.items().len(), 0);
    daemon.stop().await;
}

/// Nor does the prompt of a rotated sign-in; it is asked for again once the user's work is done.
#[tokio::test]
async fn the_users_own_work_never_waits_behind_a_rotations_prompt() {
    let (mut world, service) = fake_world().await;
    no_timers(&mut world);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let other = add(&world, &mut daemon, Account::Work).await;
    daemon.stop().await;
    let before = service.secrets_of(&account);
    service.behaviour(|behaviour| behaviour.create_item = ChangeMode::PromptHanging);
    let mut daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::KeyringLocked).await;
    wait_state(&daemon, &other, AccountState::KeyringLocked).await;
    daemon.core.unlock_keyring().await;
    wait_open_prompts(&service, 1).await;

    service.behaviour(|behaviour| {
        behaviour.create_item = ChangeMode::Prompt;
        behaviour.delete = ChangeMode::Prompt;
    });
    let started = start(&world, &mut daemon, &service, &other, Starts::SignOut);
    tokio::time::timeout(Duration::from_secs(15), started)
        .await
        .expect("the sign-out waits behind the rotation's prompt");
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    eventually(|| {
        let stored = service.secrets_of(&account);
        let renewed = stored.len() == 1 && stored != before;
        async move { renewed }
    })
    .await;
    daemon.stop().await;
}

/// One unlock is enough for a queued deletion that is both behind the lock and wants a prompt:
/// the user's action counts for what is only found out after it.
#[tokio::test]
async fn an_unlock_counts_for_a_prompt_needed_only_after_it() {
    let (mut world, service) = fake_world().await;
    no_timers(&mut world);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    service.behaviour(|behaviour| behaviour.delete = ChangeMode::Prompt);
    service.set_collection_locked(LOGIN, true);
    sign_out(&mut daemon, &account, WhenStoreUnreachable::Defer).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(service.count("Prompt"), 0);
    daemon.core.unlock_keyring().await;
    wait_queue_empty(&world).await;
    assert_eq!(service.items().len(), 0);
    // The unlock's and the deletion's.
    assert_eq!(service.count("Prompt"), 2);
    daemon.stop().await;
}
