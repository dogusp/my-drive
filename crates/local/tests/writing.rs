//! Downloads placed and replaced: always the old or the new content, whatever happens at any step.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    fs,
    io::Error as IoError,
    os::unix::fs::{MetadataExt as _, PermissionsExt, symlink},
    path::Path,
};

use common::*;
use my_drive_local::*;

fn umask() -> u32 {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|line| line.starts_with("Umask:"));
    u32::from_str_radix(line.unwrap()[6..].trim(), 8).unwrap()
}

#[test]
fn a_new_file_is_whole_with_its_time_and_the_users_permissions() {
    for openat2 in [true, false] {
        let world = World::with(openat2);
        fs::create_dir_all(world.path("a/b")).unwrap();
        let ready = world.ready("a/b", "new");
        let temp = world
            .path("a/b")
            .join(ready.record().name.as_name().as_os_str());
        assert_eq!(fs::metadata(&temp).unwrap().mode() & 0o777, 0o600);
        let placed = world.root.place(&ready, &name("x.txt")).unwrap();
        assert!(!placed.touched);
        let state = *placed.synced.state();
        assert_eq!(world.read("a/b/x.txt"), "new");
        assert_eq!(state, world.state("a/b/x.txt"));
        assert_eq!(state.mtime, TIME);
        assert_eq!(state.mode, 0o666 & !umask());
        assert_eq!(state.identity, ready.record().identity);
        assert!(!temp.exists());
        // It is placed once.
        assert!(matches!(
            world.root.place(&ready, &name("y.txt")),
            Err(Error::Changed(_))
        ));
        assert_eq!(world.names(), ["a", "a/b", "a/b/x.txt"]);
    }
}

#[test]
fn a_name_that_is_taken_is_never_replaced_by_a_new_file() {
    let world = World::new();
    world.write("x", "mine");
    symlink("nowhere", world.path("link")).unwrap();
    fs::create_dir(world.path("folder")).unwrap();
    let ready = world.ready("", "new");
    for taken in ["x", "link", "folder"] {
        assert!(matches!(
            world.root.place(&ready, &name(taken)),
            Err(Error::Occupied)
        ));
    }
    assert_eq!(world.read("x"), "mine");
    // A name taken at the last moment.
    let path = world.path("y");
    let result = at_steps(
        move |step| {
            if step == "place a new file" {
                fs::write(&path, "mine too")?;
            }
            Ok(())
        },
        || world.root.place(&ready, &name("y")),
    );
    assert!(matches!(result, Some(Err(Error::Occupied))));
    assert_eq!(world.read("y"), "mine too");
    // Another name still works: nothing was used up.
    world.root.place(&ready, &name("z")).unwrap();
    assert!(matches!(
        world
            .root
            .place(&world.ready("", "x"), &name(".my-drive-root")),
        Err(Error::Name)
    ));
}

#[test]
fn a_replaced_file_keeps_its_permissions_and_goes_to_the_trash() {
    let world = World::new();
    let path = world.path("x.sh");
    fs::write(&path, "old").unwrap();
    fs::set_permissions(&path, PermissionsExt::from_mode(0o4751)).unwrap();
    fs::hard_link(&path, world.path("other name")).unwrap();
    let ready = world.ready("", "new");
    let done = world
        .root
        .replace(&ready, &name("x.sh"), &world.state("x.sh"))
        .unwrap();
    assert_eq!(world.read("x.sh"), "new");
    let new = *done.new.synced.state();
    assert_eq!(new, world.state("x.sh"));
    assert_eq!(new.mode, 0o751, "no setuid");
    assert_eq!(new.mtime, TIME);
    assert_eq!(done.previous.as_expected, AsExpected::Yes);
    assert!(!done.attributes_lost);
    assert_eq!(
        world.read("other name"),
        "old",
        "a hard link is its own file"
    );

    let trashed = world
        .root
        .trash_displaced(&world.trash, &done.previous, &name("x.sh"))
        .unwrap();
    assert_eq!(trashed.name, "x.sh");
    assert_eq!(trashed.bytes, 3);
    assert_eq!(world.trashed(), ["old"]);
    let info = fs::read_to_string(trashed.trash.join("info/x.sh.trashinfo")).unwrap();
    let shown = format!("Path={}\n", path.display());
    assert!(info.contains(&shown), "{info}");
    assert_eq!(world.names(), ["other name", "x.sh"]);
}

fn attribute(path: &Path, name: &str) -> Option<Vec<u8>> {
    let mut value = vec![0; 4096];
    let len = rustix::fs::getxattr(path, name, &mut value).ok()?;
    value.truncate(len);
    Some(value)
}

