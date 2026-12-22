//! A scan tells everything that is there, and never lets something unread pass for absent.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    ops::ControlFlow,
    os::unix::{
        ffi::OsStrExt as _,
        fs::{MetadataExt as _, PermissionsExt, symlink},
        net::UnixListener,
    },
    path::Path,
};

use common::*;
use my_drive_local::*;
use proptest::prelude::*;

#[test]
fn everything_is_told_once_with_what_it_is() {
    for openat2 in [true, false] {
        let world = World::with(openat2);
        fs::create_dir_all(world.path("a/b")).unwrap();
        fs::write(world.path("a/b/x"), "content").unwrap();
        fs::hard_link(world.path("a/b/x"), world.path("a/y")).unwrap();
        symlink("/etc/passwd", world.path("link")).unwrap();
        symlink("/etc", world.path("a/folder link")).unwrap();
        let _socket = UnixListener::bind(world.path("s")).unwrap();
        fs::write(world.path(".my-drive-tmp-0"), "").unwrap();
        fs::create_dir(world.path(".Trash-1000")).unwrap();
        fs::write(world.path(".Trash-1000/x"), "").unwrap();
        fs::write(world.path("a/.my-drive-root"), "of a copied root").unwrap();
        fs::write(world.path("a").join(OsStr::from_bytes(b"\xff")), "").unwrap();
        let (seen, summary) = world.scan("", ScanOptions::default());
        assert_eq!(
            seen.files.keys().collect::<Vec<_>>(),
            ["a/b/x", "a/y", "a/\u{fffd}"]
        );
        assert_eq!(seen.folders.keys().collect::<Vec<_>>(), ["", "a", "a/b"]);
        assert_eq!(
            seen.skipped
                .iter()
                .map(|(k, v)| (k.as_str(), *v))
                .collect::<Vec<_>>(),
            [
                (".Trash-1000", SkipReason::System),
                (".my-drive-tmp-0", SkipReason::Temporary),
                ("a/.my-drive-root", SkipReason::Marker),
                ("a/folder link", SkipReason::Link),
                ("link", SkipReason::Link),
                ("s", SkipReason::Special),
            ]
        );
        assert!(seen.ends.values().all(|end| *end == Reading::Complete));
        assert_eq!(seen.ends.len(), 3);
        assert!(summary.is_complete());
        assert_eq!((summary.files, summary.folders, summary.skipped), (3, 2, 6));

        let (x, y) = (seen.files["a/b/x"], seen.files["a/y"]);
        assert_eq!(x, y, "one inode, two names");
        assert_eq!((x.size, x.links), (7, 2));
        let real = fs::metadata(world.path("a/y")).unwrap();
        assert_eq!(x.identity.inode, real.ino());
        assert_eq!(
            (x.mtime.sec(), i64::from(x.mtime.nsec())),
            (real.mtime(), real.mtime_nsec())
        );
        assert_eq!(x.identity.fs_id, world.root.record().identity.fs_id);

        // From a folder further down, the paths are still the root's.
        let (part, _) = world.scan("a/b", ScanOptions::default());
        assert_eq!(part.files.keys().collect::<Vec<_>>(), ["a/b/x"]);
        assert!(matches!(
            world
                .root
                .scan(&rel("link"), ScanOptions::default(), &mut |_| panic!()),
            Err(Error::NotAFolder)
        ));
    }
}

