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
use my_drive_state::{AccountKey, Error, OpenEvent, Origin, Store, fuzzing::check_tree};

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
    let opened = Store::open(dir, &account()).unwrap();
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
    let opened = Store::open(&folder, &account()).unwrap();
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
    let again = Store::open(&folder, &account()).unwrap();
    assert_eq!(again.event, OpenEvent::Opened);
    assert_eq!(again.store.info(), &info);
    // One file per account, and nothing else left in the folder once closed.
    again.store.close().unwrap();
    assert_eq!(names(&folder), [format!("{ACCOUNT}.sqlite3")]);
}

#[test]
fn what_was_written_survives_a_reopen() {
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    let (store, drive) = store_in(dir.path());
    let tree = store.tree(drive);
    assert_eq!(tree.summary().unwrap().files, 300);
    assert_eq!(
        cursor(&store, drive),
        my_drive_state::Cursor::Changes(link("d1"))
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
    assert_eq!(reader.tree(reader_drive).summary().unwrap().files, 1);
    apply(
        &mut store,
        drive,
        &last(vec![file("b", "root", "b", 1)], "d2"),
    );
    assert_eq!(reader.tree(reader_drive).summary().unwrap().files, 2);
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
    let opened = Store::open(dir.path(), &account()).unwrap();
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
    let opened = Store::open(dir.path(), &account()).unwrap();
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
        Store::open(dir.path(), &account()),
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
        Store::open(dir.path(), &account()),
        Err(Error::Foreign { .. })
    ));
    assert_eq!(fs::read(&path).unwrap(), before);

    // Another account's database renamed to this account's name.
    let dir = tempfile::tempdir().unwrap();
    let other = AccountKey::new(OTHER_ACCOUNT).unwrap();
    Store::open(dir.path(), &other)
        .unwrap()
        .store
        .close()
        .unwrap();
    let theirs = dir.path().join(format!("{OTHER_ACCOUNT}.sqlite3"));
    fs::rename(&theirs, database(dir.path())).unwrap();
    let before = fs::read(database(dir.path())).unwrap();
    assert!(matches!(
        Store::open(dir.path(), &account()),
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
        Store::open(&folder, &account()),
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
        Store::open(&linked, &account()),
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
        Store::open(&folder, &account()),
        Err(Error::NotOurs { .. })
    ));
}

#[test]
fn a_database_others_could_read_is_made_private_again() {
    let dir = tempfile::tempdir().unwrap();
    filled(dir.path());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(database(dir.path()), fs::Permissions::from_mode(0o644)).unwrap();
    let opened = Store::open(dir.path(), &account()).unwrap();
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
    let result = Store::open(dir.path(), &account());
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
        Store::open(dir.path(), &account()).unwrap().event,
        OpenEvent::Opened
    );
}