#[test]
fn a_replaced_file_keeps_its_tags_and_access_list() {
    const ACL: &str = "system.posix_acl_access";
    let world = World::new();
    let path = world.path("x");
    let old = world.write("x", "old");
    tick();
    set_attribute(&path, "user.xdg.tags", b"holiday");
    set_attribute(&path, ACL, &access_list(0));
    assert!(!world.state("x").is_untouched(&old), "ctime moved");
    let done = world
        .root
        .replace(&world.ready("", "new"), &name("x"), &world.state("x"))
        .unwrap();
    assert!(!done.attributes_lost);
    assert_eq!(attribute(&path, "user.xdg.tags").unwrap(), b"holiday");
    assert_eq!(attribute(&path, ACL).unwrap(), access_list(0));
    assert_eq!(
        done.new.synced.state().mode,
        0o660,
        "the mask is shown as the group's"
    );
}

#[test]
fn a_new_file_follows_the_folders_default_access_list() {
    let world = World::new();
    set_attribute(&world.path(""), "system.posix_acl_default", &access_list(4));
    fs::write(world.path("by the user"), "x").unwrap();
    world
        .root
        .place(&world.ready("", "x"), &name("by us"))
        .unwrap();
    let list = |name: &str| attribute(&world.path(name), "system.posix_acl_access");
    assert!(list("by us").is_some());
    assert_eq!(list("by us"), list("by the user"));
    assert_eq!(world.state("by us").mode, world.state("by the user").mode);

    // An old file without a list gives none to the new one, which would have let others in.
    let path = world.path("private");
    fs::write(&path, "old").unwrap();
    rustix::fs::removexattr(&path, "system.posix_acl_access").unwrap();
    fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
    world
        .root
        .replace(
            &world.ready("", "new"),
            &name("private"),
            &world.state("private"),
        )
        .unwrap();
    assert_eq!(list("private"), None);
    assert_eq!(world.state("private").mode, 0o600);
}

#[test]
fn only_the_expected_file_is_replaced() {
    let world = World::new();
    let old = world.write("x", "old");
    let ready = world.ready("", "new");
    let refused = |expected: &FileState, why| {
        let error = world
            .root
            .replace(&ready, &name("x"), expected)
            .unwrap_err();
        assert!(
            matches!(error, Error::Changed(found) if found == why),
            "{error:?}"
        );
    };
    // The same size, and the old time put back: only `ctime` tells.
    tick();
    fs::write(world.path("x"), "0ld").unwrap();
    let file = fs::File::options()
        .write(true)
        .open(world.path("x"))
        .unwrap();
    let time = std::time::UNIX_EPOCH
        + std::time::Duration::new(old.mtime.sec().try_into().unwrap(), old.mtime.nsec());
    file.set_modified(time).unwrap();
    assert!(world.state("x").same_content(&old));
    refused(&old, Unexpected::Edited);
    let now = world.state("x");
    save_by_rename(&world.path("x"), "0ld");
    refused(&now, Unexpected::Other);
    fs::remove_file(world.path("x")).unwrap();
    refused(&now, Unexpected::Gone);
    symlink("elsewhere", world.path("x")).unwrap();
    refused(&now, Unexpected::Other);
}

#[test]
fn content_that_is_not_what_was_announced_is_refused() {
    let world = World::new();
    let temp = |content: &str| {
        let name = TempName::new().unwrap();
        let temp = world.root.create_temp(&rel(""), name, None).unwrap();
        temp.write_at(content.as_bytes(), 0).unwrap();
        temp
    };
    for (written, announced) in [("abc", "abd"), ("ab", "abc"), ("abcd", "abc")] {
        let temp = temp(written);
        let record = temp.record().clone();
        assert!(matches!(
            temp.finish(announced.len() as u64, Same::new(announced), None),
            Err(Error::WrongContent)
        ));
        assert!(world.root.discard_temp(&record).unwrap());
        assert!(!world.root.discard_temp(&record).unwrap());
    }
    assert_eq!(world.names(), NOTHING);
}

#[test]
fn an_interrupted_download_goes_on() {
    let world = World::new();
    let name_ = TempName::new().unwrap();
    let temp = world.root.create_temp(&rel(""), name_, Some(6)).unwrap();
    temp.write_at(b"abcXX", 0).unwrap();
    temp.sync().unwrap();
    let record = temp.record().clone();
    drop(temp);
    let temp = world.root.resume_temp(&record).unwrap();
    assert_eq!(temp.size().unwrap(), 5);
    temp.cut(3).unwrap();
    temp.write_at(b"def", 3).unwrap();
    let ready = temp.finish(6, Same::new("abcdef"), None).unwrap();
    world.root.place(&ready, &name("x")).unwrap();
    assert_eq!(world.read("x"), "abcdef");
    assert!(matches!(
        world.root.resume_temp(&record),
        Err(Error::Changed(Unexpected::Gone))
    ));
}

