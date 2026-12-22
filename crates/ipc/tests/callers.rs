//! The daemon's check of its callers on a real bus (ARCHITECTURE §4, "Who may call"): its own
//! program may make every call, another program of the user only the "any" calls, a program in
//! a container none; and progress signals reach only the connection they are for.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

use std::{sync::Arc, time::Duration};

use std::io::Write as _;

use futures_util::StreamExt;
use my_drive_ipc::{
    BUS_NAME, DaemonInterface, DaemonProxy, Event, NOT_ALLOWED, emit, serve,
    testing::{FakeAccount, FakeBackend, FakeState, FakeSyncing, FakeTree},
    types::{
        AccountDetails, AccountKind, AccountProblem, AccountState, AccountStatus, AccountStorage,
        AccountSummary, DriveAdoption, FolderCheck, FolderRefusal, RemoteFolderPage,
        RemoteSubfolder, SafetyStop, SignInStep, SignOutResult, SignOutStep, StopAnswer,
        StopChoice, StopReason, StopSide, StorageLevel,
    },
};
use my_drive_test_bus::TestBus;

const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
const STOP: &str = "000000000000000000000000000000d1";
const TIMEOUT: Duration = Duration::from_secs(10);

fn account() -> FakeAccount {
    FakeAccount {
        summary: AccountSummary {
            id: ACCOUNT.to_owned(),
            name: "Personal".to_owned(),
            provider: "onedrive".to_owned(),
            kind: AccountKind::Personal,
            email: "ada@example.com".to_owned(),
            state: AccountState::SetupNotFinished,
            setup_finished: false,
        },
        status: AccountStatus::new(AccountState::SetupNotFinished, "ada@example.com".to_owned()),
        storage: AccountStorage {
            used: Some(1),
            total: Some(10),
            level: StorageLevel::Normal,
            updated_at: Some(1_700_000_000),
            checking: false,
            last_error: None,
        },
        details: AccountDetails {
            client_id: "ad35f57e-0000-0000-0000-000000000000".to_owned(),
            builtin_client_id: true,
            path: None,
        },
    }
}

fn stop() -> SafetyStop {
    SafetyStop {
        id: STOP.to_owned(),
        side: StopSide::Remote,
        reason: StopReason::Limit,
        count: 1,
        percent: 100,
        main_folder: None,
        limit_percent: 10,
        limit_files: 50,
        retention_days: None,
        choices: vec![StopChoice::KeepHere, StopChoice::ApplyDeletions],
    }
}

/// A daemon serving a fake core on a private bus.
async fn daemon() -> (TestBus, zbus::Connection, Arc<FakeBackend>) {
    let bus = TestBus::builder().start_or_fail();
    let connection = bus.connect().await.unwrap();
    let fake = Arc::new(FakeBackend::new(FakeState {
        accounts: vec![account()],
        tree: FakeTree {
            folders: vec![RemoteFolderPage {
                id: "A!1".to_owned(),
                subfolders: ["A!2", "A!3"]
                    .map(|id| RemoteSubfolder {
                        id: id.to_owned(),
                        name: format!("Folder {id}"),
                        ..RemoteSubfolder::default()
                    })
                    .to_vec(),
                ..RemoteFolderPage::default()
            }],
            ..FakeTree::default()
        },
        syncing: FakeSyncing {
            adoption: Some(DriveAdoption {
                files: 1,
                excluded_folders: 0,
                drive_token: FakeSyncing::TOKEN.to_owned(),
            }),
            stops: vec![(stop(), Vec::new())],
            ..FakeSyncing::default()
        },
        ..FakeState::default()
    }));
    let registration = serve(&connection, DaemonInterface::with_fake("1", fake.clone()))
        .await
        .unwrap();
    std::mem::forget(registration);
    (bus, connection, fake)
}

/// Set when this test binary runs as a caller for the tests below: what the child does.
const CHILD: &str = "MY_DRIVE_IPC_CALLER_CHILD";

/// What a call came to, as text.
fn outcome<T>(result: zbus::Result<T>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(zbus::Error::MethodError(name, message, _)) => {
            format!("{name}: {}", message.unwrap_or_default())
        }
        Err(other) => format!("{other}"),
    }
}

