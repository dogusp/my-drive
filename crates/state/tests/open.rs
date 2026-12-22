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
    fuzzing::{Crashed, Renames, Stop, check_tree, never_stopped, rename_as, stop_after},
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
    // The log says that there was a database.
    let opened = Store::open(dir.path(), &account(), None).unwrap();
    assert_eq!(opened.event, OpenEvent::Lost);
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

/// A log without its database tells of a loss whenever a crash or a full disk stops the opening
/// that finds it, also once the log is out of the way.
#[test]
fn a_loss_known_only_from_the_log_is_never_silent() {
    with_every_rename(|renames| {
        for how in [Stop::Crash, Stop::DiskFull] {
            let mut steps = 0;
            loop {
                let dir = tempfile::tempdir().unwrap();
                let wal = format!("{}-wal", database(dir.path()).display());
                fs::write(&wal, b"the log").unwrap();
                let ended = stopped(steps, how, || Store::open(dir.path(), &account(), None));
                if matches!(ended, Ended::Whole) {
                    break;
                }
                let opened = Store::open(dir.path(), &account(), None).unwrap();
                assert_eq!(
                    opened.store.info().origin,
                    Origin::Lost,
                    "{renames:?} {how:?} at {steps}"
                );
                steps += 1;
            }
            assert!(steps >= 6, "only {steps} steps");
        }
    });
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

/// Runs `test` with each way of renaming without replacing a file, down to that of a file system
/// that has neither the flag for it nor hard links.
fn with_every_rename(test: impl Fn(Renames)) {
    for renames in [Renames::Checked, Renames::Linked, Renames::Looked] {
        rename_as(renames);
        test(renames);
    }
    rename_as(Renames::Checked);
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
    with_every_rename(replacement_stopped_anywhere);
}

fn replacement_stopped_anywhere(renames: Renames) {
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
                let context = format!("{renames:?} {how:?} at {steps}: {:?}", names(dir.path()));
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
                assert!(
                    !names(dir.path())
                        .iter()
                        .any(|name| name.contains(".new") || name.contains(".orphaned-")),
                    "{context}"
                );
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
    with_every_rename(creation_stopped_anywhere);
}

fn creation_stopped_anywhere(renames: Renames) {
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
                "{renames:?} {how:?} at {steps}"
            );
            // Opened again from here on without anything else to do.
            drop(opened);
            assert_eq!(
                names(dir.path()),
                [format!("{ACCOUNT}.lock"), format!("{ACCOUNT}.sqlite3")]
            );
            steps += 1;
        }
        assert!(steps >= 5, "only {steps} steps");
    }
}

/// The copy of the database the user had stays, and the newest, also when the clock went back
/// before all of them.
#[test]
fn a_few_copies_are_kept_whatever_the_clock_says() {
    let dir = tempfile::tempdir().unwrap();
    // Made by a clock far ahead, one with a log, and a file that only looks like a copy.
    let ahead = 40_000_000_000_u64;
    let copy = |number: usize| format!("{ACCOUNT}.sqlite3.unreadable-{ahead}-{number}");
    for number in 1..=MAX_SET_ASIDE {
        fs::write(dir.path().join(copy(number)), b"old").unwrap();
    }
    let log = dir.path().join(format!("{}-wal", copy(2)));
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
    assert_eq!(newest, dir.path().join(copy(MAX_SET_ASIDE + 1)));
    assert!(left.contains(&copy(1)) && !left.contains(&copy(2)));
}

