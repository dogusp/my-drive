//! Entry points for the fuzz target (`fuzz/`) and the property tests: a database in memory,
//! a decoder that turns any bytes into delta-shaped calls, and a check of every rule the
//! tree's readers promise. Only with the `fuzzing` feature, which no shipped program enables.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
};

pub use crate::steps::{Crashed, Renames, Stop, never_stopped, rename_as, stop_after};
use crate::{
    AccountKey, Answer, Contents, Cursor, DeltaItem, DeltaLink, DeltaPage, DriveId, DriveKey,
    Error, Failure, Fate, HashKind, HeldReason, ItemId, ItemKind, ItemState, Lookup, Outline,
    PageLink, Position, Recovery, Relisting, RemoteEntry, RemoteItem, ResyncKind, Store, Tombstone,
    Tree, UnusableItem, UnusableReason,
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
    let drive = add_drive(&mut store);
    (store, drive)
}

fn add_drive(store: &mut Store) -> DriveKey {
    #[allow(clippy::unwrap_used, reason = "fuzzing and tests only")]
    store
        .add_drive(&DriveId::new("fuzz-drive").unwrap(), HashKind::QuickXor)
        .unwrap()
}

/// Every item of the tree in any state, by id.
///
/// # Panics
///
/// When the database cannot be read.
#[must_use]
#[allow(clippy::unwrap_used, reason = "fuzzing and tests only")]
pub fn all_items(tree: &Tree<'_>) -> Vec<RemoteItem> {
    // Small enough that tests with a few items cross a page's end.
    const PAGE: usize = 7;
    tree.consistent(|tree| {
        let mut items: Vec<RemoteItem> = Vec::new();
        loop {
            let page = tree.items(items.last().map(|item| &item.id), PAGE)?;
            let last = page.len() < PAGE;
            items.extend(page);
            if last {
                return Ok(items);
            }
        }
    })
    .unwrap()
}

/// Abandons the attempt at the sequence in progress without a failure being counted.
///
/// # Errors
///
/// As [`Store::recover`].
pub fn abandon(store: &mut Store, drive: DriveKey) -> Result<Cursor, Error> {
    store.restart_uncounted(drive)
}

/// Starts a full enumeration without a failure being counted.
///
/// # Errors
///
/// As [`Store::recover`].
pub fn resync(store: &mut Store, drive: DriveKey, kind: ResyncKind) -> Result<Cursor, Error> {
    store.resync_uncounted(drive, kind)
}

/// Checks every rule the tree's readers promise, whatever was applied, against a plain model of
/// the rows:
///
/// - every walk ends, however the parents point (loops included);
/// - looking an item's path up finds it (or reports the level as ambiguous);
/// - an item has no path exactly when the outline holds it back, each reason's count is the
///   number of present items below it, and every unusable item is reported;
/// - each folder listing's figures add up: a folder's contents are its own files plus its
///   subfolders' contents, and the summary counts exactly the files and folders reachable
///   through folders;
/// - on a settled tree, only what is certainly gone, with nothing below it that may still be
///   there, may be acted on.
///
/// # Panics
///
/// When a rule is broken, or the database cannot be read.
pub fn check_tree(tree: &Tree<'_>) {
    let items = all_items(tree);
    let by_id: HashMap<&ItemId, &RemoteItem> = items.iter().map(|item| (&item.id, item)).collect();
    #[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
    let outline = tree.outline().unwrap();
    // An id is written one way everywhere.
    for (item, parent) in items.iter().filter_map(|item| {
        let parent = by_id.get(item.parent.as_ref()?)?;
        Some((item, parent))
    }) {
        let written = item.parent.as_ref().map(ItemId::as_str);
        assert_eq!(written, Some(parent.id.as_str()), "{}", item.id);
    }
    let with_path = check_paths(tree, &items);
    check_held_back(&outline, &items, &by_id, &with_path);
    check_totals(tree, &outline, &items, &by_id, &with_path);
    check_fates(tree, &items, &by_id, &with_path);
}

