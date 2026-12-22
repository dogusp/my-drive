//! One situation each (ARCHITECTURE §6, "The engine").

use super::*;

#[test]
fn a_drive_comes_whole_and_then_nothing_is_left_to_do() {
    let mut world = World::new(1);
    let folder = world.fake.cloud().add(ROOT, "Photos", None);
    let (_, one) = world.put(&folder, "one.jpg");
    let (_, two) = world.put(ROOT, "two.txt");
    let worker = world.sync();
    assert_eq!(world.read("Photos/one.jpg"), Some(one));
    assert_eq!(world.read("two.txt"), Some(two));
    assert!(worker.view.issues.is_empty());
    let modified = fs::metadata(world.path("two.txt"))
        .unwrap()
        .modified()
        .unwrap();
    let secs = modified
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert_eq!(secs, 1_600_000_003, "the drive's time");
    let fetches = world.fake.cloud().fetches;
    world.sync();
    assert_eq!(world.fake.cloud().fetches, fetches);
}

#[test]
fn what_is_done_here_stays_here() {
    let mut world = World::new(2);
    let (edited, _) = world.put(ROOT, "edited");
    world.put(ROOT, "deleted");
    world.put(ROOT, "old name");
    world.sync();
    let mine = world.write("edited");
    let new = world.write("new");
    fs::remove_file(world.path("deleted")).unwrap();
    fs::rename(world.path("old name"), world.path("new name")).unwrap();
    let drive = world.fake.cloud().nodes.clone();
    world.sync();
    assert_eq!(world.names(), ["edited", "new", "new name"]);
    assert_eq!(
        (world.read("edited"), world.read("new")),
        (Some(mine), Some(new))
    );
    assert_eq!(world.fake.cloud().nodes, drive);

    // Edited here and deleted there: it stays, and is nobody's any more.
    world.fake.cloud().remove(&edited);
    world.sync();
    assert_eq!(world.read("edited"), Some(mine));
    assert!(world.trashed().is_empty());
}

#[test]
fn edited_on_both_sides_is_kept_twice() {
    let mut world = World::new(3);
    let (id, _) = world.put(ROOT, "notes.md");
    world.sync();
    let mine = world.write("notes.md");
    let theirs = world.edit_there(&id);
    world.sync();
    assert_eq!(world.read("notes.md"), Some(theirs));
    let names = world.names();
    assert_eq!(names.len(), 2);
    let copy = names.iter().find(|name| *name != "notes.md").unwrap();
    assert!(
        copy.starts_with("notes (conflict, laptop, 20") && copy.ends_with(").md"),
        "{copy}"
    );
    assert_eq!(world.read(copy), Some(mine));
    assert!(world.trashed().is_empty(), "the user's version is no waste");
}

#[test]
fn the_same_edit_on_both_sides_is_no_conflict() {
    let mut world = World::new(4);
    let (id, _) = world.put(ROOT, "a");
    world.sync();
    let number = world.edit_there(&id);
    fs::write(world.path("a"), content(number)).unwrap();
    world.sync();
    assert_eq!(
        (world.names(), world.read("a")),
        (vec!["a".to_owned()], Some(number))
    );

    // Nor without a hash to tell it beforehand.
    let number = world.edit_there(&id);
    world.fake.cloud().nodes.get_mut(&id).unwrap().hashed = false;
    fs::write(world.path("a"), content(number)).unwrap();
    world.sync();
    assert_eq!(
        (world.names(), world.read("a")),
        (vec!["a".to_owned()], Some(number))
    );
}

#[test]
fn a_newer_version_replaces_the_old_one_which_goes_to_the_trash() {
    let mut world = World::new(5);
    let (id, old) = world.put(ROOT, "a");
    world.sync();
    let new = world.edit_there(&id);
    world.sync();
    assert_eq!(world.read("a"), Some(new));
    assert_eq!(world.trashed(), [old].into());
}

#[test]
fn deleted_there_goes_to_the_trash_but_not_what_the_user_moved_into_it() {
    let mut world = World::new(6);
    let folder = world.fake.cloud().add(ROOT, "d", None);
    let (_, there) = world.put(&folder, "there");
    world.put(ROOT, "keep");
    world.sync();
    let mine = world.write("d/mine");
    world.fake.cloud().remove(&folder);
    let worker = world.sync();
    assert_eq!(world.read("d/mine"), Some(mine));
    assert!(!world.trashed().contains(&mine));
    assert_eq!(world.trashed(), [there].into());
    drop(worker);
}

