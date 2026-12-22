//! What needs disks of its own: a full one, another one with its own trash, one mounted inside a
//! sync root, one that is not mounted, a Btrfs subvolume, FAT, a power cut.
//!
//! These tests are ignored in a plain `cargo test`, which cannot mount anything.
//! `tools/local-tests/run.sh` runs them in a virtual machine, whose `init` mounts the disks.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    fs,
    io::Write as _,
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use common::*;
use my_drive_local::*;

fn variable(name: &str) -> PathBuf {
    std::env::var_os(name)
        .unwrap_or_else(|| panic!("run by tools/local-tests/run.sh, which sets {name}"))
        .into()
}

/// A root at `path` with the trash of a home folder elsewhere.
fn world_at(path: &Path) -> World {
    let dir = folder_here();
    let root = bind_at(dir.path(), path);
    let trash = Trash::new(&dir.path().join("home/.local/share"));
    World { dir, root, trash }
}

#[test]
#[ignore = "needs a small disk: tools/local-tests/run.sh"]
fn a_full_disk_loses_nothing() {
    let disk = variable("MY_DRIVE_LOCAL_SMALL");
    let dir = tempfile::tempdir_in(&disk).unwrap();
    fs::create_dir(dir.path().join("home")).unwrap();
    let root = bind_at(dir.path(), &dir.path().join("home/OneDrive"));
    let trash = Trash::new(&dir.path().join("home/.local/share"));
    let world = World { dir, root, trash };
    let old = world.write("x", "old");
    let large = "new ".repeat(256 * 1024);
    // Said at once when the size is known.
    let name_ = TempName::new().unwrap();
    assert!(matches!(
        world.root.create_temp(&rel(""), name_, Some(1 << 40)),
        Err(Error::NoSpace)
    ));
    // Filled while it is written.
    let temp = world
        .root
        .create_temp(&rel(""), TempName::new().unwrap(), None)
        .unwrap();
    let error = (0..100_000_u64)
        .find_map(|at| {
            let len = large.len() as u64;
            temp.write_at(large.as_bytes(), at * len)
                .and_then(|()| temp.sync())
                .err()
        })
        .unwrap();
    assert!(matches!(error, Error::NoSpace), "{error:?}");
    // A download never takes the last of the space: other programs and the trash need it.
    let space = rustix::fs::statvfs(&disk).unwrap();
    let (free, all) = (space.f_bavail, space.f_blocks);
    assert!(free * 100 >= all * 9 / 10, "{free} of {all}");
    world
        .root
        .trash_file(&world.trash, &rel("x"), &old)
        .unwrap();
    let old = world.write("x", "old");
    let filler = fs::File::create(world.path("filler")).unwrap();
    while (&filler).write_all(&[1; 512]).is_ok() {}
    // Whatever works on a full disk, nothing is lost and nothing is half done.
    let result = world.root.trash_file(&world.trash, &rel("x"), &old);
    println!("trashing on a full disk: {result:?}");
    assert_ne!(result.is_ok(), world.path("x").exists());
    assert!(world.all_contents().contains(&"old".to_owned()));
    assert!(world.root.discard_temp(temp.record()).unwrap());
}

#[test]
#[ignore = "needs another disk: tools/local-tests/run.sh"]
fn another_disk_has_its_own_trash() {
    let disk = variable("MY_DRIVE_LOCAL_OTHER");
    let uid = rustix::process::getuid().as_raw();
    // The whole disk is the sync root: its trash is inside, and is not synced.
    let world = world_at(&disk);
    let x = world.write("a b", "x");
    let shared = disk.join(".Trash");
    let trashed = world
        .root
        .trash_file(&world.trash, &rel("a b"), &x)
        .unwrap();
    // One the administrator made is used when it is sticky; another user's never.
    let sticky = fs::metadata(&shared).is_ok_and(|shared| {
        shared.mode() & 0o1000 != 0 && (shared.uid() == 0 || shared.uid() == uid)
    });
    let expected = if sticky {
        shared.join(uid.to_string())
    } else {
        disk.join(format!(".Trash-{uid}"))
    };
    assert_eq!(trashed.trash, expected);
    let info = fs::read_to_string(expected.join("info/a b.trashinfo")).unwrap();
    assert!(info.contains("\nPath=a%20b\n"), "relative: {info}");
    let (seen, _) = world.scan("", ScanOptions::default());
    assert!(seen.files.is_empty(), "{seen:?}");
    assert!(
        seen.skipped
            .values()
            .all(|reason| *reason == SkipReason::System)
    );
}

