//! The watcher as the engine uses it: its thread, its handles, real disks that go away.

#![allow(clippy::unwrap_used, reason = "a panic is how a test fails")]

use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use my_drive_watch::{
    Depth, Mode, Options, Report, RootLost, Scan, StartError, Stopped, Update, Updates, Watcher,
};

fn quick(path: &Path) -> Options {
    let mut options = Options::new(path.to_owned());
    options.timing.settle = Duration::from_millis(50);
    options.timing.longest = Duration::from_millis(500);
    options
}

fn start(path: &Path) -> (Watcher, Updates) {
    let (watcher, mut updates) = Watcher::start(quick(path), File::open(path).unwrap()).unwrap();
    assert!(matches!(
        updates.blocking_next(),
        Some(Update::Mode(Mode::Watching { .. }))
    ));
    assert!(matches!(
        updates.blocking_next(),
        Some(Update::Look(Report {
            scan: Scan::Everything,
            ..
        }))
    ));
    (watcher, updates)
}

fn next_places(updates: &mut Updates) -> Vec<(PathBuf, Depth)> {
    match updates.blocking_next() {
        Some(Update::Look(Report {
            scan: Scan::Places(places),
            ..
        })) => places
            .into_iter()
            .map(|place| (place.path, place.depth))
            .collect(),
        other => panic!("{other:?}"),
    }
}

#[test]
fn changes_arrive_and_everything_ends_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let (watcher, mut updates) = start(dir.path());
    fs::write(dir.path().join("a"), "x").unwrap();
    assert_eq!(next_places(&mut updates), [("a".into(), Depth::Entry)]);

    // Stopped with a report nobody took.
    fs::write(dir.path().join("b"), "x").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    watcher.stop();
    assert_eq!(next_places(&mut updates), [("b".into(), Depth::Entry)]);
    assert!(updates.blocking_next().is_none());

    // Either handle ends it.
    let (watcher, updates) = start(dir.path());
    drop(updates);
    watcher.stop();
    let (watcher, mut updates) = start(dir.path());
    drop(watcher);
    assert!(updates.blocking_next().is_none());
}

#[test]
fn reports_not_taken_are_merged() {
    let dir = tempfile::tempdir().unwrap();
    let (watcher, mut updates) = start(dir.path());
    for name in ["a", "b", "c", "d"] {
        fs::write(dir.path().join(name), "x").unwrap();
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(next_places(&mut updates).len(), 1);
    assert_eq!(next_places(&mut updates).len(), 3);
    watcher.stop();
}

#[test]
fn a_lost_folder_is_the_last_message() {
    let dir = tempfile::tempdir().unwrap();
    let sync = dir.path().join("sync");
    fs::create_dir(&sync).unwrap();
    let (watcher, mut updates) = start(&sync);
    fs::remove_dir(&sync).unwrap();
    assert!(matches!(
        updates.blocking_next(),
        Some(Update::Stopped(Stopped::Root(RootLost::Deleted)))
    ));
    assert!(updates.blocking_next().is_none());
    watcher.stop();
}

#[test]
fn another_folder_at_the_path_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let started = Watcher::start(quick(dir.path()), File::open(other.path()).unwrap());
    assert!(matches!(started, Err(StartError::Root(RootLost::Replaced))));
}

#[test]
fn a_mistake_inside_ends_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    let mut options = quick(dir.path());
    options.skip = std::sync::Arc::new(|name, _| {
        assert_ne!(name, "cursed");
        false
    });
    let (watcher, mut updates) = Watcher::start(options, File::open(dir.path()).unwrap()).unwrap();
    updates.blocking_next();
    fs::write(dir.path().join("cursed"), "x").unwrap();
    let mut last = None;
    while let Some(update) = updates.blocking_next() {
        last = Some(update);
    }
    assert!(matches!(last, Some(Update::Stopped(Stopped::Internal))));
    watcher.stop();
}

#[test]
fn stopping_never_hangs_whenever_it_comes() {
    let dir = tempfile::tempdir().unwrap();
    for n in 0..300 {
        let (watcher, mut updates) =
            Watcher::start(quick(dir.path()), File::open(dir.path()).unwrap()).unwrap();
        if n % 2 == 0 {
            updates.blocking_next();
        }
        std::thread::sleep(Duration::from_micros(n * 3));
        watcher.stop();
    }
}

fn mount(target: &Path) {
    let status = Command::new("mount")
        .args(["-t", "tmpfs", "none"])
        .arg(target)
        .status();
    assert!(status.unwrap().success());
}

fn unmount(target: &Path) {
    // Refused with "busy" if the watcher held anything open in it.
    assert!(
        Command::new("umount")
            .arg(target)
            .status()
            .unwrap()
            .success()
    );
}

/// Mounting needs a user namespace, which containers (the CI) refuse. Run it with
///
/// ```sh
/// unshare --user --map-root-user --mount \
///     cargo test -p my-drive-watch --test watch -- --ignored
/// ```
#[test]
#[ignore = "mounts: run it inside `unshare --user --map-root-user --mount`"]
fn mounts_come_and_go() {
    let dir = tempfile::tempdir().unwrap();
    let sync = dir.path().join("sync");
    fs::create_dir(&sync).unwrap();
    mount(&sync);
    let inner = sync.join("a/my disk");
    fs::create_dir_all(&inner).unwrap();
    let (watcher, mut updates) = start(&sync);

    let disk = [(PathBuf::from("a/my disk"), Depth::Tree)];
    mount(&inner);
    assert_eq!(next_places(&mut updates), disk);
    // Another mount is not followed, so this is nobody's news.
    fs::write(inner.join("file"), "x").unwrap();
    unmount(&inner);
    assert_eq!(next_places(&mut updates), disk);
    fs::write(inner.join("file"), "x").unwrap();
    assert_eq!(
        next_places(&mut updates),
        [("a/my disk/file".into(), Depth::Entry)]
    );

    // Also while a file is written to without a pause.
    let writing = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let writer = std::thread::spawn({
        let writing = writing.clone();
        let mut log = File::create(sync.join("log")).unwrap();
        move || {
            while writing.load(std::sync::atomic::Ordering::Relaxed) {
                log.write_all(b"line").unwrap();
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    });
    std::thread::sleep(Duration::from_millis(100));
    let mounting = std::time::Instant::now();
    mount(&inner);
    assert_eq!(next_places(&mut updates), disk);
    assert!(mounting.elapsed() < Duration::from_secs(1));
    unmount(&inner);
    assert_eq!(next_places(&mut updates), disk);
    writing.store(false, std::sync::atomic::Ordering::Relaxed);
    writer.join().unwrap();
    assert_eq!(next_places(&mut updates), [("log".into(), Depth::Entry)]);

    // Something mounted over the sync folder, then its own disk unmounted.
    mount(&sync);
    assert!(matches!(
        updates.blocking_next(),
        Some(Update::Stopped(Stopped::Root(RootLost::Replaced)))
    ));
    watcher.stop();
    unmount(&sync);
    let (watcher, mut updates) = start(&sync);
    unmount(&sync);
    assert!(matches!(
        updates.blocking_next(),
        Some(Update::Stopped(Stopped::Root(
            RootLost::Unmounted | RootLost::Replaced
        )))
    ));
    watcher.stop();
}