#[test]
fn a_moved_item_is_moved_and_never_deleted() {
    let mut world = World::new(7);
    let folder = world.fake.cloud().add(ROOT, "old", None);
    let (id, number) = world.put(&folder, "a");
    world.sync();
    let other = world.fake.cloud().add(ROOT, "new", None);
    world.fake.cloud().relocate(&id, &other, "b");
    world.fake.cloud().remove(&folder);
    let fetches = world.fake.cloud().fetches;
    world.sync();
    assert_eq!(world.names(), ["new", "new/b"]);
    assert_eq!(world.read("new/b"), Some(number));
    assert_eq!(world.fake.cloud().fetches, fetches, "moved, not fetched");
    assert!(world.trashed().is_empty());
}

#[test]
fn two_files_swap_their_names_and_a_crash_in_between_changes_nothing() {
    quiet_crashes();
    for after in 1..60 {
        let mut world = World::new(8);
        let (a, first) = world.put(ROOT, "a");
        let (b, second) = world.put(ROOT, "b");
        world.sync();
        world.fake.cloud().relocate(&a, ROOT, "x");
        world.fake.cloud().relocate(&b, ROOT, "a");
        world.fake.cloud().relocate(&a, ROOT, "b");
        world.feed();
        let mut worker = world.worker();
        world.hook(after, Event::Crash);
        let crashed = catch_unwind(AssertUnwindSafe(|| worker.cycle())).is_err();
        unhook();
        if crashed {
            // Whoever has a name of ours has it written down.
            let store = world.database.store();
            for name in world.names().iter().filter(|name| name.contains("(moving")) {
                let marked = [&a, &b].iter().any(|id| {
                    let item = store.base_item(world.root, &item_id(id)).unwrap();
                    item.and_then(|item| item.interim)
                        .is_some_and(|interim| interim.name == *name && interim.identity.is_some())
                });
                assert!(marked, "{name} is not written down after {after} steps");
            }
            drop(store);
            drop(worker);
            world.restart();
            world.sync();
        } else {
            drop(worker);
            world.sync();
        }
        assert_eq!(
            (world.read("a"), world.read("b"), world.names().len()),
            (Some(second), Some(first), 2),
            "after {after} steps"
        );
        assert!(world.trashed().is_empty());
    }
}

fn is_marker(path: &Path) -> bool {
    path.file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.starts_with(".my-drive-root"))
}

#[test]
fn every_step_can_be_the_last() {
    every_step(Event::Crash);
}

#[test]
fn every_step_can_fail() {
    every_step(Event::Fails);
}

#[test]
fn every_step_can_be_refused() {
    std::thread::scope(|scope| {
        for code in REFUSALS {
            scope.spawn(move || every_step(Event::Refuses(code)));
        }
    });
}

/// `event` at every single step of a cycle that does one thing of each kind.
fn every_step(event: Event) {
    quiet_crashes();
    for after in 1.. {
        let mut world = World::new(9);
        let (replaced, old) = world.put(ROOT, "replaced");
        let (both, _) = world.put(ROOT, "both");
        let (gone, waste) = world.put(ROOT, "gone");
        let (moved, stays) = world.put(ROOT, "moved");
        world.sync();
        let mine = world.write("both");
        let new = world.edit_there(&replaced);
        let theirs = world.edit_there(&both);
        world.fake.cloud().remove(&gone);
        let folder = world.fake.cloud().add(ROOT, "folder", None);
        world.fake.cloud().relocate(&moved, &folder, "here");
        let (_, fresh) = world.put(&folder, "fresh");
        world.feed();
        let mut worker = world.worker();
        world.hook(after, event);
        let result = catch_unwind(AssertUnwindSafe(|| worker.cycle()));
        unhook();
        world.check().unwrap();
        let mut anywhere = World::numbers_in(world.dir.path());
        assert!(anywhere.remove(&old) && anywhere.remove(&waste), "{after}");
        drop(worker);
        if result.is_err() {
            world.restart();
        }
        *world.now.lock().unwrap() += 25 * 3600;
        world.sync();
        let at = format!("{event:?} after {after} steps");
        assert_eq!(world.read("replaced"), Some(new), "{at}");
        assert_eq!(world.read("both"), Some(theirs), "{at}");
        assert_eq!(world.read("folder/here"), Some(stays), "{at}");
        assert_eq!(world.read("folder/fresh"), Some(fresh), "{at}");
        assert!(world.read("gone").is_none(), "{at}");
        let here = World::numbers_in(&world.path(""));
        assert!(here.contains(&mine), "{at}");
        let mut paths = Vec::new();
        below(&world.path(""), &mut paths);
        // The marker, and the one it replaced when its writing was cut short, may be there.
        paths.retain(|path| is_ours(path) && !is_marker(path));
        assert!(paths.is_empty(), "left behind: {at}: {paths:?}");
        let hit = world
            .user
            .borrow()
            .log
            .iter()
            .any(|line| line.contains(" at "));
        if !hit {
            assert!(after > 60, "only {after} steps were met");
            break;
        }
    }
}

