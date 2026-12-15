//! The window's program itself, run offscreen with no bus: it sets its Wayland app id (the
//! desktop file's name, so the compositor matches the window with `io.github.dogusp.MyDrive.desktop`),
//! makes its cache folder private before Qt writes there, and turns Qt's disk caches off.
//!
//! One test in this file: it changes this process's environment, which must not race with
//! another test's thread.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

use std::{
    io::{BufRead as _, BufReader},
    os::unix::fs::PermissionsExt as _,
    process::{Command, Stdio},
    sync::mpsc,
    time::Duration,
};

/// How long the window may take to start.
const TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn the_window_sets_its_app_id_and_keeps_its_cache_private() {
    let home = tempfile::tempdir().unwrap();
    let cache = home.path().join("cache");
    let folder = cache.join(my_drive::cache::FOLDER);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut window = Command::new(env!("CARGO_BIN_EXE_my-drive"))
        .env("QT_QPA_PLATFORM", "offscreen")
        .env("XDG_CACHE_HOME", &cache)
        // Never the user's own remembered size.
        .env("XDG_STATE_HOME", home.path().join("state"))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", home.path().join("no-bus").display()),
        )
        .env("MY_DRIVE_LOG", "info")
        .env_remove("JOURNAL_STREAM")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = window.stderr.take().unwrap();
    let (lines, received) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    let started = loop {
        match received.recv_timeout(TIMEOUT) {
            Ok(line) if line.contains("window started") => break line,
            Ok(line) => seen.push(line),
            Err(_) => {
                let _ = window.kill();
                panic!("the window did not start in time: {seen:#?}");
            }
        }
    };
    let _ = window.kill();
    let _ = window.wait();

    assert!(
        started.contains(r#"app_id="io.github.dogusp.MyDrive""#),
        "{started}"
    );
    assert_eq!(my_drive::APP_ID, "io.github.dogusp.MyDrive");
    let mode = std::fs::metadata(&folder).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o700, "{seen:#?}");
    assert!(
        !seen.iter().any(|line| line.contains("cache folder")),
        "{seen:#?}"
    );

    // What `main` calls first: Qt's caches that are read back are off for the process.
    my_drive::disk_caches::disable();
    for variable in my_drive::disk_caches::VARIABLES {
        assert_eq!(std::env::var(variable).as_deref(), Ok("1"), "{variable}");
    }
}
