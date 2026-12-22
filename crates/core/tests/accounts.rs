//! Accounts over their life (ARCHITECTURE §5, §8; DESIGN §5.2, §5.5, §9.4): loaded at start with
//! their identity checked first, refreshed tokens stored, signed in again only as themselves,
//! renamed, checked on request, signed out, and the queue of sign-ins to delete, across restarts
//! of the core. Against a real GNOME Keyring on a private bus and a fake Microsoft (`common`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::time::Duration;

use common::{
    Account, Daemon, OWN_CLIENT_ID, QuotaAnswer, RefreshAnswer, World, caller, eventually,
    stored_sign_ins,
};
use my_drive_ipc::{
    Backend as _, DaemonError, Event,
    types::{
        AccountState, AccountSummary, Page, RenameResult, SignOutResult, SignOutStep, StatusReason,
        StorageError, WhenStoreUnreachable, codes,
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
    wait_checked(daemon, &account).await;
    account
}

/// Waits until the account's storage was read.
async fn wait_checked(daemon: &Daemon, account: &str) {
    let core = daemon.core.clone();
    let account = account.to_owned();
    eventually(|| {
        let core = core.clone();
        let account = account.clone();
        async move {
            let storage = core.account_storage(account).await.unwrap();
            storage.updated_at.is_some() && !storage.checking
        }
    })
    .await;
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

/// Signs `account` out and returns how it ended.
async fn sign_out(
    daemon: &mut Daemon,
    account: &str,
    when: WhenStoreUnreachable,
) -> (SignOutResult, Option<StatusReason>, Vec<SignOutStep>) {
    let id = daemon
        .core
        .sign_out(caller(1), account.to_owned(), when)
        .await
        .unwrap();
    let steps = daemon.events.sign_out(&id).await;
    let Some(SignOutStep::Finished { result, reason, .. }) = steps.last().cloned() else {
        panic!("no end: {steps:?}");
    };
    (result, reason, steps)
}

#[tokio::test]
async fn at_start_the_sign_in_is_loaded_checked_and_its_rotation_stored() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    let daemon = world.core().await;
    let accounts = daemon.core.list_accounts().await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].id, account);
    // The stored refresh token is used, and the one Microsoft rotated to replaces it.
    let keyring = world.keyring();
    eventually(|| async {
        stored_sign_ins(keyring)
            .await
            .get(&account)
            .map(|(_, token)| token.clone())
            == Some("fake-refresh-token-2".to_owned())
    })
    .await;
    assert_eq!(
        world.microsoft.script(|script| script.refreshes.clone()),
        ["fake-refresh-token-1"]
    );
    wait_checked(&daemon, &account).await;
    assert_eq!(
        daemon
            .core
            .account_status(account.clone())
            .await
            .unwrap()
            .state,
        AccountState::SetupNotFinished
    );
    assert!(!common::appears_under(
        world.state.path(),
        "fake-refresh-token"
    ));
    daemon.stop().await;
}

#[tokio::test]
async fn another_accounts_tokens_sign_the_account_out_and_are_not_used() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Work).await;
    daemon.stop().await;

    // Microsoft hands out tokens of another user for the stored refresh token.
    world
        .microsoft
        .script(|script| script.refresh = RefreshAnswer::As(Account::OtherWork));
    let quota_before = world.microsoft.script(|script| script.quota_requests);
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_eq!(status.reason, Some(StatusReason::AccountMismatch));
    assert_eq!(
        daemon
            .core
            .account_storage(account.clone())
            .await
            .unwrap()
            .last_error,
        Some(StorageError::NeedsSignIn)
    );
    // Nothing of it was used, and its rotated refresh token was not stored.
    assert_eq!(
        world.microsoft.script(|script| script.quota_requests),
        quota_before
    );
    assert_eq!(
        stored_sign_ins(world.keyring()).await[&account].1,
        "fake-refresh-token-1"
    );
    daemon.stop().await;

    // It stays signed out across a restart, without asking Microsoft again.
    let refreshes = world.microsoft.script(|script| script.refreshes.len());
    let daemon = world.core().await;
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_eq!(status.state, AccountState::SignedOut);
    assert_eq!(status.reason, Some(StatusReason::AccountMismatch));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        world.microsoft.script(|script| script.refreshes.len()),
        refreshes
    );
    daemon.stop().await;
}

