//! Opening a database: where it lives and with which permissions, and what happens to a file
//! that cannot be read (set aside, never deleted, never silently replaced), to one of a newer
//! version, another program or another account (left exactly as it is), and to the leftovers
//! of a crash.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    fs,
    io::{Seek as _, SeekFrom, Write as _},
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use common::*;
use my_drive_state::{
    AccountKey, DatabaseId, Error, MAX_SET_ASIDE, OpenEvent, Origin, Store,
    fuzzing::{Crashed, Stop, check_tree, never_stopped, stop_after},
};

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
}

fn database(dir: &Path) -> PathBuf {
    dir.join(format!("{ACCOUNT}.sqlite3"))
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

/// A database with a small tree, closed (its log checkpointed into the file).
fn filled(dir: &Path) {
    let (mut store, drive) = store_in(dir);
    let mut items = vec![root()];
    for index in 0..300 {
        items.push(file(
            &format!("f{index}"),
            "root",
            &format!("file number {index} with a longish name.txt"),
            index,
        ));
    }
    apply(&mut store, drive, &last(items, "d1"));
    store.close().unwrap();
}

/// Opens `dir`'s database expecting it to have been set aside; returns where it went.
fn expect_replaced(dir: &Path) -> PathBuf {
    let opened = Store::open(dir, &account(), None).unwrap();
    let OpenEvent::Replaced { set_aside, reason } = opened.event else {
        panic!("{:?}", opened.event);
    };
    assert_ne!(reason, "");
    let Origin::ReplacedUnreadable { set_aside_as } = &opened.store.info().origin else {
        panic!("{:?}", opened.store.info().origin);
    };
    assert_eq!(
        set_aside.file_name().unwrap().to_str().unwrap(),
        set_aside_as
    );
    // The new database knows nothing yet: no drive, so no tree to compare with anything.
    assert_eq!(opened.store.drive(&drive_id()).unwrap(), None);
    set_aside
}

#[test]
fn a_new_database_is_private_and_found_again() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("state/my-drive/state");
    let opened = Store::open(&folder, &account(), None).unwrap();
    assert_eq!(opened.event, OpenEvent::Created);
    let info = opened.store.info().clone();
    assert_eq!(info.origin, Origin::New);
    assert_eq!(info.account, account());
    assert_eq!(opened.store.path(), database(&folder));
    assert_eq!(mode(&folder), 0o700);
    assert_eq!(mode(&database(&folder)), 0o600);
    // SQLite's files beside it take the database's permissions.
    for sidecar in ["-wal", "-shm"] {
        let path = PathBuf::from(format!("{}{sidecar}", database(&folder).display()));
        assert_eq!(mode(&path), 0o600, "{sidecar}");
    }
    opened.store.close().unwrap();
    let again = Store::open(&folder, &account(), None).unwrap();
    assert_eq!(again.event, OpenEvent::Opened);
    assert_eq!(again.store.info(), &info);
    // The database and its lock, and nothing else left in the folder once closed.
    again.store.close().unwrap();
    assert_eq!(
        names(&folder),
        [format!("{ACCOUNT}.lock"), format!("{ACCOUNT}.sqlite3")]
    );
}

#[test]
fn what_was_written_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    let (store, drive) = store_in(dir.path());
    let tree = store.tree(drive);
    assert_eq!(summary(&tree).files, 300);
    assert_eq!(
        position(&store, drive),
        my_drive_state::Position::Changes(link("d1"))
    );
    check_tree(&tree);
    store.check_integrity().unwrap();
}

#[test]
fn a_reader_sees_what_is_committed_while_the_writer_works() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    apply(
        &mut store,
        drive,
        &last(vec![root(), file("a", "root", "a", 1)], "d1"),
    );
    let reader = store.reader().unwrap();
    let reader_drive = reader.drive(&drive_id()).unwrap().unwrap();
    assert_eq!(summary(&reader.tree(reader_drive)).files, 1);
    apply(
        &mut store,
        drive,
        &last(vec![file("b", "root", "b", 1)], "d2"),
    );
    assert_eq!(summary(&reader.tree(reader_drive)).files, 2);
    // A reader cannot write.
    let thread = std::thread::spawn(move || {
        let status = reader.tree(reader_drive).status().unwrap();
        assert_eq!(status.revision, 2);
    });
    thread.join().unwrap();
}

