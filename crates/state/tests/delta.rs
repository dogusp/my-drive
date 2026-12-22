//! Scripted scenarios of the change feed against a database in a temporary folder: the first
//! enumeration in pages, changes, moves, deletions and resurrections, a resync, refused pages,
//! the folder tree selective sync shows, and the exclusions.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use common::*;
use my_drive_state::{
    Certainty, Contents, Cursor, DeltaItem, DeltaPage, DriveKey, Error, Failure, Fate, HeldBack,
    HeldReason, ItemId, ItemKind, ItemState, Lookup, MAX_FAILURES, MAX_IDLE_PAGES, PageLink,
    Position, Recovery, Relisting, RemoteEntry, ResyncKind, Store, Tombstone, TreePhase,
    TreeSummary, UnusableItem, UnusableReason,
    fuzzing::{abandon, all_items, check_tree, resync},
};

/// A root with an id of its own.
fn root_with_id(item: &str) -> DeltaItem {
    DeltaItem::Present(RemoteEntry {
        id: id(item),
        parent: None,
        name: "root".to_owned(),
        kind: ItemKind::Root,
        size: None,
        hash: None,
        etag: None,
        ctag: None,
        modified_ms: None,
    })
}

/// An item the provider lists without a usable name or parent.
fn unusable(item: &str, reason: UnusableReason, name: &str, parent: Option<&str>) -> DeltaItem {
    DeltaItem::Unusable(UnusableItem {
        id: id(item),
        reason,
        name: Some(name.to_owned()),
        parent: parent.map(id),
    })
}

/// A small drive: Documents/{Taxes/2024.pdf, notes.txt}, Photos/a.jpg, readme.md.
fn first_enumeration() -> Vec<DeltaPage> {
    vec![
        // A child before its parent, across a page boundary: Graph does not promise the order.
        next(
            vec![root(), file("taxes-2024", "taxes", "2024.pdf", 2000)],
            "p1",
        ),
        next(
            vec![
                folder("docs", "root", "Documents"),
                folder("taxes", "docs", "Taxes"),
                file("notes", "docs", "notes.txt", 10),
            ],
            "p2",
        ),
        last(
            vec![
                folder("photos", "root", "Photos"),
                file("a-jpg", "photos", "a.jpg", 500),
                file("readme", "root", "readme.md", 1),
            ],
            "d1",
        ),
    ]
}

#[test]
fn the_first_enumeration_builds_the_tree_page_by_page() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    assert_eq!(position(&store, drive), Position::Start);
    let status = store.tree(drive).status().unwrap();
    assert_eq!(status.phase, TreePhase::First);
    assert!(!status.complete() && !status.settled() && status.enumerating());
    let pages = first_enumeration();

    let applied = apply(&mut store, drive, &pages[0]);
    assert_eq!((applied.present, applied.completed), (2, false));
    assert_eq!(position(&store, drive), Position::Resume(link("p1")));
    // The file whose parent has not arrived has no path yet, and is not counted.
    let tree = store.tree(drive);
    assert_eq!(tree.path_of(&id("taxes-2024")).unwrap(), None);
    assert_eq!(without_path(&tree), [id("taxes-2024")]);
    assert_eq!(tree.status().unwrap().phase, TreePhase::First);
    check_tree(&tree);

    apply(&mut store, drive, &pages[1]);
    let applied = apply(&mut store, drive, &pages[2]);
    assert!(applied.completed);
    assert_eq!(applied.missing, 0);
    assert_eq!(applied.revision, 3);
    assert_eq!(position(&store, drive), Position::Changes(link("d1")));
    let tree = store.tree(drive);
    let status = tree.status().unwrap();
    assert_eq!(status.phase, TreePhase::Settled);
    assert!(status.complete() && status.settled() && !status.enumerating());
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    assert_eq!(
        tree.path_of(&id("taxes-2024")).unwrap(),
        Some(path(&["Documents", "Taxes", "2024.pdf"]))
    );
    assert_eq!(tree.path_of(&id("root")).unwrap(), Some(vec![]));
    match tree.lookup(&["Documents", "notes.txt"]).unwrap() {
        Lookup::Found(item) => {
            assert_eq!(item.id, id("notes"));
            assert_eq!(item.size, Some(10));
            assert_eq!(item.hash.as_deref(), Some("hash-of-notes-10"));
            assert_eq!(item.kind, Some(ItemKind::File));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(tree.lookup(&["documents"]).unwrap(), Lookup::NotFound);
    assert_eq!(
        summary(&tree),
        TreeSummary {
            folders: 3,
            kept_folders: 3,
            files: 4,
            kept_files: 4,
            bytes: 2511,
            kept_bytes: 2511,
        }
    );
    check_tree(&tree);
}

#[test]
fn the_folder_tree_lists_subfolders_with_what_they_hold() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let tree = store.tree(drive);
    let top = tree.folder(&id("root")).unwrap();
    assert_eq!(top.path, Vec::<String>::new());
    // "Files outside folders".
    assert_eq!((top.files, top.file_bytes), (1, 1));
    let names: Vec<_> = top
        .subfolders
        .iter()
        .map(|subfolder| subfolder.name.clone())
        .collect();
    assert_eq!(names, ["Documents", "Photos"]);
    let documents = &top.subfolders[0];
    assert!(documents.has_subfolders);
    let outline = tree.outline().unwrap();
    assert_eq!(
        outline.contents(&documents.id).unwrap(),
        Contents {
            files: 2,
            folders: 1,
            bytes: 2010,
        }
    );
    let photos = &top.subfolders[1];
    assert!(!photos.has_subfolders);
    assert_eq!(outline.contents(&photos.id).unwrap().bytes, 500);
    assert_eq!(outline.contents(&id("notes")), None);

    let inner = tree.folder(&id("docs")).unwrap();
    assert_eq!(inner.path, path(&["Documents"]));
    assert_eq!((inner.files, inner.file_bytes), (1, 10));
    assert_eq!(inner.subfolders.len(), 1);
    // A file, a package, an unknown id and a deleted folder are not folders to list.
    for not_a_folder in ["notes", "nothing"] {
        assert!(matches!(
            tree.folder(&id(not_a_folder)),
            Err(Error::NotAFolder(_))
        ));
    }
}

#[test]
fn renames_moves_and_edits_keep_identity() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    // Taxes moves to the root and is renamed; notes.txt is edited; nothing else changes.
    apply(
        &mut store,
        drive,
        &last(
            vec![
                folder("taxes", "root", "Taxes (old)"),
                file("notes", "docs", "notes.txt", 11),
            ],
            "d2",
        ),
    );
    let tree = store.tree(drive);
    assert_eq!(
        tree.path_of(&id("taxes-2024")).unwrap(),
        Some(path(&["Taxes (old)", "2024.pdf"]))
    );
    let notes = tree.item(&id("notes")).unwrap().unwrap();
    assert_eq!(notes.size, Some(11));
    assert_eq!(notes.etag.as_deref(), Some("notes-e11"));
    assert_eq!(
        tree.folder(&id("docs")).unwrap().subfolders,
        Vec::<my_drive_state::Subfolder>::new()
    );
    check_tree(&tree);
}

#[test]
fn a_deletion_keeps_a_tombstone_and_a_restore_brings_the_item_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    // A personal drive reports only the folder: what was under it goes with it.
    let applied = apply(&mut store, drive, &last(vec![deleted("docs")], "d2"));
    assert_eq!(
        (applied.deleted, applied.went_with_folder, applied.present),
        (1, 3, 0)
    );
    let tree = store.tree(drive);
    let tombstone = tree.item(&id("docs")).unwrap().unwrap();
    assert_eq!(tombstone.state, ItemState::Deleted);
    // What the provider left out keeps its last known value.
    assert_eq!(tombstone.name.as_deref(), Some("Documents"));
    assert_eq!(tombstone.parent, Some(id("root")));
    assert_eq!(tombstone.kind, Some(ItemKind::Folder));
    for below in ["taxes", "taxes-2024", "notes"] {
        let item = tree.item(&id(below)).unwrap().unwrap();
        assert_eq!(item.state, WITH_FOLDER, "{below}");
        assert!(item.parent.is_some());
        assert_eq!(tree.path_of(&id(below)).unwrap(), None);
    }
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    assert_eq!(tree.lookup(&["Documents"]).unwrap(), Lookup::NotFound);
    assert_eq!(summary(&tree).files, 2);
    check_tree(&tree);

    // Restored from the recycle bin: the same ids, present again. That this is all of it, only a
    // full enumeration can say.
    let back = vec![
        file("taxes-2024", "taxes", "2024.pdf", 2000),
        folder("docs", "root", "Documents"),
        folder("taxes", "docs", "Taxes"),
        file("notes", "docs", "notes.txt", 10),
    ];
    let applied = apply(&mut store, drive, &last(back, "d3"));
    assert!(applied.completed);
    assert_eq!(applied.relisting, Relisting::Now);
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let tree = store.tree(drive);
    assert!(tree.status().unwrap().settled());
    assert_eq!(
        tree.path_of(&id("taxes-2024")).unwrap(),
        Some(path(&["Documents", "Taxes", "2024.pdf"]))
    );
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    check_tree(&tree);
}

