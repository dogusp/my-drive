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
    service::{Limits, RunError, Stop, run_on},
};
use tokio::sync::oneshot;
use zbus::connection::Builder;

const TIMEOUT: Duration = Duration::from_secs(10);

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
    let service = tokio::spawn(run_on(
        Builder::address(bus.address()),
        async {
            let _ = stopped.await;
            Stop::Terminate
        },
        Limits::default(),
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
    let service = tokio::spawn(run_on(
        Builder::address(bus.address()),
        std::future::pending(),
        Limits::default(),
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
    let first = tokio::spawn(run_on(
        Builder::address(bus.address()),
        std::future::pending(),
        Limits::default(),
    ));
    let client = bus.connect().await.unwrap();
    let owner = wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();

    let second = run_on(
        Builder::address(bus.address()),
        std::future::pending(),
        Limits::default(),
    )
    .await;
    let Err(error) = second else {
        panic!("the second service started");
    };
    assert!(matches!(error, RunError::Ipc(IpcError::AlreadyRunning)));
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
    let result = run_on(
        Builder::address(silent.address()),
        std::future::pending(),
        short_limits(),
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
    let service = tokio::spawn(run_on(
        Builder::address(silent.address()),
        async {
            let _ = stopped.await;
            Stop::Interrupt
        },
        // A start-up limit far beyond the test's: only the stop can end it in time.
        Limits {
            start_up: Duration::from_secs(600),
            method_call: Duration::from_secs(600),
        },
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
    let result = run_on(
        Builder::address(address.as_str()),
        std::future::pending(),
        Limits::default(),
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