/// A method, whether it is own-only, and what a call with arguments of the right types came to.
type Called = (&'static str, bool, String);

/// Calls every method.
async fn call_every_method(proxy: &DaemonProxy<'_>) -> Vec<Called> {
    let mut called = call_account_methods(proxy).await;
    called.extend(call_folder_methods(proxy).await);
    called.extend(call_setup_methods(proxy).await);
    called.extend(call_syncing_methods(proxy).await);
    called
}

/// The accounts, the password store and what the window shows.
async fn call_account_methods(proxy: &DaemonProxy<'_>) -> Vec<Called> {
    vec![
        ("ListAccounts", false, outcome(proxy.list_accounts().await)),
        (
            "AccountStatus",
            false,
            outcome(proxy.account_status(ACCOUNT).await),
        ),
        (
            "AccountStorage",
            false,
            outcome(proxy.account_storage(ACCOUNT).await),
        ),
        (
            "AccountDetails",
            false,
            outcome(proxy.account_details(ACCOUNT).await),
        ),
        (
            "AccountProblem",
            true,
            outcome(proxy.account_problem(ACCOUNT).await),
        ),
        ("CheckNow", false, outcome(proxy.check_now(ACCOUNT).await)),
        (
            "CheckSecretStore",
            false,
            outcome(proxy.check_secret_store().await),
        ),
        (
            "UnlockKeyring",
            false,
            outcome(proxy.unlock_keyring().await),
        ),
        (
            "BeginSignIn",
            true,
            outcome(proxy.begin_sign_in("onedrive", "").await),
        ),
        (
            "CancelSignIn",
            true,
            outcome(proxy.cancel_sign_in(ACCOUNT).await),
        ),
        (
            "SignInAddress",
            true,
            outcome(proxy.sign_in_address(ACCOUNT).await),
        ),
        (
            "ReauthenticateAccount",
            true,
            outcome(proxy.reauthenticate_account(ACCOUNT).await),
        ),
        (
            "SetClientId",
            true,
            outcome(proxy.set_client_id(ACCOUNT, "").await),
        ),
        (
            "RenameAccount",
            true,
            outcome(proxy.rename_account(ACCOUNT, "Home").await),
        ),
        (
            "SignOut",
            true,
            outcome(proxy.sign_out(ACCOUNT, "refuse").await),
        ),
        (
            "CancelSignOut",
            true,
            outcome(proxy.cancel_sign_out(ACCOUNT).await),
        ),
        (
            "ReportView",
            true,
            outcome(proxy.report_view(ACCOUNT, "account", true).await),
        ),
    ]
}

/// The folder tree.
async fn call_folder_methods(proxy: &DaemonProxy<'_>) -> Vec<Called> {
    vec![
        (
            "FolderTreeStatus",
            false,
            outcome(proxy.folder_tree_status(ACCOUNT).await),
        ),
        (
            "FolderTreeSummary",
            true,
            outcome(proxy.folder_tree_summary(ACCOUNT).await),
        ),
        (
            "ListRemoteFolders",
            true,
            outcome(proxy.list_remote_folders(ACCOUNT, "", "", "", 1).await),
        ),
        (
            "FindRemoteFolder",
            true,
            outcome(proxy.find_remote_folder(ACCOUNT, &["Documents"]).await),
        ),
        (
            "ListUnusableItems",
            true,
            outcome(proxy.list_unusable_items(ACCOUNT, "", 1).await),
        ),
        ("Selection", true, outcome(proxy.selection(ACCOUNT).await)),
        (
            "SetSelection",
            true,
            outcome(proxy.set_selection(ACCOUNT, &["A!2"]).await),
        ),
        (
            "DismissTreeNotice",
            true,
            outcome(proxy.dismiss_tree_notice(ACCOUNT).await),
        ),
    ]
}

/// Setting the sync folder up.
async fn call_setup_methods(proxy: &DaemonProxy<'_>) -> Vec<Called> {
    vec![
        (
            "ProposedSyncRoot",
            true,
            outcome(proxy.proposed_sync_root(ACCOUNT).await),
        ),
        (
            "CheckSyncRoot",
            true,
            outcome(proxy.check_sync_root(ACCOUNT, "~/OneDrive").await),
        ),
        (
            "FinishSetup",
            true,
            outcome(proxy.finish_setup(ACCOUNT, FakeSyncing::TOKEN, &[]).await),
        ),
        (
            "LocateSyncRoot",
            true,
            outcome(proxy.locate_sync_root(ACCOUNT, "~/OneDrive").await),
        ),
        (
            "UseSyncRoot",
            true,
            outcome(proxy.use_sync_root(ACCOUNT, FakeSyncing::TOKEN).await),
        ),
        (
            "DownloadAgain",
            true,
            outcome(proxy.download_again(ACCOUNT).await),
        ),
        (
            "ContinueWithFolder",
            true,
            outcome(proxy.continue_with_folder(ACCOUNT).await),
        ),
        (
            "PrepareAdoptDrive",
            true,
            outcome(proxy.prepare_adopt_drive(ACCOUNT).await),
        ),
        (
            "AdoptReplacedDrive",
            true,
            outcome(
                proxy
                    .adopt_replaced_drive(ACCOUNT, FakeSyncing::TOKEN)
                    .await,
            ),
        ),
    ]
}

/// What syncs, and what does not.
async fn call_syncing_methods(proxy: &DaemonProxy<'_>) -> Vec<Called> {
    vec![
        (
            "SyncRootStatus",
            false,
            outcome(proxy.sync_root_status(ACCOUNT).await),
        ),
        (
            "SyncProgress",
            false,
            outcome(proxy.sync_progress(ACCOUNT).await),
        ),
        (
            "Activity",
            false,
            outcome(proxy.activity(ACCOUNT, 0, 1).await),
        ),
        (
            "SyncIssues",
            false,
            outcome(proxy.sync_issues(ACCOUNT).await),
        ),
        (
            "SyncIssueItems",
            true,
            outcome(
                proxy
                    .sync_issue_items(ACCOUNT, "in_use", "waiting", "", 1)
                    .await,
            ),
        ),
        (
            "RetrySyncIssues",
            false,
            outcome(proxy.retry_sync_issues(ACCOUNT, "in_use").await),
        ),
        (
            "DismissSyncIssues",
            true,
            outcome(proxy.dismiss_sync_issues(ACCOUNT, "in_use").await),
        ),
        (
            "SafetyStops",
            false,
            outcome(proxy.safety_stops(ACCOUNT).await),
        ),
        (
            "SafetyStopFiles",
            true,
            outcome(proxy.safety_stop_files(ACCOUNT, STOP, 0, 1, "name").await),
        ),
        (
            "ResolveSafetyStop",
            true,
            outcome(proxy.resolve_safety_stop(ACCOUNT, STOP, "keep_here").await),
        ),
        ("Pause", false, outcome(proxy.pause(ACCOUNT).await)),
        ("Resume", false, outcome(proxy.resume(ACCOUNT).await)),
        (
            "OpenSyncRoot",
            false,
            outcome(proxy.open_sync_root(ACCOUNT, "").await),
        ),
        (
            "ShowInFolder",
            false,
            outcome(proxy.show_in_folder(ACCOUNT, "a/b", "").await),
        ),
    ]
}

/// What the child does when this binary runs as one: calls every method on the bus in its
/// environment (after making itself non-dumpable for `undumpable`) and prints one line per call.
async fn run_child(mode: &str) {
    if mode == "undumpable" {
        rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
            .unwrap();
    }
    let connection = zbus::Connection::session().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&connection, BUS_NAME).await.unwrap();
    for (method, _, outcome) in call_every_method(&proxy).await {
        writeln!(std::io::stdout().lock(), "CALL {method} = {outcome}").unwrap();
    }
}