#[test]
fn moves_out_of_a_deleted_folder_and_work_drive_tombstones() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    // A file moved out of a folder before the folder is deleted stays, whichever comes first
    // in the sequence.
    apply(
        &mut store,
        drive,
        &last(
            vec![
                file("taxes-2024", "root", "2024.pdf", 2000),
                deleted("taxes"),
            ],
            "d3b",
        ),
    );
    let tree = store.tree(drive);
    assert_eq!(
        tree.item(&id("taxes-2024")).unwrap().unwrap().state,
        ItemState::Present
    );
    apply(
        &mut store,
        drive,
        &last(vec![folder("taxes", "docs", "Taxes")], "d3c"),
    );
    // A folder that came back has the drive listed in full.
    let everything = vec![
        root(),
        folder("docs", "root", "Documents"),
        folder("taxes", "docs", "Taxes"),
        file("taxes-2024", "root", "2024.pdf", 2000),
        file("notes", "docs", "notes.txt", 10),
        folder("photos", "root", "Photos"),
        file("a-jpg", "photos", "a.jpg", 500),
        file("readme", "root", "readme.md", 1),
    ];
    apply(&mut store, drive, &last(everything, "d3c2"));
    apply(
        &mut store,
        drive,
        &last(
            vec![
                deleted("taxes"),
                file("taxes-2024", "docs", "2024.pdf", 2000),
            ],
            "d3d",
        ),
    );
    assert_eq!(
        store.tree(drive).path_of(&id("taxes-2024")).unwrap(),
        Some(path(&["Documents", "2024.pdf"]))
    );

    // A work drive reports every deleted item, some without a name or parent; an id never
    // seen becomes a tombstone that knows only its id.
    apply(
        &mut store,
        drive,
        &last(
            vec![
                DeltaItem::Deleted(Tombstone {
                    id: id("photos"),
                    parent: Some(id("root")),
                    name: Some("Photos".to_owned()),
                    kind: Some(ItemKind::Folder),
                }),
                deleted("a-jpg"),
                deleted("never-seen"),
            ],
            "d4",
        ),
    );
    let tree = store.tree(drive);
    let unknown = tree.item(&id("never-seen")).unwrap().unwrap();
    assert_eq!(
        (unknown.state, unknown.name, unknown.kind),
        (ItemState::Deleted, None, None)
    );
    assert_eq!(
        tree.item(&id("a-jpg")).unwrap().unwrap().name.as_deref(),
        Some("a.jpg")
    );
    check_tree(&tree);
}

/// Graph promises no order within a sequence: a deleted folder's tombstone can come before the
/// entry that moved a subfolder out of it first, even pages before it. The subfolder's
/// contents, which the sequence does not list because they did not change, must survive.
#[test]
fn what_was_moved_out_of_a_deleted_folder_keeps_its_contents_in_any_order() {
    for split in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, drive) = store_in(dir.path());
        for page in first_enumeration() {
            apply(&mut store, drive, &page);
        }
        // Taxes (with 2024.pdf in it) moved to the root, then Documents deleted; Graph sends
        // the tombstone first.
        let tombstone = deleted("docs");
        let moved = folder("taxes", "root", "Taxes");
        if split {
            apply(&mut store, drive, &next(vec![tombstone], "p2"));
            // Mid-sequence nothing below the tombstone is deleted yet; it has no path.
            let tree = store.tree(drive);
            for below in ["taxes", "taxes-2024", "notes"] {
                let item = tree.item(&id(below)).unwrap().unwrap();
                assert_eq!(item.state, ItemState::Present, "{below}");
                assert_eq!(tree.path_of(&id(below)).unwrap(), None, "{below}");
            }
            check_tree(&tree);
            let applied = apply(&mut store, drive, &last(vec![moved], "d2"));
            // Only notes.txt went with the folder.
            assert_eq!((applied.present, applied.went_with_folder), (1, 1));
        } else {
            let applied = apply(&mut store, drive, &last(vec![tombstone, moved], "d2"));
            assert_eq!((applied.present, applied.went_with_folder), (1, 1));
        }
        let tree = store.tree(drive);
        assert_eq!(
            tree.path_of(&id("taxes-2024")).unwrap(),
            Some(path(&["Taxes", "2024.pdf"])),
            "split: {split}"
        );
        assert_eq!(
            tree.item(&id("taxes-2024")).unwrap().unwrap().state,
            ItemState::Present
        );
        assert_eq!(tree.item(&id("notes")).unwrap().unwrap().state, WITH_FOLDER);
        assert_eq!(without_path(&tree), Vec::<ItemId>::new());
        check_tree(&tree);
    }
}

/// An item the sequence lists as present stays present even below a folder the same sequence
/// reports deleted, and so does what is below it: an inconsistent answer from the provider
/// deletes nothing. It has no path, so the engine plans nothing for it.
#[test]
fn an_item_listed_below_a_deleted_folder_is_not_deleted_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(
        &mut store,
        drive,
        &last(
            vec![folder("taxes", "docs", "Taxes"), deleted("docs")],
            "d2",
        ),
    );
    let tree = store.tree(drive);
    for kept in ["taxes", "taxes-2024"] {
        let item = tree.item(&id(kept)).unwrap().unwrap();
        assert_eq!(item.state, ItemState::Present, "{kept}");
        assert_eq!(tree.path_of(&id(kept)).unwrap(), None, "{kept}");
    }
    assert_eq!(tree.item(&id("notes")).unwrap().unwrap().state, WITH_FOLDER);
    let mut unreachable = without_path(&tree);
    unreachable.sort();
    assert_eq!(unreachable, vec![id("taxes"), id("taxes-2024")]);
    check_tree(&tree);
}

/// A restarted sequence takes a new generation: what the abandoned attempt listed does not
/// count as listed, and the folder it reported deleted takes its contents only when the new
/// attempt reports it again.
#[test]
fn a_restart_does_not_count_what_the_abandoned_attempt_listed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(
        &mut store,
        drive,
        &next(vec![folder("taxes", "docs", "Taxes")], "p2"),
    );
    assert_eq!(
        *abandon(&mut store, drive).unwrap().position(),
        Position::Changes(link("d1"))
    );
    apply(&mut store, drive, &last(vec![deleted("docs")], "d2"));
    let tree = store.tree(drive);
    for below in ["taxes", "taxes-2024", "notes"] {
        assert_eq!(
            tree.item(&id(below)).unwrap().unwrap().state,
            WITH_FOLDER,
            "{below}"
        );
    }
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    check_tree(&tree);
}

#[test]
fn a_page_is_applied_whole_or_not_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let before = all_items(&store.tree(drive));
    let status = store.tree(drive).status().unwrap();
    // Two roots, after a valid change in the same page: the whole page is refused.
    let refused = [
        last(
            vec![
                file("notes", "docs", "renamed.txt", 1),
                root(),
                root_with_id("other-root"),
            ],
            "bad",
        ),
        last(vec![file("loop", "loop", "self.txt", 1)], "bad"),
        last(
            vec![DeltaItem::Present(RemoteEntry {
                id: id("orphan"),
                parent: None,
                name: "orphan".to_owned(),
                kind: ItemKind::File,
                size: None,
                hash: None,
                etag: None,
                ctag: None,
                modified_ms: None,
            })],
            "bad",
        ),
        last(vec![file("huge", "root", "huge", u64::MAX)], "bad"),
    ];
    for page in &refused {
        let cursor = cursor(&store, drive);
        assert!(
            matches!(
                store.apply_delta_page(drive, &cursor, page),
                Err(Error::InvalidPage(_))
            ),
            "{page:?}"
        );
        assert_eq!(all_items(&store.tree(drive)), before);
        assert_eq!(store.tree(drive).status().unwrap(), status);
        assert_eq!(*cursor.position(), Position::Changes(link("d1")));
    }
}

