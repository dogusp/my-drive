//! The interface end to end: the clients against the served object, over a direct connection
//! and over a private session bus, activation allowed and refused, the watch on the name, and
//! the name as the one-daemon lock.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

use std::{
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    time::Duration,
};

use futures_util::StreamExt;
use my_drive_ipc::{
    Activation, BUS_NAME, DaemonClient, DaemonInterface, DaemonProxy, Error, INTERFACE,
    OBJECT_PATH, serve, watch_owner,
};
use my_drive_test_bus::{TestBus, wait_for_owner, wait_until_unowned};
use zbus::{Guid, connection::Builder, fdo::IntrospectableProxy};

const TIMEOUT: Duration = Duration::from_secs(10);

/// A server and a client connected to each other directly, without a bus.
async fn peer_to_peer() -> (zbus::Connection, zbus::Connection) {
    let (server_socket, client_socket) = UnixStream::pair().unwrap();
    let server = Builder::unix_stream(server_socket)
        .p2p()
        .server(Guid::generate())
        .build();
    let client = Builder::unix_stream(client_socket).p2p().build();
    let (server, client) = tokio::join!(server, client);
    (server.unwrap(), client.unwrap())
}

#[tokio::test]
async fn the_proxy_reads_the_version_the_object_serves() {
    let (server, client) = peer_to_peer().await;
    let _registration = serve(&server, DaemonInterface::new("7.8.9-test"))
        .await
        .unwrap();

    let proxy = DaemonProxy::new(&client).await.unwrap();
    assert_eq!(proxy.version().await.unwrap(), "7.8.9-test");
}