/// Runs this test binary, from another path (a link to it, which the daemon does not take for
/// its own), as a caller on `bus`; returns each method's outcome.
async fn call_from_another_program(bus: &TestBus, test: &str, mode: &str) -> Vec<(String, String)> {
    let folder = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let other = folder.path().join("another-program");
    let this = std::env::current_exe().unwrap();
    if std::fs::hard_link(&this, &other).is_err() {
        std::fs::copy(&this, &other).unwrap();
    }
    let mut command = bus.command(&other);
    command
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .env(CHILD, mode);
    let output = tokio::time::timeout(TIMEOUT, tokio::process::Command::from(command).output())
        .await
        .unwrap()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "the child failed:\n{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let outcomes: Vec<(String, String)> = stdout
        .lines()
        // The harness prints the test's name on the line the first call is printed on.
        .filter_map(|line| line.split_once("CALL ").map(|(_, call)| call))
        .filter_map(|line| line.split_once(" = "))
        .map(|(method, outcome)| (method.to_owned(), outcome.to_owned()))
        .collect();
    assert_eq!(outcomes.len(), 25, "{stdout}");
    outcomes
}

/// A core that could not start fails the list as it fails every call: an empty list would say
/// "no accounts".
#[tokio::test]
async fn the_list_of_a_core_that_did_not_start_fails() {
    let (bus, _daemon, fake) = daemon().await;
    fake.state().not_started = true;
    let client = bus.connect().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    match proxy.list_accounts().await {
        Err(zbus::Error::MethodError(name, _, _)) => {
            assert_eq!(name.as_str(), "io.github.dogusp.MyDrive.Error.Failed");
        }
        other => panic!("expected Failed, got {other:?}"),
    }
}