#[test]
fn a_download_goes_on_where_it_broke_off() {
    let mut world = World::new(10);
    world.user.borrow_mut().contents = 13;
    world.put(ROOT, "long");
    world.fake.cloud().moods = vec![Mood::Breaks];
    world.feed();
    let mut worker = world.worker();
    worker.cycle().unwrap();
    assert_eq!(worker.view.issues[0].group, Group::TryLater);
    // The program ends, and the pause passes.
    drop(worker);
    world.restart();
    *world.now.lock().unwrap() += 61;
    world.sync();
    assert_eq!(world.read("long"), Some(14));
    let began = world.fake.cloud().began_at.clone();
    assert_eq!(began, [0, content(14).len() as u64 / 2]);
}

#[test]
fn being_offline_is_waiting_and_no_issue() {
    let mut world = World::new(11);
    world.put(ROOT, "a");
    world.feed();
    let mut worker = world.worker();
    world.fake.cloud().moods = vec![Mood::Offline];
    assert_eq!(worker.cycle(), Err(Halt::Drive(DriveError::Offline)));
    assert!(worker.view.issues.is_empty());
    world.sync_with(&mut worker);
    assert!(world.read("a").is_some());
}

#[test]
fn a_file_that_does_not_arrive_whole_waits_for_its_time() {
    let mut world = World::new(12);
    let (id, _) = world.put(ROOT, "a");
    world.put(ROOT, "b");
    world.fake.cloud().moods = vec![Mood::Fine, Mood::Differs];
    let mut worker = world.sync();
    assert_eq!(worker.view.issues[0].group, Group::NotAsListed);
    assert!(world.read("a").is_none() && world.read("b").is_some());
    *world.now.lock().unwrap() += 1_000_000;
    let fetches = world.fake.cloud().fetches;
    world.sync_with(&mut worker);
    assert_eq!(world.fake.cloud().fetches, fetches, "not asked for again");
    let new = world.edit_there(&id);
    world.sync_with(&mut worker);
    assert_eq!(world.read("a"), Some(new));
    assert!(worker.view.issues.is_empty());
}

#[test]
fn a_file_served_otherwise_is_kept_and_told_and_an_edit_of_it_too() {
    let mut world = World::new(13);
    let (id, number) = world.put(ROOT, "live.HEIC");
    world.fake.cloud().nodes.get_mut(&id).unwrap().altered = true;
    let mut worker = world.sync();
    assert_eq!(world.read("live.HEIC"), Some(number));
    assert_eq!(worker.view.issues[0].group, Group::LivePhoto);
    let fetches = world.fake.cloud().fetches;
    world.sync_with(&mut worker);
    assert_eq!(world.fake.cloud().fetches, fetches, "not fetched again");
    let mine = world.write("live.HEIC");
    world.sync_with(&mut worker);
    assert_eq!(world.read("live.HEIC"), Some(mine));
}

#[test]
fn many_deletions_ask_first_and_the_answer_is_for_those_shown() {
    let mut world = World::new(14);
    world.limits = Limits::new(30, 500).unwrap();
    let ids: Vec<String> = (0..6)
        .map(|n| world.put(ROOT, &format!("f{n}")).0)
        .collect();
    let mut worker = world.sync();
    for id in &ids[..4] {
        world.fake.cloud().remove(id);
    }
    world.feed();
    worker.cycle().unwrap();
    let stop = worker.view.stop.clone().unwrap();
    assert_eq!((stop.files.len(), stop.synced), (4, 6));
    assert_eq!(world.names().len(), 6);
    assert_eq!(
        world.shared.desk().answer(stop.id, Verdict::KeepHere),
        Answered::Accepted
    );
    world.sync_with(&mut worker);
    assert!(worker.view.stop.is_none());
    assert_eq!(world.names().len(), 6, "kept");
    // They are the user's own now.
    world.sync_with(&mut worker);
    assert!(world.trashed().is_empty());
}

#[test]
fn deletions_are_counted_until_the_user_is_asked_and_those_agreed_to_are_not() {
    let mut world = World::new(25);
    world.limits = Limits::new(30, 500).unwrap();
    let ids: Vec<String> = (0..8)
        .map(|n| world.put(ROOT, &format!("f{n}")).0)
        .collect();
    let mut worker = world.sync();
    let counted = |world: &World| {
        let store = world.database.store();
        store
            .recent_deletions(world.root, my_drive_state::Side::Local, 0)
            .unwrap()
    };
    for (n, id) in ids[..2].iter().enumerate() {
        world.fake.cloud().remove(id);
        world.sync_with(&mut worker);
        assert_eq!(counted(&world), n as u64 + 1);
    }
    for id in &ids[2..6] {
        world.fake.cloud().remove(id);
    }
    world.feed();
    worker.cycle().unwrap();
    let stop = worker.view.stop.clone().unwrap();
    assert_eq!(
        world.shared.desk().answer(stop.id, Verdict::Delete),
        Answered::Accepted
    );
    world.sync_with(&mut worker);
    assert_eq!(world.names(), ["f6", "f7"]);
    assert_eq!(counted(&world), 0, "counted anew, without those agreed to");
}

