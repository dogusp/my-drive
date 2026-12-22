//! Folders, renames, the trash and reading: nothing is replaced, nothing is lost.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    fs,
    os::unix::fs::{DirBuilderExt as _, MetadataExt as _, PermissionsExt, symlink},
};

use common::*;
use my_drive_local::*;
use rustix::io::Errno;

#[test]
fn a_folder_is_created_once() {
    let world = World::new();
    let state = world.root.create_folder(&rel(""), &name("a")).unwrap();
    assert_eq!(
        world.root.look(&rel("a")).unwrap(),
        Some(Item::Folder(state))
    );
    fs::DirBuilder::new()
        .mode(0o777)
        .create(world.path("by the user"))
        .unwrap();
    let mode = fs::metadata(world.path("by the user")).unwrap().mode() & 0o777;
    assert_eq!(state.mode, mode);
    world.root.create_folder(&rel("a"), &name("b")).unwrap();
    for (folder, taken) in [("", "a"), ("a", "b")] {
        assert!(matches!(
            world.root.create_folder(&rel(folder), &name(taken)),
            Err(Error::Occupied)
        ));
    }
    assert!(matches!(
        world.root.create_folder(&rel("nowhere"), &name("b")),
        Err(Error::NotFound)
    ));
}

#[test]
fn renames_and_moves_replace_nothing() {
    for openat2 in [true, false] {
        let world = World::with(openat2);
        fs::create_dir_all(world.path("a/b")).unwrap();
        world.write("x", "x");
        fs::hard_link(world.path("x"), world.path("same")).unwrap();
        let x = world.state("x");
        world.write("y", "y");
        let to = |folder: &str, new: &str| {
            world
                .root
                .rename(&rel("x"), &Expected::File(x), &rel(folder), &name(new))
        };
        assert!(matches!(to("", "y"), Err(Error::Occupied)));
        assert!(matches!(to("", "same"), Err(Error::Occupied)));
        assert!(matches!(to("", "a"), Err(Error::Occupied)));
        assert!(matches!(to("nowhere", "x"), Err(Error::NotFound)));
        assert!(matches!(to("", ".my-drive-tmp-x"), Err(Error::Name)));
        // Only the case differs.
        let moved = to("", "X").unwrap();
        assert!(moved.as_expected);
        assert_eq!(moved.item.identity(), x.identity);
        assert_eq!(moved.item, Item::File(world.state("X")));
        let x = Expected::File(world.state("X"));
        world
            .root
            .rename(&rel("X"), &x, &rel("a/b"), &name("x"))
            .unwrap();
        assert_eq!(world.read("a/b/x"), "x");

        let a = Expected::Folder(world.root.look(&rel("a")).unwrap().unwrap().identity());
        for folder in ["a", "a/b"] {
            assert!(matches!(
                world.root.rename(&rel("a"), &a, &rel(folder), &name("c")),
                Err(Error::IntoItself)
            ));
        }
        world
            .root
            .rename(&rel("a"), &a, &rel(""), &name("c"))
            .unwrap();
        assert_eq!(world.names(), ["c", "c/b", "c/b/x", "same", "y"]);
        assert!(matches!(
            world.root.rename(&rel("y"), &a, &rel(""), &name("z")),
            Err(Error::Changed(Unexpected::Other))
        ));
        assert!(matches!(
            world.root.rename(&rel("a"), &a, &rel(""), &name("z")),
            Err(Error::Changed(Unexpected::Gone))
        ));
    }
}

#[test]
fn something_else_that_took_the_old_name_is_put_back() {
    let world = World::new();
    let x = world.write("x", "x");
    let path = world.path("x");
    let result = at_steps(
        move |step| {
            if step == "rename an item" {
                save_by_rename(&path, "edit");
            }
            Ok(())
        },
        || {
            world
                .root
                .rename(&rel("x"), &Expected::File(x), &rel(""), &name("y"))
        },
    );
    assert!(matches!(
        result,
        Some(Err(Error::Changed(Unexpected::Other)))
    ));
    assert_eq!(world.names(), ["x"]);
    assert_eq!(world.read("x"), "edit");
}

