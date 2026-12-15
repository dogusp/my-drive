//! Entry points for the fuzz target (`fuzz/`) and the property tests: a database in memory,
//! a decoder that turns any bytes into delta-shaped calls, and a check of every rule the
//! tree's readers promise. Only with the `fuzzing` feature, which no shipped program enables.

use std::collections::{HashMap, HashSet};

use crate::{
    AccountKey, Cursor, DeltaItem, DeltaLink, DeltaPage, DriveId, DriveKey, Error, HashKind,
    ItemId, ItemKind, ItemState, Lookup, PageLink, RemoteEntry, RemoteItem, ResyncKind, Store,
    Tombstone, Tree,
};

/// A new database in memory with one drive.
///
/// # Panics
///
/// When SQLite cannot make one.
#[must_use]
pub fn memory_store() -> (Store, DriveKey) {
    #[allow(clippy::unwrap_used, reason = "fuzzing and tests only")]
    let mut store =
        Store::in_memory(&AccountKey::new("0123456789abcdef0123456789abcdef").unwrap()).unwrap();
    #[allow(clippy::unwrap_used, reason = "fuzzing and tests only")]
    let drive = store
        .add_drive(&DriveId::new("fuzz-drive").unwrap(), HashKind::QuickXor)
        .unwrap();
    (store, drive)
}

/// Checks every rule the tree's readers promise, whatever was applied:
///
/// - every walk ends, however the parents point (loops included);
/// - an item has a path exactly when it is not [`Tree::unreachable`], and looking that path up
///   finds it (or reports the level as ambiguous);
/// - each folder listing's figures add up: a subfolder's contents are its own files plus its
///   subfolders' contents, and the summary counts exactly the files and folders reachable
///   through folders.
///
/// # Panics
///
/// When a rule is broken, or the database cannot be read.
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a check for fuzzing and tests"
)]
pub fn check_tree(tree: &Tree<'_>) {
    let items = tree.all_items().unwrap();
    let by_id: HashMap<&ItemId, &RemoteItem> = items.iter().map(|item| (&item.id, item)).collect();
    let present: Vec<&RemoteItem> = items
        .iter()
        .filter(|item| item.state == ItemState::Present)
        .collect();
    let unreachable: HashSet<ItemId> = tree.unreachable().unwrap().into_iter().collect();
    let mut reachable = Vec::new();
    for item in &present {
        let path = tree.path_of(&item.id).unwrap();
        assert_eq!(
            path.is_none(),
            unreachable.contains(&item.id),
            "{} has a path {path:?} but unreachable() says otherwise",
            item.id
        );
        if let Some(path) = path {
            match tree.lookup(&path).unwrap() {
                Lookup::Found(found) => assert_eq!(found.id, item.id, "{path:?}"),
                Lookup::Ambiguous(ids) => assert!(ids.len() > 1),
                Lookup::NotFound => {
                    panic!("{} has the path {path:?}, which finds nothing", item.id)
                }
            }
            reachable.push(*item);
        }
    }
    for item in &items {
        if item.state != ItemState::Present {
            assert!(tree.path_of(&item.id).unwrap().is_none());
        }
    }
    // Counted the way the listing does: through the root and folders only.
    let through_folders = |item: &RemoteItem| {
        let mut current = item.parent.as_ref();
        while let Some(parent) = current {
            let parent = by_id[parent];
            match parent.kind {
                Some(ItemKind::Root) => return true,
                Some(ItemKind::Folder) => current = parent.parent.as_ref(),
                _ => return false,
            }
        }
        false
    };
    let counted: Vec<&RemoteItem> = reachable
        .iter()
        .copied()
        .filter(|item| item.kind != Some(ItemKind::Root) && through_folders(item))
        .collect();
    let summary = tree.summary().unwrap();
    let files = counted
        .iter()
        .filter(|item| item.kind == Some(ItemKind::File))
        .count();
    let folders = counted
        .iter()
        .filter(|item| item.kind == Some(ItemKind::Folder))
        .count();
    let bytes: u64 = counted
        .iter()
        .filter(|item| item.kind == Some(ItemKind::File))
        .map(|item| item.size.unwrap_or(0))
        .sum();
    assert_eq!(summary.files, files as u64);
    assert_eq!(summary.folders, folders as u64);
    assert_eq!(summary.bytes, bytes);
    assert!(summary.kept_files <= summary.files && summary.kept_folders <= summary.folders);
    if let Some(root) = tree.root().unwrap() {
        let total = check_listing(tree, &root.id);
        assert_eq!(total.files, summary.files);
        assert_eq!(total.folders, summary.folders);
        assert_eq!(total.bytes, summary.bytes);
    }
}