#[test]
fn only_our_own_temporary_files_are_removed() {
    let world = World::new();
    let old = world.write("x", "the user's");
    let ready = world.ready("", "new");
    let record = ready.record().clone();
    world.root.replace(&ready, &name("x"), &old).unwrap();
    // The temporary name leads to the user's file now.
    assert!(matches!(
        world.root.discard_temp(&record),
        Err(Error::Changed(Unexpected::Other))
    ));
    assert!(matches!(
        world.root.discard_empty_temp(&rel(""), &record.name),
        Err(Error::Changed(Unexpected::Other))
    ));
    assert!(world.all_contents().contains(&"the user's".to_owned()));
    // One whose identity was never recorded is removed only when empty.
    let empty = TempName::new().unwrap();
    world
        .root
        .create_temp(&rel(""), empty.clone(), None)
        .unwrap();
    assert!(world.root.discard_empty_temp(&rel(""), &empty).unwrap());
}

/// The whole of a replacement as the engine does it; whether it was done.
fn replace_x(world: &World, expected: &FileState) -> Result<Replaced, Error> {
    let ready = world.try_ready("", "new")?;
    let done = world.root.replace(&ready, &name("x"), expected)?;
    if done.previous.as_expected == AsExpected::Yes {
        world
            .root
            .trash_displaced(&world.trash, &done.previous, &name("x"))?;
    } else {
        world
            .root
            .keep_displaced(&done.previous, &name("x (conflict)"))?;
    }
    Ok(done)
}

/// The base may hold only what is under the name as my-drive wrote it: whatever else is there has
/// to look different, or the user's edit would never be uploaded.
fn expect_the_edit_is_seen(world: &World, new: &Placed, place: &str) {
    let base = new.synced.state();
    let now = world.root.look(&rel("x")).unwrap();
    let looks_synced =
        now.is_some_and(|item| item.as_file().is_some_and(|now| now.same_content(base)));
    let is_new = looks_synced && fs::read(world.path("x")).unwrap() == b"new";
    assert_eq!(looks_synced, is_new, "{place}: {new:?}");
    assert_eq!((base.size, base.mtime), (3, TIME), "{place}");
}

#[test]
fn an_edit_at_any_moment_of_a_replacement_is_never_lost() {
    let steps = {
        let world = World::new();
        let old = world.write("x", "old");
        count_steps(|| drop(replace_x(&world, &old).unwrap()))
    };
    assert!(steps > 10, "{steps}");
    let (mut touched, mut displaced) = (0, 0);
    for how in EDITS {
        for at in 0..steps {
            let world = World::new();
            let old = world.write("x", "old");
            let path = world.path("x");
            let result = at_steps(
                once_at(at, move || {
                    let path = path.clone();
                    another_program(move || edit(&path, how));
                    Ok(())
                }),
                || replace_x(&world, &old),
            )
            .unwrap();
            let all = world.all_contents();
            let kept = |content: &str| all.iter().any(|found| found == content);
            let place = format!("{how} at step {at}: {all:?} {:?}", world.names());
            match how {
                "write" | "save" | "folder" => assert!(kept("edit"), "{place}"),
                "append" => assert!(kept("old edit") || kept("new edit"), "{place}"),
                "delete" => {}
                "link" => assert!(
                    walk(world.root.path()).iter().any(|path| path.is_symlink()),
                    "{place}"
                ),
                _ => unreachable!(),
            }
            // Nor does it end in the trash, where nobody looks for it.
            let trashed = world.trashed();
            assert!(!trashed.iter().any(|text| text.contains("edit")), "{place}");
            match result {
                Ok(done) => {
                    expect_the_edit_is_seen(&world, &done.new, &place);
                    touched += u32::from(done.new.touched);
                    displaced += u32::from(done.previous.as_expected == AsExpected::No);
                }
                Err(Error::Changed(_) | Error::InUse | Error::Denied { .. }) => {}
                Err(error) => panic!("{place}: {error:?}"),
            }
        }
    }
    assert!(touched > 0 && displaced > 0, "{touched} {displaced}");
}