#[tokio::test]
async fn graph_disagreeing_with_the_sign_in_uses_nothing() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Work).await;
    daemon.stop().await;

    // Graph describes another user than the one the ID token names: the identity check fails,
    // the storage is not read, and the account is retried later rather than signed out.
    world
        .microsoft
        .script(|script| script.graph_as = Some(Account::OtherWork));
    let quota_before = world.microsoft.script(|script| script.quota_requests);
    let daemon = world.core().await;
    let core = daemon.core.clone();
    let id = account.clone();
    eventually(|| {
        let core = core.clone();
        let id = id.clone();
        async move {
            core.account_storage(id).await.unwrap().last_error == Some(StorageError::Provider)
        }
    })
    .await;
    assert_eq!(
        world.microsoft.script(|script| script.quota_requests),
        quota_before
    );
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_eq!(status.state, AccountState::SetupNotFinished);
    assert_eq!(status.email, "user@contoso.example");
    daemon.stop().await;
}

#[tokio::test]
async fn a_replaced_drive_is_taken_by_an_account_without_a_folder() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Work).await;
    daemon.stop().await;

    world
        .microsoft
        .script(|script| script.graph_as = Some(Account::WorkNewDrive));
    let daemon = world.core().await;
    let file = world.account_file();
    eventually(|| async {
        std::fs::read_to_string(&file)
            .unwrap()
            .contains("b!ZyXwVuTsRqPoNmLkJiHgFeDcBa9876543210")
    })
    .await;
    assert_eq!(
        daemon
            .core
            .account_status(account.clone())
            .await
            .unwrap()
            .state,
        AccountState::SetupNotFinished
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_expired_sign_in_is_signed_out_and_signing_in_again_brings_it_back() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    world
        .microsoft
        .script(|script| script.refresh = RefreshAnswer::Expired);
    let mut daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    assert_eq!(
        daemon
            .core
            .account_status(account.clone())
            .await
            .unwrap()
            .reason,
        Some(StatusReason::Ended)
    );
    // The window heard of it, by the account's id only.
    daemon
        .events
        .wait_for(|event| (*event == Event::AccountChanged(account.clone())).then_some(()))
        .await;

    // Signing in again as another account is refused and changes nothing.
    world
        .microsoft
        .script(|script| script.sign_in_as = Account::Work);
    let id = daemon
        .core
        .reauthenticate_account(caller(1), account.clone())
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    let error = end.unwrap_err();
    assert_eq!(error.code, codes::DIFFERENT_ACCOUNT);
    assert_eq!(error.other_email.as_deref(), Some("user@contoso.example"));
    assert_eq!(
        stored_sign_ins(world.keyring()).await[&account].1,
        "fake-refresh-token-1"
    );
    assert_eq!(
        daemon
            .core
            .account_status(account.clone())
            .await
            .unwrap()
            .state,
        AccountState::SignedOut
    );
    // The browser was asked to suggest the account's own address.
    let address = world.browser.opened().last().cloned().unwrap();
    assert!(
        address.contains("login_hint=person%40example.com"),
        "{address}"
    );

    // As itself, it comes back, with the same id.
    world
        .microsoft
        .script(|script| script.sign_in_as = Account::Personal);
    let id = daemon
        .core
        .reauthenticate_account(caller(1), account.clone())
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    assert_eq!(end.unwrap(), account);
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    let stored = stored_sign_ins(world.keyring()).await;
    assert_eq!(stored.len(), 1);
    assert_ne!(stored[&account].1, "fake-refresh-token-1");
    let file = world.account_file_json();
    assert!(file["accounts"][0].get("signed_out").is_none());
    daemon.stop().await;
}