#[test]
#[ignore = "needs a mount inside a folder: tools/local-tests/run.sh"]
fn a_disk_mounted_inside_a_root_is_not_entered() {
    // Holds `disk` (another disk), `bind` (another folder of the same disk), and on Btrfs
    // `subvolume`, each with a file `inside`.
    let folder = variable("MY_DRIVE_LOCAL_MOUNTS");
    let on_btrfs = folder.join("subvolume").exists();
    for openat2 in [true, false] {
        let mut world = world_at(&folder);
        if !openat2 {
            world.root = world.root.without_openat2();
        }
        let x = world.write("x", "x");
        let (seen, summary) = world.scan("", ScanOptions::default());
        let mut expected = vec!["bind", "disk"];
        if on_btrfs {
            expected.push("subvolume");
        }
        assert_eq!(seen.skipped.keys().collect::<Vec<_>>(), expected);
        assert!(
            seen.skipped
                .values()
                .all(|reason| *reason == SkipReason::OtherFileSystem)
        );
        assert!(summary.is_complete());
        for place in expected {
            let other = |result: Result<(), Error>| {
                assert!(matches!(result, Err(Error::OtherFileSystem)), "{result:?}");
            };
            let (at, inside) = (rel(place), rel(&format!("{place}/inside")));
            other(world.root.look(&at).map(drop));
            other(world.root.look(&inside).map(drop));
            other(world.root.create_folder(&at, &name("new")).map(drop));
            let moved = world
                .root
                .rename(&rel("x"), &Expected::File(x), &at, &name("x"));
            other(moved.map(drop));
            let temp = TempName::new().unwrap();
            other(world.root.create_temp(&at, temp, None).map(drop));
        }
        assert_eq!(world.read("x"), "x");
    }
    if on_btrfs {
        // Nothing can be renamed out of a subvolume that is not mounted by itself.
        let world = world_at(&folder.join("subvolume"));
        let x = world.write("y", "y");
        let result = world.root.trash_file(&world.trash, &rel("y"), &x);
        assert!(
            matches!(result, Err(Error::Trash(TrashProblem::Subvolume))),
            "{result:?}"
        );
        assert_eq!(world.read("y"), "y");
    }
}

#[test]
#[ignore = "needs FAT disks: tools/local-tests/run.sh"]
fn disks_that_cannot_tell_files_apart_are_refused() {
    let dir = folder_here();
    for (variable_, name) in [
        ("MY_DRIVE_LOCAL_FAT", "FAT"),
        ("MY_DRIVE_LOCAL_EXFAT", "exFAT"),
    ] {
        let path = variable(variable_).join("x");
        match check(&path, &places(dir.path()), &[]) {
            Err(CheckError::Refused(Refusal::Unsuitable(found))) => assert_eq!(found, name),
            other => panic!("{other:?}"),
        }
    }
}

/// Binds a root on a disk that the next tests find unmounted, and mounted from another device.
#[test]
#[ignore = "a part of tools/local-tests/run.sh"]
fn remounted_1_bound() {
    let disk = variable("MY_DRIVE_LOCAL_REMOUNTED");
    let world = world_at(&disk.join("root"));
    world.write("x", "x");
    let record = world.root.record();
    let state = world.state("x");
    let birth = |identity: &Identity| identity.birth.unwrap();
    let text = format!(
        "{} {} {} {} {} {} {} {} {} {}",
        record.identity.fs_id,
        record.identity.inode,
        birth(&record.identity).sec(),
        birth(&record.identity).nsec(),
        u128::from_be_bytes(record.id.to_bytes()),
        state.identity.inode,
        birth(&state.identity).sec(),
        birth(&state.identity).nsec(),
        record
            .disk
            .map_or(0, |disk| u128::from_be_bytes(disk.to_bytes())),
        record.round,
    );
    fs::write(base().join("remounted"), text).unwrap();
}

/// The record, and the identity of `x`.
fn remounted() -> (PathBuf, RootRecord, Identity) {
    let text = fs::read_to_string(base().join("remounted")).unwrap();
    let numbers: Vec<u128> = text.split(' ').map(|word| word.parse().unwrap()).collect();
    let small = |at: usize| u64::try_from(numbers[at]).unwrap();
    let identity = |at: usize| Identity {
        fs_id: small(0),
        inode: small(at),
        birth: Timestamp::new(
            small(at + 1).try_into().unwrap(),
            small(at + 2).try_into().unwrap(),
        ),
    };
    let record = RootRecord {
        identity: identity(1),
        id: RootId::from_bytes(numbers[4].to_be_bytes()),
        disk: (numbers[8] != 0).then(|| DiskId::from_bytes(numbers[8].to_be_bytes())),
        round: small(9),
    };
    let path = variable("MY_DRIVE_LOCAL_REMOUNTED").join("root");
    (path, record, identity(5))
}

#[test]
#[ignore = "a part of tools/local-tests/run.sh"]
fn remounted_2_away() {
    let (path, record, _) = remounted();
    let problem = SyncRoot::open(&path, record).unwrap_err();
    // `init` puts an empty folder there for one of the disks.
    if path.exists() {
        assert!(matches!(problem, RootProblem::Replaced), "{problem:?}");
    } else {
        assert!(matches!(problem, RootProblem::Missing), "{problem:?}");
    }
}