/// The ids of the items with a path, after checking each path leads back to its item.
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a check for fuzzing and tests"
)]
fn check_paths(tree: &Tree<'_>, items: &[RemoteItem]) -> HashSet<ItemId> {
    let mut with_path = HashSet::new();
    for item in items {
        let Some(path) = tree.path_of(&item.id).unwrap() else {
            continue;
        };
        assert_eq!(item.state, ItemState::Present);
        assert!(!matches!(item.kind, Some(ItemKind::Unusable(_))));
        for lookup in [tree.lookup(&path), tree.lookup_any_case(&path)] {
            match lookup.unwrap() {
                Lookup::Found(found) => assert_eq!(found.id, item.id, "{path:?}"),
                Lookup::Ambiguous(ids) => assert!(ids.len() > 1),
                Lookup::NotFound => {
                    panic!("{} has the path {path:?}, which finds nothing", item.id)
                }
            }
        }
        with_path.insert(item.id.clone());
    }
    with_path
}

/// The items above `item`, the nearest first, up to and with the first that is not present
/// (which need not have a row), or until they repeat.
fn above<'a>(item: &'a RemoteItem, by_id: &HashMap<&ItemId, &'a RemoteItem>) -> Vec<&'a ItemId> {
    let mut chain = Vec::new();
    let mut current = item.parent.as_ref();
    while let Some(parent) = current {
        if chain.contains(&parent) {
            break;
        }
        chain.push(parent);
        current = by_id
            .get(parent)
            .filter(|parent| parent.state == ItemState::Present)
            .and_then(|parent| parent.parent.as_ref());
    }
    chain
}

fn check_held_back(
    outline: &Outline,
    items: &[RemoteItem],
    by_id: &HashMap<&ItemId, &RemoteItem>,
    with_path: &HashSet<ItemId>,
) {
    let present: Vec<&RemoteItem> = items
        .iter()
        .filter(|item| item.state == ItemState::Present)
        .collect();
    let mut held: HashSet<&ItemId> = HashSet::new();
    for held_back in outline.held_back() {
        let id = &held_back.id;
        let this = by_id.get(id);
        let is_present = this.is_some_and(|item| item.state == ItemState::Present);
        match held_back.reason {
            HeldReason::Unusable(reason) => {
                assert_eq!(
                    this.and_then(|item| item.kind),
                    Some(ItemKind::Unusable(reason))
                );
                assert!(is_present);
                held.insert(id);
            }
            HeldReason::FolderGone => assert!(this.is_some() && !is_present),
            HeldReason::FolderUnknown => assert!(this.is_none()),
            HeldReason::Loop => {
                assert!(this.is_some_and(|item| above(item, by_id).contains(&id)));
                held.insert(id);
            }
            HeldReason::TooDeep => assert!(with_path.contains(id)),
        }
        let below: Vec<&&RemoteItem> = present
            .iter()
            .filter(|item| item.id != *id && above(item, by_id).contains(&id))
            .collect();
        assert_eq!(held_back.below, below.len() as u64, "{held_back:?}");
        held.extend(below.iter().map(|item| &item.id));
    }
    for item in present {
        assert_eq!(
            with_path.contains(&item.id),
            !held.contains(&item.id),
            "{} has a path or is held back, one of the two",
            item.id
        );
        if matches!(item.kind, Some(ItemKind::Unusable(_))) {
            assert!(outline.held_back().iter().any(|held| held.id == item.id));
        }
    }
}