#[tokio::test]
async fn a_new_client_id_signs_the_account_in_again_with_it() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let id = daemon
        .core
        .set_client_id(caller(1), account.clone(), Some(OWN_CLIENT_ID.to_owned()))
        .await
        .unwrap();
    let (_, end) = daemon.events.sign_in(&id).await;
    assert_eq!(end.unwrap(), account);
    let details = daemon.core.account_details(account.clone()).await.unwrap();
    assert_eq!(details.client_id, OWN_CLIENT_ID);
    assert!(!details.builtin_client_id);
    let file = world.account_file_json();
    assert_eq!(file["accounts"][0]["client_id"], OWN_CLIENT_ID);
    assert!(file["accounts"][0].get("other_client_ids").is_none());
    let last = world
        .microsoft
        .script(|script| script.token_requests.last().cloned())
        .unwrap();
    assert_eq!(
        last,
        ("authorization_code".to_owned(), OWN_CLIENT_ID.to_owned())
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_client_id_change_cut_short_keeps_the_id_that_works() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    // As if the daemon stopped after writing the new client id and before storing the new
    // sign-in: the file names the new id, with the built-in one as the previous; the keyring
    // still holds the built-in id's sign-in, which Microsoft refuses for the new id.
    let mut file = world.account_file_json();
    let builtin = file["accounts"][0]["client_id"].clone();
    file["accounts"][0]["client_id"] = OWN_CLIENT_ID.into();
    file["accounts"][0]["other_client_ids"] = serde_json::json!([builtin]);
    std::fs::write(world.account_file(), file.to_string()).unwrap();
    world
        .microsoft
        .script(|script| script.refuse_refresh_for = vec![OWN_CLIENT_ID.to_owned()]);

    let daemon = world.core().await;
    let path = world.account_file();
    eventually(|| async {
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        file["accounts"][0]["client_id"] == builtin
            && file["accounts"][0].get("other_client_ids").is_none()
    })
    .await;
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    let details = daemon.core.account_details(account).await.unwrap();
    assert!(details.builtin_client_id);
    daemon.stop().await;
}

#[tokio::test]
async fn a_locked_keyring_at_start_waits_and_an_unlock_resumes() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    world.keyring().lock().await.unwrap();

    let _prompter = FakePrompter::serve(&world.bus, [], PromptAnswer::keyring_password())
        .await
        .unwrap();
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::KeyringLocked).await;
    assert_eq!(
        daemon
            .core
            .account_storage(account.clone())
            .await
            .unwrap()
            .last_error,
        Some(StorageError::KeyringLocked)
    );
    let checks = world.microsoft.script(|script| script.quota_requests);
    daemon.core.unlock_keyring().await;
    wait_state(&daemon, &account, AccountState::SetupNotFinished).await;
    eventually(|| async { world.microsoft.script(|script| script.quota_requests) > checks }).await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_sign_in_missing_from_the_store_shows_signed_out() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    world
        .store()
        .await
        .delete(
            &my_drive_secrets::AccountKey::new(account.as_str()).unwrap(),
            std::future::pending(),
        )
        .await
        .unwrap();

    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    assert_eq!(
        daemon
            .core
            .account_status(account.clone())
            .await
            .unwrap()
            .reason,
        Some(StatusReason::Missing)
    );
    // Not written down: the sign-in may come back with its keyring.
    assert!(
        world.account_file_json()["accounts"][0]
            .get("signed_out")
            .is_none()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn throttled_checks_say_so_and_check_now_waits_its_turn() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let checks = world.microsoft.script(|script| script.quota_requests);

    // Within 30 seconds of the last check, CheckNow does nothing.
    daemon.core.check_now(account.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        world.microsoft.script(|script| script.quota_requests),
        checks
    );
    daemon.stop().await;

    // Without the 30 seconds, it checks; a throttled answer is reported as such.
    let mut world = world;
    world.timing.check_now_gap = Duration::ZERO;
    world
        .microsoft
        .script(|script| script.quota = QuotaAnswer::Throttled(1));
    let daemon = world.core().await;
    let core = daemon.core.clone();
    let id = account.clone();
    eventually(|| {
        let core = core.clone();
        let id = id.clone();
        async move {
            core.account_storage(id).await.unwrap().last_error == Some(StorageError::Throttled)
        }
    })
    .await;
    // The last figure stays, with its time.
    let storage = daemon.core.account_storage(account.clone()).await.unwrap();
    assert_eq!(storage.used, Some(110_514_176));
    world.microsoft.script(|script| {
        script.quota = QuotaAnswer::Figures {
            used: 4_600_000_000,
            total: 5_000_000_000,
        };
    });
    // The throttled wait was a second: a check now brings the new figure.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    daemon.core.check_now(account.clone()).await.unwrap();
    let core = daemon.core.clone();
    let id = account.clone();
    eventually(|| {
        let core = core.clone();
        let id = id.clone();
        async move { core.account_storage(id).await.unwrap().used == Some(4_600_000_000) }
    })
    .await;
    let storage = daemon.core.account_storage(account).await.unwrap();
    assert_eq!(storage.level, my_drive_ipc::types::StorageLevel::NearlyFull);
    assert_eq!(storage.last_error, None);
    daemon.stop().await;
}

