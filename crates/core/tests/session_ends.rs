//! What ends an account's session and what only waits (ARCHITECTURE §5, §8; DESIGN §5.5): every
//! answer of Microsoft's that asking again cannot change signs the account out with its own
//! reason, kept across restarts, and nothing more is asked of Microsoft; the other client id is
//! tried first when a change of client id was cut short; a rotated sign-in is stored only once
//! the identity check passed; the storage is read again on its timer, failures are retried with
//! a doubling wait, and `CheckNow` never asks Microsoft before the time it gave. Against a real
//! GNOME Keyring on a private bus and a fake Microsoft (`common`).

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
    Backend as _,
    types::{AccountState, StatusReason, StorageError},
};
use my_drive_test_bus::keyring::KeyringState;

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

/// Waits until the account's storage was read and no check runs.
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

fn token_requests(world: &World) -> usize {
    world.microsoft.script(|script| script.token_requests.len())
}

fn quota_requests(world: &World) -> usize {
    world.microsoft.script(|script| script.quota_requests)
}

/// Adds `who`, then restarts with Microsoft answering refreshes with `answer`: the account must
/// be signed out with `reason`, written as `written`, and nothing more asked of Microsoft.
async fn signed_out_by(answer: RefreshAnswer, who: Account, reason: StatusReason, written: &str) {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, who).await;
    daemon.stop().await;

    world.microsoft.script(|script| script.refresh = answer);
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_eq!(status.reason, Some(reason), "{answer:?}");
    eventually(|| {
        let kept = world.account_file_json()["accounts"][0]["signed_out"]["reason"] == written;
        async move { kept }
    })
    .await;
    // The session is gone: a request to check asks Microsoft nothing.
    let asked = token_requests(&world);
    daemon.core.check_now(account.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(token_requests(&world), asked, "{answer:?}");
    daemon.stop().await;

    // Kept across restarts, with what Microsoft said, and still nothing asked.
    let daemon = world.core().await;
    let problem = daemon.core.account_problem(account.clone()).await.unwrap();
    let details = problem.details.unwrap();
    assert!(details.starts_with("my-drive error: "), "{details}");
    let consent = problem.admin_consent_address;
    assert_eq!(
        consent.is_some(),
        reason == StatusReason::AdminConsentRequired,
        "{consent:?}"
    );
    if let Some(consent) = consent {
        assert!(consent.contains(common::WORK_TENANT), "{consent}");
        assert_eq!(problem.organisation.as_deref(), Some("Contoso Test"));
    }
    let file = std::fs::read_to_string(world.account_file()).unwrap();
    assert!(!file.contains("-token-"), "a token in the account file");
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_eq!(status.state, AccountState::SignedOut);
    assert_eq!(status.reason, Some(reason));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(token_requests(&world), asked, "{answer:?}");
    // The sign-in stays in the store: signing in again replaces it, signing out deletes it.
    assert!(
        stored_sign_ins(world.keyring())
            .await
            .contains_key(&account)
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_ended_sign_in_signs_the_account_out() {
    signed_out_by(
        RefreshAnswer::Expired,
        Account::Personal,
        StatusReason::Ended,
        "ended",
    )
    .await;
}

#[tokio::test]
async fn an_organisation_requiring_approval_signs_the_account_out() {
    signed_out_by(
        RefreshAnswer::AdminConsent,
        Account::Work,
        StatusReason::AdminConsentRequired,
        "admin_consent_required",
    )
    .await;
}

#[tokio::test]
async fn a_blocking_policy_signs_the_account_out() {
    signed_out_by(
        RefreshAnswer::Policy,
        Account::Work,
        StatusReason::BlockedByPolicy,
        "blocked_by_policy",
    )
    .await;
}

#[tokio::test]
async fn a_withdrawn_permission_signs_the_account_out() {
    signed_out_by(
        RefreshAnswer::NarrowScope,
        Account::Personal,
        StatusReason::PermissionsNotGranted,
        "permissions_not_granted",
    )
    .await;
}

#[tokio::test]
async fn a_refused_app_registration_signs_the_account_out() {
    signed_out_by(
        RefreshAnswer::UnknownClient,
        Account::Personal,
        StatusReason::ClientRefused,
        "client_refused",
    )
    .await;
}

#[tokio::test]
async fn a_refresh_naming_another_account_signs_the_account_out() {
    signed_out_by(
        RefreshAnswer::As(Account::OtherWork),
        Account::Work,
        StatusReason::AccountMismatch,
        "account_mismatch",
    )
    .await;
}

#[tokio::test]
async fn a_server_error_is_waited_out_with_a_doubling_wait() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    world.microsoft.script(|script| {
        script.refresh = RefreshAnswer::ServerError;
        script.refresh_times.clear();
    });
    let daemon = world.core().await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let times = world
        .microsoft
        .script(|script| script.refresh_times.clone());
    assert!(times.len() >= 5, "{} refreshes", times.len());
    let gaps: Vec<Duration> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    // 50 ms, doubling, up to 400 ms (`fast_timing`); a little early is the timer's slack.
    for (gap, least) in gaps.iter().zip([45, 90, 180, 360]) {
        assert!(*gap >= Duration::from_millis(least), "{gaps:?}");
    }
    assert!(gaps[1] > gaps[0] && gaps[2] > gaps[1], "{gaps:?}");
    for gap in gaps.iter().skip(3) {
        assert!(
            *gap < Duration::from_millis(1000),
            "never past the longest wait: {gaps:?}"
        );
    }
    let storage = daemon.core.account_storage(account.clone()).await.unwrap();
    assert_eq!(storage.last_error, Some(StorageError::Provider));
    // Not signed out: the answer may change.
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_ne!(status.state, AccountState::SignedOut);
    assert!(
        world.account_file_json()["accounts"][0]
            .get("signed_out")
            .is_none()
    );

    // Microsoft answers again: the next try reads the storage.
    world
        .microsoft
        .script(|script| script.refresh = RefreshAnswer::Rotate);
    eventually(|| {
        let core = daemon.core.clone();
        let account = account.clone();
        async move {
            core.account_storage(account)
                .await
                .unwrap()
                .last_error
                .is_none()
        }
    })
    .await;
    daemon.stop().await;
}

/// Throttling the client gave up on after a few short waits is not retried at once: the
/// daemon waits at least its own doubling wait.
#[tokio::test]
async fn throttling_is_never_retried_in_a_loop() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    world.microsoft.script(|script| {
        script.refresh = RefreshAnswer::Unavailable;
        script.refresh_times.clear();
    });
    let daemon = world.core().await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let refreshes = world.microsoft.script(|script| script.refresh_times.len());
    // Four tries a check, at 50, 100, 200, 400, 400… ms: far below a busy loop's hundreds.
    assert!((4..=40).contains(&refreshes), "{refreshes} refreshes");
    let storage = daemon.core.account_storage(account.clone()).await.unwrap();
    assert_eq!(storage.last_error, Some(StorageError::Throttled));
    daemon.stop().await;
}