#[test]
fn what_cannot_be_read_is_told_as_unreadable() {
    let world = World::new();
    for folder in ["no entry", "no names", "open"] {
        fs::create_dir(world.path(folder)).unwrap();
        fs::write(world.path(folder).join("x"), "").unwrap();
        fs::create_dir(world.path(folder).join("sub")).unwrap();
    }
    let mode = |path: &str, mode| {
        fs::set_permissions(world.path(path), PermissionsExt::from_mode(mode)).unwrap();
    };
    mode("no names", 0o300);
    // Nothing in it can be reached.
    mode("no entry", 0o600);
    let (seen, summary) = world.scan("", ScanOptions::default());
    mode("no names", 0o700);
    mode("no entry", 0o700);
    let denied = Reading::Unreadable(Unreadable::Denied);
    assert!(seen.folders.contains_key("no names"));
    assert_eq!(seen.ends["no names"], denied);
    assert!(seen.folders.contains_key("no entry"));
    assert_eq!(seen.ends["no entry"], denied);
    assert_eq!(seen.ends["open"], Reading::Complete);
    assert_eq!(seen.ends[""], Reading::Complete);
    assert_eq!(seen.files.keys().collect::<Vec<_>>(), ["open/x"]);
    assert_eq!(summary.unreadable, 2);
    assert!(!summary.is_complete());
}

/// An identity that can be sorted.
type Who = (u64, Option<Timestamp>);

fn who(identity: Identity) -> Who {
    (identity.inode, identity.birth)
}

/// Everything a scan told, by path, with who it is.
fn told(seen: &Seen) -> BTreeSet<(String, Who)> {
    let files = seen.files.iter().map(|(k, v)| (k.clone(), who(v.identity)));
    let folders = seen
        .folders
        .iter()
        .map(|(k, v)| (k.clone(), who(v.identity)));
    files
        .chain(folders)
        .filter(|(path, _)| !path.is_empty())
        .collect()
}

/// The same, as it is on the disk now.
fn on_disk(world: &World) -> BTreeSet<(String, Who)> {
    let look = |path: &String| who(world.root.look(&rel(path)).unwrap().unwrap().identity());
    let names = world.names().into_iter();
    names.map(|path| (path.clone(), look(&path))).collect()
}