#[tokio::test]
async fn our_own_program_may_make_every_call() {
    let (bus, _daemon, fake) = daemon().await;
    let client = bus.connect().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    assert_eq!(proxy.list_accounts().await.unwrap(), [account().summary]);
    assert_eq!(
        proxy.account_status(ACCOUNT).await.unwrap(),
        account().status
    );
    assert_eq!(
        proxy.account_storage(ACCOUNT).await.unwrap(),
        account().storage
    );
    assert_eq!(
        proxy.account_details(ACCOUNT).await.unwrap(),
        account().details
    );
    fake.state().problem = AccountProblem {
        details: Some("my-drive error: sign_in_again\n".to_owned()),
        organisation: Some("Example".to_owned()),
        admin_consent_address: None,
    };
    let problem = proxy.account_problem(ACCOUNT).await.unwrap();
    assert_eq!(problem, fake.state().problem);
    proxy.check_now(ACCOUNT).await.unwrap();
    proxy.check_secret_store().await.unwrap();
    proxy.unlock_keyring().await.unwrap();
    let id = proxy.begin_sign_in("onedrive", "").await.unwrap();
    proxy.cancel_sign_in(&id).await.unwrap();
    proxy.sign_in_address(&id).await.unwrap();
    proxy.reauthenticate_account(ACCOUNT).await.unwrap();
    proxy.set_client_id(ACCOUNT, "").await.unwrap();
    proxy.rename_account(ACCOUNT, "  Home ").await.unwrap();
    proxy.sign_out(ACCOUNT, "defer").await.unwrap();
    proxy.cancel_sign_out(&id).await.unwrap();
    proxy.report_view("", "welcome", false).await.unwrap();
    proxy.folder_tree_status(ACCOUNT).await.unwrap();
    proxy.folder_tree_summary(ACCOUNT).await.unwrap();
    let top = proxy
        .list_remote_folders(ACCOUNT, "", "", "", 1)
        .await
        .unwrap();
    assert_eq!((top.subfolders.len(), top.more), (1, true));
    let found = proxy.find_remote_folder(ACCOUNT, &[]).await.unwrap();
    assert_eq!(found.id.as_deref(), Some("A!1"));
    proxy.list_unusable_items(ACCOUNT, "", 500).await.unwrap();
    proxy.set_selection(ACCOUNT, &["A!2"]).await.unwrap();
    assert_eq!(proxy.selection(ACCOUNT).await.unwrap().excluded, ["A!2"]);
    proxy.dismiss_tree_notice(ACCOUNT).await.unwrap();
    assert_eq!(
        proxy.providers().await.unwrap(),
        [("onedrive".to_owned(), "OneDrive".to_owned())]
    );

    let mut syncing = call_setup_methods(&proxy).await;
    syncing.extend(call_syncing_methods(&proxy).await);
    for (method, _, outcome) in &syncing {
        assert_eq!(outcome, "ok", "{method}");
    }

    let state = fake.state();
    assert_eq!(state.calls.len(), 25 + syncing.len(), "{:?}", state.calls);
    // The name was trimmed before the core saw it, and every own call names its caller.
    assert!(
        state
            .calls
            .contains(&format!("RenameAccount({ACCOUNT}, Home)"))
    );
    assert!(state.calls.contains(&format!("SignOut({ACCOUNT}, Defer)")));
    let me = client.unique_name().unwrap().to_string();
    assert!(state.callers.iter().flatten().all(|caller| *caller == me));
}