/// A page belongs to the attempt it was fetched for, also when a restart or a resync leaves the
/// drive at the very position the page was fetched from.
#[test]
fn a_page_fetched_with_an_old_cursor_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let pages = first_enumeration();
    let refused = |store: &mut Store, old: &Cursor, page: &DeltaPage| {
        let before = all_items(&store.tree(drive));
        assert!(matches!(
            store.apply_delta_page(drive, old, page),
            Err(Error::StaleCursor)
        ));
        assert_eq!(all_items(&store.tree(drive)), before);
    };
    let start = cursor(&store, drive);
    apply(&mut store, drive, &pages[0]);
    // Fetched with the start cursor, but the drive has moved on.
    refused(&mut store, &start, &pages[1]);
    // The next link expired: the sequence starts again, a page fetched before is refused, and so
    // is one fetched from the start before.
    let resumed = cursor(&store, drive);
    let again = abandon(&mut store, drive).unwrap();
    assert_eq!(*again.position(), Position::Start);
    refused(&mut store, &resumed, &pages[1]);
    refused(&mut store, &start, &pages[0]);
    for page in &pages {
        apply(&mut store, drive, page);
    }

    // The same with a delta link that stays, and with a full enumeration started twice.
    let changes = cursor(&store, drive);
    let again = abandon(&mut store, drive).unwrap();
    assert_eq!(changes.position(), again.position());
    refused(&mut store, &changes, &last(vec![deleted("docs")], "d2"));
    let first = resync(&mut store, drive, ResyncKind::UploadDifferences).unwrap();
    let second = resync(&mut store, drive, ResyncKind::UploadDifferences).unwrap();
    assert_eq!(first.position(), second.position());
    refused(&mut store, &first, &last(vec![root()], "d2"));
    assert!(apply(&mut store, drive, &last(vec![root()], "d2")).completed);
}

#[test]
fn a_resync_marks_what_it_did_not_list_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    assert_eq!(store.tree(drive).status().unwrap().resync, None);
    // Graph answered 410: enumerate everything again. Photos/a.jpg is gone without a word.
    assert_eq!(
        *resync(&mut store, drive, ResyncKind::ApplyDifferences)
            .unwrap()
            .position(),
        Position::Start
    );
    let status = store.tree(drive).status().unwrap();
    // The old tree stays whole while the new enumeration runs.
    assert_eq!(status.phase, TreePhase::Resync);
    assert!(status.complete() && !status.settled());
    assert_eq!(status.resync, Some(ResyncKind::ApplyDifferences));
    // Not reconciled before the enumeration ends.
    assert!(matches!(store.clear_resync(drive), Err(Error::Enumerating)));
    assert_eq!(summary(&store.tree(drive)).files, 4);
    apply(
        &mut store,
        drive,
        &next(
            vec![
                root(),
                folder("docs", "root", "Documents"),
                folder("taxes", "docs", "Taxes"),
            ],
            "r1",
        ),
    );
    // A next link that expired: the enumeration starts over, and what only the abandoned
    // attempt listed does not count as listed.
    abandon(&mut store, drive).unwrap();
    // A crash: the reopened database still knows a resync is running, and why.
    let drive_id_before = store.info().database_id.clone();
    store.close().unwrap();
    let mut store = my_drive_state::Store::open(dir.path(), &account(), None)
        .unwrap()
        .store;
    assert_eq!(store.info().database_id, drive_id_before);
    assert_eq!(
        store.tree(drive).status().unwrap().resync,
        Some(ResyncKind::ApplyDifferences)
    );
    apply(
        &mut store,
        drive,
        &next(vec![root(), folder("docs", "root", "Documents")], "r2"),
    );
    let applied = apply(
        &mut store,
        drive,
        &last(
            vec![
                file("notes", "docs", "notes.txt", 10),
                folder("photos", "root", "Photos"),
                file("readme", "root", "readme.md", 1),
            ],
            "d2",
        ),
    );
    assert!(applied.completed);
    // Taxes (listed only by the abandoned attempt), 2024.pdf and a.jpg.
    assert_eq!(applied.missing, 3);
    let tree = store.tree(drive);
    for gone in ["taxes", "taxes-2024", "a-jpg"] {
        let item = tree.item(&id(gone)).unwrap().unwrap();
        assert_eq!(item.state, MISSING, "{gone}");
        // It keeps what it was, for the engine to compare with its base.
        assert!(item.name.is_some());
    }
    assert_eq!(position(&store, drive), Position::Changes(link("d2")));
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    check_tree(&tree);
    // The resync stays until the engine has compared the enumeration with its base.
    assert_eq!(
        store.tree(drive).status().unwrap().resync,
        Some(ResyncKind::ApplyDifferences)
    );
    // An ordinary change sequence never marks anything missing.
    let applied = apply(&mut store, drive, &last(vec![], "d3"));
    assert_eq!(applied.missing, 0);
    assert!(store.clear_resync(drive).unwrap());
    assert_eq!(store.tree(drive).status().unwrap().resync, None);
    assert!(!store.clear_resync(drive).unwrap());
}

/// A second resync before the first was reconciled keeps the more careful kind.
#[test]
fn a_second_resync_keeps_the_more_careful_kind() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let resync = |store: &mut Store, kind| {
        resync(store, drive, kind).unwrap();
        store.tree(drive).status().unwrap().resync
    };
    assert_eq!(
        resync(&mut store, ResyncKind::UploadDifferences),
        Some(ResyncKind::UploadDifferences)
    );
    assert_eq!(
        resync(&mut store, ResyncKind::ApplyDifferences),
        Some(ResyncKind::UploadDifferences)
    );
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    assert!(store.clear_resync(drive).unwrap());
    assert_eq!(
        resync(&mut store, ResyncKind::ApplyDifferences),
        Some(ResyncKind::ApplyDifferences)
    );
    assert_eq!(
        resync(&mut store, ResyncKind::UploadDifferences),
        Some(ResyncKind::UploadDifferences)
    );
}

/// A drive's root is never deleted: a page that ends with it deleted, or as another kind of item,
/// is a provider fault and is refused, which changes nothing.
#[test]
fn a_tombstone_for_the_root_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let before = all_items(&store.tree(drive));
    let pages = [
        last(vec![deleted("root")], "d2"),
        // The root listed earlier in the same page, then reported deleted.
        last(
            vec![
                root(),
                file("readme", "root", "readme.md", 2),
                deleted("root"),
            ],
            "d2",
        ),
        // The root listed as a folder somewhere else.
        last(vec![folder("root", "docs", "Root")], "d2"),
    ];
    for page in &pages {
        let cursor = store.cursor(drive).unwrap();
        assert!(matches!(
            store.apply_delta_page(drive, &cursor, page),
            Err(Error::InvalidPage(_))
        ));
        assert_eq!(all_items(&store.tree(drive)), before);
        assert_eq!(position(&store, drive), Position::Changes(link("d1")));
    }
}

/// A full enumeration that ends without listing the root is not a whole answer: taking it
/// would leave every item without a path (and, after a resync, every item missing). The last
/// page is refused; the enumeration's other pages stay, and the old tree with them.
#[test]
fn a_full_enumeration_must_list_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    // The first enumeration.
    apply(
        &mut store,
        drive,
        &next(vec![folder("docs", "root", "Documents")], "p1"),
    );
    let cursor_now = store.cursor(drive).unwrap();
    assert!(matches!(
        store.apply_delta_page(drive, &cursor_now, &last(vec![], "d1")),
        Err(Error::InvalidPage(_))
    ));
    assert!(!store.tree(drive).status().unwrap().complete());
    apply(&mut store, drive, &last(vec![root()], "d1"));
    assert!(store.tree(drive).status().unwrap().complete());

    // A resync that lists everything but the root.
    resync(&mut store, drive, ResyncKind::UploadDifferences).unwrap();
    apply(
        &mut store,
        drive,
        &next(vec![folder("docs", "root", "Documents")], "r1"),
    );
    let before = all_items(&store.tree(drive));
    let cursor_now = store.cursor(drive).unwrap();
    assert!(matches!(
        store.apply_delta_page(drive, &cursor_now, &last(vec![], "d2")),
        Err(Error::InvalidPage(_))
    ));
    let tree = store.tree(drive);
    assert_eq!(all_items(&tree), before);
    assert_eq!(
        tree.item(&id("root")).unwrap().unwrap().state,
        ItemState::Present
    );
    assert_eq!(
        tree.path_of(&id("docs")).unwrap(),
        Some(path(&["Documents"]))
    );
    check_tree(&tree);
}

