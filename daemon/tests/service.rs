//! The daemon's service in-process, on a private bus or a bus that never answers: how it
//! starts, stops and gives up.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

use std::time::{Duration, Instant};

use my_drive_ipc::{BUS_NAME, DaemonProxy, Error as IpcError};
use my_drive_test_bus::{SilentListener, TestBus, wait_for_owner, wait_until_unowned};
use my_drived::{
    exit::Status,
    service::{Limits, RunError, Setup, Stop, run_on},
};
use tokio::sync::oneshot;
use zbus::connection::Builder;

const TIMEOUT: Duration = Duration::from_secs(10);

/// A setup for an in-process daemon: its state in a folder of its own (returned, to be kept
/// for as long as the daemon runs), this test binary as its own program, Microsoft's real
/// endpoints (never called: nothing here signs in).
fn setup(limits: Limits) -> (Setup, tempfile::TempDir) {
    let state = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let setup = Setup {
        limits,
        state_folder: state.path().join("my-drive"),
        callers: my_drive_ipc::CallerPolicy::trusting([std::env::current_exe().unwrap()]),
        microsoft: std::sync::Arc::new(my_drive_core::MicrosoftOnline),
        timing: my_drive_core::Timing::default(),
    };
    (setup, state)
}

fn short_limits() -> Limits {
    Limits {
        start_up: Duration::from_millis(300),
        method_call: Duration::from_millis(300),
    }
}

#[tokio::test]
async fn it_serves_until_stopped_and_then_frees_the_name() {
    let bus = TestBus::builder().start_or_fail();
    let (stop, stopped) = oneshot::channel::<()>();
    let (config, _state) = setup(Limits::default());
    let service = tokio::spawn(run_on(
        Builder::address(bus.address()),
        async {
            let _ = stopped.await;
            Stop::Terminate
        },
        config,
    ));

    let client = bus.connect().await.unwrap();
    wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();
    // The daemon's own test addresses the well-known name: the window and the CLI check the
    // owner first (crates/ipc's tests).
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let daemon = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    assert_eq!(daemon.version().await.unwrap(), my_drived::VERSION);

    stop.send(()).unwrap();
    let reason = tokio::time::timeout(TIMEOUT, service)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reason.unwrap(), Stop::Terminate);
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
}

#[tokio::test]
async fn it_stops_with_bus_closed_when_the_bus_goes_away() {
    let bus = TestBus::builder().start_or_fail();
    let (config, _state) = setup(Limits::default());
    let service = tokio::spawn(run_on(
        Builder::address(bus.address()),
        std::future::pending(),
        config,
    ));
    {
        let client = bus.connect().await.unwrap();
        wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();
    }

    drop(bus);
    let reason = tokio::time::timeout(TIMEOUT, service)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reason.unwrap(), Stop::BusClosed);
}

#[tokio::test]
async fn a_second_service_on_the_same_bus_is_already_running() {
    let bus = TestBus::builder().start_or_fail();
    let (first_config, _first_state) = setup(Limits::default());
    let first = tokio::spawn(run_on(
        Builder::address(bus.address()),
        std::future::pending(),
        first_config,
    ));
    let client = bus.connect().await.unwrap();
    let owner = wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();

    let (second_config, second_state) = setup(Limits::default());
    let second_folder = second_config.state_folder.clone();
    let second = run_on(
        Builder::address(bus.address()),
        std::future::pending(),
        second_config,
    )
    .await;
    let Err(error) = second else {
        panic!("the second service started");
    };
    assert!(matches!(error, RunError::Ipc(IpcError::AlreadyRunning)));
    // The second daemon touched nothing of the user's: not even its state folder.
    assert!(!second_folder.exists());
    drop(second_state);
    assert_eq!(error.exit_status(), Status::AlreadyRunning);
    assert_eq!(
        wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap(),
        owner
    );
    first.abort();
}

#[tokio::test]
async fn a_bus_that_never_answers_ends_the_start_up_with_a_failure() {
    let silent = SilentListener::start().unwrap();
    let started = Instant::now();
    let (config, _state) = setup(short_limits());
    let result = run_on(
        Builder::address(silent.address()),
        std::future::pending(),
        config,
    )
    .await;
    let Err(error) = result else {
        panic!("the service started on a silent bus");
    };
    assert!(
        matches!(error, RunError::StartUpTimeout(limit) if limit == short_limits().start_up),
        "{error:?}"
    );
    assert_eq!(error.exit_status(), Status::Failure);
    assert!(started.elapsed() < TIMEOUT);
    assert!(
        silent.wait_for_connection(TIMEOUT),
        "the service never connected"
    );
}