/// A change by another program at every step of a scan, from the folder read first into the one
/// read last, back, and within one. A scan that says it is settled told everything as it was
/// before the change or after it, in every folder; and what counts as absent is nowhere.
#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one table of changes and what must hold after each"
)]
fn a_change_at_any_moment_of_a_scan_is_told_or_noticed() {
    type Change = fn(&Path);
    fn mv(root: &Path, from: &str, to: &str) {
        fs::rename(root.join(from), root.join(to)).unwrap();
    }
    let changes: [(&str, Change); 11] = [
        ("new", |root| fs::write(root.join("a/new"), "").unwrap()),
        ("gone", |root| fs::remove_file(root.join("a/x")).unwrap()),
        ("renamed", |root| mv(root, "a/x", "a/z")),
        ("moved up", |root| mv(root, "b/y", "y")),
        ("moved down", |root| mv(root, "top", "b/top")),
        ("moved to a folder read before", |root| {
            mv(root, "b/y", "a/y");
        }),
        ("moved to a folder read later", |root| {
            mv(root, "a/x", "b/x");
        }),
        ("folder moved to one read before", |root| {
            mv(root, "b/sub", "a/sub");
        }),
        ("folder moved to one read later", |root| {
            mv(root, "a", "b/a");
        }),
        ("replaced", |root| save_by_rename(&root.join("a/x"), "")),
        ("subfolder gone", |root| {
            fs::remove_dir_all(root.join("b/sub")).unwrap();
        }),
    ];
    let mut settled = 0;
    for (what, change) in changes {
        let (mut noticed, mut all_complete) = (0, 0);
        for at in 0.. {
            let world = World::new();
            fs::create_dir_all(world.path("a")).unwrap();
            fs::create_dir_all(world.path("b/sub")).unwrap();
            for file in ["top", "a/x", "b/y", "b/sub/z"] {
                fs::write(world.path(file), file).unwrap();
            }
            let before = on_disk(&world);
            let path = world.root.path().to_owned();
            let (done, does) = flag();
            let hook = once_at(at, move || {
                change(&path);
                does.set(true);
                Ok(())
            });
            let (seen, scanned) = at_steps(hook, || world.scanned("")).unwrap();
            if !done.get() {
                break;
            }
            let now = on_disk(&world);
            let place = format!("{what} at {at}");
            // Moved items are asked for too, as by a caller that has forgotten to look for them.
            let not_there = |told: &BTreeSet<(String, Who)>| {
                let not_told = before.difference(told);
                let not_told = not_told.map(|(path, (inode, birth))| {
                    let identity = Identity {
                        fs_id: world.root.record().identity.fs_id,
                        inode: *inode,
                        birth: *birth,
                    };
                    missing(path, identity)
                });
                not_told.collect::<Vec<_>>()
            };
            let settled_at_last = |mut seen: Seen, scanned: Scanned| {
                let scanned = world.scan_again(&mut seen, scanned);
                assert!(scanned.is_settled(), "{place}");
                // The same as a scan from the beginning.
                let (fresh, whole) = world.scanned("");
                assert_eq!(seen, fresh, "{place}");
                assert_eq!(scanned.summary(), whole.summary(), "{place}");
                let told = told(&seen);
                assert_eq!(told, now, "{place}");
                let absent = world.root.absent(&scanned, not_there(&told)).unwrap();
                let gone = |(_, who): &&(String, Who)| !told.iter().any(|(_, now)| now == who);
                let gone: Vec<_> = before.iter().filter(gone).map(|(path, _)| path).collect();
                assert_eq!(paths(&absent), gone, "{place}");
            };
            let told = told(&seen);
            if scanned.is_settled() {
                settled += 1;
                assert!(told == before || told == now, "{place}: {told:?}");
                let absent = world.root.absent(&scanned, not_there(&told)).unwrap();
                for absent in &absent {
                    let path = absent.path().as_path().to_str().unwrap();
                    let item = who(*absent.identity());
                    assert!(before.contains(&(path.to_owned(), item)), "{place}: {path}");
                    assert_eq!(absent.instead().is_some(), world.path(path).exists());
                    let is_somewhere = now.iter().any(|(_, now)| *now == item);
                    assert!(!is_somewhere, "{place}: {path} was moved");
                }
            } else {
                noticed += 1;
                all_complete += u32::from(scanned.summary().is_complete());
                assert!(
                    matches!(
                        world.root.absent(&scanned, not_there(&told)),
                        Err(NoAbsence::Unsettled)
                    ),
                    "{place}"
                );
                settled_at_last(seen, scanned);
            }
        }
        assert!(noticed > 0, "{what}");
        if what == "moved to a folder read before" {
            assert!(all_complete > 0, "every folder by itself looks complete");
        }
    }
    assert!(settled > 10, "{settled}");
}

fn paths(absent: &[Absent]) -> Vec<&str> {
    absent
        .iter()
        .map(|absent| absent.path().as_path().to_str().unwrap())
        .collect()
}