/// Graph can send one item more than once in a sequence, in one page or across pages: the
/// last entry is what the item is, whatever came before.
#[test]
fn an_item_sent_more_than_once_ends_as_its_last_entry() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(
        &mut store,
        drive,
        &next(
            vec![
                file("notes", "docs", "notes.txt", 11),
                file("notes", "root", "notes.txt", 12),
                deleted("readme"),
                file("readme", "root", "readme.md", 5),
                deleted("photos"),
            ],
            "p2",
        ),
    );
    apply(
        &mut store,
        drive,
        &last(
            vec![
                file("notes", "photos", "notes (1).txt", 13),
                folder("photos", "root", "Photos"),
                file("readme", "root", "readme.md", 6),
                deleted("readme"),
            ],
            "d2",
        ),
    );
    let tree = store.tree(drive);
    let notes = tree.item(&id("notes")).unwrap().unwrap();
    assert_eq!((notes.state, notes.size), (ItemState::Present, Some(13)));
    assert_eq!(
        tree.path_of(&id("notes")).unwrap(),
        Some(path(&["Photos", "notes (1).txt"]))
    );
    // Photos was deleted and then listed again: it and a.jpg stay.
    assert_eq!(
        tree.path_of(&id("a-jpg")).unwrap(),
        Some(path(&["Photos", "a.jpg"]))
    );
    assert_eq!(
        tree.item(&id("readme")).unwrap().unwrap().state,
        ItemState::Deleted
    );
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    check_tree(&tree);
}

#[test]
fn a_move_that_closes_a_loop_mid_sequence_never_hangs_a_reader() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    apply(
        &mut store,
        drive,
        &last(
            vec![
                root(),
                folder("a", "root", "A"),
                folder("b", "a", "B"),
                file("f", "b", "f.txt", 3),
            ],
            "d1",
        ),
    );
    // The provider moved A into B after moving B to the root, but the first page carries only
    // A's new place: A and B now point at each other.
    apply(&mut store, drive, &next(vec![folder("a", "b", "A")], "p1"));
    let tree = store.tree(drive);
    assert_eq!(tree.path_of(&id("a")).unwrap(), None);
    assert_eq!(tree.path_of(&id("f")).unwrap(), None);
    assert_eq!(without_path(&tree), [id("a"), id("b"), id("f")]);
    assert!(matches!(tree.folder(&id("a")), Err(Error::NotAFolder(_))));
    assert_eq!(tree.is_excluded(&id("f")).unwrap(), None);
    let in_loop = HeldBack {
        id: id("a"),
        reason: HeldReason::Loop,
        below: 2,
    };
    assert_eq!(
        tree.outline().unwrap().held_back(),
        std::slice::from_ref(&in_loop)
    );
    check_tree(&tree);
    // An unusable item in the loop is reported for itself, with as much below it.
    let broken = unusable("b", UnusableReason::Name, "B/", Some("a"));
    apply(&mut store, drive, &next(vec![broken], "p1b"));
    let tree = store.tree(drive);
    let unusable_too = HeldBack {
        id: id("b"),
        reason: HeldReason::Unusable(UnusableReason::Name),
        below: 2,
    };
    assert_eq!(tree.outline().unwrap().held_back(), [in_loop, unusable_too]);
    check_tree(&tree);
    // The next page closes the sequence and the loop.
    apply(
        &mut store,
        drive,
        &last(vec![folder("b", "root", "B")], "d2"),
    );
    let tree = store.tree(drive);
    assert_eq!(tree.path_of(&id("f")).unwrap(), Some(path(&["B", "f.txt"])));
    assert_eq!(tree.path_of(&id("a")).unwrap(), Some(path(&["B", "A"])));
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    check_tree(&tree);
}

#[test]
fn two_siblings_with_one_name_are_ambiguous_not_guessed() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    apply(
        &mut store,
        drive,
        &last(
            vec![
                root(),
                file("x1", "root", "same.txt", 1),
                file("x2", "root", "same.txt", 2),
            ],
            "d1",
        ),
    );
    assert_eq!(
        store.tree(drive).lookup(&["same.txt"]).unwrap(),
        Lookup::Ambiguous(vec![id("x1"), id("x2")])
    );
}

#[test]
fn names_linux_cannot_hold_are_kept_as_the_provider_sent_them() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let names = [
        "",
        ".",
        "..",
        "a/b",
        "nul\0byte",
        "\u{202e}gpj.exe",
        &"x".repeat(1000),
    ];
    let mut items = vec![root()];
    for (index, name) in names.iter().enumerate() {
        items.push(file(&format!("n{index}"), "root", name, 1));
    }
    apply(&mut store, drive, &last(items, "d1"));
    let tree = store.tree(drive);
    for (index, name) in names.iter().enumerate() {
        let item = tree.item(&id(&format!("n{index}"))).unwrap().unwrap();
        assert_eq!(item.name.as_deref(), Some(*name));
        assert_eq!(
            tree.path_of(&item.id).unwrap(),
            Some(vec![(*name).to_owned()])
        );
    }
    check_tree(&tree);
}

/// Packages (`OneNote` notebooks), shortcuts to other drives' folders and items of a kind this
/// version does not know are kept with their place in the tree, but are neither files nor
/// folders in the listing, and cannot be excluded.
#[test]
fn packages_shortcuts_and_unknown_items_are_items_but_not_folders() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let item = |item: &str, kind| {
        DeltaItem::Present(RemoteEntry {
            id: id(item),
            parent: Some(id("root")),
            name: item.to_owned(),
            kind,
            size: Some(99),
            hash: None,
            etag: None,
            ctag: None,
            modified_ms: None,
        })
    };
    let kinds = [
        ("notebook", ItemKind::Package),
        ("shared", ItemKind::Shortcut),
        ("strange", ItemKind::Unknown),
    ];
    let mut items = vec![root()];
    items.extend(kinds.iter().map(|(name, kind)| item(name, *kind)));
    apply(&mut store, drive, &last(items, "d1"));
    let tree = store.tree(drive);
    let top = tree.folder(&id("root")).unwrap();
    assert_eq!(top.subfolders, Vec::<my_drive_state::Subfolder>::new());
    assert_eq!((top.files, top.file_bytes), (0, 0));
    assert_eq!(summary(&tree), TreeSummary::default());
    for (name, kind) in kinds {
        let stored = tree.item(&id(name)).unwrap().unwrap();
        assert_eq!(stored.kind, Some(kind));
        assert_eq!(tree.path_of(&id(name)).unwrap(), Some(path(&[name])));
        assert!(matches!(tree.folder(&id(name)), Err(Error::NotAFolder(_))));
    }
    for (name, _) in kinds {
        assert!(matches!(
            store.set_exclusions(drive, &[id(name)]),
            Err(Error::NotAFolder(_))
        ));
    }
    check_tree(&store.tree(drive));
}

#[test]
fn exclusions_are_kept_by_id_through_renames_and_moves() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    store.set_exclusions(drive, &[id("taxes")]).unwrap();
    let tree = store.tree(drive);
    assert_eq!(tree.exclusions().unwrap(), [id("taxes")]);
    assert_eq!(tree.is_excluded(&id("taxes-2024")).unwrap(), Some(true));
    assert_eq!(tree.is_excluded(&id("notes")).unwrap(), Some(false));
    assert_eq!(
        summary(&tree),
        TreeSummary {
            folders: 3,
            kept_folders: 2,
            files: 4,
            kept_files: 3,
            bytes: 2511,
            kept_bytes: 511,
        }
    );
    // Renamed and moved, it stays excluded; a new folder elsewhere is kept by default.
    apply(
        &mut store,
        drive,
        &last(
            vec![
                folder("taxes", "photos", "Old taxes"),
                folder("new", "root", "New"),
            ],
            "d2",
        ),
    );
    let tree = store.tree(drive);
    assert_eq!(tree.is_excluded(&id("taxes-2024")).unwrap(), Some(true));
    assert_eq!(tree.is_excluded(&id("new")).unwrap(), Some(false));
    // Only present folders can be excluded; a refused list changes nothing.
    for bad in ["notes", "root", "unknown"] {
        assert!(matches!(
            store.set_exclusions(drive, &[id("docs"), id(bad)]),
            Err(Error::NotAFolder(refused)) if refused == id(bad)
        ));
    }
    assert_eq!(store.tree(drive).exclusions().unwrap(), [id("taxes")]);
    // Replaced whole; duplicates are one.
    store
        .set_exclusions(drive, &[id("docs"), id("photos"), id("docs")])
        .unwrap();
    assert_eq!(
        store.tree(drive).exclusions().unwrap(),
        [id("docs"), id("photos")]
    );
    store.set_exclusions(drive, &[]).unwrap();
    assert_eq!(
        store.tree(drive).exclusions().unwrap(),
        Vec::<ItemId>::new()
    );
}