#[test]
fn an_edit_at_any_moment_of_a_placing_is_seen_by_the_next_scan() {
    let mut touched = 0;
    for how in EDITS {
        for at in 0.. {
            let world = World::new();
            let ready = world.ready("", "new");
            let path = world.path("x");
            let (reached, reach) = flag();
            let hook = once_at(at, move || {
                reach.set(true);
                // Before it is placed there is nothing to edit.
                if path.exists() {
                    edit(&path, how);
                }
                Ok(())
            });
            let placed = at_steps(hook, || world.root.place(&ready, &name("x")));
            if !reached.get() {
                break;
            }
            let placed = placed.unwrap().unwrap();
            expect_the_edit_is_seen(&world, &placed, &format!("{how} at {at}"));
            touched += u32::from(placed.touched);
        }
    }
    assert!(touched >= 6, "{touched}");
}

/// Another file that took the name is not ours, even when nothing but its inode differs.
#[test]
fn a_file_of_the_same_size_and_time_is_not_taken_for_the_placed_one() {
    let world = World::new();
    let ready = world.ready("", "new");
    let path = world.path("x");
    let hook = move |step: &'static str| {
        if step == "look at the placed file" {
            save_by_rename(&path, "wen");
            let time = std::time::Duration::new(TIME.sec().unsigned_abs(), TIME.nsec());
            let file = fs::File::options().write(true).open(&path)?;
            file.set_modified(std::time::UNIX_EPOCH + time)?;
        }
        Ok(())
    };
    let placed = at_steps(hook, || world.root.place(&ready, &name("x")))
        .unwrap()
        .unwrap();
    assert!(placed.touched);
    let base = placed.synced.state();
    let now = world.state("x");
    assert_eq!((now.size, now.mtime), (base.size, base.mtime));
    assert_ne!(now.identity, base.identity);
    assert_eq!(base.identity, ready.record().identity);
}

/// A save between the last look and the exchange goes out with the old file: it must not lie in the
/// trash without a word.
#[test]
fn only_what_is_certainly_as_expected_goes_to_the_trash() {
    for how in ["save", "write", "append"] {
        let world = World::new();
        let old = world.write("x", "old");
        let ready = world.ready("", "new");
        let path = world.path("x");
        let hook = move |step: &'static str| {
            if step == "exchange the files" {
                let path = path.clone();
                another_program(move || edit(&path, how));
            }
            Ok(())
        };
        let done = at_steps(hook, || world.root.replace(&ready, &name("x"), &old));
        let previous = done.unwrap().unwrap().previous;
        assert_eq!(previous.as_expected, AsExpected::No, "{how}");
        let recovered = world.root.recover(ready.record(), &name("x"), None);
        let Recovered::Exchanged {
            previous: unknown, ..
        } = recovered.unwrap()
        else {
            panic!("not exchanged")
        };
        assert_eq!(unknown.as_expected, AsExpected::Unknown);
        for displaced in [&previous, &unknown] {
            let result = world
                .root
                .trash_displaced(&world.trash, displaced, &name("x"));
            assert!(
                matches!(result, Err(Error::Changed(Unexpected::Edited))),
                "{how}: {result:?}"
            );
            assert_eq!(world.trashed(), NOTHING);
        }
        world
            .root
            .keep_displaced(&previous, &name("x (conflict)"))
            .unwrap();
        assert!(world.read("x (conflict)").contains("edit"), "{how}");
        assert_eq!(world.read("x"), "new");
    }
}

/// my-drive itself is no program that writes to the file it placed, however long it keeps what it
/// knows of it.
#[test]
fn a_file_just_placed_can_be_trashed_and_replaced() {
    let world = World::new();
    let first = world.ready("", "first");
    let placed = world.root.place(&first, &name("x")).unwrap();
    let second = world.ready("", "second");
    let done = world
        .root
        .replace(&second, &name("x"), placed.synced.state())
        .unwrap();
    assert_eq!(done.previous.as_expected, AsExpected::Yes);
    world
        .root
        .trash_displaced(&world.trash, &done.previous, &name("x"))
        .unwrap();
    world
        .root
        .trash_file(&world.trash, &rel("x"), done.new.synced.state())
        .unwrap();
    drop((first, second));
    let mut trashed = world.trashed();
    trashed.sort();
    assert_eq!(trashed, ["first", "second"]);
}