#[test]
fn a_garbled_file_is_set_aside_and_kept() {
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    let path = database(dir.path());
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.write_all(b"this is no database at all, the header is gone")
        .unwrap();
    drop(file);
    let before = fs::read(&path).unwrap();
    let aside = expect_replaced(dir.path());
    // Kept byte for byte, beside the new database, private.
    assert_eq!(fs::read(&aside).unwrap(), before);
    assert_eq!(mode(&aside), 0o600);
    assert!(path.exists());
}

#[test]
fn a_damaged_page_is_found_by_the_integrity_check() {
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    let path = database(dir.path());
    let length = fs::metadata(&path).unwrap().len();
    assert!(length > 4 * 4096, "{length}");
    let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
    // Garbage across the second-to-last page, which holds rows of the tree.
    file.seek(SeekFrom::Start(length - 2 * 4096 + 100)).unwrap();
    file.write_all(&[0xA5; 3000]).unwrap();
    drop(file);
    expect_replaced(dir.path());
}

#[test]
fn an_empty_or_truncated_file_is_never_taken_as_a_new_database() {
    for keep in [0_u64, 100, 4096 * 2] {
        let dir = tempfile::tempdir().unwrap();
        filled(dir.path());
        let path = database(dir.path());
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(keep)
            .unwrap();
        let aside = expect_replaced(dir.path());
        assert_eq!(fs::metadata(&aside).unwrap().len(), keep, "{keep}");
    }
}

#[test]
fn a_set_aside_file_is_never_overwritten_by_another() {
    let dir = tempfile::tempdir().unwrap();
    let mut asides = Vec::new();
    for round in 0..3_u8 {
        fs::write(database(dir.path()), [b'x', round]).unwrap();
        asides.push(expect_replaced(dir.path()));
        fs::remove_file(database(dir.path())).unwrap();
    }
    // Within one second the names get a number; each keeps its own content.
    for (round, aside) in asides.iter().enumerate() {
        assert_eq!(
            fs::read(aside).unwrap(),
            [b'x', u8::try_from(round).unwrap()]
        );
    }
}

#[test]
fn a_log_without_its_database_is_kept_aside_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let wal = PathBuf::from(format!("{}-wal", database(dir.path()).display()));
    fs::write(&wal, b"the log of a database that is gone").unwrap();
    let opened = Store::open(dir.path(), &account(), None).unwrap();
    assert_eq!(opened.event, OpenEvent::Created);
    opened.store.close().unwrap();
    let kept: Vec<String> = names(dir.path())
        .into_iter()
        .filter(|name| name.contains(".orphaned-"))
        .collect();
    assert_eq!(kept.len(), 1, "{:?}", names(dir.path()));
    assert!(kept[0].ends_with("-wal"));
    assert_eq!(
        fs::read(dir.path().join(&kept[0])).unwrap(),
        b"the log of a database that is gone"
    );
}

#[test]
fn a_half_built_database_from_a_crash_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let building = dir.path().join(format!("{ACCOUNT}.sqlite3.new"));
    let journal = dir.path().join(format!("{ACCOUNT}.sqlite3.new-journal"));
    fs::write(&building, b"half").unwrap();
    fs::write(&journal, b"half").unwrap();
    let opened = Store::open(dir.path(), &account(), None).unwrap();
    assert_eq!(opened.event, OpenEvent::Created);
    assert!(!building.exists() && !journal.exists());
}

/// A newer schema, another program's database, another account's: left exactly as they are.
#[test]
fn files_that_are_not_ours_to_change_are_left_alone() {
    // Newer.
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    let path = database(dir.path());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 99).unwrap();
        conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
    }
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        Store::open(dir.path(), &account(), None),
        Err(Error::Newer {
            found: 99,
            supported: 1,
            ..
        })
    ));
    assert_eq!(fs::read(&path).unwrap(), before);

    // Another program's SQLite file under our name.
    let dir = tempfile::tempdir().unwrap();
    let path = database(dir.path());
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA application_id = 42; CREATE TABLE theirs (x);")
            .unwrap();
    }
    let before = fs::read(&path).unwrap();
    assert!(matches!(
        Store::open(dir.path(), &account(), None),
        Err(Error::Foreign { .. })
    ));
    assert_eq!(fs::read(&path).unwrap(), before);

    // Another account's database renamed to this account's name.
    let dir = tempfile::tempdir().unwrap();
    let other = AccountKey::new(OTHER_ACCOUNT).unwrap();
    Store::open(dir.path(), &other, None)
        .unwrap()
        .store
        .close()
        .unwrap();
    let theirs = dir.path().join(format!("{OTHER_ACCOUNT}.sqlite3"));
    fs::rename(&theirs, database(dir.path())).unwrap();
    let before = fs::read(database(dir.path())).unwrap();
    assert!(matches!(
        Store::open(dir.path(), &account(), None),
        Err(Error::OtherAccount { .. })
    ));
    assert_eq!(fs::read(database(dir.path())).unwrap(), before);
}