#[test]
fn an_empty_drive_deletes_nothing() {
    let mut world = World::new(15);
    let ids: Vec<String> = (0..3)
        .map(|n| world.put(ROOT, &format!("f{n}")).0)
        .collect();
    let mut worker = world.sync();
    for id in &ids {
        world.fake.cloud().remove(id);
    }
    world.feed();
    worker.cycle().unwrap();
    let stop = worker.view.stop.clone().unwrap();
    assert_eq!(
        world.shared.desk().answer(stop.id, Verdict::Delete),
        Answered::NotOffered
    );
    worker.cycle().unwrap();
    assert_eq!(world.names().len(), 3);
}

#[test]
fn without_a_trash_nothing_is_replaced_or_deleted_and_the_rest_goes_on() {
    let mut world = World::new(16);
    let (id, old) = world.put(ROOT, "a");
    let (gone, _) = world.put(ROOT, "gone");
    world.sync();
    // A file where the trash would be.
    let trash = world.dir.path().join("home/.local/share");
    fs::remove_dir_all(&trash).ok();
    fs::create_dir_all(trash.parent().unwrap()).unwrap();
    fs::write(&trash, "").unwrap();
    world.edit_there(&id);
    world.fake.cloud().remove(&gone);
    let (_, new) = world.put(ROOT, "new");
    let mut worker = world.sync();
    assert_eq!((world.read("a"), world.read("new")), (Some(old), Some(new)));
    assert!(world.read("gone").is_some());
    assert_eq!(worker.view.trash.as_ref().unwrap().waiting, 2);
    fs::remove_file(&trash).unwrap();
    world.sync_with(&mut worker);
    assert!(worker.view.trash.is_none());
    assert_ne!(world.read("a"), Some(old));
    assert!(world.read("gone").is_none());
}

#[test]
fn a_folder_that_is_gone_or_another_deletes_nothing() {
    let mut world = World::new(17);
    world.put(ROOT, "a");
    let mut worker = world.sync();
    let path = world.path("");
    let away = world.dir.path().join("away");
    fs::rename(&path, &away).unwrap();
    world.feed();
    assert_eq!(
        worker.cycle(),
        Err(Halt::Folder(crate::FolderProblem::Missing))
    );
    fs::create_dir(&path).unwrap();
    assert_eq!(
        worker.cycle(),
        Err(Halt::Folder(crate::FolderProblem::Replaced))
    );
    fs::remove_dir(&path).unwrap();
    fs::rename(&away, &path).unwrap();
    world.sync_with(&mut worker);
    assert!(world.read("a").is_some());
}

#[test]
fn a_file_missing_after_a_cycle_that_did_not_finish_comes_again() {
    quiet_crashes();
    let mut world = World::new(18);
    let (_, number) = world.put(ROOT, "a");
    world.sync();
    world.put(ROOT, "b");
    world.feed();
    let mut worker = world.worker();
    // As a copy of the disk made before "a" was written, opened after a crash.
    world.hook(12, Event::Crash);
    assert!(catch_unwind(AssertUnwindSafe(|| worker.cycle())).is_err());
    unhook();
    drop(worker);
    world.restart();
    fs::remove_file(world.path("a")).unwrap();
    world.sync();
    assert_eq!(world.read("a"), Some(number));
}

#[test]
fn after_a_crash_one_look_is_enough_and_deleting_works_again() {
    quiet_crashes();
    for after in 1.. {
        let mut world = World::new(26);
        world.put(ROOT, "a");
        world.sync();
        world.put(ROOT, "b");
        world.feed();
        let mut worker = world.worker();
        world.hook(after, Event::Crash);
        let crashed = catch_unwind(AssertUnwindSafe(|| worker.cycle())).is_err();
        unhook();
        drop(worker);
        if !crashed {
            assert!(after > 20);
            break;
        }
        world.restart();
        world.sync();
        assert_eq!(world.names(), ["a", "b"], "after {after} steps");
        fs::remove_file(world.path("a")).unwrap();
        world.sync();
        assert_eq!(world.names(), ["b"], "after {after} steps");
    }
}

