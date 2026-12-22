//! A program that replaces a file again and again is killed at random moments. The file always
//! holds one whole version, and every version it ever held is still somewhere.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use common::*;

/// Set in this test program's environment when it runs itself as the writer that is killed.
const WRITER: &str = "MY_DRIVE_LOCAL_TEST_WRITER";
#[test]
fn a_killed_writer_leaves_one_whole_version_and_loses_none() {
    if let Some(dir) = std::env::var_os(WRITER) {
        write_forever(Path::new(&dir), |_| {});
    }
    let world = World::new();
    world.write("x", versioned(0));
    let mut last = 0;
    let shown = || {
        let text = std::fs::read_to_string(world.path("x")).unwrap();
        version(&text).expect("a whole version")
    };
    for round in 0..40_u64 {
        let mut writer = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_killed_writer_leaves_one_whole_version_and_loses_none",
            ])
            .env(WRITER, world.dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // However long it takes to start here, it is killed while it writes.
        let started = Instant::now();
        while shown() == last {
            assert!(started.elapsed() < Duration::from_secs(300), "no version");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::thread::sleep(Duration::from_micros(round * 7_919 % 60_000));
        assert!(writer.try_wait().unwrap().is_none(), "it must not end");
        writer.kill().unwrap();
        writer.wait().unwrap();

        let found = check_versions(world.dir.path(), world.root.path());
        assert!(found > last, "round {round}");
        last = found;
    }
    println!("{last} versions");
}
