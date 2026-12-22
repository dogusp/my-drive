//! Runs the window's QML tests with Qt Quick Test (`quick_test_main_with_setup`), for
//! `tests/qml.rs`.
//!
//! The tests themselves are the `tst_*.qml` files in `qml/`; they import the window's own QML
//! module, `io.github.dogusp.MyDrive`, which the `my-drive` library registers, and this crate's
//! `io.github.dogusp.MyDrive.Testing` (`TestSupport`). Each engine gets the window's network
//! guard (`setup.h`), as the window's own does. A fake Settings portal is served on the session
//! bus (the runner's private one) before Qt starts, so `Appearance` and `Theme` follow it.

use std::sync::{Mutex, OnceLock, PoisonError};

use tokio::runtime::Runtime;

#[path = "../../tests/support/fake_accounts.rs"]
#[allow(
    dead_code,
    unreachable_pub,
    reason = "shared with the window's integration tests, which use more of it, and `pub` there"
)]
mod fake_accounts;
#[path = "../../tests/support/fake_portal.rs"]
#[allow(
    dead_code,
    unreachable_pub,
    reason = "shared with the window's integration tests, which use more of it, and `pub` there"
)]
mod fake_portal;
mod test_support;

use fake_portal::FakePortal;

/// The folder holding the `tst_*.qml` files.
pub const TESTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/qml");

/// The environment variable holding the URL of the runner's TCP listener, which counts every
/// connection made to it: the QML tests point network requests there, and the runner fails
/// when any connection arrives.
pub const LISTENER: &str = "MY_DRIVE_QML_TESTS_LISTENER";

/// The environment variable holding the folder the runner makes for the URL guard's tests
/// (see `tests/qml.rs`, `guard_folders`):
///
/// - `outside/`: outside every folder the engine may load from, with [`LOCAL_IMAGE`],
///   [`LOCAL_COMPONENT`] and `inner/` holding [`LOCAL_COMPONENT`] again;
/// - `allowed/`: added to each engine's import path ([`ALLOWED_FOLDER`]), with
///   [`ALLOWED_COMPONENT`] and `link`, a symbolic link to `outside/inner`;
/// - `allowed-evil/`: a folder whose name starts like the allowed one, with
///   [`LOCAL_COMPONENT`];
/// - `writable/`: on each engine's import path ([`WRITABLE_FOLDER`]) like any other entry, with
///   [`LOCAL_COMPONENT`]; the user can write to it, so the guard must refuse it;
/// - `read-only/`: the same, but with its write bits off (0555, its file 0444) while the tests
///   run: still the user's, who can turn them on again, so the guard must refuse it too.
pub const GUARD_FOLDER: &str = "MY_DRIVE_QML_TESTS_GUARD_FOLDER";

/// The environment variable holding the folder each test engine's guard allows besides the
/// tests' own, although the user can write to it: `allowed/` in [`GUARD_FOLDER`]. Read by
/// `setup.h`.
pub const ALLOWED_FOLDER: &str = "MY_DRIVE_QML_TESTS_ALLOWED_FOLDER";

/// The environment variable holding the folder each test engine puts on its import path as an
/// ordinary entry: `writable/` in [`GUARD_FOLDER`]. Read by `setup.h`.
pub const WRITABLE_FOLDER: &str = "MY_DRIVE_QML_TESTS_WRITABLE_FOLDER";

/// The environment variable holding `read-only/` in [`GUARD_FOLDER`], which each test engine
/// puts on its import path as an ordinary entry. Read by `setup.h`.
pub const READ_ONLY_FOLDER: &str = "MY_DRIVE_QML_TESTS_READ_ONLY_FOLDER";

/// The environment variable holding the path of a component the runner puts next to its own
/// program: the program's folder must not be loadable.
pub const NEXT_TO_PROGRAM: &str = "MY_DRIVE_QML_TESTS_NEXT_TO_PROGRAM";

/// The environment variable holding a folder the user cannot change (root's), which each test
/// engine puts on its import path as an ordinary entry: the parent of the user's runtime or home
/// folder. Read by `setup.h`.
pub const JUDGED_FOLDER: &str = "MY_DRIVE_QML_TESTS_JUDGED_FOLDER";

/// The environment variable holding the path of a component of the user's, in a folder of the
/// user's inside [`JUDGED_FOLDER`]: the guard must refuse it although its import folder is
/// allowed.
pub const USERS_FILE: &str = "MY_DRIVE_QML_TESTS_USERS_FILE";