/// Checks one folder's listing against its subfolders' listings; returns what it holds.
#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn check_listing(tree: &Tree<'_>, folder: &ItemId) -> crate::Contents {
    let listing = tree.folder(folder).unwrap();
    let mut total = crate::Contents {
        files: listing.files,
        folders: listing.subfolders.len() as u64,
        bytes: listing.file_bytes,
    };
    for subfolder in &listing.subfolders {
        let below = check_listing(tree, &subfolder.item.id);
        assert_eq!(below, subfolder.contents, "{}", subfolder.item.id);
        assert_eq!(subfolder.has_subfolders, below.folders > 0);
        total.files += below.files;
        total.folders += below.folders;
        total.bytes += below.bytes;
    }
    total
}

/// Names the decoder picks from: ordinary, case twins, and every name a provider might send
/// that Linux cannot hold.
const NAMES: &[&str] = &[
    "a",
    "b",
    "A",
    "Docs",
    "a b",
    "",
    ".",
    "..",
    "x/y",
    "nul\0name",
    "é",
    "e\u{301}",
    " lead",
    "trail ",
    "~$lock",
    "CON",
    "\u{202e}txt.exe",
];

/// The ids the decoder picks from, few so items collide; index 0 is the root's.
const IDS: usize = 24;

fn id(index: u8) -> ItemId {
    #[allow(clippy::unwrap_used, reason = "the ids are valid")]
    if usize::from(index) % IDS == 0 {
        ItemId::new("root").unwrap()
    } else {
        ItemId::new(&format!("item{}", usize::from(index) % IDS)).unwrap()
    }
}

fn link(count: u32, last: bool) -> DeltaLink {
    #[allow(clippy::unwrap_used, reason = "the link is valid")]
    DeltaLink::new(&format!(
        "https://graph.invalid/delta?{}={count}",
        if last { "token" } else { "next" }
    ))
    .unwrap()
}

/// Turns any bytes into delta-shaped calls against a database in memory and checks after each
/// one that an error changed nothing and that the tree's readers keep their rules
/// ([`check_tree`]).
///
/// Six bytes make one step: an operation (an entry present or deleted, the end of a page or
/// of a sequence, a restart, a resync, a page with a stale cursor), an id, a parent, a name,
/// a kind and a size.
///
/// # Panics
///
/// When a rule is broken.
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a check for fuzzing and tests"
)]
pub fn delta_sequence(bytes: &[u8]) {
    let (mut store, drive) = memory_store();
    let mut items = Vec::new();
    let mut pages = 0_u32;
    let (steps, _) = bytes.as_chunks::<6>();
    for &[operation, id_index, parent_index, name_index, shape, size] in steps {
        let name = NAMES[usize::from(name_index) % NAMES.len()];
        match operation % 16 {
            0..=6 => items.push(present(
                operation,
                id_index,
                parent_index,
                name,
                shape,
                size,
            )),
            7..=9 => items.push(DeltaItem::Deleted(Tombstone {
                id: id(id_index),
                parent: (shape % 2 == 0).then(|| id(parent_index)),
                name: (shape % 3 == 0).then(|| name.to_owned()),
                kind: None,
            })),
            10..=12 => {
                pages += 1;
                end_page(
                    &mut store,
                    drive,
                    std::mem::take(&mut items),
                    pages,
                    operation % 16 == 12,
                    shape % 7 == 0,
                );
            }
            13 => {
                store.restart_sequence(drive).unwrap();
            }
            14 => {
                let kind = if shape % 2 == 0 {
                    ResyncKind::ApplyDifferences
                } else {
                    ResyncKind::UploadDifferences
                };
                store.begin_resync(drive, kind).unwrap();
                assert!(matches!(store.clear_resync(drive), Err(Error::Enumerating)));
                assert!(store.tree(drive).status().unwrap().resync.is_some());
            }
            _ => {
                // Exclusions: refused unless every id is a present folder.
                let wanted = [id(id_index), id(parent_index)];
                match store.set_exclusions(drive, &wanted) {
                    Ok(()) | Err(Error::NotAFolder(_)) => {}
                    Err(error) => panic!("{error}"),
                }
            }
        }
        check_tree(&store.tree(drive));
    }
    store.check_integrity().unwrap();
}