#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn check_totals(
    tree: &Tree<'_>,
    outline: &Outline,
    items: &[RemoteItem],
    by_id: &HashMap<&ItemId, &RemoteItem>,
    with_path: &HashSet<ItemId>,
) {
    // Counted the way the listing does: through the root and folders only.
    let counted = |kind: ItemKind| {
        items.iter().filter(move |item| {
            item.kind == Some(kind)
                && with_path.contains(&item.id)
                && above(item, by_id).iter().all(|id| {
                    matches!(
                        by_id.get(id).and_then(|item| item.kind),
                        Some(ItemKind::Root | ItemKind::Folder)
                    )
                })
        })
    };
    let excluded = tree.exclusions().unwrap();
    let kept = |item: &&RemoteItem| {
        !excluded.contains(&item.id)
            && above(item, by_id)
                .iter()
                .all(|id| !excluded.contains(id) || by_id[id].kind == Some(ItemKind::Root))
    };
    let bytes = |sum: u64, item: &RemoteItem| sum.saturating_add(item.size.unwrap_or(0));
    let summary = outline.summary();
    assert_eq!(outline.revision(), tree.status().unwrap().revision);
    assert_eq!(summary.files, counted(ItemKind::File).count() as u64);
    assert_eq!(summary.folders, counted(ItemKind::Folder).count() as u64);
    assert!(same_total(
        summary.bytes,
        counted(ItemKind::File).fold(0, bytes)
    ));
    assert_eq!(
        summary.kept_files,
        counted(ItemKind::File).filter(kept).count() as u64
    );
    assert_eq!(
        summary.kept_folders,
        counted(ItemKind::Folder).filter(kept).count() as u64
    );
    assert!(same_total(
        summary.kept_bytes,
        counted(ItemKind::File).filter(kept).fold(0, bytes)
    ));
    if let Some(root) = tree.root().unwrap() {
        let total = check_listing(tree, outline, &root.id);
        assert_eq!(total.files, summary.files);
        assert_eq!(total.folders, summary.folders);
        assert!(same_total(total.bytes, summary.bytes));
    }
}

#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn check_fates(
    tree: &Tree<'_>,
    items: &[RemoteItem],
    by_id: &HashMap<&ItemId, &RemoteItem>,
    with_path: &HashSet<ItemId>,
) {
    if !tree.status().unwrap().settled() {
        assert!(matches!(tree.settled(|_| Ok(())), Err(Error::NotSettled)));
        return;
    }
    // Everything above an item that may still be there, by a walk that also goes through what is
    // gone.
    let mut may_hold: HashSet<&ItemId> = HashSet::new();
    for item in items.iter().filter(|item| item.state != ItemState::Deleted) {
        let mut met = HashSet::new();
        let mut current = item.parent.as_ref();
        while let Some(parent) = current.and_then(|id| by_id.get(id)) {
            if parent.state == ItemState::Present || !met.insert(&parent.id) {
                break;
            }
            may_hold.insert(&parent.id);
            current = parent.parent.as_ref();
        }
    }
    tree.settled(|settled| {
        let mut questions = settled.questions(None, usize::MAX)?.into_iter();
        for item in items {
            let expected = if with_path.contains(&item.id) {
                Fate::Present(item.clone())
            } else if item.kind == Some(ItemKind::Root) || was_root(settled, &item.id) {
                Fate::Wait(item.clone())
            } else if matches!(item.state, ItemState::WentWithFolder | ItemState::Missing) {
                let question = questions.next().unwrap();
                assert_eq!(question.item(), item);
                Fate::Ask(question)
            } else if item.state == ItemState::Deleted && out_of_date(settled, &item.id) {
                let fate = settled.fate(&item.id)?;
                assert!(matches!(&fate, Fate::Ask(question) if question.item() == item));
                // Listed only when something hangs on it.
                if may_hold.contains(&item.id) {
                    assert_eq!(Fate::Ask(questions.next().unwrap()), fate);
                }
                fate
            } else if item.state == ItemState::Deleted && !may_hold.contains(&item.id) {
                Fate::Gone(item.clone())
            } else {
                Fate::Wait(item.clone())
            };
            assert_eq!(settled.fate(&item.id)?, expected);
        }
        assert_eq!(questions.next(), None);
        Ok(())
    })
    .unwrap();
}

/// Whether what the provider last said of the item is out of date
/// (`drive.doubted_before`).
#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn out_of_date(tree: &Tree<'_>, id: &ItemId) -> bool {
    tree.conn
        .query_row(
            "SELECT seen_generation < doubted_before FROM remote_item JOIN drive USING (drive_key) \
             WHERE drive_key = ?1 AND item_id = ?2",
            (tree.drive.0, id),
            |row| row.get(0),
        )
        .unwrap()
}