/// An image the guard must refuse: one black pixel, as a plain-text PBM, a format Qt reads
/// without a plug-in.
pub const LOCAL_IMAGE: (&str, &str) = ("pixel.pbm", "P1\n1 1\n1\n");

/// A component the guard must refuse.
pub const LOCAL_COMPONENT: (&str, &str) = ("Local.qml", "import QtQml\nQtObject {}\n");

/// A component in an allowed folder, which loads.
pub const ALLOWED_COMPONENT: (&str, &str) = ("Allowed.qml", "import QtQml\nQtObject {}\n");

/// The fake portal and the runtime it is served on.
static PORTAL: OnceLock<(Runtime, FakePortal)> = OnceLock::new();

/// The portal's appearance namespace.
const APPEARANCE: &str = "org.freedesktop.appearance";

/// Why the QML tests could not run.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The runtime for the fake portal could not be started.
    #[error("cannot start a runtime for the fake portal")]
    Runtime(#[source] std::io::Error),
    /// The fake portal could not be served on the session bus.
    #[error("cannot serve the fake Settings portal on the session bus")]
    Portal(#[source] zbus::Error),
}

/// Runs every QML test in [`TESTS_DIR`] and returns Qt Quick Test's exit status, 0 when every
/// test passed. `arguments` is the command line Qt sees, the program's name first: Qt Quick
/// Test's own options (`-platform offscreen`, `-functions`, a test name) go there.
///
/// Serves the fake portal first, answering dark (`color-scheme` 1), no high contrast.
///
/// Must be called on the process's main thread, once: Qt Quick Test creates the
/// `QGuiApplication`.
///
/// # Errors
///
/// When the fake portal cannot be served.
pub fn run(arguments: &[String]) -> Result<i32, Error> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .map_err(Error::Runtime)?;
    let portal = runtime.block_on(async {
        let connection = zbus::Connection::session().await?;
        let portal = FakePortal::serve(connection).await?;
        portal.set(APPEARANCE, "color-scheme", 1);
        portal.set(APPEARANCE, "contrast", 0);
        Ok::<_, zbus::Error>(portal)
    });
    let portal = portal.map_err(Error::Portal)?;
    let _ = PORTAL.set((runtime, portal));

    cxx_qt::init_crate!(my_drive);
    cxx_qt::init_crate!(my_drive_qml_tests);
    Ok(ffi::run_quick_tests(
        arguments,
        my_drive::QML_MODULE,
        TESTS_DIR,
    ))
}

/// Changes a setting of the fake portal, in the background.
fn change_setting(namespace: String, key: String, value: u32) {
    if let Some((runtime, portal)) = PORTAL.get() {
        let portal = portal.clone();
        runtime.spawn(async move {
            let _ = portal.change(&namespace, &key, value).await;
        });
    }
}

/// The fake daemon, while the QML tests let one run.
static DAEMON: Mutex<Option<fake_accounts::Served>> = Mutex::new(None);

/// Starts the fake daemon (`fake_accounts`) on the session bus, or stops it; what went wrong,
/// empty when nothing did.
fn run_daemon(on: bool) -> String {
    let mut daemon = DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    *daemon = None;
    if !on {
        return String::new();
    }
    let Some((runtime, _)) = PORTAL.get() else {
        return "the runner has no runtime".to_owned();
    };
    let served = runtime.block_on(async {
        let connection = zbus::Connection::session()
            .await
            .map_err(|error| error.to_string())?;
        let program = std::env::current_exe().map_err(|error| error.to_string())?;
        fake_accounts::serve(connection, env!("CARGO_PKG_VERSION"), [program])
            .await
            .map_err(|error| error.to_string())
    });
    match served {
        Ok(served) => {
            *daemon = Some(served);
            String::new()
        }
        Err(error) => error,
    }
}

/// Asks the fake daemon something; `without` when none runs.
fn with_daemon<T>(without: T, ask: impl FnOnce(&fake_accounts::FakeAccounts) -> T) -> T {
    let daemon = DAEMON.lock().unwrap_or_else(PoisonError::into_inner);
    daemon
        .as_ref()
        .map_or(without, |served| ask(&served.backend))
}

#[cxx::bridge]
#[allow(
    unsafe_code,
    unreachable_pub,
    reason = "the `cxx::bridge` declares the C++ function and makes it `pub`; no hand-written \
              unsafe code"
)]
mod ffi {
    unsafe extern "C++" {
        include!("my-drive-qml-tests/quick_test.h");

        /// See `quick_test.h`.
        fn run_quick_tests(arguments: &[String], name: &str, source_dir: &str) -> i32;
    }
}