#[test]
fn links_and_other_users_files_are_refused_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("elsewhere.sqlite3");
    fs::write(&target, b"not followed").unwrap();
    let folder = dir.path().join("state");
    fs::create_dir(&folder).unwrap();
    std::os::unix::fs::symlink(&target, database(&folder)).unwrap();
    assert!(matches!(
        Store::open(&folder, &account(), None),
        Err(Error::NotOurs { .. })
    ));
    assert_eq!(fs::read(&target).unwrap(), b"not followed");
    assert!(
        fs::symlink_metadata(database(&folder))
            .unwrap()
            .is_symlink()
    );

    // The folder itself as a link.
    let linked = dir.path().join("linked");
    std::os::unix::fs::symlink(dir.path().join("real"), &linked).unwrap();
    fs::create_dir(dir.path().join("real")).unwrap();
    assert!(matches!(
        Store::open(&linked, &account(), None),
        Err(Error::NotOurs { .. })
    ));
    assert!(
        fs::read_dir(dir.path().join("real"))
            .unwrap()
            .next()
            .is_none()
    );

    // A folder where the file should be.
    let folder = dir.path().join("with-a-folder");
    fs::create_dir_all(database(&folder)).unwrap();
    assert!(matches!(
        Store::open(&folder, &account(), None),
        Err(Error::NotOurs { .. })
    ));
}

#[test]
fn a_database_others_could_read_is_made_private_again() {
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(database(dir.path()), fs::Permissions::from_mode(0o644)).unwrap();
    let opened = Store::open(dir.path(), &account(), None).unwrap();
    assert_eq!(opened.event, OpenEvent::Opened);
    assert_eq!(mode(dir.path()), 0o700);
    assert_eq!(mode(&database(dir.path())), 0o600);
}

/// A passing fault (here another process holding the database's write lock past the busy
/// timeout) is an error that leaves everything as it was: nothing set aside or replaced.
#[test]
fn a_locked_database_is_an_error_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    let before = fs::read(database(dir.path())).unwrap();
    let holder = rusqlite::Connection::open(database(dir.path())).unwrap();
    holder.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let result = Store::open(dir.path(), &account(), None);
    assert!(
        matches!(result, Err(Error::Unavailable { .. })),
        "{result:?}"
    );
    holder.execute_batch("ROLLBACK").unwrap();
    drop(holder);
    assert_eq!(fs::read(database(dir.path())).unwrap(), before);
    assert!(
        !names(dir.path())
            .iter()
            .any(|name| name.contains("unreadable"))
    );
    assert_eq!(
        Store::open(dir.path(), &account(), None).unwrap().event,
        OpenEvent::Opened
    );
}

/// How a piece of work ended that was to be stopped at one of its steps.
#[derive(Debug)]
enum Ended<T> {
    /// It has fewer steps than that.
    Whole,
    /// As a crash leaves it.
    Crashed,
    /// It went on from a full disk to return this.
    Returned(T),
}

/// Runs `work` stopped at its `after`th step.
fn stopped<T>(after: u32, how: Stop, work: impl FnOnce() -> T) -> Ended<T> {
    stop_after(after, how);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    if never_stopped() {
        assert!(result.is_ok());
        return Ended::Whole;
    }
    match result {
        Ok(value) => Ended::Returned(value),
        Err(payload) => {
            // Anything else is a failed assertion.
            assert!(payload.downcast_ref::<Crashed>().is_some());
            Ended::Crashed
        }
    }
}