#[test]
fn a_file_a_program_has_open_for_writing_is_not_replaced() {
    use std::io::Write as _;
    let world = World::new();
    let old = world.write("x", "old");
    let append = || fs::OpenOptions::new().append(true).open(world.path("x"));
    let mut writer = append().unwrap();
    assert!(matches!(replace_x(&world, &old), Err(Error::InUse)));
    writer.write_all(b" and more").unwrap();
    assert_eq!(world.read("x"), "old and more");
    assert_eq!(world.trashed(), NOTHING);
    // A reader is no reason to wait, and neither is a writer that is done.
    drop(writer);
    let _reader = fs::File::open(world.path("x")).unwrap();
    replace_x(&world, &world.state("x")).unwrap();
    assert_eq!(world.read("x"), "new");
    assert_eq!(world.trashed(), ["old and more"]);
}

#[test]
fn a_program_that_opens_the_file_at_the_last_moment_keeps_its_version() {
    use std::io::Write as _;
    let world = World::new();
    let old = world.write("x", "old");
    let path = world.path("x");
    let done = at_steps(
        move |step| {
            if step == "exchange the files" {
                let path = path.clone();
                // Waits for the lease with the old file in its hands.
                another_program(move || {
                    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
                    file.write_all(b" and more").unwrap();
                });
            }
            Ok(())
        },
        || replace_x(&world, &old),
    )
    .unwrap()
    .unwrap();
    assert_eq!(done.previous.as_expected, AsExpected::No);
    assert_eq!(world.read("x"), "new");
    assert_eq!(world.read("x (conflict)"), "old and more");
    assert_eq!(world.trashed(), NOTHING);
}

/// Where no lease can be had, a program that has the file open is not noticed: what it saves is in
/// the trash.
#[test]
fn without_a_lease_what_is_saved_late_is_in_the_trash() {
    use std::io::Write as _;
    let world = World::new();
    world.write("x", "old");
    let mode = |path: &Path, mode| {
        fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
    };
    let mut writer = fs::OpenOptions::new()
        .append(true)
        .open(world.path("x"))
        .unwrap();
    // It cannot be opened for reading, which a lease needs.
    mode(&world.path("x"), 0o200);
    let ready = world.ready("", "new");
    let old = world.state("x");
    let done = world.root.replace(&ready, &name("x"), &old).unwrap();
    let trashed = world
        .root
        .trash_displaced(&world.trash, &done.previous, &name("x"))
        .unwrap();
    writer.write_all(b" and more").unwrap();
    mode(&trashed.trash.join("files/x"), 0o600);
    assert_eq!(world.trashed(), ["old and more"]);
}

/// Replaces `x` as the engine does it, with a crash at step `at`; what it had recorded by then: the
/// name before the file, the identity before its content, the seal before its name.
fn crash_while_replacing(
    world: &World,
    old: &FileState,
    at: usize,
) -> (Option<TempName>, Option<TempRecord>) {
    let journal = std::rc::Rc::new(std::cell::RefCell::new((None, None)));
    let record = std::rc::Rc::clone(&journal);
    at_steps(once_at(at, || crash()), || {
        let temp = TempName::new().unwrap();
        record.borrow_mut().0 = Some(temp.clone());
        let temp = world.root.create_temp(&rel(""), temp, Some(3)).unwrap();
        record.borrow_mut().1 = Some(temp.record().clone());
        temp.write_at(b"new", 0).unwrap();
        let ready = temp.finish(3, Same::new("new"), Some(TIME)).unwrap();
        record.borrow_mut().1 = Some(ready.record().clone());
        let done = world.root.replace(&ready, &name("x"), old).unwrap();
        world
            .root
            .trash_displaced(&world.trash, &done.previous, &name("x"))
            .unwrap();
    });
    journal.take()
}

fn steps_of_replacing() -> usize {
    let world = World::new();
    let old = world.write("x", "old");
    count_steps(|| drop(replace_x(&world, &old).unwrap()))
}