#[test]
fn an_edit_at_any_moment_of_a_rename_is_kept_and_told() {
    let mut told = 0;
    for how in ["write", "append", "save"] {
        for at in 0.. {
            let world = World::new();
            let x = world.write("x", "old");
            tick();
            let (from, to) = (world.path("x"), world.path("y"));
            let (reached, reach) = flag();
            let hook = once_at(at, move || {
                reach.set(true);
                edit(if from.exists() { &from } else { &to }, how);
                Ok(())
            });
            let result = at_steps(hook, || {
                world
                    .root
                    .rename(&rel("x"), &Expected::File(x), &rel(""), &name("y"))
            });
            if !reached.get() {
                break;
            }
            let place = format!("{how} at {at}: {result:?}");
            let now = if world.path("y").exists() { "y" } else { "x" };
            assert!(world.read(now).contains("edit"), "{place}");
            match result.unwrap() {
                Ok(moved) if moved.as_expected => {
                    // It came after the last look.
                    assert_ne!(moved.item, Item::File(world.state("y")), "{place}");
                }
                Ok(_) => told += 1,
                Err(Error::Changed(Unexpected::Other)) => assert_eq!(now, "x", "{place}"),
                Err(error) => panic!("{place} {error:?}"),
            }
        }
    }
    assert!(told > 0);
    // One made before is refused.
    let world = World::new();
    let old = world.write("x", "old");
    world.write("x", "edit");
    assert!(matches!(
        world
            .root
            .rename(&rel("x"), &Expected::File(old), &rel(""), &name("y")),
        Err(Error::Changed(Unexpected::Edited))
    ));
    assert_eq!(world.names(), ["x"]);
}

#[test]
fn a_file_goes_to_the_trash_only_as_it_was() {
    let world = World::new();
    let old = world.write("x.txt", "old");
    let now = world.write("x.txt", "edit");
    let trash = |state: &FileState| world.root.trash_file(&world.trash, &rel("x.txt"), state);
    assert!(matches!(
        trash(&old),
        Err(Error::Changed(Unexpected::Edited))
    ));
    let first = trash(&now).unwrap();
    assert!(first.as_expected);
    assert!(matches!(trash(&now), Err(Error::Changed(Unexpected::Gone))));
    // A second one of the same name.
    let again = world.write("x.txt", "again");
    assert_eq!(trash(&again).unwrap().name, "x.2.txt");
    let mut trashed = world.trashed();
    trashed.sort();
    assert_eq!(trashed, ["again", "edit"]);
    assert_eq!(world.names(), NOTHING);
    let trash = world.dir.path().join("home/.local/share/Trash");
    for folder in ["", "files", "info"] {
        assert_eq!(
            fs::metadata(trash.join(folder)).unwrap().mode() & 0o777,
            0o700
        );
    }
    for file in ["info/x.txt.trashinfo", "info/x.2.txt.trashinfo"] {
        assert!(trash.join(file).is_file());
    }
}

#[test]
fn an_edit_at_any_moment_of_a_trashing_is_put_back_or_kept() {
    for how in ["write", "save"] {
        for at in 0.. {
            let world = World::new();
            let old = world.write("x", "old");
            let path = world.path("x");
            let reached = std::rc::Rc::new(std::cell::Cell::new(false));
            let flag = std::rc::Rc::clone(&reached);
            let hook = once_at(at, move || {
                flag.set(true);
                let path = path.clone();
                another_program(move || edit(&path, how));
                Ok(())
            });
            let result = at_steps(hook, || {
                world.root.trash_file(&world.trash, &rel("x"), &old)
            });
            if !reached.get() {
                break;
            }
            assert!(world.path("x").exists(), "{how} at {at}: {result:?}");
            assert_eq!(world.read("x"), "edit");
            let old_is_trashed = world.trashed() == ["old"];
            assert_eq!(old_is_trashed, result.unwrap().is_ok(), "{how} at {at}");
        }
    }
}