#[test]
#[ignore = "a part of tools/local-tests/run.sh"]
fn remounted_3_back_from_another_device() {
    let (path, record, x) = remounted();
    let root = SyncRoot::open(&path, record).unwrap();
    let now = rustix::fs::statvfs(&path).unwrap().f_fsid;
    println!("f_fsid was {:x}, is {now:x}", record.identity.fs_id);
    assert!(record.disk.is_some(), "XFS tells its UUID");
    let found = root.look(&rel("x")).unwrap().unwrap();
    assert_eq!(found.identity(), x, "every file is known again");
}

/// The same disk's copy with a UUID of its own: everything else is equal, to the last inode.
#[test]
#[ignore = "a part of tools/local-tests/run.sh"]
fn remounted_4_a_copy_of_the_disk() {
    let (path, record, _) = remounted();
    let problem = SyncRoot::open(&path, record).unwrap_err();
    assert!(matches!(problem, RootProblem::Replaced), "{problem:?}");
    let unknown = RootRecord {
        disk: None,
        ..record
    };
    SyncRoot::open(&path, unknown).unwrap();
}

/// A snapshot of a Btrfs subvolume has the root's inode, birth time, UUID and marker, and is not
/// behind: only the id of its file system tells it.
#[test]
#[ignore = "needs a Btrfs disk of its own: tools/local-tests/run.sh"]
fn a_snapshot_of_the_root_is_a_copy() {
    let dir = variable("MY_DRIVE_LOCAL_SNAPSHOTS");
    let btrfs = |arguments: &[&std::ffi::OsStr]| {
        let status = std::process::Command::new("btrfs")
            .arg("subvolume")
            .args(arguments)
            .status();
        assert!(status.unwrap().success());
    };
    let (root, copy) = (dir.join("root"), dir.join("copy"));
    btrfs(&["create".as_ref(), root.as_ref()]);
    fs::set_permissions(&root, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let original = bind_at(&dir, &root).record();
    btrfs(&["snapshot".as_ref(), root.as_ref(), copy.as_ref()]);
    let problem = SyncRoot::open(&copy, original).unwrap_err();
    assert!(matches!(problem, RootProblem::Replaced), "{problem:?}");
    let places = places(&dir);
    let as_copy = |path: &std::path::Path| {
        let checked = check(path, &places, &[]).unwrap();
        bind_copy(&checked.token, &checked.found, &places, &[], &original)
    };
    let copied = as_copy(&copy).unwrap().record();
    assert_eq!(copied.identity.inode, original.identity.inode);
    assert_eq!(copied.identity.birth, original.identity.birth);
    assert_eq!(copied.disk, original.disk);
    assert_ne!(copied.id, original.id);
    assert!(matches!(
        as_copy(&root),
        Err(CheckError::Root(RootProblem::Original))
    ));
}

/// ext4 leaves out a block of a folder that is damaged, without an error to the program that reads
/// the names. What was in it is there, or may be: it must not count as deleted.
#[test]
#[ignore = "needs a damaged disk: tools/local-tests/run.sh"]
fn names_a_damaged_folder_hides_are_not_absent() {
    let folder = variable("MY_DRIVE_LOCAL_DAMAGED");
    let world = world_at(&folder);
    let (seen, scanned) = world.scanned("");
    let hidden: Vec<String> = (0..400)
        .map(|number| format!("many/a file with a long name to fill the blocks {number}"))
        .filter(|path| !seen.files.contains_key(path) && !seen.unreadable.contains_key(path))
        .collect();
    let end = seen.ends["many"];
    let unreadable = seen.unreadable.len();
    println!(
        "{} names are hidden, {unreadable} are unreadable, the folder is {end:?}",
        hidden.len()
    );
    assert!(hidden.len() > 1);
    // Asked for by name, none of them is said not to exist: this is what the last look relies on.
    let mut items = Vec::new();
    for path in &hidden {
        match world.root.look(&rel(path)) {
            Ok(None) => panic!("{path} looks deleted"),
            Ok(Some(item)) => items.push(missing(path, item.identity())),
            Err(_) => items.push(missing(path, NOBODY)),
        }
    }
    match world.root.absent(&scanned, items) {
        Ok(absent) => assert!(absent.is_empty(), "{absent:?}"),
        // Another block's names were told and could not be looked at: nothing at all is proved.
        Err(NoAbsence::Unread) => assert!(unreadable > 0),
        Err(error) => panic!("{error:?}"),
    }
}

/// Writes until the machine loses its power; each version on the disk is told to the console.
#[test]
#[ignore = "a part of tools/local-tests/run.sh"]
fn power_cut_1_write() {
    let dir = variable("MY_DRIVE_LOCAL_POWER");
    let root = dir.join("home/OneDrive");
    if !root.exists() {
        fs::create_dir_all(dir.join("home")).unwrap();
        bind_at(&dir, &root);
        fs::write(root.join("x"), versioned(0)).unwrap();
        rustix::fs::sync();
    }
    write_forever(&dir, |version| println!("durable {version}"));
}

#[test]
#[ignore = "a part of tools/local-tests/run.sh"]
fn power_cut_2_check() {
    let dir = variable("MY_DRIVE_LOCAL_POWER");
    let shown = check_versions(&dir, &dir.join("home/OneDrive"));
    println!("shows {shown}");
}