#[test]
fn a_crash_at_any_step_leaves_the_old_or_the_new_file_and_can_be_finished() {
    let mut outcomes = [0; 4];
    for at in 0..steps_of_replacing() {
        let world = World::new();
        let old = world.write("x", "old");
        let journal = crash_while_replacing(&world, &old, at);
        let shown = world.read("x");
        assert!(shown == "old" || shown == "new", "step {at}: {shown}");
        assert!(
            world.all_contents().contains(&"old".to_owned()),
            "step {at}"
        );

        // The next start.
        let root = SyncRoot::open(world.root.path(), world.root.record()).unwrap();
        match journal {
            (None, _) => unreachable!("recorded first"),
            (Some(temp), None) => {
                root.discard_empty_temp(&rel(""), &temp).unwrap();
                outcomes[0] += 1;
            }
            (_, Some(record)) => match root.recover(&record, &name("x"), Some(&old)).unwrap() {
                Recovered::NotPlaced(_) => {
                    assert_eq!(shown, "old");
                    assert!(root.discard_temp(&record).unwrap());
                    outcomes[1] += 1;
                }
                Recovered::Exchanged { new, previous } => {
                    assert_eq!(shown, "new");
                    let new = new.unwrap();
                    assert!(!new.touched);
                    assert_eq!(*new.synced.state(), world.state("x"));
                    assert_eq!(previous.as_expected, AsExpected::Yes);
                    assert!(previous.item.as_file().unwrap().same_content(&old));
                    root.trash_displaced(&world.trash, &previous, &name("x"))
                        .unwrap();
                    outcomes[2] += 1;
                }
                Recovered::Placed(synced) => {
                    assert_eq!(shown, "new");
                    assert_eq!(*synced.state(), world.state("x"));
                    outcomes[3] += 1;
                }
                other => panic!("step {at}: {other:?}"),
            },
        }
        assert_eq!(world.names(), ["x"], "step {at}");
        if shown == "new" {
            assert_eq!(world.trashed(), ["old"], "step {at}");
        }
    }
    assert!(outcomes.iter().all(|count| *count > 0), "{outcomes:?}");
}

/// The computer stops, starts again, and the user edits the file before my-drive gets to it.
#[test]
fn an_edit_between_a_crash_and_the_next_start_is_never_lost() {
    let mut outcomes = [0; 4];
    for how in EDITS {
        for at in 0..steps_of_replacing() {
            let world = World::new();
            let old = world.write("x", "old");
            let (Some(_), Some(record)) = crash_while_replacing(&world, &old, at) else {
                continue;
            };
            tick();
            edit(&world.path("x"), how);
            let place = format!("{how} at {at}");
            let root = SyncRoot::open(world.root.path(), world.root.record()).unwrap();
            match root.recover(&record, &name("x"), Some(&old)).unwrap() {
                Recovered::NotPlaced(_) => {
                    assert!(root.discard_temp(&record).unwrap());
                    outcomes[0] += 1;
                }
                Recovered::Exchanged { new, previous } => {
                    if let Some(new) = new {
                        assert!(new.touched);
                        expect_the_edit_is_seen(&world, &new, &place);
                    }
                    assert!(matches!(
                        root.discard_temp(&record),
                        Err(Error::Changed(Unexpected::Other))
                    ));
                    root.keep_displaced(&previous, &name("x (old)")).unwrap();
                    outcomes[1] += 1;
                }
                Recovered::PlacedThenEdited(synced) => {
                    let new = Placed {
                        synced: synced.unwrap(),
                        touched: true,
                    };
                    expect_the_edit_is_seen(&world, &new, &place);
                    outcomes[2] += 1;
                }
                Recovered::NotFound => {
                    assert_ne!(how, "write");
                    outcomes[3] += 1;
                }
                other @ Recovered::Placed(_) => panic!("{place}: {other:?}"),
            }
            let all = world.all_contents();
            assert!(
                all.contains(&"old".to_owned()) || at < 12,
                "{place}: {all:?}"
            );
            match how {
                "delete" => {}
                "link" => assert!(world.path("x").is_symlink(), "{place}"),
                _ => assert!(all.iter().any(|text| text.contains("edit")), "{place}"),
            }
        }
    }
    assert!(outcomes.iter().all(|count| *count > 0), "{outcomes:?}");
}

#[test]
fn a_placed_file_whose_seal_was_not_recorded_says_nothing_about_its_content() {
    let world = World::new();
    let ready = world.ready("", "new");
    let unsealed = TempRecord {
        sealed: None,
        ..ready.record().clone()
    };
    world.root.place(&ready, &name("x")).unwrap();
    let recovered = world.root.recover(&unsealed, &name("x"), None).unwrap();
    assert_eq!(recovered, Recovered::PlacedThenEdited(None));
}

#[test]
fn what_was_not_sealed_was_never_exchanged() {
    let world = World::new();
    let old = world.write("x", "the user's");
    let temp = world
        .root
        .create_temp(&rel(""), TempName::new().unwrap(), None)
        .unwrap();
    let record = temp.record().clone();
    let hidden = world.path("").join(record.name.as_name().as_os_str());
    // Something else has taken the temporary name.
    save_by_rename(&hidden, "somebody's");
    let recover = || world.root.recover(&record, &name("x"), Some(&old)).unwrap();
    assert_eq!(recover(), Recovered::NotFound);
    assert!(world.root.discard_temp(&record).is_err());
    assert_eq!(fs::read(hidden).unwrap(), b"somebody's");
    assert_eq!(world.state("x"), old);
}