#[test]
fn a_crash_or_failure_at_any_step_of_a_trashing_loses_nothing() {
    for crashes in [true, false] {
        for at in 0.. {
            let world = World::new();
            let old = world.write("x", "old");
            let hook = once_at(at, move || {
                if crashes {
                    crash()
                }
                Err(Errno::NOSPC.into())
            });
            let result = at_steps(hook, || {
                world.root.trash_file(&world.trash, &rel("x"), &old)
            });
            if matches!(result, Some(Ok(_))) {
                assert!(at > 4);
                break;
            }
            let there = world.path("x").exists();
            assert_ne!(there, world.trashed() == ["old"], "step {at}");
            let info = world.dir.path().join("home/.local/share/Trash/info");
            if !there {
                assert_eq!(walk(&info).len(), 1, "it can be restored, step {at}");
            } else if !crashes {
                assert!(matches!(result, Some(Err(Error::NoSpace))));
                assert!(!info.exists() || walk(&info).is_empty(), "step {at}");
            }
        }
    }
}

#[test]
fn a_trash_that_cannot_be_used_leaves_the_file() {
    let world = World::new();
    let x = world.write("x", "x");
    let share = world.dir.path().join("home/.local/share");
    fs::create_dir_all(&share).unwrap();
    let refused = || {
        let error = world
            .root
            .trash_file(&world.trash, &rel("x"), &x)
            .unwrap_err();
        assert!(world.root.trash_usable(&world.trash).is_err());
        assert_eq!(world.state("x"), x);
        error
    };
    // Somebody else can write to it.
    fs::create_dir(share.join("Trash")).unwrap();
    let acl = "system.posix_acl_access";
    set_attribute(&share.join("Trash"), acl, &access_list(0));
    refused();
    fs::remove_dir(share.join("Trash")).unwrap();
    for inside in ["Trash/files", "Trash/info"] {
        fs::create_dir_all(share.join(inside)).unwrap();
        fs::set_permissions(share.join("Trash"), PermissionsExt::from_mode(0o700)).unwrap();
        fs::set_permissions(share.join(inside), PermissionsExt::from_mode(0o700)).unwrap();
        set_attribute(&share.join(inside), acl, &access_list(0));
        refused();
        fs::remove_dir_all(share.join("Trash")).unwrap();
    }
    // Open to everybody.
    fs::create_dir(share.join("Trash")).unwrap();
    fs::set_permissions(share.join("Trash"), PermissionsExt::from_mode(0o777)).unwrap();
    refused();
    fs::remove_dir(share.join("Trash")).unwrap();
    // A folder in it is a link.
    fs::create_dir(share.join("Trash")).unwrap();
    fs::create_dir(world.dir.path().join("elsewhere")).unwrap();
    symlink(
        world.dir.path().join("elsewhere"),
        share.join("Trash/files"),
    )
    .unwrap();
    refused();
    fs::remove_file(share.join("Trash/files")).unwrap();
    world.root.trash_usable(&world.trash).unwrap();
    world.root.trash_file(&world.trash, &rel("x"), &x).unwrap();
}

#[test]
fn a_folder_goes_to_the_trash_as_one_when_all_in_it_may() {
    let world = World::new();
    fs::create_dir_all(world.path("a/b")).unwrap();
    let x = world.write("a/x", "x");
    let y = world.write("a/b/y", "y");
    let a = world.root.look(&rel("a")).unwrap().unwrap().identity();
    let trash = |known: Vec<FileState>| {
        let mut accept = move |event: ScanEvent<'_>| match event {
            ScanEvent::File { state, .. } => known.iter().any(|file| state.is_untouched(file)),
            ScanEvent::Folder { path, .. } => path == &rel("b"),
            _ => false,
        };
        world
            .root
            .trash_folder(&world.trash, &rel("a"), &a, &mut accept)
    };
    let refused = |result: Result<Trashed, Error>| {
        assert!(
            matches!(result, Err(Error::Changed(Unexpected::Contents))),
            "{result:?}"
        );
    };
    refused(trash(vec![x]));
    // A program is writing to a file in it.
    let writer = fs::OpenOptions::new()
        .append(true)
        .open(world.path("a/b/y"))
        .unwrap();
    assert!(matches!(trash(vec![x, y]), Err(Error::InUse)));
    drop(writer);
    // A file that comes in at the last moment comes back with the folder.
    let path = world.path("a/b/new");
    let result = at_steps(
        move |step| {
            if step == "move to the trash" {
                fs::write(&path, "new")?;
            }
            Ok(())
        },
        || trash(vec![x, y]),
    );
    refused(result.unwrap());
    assert_eq!(world.names(), ["a", "a/b", "a/b/new", "a/b/y", "a/x"]);
    fs::remove_file(world.path("a/b/new")).unwrap();
    // Something in it cannot be read.
    fs::set_permissions(world.path("a/b"), PermissionsExt::from_mode(0o000)).unwrap();
    refused(trash(vec![x, y]));
    fs::set_permissions(world.path("a/b"), PermissionsExt::from_mode(0o700)).unwrap();

    let trashed = trash(vec![x, y]).unwrap();
    assert_eq!(trashed.item.identity(), a);
    assert_eq!(trashed.bytes, 2);
    assert_eq!(world.names(), NOTHING);
    assert_eq!(world.trashed().len(), 2);
}