#[test]
fn a_name_taken_by_a_link_is_told_and_the_link_stays() {
    let mut world = World::new(19);
    std::os::unix::fs::symlink("/nowhere", world.path("a")).unwrap();
    let (id, number) = world.put(ROOT, "a");
    let mut worker = world.sync();
    assert_eq!(worker.view.issues[0].group, Group::NameTakenHere);
    assert!(worker.issues.has(&id));
    assert!(world.path("a").is_symlink());
    fs::remove_file(world.path("a")).unwrap();
    world.sync_with(&mut worker);
    assert_eq!(world.read("a"), Some(number));
    assert!(worker.view.issues.is_empty());
}

#[test]
fn an_edit_at_the_last_moment_is_kept() {
    // At every step of a replacement the user saves the file once more.
    for after in 1..80 {
        let mut world = World::new(20);
        let (id, _) = world.put(ROOT, "a");
        world.sync();
        let theirs = world.edit_there(&id);
        world.feed();
        let mut worker = world.worker();
        let mine = world.user.borrow_mut().new_content();
        let (path, new) = (world.path("a"), world.dir.path().join("saving"));
        let over = Rc::new(RefCell::new(None));
        let saved_over = Rc::clone(&over);
        let mut left = after;
        my_drive_local::on_step(move |_| {
            left -= i32::from(left > 0);
            if left == 0 && !new.with_extension("done").exists() {
                fs::write(&new, content(mine)).unwrap();
                *saved_over.borrow_mut() = read(&path).as_deref().and_then(number_of);
                fs::rename(&new, &path).unwrap();
                fs::write(new.with_extension("done"), "").unwrap();
            }
            Ok(())
        });
        let _ = worker.cycle();
        my_drive_local::no_hook();
        if !world.dir.path().join("saving.done").exists() {
            assert!(after > 10);
            break;
        }
        world.sync_with(&mut worker);
        let here = World::numbers_in(&world.path(""));
        assert!(here.contains(&mine), "lost after {after} steps");
        // Unless the user saved over it, the drive's version is here as well.
        let was_over_it = *over.borrow() == Some(theirs);
        assert!(
            here.contains(&theirs) || was_over_it,
            "not come after {after} steps"
        );
    }
}

#[test]
fn an_unreadable_journal_is_set_aside_and_costs_nothing_but_a_download() {
    let mut world = World::new(21);
    world.put(ROOT, "a");
    world.sync();
    fs::write(world.dir.path().join("journal.db"), "no database at all").unwrap();
    let _ = fs::remove_file(world.dir.path().join("journal.db-wal"));
    world.put(ROOT, "b");
    world.sync();
    assert_eq!(world.names(), ["a", "b"]);
    let aside = fs::read_dir(world.dir.path())
        .unwrap()
        .flatten()
        .any(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .contains("journal.db.unreadable-")
        });
    assert!(aside);
}

#[test]
fn a_whole_folder_deleted_there_goes_to_the_trash_as_one() {
    let mut world = World::new(22);
    let folder = world.fake.cloud().add(ROOT, "d", None);
    let inner = world.fake.cloud().add(&folder, "e", None);
    let (_, one) = world.put(&folder, "one");
    let (_, two) = world.put(&inner, "two");
    let (_, keep) = world.put(ROOT, "keep");
    world.sync();
    world.fake.cloud().remove(&folder);
    let worker = world.sync();
    assert_eq!(
        (world.names(), world.read("keep")),
        (vec!["keep".to_owned()], Some(keep))
    );
    assert_eq!(world.trashed(), [one, two].into());
    let trash = world.dir.path().join("home/.local/share/Trash/files");
    assert_eq!(
        fs::read_dir(trash).unwrap().count(),
        1,
        "one entry to restore"
    );
    assert!(worker.view.issues.is_empty());
}

#[test]
fn what_was_put_into_a_folder_while_it_goes_stays() {
    // At every step of the deletion of a folder the user saves a file in it.
    for after in 1..200 {
        let mut world = World::new(23);
        let folder = world.fake.cloud().add(ROOT, "d", None);
        world.put(&folder, "one");
        world.put(ROOT, "keep");
        world.sync();
        world.fake.cloud().remove(&folder);
        world.feed();
        let mut worker = world.worker();
        let mine = world.user.borrow_mut().new_content();
        let path = world.path("d/mine");
        let done = Rc::new(RefCell::new(None));
        let saved = Rc::clone(&done);
        let mut left = after;
        my_drive_local::on_step(move |_| {
            left -= 1;
            if left == 0 {
                *saved.borrow_mut() = Some(fs::write(&path, content(mine)).is_ok());
            }
            Ok(())
        });
        let _ = worker.cycle();
        my_drive_local::no_hook();
        let Some(was_saved) = *done.borrow() else {
            assert!(after > 5);
            break;
        };
        world.sync_with(&mut worker);
        if was_saved {
            let here = World::numbers_in(&world.path(""));
            assert!(here.contains(&mine), "lost after {after} steps");
        }
    }
}