/// An unreadable database with a log beside it, as `case` 0; without, as `case` 1.
fn unreadable(dir: &Path, with_log: bool) {
    fs::create_dir_all(dir).unwrap();
    fs::write(database(dir), b"no database, but once the user's choices").unwrap();
    if with_log {
        let wal = format!("{}-wal", database(dir).display());
        fs::write(wal, b"its log").unwrap();
    }
}

/// The copies set aside, without the files beside them.
fn copies(dir: &Path) -> Vec<String> {
    names(dir)
        .into_iter()
        .filter(|name| name.contains(".unreadable-"))
        .filter(|name| !name.ends_with("-wal") && !name.ends_with("-shm"))
        .collect()
}

/// Whatever moment a crash or a full disk stops the replacement of an unreadable database at,
/// the loss is never silent: the old file is there, whole, and an open says it was replaced.
#[test]
fn a_replacement_stopped_anywhere_is_still_reported() {
    for with_log in [false, true] {
        for how in [Stop::Crash, Stop::DiskFull] {
            let mut steps = 0;
            loop {
                let dir = tempfile::tempdir().unwrap();
                unreadable(dir.path(), with_log);
                match stopped(steps, how, || Store::open(dir.path(), &account(), None)) {
                    Ended::Whole => break,
                    Ended::Crashed => {}
                    // Not one step fails without the caller learning of it.
                    Ended::Returned(result) => assert!(
                        matches!(result, Err(Error::Io { .. })),
                        "{steps}: {result:?}"
                    ),
                }
                let context = format!("{how:?} at {steps}: {:?}", names(dir.path()));
                // Opened again: the replacement is reported now, or the new database, already in
                // place, says so for as long as it lives.
                let opened = Store::open(dir.path(), &account(), None).unwrap();
                let Origin::ReplacedUnreadable { set_aside_as } = &opened.store.info().origin
                else {
                    panic!("{context}");
                };
                assert!(
                    matches!(opened.event, OpenEvent::Replaced { .. } | OpenEvent::Opened),
                    "{context}"
                );
                assert_eq!(copies(dir.path()), [set_aside_as.as_str()], "{context}");
                let kept = |suffix: &str| {
                    fs::read(dir.path().join(format!("{set_aside_as}{suffix}"))).unwrap()
                };
                assert_eq!(kept(""), b"no database, but once the user's choices");
                if with_log {
                    assert_eq!(kept("-wal"), b"its log", "{context}");
                }
                assert!(!names(dir.path()).iter().any(|name| name.contains(".new")));
                steps += 1;
            }
            assert!(steps >= 8, "only {steps} steps");
        }
    }
}

/// A caller that knew the database learns of every loss from the event alone, also when a crash
/// came after the new database was in place and before anyone was told.
#[test]
fn a_caller_that_knew_the_database_always_learns_it_is_another() {
    let known = DatabaseId::new(&"ab".repeat(16)).unwrap();
    let mut steps = 0;
    loop {
        let dir = tempfile::tempdir().unwrap();
        unreadable(dir.path(), true);
        let open = || Store::open(dir.path(), &account(), Some(&known));
        if matches!(stopped(steps, Stop::Crash, open), Ended::Whole) {
            break;
        }
        let event = Store::open(dir.path(), &account(), Some(&known))
            .unwrap()
            .event;
        assert!(
            matches!(event, OpenEvent::Replaced { .. } | OpenEvent::Exchanged),
            "{steps}: {event:?}"
        );
        steps += 1;
    }

    // Gone without a trace.
    let dir = tempfile::tempdir().unwrap();
    let opened = Store::open(dir.path(), &account(), Some(&known)).unwrap();
    assert_eq!(opened.event, OpenEvent::Lost);
    let info = opened.store.info().clone();
    assert_eq!(info.origin, Origin::Lost);
    opened.store.close().unwrap();
    let again = Store::open(dir.path(), &account(), Some(&info.database_id)).unwrap();
    assert_eq!(
        (again.event, &again.store.info().origin),
        (OpenEvent::Opened, &Origin::Lost)
    );
}

/// The first database of an account, stopped anywhere: nothing was lost, and nothing says so.
#[test]
fn a_creation_stopped_anywhere_is_done_again() {
    for how in [Stop::Crash, Stop::DiskFull] {
        let mut steps = 0;
        loop {
            let dir = tempfile::tempdir().unwrap();
            let ended = stopped(steps, how, || Store::open(dir.path(), &account(), None));
            if matches!(ended, Ended::Whole) {
                break;
            }
            let opened = Store::open(dir.path(), &account(), None).unwrap();
            assert_eq!(
                opened.store.info().origin,
                Origin::New,
                "{how:?} at {steps}"
            );
            steps += 1;
        }
        assert!(steps >= 5, "only {steps} steps");
    }
}