#[test]
fn a_file_is_hashed_only_when_it_stayed_the_same() {
    let world = World::new();
    let big = "0123456789abcdef".repeat(30_000);
    let state = world.write("x", &big);
    let mut read = Vec::new();
    let hashed = world
        .root
        .hash_file(&rel("x"), Some(&state), &mut read)
        .unwrap();
    assert_eq!(*hashed.state(), state);
    assert!(read == big.as_bytes());

    let ways: [fn(&std::path::Path); 5] = [
        // The same size.
        |path| {
            use std::os::unix::fs::FileExt as _;
            let file = fs::File::options().write(true).open(path).unwrap();
            file.write_all_at(b"X", 0).unwrap();
        },
        |path| {
            use std::io::Write as _;
            let mut file = fs::File::options().append(true).open(path).unwrap();
            file.write_all(b"more").unwrap();
        },
        |path| {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_len(5)
                .unwrap();
        },
        |path| save_by_rename(path, "edit"),
        |path| fs::remove_file(path).unwrap(),
    ];
    for (number, change) in ways.into_iter().enumerate() {
        let mut changed = 0;
        for at in 0.. {
            fs::write(world.path("x"), &big).unwrap();
            let path = world.path("x");
            let reached = std::rc::Rc::new(std::cell::Cell::new(false));
            let flag = std::rc::Rc::clone(&reached);
            let hook = once_at(at, move || {
                flag.set(true);
                change(&path);
                Ok(())
            });
            let mut read = Vec::new();
            let result = at_steps(hook, || world.root.hash_file(&rel("x"), None, &mut read));
            if !reached.get() {
                break;
            }
            match result.unwrap() {
                // The change came before it was opened: then it is the change that was read.
                Ok(synced) => {
                    assert_eq!(*synced.state(), world.state("x"));
                    assert_eq!(read, fs::read(world.path("x")).unwrap());
                }
                Err(Error::Changed(_) | Error::NotFound) => changed += 1,
                Err(error) => panic!("change {number} at {at}: {error:?}"),
            }
        }
        assert!(changed > 0, "change {number}");
    }
}

#[test]
fn only_regular_files_are_opened() {
    let world = World::new();
    let fifo = world.path("fifo");
    rustix::fs::mknodat(
        rustix::fs::CWD,
        &fifo,
        rustix::fs::FileType::Fifo,
        rustix::fs::Mode::RWXU,
        0,
    )
    .unwrap();
    symlink("/etc/passwd", world.path("link")).unwrap();
    for path in ["fifo", "link", ""] {
        assert!(matches!(
            world.root.open_file(&rel(path), None),
            Err(Error::NotAFile)
        ));
    }
    // A FIFO that takes the name of a file right before it is opened does not stop the reader.
    world.write("x", "x");
    let path = world.path("x");
    let result = at_steps(
        move |step| {
            if step == "open a file" {
                fs::rename(&fifo, &path)?;
            }
            Ok(())
        },
        || world.root.open_file(&rel("x"), None),
    );
    assert!(matches!(result, Some(Err(Error::NotAFile))));
}

