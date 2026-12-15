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
    Contents, Cursor, DeltaItem, Error, ItemId, ItemKind, ItemState, Lookup, PageLink, RemoteEntry,
    ResyncKind, Store, Tombstone, TreeSummary, fuzzing::check_tree,
};

/// A small drive: Documents/{Taxes/2024.pdf, notes.txt}, Photos/a.jpg, readme.md.
fn first_enumeration() -> Vec<my_drive_state::DeltaPage> {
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
    assert_eq!(cursor(&store, drive), Cursor::Start);
    let status = store.tree(drive).status().unwrap();
    assert!(!status.complete && status.enumerating && !status.in_progress);
    let pages = first_enumeration();

    let applied = apply(&mut store, drive, &pages[0]);
    assert_eq!((applied.present, applied.completed), (2, false));
    assert_eq!(cursor(&store, drive), Cursor::Resume(link("p1")));
    // The file whose parent has not arrived has no path yet, and is not counted.
    let tree = store.tree(drive);
    assert_eq!(tree.path_of(&id("taxes-2024")).unwrap(), None);
    assert_eq!(tree.unreachable().unwrap(), [id("taxes-2024")]);
    assert!(!tree.status().unwrap().complete);
    check_tree(&tree);

    apply(&mut store, drive, &pages[1]);
    let applied = apply(&mut store, drive, &pages[2]);
    assert!(applied.completed);
    assert_eq!(applied.missing, 0);
    assert_eq!(applied.revision, 3);
    assert_eq!(cursor(&store, drive), Cursor::Changes(link("d1")));
    let tree = store.tree(drive);
    let status = tree.status().unwrap();
    assert!(status.complete && !status.enumerating && !status.in_progress);
    assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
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
        tree.summary().unwrap(),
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
        .map(|subfolder| subfolder.item.name.clone().unwrap())
        .collect();
    assert_eq!(names, ["Documents", "Photos"]);
    let documents = &top.subfolders[0];
    assert!(documents.has_subfolders);
    assert_eq!(
        documents.contents,
        Contents {
            files: 2,
            folders: 1,
            bytes: 2010,
        }
    );
    let photos = &top.subfolders[1];
    assert!(!photos.has_subfolders);
    assert_eq!(photos.contents.bytes, 500);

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
    assert_eq!((applied.deleted, applied.present), (4, 0));
    let tree = store.tree(drive);
    let tombstone = tree.item(&id("docs")).unwrap().unwrap();
    assert_eq!(tombstone.state, ItemState::Deleted);
    // What the provider left out keeps its last known value.
    assert_eq!(tombstone.name.as_deref(), Some("Documents"));
    assert_eq!(tombstone.parent, Some(id("root")));
    assert_eq!(tombstone.kind, Some(ItemKind::Folder));
    for below in ["taxes", "taxes-2024", "notes"] {
        let item = tree.item(&id(below)).unwrap().unwrap();
        assert_eq!(item.state, ItemState::Deleted, "{below}");
        assert!(item.parent.is_some());
        assert_eq!(tree.path_of(&id(below)).unwrap(), None);
    }
    assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
    assert_eq!(tree.lookup(&["Documents"]).unwrap(), Lookup::NotFound);
    assert_eq!(tree.summary().unwrap().files, 2);
    check_tree(&tree);

    // Restored from the recycle bin: the same ids, present again, as the provider lists them.
    apply(
        &mut store,
        drive,
        &last(
            vec![
                file("taxes-2024", "taxes", "2024.pdf", 2000),
                folder("docs", "root", "Documents"),
                folder("taxes", "docs", "Taxes"),
            ],
            "d3",
        ),
    );
    let tree = store.tree(drive);
    assert_eq!(
        tree.item(&id("docs")).unwrap().unwrap().state,
        ItemState::Present
    );
    assert_eq!(
        tree.path_of(&id("taxes-2024")).unwrap(),
        Some(path(&["Documents", "Taxes", "2024.pdf"]))
    );
    // Not listed as restored: still deleted.
    assert_eq!(
        tree.item(&id("notes")).unwrap().unwrap().state,
        ItemState::Deleted
    );
    assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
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
            assert_eq!((applied.present, applied.deleted), (1, 1));
        } else {
            let applied = apply(&mut store, drive, &last(vec![tombstone, moved], "d2"));
            assert_eq!((applied.present, applied.deleted), (1, 2));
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
        assert_eq!(
            tree.item(&id("notes")).unwrap().unwrap().state,
            ItemState::Deleted
        );
        assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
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
    assert_eq!(
        tree.item(&id("notes")).unwrap().unwrap().state,
        ItemState::Deleted
    );
    let mut unreachable = tree.unreachable().unwrap();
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
        store.restart_sequence(drive).unwrap(),
        Cursor::Changes(link("d1"))
    );
    apply(&mut store, drive, &last(vec![deleted("docs")], "d2"));
    let tree = store.tree(drive);
    for below in ["taxes", "taxes-2024", "notes"] {
        assert_eq!(
            tree.item(&id(below)).unwrap().unwrap().state,
            ItemState::Deleted,
            "{below}"
        );
    }
    assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
    check_tree(&tree);
}