#[test]
fn only_the_newest_copies_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    // Older ones, one with a log, and a file that only looks like a copy.
    for time in 1..=MAX_SET_ASIDE {
        fs::write(
            dir.path()
                .join(format!("{ACCOUNT}.sqlite3.unreadable-{time}")),
            b"old",
        )
        .unwrap();
    }
    let log = dir
        .path()
        .join(format!("{ACCOUNT}.sqlite3.unreadable-1-wal"));
    fs::write(&log, b"old").unwrap();
    let mine = dir
        .path()
        .join(format!("{ACCOUNT}.sqlite3.unreadable-by-me"));
    fs::write(&mine, b"the user's").unwrap();
    unreadable(dir.path(), false);
    let newest = expect_replaced(dir.path());
    let left = copies(dir.path());
    assert_eq!(left.len(), MAX_SET_ASIDE + 1, "{left:?}");
    assert!(newest.exists() && mine.exists() && !log.exists());
    assert!(!left.contains(&format!("{ACCOUNT}.sqlite3.unreadable-1")));
}

#[test]
fn one_store_at_a_time_works_on_an_account() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = store_in(dir.path());
    assert!(matches!(
        Store::open(dir.path(), &account(), None),
        Err(Error::InUse { .. })
    ));
    assert!(matches!(
        Store::delete(dir.path(), &account()),
        Err(Error::InUse { .. })
    ));
    // Another account's is its own.
    let other = AccountKey::new(OTHER_ACCOUNT).unwrap();
    Store::open(dir.path(), &other, None).unwrap();
    drop(store);
    assert_eq!(
        Store::open(dir.path(), &account(), None).unwrap().event,
        OpenEvent::Opened
    );
}

/// Removing an account leaves nothing of it, whatever was there, and nothing of another's is
/// touched; stopped anywhere, it can be done again.
#[test]
fn deleting_an_account_removes_every_file_of_it() {
    let other = AccountKey::new(OTHER_ACCOUNT).unwrap();
    for how in [Stop::Crash, Stop::DiskFull] {
        let mut steps = 0;
        loop {
            let dir = tempfile::tempdir().unwrap();
            Store::open(dir.path(), &other, None).unwrap();
            let theirs = names(dir.path());
            unreadable(dir.path(), true);
            Store::open(dir.path(), &account(), None).unwrap();
            for left in ["-wal", ".new", ".new-journal", ".orphaned-5-shm"] {
                let path = format!("{}{left}", database(dir.path()).display());
                fs::write(path, b"left behind").unwrap();
            }
            let ended = stopped(steps, how, || Store::delete(dir.path(), &account()));
            let whole = matches!(ended, Ended::Whole);
            assert!(!matches!(ended, Ended::Returned(Ok(()))));
            if !whole {
                Store::delete(dir.path(), &account()).unwrap();
            }
            assert_eq!(names(dir.path()), theirs, "{how:?} at {steps}");
            if whole {
                break;
            }
            steps += 1;
        }
        assert!(steps >= 6, "only {steps} steps");
    }
    // What is not there is deleted already.
    let dir = tempfile::tempdir().unwrap();
    Store::delete(dir.path(), &account()).unwrap();
    assert_eq!(names(dir.path()), Vec::<String>::new());
}

/// `~/.local/state` may be a link to another disk; the state folder and the database may not.
#[test]
fn the_state_folders_parent_may_be_a_link() {
    let dir = tempfile::tempdir().unwrap();
    let disk = dir.path().join("disk");
    fs::create_dir(&disk).unwrap();
    std::os::unix::fs::symlink(&disk, dir.path().join("state")).unwrap();
    let folder = dir.path().join("state/my-drive/state");
    for event in [OpenEvent::Created, OpenEvent::Opened] {
        let opened = Store::open(&folder, &account(), None).unwrap();
        assert_eq!(opened.event, event);
        let real = disk.canonicalize().unwrap().join("my-drive/state");
        assert_eq!(opened.store.path(), database(&real));
        opened.store.reader().unwrap();
    }
}
