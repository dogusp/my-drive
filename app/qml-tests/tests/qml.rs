//! The QML tests: every `tst_*.qml` in `qml/`, run by Qt Quick Test on the offscreen
//! platform, against the window's own QML module (its controls, pages, `Theme` and `Main`).
//!
//! The tests run on a private session bus (`my-drive-test-bus`): the process starts a bus, then
//! runs itself again on it, so `Main.qml`'s link to the daemon and `Appearance`'s portal reads
//! never reach the user's session. On that bus no daemon can be activated, which is what
//! `tst_main.qml` checks the window does about it, and a fake Settings portal answers.
//! `tst_accounts.qml` starts a fake daemon there by itself.
//!
//! The parent also listens on a local TCP port and counts every connection made to it. The QML
//! tests point images, a font, `XMLHttpRequest`s (one in a `WorkerScript`), remote components
//! and imports there; the window's network guard must refuse them before they connect, so the
//! run fails if a single connection arrives. And it makes the files the URL guard must refuse
//! or allow (see `my_drive_qml_tests::GUARD_FOLDER`), one of them next to its own program.

#![allow(
    clippy::print_stderr,
    reason = "a test runner reports why it could not run on standard error"
)]

use std::{
    io::ErrorKind,
    net::TcpListener,
    path::Path,
    process::{Command, ExitCode},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use my_drive_test_bus::TestBus;

/// Set in the child process that runs the tests on the private bus.
const CHILD: &str = "MY_DRIVE_QML_TESTS_ON_PRIVATE_BUS";

fn main() -> ExitCode {
    if std::env::var_os(CHILD).is_none() {
        return run_on_private_bus();
    }
    // Of the arguments `cargo test` passes on, only the names of Qt Quick Test's own tests mean
    // something to it: `cargo test -p my-drive-qml-tests -- Accounts::test_renaming` runs one.
    let arguments: Vec<String> = ["my-drive-qml-tests", "-platform", "offscreen"]
        .map(String::from)
        .into_iter()
        .chain(
            std::env::args()
                .skip(1)
                .filter(|name| name.contains("::test_")),
        )
        .collect();
    match my_drive_qml_tests::run(&arguments) {
        Ok(status) => ExitCode::from(u8::try_from(status).unwrap_or(u8::MAX)),
        Err(error) => {
            eprintln!("cannot run the QML tests: {}", my_drive_log::chain(&error));
            ExitCode::FAILURE
        }
    }
}

/// A local TCP listener that counts the connections made to it until it is finished.
struct Listener {
    url: String,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: thread::JoinHandle<TcpListener>,
}

impl Listener {
    fn start() -> std::io::Result<Self> {
        let socket = TcpListener::bind("127.0.0.1:0")?;
        socket.set_nonblocking(true)?;
        let url = format!("http://{}/", socket.local_addr()?);
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let connections = Arc::clone(&connections);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match socket.accept() {
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(20));
                        }
                        // A connection, or one that failed as it was accepted: either way
                        // something reached the port.
                        Ok(_) | Err(_) => {
                            connections.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
                socket
            })
        };
        Ok(Self {
            url,
            connections,
            stop,
            thread,
        })
    }

    /// Stops listening and returns how many connections were made, those still waiting to be
    /// accepted included.
    fn finish(self) -> usize {
        self.stop.store(true, Ordering::Relaxed);
        let mut connections = self.connections.load(Ordering::Relaxed);
        let Ok(socket) = self.thread.join() else {
            // The thread panicked: count it as a failure rather than as no connection.
            return connections.max(1);
        };
        connections = self.connections.load(Ordering::Relaxed);
        // Connections that arrived after the thread's last look are waiting in the backlog.
        loop {
            match socket.accept() {
                Ok(_) => connections += 1,
                Err(error) if error.kind() == ErrorKind::WouldBlock => return connections,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(_) => return connections + 1,
            }
        }
    }
}

/// A state home for the window (`XDG_STATE_HOME`) holding the `window.toml` that `tst_main.qml`
/// expects the real `WindowMemory` to read: 700×500, not maximised. The tests never read or
/// write the user's own.
fn state_home() -> std::io::Result<tempfile::TempDir> {
    let home = tempfile::Builder::new()
        .prefix("my-drive-qml-tests-state-")
        .tempdir()?;
    let folder = home.path().join("my-drive");
    std::fs::create_dir(&folder)?;
    std::fs::write(
        folder.join("window.toml"),
        "width = 700\nheight = 500\nmaximized = false\n",
    )?;
    Ok(home)
}