/// Whether the item was ever listed as the drive's root.
#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn was_root(tree: &Tree<'_>, id: &ItemId) -> bool {
    tree.conn
        .query_row(
            "SELECT was_root FROM remote_item WHERE drive_key = ?1 AND item_id = ?2",
            (tree.drive.0, id),
            |row| row.get(0),
        )
        .unwrap()
}

/// Whether two totals of sizes are the same as far as they are exact (up to 2^53 bytes).
fn same_total(a: u64, b: u64) -> bool {
    const EXACT: u64 = 1 << 53;
    a == b || (a >= EXACT && b >= EXACT)
}

/// Checks one folder's listing against its subfolders' listings; returns what it holds.
#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn check_listing(tree: &Tree<'_>, outline: &Outline, folder: &ItemId) -> Contents {
    let listing = tree.folder(folder).unwrap();
    let mut total = Contents {
        files: listing.files,
        folders: listing.subfolders.len() as u64,
        bytes: listing.file_bytes,
    };
    for subfolder in &listing.subfolders {
        let below = check_listing(tree, outline, &subfolder.id);
        assert_eq!(subfolder.has_subfolders, below.folders > 0);
        total.files += below.files;
        total.folders += below.folders;
        total.bytes = total.bytes.saturating_add(below.bytes);
    }
    let outlined = outline.contents(folder).unwrap();
    assert!(
        (total.files, total.folders) == (outlined.files, outlined.folders)
            && same_total(total.bytes, outlined.bytes),
        "{folder}: {total:?} {outlined:?}"
    );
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
    } else if index >= 200 {
        // The same item, as Graph may write it too.
        ItemId::new(&format!("ITEM{}", usize::from(index) % IDS)).unwrap()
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

thread_local! {
    /// One database for all inputs of a process: making one takes far longer than an input.
    static DATABASE: RefCell<Option<Store>> = const { RefCell::new(None) };
}

/// Turns any bytes into delta-shaped calls against a database in memory and checks after each
/// call that an error changed nothing and that the tree's readers keep their rules
/// ([`check_tree`]).
///
/// Six bytes make one step: an operation (an entry present or deleted, the end of a page or
/// of a sequence, an abandoned attempt, a failure, a resync, a page with a stale cursor,
/// exclusions), an id, a parent, a name, a kind and a size. The database is only read after a
/// step that touched it: most only add an entry to the next page.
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
    // Taken out, so a panic leaves none behind for the next input.
    let mut store = DATABASE.take().unwrap_or_else(|| memory_store().0);
    store.conn.execute("DELETE FROM drive", []).unwrap();
    let drive = add_drive(&mut store);
    let mut items = Vec::new();
    let mut pages = 0_u32;
    let mut old_cursor = store.cursor(drive).unwrap();
    let (steps, _) = bytes.as_chunks::<6>();
    for &[operation, id_index, parent_index, name_index, shape, size] in steps {
        let name = NAMES[usize::from(name_index) % NAMES.len()];
        match operation % 16 {
            0..=6 => {
                items.push(present(
                    operation,
                    id_index,
                    parent_index,
                    name,
                    shape,
                    size,
                ));
                continue;
            }
            7..=9 => {
                items.push(DeltaItem::Deleted(Tombstone {
                    id: id(id_index),
                    parent: (shape % 2 == 0).then(|| id(parent_index)),
                    name: (shape % 3 == 0).then(|| name.to_owned()),
                    // A facet of its own, now and then.
                    kind: (shape % 5 == 0).then_some(ItemKind::Folder),
                }));
                continue;
            }
            10..=12 => {
                pages += 1;
                let cursor = store.cursor(drive).unwrap();
                let fetched_with = if shape % 7 == 0 {
                    old_cursor
                } else {
                    cursor.clone()
                };
                end_page(
                    &mut store,
                    drive,
                    &fetched_with,
                    std::mem::take(&mut items),
                    pages,
                    operation % 16 == 12,
                );
                old_cursor = cursor;
            }
            13 if shape % 2 == 0 => {
                abandon(&mut store, drive).unwrap();
            }
            13 => {
                let failure = match shape / 2 % 5 {
                    0 => Failure::LinkRefused,
                    1 => Failure::Resync(ResyncKind::ApplyDifferences),
                    2 => Failure::Resync(ResyncKind::UploadDifferences),
                    3 => Failure::PageRefused,
                    _ => Failure::RootReplaced,
                };
                recover(&mut store, drive, failure);
            }
            14 => {
                let kind = if shape % 2 == 0 {
                    ResyncKind::ApplyDifferences
                } else {
                    ResyncKind::UploadDifferences
                };
                resync(&mut store, drive, kind).unwrap();
                assert!(matches!(store.clear_resync(drive), Err(Error::Enumerating)));
                assert!(store.tree(drive).status().unwrap().resync.is_some());
            }
            _ if shape % 4 == 3 => {
                let answer = match shape / 4 % 3 {
                    0 => Answer::NotFound,
                    1 => Answer::Item(items.pop().unwrap_or(DeltaItem::Deleted(Tombstone {
                        id: id(id_index),
                        parent: None,
                        name: None,
                        kind: None,
                    }))),
                    _ => Answer::Item(present(1, id_index, parent_index, name, size % 7, size)),
                };
                answer_first(&mut store, drive, &id(id_index), &answer);
            }
            _ => {
                // Exclusions: refused unless every id is a present folder, or excluded already.
                let wanted = [id(id_index), id(parent_index)];
                let before = store.tree(drive).exclusions().unwrap();
                match store.set_exclusions(drive, &wanted) {
                    Ok(()) => {}
                    Err(Error::NotAFolder(refused)) => assert!(!before.contains(&refused)),
                    Err(error) => panic!("{error}"),
                }
            }
        }
        check_tree(&store.tree(drive));
    }
    store.check_integrity().unwrap();
    DATABASE.set(Some(store));
}