#[test]
fn drives_are_found_again_and_unknown_ones_refused() {
    use my_drive_state::{DriveId, HashKind};
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    // Adding the same drive again finds it.
    assert_eq!(
        store.add_drive(&drive_id(), HashKind::QuickXor).unwrap(),
        drive
    );
    assert_eq!(store.drive(&drive_id()).unwrap(), Some(drive));
    assert_eq!(store.drive(&DriveId::new("absent").unwrap()).unwrap(), None);
    // A key of another database's second drive names nothing here.
    let other_dir = tempfile::tempdir().unwrap();
    let (mut other, _) = store_in(other_dir.path());
    let second = other
        .add_drive(&DriveId::new("second").unwrap(), HashKind::QuickXor)
        .unwrap();
    let start = other.cursor(second).unwrap();
    assert!(matches!(store.cursor(second), Err(Error::UnknownDrive)));
    assert!(matches!(
        store.recover(second, &start, Failure::LinkRefused),
        Err(Error::UnknownDrive)
    ));
    assert!(matches!(
        store.apply_delta_page(second, &start, &last(vec![], "x")),
        Err(Error::UnknownDrive)
    ));
    assert!(matches!(
        store.set_exclusions(second, &[]),
        Err(Error::UnknownDrive)
    ));
    assert!(matches!(
        store.tree(second).status(),
        Err(Error::UnknownDrive)
    ));
}

#[test]
fn the_link_is_never_printed() {
    let page = last(vec![], "SECRET-TOKEN");
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    apply(&mut store, drive, &last(vec![root()], "SECRET-TOKEN"));
    let printed = format!("{page:?} {:?}", cursor(&store, drive));
    assert!(!printed.contains("SECRET"), "{printed}");
    assert!(matches!(page.link, PageLink::Final(_)));
}

/// A folder that was synced comes back without a usable name: it and what is below it still
/// exist (nothing is deleted or missing, in changes or in a full enumeration), have no path, are
/// reported, and come back whole once the provider describes the folder again.
#[test]
fn an_unusable_folder_holds_back_what_is_below_it_and_loses_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    store.set_exclusions(drive, &[id("taxes")]).unwrap();
    let broken = unusable("docs", UnusableReason::Name, "Docu/ments", Some("root"));
    let applied = apply(&mut store, drive, &last(vec![broken.clone()], "d2"));
    assert_eq!(
        (applied.present, applied.unusable, applied.deleted),
        (0, 1, 0)
    );

    let check = |store: &Store| {
        let tree = store.tree(drive);
        assert!(tree.status().unwrap().settled());
        for held in ["docs", "taxes", "taxes-2024", "notes"] {
            let item = tree.item(&id(held)).unwrap().unwrap();
            assert_eq!(item.state, ItemState::Present, "{held}");
            assert_eq!(tree.path_of(&id(held)).unwrap(), None, "{held}");
        }
        let mut unreachable = without_path(&tree);
        unreachable.sort();
        assert_eq!(
            unreachable,
            [id("docs"), id("notes"), id("taxes"), id("taxes-2024")]
        );
        assert_eq!(tree.lookup(&["Docu/ments"]).unwrap(), Lookup::NotFound);
        assert!(matches!(
            tree.folder(&id("docs")),
            Err(Error::NotAFolder(_))
        ));
        assert_eq!(tree.is_excluded(&id("notes")).unwrap(), None);
        let outline = tree.outline().unwrap();
        assert_eq!(
            outline.held_back(),
            [HeldBack {
                id: id("docs"),
                reason: HeldReason::Unusable(UnusableReason::Name),
                below: 3,
            }]
        );
        let described = tree.describe(&outline.held_back()[0]).unwrap();
        assert_eq!(described.item.unwrap().name.as_deref(), Some("Docu/ments"));
        assert_eq!(described.parent_path, Some(vec![]));
        // What the listing counts is what can sync.
        assert_eq!(summary(&tree).files, 2);
        // The choice not to keep Taxes is not forgotten meanwhile.
        assert_eq!(tree.exclusions().unwrap(), [id("taxes")]);
        check_tree(&tree);
    };
    check(&store);

    // The same in a full enumeration: listed, so not missing.
    resync(&mut store, drive, ResyncKind::UploadDifferences).unwrap();
    let applied = apply(
        &mut store,
        drive,
        &last(
            vec![
                root(),
                broken,
                folder("taxes", "docs", "Taxes"),
                file("taxes-2024", "taxes", "2024.pdf", 2000),
                file("notes", "docs", "notes.txt", 10),
                folder("photos", "root", "Photos"),
                file("a-jpg", "photos", "a.jpg", 500),
                file("readme", "root", "readme.md", 1),
            ],
            "d3",
        ),
    );
    assert_eq!(applied.missing, 0);
    check(&store);

    apply(
        &mut store,
        drive,
        &last(vec![folder("docs", "root", "Documents")], "d4"),
    );
    let tree = store.tree(drive);
    assert_eq!(
        tree.path_of(&id("taxes-2024")).unwrap(),
        Some(path(&["Documents", "Taxes", "2024.pdf"]))
    );
    assert_eq!(tree.outline().unwrap().held_back(), []);
    assert_eq!(without_path(&tree), Vec::<ItemId>::new());
    check_tree(&tree);
}

/// An item that comes back without a parent is not deleted with the folder it was last seen in,
/// since it may have left it; one whose parent is known goes with it; and a tombstone of its
/// own deletes either.
#[test]
fn an_unusable_item_is_deleted_only_when_the_provider_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(
        &mut store,
        drive,
        &last(
            vec![
                unusable("notes", UnusableReason::NoParent, "notes.txt", None),
                unusable("taxes", UnusableReason::Name, "Ta/xes", Some("docs")),
            ],
            "d2",
        ),
    );
    apply(&mut store, drive, &last(vec![deleted("docs")], "d3"));
    let state = |store: &Store, item: &str| {
        let tree = store.tree(drive);
        tree.item(&id(item)).unwrap().unwrap().state
    };
    assert_eq!(state(&store, "notes"), ItemState::Present);
    for gone in ["taxes", "taxes-2024"] {
        assert_eq!(state(&store, gone), WITH_FOLDER, "{gone}");
    }
    let tree = store.tree(drive);
    let outline = tree.outline().unwrap();
    assert_eq!(outline.held_back().len(), 1);
    let described = tree.describe(&outline.held_back()[0]).unwrap();
    assert_eq!(described.item.unwrap().id, id("notes"));
    assert_eq!(described.parent_path, None);
    apply(&mut store, drive, &last(vec![deleted("notes")], "d4"));
    assert_eq!(state(&store, "notes"), ItemState::Deleted);
    // One whose deletion the provider never mentions ends with the next full enumeration.
    apply(
        &mut store,
        drive,
        &last(
            vec![unusable("a-jpg", UnusableReason::NoParent, "a.jpg", None)],
            "d5",
        ),
    );
    apply(&mut store, drive, &last(vec![deleted("photos")], "d6"));
    assert_eq!(state(&store, "a-jpg"), ItemState::Present);
    resync(&mut store, drive, ResyncKind::UploadDifferences).unwrap();
    apply(&mut store, drive, &last(vec![root()], "d7"));
    assert_eq!(state(&store, "a-jpg"), MISSING);
    check_tree(&store.tree(drive));
}

#[test]
fn an_unusable_item_that_breaks_the_databases_own_rules_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let mut as_usable = file("x", "root", "x", 1);
    if let DeltaItem::Present(entry) = &mut as_usable {
        entry.kind = ItemKind::Unusable(UnusableReason::Name);
    }
    for item in [
        unusable("x", UnusableReason::OwnParent, "x", Some("x")),
        unusable("root", UnusableReason::Name, "root", None),
        as_usable,
    ] {
        let cursor = store.cursor(drive).unwrap();
        assert!(matches!(
            store.apply_delta_page(drive, &cursor, &last(vec![item], "bad")),
            Err(Error::InvalidPage(_))
        ));
    }
}