#[test]
fn only_what_is_certainly_gone_is_absent() {
    let world = World::new();
    fs::create_dir_all(world.path("open")).unwrap();
    fs::create_dir_all(world.path("closed")).unwrap();
    fs::create_dir(world.dir.path().join("elsewhere")).unwrap();
    symlink(world.dir.path().join("elsewhere"), world.path("linked")).unwrap();
    fs::write(world.path("was a folder"), "").unwrap();
    fs::write(world.path("open/there"), "").unwrap();
    let base = [
        "open/gone",
        "open/there",
        "gone/x",
        "gone/deep/er",
        "closed/x",
        "closed/sub/x",
        "linked",
        "linked/x",
        "was a folder",
        "was a folder/x",
    ];
    let there = world.state("open/there").identity;
    let file = world.state("was a folder").identity;
    let ask = |scanned: &Scanned| {
        let base = base.map(|path| {
            let identity = match path {
                "open/there" => there,
                "was a folder" => file,
                _ => NOBODY,
            };
            missing(path, identity)
        });
        world.root.absent(scanned, base)
    };
    let mode = |mode| {
        fs::set_permissions(world.path("closed"), PermissionsExt::from_mode(mode)).unwrap();
    };
    mode(0o300);
    let (_, scanned) = world.scanned("");
    // What is missing may be in the folder that could not be read.
    let absent = ask(&scanned);
    mode(0o700);
    assert!(matches!(absent, Err(NoAbsence::Unread)), "{absent:?}");
    let (_, scanned) = world.scanned("");
    mode(0o000);
    let absent = ask(&scanned);
    mode(0o700);
    // One that can only not be looked into now proves nothing about what was in it.
    let absent = absent.unwrap();
    assert_eq!(
        paths(&absent),
        ["open/gone", "gone/x", "gone/deep/er", "was a folder/x"]
    );
    // It came back after the scan.
    let gone = &absent[0];
    assert!(world.root.still_absent(gone).unwrap());
    fs::write(world.path("open/gone"), "").unwrap();
    assert!(!world.root.still_absent(gone).unwrap());
    let (_, scanned) = world.scanned("");
    assert!(!paths(&ask(&scanned).unwrap()).contains(&"open/there"));

    // A part of the root proves nothing.
    let (_, part) = world.scanned("open");
    assert!(matches!(ask(&part), Err(NoAbsence::Partial)));
    // Nor does a root that is not there, before or after.
    let marker = world.path(".my-drive-root");
    let text = fs::read(&marker).unwrap();
    fs::remove_file(&marker).unwrap();
    let unmarked = |result| {
        assert!(matches!(
            result,
            Err(NoAbsence::Root(RootProblem::Unmarked))
        ));
    };
    unmarked(ask(&scanned));
    let (_, without) = world.scanned("");
    unmarked(ask(&without));
    assert!(world.root.still_absent(gone).is_err());
    fs::write(&marker, text).unwrap();
    assert!(matches!(ask(&without), Err(NoAbsence::Partial)));
}