/// Answers the first question at or after `from`, if there is one; checks that the item is what
/// the answer says, or a question still.
#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn answer_first(store: &mut Store, drive: DriveKey, from: &ItemId, answer: &Answer) {
    let first = store.tree(drive).settled(|tree| {
        let questions = tree.questions(None, usize::MAX)?;
        Ok(questions.into_iter().find(|question| question.id() >= from))
    });
    let question = match first {
        Err(Error::NotSettled) | Ok(None) => return,
        first => first.unwrap().unwrap(),
    };
    let before = all_items(&store.tree(drive));
    let given = [(question.clone(), answer.clone())];
    let answered = store.record_answers(drive, &given).unwrap();
    let after = store.tree(drive).item(question.id()).unwrap().unwrap();
    assert_eq!(answered.outdated, 0);
    assert_eq!(after.state == ItemState::Deleted, answered.deleted == 1);
    assert_eq!(after.state == ItemState::Present, answered.present == 1);
    let relisting = answered.relisting != Relisting::No;
    assert!(!relisting || answered.present == 1);
    let status = store.tree(drive).status().unwrap();
    assert_eq!(status.settled(), !relisting);
    assert_eq!(status.revision, answered.revision);
    if !answered.refused.is_empty() {
        assert_eq!(all_items(&store.tree(drive)), before);
    } else if !relisting {
        // Answered once, it is no question any more.
        let again = store.record_answers(drive, &given).unwrap();
        assert_eq!((again.outdated, again.revision), (1, answered.revision));
    }
}

/// The drive's change feed failed: checks that the way out is a cursor of its own, that nothing
/// of the tree changed, and that the cursor that failed is not good any more.
#[allow(clippy::unwrap_used, reason = "a check for fuzzing and tests")]
fn recover(store: &mut Store, drive: DriveKey, failure: Failure) {
    let cursor = store.cursor(drive).unwrap();
    let before = all_items(&store.tree(drive));
    let recovery = store.recover(drive, &cursor, failure).unwrap();
    let next = store.cursor(drive).unwrap();
    assert_ne!(cursor, next);
    let (Recovery::Retry(retry) | Recovery::GiveUp(retry)) = &recovery;
    assert_eq!(*retry, next);
    if recovery == Recovery::GiveUp(next.clone()) {
        // The last resort is always a full enumeration.
        assert_eq!(*next.position(), Position::Start);
    }
    assert!(!matches!(next.position(), Position::Resume(_)));
    assert!(matches!(
        store.recover(drive, &cursor, failure),
        Err(Error::StaleCursor)
    ));
    assert_eq!(all_items(&store.tree(drive)), before);
}