/// Between a sequence's first page and its last the tree is a mixture, and a restart does not
/// make it whole: planning then would see Documents deleted with the Taxes folder that was
/// moved out of it in it.
#[test]
fn an_abandoned_sequence_leaves_the_tree_unsettled_until_one_completes() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    // Restarting when nothing is in progress loses nothing.
    abandon(&mut store, drive).unwrap();
    assert!(store.tree(drive).status().unwrap().settled());
    apply(&mut store, drive, &next(vec![deleted("docs")], "p2"));
    assert_eq!(
        store.tree(drive).status().unwrap().phase,
        TreePhase::Changing
    );
    assert_eq!(
        *abandon(&mut store, drive).unwrap().position(),
        Position::Changes(link("d1"))
    );
    store.close().unwrap();
    let mut store = Store::open(dir.path(), &account(), None).unwrap().store;
    assert_eq!(
        store.tree(drive).status().unwrap().phase,
        TreePhase::Changing
    );
    apply(
        &mut store,
        drive,
        &last(
            vec![deleted("docs"), folder("taxes", "root", "Taxes")],
            "d2",
        ),
    );
    let tree = store.tree(drive);
    assert!(tree.status().unwrap().settled());
    assert_eq!(
        tree.path_of(&id("taxes-2024")).unwrap(),
        Some(path(&["Taxes", "2024.pdf"]))
    );
}

/// A full enumeration that lists the drive's root under a new id takes it in: the old root is
/// missing, never deleted, and so is every item whose id changed with it.
#[test]
fn a_full_enumeration_takes_in_a_root_with_a_new_id() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let before = all_items(&store.tree(drive));
    // A change sequence cannot: it lists only what changed. It says what to do instead.
    let cursor_now = store.cursor(drive).unwrap();
    assert!(matches!(
        store.apply_delta_page(
            drive,
            &cursor_now,
            &last(vec![root_with_id("new-root")], "d2")
        ),
        Err(Error::RootReplaced)
    ));
    assert_eq!(all_items(&store.tree(drive)), before);

    resync(&mut store, drive, ResyncKind::UploadDifferences).unwrap();
    apply(
        &mut store,
        drive,
        &next(vec![root_with_id("new-root")], "r1"),
    );
    // The attempt is abandoned, and the next one lists the old root again, then the new one:
    // whichever root an attempt lists first is the root, and it lists only one.
    abandon(&mut store, drive).unwrap();
    apply(&mut store, drive, &next(vec![root()], "r2"));
    assert_eq!(
        store.tree(drive).root().unwrap().unwrap().id.as_str(),
        "root"
    );
    let cursor_now = store.cursor(drive).unwrap();
    assert!(matches!(
        store.apply_delta_page(
            drive,
            &cursor_now,
            &last(vec![root_with_id("new-root")], "d2")
        ),
        Err(Error::InvalidPage(_))
    ));
    abandon(&mut store, drive).unwrap();
    let applied = apply(
        &mut store,
        drive,
        &last(
            vec![
                root_with_id("new-root"),
                folder("new-docs", "new-root", "Documents"),
                file("notes", "new-docs", "notes.txt", 10),
            ],
            "d2",
        ),
    );
    assert!(applied.completed);
    let tree = store.tree(drive);
    assert_eq!(tree.root().unwrap().unwrap().id.as_str(), "new-root");
    for gone in ["root", "docs", "taxes", "taxes-2024", "photos"] {
        assert_eq!(
            tree.item(&id(gone)).unwrap().unwrap().state,
            MISSING,
            "{gone}"
        );
    }
    // An item that kept its id is the same item.
    assert_eq!(
        tree.path_of(&id("notes")).unwrap(),
        Some(path(&["Documents", "notes.txt"]))
    );
    assert_eq!(
        tree.status().unwrap().resync,
        Some(ResyncKind::UploadDifferences)
    );
    check_tree(&tree);
}

/// Fails the drive's cursor `times` times for `failure`; what each time led to, as whether it was
/// a retry and the position.
fn fail(store: &mut Store, drive: DriveKey, failure: Failure, times: u32) -> Vec<(bool, Position)> {
    (0..times)
        .map(|_| {
            let failed = cursor(store, drive);
            let recovery = store.recover(drive, &failed, failure).unwrap();
            let (retry, next) = match recovery {
                Recovery::Retry(next) => (true, next),
                Recovery::GiveUp(next) => (false, next),
            };
            assert_eq!(next, cursor(store, drive));
            (retry, next.position().clone())
        })
        .collect()
}

/// The way out of a page that cannot be taken, or a next link that cannot be followed: the
/// sequence again, then everything again, then giving up; and the tree keeps what it had.
#[test]
fn a_refused_page_leads_to_a_restart_then_a_full_enumeration_then_giving_up() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let before = all_items(&store.tree(drive));
    let changes = Position::Changes(link("d1"));
    assert_eq!(MAX_FAILURES, 3);
    assert_eq!(
        fail(&mut store, drive, Failure::PageRefused, 2),
        [(true, changes.clone()), (true, changes)]
    );
    // Nothing was applied, so the tree is as settled as it was.
    assert!(store.tree(drive).status().unwrap().settled());
    assert_eq!(
        fail(&mut store, drive, Failure::PageRefused, 1),
        [(true, Position::Start)]
    );
    let status = store.tree(drive).status().unwrap();
    assert_eq!(
        (status.phase, status.resync),
        (TreePhase::Resync, Some(ResyncKind::UploadDifferences))
    );
    // The count survives a restart of the program.
    store.close().unwrap();
    let mut store = Store::open(dir.path(), &account(), None).unwrap().store;
    assert_eq!(
        fail(&mut store, drive, Failure::PageRefused, 2),
        [(false, Position::Start), (false, Position::Start)]
    );
    assert_eq!(all_items(&store.tree(drive)), before);

    // Given up is not for ever: a good answer is taken when it comes, and the first sequence of
    // changes that completes starts the count again.
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(&mut store, drive, &last(vec![], "d2"));
    apply(&mut store, drive, &next(vec![], "p"));
    assert_eq!(
        fail(&mut store, drive, Failure::LinkRefused, 1),
        [(true, Position::Changes(link("d2")))]
    );
    // A delta link that is refused has nothing before it but everything.
    assert_eq!(
        fail(&mut store, drive, Failure::LinkRefused, 1),
        [(true, Position::Start)]
    );
}

/// Resyncs, whoever asks for them, count like any other failure: a provider that answers every
/// delta link with one does not make the drive be listed for ever.
#[test]
fn resyncs_without_an_end_are_given_up() {
    for failure in [
        Failure::Resync(ResyncKind::ApplyDifferences),
        Failure::Resync(ResyncKind::UploadDifferences),
        Failure::RootReplaced,
        Failure::LinkRefused,
    ] {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, drive) = store_in(dir.path());
        let mut enumerate_and_fail = || {
            for page in first_enumeration() {
                apply(&mut store, drive, &page);
            }
            fail(&mut store, drive, failure, 1)
        };
        for _ in 0..MAX_FAILURES {
            assert_eq!(enumerate_and_fail(), [(true, Position::Start)]);
        }
        // From now on each try is one enumeration, after the long wait.
        for _ in 0..2 {
            assert_eq!(enumerate_and_fail(), [(false, Position::Start)]);
        }
        let expected = match failure {
            Failure::Resync(kind) => kind,
            _ => ResyncKind::UploadDifferences,
        };
        assert_eq!(
            store.tree(drive).status().unwrap().resync,
            Some(expected),
            "{failure:?}"
        );
    }
}

/// A resync answered to a request that had no link leaves nothing to try.
#[test]
fn a_resync_at_the_start_is_given_up_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for failure in [
        Failure::Resync(ResyncKind::ApplyDifferences),
        Failure::LinkRefused,
    ] {
        assert_eq!(
            fail(&mut store, drive, failure, 1),
            [(false, Position::Start)]
        );
        // The first enumeration is still the first: there is nothing to reconcile.
        assert_eq!(store.tree(drive).status().unwrap().resync, None);
    }
    // A cursor that is not the drive's says nothing about where it is now.
    let old = cursor(&store, drive);
    abandon(&mut store, drive).unwrap();
    assert!(matches!(
        store.recover(drive, &old, Failure::LinkRefused),
        Err(Error::StaleCursor)
    ));
}

