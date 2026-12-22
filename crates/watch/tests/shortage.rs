//! Running out of descriptors is a delay, not an end. In a test program of its own: it lowers
//! this process's limit.

#![allow(clippy::unwrap_used, reason = "a panic is how a test fails")]

use std::{
    fs::{self, File},
    time::Duration,
};

use my_drive_watch::{Options, Scan, Update, Watcher};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

#[test]
fn no_descriptor_left_only_delays_a_report() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = Options::new(dir.path().into());
    options.timing.settle = Duration::from_millis(50);
    let folder = File::open(dir.path()).unwrap();
    let (watcher, mut updates) = Watcher::start(options, &folder).unwrap();
    while !matches!(updates.blocking_next(), Some(Update::Look(report)) if report.scan == Scan::Everything)
    {
    }

    let maximum = getrlimit(Resource::Nofile).maximum;
    let lowered = Rlimit {
        current: Some(256),
        maximum,
    };
    setrlimit(Resource::Nofile, lowered).unwrap();
    let mut taken = Vec::new();
    while let Ok(file) = folder.try_clone() {
        taken.push(file);
    }
    fs::create_dir_all(dir.path().join("a/b")).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    drop(taken);

    let Some(Update::Look(report)) = updates.blocking_next() else {
        panic!("the watcher ended");
    };
    assert!(
        matches!(&report.scan, Scan::Places(places) if places[0].path.as_os_str() == "a"),
        "{report:?}"
    );
    watcher.stop();
}