#[tokio::test]
async fn a_stop_while_starting_up_ends_the_service_at_once() {
    let silent = SilentListener::start().unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let (config, _state) = setup(Limits {
        start_up: Duration::from_secs(600),
        method_call: Duration::from_secs(600),
    });
    let service = tokio::spawn(run_on(
        Builder::address(silent.address()),
        async {
            let _ = stopped.await;
            Stop::Interrupt
        },
        // A start-up limit far beyond the test's: only the stop can end it in time.
        config,
    ));
    let waited = tokio::task::spawn_blocking(move || {
        let connected = silent.wait_for_connection(TIMEOUT);
        (connected, silent)
    })
    .await
    .unwrap();
    assert!(waited.0, "the service never connected");

    stop.send(()).unwrap();
    let reason = tokio::time::timeout(TIMEOUT, service)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reason.unwrap(), Stop::Interrupt);
}

#[tokio::test]
async fn no_bus_at_the_address_is_a_session_bus_error() {
    let empty = tempfile::tempdir().unwrap();
    let address = format!("unix:path={}/no-bus-here", empty.path().display());
    let (config, _state) = setup(Limits::default());
    let result = run_on(
        Builder::address(address.as_str()),
        std::future::pending(),
        config,
    )
    .await;
    let Err(error) = result else {
        panic!("the service started without a bus");
    };
    assert!(
        matches!(error, RunError::Ipc(IpcError::SessionBus(_))),
        "{error:?}"
    );
    assert_eq!(error.exit_status(), Status::Failure);
}

#[tokio::test]
async fn the_core_answers_over_the_bus_and_stops_with_the_daemon() {
    let bus = TestBus::builder().start_or_fail();
    let _keyring = my_drive_test_bus::keyring::TestKeyring::start_or_fail(
        &bus,
        my_drive_test_bus::keyring::KeyringState::Unlocked,
    )
    .await;
    let (config, state) = setup(Limits::default());
    let folder = config.state_folder.clone();
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run_on(
        Builder::address(bus.address()),
        async {
            let _ = stopped.await;
            Stop::Terminate
        },
        config,
    ));
    let client = bus.connect().await.unwrap();
    wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "tests the daemon's own interface, on a private bus"
    )]
    let daemon = DaemonProxy::new(&client, BUS_NAME).await.unwrap();
    assert_eq!(
        daemon.list_accounts().await.unwrap(),
        Vec::<my_drive_ipc::types::AccountSummary>::new()
    );
    let store = daemon.check_secret_store().await.unwrap();
    assert_eq!(
        store.state,
        my_drive_ipc::types::SecretStoreAvailability::Available
    );
    assert_eq!(daemon.redirect_uri().await.unwrap(), "http://localhost");
    // The account file's folder was made, private.
    assert!(folder.is_dir());
    let mode = std::fs::metadata(&folder).unwrap().permissions();
    assert_eq!(
        std::os::unix::fs::PermissionsExt::mode(&mode) & 0o777,
        0o700
    );

    stop.send(()).unwrap();
    let reason = tokio::time::timeout(TIMEOUT, service)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reason.unwrap(), Stop::Terminate);
    drop(state);
}

#[tokio::test]
async fn a_newer_account_file_stops_the_daemon_with_its_own_status() {
    let bus = TestBus::builder().start_or_fail();
    let (config, state) = setup(Limits::default());
    std::fs::create_dir_all(&config.state_folder).unwrap();
    std::fs::write(
        config.state_folder.join("accounts.json"),
        r#"{"version": 99, "accounts": []}"#,
    )
    .unwrap();
    let result = run_on(
        Builder::address(bus.address()),
        std::future::pending(),
        config,
    )
    .await;
    let Err(error) = result else {
        panic!("the daemon started with a newer account file");
    };
    assert!(matches!(error, RunError::Core(_)), "{error:?}");
    // Not a failure a restart can fix: the unit's RestartPreventExitStatus lists it.
    assert_eq!(error.exit_status(), Status::NewerState);
    // It gave its name up.
    let client = bus.connect().await.unwrap();
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();
    drop(state);
}