/// An entry present, from one step's bytes.
fn present(
    operation: u8,
    id_index: u8,
    parent_index: u8,
    name: &str,
    shape: u8,
    size: u8,
) -> DeltaItem {
    let kind = match shape % 8 {
        0 => ItemKind::Root,
        1 | 5 => ItemKind::Folder,
        2 | 6 => ItemKind::File,
        3 => ItemKind::Package,
        4 => ItemKind::Shortcut,
        _ => ItemKind::Unknown,
    };
    // Mostly the rule (a parent for all but the root); with the high bit, the other way round,
    // which the page must refuse whole.
    let rule_broken = shape & 0x80 != 0;
    let parent = if (kind == ItemKind::Root) ^ rule_broken {
        None
    } else {
        Some(id(parent_index))
    };
    DeltaItem::Present(RemoteEntry {
        id: id(id_index),
        parent,
        name: name.to_owned(),
        kind,
        size: Some(u64::from(size)),
        hash: Some(format!("h{size}")),
        etag: Some(format!("e{operation}")),
        ctag: None,
        modified_ms: Some(i64::from(size)),
    })
}

/// Applies the page of `items`, the `pages`th, ending the sequence when `last`, fetched with a
/// cursor that is not the drive's when `stale`; checks that it was applied whole with its link
/// or refused without a trace.
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a check for fuzzing and tests"
)]
fn end_page(
    store: &mut Store,
    drive: DriveKey,
    items: Vec<DeltaItem>,
    pages: u32,
    last: bool,
    stale: bool,
) {
    let page = DeltaPage {
        items,
        link: if last {
            PageLink::Final(link(pages, true))
        } else {
            PageLink::Next(link(pages, false))
        },
    };
    let cursor = store.cursor(drive).unwrap();
    let fetched_with = if stale {
        Cursor::Resume(link(pages + 1000, false))
    } else {
        cursor.clone()
    };
    let before = store.tree(drive).all_items().unwrap();
    let status = store.tree(drive).status().unwrap();
    match store.apply_delta_page(drive, &fetched_with, &page) {
        Ok(applied) => {
            assert!(!stale || fetched_with == cursor);
            assert_eq!(applied.completed, last);
            let expected = if last {
                Cursor::Changes(link(pages, true))
            } else {
                Cursor::Resume(link(pages, false))
            };
            assert_eq!(store.cursor(drive).unwrap(), expected);
            assert_eq!(
                store.tree(drive).status().unwrap().revision,
                status.revision + 1
            );
            // A drive's root is never deleted.
            let root = |items: &[RemoteItem]| {
                items
                    .iter()
                    .find(|item| {
                        item.kind == Some(ItemKind::Root) && item.state == ItemState::Present
                    })
                    .map(|item| item.id.clone())
            };
            if let Some(before_root) = root(&before) {
                assert_eq!(
                    root(&store.tree(drive).all_items().unwrap()),
                    Some(before_root)
                );
            }
            if last {
                let status = store.tree(drive).status().unwrap();
                assert!(status.complete);
                // The engine reconciles a completed resync, and only then is it cleared.
                assert_eq!(store.clear_resync(drive).unwrap(), status.resync.is_some());
                assert_eq!(store.tree(drive).status().unwrap().resync, None);
            }
        }
        Err(Error::StaleCursor) => {
            assert!(stale && fetched_with != cursor);
            unchanged(store, drive, &cursor, &before, status);
        }
        Err(Error::InvalidPage(_)) => unchanged(store, drive, &cursor, &before, status),
        Err(error) => panic!("{error}"),
    }
}

/// Checks that a refused page left no trace.
#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn unchanged(
    store: &Store,
    drive: DriveKey,
    cursor: &Cursor,
    before: &[RemoteItem],
    status: crate::TreeStatus,
) {
    assert_eq!(&store.cursor(drive).unwrap(), cursor);
    assert_eq!(store.tree(drive).all_items().unwrap(), before);
    assert_eq!(store.tree(drive).status().unwrap(), status);
}