#[test]
fn what_was_moved_is_never_absent_and_what_has_other_links_can_be() {
    let world = World::new();
    fs::create_dir(world.path("folder")).unwrap();
    world.write("folder/inside", "");
    world.write("file", "");
    fs::hard_link(world.path("file"), world.path("link")).unwrap();
    let who = |path: &str| world.root.look(&rel(path)).unwrap().unwrap().identity();
    let (folder, inside, file) = (who("folder"), who("folder/inside"), who("file"));
    fs::rename(world.path("folder"), world.path("renamed")).unwrap();
    let ask = |items: Vec<Missing>| {
        let (_, scanned) = world.scanned("");
        let absent = world.root.absent(&scanned, items).unwrap();
        paths(&absent)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let moved = vec![missing("folder", folder), missing("folder/inside", inside)];
    assert_eq!(ask(moved), NOTHING);
    // One name of a file is gone, the other is where it was.
    fs::remove_file(world.path("file")).unwrap();
    let with = |links_left| {
        vec![Missing {
            links_left,
            ..missing("file", file)
        }]
    };
    assert_eq!(ask(with(0)), NOTHING, "it could have been moved");
    assert_eq!(ask(with(1)), ["file"]);
    // And now it has a new one.
    fs::hard_link(world.path("link"), world.path("renamed/file")).unwrap();
    assert_eq!(ask(with(1)), NOTHING);
    // What waits under a temporary name is still here.
    let temporary = TempName::new().unwrap();
    fs::remove_file(world.path("renamed/file")).unwrap();
    let hidden = world.path("").join(temporary.as_name().as_os_str());
    fs::rename(world.path("link"), &hidden).unwrap();
    assert_eq!(ask(with(0)), NOTHING);
    fs::remove_file(hidden).unwrap();
    assert_eq!(ask(with(0)), ["file"]);
}

/// Something else has the path: whether that is a deletion is for the planner to say, and what it
/// needs to see for it is told.
#[test]
fn another_item_at_the_path_is_told_apart() {
    let world = World::new();
    let ask = |identity: Identity| {
        let (_, scanned) = world.scanned("");
        let absent = world.root.absent(&scanned, [missing("x", identity)]);
        absent.unwrap().pop()
    };
    let remove = || {
        let path = world.path("x");
        if path.is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    };
    let old = world.write("x", "old").identity;
    assert_eq!(ask(old), None);
    // An edit changes nothing about who it is, an editor's save by renaming does.
    world.write("x", "edited");
    assert_eq!(ask(old), None);
    save_by_rename(&world.path("x"), "saved");
    let saved = ask(old).unwrap();
    assert_eq!(saved.identity(), &old);
    assert_eq!(saved.instead(), Some(&Item::File(world.state("x"))));
    assert!(world.root.still_absent(&saved).unwrap());
    // Saved once more: another file than the one the plan was made for.
    save_by_rename(&world.path("x"), "saved again");
    assert!(!world.root.still_absent(&saved).unwrap());
    // Deleted, and a folder made in its place.
    remove();
    let nothing = ask(old).unwrap();
    assert_eq!(nothing.instead(), None);
    assert!(world.root.still_absent(&nothing).unwrap());
    fs::create_dir(world.path("x")).unwrap();
    assert!(!world.root.still_absent(&nothing).unwrap());
    let folder = ask(old).unwrap();
    assert!(matches!(folder.instead(), Some(Item::Folder(_))));
    world.write("x/inside", "");
    assert!(world.root.still_absent(&folder).unwrap(), "the same folder");
    // A file in the place of a folder.
    let was_folder = folder.instead().unwrap().identity();
    remove();
    world.write("x", "");
    assert!(matches!(
        ask(was_folder).unwrap().instead(),
        Some(Item::File(_))
    ));
    // The same inode number is somebody else only when both birth times are known.
    let now = world.state("x").identity;
    let reused = Identity {
        birth: Timestamp::new(1, 1),
        ..now
    };
    assert_eq!(ask(reused).is_some(), now.birth.is_some());
    assert_eq!(ask(Identity { birth: None, ..now }), None);
    // It was moved, whatever has its place.
    fs::rename(world.path("x"), world.path("moved")).unwrap();
    world.write("x", "");
    assert_eq!(ask(now), None);
    // What a link leads to may be the content.
    remove();
    symlink("moved", world.path("x")).unwrap();
    assert_eq!(ask(old), None);
}

/// Changes a name in `busy` each time a scan is about to look at every folder again, `times` times.
fn restless(
    world: &World,
    times: usize,
) -> impl FnMut(&'static str) -> std::io::Result<()> + 'static {
    let path = world.path("busy/lock");
    let mut count = 0;
    move |step| {
        if step == "look at every folder again" && count < times {
            count += 1;
            if path.exists() {
                fs::remove_file(&path)?;
            } else {
                fs::write(&path, "")?;
            }
        }
        Ok(())
    }
}

#[test]
fn a_busy_folder_does_not_keep_deletions_back() {
    let world = World::new();
    for folder in ["busy/sub", "still/deep/er"] {
        fs::create_dir_all(world.path(folder)).unwrap();
    }
    for file in ["busy/x", "busy/sub/x", "still/x", "still/deep/er/x"] {
        world.write(file, "");
    }
    let gone = || vec![missing("still/gone", NOBODY)];
    for (times, settles) in [(1, true), (5, true), (10, true), (11, false), (100, false)] {
        let hook = restless(&world, times);
        let (told, again, scanned) = at_steps(hook, || {
            let (mut seen, scanned) = world.scanned("");
            assert!(!scanned.is_settled());
            assert_eq!(scanned.changed_since(), [rel("busy")]);
            let mut again = Vec::new();
            let options = ScanOptions::default();
            let scanned = world.root.scan_again(scanned, options, &mut |event| {
                if let ScanEvent::Folder { path, .. } = event {
                    again.push(path.as_path().to_str().unwrap().to_owned());
                }
                seen.take(event);
                ControlFlow::Continue(())
            });
            (seen, again, scanned.unwrap())
        })
        .unwrap();
        // Only that folder, not even what is in it, and not for ever.
        assert!(again.iter().all(|path| path == "busy"), "{again:?}");
        assert_eq!(again.len(), times.min(10));
        assert_eq!(scanned.is_settled(), settles, "{times}");
        let absent = world.root.absent(&scanned, gone());
        if settles {
            assert_eq!(paths(&absent.unwrap()), ["still/gone"]);
            assert_eq!(told, world.scanned("").0);
        } else {
            assert!(matches!(absent, Err(NoAbsence::Unsettled)));
            // Later it goes on from there.
            let mut told = told;
            let scanned = world.scan_again(&mut told, scanned);
            assert!(world.root.absent(&scanned, gone()).is_ok());
            assert_eq!(told, world.scanned("").0);
        }
    }
}

/// What became of the subfolders of a folder is told with it, not one reading later: in a busy tree
/// each further reading may meet the next change.
#[test]
fn one_more_reading_tells_what_became_of_the_subfolders() {
    let world = World::new();
    for folder in ["busy/gone/deep", "busy/replaced", "busy/stays"] {
        fs::create_dir_all(world.path(folder)).unwrap();
        world.write(&format!("{folder}/x"), "");
    }
    let (mut seen, scanned) = at_steps(restless(&world, 1), || world.scanned("")).unwrap();
    assert_eq!(scanned.changed_since(), [rel("busy")]);
    fs::remove_dir_all(world.path("busy/gone")).unwrap();
    // Moved out first, so that the new one cannot get its inode.
    fs::rename(world.path("busy/replaced"), world.dir.path().join("old")).unwrap();
    fs::create_dir(world.path("busy/replaced")).unwrap();
    world.write("busy/replaced/y", "");
    let readings = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = std::rc::Rc::clone(&readings);
    let hook = move |step: &'static str| {
        count.set(count.get() + u32::from(step == "look at every folder again"));
        Ok(())
    };
    let scanned = at_steps(hook, || world.scan_again(&mut seen, scanned)).unwrap();
    assert!(scanned.is_settled());
    assert_eq!(readings.get(), 1);
    assert_eq!(seen, world.scanned("").0);
}

#[test]
fn going_on_with_a_scan_proves_no_more_than_the_scan() {
    let world = World::new();
    fs::create_dir(world.path("busy")).unwrap();
    let unsettled = |start: &str| at_steps(restless(&world, 1), || world.scanned(start)).unwrap();
    let absent = |scanned: &Scanned| world.root.absent(scanned, [missing("gone", NOBODY)]);
    let (mut seen, part) = unsettled("busy");
    let part = world.scan_again(&mut seen, part);
    assert!(part.is_settled());
    assert!(matches!(absent(&part), Err(NoAbsence::Partial)));
    // Another root's.
    let other = World::new();
    let (_, scanned) = unsettled("");
    let result = other
        .root
        .scan_again(scanned, ScanOptions::default(), &mut |_| {
            ControlFlow::Continue(())
        });
    assert!(matches!(result, Err(Error::Changed(Unexpected::Other))));
    // The folder it began at is gone.
    let (_, part) = unsettled("busy");
    fs::remove_dir_all(world.path("busy")).unwrap();
    let result = world
        .root
        .scan_again(part, ScanOptions::default(), &mut |_| {
            ControlFlow::Continue(())
        });
    assert!(matches!(result, Err(Error::NotFound)));
}

/// Another change at each step of going on: what was told is right in the end, or known not to be.
#[test]
fn a_change_at_any_moment_of_going_on_is_told_or_noticed() {
    type Change = fn(&Path);
    let first: Change = |root| {
        fs::write(root.join("a/new"), "").unwrap();
        fs::rename(root.join("b/sub"), root.join("a/sub")).unwrap();
        fs::create_dir_all(root.join("c/d/e")).unwrap();
        fs::write(root.join("c/d/e/y"), "").unwrap();
    };
    let second: [Change; 7] = [
        |root| fs::rename(root.join("a/sub"), root.join("b/sub")).unwrap(),
        |root| fs::rename(root.join("a"), root.join("z")).unwrap(),
        |root| fs::remove_dir_all(root.join("c")).unwrap(),
        |root| {
            fs::remove_dir_all(root.join("a/sub")).unwrap();
            fs::write(root.join("a/sub"), "a file now").unwrap();
        },
        |root| {
            fs::rename(root.join("c"), root.join("a/c")).unwrap();
            fs::create_dir(root.join("c")).unwrap();
        },
        |root| {
            fs::rename(root.join("b"), root.join("a/b")).unwrap();
            symlink("a", root.join("b")).unwrap();
        },
        |root| fs::rename(root.join("a-b/x"), root.join("a/x")).unwrap(),
    ];
    for (number, change) in second.into_iter().enumerate() {
        let mut changed = 0;
        for at in 0.. {
            let world = World::new();
            for folder in ["a", "a-b", "b/sub/deep"] {
                fs::create_dir_all(world.path(folder)).unwrap();
            }
            for file in ["a-b/x", "b/x", "b/sub/x", "b/sub/deep/x"] {
                world.write(file, "");
            }
            let root = world.root.path().to_owned();
            let mut begun = false;
            let hook = move |step: &'static str| {
                if step == "look at every folder again" && !begun {
                    begun = true;
                    first(&root);
                }
                Ok(())
            };
            let (mut seen, scanned) = at_steps(hook, || world.scanned("")).unwrap();
            assert!(!scanned.is_settled());
            let root = world.root.path().to_owned();
            let (done, does) = flag();
            let hook = once_at(at, move || {
                change(&root);
                does.set(true);
                Ok(())
            });
            let scanned = at_steps(hook, || world.scan_again(&mut seen, scanned)).unwrap();
            assert!(scanned.is_settled());
            assert_eq!(seen, world.scanned("").0, "change {number} at {at}");
            if !done.get() {
                break;
            }
            changed += 1;
        }
        assert!(changed > 10, "{changed}");
    }
}