#[tokio::test]
async fn showing_an_account_refreshes_an_old_figure() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    world.timing.stale = Duration::ZERO;
    world.timing.check_now_gap = Duration::from_millis(1000);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let checks = world.microsoft.script(|script| script.quota_requests);
    daemon
        .core
        .report_view(caller(1), Some(account.clone()), Page::Account, true)
        .await
        .unwrap();
    eventually(|| async { world.microsoft.script(|script| script.quota_requests) > checks }).await;
    // Showing the same page again is not a new reason to check.
    let checks = world.microsoft.script(|script| script.quota_requests);
    daemon
        .core
        .report_view(caller(1), Some(account.clone()), Page::Account, false)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        world.microsoft.script(|script| script.quota_requests),
        checks
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_new_name_is_kept_across_restarts() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    assert_eq!(
        daemon
            .core
            .rename_account(account.clone(), "Family photos".to_owned())
            .await
            .unwrap(),
        RenameResult::Ok
    );
    daemon.stop().await;
    let daemon = world.core().await;
    assert_eq!(
        daemon.core.list_accounts().await.unwrap()[0].name,
        "Family photos"
    );
    daemon.stop().await;
}

/// Renames whose writes fail are undone, each only its own: two at once leave the name the
/// file holds, not the first one's.
#[tokio::test]
async fn failed_renames_undo_only_themselves() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let original = daemon.core.list_accounts().await.unwrap()[0].name.clone();
    // A link in place of the state folder: every write is refused (the daemon never follows
    // one).
    let folder = world.state_folder();
    let moved = folder.with_file_name("moved");
    std::fs::rename(&folder, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &folder).unwrap();
    let (one, two) = tokio::join!(
        daemon
            .core
            .rename_account(account.clone(), "First".to_owned()),
        daemon
            .core
            .rename_account(account.clone(), "Second".to_owned()),
    );
    std::fs::remove_file(&folder).unwrap();
    std::fs::rename(&moved, &folder).unwrap();
    assert!(matches!(one, Err(DaemonError::Failed(_))), "{one:?}");
    assert!(matches!(two, Err(DaemonError::Failed(_))), "{two:?}");
    assert_eq!(daemon.core.list_accounts().await.unwrap()[0].name, original);
    assert_eq!(world.account_file_json()["accounts"][0]["name"], original);
    daemon.stop().await;
}

/// A sign-in of one more account than the daemon keeps is refused before it starts.
#[tokio::test]
async fn no_account_is_added_past_the_limit() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    let mut file = world.account_file_json();
    let record = file["accounts"][0].clone();
    let accounts: Vec<_> = (0..1000_u32)
        .map(|n| {
            let mut copy = record.clone();
            copy["id"] = format!("{n:032x}").into();
            copy["name"] = format!("Account {n}").into();
            copy
        })
        .collect();
    file["accounts"] = accounts.into();
    std::fs::write(world.account_file(), file.to_string()).unwrap();
    // No store: the thousand tasks wait for one quietly.
    world.keyring.as_mut().unwrap().kill();

    let daemon = world.core().await;
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1000);
    assert!(matches!(
        daemon
            .core
            .begin_sign_in(caller(1), "onedrive".to_owned(), None)
            .await,
        Err(DaemonError::TooManyAccounts(_))
    ));
    daemon.stop().await;
}

#[tokio::test]
async fn signing_out_deletes_the_sign_in_then_the_account() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let other = add(&world, &mut daemon, Account::Work).await;
    let (result, _, steps) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    assert_eq!(steps.len(), 1);
    let accounts = daemon.core.list_accounts().await.unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0].id, other);
    let stored = stored_sign_ins(world.keyring()).await;
    assert!(!stored.contains_key(&account));
    assert!(stored.contains_key(&other));
    assert!(matches!(
        daemon.core.account_status(account.clone()).await,
        Err(DaemonError::UnknownAccount(_))
    ));
    daemon.stop().await;
    // Gone for good.
    let daemon = world.core().await;
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1);
    daemon.stop().await;
}

