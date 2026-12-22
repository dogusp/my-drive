//! Helpers shared by the tests: items and pages written the way Graph's delta describes them.

#![allow(
    dead_code,
    unreachable_pub,
    reason = "each test file uses a part of the helpers"
)]

use my_drive_state::{
    AccountKey, Answer, Answered, Cursor, DeltaItem, DeltaLink, DeltaPage, DriveId, DriveKey,
    HashKind, ItemId, ItemKind, ItemState, PageLink, Position, RemoteEntry, Store, Tombstone, Tree,
    TreeSummary, fuzzing::all_items,
};

pub const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";
pub const OTHER_ACCOUNT: &str = "fedcba9876543210fedcba9876543210";

pub fn account() -> AccountKey {
    AccountKey::new(ACCOUNT).unwrap()
}

pub fn id(text: &str) -> ItemId {
    ItemId::new(text).unwrap()
}

pub fn drive_id() -> DriveId {
    DriveId::new("b!drive").unwrap()
}

pub fn link(text: &str) -> DeltaLink {
    DeltaLink::new(&format!(
        "https://graph.invalid/v1.0/drive/root/delta?token={text}"
    ))
    .unwrap()
}

pub fn root() -> DeltaItem {
    DeltaItem::Present(RemoteEntry {
        id: id("root"),
        parent: None,
        name: "root".to_owned(),
        kind: ItemKind::Root,
        size: Some(0),
        hash: None,
        etag: Some("root-e".to_owned()),
        ctag: None,
        modified_ms: None,
    })
}

pub fn folder(item: &str, parent: &str, name: &str) -> DeltaItem {
    DeltaItem::Present(RemoteEntry {
        id: id(item),
        parent: Some(id(parent)),
        name: name.to_owned(),
        kind: ItemKind::Folder,
        size: Some(12345),
        hash: None,
        etag: Some(format!("{item}-e")),
        ctag: None,
        modified_ms: Some(1_700_000_000_000),
    })
}

pub fn file(item: &str, parent: &str, name: &str, size: u64) -> DeltaItem {
    DeltaItem::Present(RemoteEntry {
        id: id(item),
        parent: Some(id(parent)),
        name: name.to_owned(),
        kind: ItemKind::File,
        size: Some(size),
        hash: Some(format!("hash-of-{item}-{size}")),
        etag: Some(format!("{item}-e{size}")),
        ctag: Some(format!("{item}-c{size}")),
        modified_ms: Some(1_700_000_000_000),
    })
}

pub fn deleted(item: &str) -> DeltaItem {
    DeltaItem::Deleted(Tombstone {
        id: id(item),
        parent: None,
        name: None,
        kind: None,
    })
}

pub fn next(items: Vec<DeltaItem>, token: &str) -> DeltaPage {
    DeltaPage {
        items,
        link: PageLink::Next(link(token)),
    }
}

pub fn last(items: Vec<DeltaItem>, token: &str) -> DeltaPage {
    DeltaPage {
        items,
        link: PageLink::Final(link(token)),
    }
}

/// A store in a temporary folder with one drive.
pub fn store_in(dir: &std::path::Path) -> (Store, DriveKey) {
    let mut store = Store::open(dir, &account(), None).unwrap().store;
    let drive = store.add_drive(&drive_id(), HashKind::QuickXor).unwrap();
    (store, drive)
}

/// Applies `page` with the drive's current cursor.
pub fn apply(store: &mut Store, drive: DriveKey, page: &DeltaPage) -> my_drive_state::Applied {
    let cursor = store.cursor(drive).unwrap();
    store.apply_delta_page(drive, &cursor, page).unwrap()
}

/// The drive's cursor.
pub fn cursor(store: &Store, drive: DriveKey) -> Cursor {
    store.cursor(drive).unwrap()
}

/// Where the drive's cursor points.
pub fn position(store: &Store, drive: DriveKey) -> Position {
    store.cursor(drive).unwrap().position().clone()
}

/// The present items without a path, by id.
pub fn without_path(tree: &Tree<'_>) -> Vec<ItemId> {
    all_items(tree)
        .into_iter()
        .filter(|item| {
            item.state == ItemState::Present && tree.path_of(&item.id).unwrap().is_none()
        })
        .map(|item| item.id)
        .collect()
}

pub fn summary(tree: &Tree<'_>) -> TreeSummary {
    tree.outline().unwrap().summary()
}

/// Answers every question of the drive with `answer`, the drive's.
pub fn answer(store: &mut Store, drive: DriveKey, answer: impl Fn(&str) -> Answer) -> Answered {
    let questions = store
        .tree(drive)
        .settled(|tree| tree.questions(None, usize::MAX))
        .unwrap();
    let answers: Vec<_> = questions
        .into_iter()
        .map(|question| {
            let answer = answer(question.id().as_str());
            (question, answer)
        })
        .collect();
    store.record_answers(drive, &answers).unwrap()
}

/// A path written as text, for comparisons.
pub fn path(parts: &[&str]) -> Vec<String> {
    parts.iter().map(|part| (*part).to_owned()).collect()
}

/// The number of property test cases: `PROPTEST_CASES` when it is set (10000 before finishing
/// a change, the sync-safety skill), else `default`, kept small for `cargo test`.
pub fn cases(default: u32) -> u32 {
    std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(default)
}