#[test]
fn many_downloads_run_at_a_time_and_each_folder_comes_before_what_is_in_it() {
    let mut world = World::new(24);
    world.runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mut expected = BTreeMap::new();
    let mut folder = ROOT.to_owned();
    let mut path = PathBuf::new();
    for depth in 0..5 {
        for n in 0..12 {
            let name = format!("f{n}");
            let (_, number) = world.put(&folder, &name);
            expected.insert(path.join(name), number);
        }
        let name = format!("d{depth}");
        folder = world.fake.cloud().add(&folder, &name, None);
        path.push(name);
    }
    let mut worker = world.worker();
    worker.one_by_one = false;
    world.sync_with(&mut worker);
    for (path, number) in expected {
        assert_eq!(world.read(path.to_str().unwrap()), Some(number), "{path:?}");
    }
    assert!(worker.view.transfers.is_empty() && worker.view.queued == 0);
    // And a deletion, whose question goes out beside them.
    let gone = world.fake.cloud().nodes.keys().next().unwrap().clone();
    world.fake.cloud().remove(&gone);
    world.sync_with(&mut worker);
    assert_eq!(world.trashed().len(), 1);
}

#[test]
fn a_folder_the_drive_has_under_another_id_is_the_same_folder() {
    let mut world = World::new(27);
    let folder = world.fake.cloud().add(ROOT, "d", None);
    let (_, one) = world.put(&folder, "one");
    world.put(ROOT, "keep");
    world.sync();
    // Deleted and made again there, before anybody looked.
    world.fake.cloud().remove(&folder);
    let other = world.fake.cloud().add(ROOT, "d", None);
    let (_, two) = world.put(&other, "two");
    world.sync();
    assert_eq!(world.names(), ["d", "d/two", "keep"]);
    assert_eq!(world.read("d/two"), Some(two));
    assert_eq!(world.trashed(), [one].into());
    let store = world.database.store();
    let known = |id: &str| store.base_item(world.root, &item_id(id)).unwrap();
    assert!(known(&other).is_some() && known(&folder).is_none());
}

#[test]
fn a_download_that_panics_is_a_failure_of_that_file() {
    let mut world = World::new(28);
    world.runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    for n in 0..6 {
        world.put(ROOT, &format!("f{n}"));
    }
    world.fake.cloud().moods = vec![Mood::Panics];
    let mut worker = world.worker();
    worker.one_by_one = false;
    world.sync_with(&mut worker);
    assert_eq!(world.names().len(), 5);
    assert_eq!(worker.view.issues[0].group, Group::TryLater);
    *world.now.lock().unwrap() += 61;
    world.sync_with(&mut worker);
    assert_eq!(world.names().len(), 6);
}

#[test]
fn what_is_there_again_when_it_is_to_be_deleted_stays() {
    let mut world = World::new(29);
    let (id, number) = world.put(ROOT, "a");
    world.put(ROOT, "keep");
    let mut worker = world.sync();
    let node = world.fake.cloud().nodes[&id].clone();
    world.fake.cloud().remove(&id);
    world.feed();
    // Restored from the recycle bin, and the feed has not told yet.
    world.fake.cloud().nodes.insert(id.clone(), node);
    let wanted = worker.view.feed_wanted;
    worker.cycle().unwrap();
    assert_eq!(world.read("a"), Some(number));
    assert!(world.trashed().is_empty());
    assert!(worker.view.feed_wanted > wanted, "the feed is asked for");
}

#[test]
fn a_step_is_not_done_when_the_drive_changed_since_it_was_planned() {
    let mut world = World::new(30);
    world.put(ROOT, "a");
    let (id, _) = world.put(ROOT, "b");
    world.feed();
    let mut worker = world.worker();
    // While the first file is fetched the feed tells of the other.
    let (fake, database) = (world.fake.clone(), Arc::clone(&world.database));
    let (drive, known) = (world.drive, world.known);
    crate::STEPS.set(Some(Box::new(move |what| {
        if what == "record a download" && fake.cloud().nodes[&id].name == "b" {
            fake.cloud().relocate(&id, ROOT, "c");
            feed(&database, drive, &fake, known);
        }
        Ok(())
    })));
    worker.cycle().unwrap();
    unhook();
    assert_eq!(world.names(), ["a"]);
    assert_eq!(world.fake.cloud().fetches, 1);
}