#[test]
fn a_failure_at_any_step_keeps_its_promise() {
    use rustix::io::Errno;
    for errno in [Errno::NOSPC, Errno::ACCESS, Errno::ROFS, Errno::IO] {
        let mut at = 0;
        loop {
            let world = World::new();
            let old = world.write("x", "old");
            let ready = world.ready("", "new");
            let result = at_steps(once_at(at, move || Err(IoError::from(errno))), || {
                world.root.replace(&ready, &name("x"), &old)
            });
            match result.unwrap() {
                // Every step was reached without the failure.
                Ok(_) => break,
                Err(Error::Io { .. }) => {
                    let found = world
                        .root
                        .recover(ready.record(), &name("x"), None)
                        .unwrap();
                    let expected = match found {
                        Recovered::NotPlaced(_) => "old",
                        Recovered::Exchanged { .. } => "new",
                        other => panic!("{other:?}"),
                    };
                    assert_eq!(world.read("x"), expected);
                }
                Err(_) => {
                    assert_eq!(world.read("x"), "old", "{errno:?} at {at}");
                    assert_eq!(world.state("x"), old);
                    // And it can be tried again.
                    world.root.replace(&ready, &name("x"), &old).unwrap();
                    assert_eq!(world.read("x"), "new");
                }
            }
            assert!(world.all_contents().contains(&"old".to_owned()));
            at += 1;
        }
        assert!(at > 5, "{at}");
    }
}

#[test]
fn a_replaced_file_the_trash_refuses_is_kept_beside_the_new_one() {
    let world = World::new();
    let old = world.write("x", "old");
    let ready = world.ready("", "new");
    let done = world.root.replace(&ready, &name("x"), &old).unwrap();
    let share = world.dir.path().join("home/.local/share");
    fs::create_dir_all(&share).unwrap();
    fs::write(share.join("Trash"), "no folder").unwrap();
    assert!(
        world
            .root
            .trash_displaced(&world.trash, &done.previous, &name("x"))
            .is_err()
    );
    let kept = world
        .root
        .keep_displaced(&done.previous, &name("x (old)"))
        .unwrap();
    assert!(kept.as_expected);
    assert_eq!(kept.item, Item::File(world.state("x (old)")));
    assert_eq!(world.read("x"), "new");
    assert_eq!(world.read("x (old)"), "old");
    // Nothing is left that could be removed.
    assert!(!world.root.discard_temp(ready.record()).unwrap());
}

#[test]
fn an_edit_of_a_displaced_file_is_told() {
    for how in ["write", "append"] {
        let world = World::new();
        let old = world.write("x", "old");
        let ready = world.ready("", "new");
        let done = world.root.replace(&ready, &name("x"), &old).unwrap();
        let hidden = world
            .path("")
            .join(done.previous.name.as_name().as_os_str());
        edit(&hidden, how);
        let trashed = world
            .root
            .trash_displaced(&world.trash, &done.previous, &name("x"));
        assert!(matches!(trashed, Err(Error::Changed(Unexpected::Edited))));
        assert_eq!(world.trashed(), NOTHING);
        let kept = world
            .root
            .keep_displaced(&done.previous, &name("x (conflict)"))
            .unwrap();
        assert!(!kept.as_expected);
        assert!(world.read("x (conflict)").contains("edit"));
    }
}

#[test]
fn a_checked_file_somebody_wrote_to_is_neither_placed_nor_removed() {
    let world = World::new();
    let ready = world.ready("", "new");
    let hidden = world
        .path("")
        .join(ready.record().name.as_name().as_os_str());
    fs::write(&hidden, "edit").unwrap();
    let edited = |error| {
        assert!(
            matches!(error, Error::Changed(Unexpected::Edited)),
            "{error:?}"
        );
    };
    edited(world.root.place(&ready, &name("x")).unwrap_err());
    edited(world.root.discard_temp(ready.record()).unwrap_err());
    assert!(world.all_contents().contains(&"edit".to_owned()));
}