#[tokio::test]
async fn the_object_is_introspectable_under_the_published_names() {
    let (server, client) = peer_to_peer().await;
    let _registration = serve(&server, DaemonInterface::new("1.0.0")).await.unwrap();

    let introspectable = IntrospectableProxy::builder(&client)
        .destination(BUS_NAME)
        .path(OBJECT_PATH)
        .build()
        .await
        .unwrap();
    let xml = introspectable.introspect().await.unwrap();
    assert!(xml.contains(&format!(r#"<interface name="{INTERFACE}">"#)));
    assert!(xml.contains(r#"<property name="Version" type="s" access="read">"#));
    assert!(xml.contains(
        r#"<annotation name="org.freedesktop.DBus.Property.EmitsChangedSignal" value="const"/>"#
    ));
}

#[tokio::test]
async fn serving_twice_on_one_connection_is_refused() {
    let (server, _client) = peer_to_peer().await;
    let _registration = serve(&server, DaemonInterface::new("1.0.0")).await.unwrap();

    let second = serve(&server, DaemonInterface::new("2.0.0")).await;
    assert!(matches!(second, Err(Error::Register(_))), "{second:?}");
}

#[tokio::test]
async fn the_daemon_owns_its_name_on_the_bus() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let _registration = serve(&daemon, DaemonInterface::new("1.2.3")).await.unwrap();

    let client = bus.connect().await.unwrap();
    let owner = wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();
    assert_eq!(Some(&owner), daemon.unique_name());
    let proxy = DaemonProxy::new(&client).await.unwrap();
    assert_eq!(proxy.version().await.unwrap(), "1.2.3");
}

#[tokio::test]
async fn a_second_daemon_is_refused_and_the_first_keeps_the_name() {
    let bus = TestBus::builder().start_or_fail();
    let first = bus.connect().await.unwrap();
    let _registration = serve(&first, DaemonInterface::new("first")).await.unwrap();

    let second = bus.connect().await.unwrap();
    let refused = serve(&second, DaemonInterface::new("second")).await;
    assert!(matches!(refused, Err(Error::AlreadyRunning)), "{refused:?}");

    // The refused daemon no longer serves its object either.
    let objects = second.object_server();
    assert!(
        objects
            .interface::<_, DaemonInterface>(OBJECT_PATH)
            .await
            .is_err()
    );

    let client = bus.connect().await.unwrap();
    let owner = wait_for_owner(&client, BUS_NAME, TIMEOUT).await.unwrap();
    assert_eq!(Some(&owner), first.unique_name());
    let proxy = DaemonProxy::new(&client).await.unwrap();
    assert_eq!(proxy.version().await.unwrap(), "first");
}

#[tokio::test]
async fn the_name_cannot_be_taken_over() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let _registration = serve(&daemon, DaemonInterface::new("1.0.0")).await.unwrap();

    // `request_name` asks with REPLACE_EXISTING: the bus must refuse because the daemon did not
    // allow replacement.
    let intruder = bus.connect().await.unwrap();
    let taken = intruder.request_name(BUS_NAME).await;
    assert!(matches!(taken, Err(zbus::Error::NameTaken)), "{taken:?}");

    let owner = wait_for_owner(&intruder, BUS_NAME, TIMEOUT).await.unwrap();
    assert_eq!(Some(&owner), daemon.unique_name());
}

#[tokio::test]
async fn releasing_frees_the_name_for_a_new_daemon() {
    let bus = TestBus::builder().start_or_fail();
    let old = bus.connect().await.unwrap();
    let registration = serve(&old, DaemonInterface::new("old")).await.unwrap();

    registration.release().await.unwrap();
    let client = bus.connect().await.unwrap();
    wait_until_unowned(&client, BUS_NAME, TIMEOUT)
        .await
        .unwrap();

    // The old connection is still open, and the new daemon takes over at once.
    let new = bus.connect().await.unwrap();
    let _registration = serve(&new, DaemonInterface::new("new")).await.unwrap();
    let proxy = DaemonProxy::new(&client).await.unwrap();
    assert_eq!(proxy.version().await.unwrap(), "new");
    assert!(!old.is_closed());
}

/// Set in the environment of this test binary when it runs itself as a child process for the
/// `connect` tests: `connect` reads the session bus address from the environment, which a test
/// cannot change in its own process.
const CHILD: &str = "MY_DRIVE_IPC_TEST_CHILD";

/// Runs the test `name` of this binary in a child process whose environment `command` set up.
fn run_as_child(mut command: std::process::Command, name: &str) {
    let output = command
        .args(["--exact", name, "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the child failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // The child must have run the test, not filtered it out.
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[tokio::test]
async fn connect_reaches_the_daemon_on_the_session_bus() {
    const NAME: &str = "connect_reaches_the_daemon_on_the_session_bus";
    if std::env::var_os(CHILD).is_some_and(|name| name == NAME) {
        let client = my_drive_ipc::connect().await.unwrap();
        assert_eq!(client.activation(), Activation::Allow);
        assert_eq!(client.version().await.unwrap(), "via-connect");
        let client = my_drive_ipc::connect_with(Activation::Never).await.unwrap();
        assert_eq!(client.activation(), Activation::Never);
        assert_eq!(client.version().await.unwrap(), "via-connect");
        return;
    }

    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let _registration = serve(&daemon, DaemonInterface::new("via-connect"))
        .await
        .unwrap();
    let command = bus.command(std::env::current_exe().unwrap());
    tokio::task::spawn_blocking(move || run_as_child(command, NAME))
        .await
        .unwrap();
}

#[tokio::test]
async fn connect_without_a_session_bus_is_a_session_bus_error() {
    const NAME: &str = "connect_without_a_session_bus_is_a_session_bus_error";
    if std::env::var_os(CHILD).is_some_and(|name| name == NAME) {
        let result = my_drive_ipc::connect().await;
        assert!(matches!(result, Err(Error::SessionBus(_))), "{result:?}");
        return;
    }

    let empty = tempfile::tempdir().unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/no-bus-here", empty.path().display()),
        )
        .env("XDG_RUNTIME_DIR", empty.path());
    run_as_child(command, NAME);
}

#[tokio::test]
async fn releasing_a_name_the_connection_no_longer_owns_is_an_error() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let registration = serve(&daemon, DaemonInterface::new("1.0.0")).await.unwrap();
    assert!(daemon.release_name(BUS_NAME).await.unwrap());

    let result = registration.release().await;
    assert!(matches!(result, Err(Error::NotOwner)), "{result:?}");
}

/// A shell script for a service file that, if the bus ever starts it, leaves `marker` behind and
/// fails without taking the name. Run by `/bin/sh`, not executed itself: see
/// `my_drive_test_bus::Builder::activatable_with`.
fn marker_script(dir: &Path, marker: &Path) -> PathBuf {
    let script = dir.join("started");
    // Exits with a failure, so the bus answers the activating call at once with an error
    // instead of waiting for the name until its activation timeout.
    let marker = shell_quoted(marker.to_str().unwrap());
    std::fs::write(&script, format!("touch {marker}\nexit 1\n")).unwrap();
    script
}

/// `text` as one shell word: in single quotes, each `'` closed, escaped and reopened.
fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[test]
fn shell_quoting_keeps_one_word() {
    assert_eq!(shell_quoted("a b"), "'a b'");
    assert_eq!(shell_quoted("it's"), r"'it'\''s'");
    assert_eq!(shell_quoted("$(x) `y`"), "'$(x) `y`'");
}

#[tokio::test]
async fn activation_never_does_not_start_an_activatable_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("activated");
    let bus = TestBus::builder()
        .activatable_with(
            BUS_NAME,
            "/bin/sh",
            &[marker_script(dir.path(), &marker).to_str().unwrap()],
        )
        .start_or_fail();
    let connection = bus.connect().await.unwrap();

    let client = DaemonClient::new(&connection, Activation::Never)
        .await
        .unwrap();
    assert_eq!(client.activation(), Activation::Never);
    let result = client.version().await;
    assert!(matches!(result, Err(Error::NotRunning)), "{result:?}");
    // Give a wrongly started program time to run, then check it never did.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!marker.exists(), "the bus started the daemon");

    // The same call allowing activation does start the program, which proves the service file
    // works and that only the flag kept it from running above.
    let client = DaemonClient::new(&connection, Activation::Allow)
        .await
        .unwrap();
    let result = tokio::time::timeout(TIMEOUT, client.version())
        .await
        .unwrap();
    // The program exits 1 without taking the name: a failed start, not a missing daemon.
    assert!(
        matches!(result, Err(Error::ActivationFailed(_))),
        "{result:?}"
    );
    assert!(marker.exists(), "the bus did not start the program");
}

#[tokio::test]
async fn a_daemon_that_cannot_be_executed_is_an_activation_failure() {
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("not-here");
    let bus = TestBus::builder()
        .activatable(BUS_NAME, &missing)
        .start_or_fail();
    let connection = bus.connect().await.unwrap();
    let client = DaemonClient::new(&connection, Activation::Allow)
        .await
        .unwrap();
    let result = tokio::time::timeout(TIMEOUT, client.version())
        .await
        .unwrap();
    assert!(
        matches!(result, Err(Error::ActivationFailed(_))),
        "{result:?}"
    );
}

#[tokio::test]
async fn activation_never_reads_from_a_running_daemon() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let _registration = serve(&daemon, DaemonInterface::new("never-but-running"))
        .await
        .unwrap();

    let client = DaemonClient::new(&bus.connect().await.unwrap(), Activation::Never)
        .await
        .unwrap();
    assert_eq!(client.version().await.unwrap(), "never-but-running");
    let client = DaemonClient::new(client.connection(), Activation::Allow)
        .await
        .unwrap();
    assert_eq!(client.version().await.unwrap(), "never-but-running");
}

#[tokio::test]
async fn activation_never_without_an_activatable_daemon_is_not_running() {
    let bus = TestBus::builder().start_or_fail();
    let connection = bus.connect().await.unwrap();
    for activation in [Activation::Never, Activation::Allow] {
        let client = DaemonClient::new(&connection, activation).await.unwrap();
        let result = client.version().await;
        assert!(
            matches!(result, Err(Error::NotRunning)),
            "{activation:?}: {result:?}"
        );
    }
}

#[tokio::test]
async fn the_owner_watch_reports_the_current_owner_and_every_change() {
    let bus = TestBus::builder().start_or_fail();
    let watcher = bus.connect().await.unwrap();
    let mut owners = watch_owner(&watcher).await.unwrap();
    let next = async |owners: &mut my_drive_ipc::OwnerStream| {
        tokio::time::timeout(TIMEOUT, owners.next())
            .await
            .expect("no owner change in time")
            .expect("the watch ended")
    };
    assert_eq!(next(&mut owners).await, None);

    let first = bus.connect().await.unwrap();
    let registration = serve(&first, DaemonInterface::new("1")).await.unwrap();
    assert_eq!(next(&mut owners).await.as_ref(), first.unique_name());

    registration.release().await.unwrap();
    assert_eq!(next(&mut owners).await, None);

    let second = bus.connect().await.unwrap();
    let registration = serve(&second, DaemonInterface::new("2")).await.unwrap();
    assert_eq!(next(&mut owners).await.as_ref(), second.unique_name());

    // A daemon that dies without releasing: the bus frees the name when its connection closes.
    drop(registration);
    drop(second);
    assert_eq!(next(&mut owners).await, None);
}

#[tokio::test]
async fn the_owner_watch_starts_with_a_daemon_that_already_runs_and_ends_with_the_bus() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = bus.connect().await.unwrap();
    let _registration = serve(&daemon, DaemonInterface::new("1")).await.unwrap();

    let watcher = bus.connect().await.unwrap();
    let mut owners = watch_owner(&watcher).await.unwrap();
    let first = tokio::time::timeout(TIMEOUT, owners.next()).await.unwrap();
    assert_eq!(first.flatten().as_ref(), daemon.unique_name());

    drop(bus);
    let end = tokio::time::timeout(TIMEOUT, async { while owners.next().await.is_some() {} }).await;
    assert!(end.is_ok(), "the watch did not end with the bus");
}