#[test]
fn both_versions_stay_also_when_the_journal_is_lost_in_a_crash() {
    quiet_crashes();
    for after in 1.. {
        let mut world = World::new(31);
        let (id, _) = world.put(ROOT, "a");
        world.sync();
        let mine = world.write("a");
        let theirs = world.edit_there(&id);
        world.feed();
        let mut worker = world.worker();
        world.hook(after, Event::Crash);
        let crashed = catch_unwind(AssertUnwindSafe(|| worker.cycle())).is_err();
        unhook();
        drop(worker);
        if !crashed {
            assert!(after > 30);
            break;
        }
        world.restart();
        for name in ["journal.db", "journal.db-wal", "journal.db-shm"] {
            let _ = fs::remove_file(world.dir.path().join(name));
        }
        world.sync();
        let here = World::numbers_in(&world.path(""));
        assert_eq!(world.read("a"), Some(theirs), "after {after} steps");
        assert!(here.contains(&mine), "after {after} steps");
        assert!(
            world.names().len() <= 2,
            "{:?} after {after} steps",
            world.names()
        );
        assert!(!world.trashed().contains(&mine), "after {after} steps");
    }
}

#[test]
fn a_step_waits_for_those_before_it_also_while_they_wait_for_the_drive() {
    let mut world = World::new(32);
    world.runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let (id, number) = world.put(ROOT, "a");
    world.put(ROOT, "keep");
    world.sync();
    // The name is only free once the drive has said that the file is gone.
    world.fake.cloud().remove(&id);
    let folder = world.fake.cloud().add(ROOT, "a", None);
    let (_, inside) = world.put(&folder, "b");
    world.feed();
    world.fake.cloud().moods = vec![Mood::Slow];
    let mut worker = world.worker();
    worker.one_by_one = false;
    worker.cycle().unwrap();
    assert_eq!(world.read("a/b"), Some(inside), "all in one cycle");
    assert_eq!(world.trashed(), [number].into());
}

#[test]
fn a_file_the_feed_does_not_know_is_gone_is_not_asked_for_again_and_again() {
    let mut world = World::new(33);
    let (id, _) = world.put(ROOT, "a");
    world.put(ROOT, "b");
    world.feed();
    world.fake.cloud().nodes.remove(&id);
    let mut worker = world.worker();
    worker.cycle().unwrap();
    // The feed is asked, and until it tells something the file waits, without an issue.
    assert_eq!(
        (worker.view.feed_wanted, world.fake.cloud().fetches),
        (1, 2)
    );
    assert_eq!(worker.cycle(), Ok(Next::Rest));
    assert!(worker.view.issues.is_empty() && worker.stale_until().is_some());
    assert_eq!(world.fake.cloud().fetches, 2);
    // It tells nothing of it: the file is asked for once more, and then has its time.
    world.put(ROOT, "c");
    world.feed();
    world.sync_with(&mut worker);
    assert_eq!(worker.view.issues[0].group, Group::TryLater);
    let fetches = world.fake.cloud().fetches;
    world.sync_with(&mut worker);
    assert_eq!(world.fake.cloud().fetches, fetches);
    assert_eq!(world.names(), ["b", "c"]);
}

#[test]
fn a_deletion_cut_short_by_a_crash_is_counted_once() {
    quiet_crashes();
    for after in 1.. {
        let mut world = World::new(34);
        let (id, _) = world.put(ROOT, "a");
        world.put(ROOT, "keep");
        world.sync();
        world.fake.cloud().remove(&id);
        world.feed();
        let mut worker = world.worker();
        world.hook(after, Event::Crash);
        let crashed = catch_unwind(AssertUnwindSafe(|| worker.cycle())).is_err();
        unhook();
        drop(worker);
        if crashed {
            world.restart();
        }
        world.sync();
        assert!(world.read("a").is_none(), "after {after} steps");
        let store = world.database.store();
        let counted = store
            .recent_deletions(world.root, my_drive_state::Side::Local, 0)
            .unwrap();
        assert_eq!(counted, 1, "after {after} steps");
        if !crashed {
            assert!(after > 20);
            break;
        }
    }
}

#[test]
fn a_place_that_would_make_the_base_a_loop_makes_it_forget_the_item() {
    let mut world = World::new(35);
    let outer = world.fake.cloud().add(ROOT, "outer", None);
    let inner = world.fake.cloud().add(&outer, "inner", None);
    let mut worker = world.sync();
    worker
        .record_base(&my_drive_state::BaseUpdate {
            id: Some(item_id(&outer)),
            place: Some((item_id(&inner), "outer".to_owned())),
            ..my_drive_state::BaseUpdate::default()
        })
        .unwrap();
    let known = |world: &World, id: &str| {
        let store = world.database.store();
        store.base_item(world.root, &item_id(id)).unwrap()
    };
    assert!(known(&world, &outer).is_none() && known(&world, &inner).is_some());
    // And both are in step again, with nothing moved.
    world.sync_with(&mut worker);
    assert_eq!(known(&world, &outer).unwrap().parent, item_id(ROOT));
    assert_eq!(world.names(), ["outer", "outer/inner"]);
}