#[test]
fn a_page_is_applied_whole_or_not_at_all() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let before = store.tree(drive).all_items().unwrap();
    let status = store.tree(drive).status().unwrap();
    // A second root, after a valid change in the same page: the whole page is refused.
    let second_root = DeltaItem::Present(RemoteEntry {
        id: id("other-root"),
        parent: None,
        name: "root".to_owned(),
        kind: ItemKind::Root,
        size: None,
        hash: None,
        etag: None,
        ctag: None,
        modified_ms: None,
    });
    let refused = [
        last(
            vec![file("notes", "docs", "renamed.txt", 1), second_root],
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
        assert_eq!(store.tree(drive).all_items().unwrap(), before);
        assert_eq!(store.tree(drive).status().unwrap(), status);
        assert_eq!(cursor, Cursor::Changes(link("d1")));
    }
}

#[test]
fn a_page_fetched_with_an_old_cursor_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let pages = first_enumeration();
    apply(&mut store, drive, &pages[0]);
    // Fetched with the start cursor, but the drive has moved on.
    assert!(matches!(
        store.apply_delta_page(drive, &Cursor::Start, &pages[1]),
        Err(Error::StaleCursor)
    ));
    // The next link expired: the sequence starts again, a page fetched before is refused.
    let resumed = cursor(&store, drive);
    assert_eq!(store.restart_sequence(drive).unwrap(), Cursor::Start);
    assert!(matches!(
        store.apply_delta_page(drive, &resumed, &pages[1]),
        Err(Error::StaleCursor)
    ));
    assert!(matches!(
        store
            .apply_delta_page(drive, &Cursor::Start, &pages[1])
            .map(|applied| applied.completed),
        Ok(false)
    ));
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
        store
            .begin_resync(drive, ResyncKind::ApplyDifferences)
            .unwrap(),
        Cursor::Start
    );
    let status = store.tree(drive).status().unwrap();
    // The old tree stays whole while the new enumeration runs.
    assert!(status.complete && status.enumerating);
    assert_eq!(status.resync, Some(ResyncKind::ApplyDifferences));
    // Not reconciled before the enumeration ends.
    assert!(matches!(store.clear_resync(drive), Err(Error::Enumerating)));
    assert_eq!(store.tree(drive).summary().unwrap().files, 4);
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
    store.restart_sequence(drive).unwrap();
    // A crash: the reopened database still knows a resync is running, and why.
    let drive_id_before = store.info().database_id.clone();
    store.close().unwrap();
    let mut store = my_drive_state::Store::open(dir.path(), &account())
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
        assert_eq!(item.state, ItemState::Missing, "{gone}");
        // It keeps what it was, for the engine to compare with its base.
        assert!(item.name.is_some());
    }
    assert_eq!(cursor(&store, drive), Cursor::Changes(link("d2")));
    assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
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
        store.begin_resync(drive, kind).unwrap();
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

/// A drive's root is never deleted: a tombstone for it, whether it says it is the root or
/// names the stored root, is a provider fault and refuses the page, which changes nothing.
#[test]
fn a_tombstone_for_the_root_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    for page in first_enumeration() {
        apply(&mut store, drive, &page);
    }
    let before = store.tree(drive).all_items().unwrap();
    let pages = [
        last(vec![deleted("root")], "d2"),
        last(
            vec![DeltaItem::Deleted(Tombstone {
                id: id("other"),
                parent: None,
                name: None,
                kind: Some(ItemKind::Root),
            })],
            "d2",
        ),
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
        assert_eq!(store.tree(drive).all_items().unwrap(), before);
        assert_eq!(store.cursor(drive).unwrap(), Cursor::Changes(link("d1")));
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
    assert!(!store.tree(drive).status().unwrap().complete);
    apply(&mut store, drive, &last(vec![root()], "d1"));
    assert!(store.tree(drive).status().unwrap().complete);

    // A resync that lists everything but the root.
    store
        .begin_resync(drive, ResyncKind::UploadDifferences)
        .unwrap();
    apply(
        &mut store,
        drive,
        &next(vec![folder("docs", "root", "Documents")], "r1"),
    );
    let before = store.tree(drive).all_items().unwrap();
    let cursor_now = store.cursor(drive).unwrap();
    assert!(matches!(
        store.apply_delta_page(drive, &cursor_now, &last(vec![], "d2")),
        Err(Error::InvalidPage(_))
    ));
    let tree = store.tree(drive);
    assert_eq!(tree.all_items().unwrap(), before);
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
    assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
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
    assert_eq!(tree.unreachable().unwrap(), [id("a"), id("b"), id("f")]);
    assert!(matches!(tree.folder(&id("a")), Err(Error::NotAFolder(_))));
    assert_eq!(tree.is_excluded(&id("f")).unwrap(), None);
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
    assert_eq!(tree.unreachable().unwrap(), Vec::<ItemId>::new());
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
    assert_eq!(tree.summary().unwrap(), TreeSummary::default());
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
        tree.summary().unwrap(),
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
    assert!(matches!(store.cursor(second), Err(Error::UnknownDrive)));
    assert!(matches!(
        store.begin_resync(second, ResyncKind::ApplyDifferences),
        Err(Error::UnknownDrive)
    ));
    assert!(matches!(
        store.restart_sequence(second),
        Err(Error::UnknownDrive)
    ));
    assert!(matches!(
        store.apply_delta_page(second, &Cursor::Start, &last(vec![], "x")),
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
    let printed = format!("{page:?} {:?}", Cursor::Changes(link("SECRET-TOKEN")));
    assert!(!printed.contains("SECRET"), "{printed}");
    assert!(matches!(page.link, PageLink::Final(_)));
}