/// A database that can be read far enough to show the user's choices is kept rather than empty
/// ones made after it.
#[test]
fn a_copy_that_shows_the_users_choices_outlives_empty_ones() {
    let dir = tempfile::tempdir().unwrap();
    // Opened again and again, and found damaged each time: the second had an exclusion.
    let mut chosen = None;
    for round in 0..MAX_SET_ASIDE + 3 {
        let (mut store, drive) = store_in(dir.path());
        if round == 1 {
            let items = vec![root(), folder("docs", "root", "Documents")];
            apply(&mut store, drive, &last(items, "d1"));
            store.set_exclusions(drive, &[id("docs")]).unwrap();
        }
        store.close().unwrap();
        // A row that points at nothing: readable, and wrong.
        let conn = rusqlite::Connection::open(database(dir.path())).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA journal_mode = DELETE;")
            .unwrap();
        conn.execute(
            "INSERT INTO base_item (root_key, item_id, parent_id, name, kind, local_fs_id, \
             local_inode, local_size, local_mtime_sec, local_mtime_nsec) \
             VALUES (7, 'a', 'b', 'c', 'file', x'0000000000000000', 1, 1, 1, 1)",
            [],
        )
        .unwrap();
        conn.close().unwrap();
        let aside = expect_replaced(dir.path());
        if round == 1 {
            chosen = Some(aside);
        }
    }
    assert_eq!(copies(dir.path()).len(), MAX_SET_ASIDE);
    assert!(chosen.unwrap().exists());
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

/// The file under the account's name is looked into before it is deleted: another account's, or
/// another program's, stays, with everything beside it. One that cannot be read goes.
#[test]
fn deleting_an_account_looks_whose_the_database_is() {
    let dir = tempfile::tempdir().unwrap();
    let other = AccountKey::new(OTHER_ACCOUNT).unwrap();
    let opened = Store::open(dir.path(), &other, None).unwrap();
    opened.store.close().unwrap();
    let theirs = dir.path().join(format!("{OTHER_ACCOUNT}.sqlite3"));
    fs::rename(&theirs, database(dir.path())).unwrap();
    fs::write(dir.path().join(format!("{ACCOUNT}.sqlite3-wal")), b"log").unwrap();
    let before = fs::read(database(dir.path())).unwrap();
    let there = || -> Vec<String> {
        let mut names = names(dir.path());
        names.retain(|name| !name.contains(".lock"));
        names
    };
    let left = there();
    assert!(matches!(
        Store::delete(dir.path(), &account()),
        Err(Error::OtherAccount { .. })
    ));
    assert_eq!(there(), left);
    assert_eq!(fs::read(database(dir.path())).unwrap(), before);

    for mark in ["application_id = 42", "user_version = 3"] {
        let dir = tempfile::tempdir().unwrap();
        let conn = rusqlite::Connection::open(database(dir.path())).unwrap();
        conn.execute_batch(&format!("PRAGMA {mark}; CREATE TABLE theirs (x);"))
            .unwrap();
        conn.close().unwrap();
        assert!(matches!(
            Store::delete(dir.path(), &account()),
            Err(Error::Foreign { .. })
        ));
        assert!(database(dir.path()).exists());
    }

    // Garbage, nothing, a newer version's, and one that has lost its record.
    for damage in 0..4 {
        let dir = tempfile::tempdir().unwrap();
        filled(dir.path());
        let sql = |sql: &str| {
            let conn = rusqlite::Connection::open(database(dir.path())).unwrap();
            conn.execute_batch(sql).unwrap();
            conn.close().unwrap();
        };
        match damage {
            0 => fs::write(database(dir.path()), b"no database").unwrap(),
            1 => fs::write(database(dir.path()), b"").unwrap(),
            2 => sql("PRAGMA user_version = 99"),
            _ => sql("DROP TABLE store"),
        }
        Store::delete(dir.path(), &account()).unwrap();
        assert_eq!(names(dir.path()), Vec::<String>::new(), "{damage}");
    }
}

/// The whole life of a database on a real file system that is not the test machine's own: set
/// `MY_DRIVE_STATE_FOLDER` to an empty folder on it (a mount in a namespace
/// of its own, never in the user's session).
#[test]
#[ignore = "needs MY_DRIVE_STATE_FOLDER, a folder on the file system to try"]
fn a_database_lives_on_the_file_system_given() {
    let base = PathBuf::from(std::env::var_os("MY_DRIVE_STATE_FOLDER").unwrap());
    let folder = base.join("state");
    let opened = Store::open(&folder, &account(), None).unwrap();
    assert_eq!(opened.event, OpenEvent::Created);
    opened.store.close().unwrap();
    filled(&folder);
    let (mut store, drive) = store_in(&folder);
    let reader = store.reader().unwrap();
    assert!(matches!(
        Store::open(&folder, &account(), None),
        Err(Error::InUse { .. })
    ));
    apply(&mut store, drive, &last(vec![deleted("f1")], "d2"));
    assert_eq!(summary(&reader.tree(drive)).files, 299);
    drop(reader);
    store.close().unwrap();
    // Set aside, stopped at every step.
    for how in [Stop::Crash, Stop::DiskFull] {
        let mut steps = 0;
        loop {
            let folder = base.join(format!("{how:?}-{steps}"));
            unreadable(&folder, true);
            let whole = matches!(
                stopped(steps, how, || Store::open(&folder, &account(), None)),
                Ended::Whole
            );
            let opened = Store::open(&folder, &account(), None).unwrap();
            let Origin::ReplacedUnreadable { set_aside_as } = &opened.store.info().origin else {
                panic!("{how:?} at {steps}: {:?}", names(&folder));
            };
            assert_eq!(
                fs::read(folder.join(set_aside_as)).unwrap(),
                b"no database, but once the user's choices"
            );
            drop(opened);
            if whole {
                break;
            }
            steps += 1;
        }
        assert!(steps >= 8, "only {steps} steps");
    }
    Store::delete(&folder, &account()).unwrap();
    assert_eq!(names(&folder), Vec::<String>::new());
}

/// A value that SQLite could store and this crate refuses to read is found at open, where it has
/// the file set aside; it would fail the same way at every use otherwise.
#[test]
fn a_value_that_cannot_be_read_back_is_damage_at_open() {
    for sql in [
        "UPDATE remote_item SET item_id = 'a b' WHERE item_id = 'f1'",
        "UPDATE remote_item SET item_id = 'a' || char(0) || 'b' WHERE item_id = 'f1'",
        "UPDATE remote_item SET parent_id = '' WHERE item_id = 'f1'",
        "UPDATE remote_item SET kind = 'castle' WHERE item_id = 'f1'",
        "UPDATE remote_item SET size = -1 WHERE item_id = 'f1'",
        "UPDATE remote_item SET name = CAST(x'ff41' AS TEXT) WHERE item_id = 'f1'",
        "UPDATE drive SET delta_link = 'with a space'",
        "UPDATE drive SET drive_id = ''",
        "UPDATE store SET database_id = replace(database_id, substr(database_id, 1, 1), 'X')",
        "INSERT INTO excluded_folder SELECT drive_key, char(233) FROM drive",
    ] {
        let dir = tempfile::tempdir().unwrap();
        filled(dir.path());
        let conn = rusqlite::Connection::open(database(dir.path())).unwrap();
        conn.execute_batch("PRAGMA ignore_check_constraints = ON")
            .unwrap();
        assert!(conn.execute(sql, []).unwrap() > 0, "{sql}");
        conn.close().unwrap();
        let opened = Store::open(dir.path(), &account(), None).unwrap();
        assert!(
            matches!(opened.event, OpenEvent::Replaced { .. }),
            "{sql}: {:?}",
            opened.event
        );
    }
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