#[test]
fn a_folder_with_more_subfolders_than_are_held_is_read_in_parts() {
    let world = World::new();
    for number in 0..50 {
        fs::create_dir_all(world.path(&format!("{number}/sub"))).unwrap();
        fs::write(world.path(&format!("file {number}")), "").unwrap();
    }
    let (all, _) = world.scan("", ScanOptions::default());
    for pending_folders in [0, 1, 7, 49, 50, 51] {
        let (parts, summary) = world.scan("", ScanOptions { pending_folders });
        assert_eq!(parts, all, "{pending_folders}");
        assert!(summary.is_complete());
        assert_eq!(summary.folders, 100);
    }
    // Wide folders in wide folders share what may be held: together, not each.
    for number in 0..200 {
        fs::create_dir_all(world.path(&format!("9/sub/x{number:03}"))).unwrap();
        fs::create_dir_all(world.path(&format!("9/sub/x000/{number}"))).unwrap();
    }
    let (all, _) = world.scan("", ScanOptions::default());
    let (parts, scanned) = world.scan_with(
        "",
        ScanOptions {
            pending_folders: 150,
        },
    );
    assert_eq!(parts, all);
    assert_eq!(scanned.summary().folders, 500);
    assert!(scanned.most_held() < 150 + 64, "{}", scanned.most_held());
}