/// An entry that exists, usable or not, from one step's bytes.
fn present(
    operation: u8,
    id_index: u8,
    parent_index: u8,
    name: &str,
    shape: u8,
    size: u8,
) -> DeltaItem {
    if shape % 8 == 7 {
        let reason = match operation % 5 {
            0 => UnusableReason::Name,
            1 => UnusableReason::NoParent,
            2 => UnusableReason::InvalidParent,
            3 => UnusableReason::OwnParent,
            _ => UnusableReason::OtherDrive,
        };
        return DeltaItem::Unusable(UnusableItem {
            id: id(id_index),
            reason,
            name: size.is_multiple_of(2).then(|| name.to_owned()),
            parent: (reason == UnusableReason::Name).then(|| id(parent_index)),
        });
    }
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
        // The largest size kept, so totals pass 2^63.
        size: Some(if size == u8::MAX {
            i64::MAX.unsigned_abs()
        } else {
            u64::from(size)
        }),
        hash: Some(format!("h{size}")),
        etag: Some(format!("e{operation}")),
        ctag: None,
        modified_ms: Some(i64::from(size)),
    })
}

/// Applies the page of `items`, the `pages`th, ending the sequence when `last`, fetched with
/// `fetched_with`, which may be an old cursor; checks that it was applied whole with its link
/// or refused without a trace.
#[allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a check for fuzzing and tests"
)]
fn end_page(
    store: &mut Store,
    drive: DriveKey,
    fetched_with: &Cursor,
    items: Vec<DeltaItem>,
    pages: u32,
    last: bool,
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
    let before = all_items(&store.tree(drive));
    let status = store.tree(drive).status().unwrap();
    match store.apply_delta_page(drive, fetched_with, &page) {
        Ok(applied) => {
            assert_eq!(*fetched_with, cursor);
            assert_eq!(applied.completed, last);
            // Only a sequence of changes ends with the wish to list everything.
            let relisting = applied.relisting != Relisting::No;
            assert!(!relisting || (last && !status.enumerating()));
            let expected = if relisting {
                Position::Start
            } else if last {
                Position::Changes(link(pages, true))
            } else {
                Position::Resume(link(pages, false))
            };
            assert_eq!(*store.cursor(drive).unwrap().position(), expected);
            assert_eq!(
                store.tree(drive).status().unwrap().revision,
                status.revision + 1
            );
            // A drive's root is never deleted; only an enumeration puts another in its place.
            let root = |items: &[RemoteItem]| {
                items
                    .iter()
                    .find(|item| {
                        item.kind == Some(ItemKind::Root) && item.state == ItemState::Present
                    })
                    .map(|item| item.id.clone())
            };
            if let Some(before_root) = root(&before) {
                let after_root = root(&all_items(&store.tree(drive)));
                assert!(after_root.is_some());
                assert!(status.enumerating() || after_root == Some(before_root));
            }
            if last {
                let status = store.tree(drive).status().unwrap();
                assert_eq!(status.settled(), !relisting);
                if relisting {
                    return;
                }
                // The engine reconciles a completed resync, and only then is it cleared.
                assert_eq!(store.clear_resync(drive).unwrap(), status.resync.is_some());
                assert_eq!(store.tree(drive).status().unwrap().resync, None);
            } else {
                assert!(!store.tree(drive).status().unwrap().settled());
            }
        }
        Err(Error::StaleCursor) => {
            assert_ne!(*fetched_with, cursor);
            unchanged(store, drive, &cursor, &before, status);
        }
        Err(Error::InvalidPage(_) | Error::Endless) => {
            unchanged(store, drive, &cursor, &before, status);
        }
        Err(Error::RootReplaced) => {
            assert!(!status.enumerating());
            unchanged(store, drive, &cursor, &before, status);
        }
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
    assert_eq!(all_items(&store.tree(drive)), before);
    assert_eq!(store.tree(drive).status().unwrap(), status);
}
