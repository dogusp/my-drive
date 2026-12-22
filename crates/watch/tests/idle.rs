//! An idle watcher sleeps, and a stopped one leaves nothing behind. In a test program of its
//! own: it looks at the whole process.

#![allow(clippy::unwrap_used, reason = "a panic is how a test fails")]

use std::{
    fs::{self, File},
    path::PathBuf,
    time::Duration,
};

use my_drive_watch::{Options, Scan, Update, Watcher};

/// The watcher's threads.
fn threads() -> Vec<PathBuf> {
    fs::read_dir("/proc/self/task")
        .unwrap()
        .map(|task| task.unwrap().path())
        .filter(|task| {
            fs::read_to_string(task.join("comm")).is_ok_and(|name| name.trim() == "watch")
        })
        .collect()
}

/// How often a thread went to sleep, so how often it had woken.
fn sleeps(thread: &std::path::Path) -> u64 {
    let status = fs::read_to_string(thread.join("status")).unwrap();
    let count = status
        .lines()
        .find_map(|line| line.strip_prefix("voluntary_ctxt_switches:"));
    count.unwrap().trim().parse().unwrap()
}

fn descriptors() -> usize {
    fs::read_dir("/proc/self/fd").unwrap().count()
}

#[test]
fn an_idle_watcher_sleeps_and_a_stopped_one_is_gone() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("a/b")).unwrap();
    let before = descriptors();
    let folder = File::open(dir.path()).unwrap();
    let (watcher, mut updates) = Watcher::start(Options::new(dir.path().into()), folder).unwrap();
    while !matches!(updates.blocking_next(), Some(Update::Look(report)) if report.scan == Scan::Everything)
    {
    }
    std::thread::sleep(Duration::from_millis(200));

    let [thread] = &threads()[..] else {
        panic!("one thread for one folder");
    };
    let slept = sleeps(thread);
    std::thread::sleep(Duration::from_secs(3));
    let woken = sleeps(thread) - slept;
    // None by itself; a disk mounted somewhere meanwhile (a container starting) is one.
    assert!(woken <= 3, "{woken} wake-ups in 3 seconds");

    watcher.stop();
    drop(updates);
    assert_eq!(threads(), Vec::<PathBuf>::new());
    assert_eq!(descriptors(), before);
}