/// A caller that leaves the bus while its call runs: the interface tells the core once the call
/// returns, for every call that starts something for its caller, so nothing outlives it. (The
/// daemon's own watch of departures is not running here: only the interface can tell.)
#[tokio::test]
async fn a_caller_that_left_during_its_call_is_forgotten() {
    let (bus, _daemon, fake) = daemon().await;
    let watcher = zbus::fdo::DBusProxy::new(&bus.connect().await.unwrap())
        .await
        .unwrap();
    for (method, body) in [
        ("BeginSignIn", vec!["onedrive", ""]),
        ("ReauthenticateAccount", vec![ACCOUNT]),
        ("SetClientId", vec![ACCOUNT, ""]),
        ("ReportView", vec![ACCOUNT, "account"]),
    ] {
        let release = Arc::new(tokio::sync::Notify::new());
        {
            let mut state = fake.state();
            state.calls.clear();
            state.callers.clear();
            state.hold = Some(release.clone());
        }
        let client = bus.connect().await.unwrap();
        let caller = client.unique_name().unwrap().to_owned();
        let message = zbus::Message::method_call(my_drive_ipc::OBJECT_PATH, method)
            .destination(BUS_NAME)
            .interface(my_drive_ipc::INTERFACE);
        let message = match body.as_slice() {
            [one] => message.build(&(*one,)),
            [one, two] if method == "ReportView" => message.build(&(*one, *two, true)),
            [one, two] => message.build(&(*one, *two)),
            other => panic!("{other:?}"),
        }
        .unwrap();
        client.send(&message).await.unwrap();
        // The call reached the core, which has not answered yet; the caller leaves meanwhile.
        until(|| fake.state().calls.len() == 1).await;
        client.close().await.unwrap();
        let name = zbus::names::BusName::from(caller.as_ref());
        tokio::time::timeout(TIMEOUT, async {
            while watcher.name_has_owner(name.clone()).await.unwrap() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(fake.state().calls.len(), 1, "{method}");
        release.notify_one();
        until(|| fake.state().calls.len() == 2).await;
        let state = fake.state();
        assert_eq!(state.calls[1], "CallerLeft()", "{method}");
        assert_eq!(
            state.callers,
            [Some(caller.to_string()), Some(caller.to_string())],
            "{method}"
        );
    }
}

/// Waits until `check` holds.
async fn until(mut check: impl FnMut() -> bool) {
    tokio::time::timeout(TIMEOUT, async {
        while !check() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("it did not happen in time");
}

#[tokio::test]
async fn another_program_of_the_user_may_only_read_and_ask_for_checks() {
    const NAME: &str = "another_program_of_the_user_may_only_read_and_ask_for_checks";
    if let Ok(mode) = std::env::var(CHILD) {
        return run_child(&mode).await;
    }
    let (bus, _daemon, fake) = daemon().await;
    let outcomes = call_from_another_program(&bus, NAME, "plain").await;
    let own_only: Vec<&str> = OWN_ONLY.to_vec();
    for (method, outcome) in &outcomes {
        if own_only.contains(&method.as_str()) {
            assert!(
                outcome.starts_with(NOT_ALLOWED)
                    && outcome.contains("only from the my-drive window"),
                "{method}: {outcome}"
            );
        } else {
            assert_eq!(outcome, "ok", "{method}");
        }
    }
    // Only the "any" calls reached the core.
    assert_eq!(fake.state().calls.len(), 18, "{:?}", fake.state().calls);
}

#[tokio::test]
async fn a_caller_whose_process_cannot_be_read_may_not_call_at_all() {
    const NAME: &str = "a_caller_whose_process_cannot_be_read_may_not_call_at_all";
    if let Ok(mode) = std::env::var(CHILD) {
        return run_child(&mode).await;
    }
    // A process that made itself non-dumpable hides its namespaces and executable from other
    // processes of its user: the check fails closed, for the "any" calls too.
    let (bus, _daemon, fake) = daemon().await;
    for (method, outcome) in call_from_another_program(&bus, NAME, "undumpable").await {
        assert!(
            outcome.starts_with(NOT_ALLOWED) && outcome.contains("could not be read"),
            "{method}: {outcome}"
        );
    }
    assert_eq!(fake.state().calls, Vec::<String>::new());
}

/// The methods only our own window and CLI may call.
const OWN_ONLY: [&str; 30] = [
    "AccountProblem",
    "BeginSignIn",
    "CancelSignIn",
    "SignInAddress",
    "ReauthenticateAccount",
    "SetClientId",
    "RenameAccount",
    "SignOut",
    "CancelSignOut",
    "ReportView",
    "FolderTreeSummary",
    "ListRemoteFolders",
    "FindRemoteFolder",
    "ListUnusableItems",
    "Selection",
    "SetSelection",
    "DismissTreeNotice",
    "ProposedSyncRoot",
    "CheckSyncRoot",
    "FinishSetup",
    "LocateSyncRoot",
    "UseSyncRoot",
    "DownloadAgain",
    "ContinueWithFolder",
    "PrepareAdoptDrive",
    "AdoptReplacedDrive",
    "SyncIssueItems",
    "DismissSyncIssues",
    "SafetyStopFiles",
    "ResolveSafetyStop",
];

#[tokio::test]
async fn arguments_are_checked_before_the_core_sees_them() {
    let (bus, _daemon, fake) = daemon().await;
    let client = bus.connect().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    let name = |result: zbus::Result<()>| match result {
        Err(zbus::Error::MethodError(name, _, _)) => name.to_string(),
        other => panic!("{other:?}"),
    };
    let unknown_account = "io.github.dogusp.MyDrive.Error.UnknownAccount";
    let invalid = "io.github.dogusp.MyDrive.Error.InvalidArgument";
    assert_eq!(name(proxy.check_now("../etc").await), unknown_account);
    assert_eq!(
        name(proxy.check_now(&ACCOUNT.to_uppercase()).await),
        unknown_account
    );
    assert_eq!(
        name(proxy.sign_out(ACCOUNT, "maybe").await.map(drop)),
        invalid
    );
    assert_eq!(
        name(proxy.report_view(ACCOUNT, "Files", true).await),
        invalid
    );
    assert_eq!(
        name(
            proxy
                .begin_sign_in("onedrive", &"a".repeat(65))
                .await
                .map(drop)
        ),
        invalid
    );
    assert_eq!(
        name(proxy.cancel_sign_in("x").await),
        "io.github.dogusp.MyDrive.Error.UnknownSignIn"
    );
    assert_eq!(
        name(proxy.cancel_sign_out("x").await),
        "io.github.dogusp.MyDrive.Error.UnknownSignOut"
    );
    let unknown_folder = "io.github.dogusp.MyDrive.Error.UnknownFolder";
    for (folder, after_name, after_id, limit, expected) in [
        ("", "", "", 0, invalid),
        ("", "", "", 501, invalid),
        ("a b", "", "", 1, unknown_folder),
        // The entry to go on after needs both of its parts.
        ("", "Documents", "", 1, invalid),
        ("", "", "A!1", 1, invalid),
        ("", &*"x".repeat(2049), "A!1", 1, invalid),
    ] {
        let call = proxy.list_remote_folders(ACCOUNT, folder, after_name, after_id, limit);
        assert_eq!(name(call.await.map(drop)), expected, "{folder} {limit}");
    }
    let call = proxy.list_unusable_items(ACCOUNT, "", 501);
    assert_eq!(name(call.await.map(drop)), invalid);
    let long = "x".repeat(70_000);
    let path = [long.as_str()];
    let call = proxy.find_remote_folder(ACCOUNT, &path);
    assert_eq!(name(call.await.map(drop)), invalid);
    let many = vec!["A!1"; 10_001];
    assert_eq!(name(proxy.set_selection(ACCOUNT, &many).await), invalid);
    let call = proxy.set_selection(ACCOUNT, &["A!1", "a\nb"]);
    assert_eq!(name(call.await), unknown_folder);
    assert_eq!(name(proxy.dismiss_tree_notice("x").await), unknown_account);
    arguments_of_syncing_are_checked(&proxy).await;
    let refused = proxy
        .rename_account(ACCOUNT, &"x".repeat(100_000))
        .await
        .unwrap();
    assert_eq!(refused, my_drive_ipc::types::RenameResult::TooLong);
    let refused = proxy.rename_account(ACCOUNT, "a\u{202e}b").await.unwrap();
    assert_eq!(
        refused,
        my_drive_ipc::types::RenameResult::ForbiddenCharacter
    );
    assert!(fake.state().calls.is_empty(), "{:?}", fake.state().calls);
}

/// The part of `arguments_are_checked_before_the_core_sees_them` about syncing.
async fn arguments_of_syncing_are_checked(proxy: &DaemonProxy<'_>) {
    let name = |outcome: String| {
        let rest = outcome.strip_prefix("io.github.dogusp.MyDrive.Error.");
        rest.unwrap_or(&outcome)
            .split(':')
            .next()
            .unwrap()
            .to_owned()
    };
    let token = FakeSyncing::TOKEN;
    let long = "a".repeat(20_000);
    for (called, expected) in [
        (outcome(proxy.pause("x").await), "UnknownAccount"),
        (
            outcome(proxy.finish_setup(ACCOUNT, "x", &[]).await),
            "UnknownCheck",
        ),
        (
            outcome(proxy.finish_setup(ACCOUNT, token, &["a b"]).await),
            "UnknownFolder",
        ),
        (
            outcome(proxy.use_sync_root(ACCOUNT, "").await),
            "UnknownCheck",
        ),
        (
            outcome(proxy.adopt_replaced_drive(ACCOUNT, "../x").await),
            "UnknownCheck",
        ),
        (
            outcome(proxy.activity(ACCOUNT, 0, 0).await),
            "InvalidArgument",
        ),
        (
            outcome(
                proxy
                    .sync_issue_items(ACCOUNT, "unknown", "fix", "", 1)
                    .await,
            ),
            "InvalidArgument",
        ),
        (
            outcome(
                proxy
                    .sync_issue_items(ACCOUNT, "in_use", "Fix", "", 1)
                    .await,
            ),
            "InvalidArgument",
        ),
        (
            outcome(
                proxy
                    .sync_issue_items(ACCOUNT, "in_use", "fix", &long, 1)
                    .await,
            ),
            "InvalidArgument",
        ),
        (
            outcome(
                proxy
                    .sync_issue_items(ACCOUNT, "in_use", "fix", "", 501)
                    .await,
            ),
            "InvalidArgument",
        ),
        (
            outcome(proxy.retry_sync_issues(ACCOUNT, "nope").await),
            "InvalidArgument",
        ),
        (
            outcome(proxy.dismiss_sync_issues(ACCOUNT, "").await),
            "InvalidArgument",
        ),
        (
            outcome(proxy.safety_stop_files(ACCOUNT, "x", 0, 1, "name").await),
            "UnknownStop",
        ),
        (
            outcome(proxy.safety_stop_files(ACCOUNT, STOP, 0, 1, "date").await),
            "InvalidArgument",
        ),
        (
            outcome(proxy.resolve_safety_stop(ACCOUNT, STOP, "delete").await),
            "InvalidArgument",
        ),
        (
            outcome(proxy.show_in_folder(ACCOUNT, "../.ssh", "").await),
            "InvalidArgument",
        ),
        (
            outcome(proxy.show_in_folder(ACCOUNT, "/etc", "").await),
            "InvalidArgument",
        ),
    ] {
        assert_eq!(name(called), expected);
    }
    // Answers, as they are what a person sees.
    let check = proxy.check_sync_root(ACCOUNT, &long).await.unwrap();
    assert_eq!(check, FolderCheck::refused(FolderRefusal::UnusablePath));
    let answer = proxy.resolve_safety_stop(ACCOUNT, "x", "keep_here").await;
    assert_eq!(answer.unwrap(), StopAnswer::Changed);
}

/// What the core is given for the arguments that are left out or read as something else.
#[tokio::test]
async fn optional_arguments_of_syncing_reach_the_core_as_such() {
    let (bus, _daemon, fake) = daemon().await;
    let client = bus.connect().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    proxy.activity(ACCOUNT, 0, 5).await.unwrap();
    proxy.open_sync_root(ACCOUNT, "a\nb").await.unwrap();
    proxy.show_in_folder(ACCOUNT, "a/b", "token").await.unwrap();
    let answer = proxy.resolve_safety_stop(ACCOUNT, STOP, "bring_back").await;
    assert_eq!(answer.unwrap(), StopAnswer::NotOffered);
    let answer = proxy.resolve_safety_stop(ACCOUNT, STOP, "keep_here").await;
    assert_eq!(answer.unwrap(), StopAnswer::Ok);
    assert_eq!(proxy.safety_stops(ACCOUNT).await.unwrap(), Vec::new());
    assert_eq!(
        fake.state().calls,
        [
            format!("Activity({ACCOUNT}, 0, 5)"),
            format!("OpenSyncRoot({ACCOUNT}, )"),
            format!("ShowInFolder({ACCOUNT}, a/b, token)"),
            format!("ResolveSafetyStop({ACCOUNT}, {STOP}, BringBack)"),
            format!("ResolveSafetyStop({ACCOUNT}, {STOP}, KeepHere)"),
            format!("SafetyStops({ACCOUNT})"),
        ]
    );
}

/// The signals about syncing name the account and nothing else, to everyone.
#[tokio::test]
async fn changes_of_syncing_are_told_to_everyone() {
    let (bus, daemon, _fake) = daemon().await;
    let other = bus.connect().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&other, BUS_NAME).await.unwrap();
    let mut signals = proxy.inner().receive_all_signals().await.unwrap();
    for event in [
        Event::SyncProgressChanged(ACCOUNT.to_owned()),
        Event::ActivityChanged(ACCOUNT.to_owned()),
        Event::SyncIssuesChanged(ACCOUNT.to_owned()),
    ] {
        emit(&daemon, event).await.unwrap();
    }
    for expected in [
        "SyncProgressChanged",
        "ActivityChanged",
        "SyncIssuesChanged",
    ] {
        let signal = tokio::time::timeout(TIMEOUT, signals.next())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(signal.header().member().unwrap().as_str(), expected);
        let account: String = signal.body().deserialize().unwrap();
        assert_eq!(account, ACCOUNT);
    }
}

#[tokio::test]
async fn progress_reaches_only_the_connection_it_is_for() {
    let (bus, daemon, _fake) = daemon().await;
    let mine = bus.connect().await.unwrap();
    let other = bus.connect().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let my_proxy = DaemonProxy::new(&mine, BUS_NAME).await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let other_proxy = DaemonProxy::new(&other, BUS_NAME).await.unwrap();
    let mut my_steps = my_proxy.receive_sign_in_progress().await.unwrap();
    let mut other_steps = other_proxy.receive_sign_in_progress().await.unwrap();
    let mut my_sign_outs = my_proxy.receive_sign_out_progress().await.unwrap();
    let mut other_changes = other_proxy.receive_account_changed().await.unwrap();

    let to: zbus::names::OwnedUniqueName = mine.unique_name().unwrap().to_owned();
    let step = SignInStep::BrowserOpened {
        host: "login.microsoftonline.com".to_owned(),
    };
    emit(
        &daemon,
        Event::SignInProgress {
            to: to.clone(),
            id: ACCOUNT.to_owned(),
            step: step.clone(),
        },
    )
    .await
    .unwrap();
    let finished = SignOutStep::Finished {
        result: SignOutResult::Ok,
        reason: None,
        details: None,
    };
    emit(
        &daemon,
        Event::SignOutProgress {
            to,
            id: ACCOUNT.to_owned(),
            step: finished.clone(),
        },
    )
    .await
    .unwrap();
    emit(&daemon, Event::AccountChanged(ACCOUNT.to_owned()))
        .await
        .unwrap();

    let signal = tokio::time::timeout(TIMEOUT, my_steps.next())
        .await
        .unwrap()
        .unwrap();
    let args = signal.args().unwrap();
    assert_eq!(args.id, ACCOUNT);
    assert_eq!(SignInStep::from_wire(&args.step, args.data), step);
    let signal = tokio::time::timeout(TIMEOUT, my_sign_outs.next())
        .await
        .unwrap()
        .unwrap();
    let args = signal.args().unwrap();
    assert_eq!(SignOutStep::from_wire(&args.step, args.data), finished);
    // The broadcast reaches the other connection, sent after the unicast: had the unicast been
    // delivered there, it would have come first.
    let changed = tokio::time::timeout(TIMEOUT, other_changes.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(changed.args().unwrap().account, ACCOUNT);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), other_steps.next())
            .await
            .is_err(),
        "the other connection saw the sign-in's progress"
    );
}

/// Every connection hears that an account's folder tree changed: the signal names the account and
/// nothing on its drive.
#[tokio::test]
async fn a_changed_folder_tree_is_told_to_everyone() {
    let (bus, daemon, _fake) = daemon().await;
    let other = bus.connect().await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let proxy = DaemonProxy::new(&other, BUS_NAME).await.unwrap();
    let mut changes = proxy.receive_folder_tree_changed().await.unwrap();
    emit(&daemon, Event::FolderTreeChanged(ACCOUNT.to_owned()))
        .await
        .unwrap();
    let signal = tokio::time::timeout(TIMEOUT, changes.next())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(signal.message().body().signature().to_string(), "s");
    assert_eq!(signal.args().unwrap().account, ACCOUNT);
}