#[test]
fn a_displaced_file_is_found_when_the_user_moved_its_folder() {
    let world = World::new();
    fs::create_dir(world.path("a")).unwrap();
    let old = world.write("a/x", "old");
    let ready = world.ready("a", "new");
    let record = ready.record().clone();
    let done = world.root.replace(&ready, &name("x"), &old).unwrap();
    fs::rename(world.path("a"), world.path("b")).unwrap();
    let recover = |record: &TempRecord| world.root.recover(record, &name("x"), Some(&old));
    let gone = |result: Result<(), Error>| {
        assert!(
            matches!(result, Err(Error::Changed(Unexpected::Gone))),
            "{result:?}"
        );
    };
    let trash = |displaced: &Displaced| {
        world
            .root
            .trash_displaced(&world.trash, displaced, &name("x"))
            .map(drop)
    };
    // Also when there is another folder of the old name by now.
    for again in [false, true] {
        if again {
            fs::create_dir(world.path("a")).unwrap();
        }
        gone(trash(&done.previous));
        gone(
            world
                .root
                .keep_displaced(&done.previous, &name("y"))
                .map(drop),
        );
        gone(world.root.discard_temp(&record).map(drop));
        assert_eq!(recover(&record).unwrap(), Recovered::NotFound);
    }
    let (seen, scanned) = world.scanned("");
    assert!(!scanned.closes(&record), "it is still there");
    let met: Vec<_> = seen
        .skipped
        .iter()
        .filter(|(_, reason)| **reason == SkipReason::Temporary)
        .map(|(path, _)| rel(path).split().unwrap())
        .collect();
    let [(folder, hidden)] = &met[..] else {
        panic!("{met:?}")
    };
    assert_eq!(hidden, record.name.as_name());
    let found = world.root.found_temp(&record, folder).unwrap();
    let Recovered::Exchanged { new, previous } = recover(&found).unwrap() else {
        panic!("not exchanged")
    };
    assert!(!new.unwrap().touched);
    assert_eq!(previous.as_expected, AsExpected::Yes);
    trash(&previous).unwrap();
    assert_eq!(world.trashed(), ["old"]);
    assert_eq!(world.names(), ["a", "b", "b/x"]);
    assert!(world.scanned("").1.closes(&record));
    assert!(
        !world.scanned("b").1.closes(&record),
        "a part proves nothing"
    );
}

#[test]
fn a_folder_swapped_for_a_link_receives_nothing() {
    for openat2 in [true, false] {
        let world = World::with(openat2);
        let outside = world.dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::create_dir_all(world.path("a/b")).unwrap();
        let ready = world.ready("a/b", "new");
        fs::rename(world.path("a"), world.path("moved")).unwrap();
        fs::create_dir(outside.join("b")).unwrap();
        symlink(&outside, world.path("a")).unwrap();
        assert!(matches!(
            world.root.place(&ready, &name("x")),
            Err(Error::NotAFolder)
        ));
        assert!(matches!(
            world
                .root
                .create_temp(&rel("a/b"), TempName::new().unwrap(), None),
            Err(Error::NotAFolder)
        ));
        assert!(matches!(
            world.root.create_folder(&rel("a"), &name("x")),
            Err(Error::NotAFolder)
        ));
        assert_eq!(walk(&outside), [outside.join("b")]);
    }
}

#[test]
fn a_folder_that_cannot_be_written_to_is_reported() {
    let world = World::new();
    fs::create_dir(world.path("a")).unwrap();
    let old = world.write("a/x", "old");
    let ready = world.ready("a", "new");
    let mode = |mode| {
        fs::set_permissions(world.path("a"), PermissionsExt::from_mode(mode)).unwrap();
    };
    mode(0o500);
    let denied = |error| assert!(matches!(error, Error::Denied { .. }), "{error:?}");
    denied(world.root.replace(&ready, &name("x"), &old).unwrap_err());
    denied(world.root.place(&ready, &name("y")).unwrap_err());
    denied(world.try_ready("a", "z").unwrap_err());
    denied(world.root.create_folder(&rel("a"), &name("f")).unwrap_err());
    denied(
        world
            .root
            .trash_file(&world.trash, &rel("a/x"), &old)
            .unwrap_err(),
    );
    denied(
        world
            .root
            .rename(&rel("a/x"), &Expected::File(old), &rel(""), &name("x"))
            .unwrap_err(),
    );
    assert_eq!(world.trashed(), NOTHING);
    let info = world.dir.path().join("home/.local/share/Trash/info");
    assert_eq!(walk(&info), Vec::<std::path::PathBuf>::new());
    // Writable but not readable: everything works all the same.
    mode(0o300);
    let old = world.state("a/x");
    world.root.replace(&ready, &name("x"), &old).unwrap();
    mode(0o700);
    assert_eq!(world.read("a/x"), "new");
}

#[test]
fn a_file_too_large_for_the_disk_is_refused_before_it_is_downloaded() {
    let world = World::new();
    let name = TempName::new().unwrap();
    assert!(matches!(
        world.root.create_temp(&rel(""), name, Some(u64::MAX / 2)),
        Err(Error::NoSpace)
    ));
    assert_eq!(world.names(), NOTHING);
}