/// Makes the folder of [`my_drive_qml_tests::GUARD_FOLDER`].
fn guard_folders() -> std::io::Result<tempfile::TempDir> {
    use my_drive_qml_tests::{ALLOWED_COMPONENT, LOCAL_COMPONENT, LOCAL_IMAGE};
    let base = tempfile::Builder::new()
        .prefix("my-drive-qml-tests-guard-")
        .tempdir()?;
    let outside = base.path().join("outside");
    let inner = outside.join("inner");
    let allowed = base.path().join("allowed");
    let evil = base.path().join("allowed-evil");
    let writable = base.path().join("writable");
    let read_only = base.path().join("read-only");
    for folder in [&inner, &allowed, &evil, &writable, &read_only] {
        std::fs::create_dir_all(folder)?;
    }
    for (folder, (name, contents)) in [
        (&outside, LOCAL_IMAGE),
        (&outside, LOCAL_COMPONENT),
        (&inner, LOCAL_COMPONENT),
        (&allowed, ALLOWED_COMPONENT),
        (&evil, LOCAL_COMPONENT),
        (&writable, LOCAL_COMPONENT),
        (&read_only, LOCAL_COMPONENT),
    ] {
        std::fs::write(folder.join(name), contents)?;
    }
    std::os::unix::fs::symlink(&inner, allowed.join("link"))?;
    // Its file too, so only who owns them (not their write bits) says the user can change them.
    set_mode(&read_only.join(LOCAL_COMPONENT.0), 0o444)?;
    set_mode(&read_only, 0o555)?;
    Ok(base)
}

/// Sets the permissions of `path` to `mode`.
fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
}

/// A folder of the user's inside one they cannot change ([`my_drive_qml_tests::JUDGED_FOLDER`]),
/// holding a component ([`my_drive_qml_tests::USERS_FILE`]); removed when dropped.
struct InsideJudged {
    /// The folder the user cannot change.
    judged: std::path::PathBuf,
    /// The user's folder in it, with the component.
    folder: tempfile::TempDir,
}

impl InsideJudged {
    /// In the user's runtime folder (`XDG_RUNTIME_DIR`, in `/run/user`), or else in their home
    /// folder (in `/home`): whichever lies in a folder the user cannot change.
    fn make() -> std::io::Result<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let candidates = ["XDG_RUNTIME_DIR", "HOME"]
            .into_iter()
            .filter_map(std::env::var_os)
            .map(std::path::PathBuf::from);
        for candidate in candidates {
            let Ok(own) = candidate.canonicalize() else {
                continue;
            };
            let Some(judged) = own.parent() else {
                continue;
            };
            let folder = tempfile::Builder::new()
                .prefix("my-drive-qml-tests-")
                .tempdir_in(&own)?;
            let file = folder.path().join(my_drive_qml_tests::LOCAL_COMPONENT.0);
            std::fs::write(&file, my_drive_qml_tests::LOCAL_COMPONENT.1)?;
            let user = std::fs::metadata(&file)?.uid();
            if user == 0 {
                return Err(std::io::Error::other(
                    "the QML tests run as an ordinary user: as root, the guard does not judge \
                     who can change a folder, and the tests that check it would fail",
                ));
            }
            // As the guard judges it, more strictly: neither the user's nor writable by any
            // group or by everyone.
            let parent = std::fs::metadata(judged)?;
            if parent.uid() != user && parent.mode() & 0o022 == 0 {
                return Ok(Self {
                    judged: judged.to_path_buf(),
                    folder,
                });
            }
        }
        Err(std::io::Error::other(
            "neither the runtime folder nor the home folder lies in a folder the user cannot \
             change",
        ))
    }

    fn file(&self) -> std::path::PathBuf {
        self.folder
            .path()
            .join(my_drive_qml_tests::LOCAL_COMPONENT.0)
    }
}

/// A component next to the runner's own program, removed when dropped.
struct NextToProgram(std::path::PathBuf);

impl NextToProgram {
    fn write(program: &Path) -> std::io::Result<Self> {
        let folder = program
            .parent()
            .ok_or_else(|| std::io::Error::other("the program has no folder"))?;
        let path = folder.join(format!("NextToProgram{}.qml", std::process::id()));
        std::fs::write(&path, my_drive_qml_tests::LOCAL_COMPONENT.1)?;
        Ok(Self(path))
    }
}