#[test]
fn only_a_file_read_to_its_end_counts_as_synced() {
    let world = World::new();
    world.write("x", "0123456789");
    world.write("empty", "");
    let open = |path: &str| world.root.open_file(&rel(path), None).unwrap();
    let not_read = |file: &LocalFile| {
        let result = file.unchanged(&world.root);
        assert!(matches!(result, Err(Error::NotRead)), "{result:?}");
    };
    let read = |file: &LocalFile, offset: u64, length: usize| {
        file.read_at(&mut vec![0; length], offset).unwrap();
    };
    let file = open("x");
    not_read(&file);
    // In any order, some of it twice; past the end there is nothing to read.
    for (offset, length) in [(8, 9), (0, 3), (5, 2), (2, 2), (20, 5), (0, 1)] {
        read(&file, offset, length);
        not_read(&file);
    }
    read(&file, 4, 1);
    not_read(&file);
    read(&file, 6, 2);
    assert_eq!(
        *file.unchanged(&world.root).unwrap().state(),
        world.state("x")
    );
    // All but the first or the last byte.
    for (offset, length) in [(1, 9), (0, 9)] {
        let file = open("x");
        read(&file, offset, length);
        not_read(&file);
    }
    open("empty").unchanged(&world.root).unwrap();
    // An edit after it was read is still an edit.
    tick();
    world.write("x", "9876543210");
    assert!(matches!(
        file.unchanged(&world.root),
        Err(Error::Changed(Unexpected::Edited))
    ));
}

#[test]
fn a_sparse_file_reads_as_zeros() {
    let world = World::new();
    fs::File::create(world.path("x"))
        .unwrap()
        .set_len(300_000)
        .unwrap();
    let mut read = Vec::new();
    world.root.hash_file(&rel("x"), None, &mut read).unwrap();
    assert!(read == vec![0; 300_000]);
}

#[test]
fn a_file_a_program_has_open_for_writing_is_not_trashed() {
    let world = World::new();
    let x = world.write("x", "x");
    let writer = fs::OpenOptions::new()
        .append(true)
        .open(world.path("x"))
        .unwrap();
    let trash = || world.root.trash_file(&world.trash, &rel("x"), &x);
    assert!(matches!(trash(), Err(Error::InUse)));
    assert_eq!(world.names(), ["x"]);
    drop(writer);
    assert_eq!(trash().unwrap().bytes, 1);
}

#[test]
fn a_record_a_crash_left_in_the_trash_is_used_again() {
    let world = World::new();
    let x = world.write("x", "x");
    let trash = || world.root.trash_file(&world.trash, &rel("x"), &x);
    let info = world.dir.path().join("home/.local/share/Trash/info");
    let hook = |step: &'static str| {
        if step == "move to the trash" {
            crash()
        }
        Ok(())
    };
    assert!(at_steps(hook, trash).is_none());
    assert_eq!(walk(&info), [info.join("x.trashinfo")]);
    let file = fs::File::options()
        .write(true)
        .open(info.join("x.trashinfo"))
        .unwrap();
    file.set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))
        .unwrap();
    drop(file);
    // Another item's record is not touched, however old it is.
    fs::create_dir(world.path("a")).unwrap();
    let other = world.write("a/x", "other");
    let trashed = world
        .root
        .trash_file(&world.trash, &rel("a/x"), &other)
        .unwrap();
    assert_eq!(trashed.name, "x.2");
    assert_eq!(trash().unwrap().name, "x");
    assert_eq!(walk(&info).len(), 2);
}

#[test]
fn a_record_that_may_be_another_programs_is_left_alone() {
    let world = World::new();
    let x = world.write("x", "x");
    let hook = |step: &'static str| {
        if step == "move to the trash" {
            crash()
        }
        Ok(())
    };
    let trash = || world.root.trash_file(&world.trash, &rel("x"), &x);
    assert!(at_steps(hook, trash).is_none());
    // Written a moment ago: the other program's item is on its way.
    assert_eq!(trash().unwrap().name, "x.2");
}