#[tokio::test]
async fn a_keyring_left_locked_keeps_the_account_signed_in() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    world.keyring().lock().await.unwrap();
    let _prompter = FakePrompter::serve(&world.bus, [], PromptAnswer::Dismiss)
        .await
        .unwrap();
    let (result, _, steps) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::KeyringStillLocked);
    assert_eq!(steps[0], SignOutStep::WaitingForKeyring);
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1);
    assert!(
        world.account_file_json()["accounts"][0]
            .get("pending")
            .is_none()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn without_a_store_refuse_keeps_the_account_and_defer_queues_the_deletion() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    world.keyring.as_mut().unwrap().kill();
    let (result, reason, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::NoSecretStore);
    assert_eq!(reason, Some(StatusReason::NotRunning));
    assert_eq!(daemon.core.list_accounts().await.unwrap().len(), 1);

    // "Remove anyway": the account goes at once, its sign-in is queued.
    let (result, _, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Defer).await;
    assert_eq!(result, SignOutResult::Ok);
    assert_eq!(
        daemon.core.list_accounts().await.unwrap(),
        Vec::<AccountSummary>::new()
    );
    let file = world.account_file_json();
    assert_eq!(
        file["pending_key_deletions"][0]["account"],
        account.as_str()
    );
    daemon.stop().await;

    // The queue survives a restart, and is done once the store answers.
    let daemon = world.core().await;
    let bus = &world.bus;
    world
        .keyring
        .as_mut()
        .unwrap()
        .restart(bus, true)
        .await
        .unwrap();
    let path = world.account_file();
    eventually(|| async {
        let file: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        file.get("pending_key_deletions")
            .is_none_or(|queue| queue.as_array().is_none_or(Vec::is_empty))
    })
    .await;
    assert!(stored_sign_ins(world.keyring()).await.is_empty());
    daemon.stop().await;
}

#[tokio::test]
async fn a_sign_in_cut_short_while_adding_is_deleted_at_the_next_start() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    // As if the daemon stopped after storing the sign-in and before removing the mark.
    let mut file = world.account_file_json();
    file["accounts"][0]["pending"] = "adding".into();
    std::fs::write(world.account_file(), file.to_string()).unwrap();

    let daemon = world.core().await;
    assert_eq!(
        daemon.core.list_accounts().await.unwrap(),
        Vec::<AccountSummary>::new()
    );
    let keyring = world.keyring();
    eventually(|| async { stored_sign_ins(keyring).await.is_empty() }).await;
    let path = world.account_file();
    eventually(|| async { !std::fs::read_to_string(&path).unwrap().contains(&account) }).await;
    daemon.stop().await;
}