impl Drop for NextToProgram {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// This program again, as the child that runs the tests on `bus`, with what they are told by
/// environment.
fn child(
    bus: &TestBus,
    program: &Path,
    state: &Path,
    listener: &str,
    guard: &Path,
    next_to_program: &Path,
    inside_judged: &InsideJudged,
) -> Command {
    let mut command = bus.command(program);
    command
        .args(std::env::args_os().skip(1))
        .env(CHILD, "1")
        .env("XDG_STATE_HOME", state)
        .env(my_drive_qml_tests::LISTENER, listener)
        .env(my_drive_qml_tests::GUARD_FOLDER, guard)
        .env(my_drive_qml_tests::ALLOWED_FOLDER, guard.join("allowed"))
        .env(my_drive_qml_tests::WRITABLE_FOLDER, guard.join("writable"))
        .env(
            my_drive_qml_tests::READ_ONLY_FOLDER,
            guard.join("read-only"),
        )
        .env(my_drive_qml_tests::NEXT_TO_PROGRAM, next_to_program)
        .env(my_drive_qml_tests::JUDGED_FOLDER, &inside_judged.judged)
        .env(my_drive_qml_tests::USERS_FILE, inside_judged.file())
        // The fake daemon is no systemd's: the window is told to take any owner on this bus.
        .env(my_drive_ipc::DEVELOPMENT_VARIABLE, "1")
        // Nothing here may open a browser on the user's desktop: without a portal on this bus
        // the window would try `xdg-open`, which is not on this path.
        .env("PATH", guard)
        .env_remove("DISPLAY")
        .env_remove("WAYLAND_DISPLAY")
        // The window's own choice of style or platform theme must not change what is tested.
        .env_remove("QT_QUICK_CONTROLS_STYLE")
        .env_remove("QT_QPA_PLATFORMTHEME");
    command
}

/// Starts a private session bus and runs this program again on it.
fn run_on_private_bus() -> ExitCode {
    // Never skipped: without `dbus-daemon` the QML tests fail, saying what to install.
    let bus = match TestBus::builder().start() {
        Ok(bus) => bus,
        Err(error) => {
            eprintln!(
                "cannot start the test bus: {}",
                my_drive_test_bus::report(&error)
            );
            return ExitCode::FAILURE;
        }
    };
    let listener = match Listener::start() {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("cannot listen on a local TCP port: {error}");
            return ExitCode::FAILURE;
        }
    };
    let guard = match guard_folders() {
        Ok(guard) => guard,
        Err(error) => {
            eprintln!("cannot make the folders for the URL guard's tests: {error}");
            return ExitCode::FAILURE;
        }
    };
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            eprintln!("cannot find the test program to run it on the private bus: {error}");
            return ExitCode::FAILURE;
        }
    };
    let inside_judged = match InsideJudged::make() {
        Ok(inside) => inside,
        Err(error) => {
            eprintln!("cannot make the user's folder for the URL guard's tests: {error}");
            return ExitCode::FAILURE;
        }
    };
    let next_to_program = match NextToProgram::write(&program) {
        Ok(next) => next,
        Err(error) => {
            eprintln!("cannot write a component next to the test program: {error}");
            return ExitCode::FAILURE;
        }
    };
    let state = match state_home() {
        Ok(state) => state,
        Err(error) => {
            eprintln!("cannot make the window's state folder for the tests: {error}");
            return ExitCode::FAILURE;
        }
    };
    let ran = child(
        &bus,
        &program,
        state.path(),
        &listener.url,
        guard.path(),
        &next_to_program.0,
        &inside_judged,
    )
    .status();
    // Writable again, so the folder and its file can be removed.
    if let Err(error) = set_mode(&guard.path().join("read-only"), 0o755) {
        eprintln!("cannot make the read-only folder writable again to remove it: {error}");
        return ExitCode::FAILURE;
    }
    let connections = listener.finish();
    if connections > 0 {
        eprintln!(
            "the QML tests made {connections} network connection(s); the window's network guard \
             must refuse every request"
        );
        return ExitCode::FAILURE;
    }
    match ran {
        Ok(status) if status.success() => ExitCode::SUCCESS,
        Ok(status) => {
            eprintln!("the QML tests failed ({status})");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("cannot run the QML tests: {error}");
            ExitCode::FAILURE
        }
    }
}