#[test]
fn what_was_in_a_folder_that_is_gone_is_asked_about_until_nothing_is_left() {
    let mut world = World::new(36);
    let top = world.fake.cloud().add(ROOT, "d", None);
    let mut folder = top.clone();
    world.put(&folder, "file");
    for name in ["e", "f"] {
        folder = world.fake.cloud().add(&folder, name, None);
        world.put(&folder, "file");
    }
    world.put(ROOT, "keep");
    world.sync();
    world.fake.cloud().remove(&top);
    // One cycle asks for all of it.
    world.feed();
    let mut worker = world.worker();
    worker.cycle().unwrap();
    assert_eq!(world.names(), ["keep"]);
    assert_eq!(world.trashed().len(), 3);
}

/// "a" was moved to "b" and copied back, which is known, and then changed there. Its id, the old
/// content and the new one.
fn moved_and_copied_back() -> (World, Worker<Fake>, String, usize, usize) {
    let mut world = World::new(37);
    let (id, old) = world.put(ROOT, "a");
    world.sync();
    fs::rename(world.path("a"), world.path("b")).unwrap();
    fs::copy(world.path("b"), world.path("a")).unwrap();
    let mut worker = world.worker();
    let bound = world.database.store().sync_roots(world.drive).unwrap();
    let record = convert::root_record(&bound[0]);
    let root = my_drive_local::SyncRoot::open(&bound[0].local_path, record).unwrap();
    let path = convert::rel_path(Path::new("a")).unwrap();
    let state = *root.look(&path).unwrap().unwrap().as_file().unwrap();
    assert!(worker.hash(&root, &path, &state).unwrap().is_some());
    let new = world.edit_there(&id);
    world.feed();
    (world, worker, id, old, new)
}

#[test]
fn the_base_knows_which_file_is_the_item_before_it_is_replaced() {
    let (world, mut worker, id, ..) = moved_and_copied_back();
    let (database, root) = (Arc::clone(&world.database), world.root);
    let before = database.store().base_item(root, &item_id(&id)).unwrap();
    let before = before.unwrap().local.identity;
    let seen = Rc::new(RefCell::new(None));
    let saw = Rc::clone(&seen);
    crate::STEPS.set(Some(Box::new(move |what| {
        if what == "give a download its name" {
            *saw.borrow_mut() = database.store().base_item(root, &item_id(&id)).unwrap();
        }
        Ok(())
    })));
    worker.cycle().unwrap();
    unhook();
    let known = seen.borrow_mut().take().unwrap();
    assert_ne!(
        known.local.identity, before,
        "not the one that was moved away"
    );
    assert_eq!(
        known.local.mtime.sec,
        i64::MIN,
        "and never taken for unchanged"
    );
}

#[test]
fn a_copy_under_the_old_name_is_replaced_and_the_moved_file_stays() {
    quiet_crashes();
    for event in [Event::Crash, Event::Refuses(13)] {
        for after in 1.. {
            let (mut world, mut worker, _, old, new) = moved_and_copied_back();
            world.hook(after, event);
            let result = catch_unwind(AssertUnwindSafe(|| worker.cycle()));
            unhook();
            drop(worker);
            if result.is_err() {
                world.restart();
            }
            *world.now.lock().unwrap() += 25 * 3600;
            world.sync();
            let at = format!("{event:?} after {after} steps");
            assert_eq!(world.read("a"), Some(new), "{at}");
            assert_eq!(world.read("b"), Some(old), "{at}");
            let was_hit = world
                .user
                .borrow()
                .log
                .iter()
                .any(|line| line.contains(" at "));
            if !was_hit {
                assert!(after > 40);
                assert_eq!(world.names(), ["a", "b"]);
                break;
            }
        }
    }
}

#[test]
fn many_small_deletions_reach_the_limit_too_but_not_over_days() {
    for (pause, stops) in [(60, true), (25 * 3600, false)] {
        let mut world = World::new(38);
        world.limits = Limits::new(30, 500).unwrap();
        let ids: Vec<String> = (0..10)
            .map(|n| world.put(ROOT, &format!("f{n}")).0)
            .collect();
        let mut worker = world.sync();
        for id in &ids[..4] {
            *world.now.lock().unwrap() += pause;
            world.fake.cloud().remove(id);
            world.sync_with(&mut worker);
        }
        assert_eq!(worker.view.stop.is_some(), stops);
        assert_eq!(world.names().len(), if stops { 7 } else { 6 });
    }
}