#[test]
fn a_tree_deeper_than_a_path_can_be_is_no_danger() {
    for openat2 in [true, false] {
        let world = World::with(openat2);
        // Made step by step, as only a program that means it can.
        let name = "d".repeat(200);
        let mut folder = fs::File::open(world.root.path()).unwrap();
        for _ in 0..30 {
            use rustix::fs::{Mode, OFlags};
            rustix::fs::mkdirat(&folder, name.as_str(), Mode::RWXU).unwrap();
            let flags = OFlags::RDONLY | OFlags::DIRECTORY;
            folder = rustix::fs::openat(&folder, name.as_str(), flags, Mode::empty())
                .unwrap()
                .into();
        }
        let (seen, summary) = world.scan("", ScanOptions::default());
        assert_eq!(seen.skipped.len(), 1);
        assert_eq!(seen.skipped.values().next(), Some(&SkipReason::PathTooLong));
        assert!(summary.folders > 10);
        // What was moved into it is told by nobody.
        assert_eq!(summary.too_deep, 1);
        assert!(!summary.is_complete());
        let (_, scanned) = world.scanned("");
        let absent = world.root.absent(&scanned, [missing("gone", NOBODY)]);
        assert!(matches!(absent, Err(NoAbsence::Unread)));
    }
}

#[test]
fn the_caller_can_stop_a_scan() {
    let world = World::new();
    fs::write(world.path("x"), "").unwrap();
    let result = world.root.scan(&rel(""), ScanOptions::default(), &mut |_| {
        ControlFlow::Break(())
    });
    assert!(matches!(result, Err(Error::Stopped)));
}