#[tokio::test]
async fn signing_out_stops_the_accounts_sign_ins_and_one_at_a_time() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    world.browser.set(common::BrowserBehaviour::Hang);
    let again = daemon
        .core
        .reauthenticate_account(caller(1), account.clone())
        .await
        .unwrap();
    // One sign-in per account at a time.
    assert!(matches!(
        daemon
            .core
            .reauthenticate_account(caller(1), account.clone())
            .await,
        Err(DaemonError::Busy(_))
    ));
    let (result, _, _) = sign_out(&mut daemon, &account, WhenStoreUnreachable::Refuse).await;
    assert_eq!(result, SignOutResult::Ok);
    let (_, end) = daemon.events.sign_in(&again).await;
    assert_eq!(end.unwrap_err().code, codes::ABORTED);
    assert!(stored_sign_ins(world.keyring()).await.is_empty());
    assert_eq!(
        daemon.core.list_accounts().await.unwrap(),
        Vec::<AccountSummary>::new()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn nothing_is_touched_before_the_start_and_calls_wait_for_it() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let (core, _events) = my_drive_core::Core::new(world.env().await);
    assert!(!world.state_folder().exists());
    let waiting = tokio::spawn({
        let core = core.clone();
        async move { core.list_accounts().await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    core.start().await.unwrap();
    assert_eq!(waiting.await.unwrap(), Vec::<AccountSummary>::new());
    assert!(world.state_folder().is_dir());
    assert!(matches!(
        core.start().await,
        Err(my_drive_core::StartError::Started)
    ));
    core.shutdown().await;
}

#[tokio::test]
async fn a_newer_account_file_stops_the_start_and_is_left_alone() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    std::fs::create_dir_all(world.state_folder()).unwrap();
    let newer = r#"{"version": 99, "accounts": [], "something": "new"}"#;
    std::fs::write(world.account_file(), newer).unwrap();
    let (core, _events) = my_drive_core::Core::new(world.env().await);
    let waiting = tokio::spawn({
        let core = core.clone();
        async move {
            core.check_now("0123456789abcdef0123456789abcdef".to_owned())
                .await
        }
    });
    assert!(matches!(
        core.start().await,
        Err(my_drive_core::StartError::File(
            my_drive_core::FileError::Newer { .. }
        ))
    ));
    assert!(matches!(
        waiting.await.unwrap(),
        Err(DaemonError::Failed(_))
    ));
    // "No accounts" would be a lie: the list fails as every other call does.
    assert!(matches!(
        core.list_accounts().await,
        Err(DaemonError::Failed(_))
    ));
    assert_eq!(
        std::fs::read_to_string(world.account_file()).unwrap(),
        newer
    );
    core.shutdown().await;
}

#[tokio::test]
async fn a_core_stopped_before_its_start_never_starts() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let (core, _events) = my_drive_core::Core::new(world.env().await);
    core.shutdown().await;
    assert!(matches!(
        core.start().await,
        Err(my_drive_core::StartError::Started)
    ));
    assert!(matches!(
        core.account_status("0123456789abcdef0123456789abcdef".to_owned())
            .await,
        Err(DaemonError::Failed(_))
    ));
    assert!(matches!(
        core.list_accounts().await,
        Err(DaemonError::Failed(_))
    ));
    assert!(!world.state_folder().exists());
}

/// Showing an account goes through the same gate as `CheckNow`: a window switching between
/// pages (or a program calling `ReportView` in a loop) makes one check per gap at most.
#[tokio::test]
async fn showing_an_account_again_and_again_checks_once_per_gap() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    world.timing.stale = Duration::ZERO;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    let checks = world.microsoft.script(|script| script.quota_requests);
    for _ in 0..10 {
        for shown in [Some(account.clone()), None] {
            daemon
                .core
                .report_view(caller(1), shown, Page::Account, true)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    }
    // The check that added the account was within the 30 seconds.
    assert_eq!(
        world.microsoft.script(|script| script.quota_requests),
        checks
    );
    daemon.stop().await;
}

/// On a full disk the daemon starts with a file that is whole: an older format and a change cut
/// short are done again at the next start. Only when the original was set aside must the new file
/// be written. The disk is "full" for a process of its own, by the limit on the size of files.
#[tokio::test]
async fn a_full_disk_stops_the_start_only_when_the_original_was_set_aside() {
    const CHILD: &str = "MY_DRIVE_TEST_FULL_DISK";
    if let Some(bus) = std::env::var_os(CHILD) {
        let connection = zbus::connection::Builder::address(bus.to_str().unwrap())
            .build()
            .await
            .unwrap();
        let folder = std::path::PathBuf::from(std::env::var_os("MY_DRIVE_TEST_FOLDER").unwrap());
        assert!(
            std::fs::write(folder.join("probe"), "x").is_err(),
            "the disk is not full"
        );
        let (core, _events) = my_drive_core::Core::new(my_drive_core::Environment {
            store: my_drive_secrets::SecretStore::new(connection),
            browser: std::sync::Arc::new(common::FakeBrowser::new(common::BrowserBehaviour::Fail)),
            microsoft: std::sync::Arc::new(common::FakeMicrosoft::start().await),
            state_folder: folder,
            timing: common::fast_timing(),
        });
        let status = match core.start().await {
            Ok(()) => 10 + i32::try_from(core.list_accounts().await.unwrap().len()).unwrap(),
            Err(error) => {
                eprintln!("{}", my_drive_log::chain(&error));
                20
            }
        };
        std::process::exit(status);
    }

    // A record as the daemon itself writes it.
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    let record = world.account_file_json()["accounts"][0].clone();
    world.keyring = None;
    let file = |version: u32, second: Option<&str>| {
        let mut other = record.clone();
        other["id"] = format!("{:032x}", 2).into();
        other["name"] = "Other".into();
        if let Some(pending) = second {
            other["pending"] = pending.into();
        }
        serde_json::json!({
            "version": version,
            "accounts": [record, other],
            "pending_key_deletions": [],
        })
        .to_string()
    };
    for (what, text, expected) in [
        ("an older format", file(1, None), 12),
        ("a change cut short", file(2, Some("signing_out")), 11),
        (
            "a record that breaks a rule",
            file(2, Some("no such change")),
            20,
        ),
    ] {
        std::fs::create_dir_all(world.state_folder()).unwrap();
        std::fs::write(world.account_file(), &text).unwrap();
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", "trap '' XFSZ; ulimit -f 0; exec \"$0\" \"$@\""])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_full_disk_stops_the_start_only_when_the_original_was_set_aside",
                "--test-threads=1",
                "--nocapture",
            ])
            .env(CHILD, world.bus.address())
            .env("MY_DRIVE_TEST_FOLDER", world.state_folder())
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(expected), "{what}: {said}");
        // Nothing was lost: the file is as it was.
        assert_eq!(
            std::fs::read_to_string(world.account_file()).unwrap(),
            text,
            "{what}"
        );
    }
}