#[tokio::test]
async fn the_storage_is_read_again_on_its_timer() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    world.timing.refresh = Duration::from_millis(300);
    let mut daemon = world.core().await;
    add(&world, &mut daemon, Account::Personal).await;
    let before = quota_requests(&world);
    let started = std::time::Instant::now();
    eventually(|| {
        let read = quota_requests(&world) >= before + 4;
        async move { read }
    })
    .await;
    // Four reads, each 300 ms or more after the one before: at least three whole waits, however
    // slow the machine, so never a busy loop.
    let took = started.elapsed();
    assert!(took >= Duration::from_millis(900), "{took:?}");
    daemon.stop().await;
}

#[tokio::test]
async fn check_now_never_asks_before_the_time_microsoft_gave() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    world.timing.check_now_gap = Duration::from_millis(50);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    world
        .microsoft
        .script(|script| script.quota = QuotaAnswer::Throttled(2));
    daemon.core.check_now(account.clone()).await.unwrap();
    eventually(|| {
        let core = daemon.core.clone();
        let account = account.clone();
        async move {
            core.account_storage(account).await.unwrap().last_error == Some(StorageError::Throttled)
        }
    })
    .await;
    let throttled = quota_requests(&world);
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(80)).await;
        daemon.core.check_now(account.clone()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Not even started: a check would wait for Microsoft's time inside the client.
        let storage = daemon.core.account_storage(account.clone()).await.unwrap();
        assert!(!storage.checking);
    }
    assert_eq!(quota_requests(&world), throttled);

    // Once the time came, the task asks by itself.
    world.microsoft.script(|script| {
        script.quota = QuotaAnswer::Figures { used: 1, total: 2 };
    });
    eventually(|| {
        let core = daemon.core.clone();
        let account = account.clone();
        async move {
            core.account_storage(account)
                .await
                .unwrap()
                .last_error
                .is_none()
        }
    })
    .await;
    assert!(quota_requests(&world) > throttled);
    daemon.stop().await;
}