/// A server can hand out new links for ever: the same link again is refused at once, and pages
/// that list nothing new are, after a bound that empty and repeated pages of a sequence that
/// does end stay far below.
#[test]
fn a_sequence_that_brings_nothing_new_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(&mut store, drive, &next(vec![], "same"));
    let resume = store.cursor(drive).unwrap();
    assert!(matches!(
        store.apply_delta_page(
            drive,
            &resume,
            &next(vec![file("new", "root", "n", 1)], "same")
        ),
        Err(Error::Endless)
    ));

    // The same item again and again counts as nothing new; an item not listed before starts
    // the count again, whatever kind of entry it is.
    let news = [
        file("new", "root", "new.txt", 1),
        deleted("readme"),
        unusable("odd", UnusableReason::NoParent, "odd", None),
    ];
    let mut page = 0_u32;
    for item in news {
        apply(
            &mut store,
            drive,
            &next(vec![item.clone()], &format!("n{page}")),
        );
        page += 1;
        for _ in 0..MAX_IDLE_PAGES {
            apply(
                &mut store,
                drive,
                &next(vec![item.clone()], &format!("n{page}")),
            );
            page += 1;
        }
    }
    let before = store.tree(drive).status().unwrap();
    let resume = store.cursor(drive).unwrap();
    assert!(matches!(
        store.apply_delta_page(drive, &resume, &next(vec![], "one-too-many")),
        Err(Error::Endless)
    ));
    assert_eq!(store.tree(drive).status().unwrap(), before);
    // The end is still the end.
    let recovery = store.recover(drive, &resume, Failure::LinkRefused).unwrap();
    assert_eq!(recovery, Recovery::Retry(cursor(&store, drive)));
    assert_eq!(position(&store, drive), Position::Changes(link("d1")));
    apply(&mut store, drive, &next(vec![], "again"));
    assert!(apply(&mut store, drive, &last(vec![], "d2")).completed);
}

/// Sizes no drive has do not make the tree unreadable.
#[test]
fn absurd_sizes_do_not_break_the_listing() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let largest = i64::MAX.unsigned_abs();
    apply(
        &mut store,
        drive,
        &last(
            vec![
                root(),
                folder("d", "root", "D"),
                file("a", "d", "a", largest),
                file("b", "d", "b", largest),
                file("c", "root", "c", largest),
                file("e", "root", "e", largest),
            ],
            "d1",
        ),
    );
    let tree = store.tree(drive);
    let summary = common::summary(&tree);
    assert_eq!(summary.files, 4);
    assert!(summary.bytes >= largest);
    let top = tree.folder(&id("root")).unwrap();
    assert_eq!((top.files, top.file_bytes), (2, largest));
    let outline = tree.outline().unwrap();
    assert_eq!(outline.contents(&id("d")).unwrap().bytes, largest);
}

/// A reader sees one state of the tree through any number of reads, while the writer goes on.
#[test]
fn a_consistent_read_does_not_see_a_page_applied_meanwhile() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let reader = store.reader().unwrap();
    let tree = reader.tree(drive);
    let (before, during) = tree
        .consistent(|tree| {
            let before = (tree.status()?, tree.folder(&id("root"))?);
            apply(&mut store, drive, &last(vec![deleted("docs")], "d2"));
            Ok((before, (tree.status()?, tree.folder(&id("root"))?)))
        })
        .unwrap();
    assert_eq!(before, during);
    // It ends with the closure, whatever that returns.
    assert_eq!(tree.folder(&id("root")).unwrap().subfolders.len(), 1);
    assert!(matches!(
        tree.consistent(|_| Err::<(), _>(Error::UnknownDrive)),
        Err(Error::UnknownDrive)
    ));
    apply(&mut store, drive, &last(vec![deleted("photos")], "d3"));
    assert_eq!(tree.folder(&id("root")).unwrap().subfolders, []);
}

/// What a sequence did not say is no fact: what went with a folder, and what a full enumeration
/// did not list, may be acted on only when one more sequence of changes ended without it.
#[test]
fn an_inferred_absence_waits_for_one_more_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let fate = |store: &Store, item: &str| {
        store
            .tree(drive)
            .settled(|tree| tree.fate(&id(item)))
            .unwrap()
    };
    apply(&mut store, drive, &last(vec![deleted("docs")], "d2"));
    // Not even the folder the provider did report: with it would go what is in it.
    for wait in ["docs", "taxes", "taxes-2024", "notes"] {
        assert!(matches!(fate(&store, wait), Fate::Wait(_)), "{wait}");
    }
    // The next sequence lists one of them after all: it was moved out.
    apply(
        &mut store,
        drive,
        &last(
            vec![
                file("taxes-2024", "root", "2024.pdf", 2000),
                deleted("docs"),
            ],
            "d3",
        ),
    );
    assert!(matches!(fate(&store, "taxes-2024"), Fate::Present(_)));
    for gone in ["docs", "taxes", "notes"] {
        assert!(matches!(fate(&store, gone), Fate::Gone(_)), "{gone}");
    }
    assert_eq!(
        store.tree(drive).item(&id("notes")).unwrap().unwrap().state,
        ItemState::WentWithFolder(Certainty::Confirmed)
    );
    assert_eq!(fate(&store, "never"), Fate::Unknown);

    // A full enumeration leaves out a folder and what is in it, by mistake.
    resync(&mut store, drive, ResyncKind::ApplyDifferences).unwrap();
    let applied = apply(
        &mut store,
        drive,
        &last(
            vec![root(), file("taxes-2024", "root", "2024.pdf", 2000)],
            "d4",
        ),
    );
    assert_eq!(applied.missing, 3);
    for wait in ["photos", "a-jpg", "readme"] {
        assert!(matches!(fate(&store, wait), Fate::Wait(_)), "{wait}");
    }
    // A sequence that does not end confirms nothing, and nothing is read as settled in it.
    apply(&mut store, drive, &next(vec![], "p"));
    assert!(matches!(
        store.tree(drive).settled(|_| Ok(())),
        Err(Error::NotSettled)
    ));
    // The one that ends lists one of them after all, and confirms the others.
    let one = file("readme", "root", "readme.md", 1);
    apply(&mut store, drive, &last(vec![one], "d5"));
    assert!(matches!(fate(&store, "readme"), Fate::Present(_)));
    for gone in ["photos", "a-jpg"] {
        assert!(matches!(fate(&store, gone), Fate::Gone(_)), "{gone}");
    }
    check_tree(&store.tree(drive));
}

/// A folder restored from the recycle bin and listed alone: what is in it is not known, so the
/// drive is listed in full before anything is planned, instead of the folder showing empty.
#[test]
fn a_folder_that_comes_back_alone_is_not_taken_as_empty() {
    // Whatever the provider said about what was in it, and however long ago.
    let deletions = [
        vec![deleted("docs")],
        vec![
            deleted("docs"),
            deleted("taxes"),
            deleted("taxes-2024"),
            deleted("notes"),
        ],
    ];
    for deletion in deletions {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, drive) = store_in(dir.path());
        for page in first_enumeration() {
            apply(&mut store, drive, &page);
        }
        apply(&mut store, drive, &last(deletion, "d2"));
        apply(&mut store, drive, &last(vec![], "d3"));
        // The first attempt at the sequence is lost after the folder; it still counts.
        let back = folder("docs", "root", "Documents");
        apply(&mut store, drive, &next(vec![back.clone()], "p"));
        abandon(&mut store, drive).unwrap();
        let applied = apply(&mut store, drive, &last(vec![back], "d4"));
        assert!(applied.completed);
        assert_eq!(applied.relisting, Relisting::Now);
        assert_eq!(position(&store, drive), Position::Start);
        let status = store.tree(drive).status().unwrap();
        assert!(!status.settled() && status.complete());
        // Nothing is in doubt but that folder: it is no resync to reconcile.
        assert_eq!(status.resync, None);
        for page in first_enumeration() {
            apply(&mut store, drive, &page);
        }
        let tree = store.tree(drive);
        assert!(tree.status().unwrap().settled());
        assert_eq!(
            tree.path_of(&id("taxes-2024")).unwrap(),
            Some(path(&["Documents", "Taxes", "2024.pdf"]))
        );
        check_tree(&tree);
        // It is not listed again and again.
        let applied = apply(
            &mut store,
            drive,
            &last(vec![folder("docs", "root", "Docs")], "d5"),
        );
        assert_eq!(applied.relisting, Relisting::No);
    }
}