#[test]
fn looking_never_follows_a_link() {
    for openat2 in [true, false] {
        let world = World::with(openat2);
        fs::create_dir(world.path("a")).unwrap();
        fs::write(world.path("a/x"), "").unwrap();
        symlink("a", world.path("link")).unwrap();
        let look = |path: &str| world.root.look(&rel(path));
        assert!(matches!(look(""), Ok(Some(Item::Folder(_)))));
        assert!(matches!(look("a/x"), Ok(Some(Item::File(_)))));
        assert!(matches!(look("link"), Ok(Some(Item::Link(_)))));
        assert!(matches!(look("link/x"), Err(Error::NotAFolder)));
        assert!(matches!(look("a/x/y"), Err(Error::NotAFolder)));
        assert!(matches!(look("a/y"), Ok(None)));
        assert!(matches!(look("b/y"), Ok(None)));
    }
}

proptest! {
    // Each case makes and waits for real files; `PROPTEST_CASES` asks for more.
    #![proptest_config(ProptestConfig {
        cases: std::env::var("PROPTEST_CASES").map_or(64, |cases| cases.parse().unwrap()),
        ..ProptestConfig::default()
    })]

    /// Any tree: the scan tells exactly what the standard library finds.
    #[test]
    fn a_scan_agrees_with_a_plain_walk(
        paths in prop::collection::vec("[a-d]{1,2}(/[a-d\u{e9} ]{1,2}){0,4}", 0..30),
        pending_folders in 1_usize..6,
        openat2: bool,
    ) {
        let world = World::with(openat2);
        for (number, path) in paths.iter().enumerate() {
            let path = world.path(path);
            if fs::create_dir_all(path.parent().unwrap()).is_err() {
                continue;
            }
            match number % 4 {
                0 => drop(fs::create_dir(&path)),
                1 => drop(symlink("..", &path)),
                _ if !path.exists() => drop(fs::write(&path, path.as_os_str().as_bytes())),
                _ => {}
            }
        }
        let (seen, summary) = world.scan("", ScanOptions { pending_folders });
        prop_assert!(summary.is_complete());
        let told: BTreeSet<_> = seen
            .files
            .keys()
            .chain(seen.folders.keys())
            .chain(seen.skipped.keys())
            .filter(|path| !path.is_empty())
            .cloned()
            .collect();
        prop_assert_eq!(told, world.names().into_iter().collect::<BTreeSet<_>>());
        for (path, state) in &seen.files {
            let real = world.path(path).symlink_metadata().unwrap();
            prop_assert!(real.is_file());
            prop_assert_eq!((real.ino(), real.len()), (state.identity.inode, state.size));
        }
        prop_assert!(seen.skipped.keys().all(|path| world.path(path).is_symlink()));
    }
}