#[tokio::test]
async fn check_now_wakes_the_task_once_per_gap() {
    let mut world = World::new(Some(KeyringState::Unlocked)).await;
    world.timing.check_now_gap = Duration::from_millis(500);
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let before = quota_requests(&world);
    for _ in 0..10 {
        daemon.core.check_now(account.clone()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_checked(&daemon, &account).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(quota_requests(&world), before + 1);
    daemon.stop().await;
}

#[tokio::test]
async fn the_other_client_id_is_tried_when_microsoft_refuses_the_app() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    // A change to the user's own client id was cut short: the file names it, and the old one
    // beside it, but the stored sign-in is still the built-in id's. Microsoft does not know the
    // own one (deleted, or never registered for this tenant).
    let path = world.account_file();
    let mut file = world.account_file_json();
    let builtin = file["accounts"][0]["client_id"].clone();
    file["accounts"][0]["client_id"] = OWN_CLIENT_ID.into();
    file["accounts"][0]["other_client_ids"] = serde_json::json!([builtin]);
    std::fs::write(&path, file.to_string()).unwrap();
    world
        .microsoft
        .script(|script| script.unknown_clients = vec![OWN_CLIENT_ID.to_owned()]);

    let daemon = world.core().await;
    eventually(|| {
        let file = world.account_file_json();
        let swapped = file["accounts"][0]["client_id"] == builtin
            && file["accounts"][0].get("other_client_ids").is_none();
        async move { swapped }
    })
    .await;
    wait_checked(&daemon, &account).await;
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_ne!(status.state, AccountState::SignedOut);
    assert!(
        world.account_file_json()["accounts"][0]
            .get("signed_out")
            .is_none()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn both_client_ids_refused_sign_the_account_out_once() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    let path = world.account_file();
    let mut file = world.account_file_json();
    let builtin = file["accounts"][0]["client_id"].clone();
    file["accounts"][0]["client_id"] = OWN_CLIENT_ID.into();
    file["accounts"][0]["other_client_ids"] = serde_json::json!([builtin]);
    std::fs::write(&path, file.to_string()).unwrap();
    world.microsoft.script(|script| {
        script.unknown_clients = vec![OWN_CLIENT_ID.to_owned()];
        script.refresh = RefreshAnswer::Expired;
    });

    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    eventually(|| {
        let written =
            world.account_file_json()["accounts"][0]["signed_out"]["reason"] == "client_refused";
        async move { written }
    })
    .await;
    let file = world.account_file_json();
    assert!(file["accounts"][0].get("other_client_ids").is_none());
    // The answer the current id got, and that id: the one the user chose.
    assert_eq!(file["accounts"][0]["client_id"], OWN_CLIENT_ID);
    // One refresh with each id, then nothing more.
    let refreshes = world.microsoft.script(|script| script.refreshes.len());
    assert_eq!(refreshes, 2);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        world.microsoft.script(|script| script.refreshes.len()),
        refreshes
    );
    daemon.stop().await;
}

/// A personal account's ID token cannot name the account: a sign-in that turns out to be
/// another account's at the identity check never has what Microsoft rotated to stored.
#[tokio::test]
async fn a_rotation_is_stored_only_after_the_identity_check() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;
    let original = stored_sign_ins(world.keyring()).await[&account].1.clone();

    world.microsoft.script(|script| {
        script.graph_as = Some(Account::OtherPersonal);
        // Time enough for a writer that did not wait to store what the refresh rotated to.
        script.identity_delay = Duration::from_millis(700);
    });
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    let status = daemon.core.account_status(account.clone()).await.unwrap();
    assert_eq!(status.reason, Some(StatusReason::AccountMismatch));
    // The refresh happened and rotated…
    assert_eq!(
        world.microsoft.script(|script| script.refreshes.clone()),
        std::slice::from_ref(&original)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    // …but the store still holds the sign-in it had.
    assert_eq!(stored_sign_ins(world.keyring()).await[&account].1, original);
    daemon.stop().await;
}

/// A message of Microsoft's that repeats the refresh token (as short as the fake's are) and
/// hides characters in it is kept and shown without either.
#[tokio::test]
async fn a_message_that_repeats_the_refresh_token_is_kept_without_it() {
    let world = World::new(Some(KeyringState::Unlocked)).await;
    let mut daemon = world.core().await;
    let account = add(&world, &mut daemon, Account::Personal).await;
    daemon.stop().await;

    world.microsoft.script(|script| script.echo_secrets = true);
    let daemon = world.core().await;
    wait_state(&daemon, &account, AccountState::SignedOut).await;
    let problem = daemon.core.account_problem(account.clone()).await.unwrap();
    let details = problem.details.unwrap();
    assert!(
        details.contains("AADSTS70008: refused [removed] here"),
        "{details}"
    );
    eventually(|| {
        let kept = world.account_file_json()["accounts"][0]["signed_out"]["details"] == details;
        async move { kept }
    })
    .await;
    daemon.stop().await;
}