/// The same when nothing known of the folder says that something is missing: a file moved into it
/// just before both were deleted is known by a tombstone that does not say where it was.
#[test]
fn a_folder_that_comes_back_is_listed_whatever_is_known_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let gone = vec![deleted("photos"), deleted("a-jpg"), deleted("readme")];
    apply(&mut store, drive, &last(gone, "d2"));
    // A file that comes back holds nothing.
    let a_file = last(vec![file("readme", "root", "readme.md", 1)], "d3");
    assert_eq!(apply(&mut store, drive, &a_file).relisting, Relisting::No);
    // A server that brings a folder back in every sequence has the drive listed again and again,
    // but not without a pause.
    let mut asked = Vec::new();
    for _ in 0..=MAX_FAILURES {
        let back = last(vec![folder("photos", "root", "Photos")], "d4");
        asked.push(apply(&mut store, drive, &back).relisting);
        apply(&mut store, drive, &last(vec![root()], "d5"));
    }
    assert_eq!(
        asked,
        [
            Relisting::Now,
            Relisting::Now,
            Relisting::Now,
            Relisting::Later
        ]
    );
    // One sequence of changes without it, and the count starts again.
    apply(&mut store, drive, &last(vec![], "d6"));
    let back = last(vec![folder("photos", "root", "Photos")], "d7");
    assert_eq!(apply(&mut store, drive, &back).relisting, Relisting::Now);
}

/// The provider says a folder is deleted and lists items in it, or lists items in a folder it
/// never showed: they are held back and reported, and the folder's absence is not acted on.
#[test]
fn present_items_in_a_folder_that_is_gone_hold_it_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(
        &mut store,
        drive,
        &last(
            vec![
                deleted("docs"),
                deleted("taxes"),
                file("taxes-2024", "taxes", "2024.pdf", 2001),
                file("stray", "nowhere", "stray.txt", 1),
            ],
            "d2",
        ),
    );
    // However many sequences pass.
    for round in 0..3 {
        let tree = store.tree(drive);
        for held in ["docs", "taxes", "taxes-2024", "stray"] {
            assert!(
                matches!(
                    tree.settled(|tree| tree.fate(&id(held))).unwrap(),
                    Fate::Wait(_)
                ),
                "{held}"
            );
        }
        assert!(tree.item(&id("docs")).unwrap().unwrap().held);
        assert_eq!(
            tree.outline().unwrap().held_back(),
            [
                HeldBack {
                    id: id("nowhere"),
                    reason: HeldReason::FolderUnknown,
                    below: 1,
                },
                HeldBack {
                    id: id("taxes"),
                    reason: HeldReason::FolderGone,
                    below: 1,
                },
            ]
        );
        check_tree(&tree);
        let token = format!("e{round}");
        apply(&mut store, drive, &last(vec![], &token));
    }
    // The item is deleted too: now all of it is gone.
    apply(&mut store, drive, &last(vec![deleted("taxes-2024")], "d3"));
    apply(&mut store, drive, &last(vec![], "d4"));
    for gone in ["docs", "taxes", "taxes-2024", "notes"] {
        assert!(
            matches!(
                store
                    .tree(drive)
                    .settled(|tree| tree.fate(&id(gone)))
                    .unwrap(),
                Fate::Gone(_)
            ),
            "{gone}"
        );
    }
}

/// The root is judged by what a whole page says of it, not by one entry on the way.
#[test]
fn the_root_is_judged_after_the_whole_page() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    // Reported deleted, then listed: it is there.
    apply(
        &mut store,
        drive,
        &last(vec![deleted("root"), root()], "d2"),
    );
    assert_eq!(store.tree(drive).root().unwrap().unwrap().id, id("root"));
    // A tombstone for a root the drive does not have takes nothing from it.
    let other = DeltaItem::Deleted(Tombstone {
        id: id("other"),
        parent: None,
        name: None,
        kind: Some(ItemKind::Root),
    });
    apply(&mut store, drive, &last(vec![other], "d2"));
    // Reported deleted, and another in its place: only a full enumeration can take that in.
    let page = last(vec![deleted("root"), root_with_id("new-root")], "d3");
    let changes = cursor(&store, drive);
    assert!(matches!(
        store.apply_delta_page(drive, &changes, &page),
        Err(Error::RootReplaced)
    ));
    store
        .recover(drive, &changes, Failure::RootReplaced)
        .unwrap();
    apply(&mut store, drive, &page);
    let tree = store.tree(drive);
    assert_eq!(tree.root().unwrap().unwrap().id, id("new-root"));
    check_tree(&tree);
}

/// The user's choices can be changed while one of the folders is gone or cannot be used.
#[test]
fn exclusions_already_made_are_kept_whatever_became_of_the_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let chosen = [id("docs"), id("taxes")];
    store.set_exclusions(drive, &chosen).unwrap();
    apply(
        &mut store,
        drive,
        &last(
            vec![
                deleted("taxes"),
                unusable("docs", UnusableReason::Name, "Do/cs", Some("root")),
            ],
            "d2",
        ),
    );
    let revision = |store: &Store| store.tree(drive).status().unwrap().revision;
    let before = revision(&store);
    let more = [id("docs"), id("taxes"), id("photos")];
    store.set_exclusions(drive, &more).unwrap();
    // What is kept changed, so what was worked out from it is out of date.
    assert_eq!(revision(&store), before + 1);
    store.set_exclusions(drive, &more).unwrap();
    assert_eq!(revision(&store), before + 1);
    // Given up, it is like any other folder that cannot be chosen now.
    store.set_exclusions(drive, &[id("photos")]).unwrap();
    assert!(matches!(
        store.set_exclusions(drive, &chosen),
        Err(Error::NotAFolder(_))
    ));
    assert_eq!(store.tree(drive).exclusions().unwrap(), [id("photos")]);
}

#[test]
fn a_path_typed_in_another_case_is_found_or_reported_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(
        &mut store,
        drive,
        &last(
            vec![
                file("twin-1", "docs", "Twin.txt", 1),
                file("twin-2", "docs", "TWIN.txt", 1),
            ],
            "d2",
        ),
    );
    let tree = store.tree(drive);
    assert_eq!(tree.lookup(&["documents"]).unwrap(), Lookup::NotFound);
    let found = |path: &[&str]| match tree.lookup_any_case(path).unwrap() {
        Lookup::Found(item) => item.id,
        other => panic!("{other:?}"),
    };
    assert_eq!(found(&["documents", "TAXES", "2024.PDF"]), id("taxes-2024"));
    // Byte for byte comes first.
    assert_eq!(found(&["DOCUMENTS", "TWIN.txt"]), id("twin-2"));
    assert_eq!(
        tree.lookup_any_case(&["Documents", "twin.txt"]).unwrap(),
        Lookup::Ambiguous(vec![id("twin-1"), id("twin-2")])
    );
    assert_eq!(
        tree.lookup_any_case(&["Documents", "none"]).unwrap(),
        Lookup::NotFound
    );
}

#[test]
fn the_whole_drive_is_read_in_pages() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let tree = store.tree(drive);
    let all = tree.items(None, usize::MAX).unwrap();
    assert_eq!(all.len(), 8);
    let first = tree.items(None, 5).unwrap();
    let rest = tree.items(Some(&first[4].id), 5).unwrap();
    assert_eq!((first.len(), rest.len()), (5, 3));
    assert_eq!([first, rest].concat(), all);
    assert_eq!(tree.items(Some(&all[7].id), 5).unwrap(), []);
}

/// A provider that keeps saying "deleted" and "there" of a folder in one sequence does not have
/// the whole drive listed for it each time: the folder was there before, with what was in it.
#[test]
fn a_folder_deleted_and_listed_in_one_sequence_did_not_come_back() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    apply(&mut store, drive, &last(vec![deleted("notes")], "d2"));
    let docs = folder("docs", "root", "Documents");
    // Also when an attempt was given up between the two entries.
    apply(&mut store, drive, &next(vec![deleted("docs")], "p"));
    abandon(&mut store, drive).unwrap();
    let applied = apply(
        &mut store,
        drive,
        &last(vec![docs.clone(), deleted("docs"), docs.clone()], "d3"),
    );
    assert!(applied.completed);
    assert_eq!(applied.relisting, Relisting::No);
    // One that was gone before is back, however often the sequence turns it.
    apply(&mut store, drive, &last(vec![deleted("docs")], "d4"));
    let applied = apply(
        &mut store,
        drive,
        &last(vec![docs.clone(), deleted("docs"), docs], "d5"),
    );
    assert_eq!(applied.relisting, Relisting::Now);
}
