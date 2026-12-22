//! The base as the plan's steps change it: every step whole or not at all, wherever it stops, and
//! nothing of another sync root or of the drive's tree with it.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "a panic is how a test fails"
)]

mod common;

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{Read as _, Write as _},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

use common::{account, apply, drive_id, file, folder, id, last, root as root_item, store_in};
use my_drive_state::{
    BaseFacts, BaseItem, BaseKind, BaseUpdate, Deleted, DriveKey, Error, Interim, ItemId,
    LocalIdentity, LocalState, OpenEvent, RootKey, RootMark, Side, Store, Timestamp,
    fuzzing::{Crashed, Stop, all_items, memory_store, never_stopped, stop_after},
};
use proptest::prelude::*;

fn who(inode: u64) -> LocalIdentity {
    LocalIdentity {
        fs_id: 7,
        inode,
        birth: inode
            .is_multiple_of(2)
            .then_some(Timestamp { sec: 5, nsec: 6 }),
    }
}

fn mark(byte: u8) -> RootMark {
    RootMark {
        id: [byte; 16],
        disk: None,
        round: 1,
    }
}

fn facts(version: u64) -> BaseFacts {
    BaseFacts {
        kind: BaseKind::File,
        size: Some(version),
        hash: Some(format!("there-{version}")),
        etag: Some(format!("e{version}")),
        ctag: None,
        modified_ms: Some(1_700_000_000_000),
        local: LocalState {
            identity: who(version),
            size: version,
            mtime: Timestamp {
                sec: 1_700_000_000,
                nsec: 1,
            },
        },
        local_hash: Some(format!("here-{version}")),
    }
}

fn new_item(item: &str, parent: &str, name: &str, version: u64) -> BaseUpdate {
    BaseUpdate {
        id: Some(id(item)),
        place: Some((id(parent), name.to_owned())),
        facts: Some(facts(version)),
        ..BaseUpdate::default()
    }
}

/// A folder of a new item, by the same step.
fn new_folder(item: &str, parent: &str) -> BaseUpdate {
    let mut update = new_item(item, parent, item, 0);
    let facts = update.facts.as_mut().unwrap();
    (facts.kind, facts.local_hash) = (BaseKind::Folder, None);
    update
}

fn bind(store: &mut Store, drive: DriveKey, remote: &str, byte: u8) -> RootKey {
    let path = format!("/home/u/{byte}");
    store
        .add_sync_root(drive, &id(remote), Path::new(&path), who(1), &mark(byte))
        .unwrap()
}

/// Everything below `folder`, by id.
fn below(store: &Store, root: RootKey, folder: &str) -> BTreeMap<ItemId, BaseItem> {
    let mut found = BTreeMap::new();
    let mut folders = vec![id(folder)];
    while let Some(folder) = folders.pop() {
        for item in store.base_children(root, &folder).unwrap() {
            folders.push(item.id.clone());
            assert!(found.insert(item.id.clone(), item).is_none());
        }
    }
    found
}

/// What a step does, and what it does not do to anything else.
#[test]
fn a_step_is_recorded_whole() {
    let (mut store, drive) = memory_store();
    let root = bind(&mut store, drive, "root", 1);
    let other = bind(&mut store, drive, "shared", 2);
    for on in [root, other] {
        store.update_base(on, &new_folder("docs", "root")).unwrap();
        store
            .update_base(on, &new_item("a", "docs", "a.txt", 1))
            .unwrap();
    }
    let others = below(&store, other, "root");

    // A swap: named for a moment, then in its place.
    let given = Interim {
        side: Side::Local,
        name: ".my-drive-tmp-1".to_owned(),
        identity: Some(who(9)),
    };
    assert!(store.mark_interim(root, &id("a"), &given).unwrap());
    assert!(!store.mark_interim(root, &id("nobody"), &given).unwrap());
    let a = |store: &Store| store.base_item(root, &id("a")).unwrap().unwrap();
    assert_eq!(a(&store).interim, Some(given.clone()));
    let content = BaseUpdate {
        id: Some(id("a")),
        facts: Some(BaseFacts {
            local_hash: None,
            ..facts(2)
        }),
        ..BaseUpdate::default()
    };
    store.update_base(root, &content).unwrap();
    // The content alone does not say where it is; a hash that is not known keeps the old one.
    assert_eq!(a(&store).interim, Some(given));
    assert_eq!(
        (a(&store).size, a(&store).local_hash.as_deref()),
        (Some(2), Some("here-1"))
    );
    let place = BaseUpdate {
        id: Some(id("a")),
        place: Some((id("docs"), "b.txt".to_owned())),
        ..BaseUpdate::default()
    };
    store.update_base(root, &place).unwrap();
    assert_eq!(
        (a(&store).interim, a(&store).name.as_str()),
        (None, "b.txt")
    );
    assert_eq!(a(&store).size, Some(2));

    // A deletion that did not happen, then one that did.
    let both = [id("docs"), id("a"), id("nobody")];
    store
        .mark_removing(root, &both, Some(Side::Remote))
        .unwrap();
    assert_eq!(a(&store).removing, Some(Side::Remote));
    store.update_base(root, &place).unwrap();
    assert_eq!(a(&store).removing, Some(Side::Remote), "only a place");
    store.mark_removing(root, &both, None).unwrap();
    assert_eq!(a(&store).removing, None);
    store.mark_removing(root, &both, Some(Side::Local)).unwrap();
    store.update_base(root, &content).unwrap();
    assert_eq!(a(&store).removing, None, "both sides have it");

    // Another id, for a folder with something in it.
    let replaced = BaseUpdate {
        id: Some(id("docs-2")),
        replaces: Some(id("docs")),
        ..BaseUpdate::default()
    };
    store.update_base(root, &replaced).unwrap();
    assert_eq!(store.base_item(root, &id("docs")).unwrap(), None);
    let docs = store.base_item(root, &id("docs-2")).unwrap().unwrap();
    assert_eq!(
        (docs.name.as_str(), docs.removing),
        ("docs", Some(Side::Local))
    );
    assert_eq!(a(&store).parent, id("docs-2"));

    // Too little to know a new item by: it stays unknown.
    for (place, facts) in [
        (Some((id("root"), "x".to_owned())), None),
        (None, Some(facts(3))),
    ] {
        let update = BaseUpdate {
            id: Some(id("x")),
            place,
            facts,
            ..BaseUpdate::default()
        };
        store.update_base(root, &update).unwrap();
        assert_eq!(store.base_item(root, &id("x")).unwrap(), None);
    }
    let removed = BaseUpdate {
        forget: Some(id("nobody")),
        remove: vec![id("docs-2"), id("a")],
        ..BaseUpdate::default()
    };
    store.update_base(root, &removed).unwrap();
    assert!(below(&store, root, "root").is_empty());
    assert_eq!(below(&store, other, "root"), others);
}

#[test]
fn what_cannot_be_recorded_changes_nothing() {
    let (mut store, drive) = memory_store();
    let root = bind(&mut store, drive, "root", 1);
    store
        .update_base(root, &new_item("a", "root", "a", 1))
        .unwrap();
    let before = below(&store, root, "root");
    let removes_a = |update: BaseUpdate| BaseUpdate {
        remove: vec![id("a")],
        ..update
    };
    let mut huge = new_item("b", "root", "b", 1);
    huge.facts.as_mut().unwrap().local.size = u64::MAX;
    let nameless = BaseUpdate {
        id: None,
        ..new_item("b", "root", "b", 1)
    };
    for bad in [new_item("b", "B", "b", 1), huge, nameless] {
        assert!(matches!(
            store.update_base(root, &removes_a(bad)),
            Err(Error::InvalidBase(_))
        ));
        assert_eq!(below(&store, root, "root"), before);
    }
    for (side, identity) in [(Side::Local, None), (Side::Remote, Some(who(1)))] {
        let name = "x".to_owned();
        let half = Interim {
            side,
            name,
            identity,
        };
        assert!(matches!(
            store.mark_interim(root, &id("a"), &half),
            Err(Error::InvalidBase(_))
        ));
    }
    let gone = {
        let (mut elsewhere, drive) = memory_store();
        bind(&mut elsewhere, drive, "1", 1);
        bind(&mut elsewhere, drive, "2", 2)
    };
    assert!(matches!(
        store.update_base(gone, &BaseUpdate::default()),
        Err(Error::UnknownRoot)
    ));
    assert!(matches!(
        store.mark_removing(gone, &[], None),
        Err(Error::UnknownRoot)
    ));
    assert!(matches!(
        store.replace_root_id(gone, &id("x")),
        Err(Error::UnknownRoot)
    ));
    assert!(matches!(
        store.rebind_root(gone, &id("x"), who(1), &mark(9)),
        Err(Error::UnknownRoot)
    ));
}

#[test]
fn a_root_gets_another_id_or_another_folder() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let items = vec![root_item(), folder("docs", "root", "docs")];
    apply(&mut store, drive, &last(items, "d1"));
    let tree = all_items(&store.tree(drive));
    let root = bind(&mut store, drive, "root", 1);
    let other = bind(&mut store, drive, "shared", 2);
    for on in [root, other] {
        store.update_base(on, &new_folder("docs", "root")).unwrap();
        store
            .update_base(on, &new_item("a", "docs", "a", 1))
            .unwrap();
    }
    assert!(matches!(
        store.replace_root_id(root, &id("SHARED")),
        Err(Error::RootTaken)
    ));
    store.replace_root_id(root, &id("root-2")).unwrap();
    assert_eq!(below(&store, root, "root-2").len(), 2);
    assert!(below(&store, root, "root").is_empty());
    let bound = &store.sync_roots(drive).unwrap()[0];
    assert_eq!(
        (&bound.remote_folder, bound.identity),
        (&id("root-2"), who(1))
    );

    assert!(matches!(
        store.rebind_root(root, &id("root-2"), who(8), &mark(2)),
        Err(Error::RootTaken)
    ));
    assert_eq!(below(&store, root, "root-2").len(), 2);
    let marked = RootMark {
        disk: Some([3; 16]),
        round: 5,
        ..mark(9)
    };
    store
        .rebind_root(root, &id("root-3"), who(8), &marked)
        .unwrap();
    assert!(below(&store, root, "root-2").is_empty());
    let bound = &store.sync_roots(drive).unwrap()[0];
    assert_eq!(bound.remote_folder, id("root-3"));
    assert_eq!((bound.identity, bound.mark), (who(8), marked));
    assert_eq!(below(&store, other, "root").len(), 2);
    assert_eq!(all_items(&store.tree(drive)), tree);
}

/// The answer to an upload may write an id otherwise than the change feed does later. What
/// compares the base with the tree does so byte for byte, so both have the tree's spelling.
#[test]
fn the_base_writes_ids_as_the_tree_does() {
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    apply(&mut store, drive, &last(vec![root_item()], "d1"));
    let on = bind(&mut store, drive, "ROOT", 1);
    // Uploaded before any listing has them.
    store.update_base(on, &new_folder("d!1", "ROOT")).unwrap();
    store
        .update_base(on, &new_item("f!1", "d!1", "f", 1))
        .unwrap();
    let written = |store: &Store| {
        let mut all: Vec<_> = below(store, on, "root")
            .into_values()
            .map(|item| (item.id.as_str().to_owned(), item.parent.as_str().to_owned()))
            .collect();
        all.sort();
        all
    };
    let pair = |item: &str, parent: &str| (item.to_owned(), parent.to_owned());
    assert_eq!(written(&store), [pair("d!1", "root"), pair("f!1", "d!1")]);
    let listed = vec![folder("D!1", "root", "d"), file("F!1", "D!1", "f", 1)];
    apply(&mut store, drive, &last(listed, "d2"));
    assert_eq!(written(&store), [pair("D!1", "root"), pair("F!1", "D!1")]);
    // Listed before they are recorded.
    let replaced = BaseUpdate {
        id: Some(id("d!1")),
        replaces: Some(id("D!1")),
        ..BaseUpdate::default()
    };
    store.update_base(on, &replaced).unwrap();
    store
        .update_base(on, &new_item("f!1", "d!1", "f", 2))
        .unwrap();
    assert_eq!(written(&store), [pair("D!1", "root"), pair("F!1", "D!1")]);

    // A root's new id, known to the base before the tree has it.
    store.replace_root_id(on, &id("new!root")).unwrap();
    let bound = |store: &Store| {
        let bound = store.sync_roots(drive).unwrap();
        bound[0].remote_folder.as_str().to_owned()
    };
    assert_eq!(bound(&store), "new!root");
    apply(
        &mut store,
        drive,
        &last(vec![folder("NEW!root", "root", "n")], "d3"),
    );
    assert_eq!(bound(&store), "NEW!root");
    let children = store.base_children(on, &id("new!root")).unwrap();
    assert_eq!(children[0].parent.as_str(), "NEW!root");
}

/// Nothing is ever in itself, however the steps come to it: whoever walks the base down or up
/// gets to an end.
#[test]
fn a_loop_is_never_stored() {
    let (mut store, drive) = memory_store();
    let root = bind(&mut store, drive, "root", 1);
    for (item, parent) in [("a", "root"), ("b", "a"), ("c", "b")] {
        store.update_base(root, &new_folder(item, parent)).unwrap();
    }
    let before = below(&store, root, "root");
    let into = |item: &str, parent: &str| BaseUpdate {
        id: Some(id(item)),
        place: Some((id(parent), "x".to_owned())),
        ..BaseUpdate::default()
    };
    // An id given to another item, which then is in what it holds.
    let renamed = BaseUpdate {
        replaces: Some(id("a")),
        ..into("new", "C")
    };
    for looped in [into("a", "b"), into("a", "C"), into("b", "c"), renamed] {
        assert!(matches!(
            store.update_base(root, &looped),
            Err(Error::InvalidBase(_))
        ));
        assert_eq!(below(&store, root, "root"), before);
    }
    let whole = BaseItem {
        parent: id("c"),
        ..before[&id("a")].clone()
    };
    assert!(matches!(
        store.record_base(root, &whole),
        Err(Error::InvalidBase(_))
    ));
    // The two change places, the inner one first.
    store.update_base(root, &into("b", "root")).unwrap();
    store.update_base(root, &into("a", "b")).unwrap();
    assert_eq!(below(&store, root, "root").len(), 3);
}

/// What several steps delete adds up, whatever the clock does in between.
#[test]
fn deletions_are_counted_together() {
    const DAY: i64 = 24 * 60 * 60;
    const NOW: i64 = 1_800_000_000;
    let (mut store, drive) = memory_store();
    let root = bind(&mut store, drive, "root", 1);
    let other = bind(&mut store, drive, "shared", 2);
    let delete = |store: &mut Store, on: RootKey, side: Side, at: i64, files: usize| {
        store.update_base(on, &new_folder("d", "root")).unwrap();
        let mut remove = vec![id("d"), id("nobody")];
        for number in 0..files {
            let file = format!("f{number}");
            store
                .update_base(on, &new_item(&file, "d", "f", 1))
                .unwrap();
            remove.push(id(&file));
        }
        let gone = BaseUpdate {
            remove,
            deleted: Some(Deleted { side, at }),
            ..BaseUpdate::default()
        };
        store.update_base(on, &gone).unwrap();
        // Again, after a crash: nothing is there to be counted twice.
        store.update_base(on, &gone).unwrap();
    };
    let recent = |store: &Store, side: Side, now: i64| {
        store.recent_deletions(root, side, now - DAY).unwrap()
    };
    delete(&mut store, root, Side::Local, NOW, 3);
    delete(&mut store, root, Side::Local, NOW, 2);
    delete(&mut store, root, Side::Local, NOW + 60, 4);
    delete(&mut store, root, Side::Remote, NOW, 1);
    delete(&mut store, other, Side::Local, NOW, 5);
    delete(&mut store, root, Side::Local, NOW, 0);
    assert_eq!(recent(&store, Side::Local, NOW + 90), 9);
    assert_eq!(recent(&store, Side::Remote, NOW + 90), 1);
    assert_eq!(recent(&store, Side::Local, NOW + DAY + 1), 4);
    assert_eq!(recent(&store, Side::Local, NOW + 2 * DAY), 0);
    // The clock was put back: what is in the future now is recent.
    assert_eq!(recent(&store, Side::Local, NOW - 900 * DAY), 9);
    // It is years ahead for a while, and something is deleted then: nothing is forgotten.
    delete(&mut store, root, Side::Local, NOW + 900 * DAY, 1);
    assert_eq!(recent(&store, Side::Local, NOW + 90), 10);

    store.clear_deletions(root).unwrap();
    for side in [Side::Local, Side::Remote] {
        assert_eq!(recent(&store, side, i64::MIN + DAY), 0);
    }
    assert_eq!(store.recent_deletions(other, Side::Local, NOW).unwrap(), 5);

    // Only what is old by the clock and by the number of counts after it is forgotten.
    let all = |store: &Store| recent(store, Side::Remote, i64::MIN + DAY);
    for second in 0..1_100 {
        delete(&mut store, root, Side::Remote, NOW + second, 1);
    }
    assert_eq!(all(&store), 1_100);
    delete(&mut store, root, Side::Remote, NOW + 40 * DAY, 1);
    assert_eq!(all(&store), 1_000);
}

/// One change of the base.
#[derive(Debug, Clone)]
enum Op {
    Update(BaseUpdate),
    Whole(BaseItem),
    Interim(ItemId, Interim),
    Removing(Vec<ItemId>, Option<Side>),
    RootId(ItemId),
    Rebind(ItemId, u64),
    ClearDeletions,
}

/// The base of one root as it should be.
#[derive(Debug, Clone, PartialEq)]
struct Bound {
    folder: ItemId,
    identity: LocalIdentity,
    items: BTreeMap<ItemId, BaseItem>,
    /// The files deleted on this computer and on the drive, each since the times in `SINCE`.
    deletions: [[u64; 3]; 2],
}

/// From when deletions are counted: all of them, or some.
const SINCE: [i64; 3] = [i64::MIN, 2, 4];

/// What one step makes of `items`.
fn stepped(
    mut items: BTreeMap<ItemId, BaseItem>,
    update: &BaseUpdate,
) -> Option<BTreeMap<ItemId, BaseItem>> {
    items.retain(|id, _| !update.remove.contains(id) && update.forget.as_ref() != Some(id));
    let records = update.replaces.is_some() || update.place.is_some() || update.facts.is_some();
    if !records {
        return Some(items);
    }
    let id = update.id.as_ref()?;
    let known = |old: &ItemId| items.get(old).cloned();
    let before = update.replaces.as_ref().and_then(known).or(known(id));
    if let Some(old) = &update.replaces {
        items.remove(old);
        items.remove(id);
        for item in items.values_mut().filter(|item| item.parent == *old) {
            item.parent = id.clone();
        }
    }
    let (place, new) = (update.place.clone(), update.facts.clone());
    let interim = before.as_ref().and_then(|item| item.interim.clone());
    let interim = interim.filter(|_| place.is_none());
    let removing = before.as_ref().and_then(|item| item.removing);
    let removing = removing.filter(|_| new.is_none());
    let old_hash = before.as_ref().and_then(|item| item.local_hash.clone());
    let place = place.or(before
        .as_ref()
        .map(|item| (item.parent.clone(), item.name.clone())));
    let new = new.or(before.map(|item| BaseFacts {
        kind: item.kind,
        size: item.size,
        hash: item.hash,
        etag: item.etag,
        ctag: item.ctag,
        modified_ms: item.modified_ms,
        local: item.local,
        local_hash: item.local_hash,
    }));
    if let (Some((parent, name)), Some(new)) = (place, new) {
        if parent == *id {
            return None;
        }
        let item = BaseItem {
            id: id.clone(),
            parent,
            name,
            kind: new.kind,
            size: new.size,
            hash: new.hash,
            etag: new.etag,
            ctag: new.ctag,
            modified_ms: new.modified_ms,
            local: new.local,
            local_hash: new
                .local_hash
                .or(old_hash.filter(|_| new.kind == BaseKind::File)),
            interim,
            removing,
        };
        items.insert(id.clone(), item);
    }
    Some(items)
}

/// What `op` makes of `bound`; `None` when it must be refused.
fn after(bound: &Bound, taken: &ItemId, op: &Op) -> Option<Bound> {
    let mut next = bound.clone();
    match op {
        Op::Update(update) => {
            if let Some(deleted) = update.deleted {
                let files: BTreeSet<_> = update
                    .remove
                    .iter()
                    .filter(|id| {
                        update.forget.as_ref() != Some(id)
                            && next
                                .items
                                .get(id)
                                .is_some_and(|item| item.kind == BaseKind::File)
                    })
                    .collect();
                let counts = &mut next.deletions[usize::from(deleted.side == Side::Remote)];
                for (count, since) in counts.iter_mut().zip(SINCE) {
                    if deleted.at >= since {
                        *count += u64::try_from(files.len()).unwrap();
                    }
                }
            }
            next.items = stepped(next.items, update)?;
        }
        Op::Whole(item) => {
            if item.parent == item.id {
                return None;
            }
            next.items.insert(item.id.clone(), item.clone());
        }
        Op::Interim(id, interim) => {
            if let Some(item) = next.items.get_mut(id) {
                item.interim = Some(interim.clone());
            }
        }
        Op::Removing(ids, side) => {
            for id in ids {
                if let Some(item) = next.items.get_mut(id) {
                    item.removing = *side;
                }
            }
        }
        Op::ClearDeletions => next.deletions = [[0; 3]; 2],
        Op::RootId(new) => {
            if new == taken {
                return None;
            }
            next.items.remove(new);
            for item in next
                .items
                .values_mut()
                .filter(|item| item.parent == bound.folder)
            {
                item.parent = new.clone();
            }
            next.folder = new.clone();
        }
        Op::Rebind(new, inode) => {
            if new == taken {
                return None;
            }
            next.items.clear();
            next.folder = new.clone();
            next.identity = who(*inode);
        }
    }
    let ends = |start: &ItemId| {
        let mut above = start;
        for _ in 0..=next.items.len() {
            match next.items.get(above) {
                Some(item) => above = &item.parent,
                None => return true,
            }
        }
        false
    };
    next.items.keys().all(ends).then_some(next)
}

fn perform(store: &mut Store, root: RootKey, byte: u8, op: &Op) -> Result<(), Error> {
    match op {
        Op::Update(update) => store.update_base(root, update),
        Op::Whole(item) => store.record_base(root, item),
        Op::Interim(id, interim) => store.mark_interim(root, id, interim).map(|_| ()),
        Op::Removing(ids, side) => store.mark_removing(root, ids, *side),
        Op::ClearDeletions => store.clear_deletions(root),
        Op::RootId(new) => store.replace_root_id(root, new),
        Op::Rebind(new, inode) => store.rebind_root(root, new, who(*inode), &mark(byte)),
    }
}

/// The ids there are: few, so that steps meet, each in either case.
const IDS: usize = 7;

fn some_id() -> impl Strategy<Value = ItemId> {
    (0..IDS, any::<bool>()).prop_map(|(number, upper)| {
        let text = format!("item!{number}");
        id(&if upper { text.to_uppercase() } else { text })
    })
}

fn some_side() -> impl Strategy<Value = Side> {
    prop_oneof![Just(Side::Local), Just(Side::Remote)]
}

fn some_interim() -> impl Strategy<Value = Interim> {
    (some_side(), 0..5_u64).prop_map(|(side, inode)| Interim {
        side,
        name: format!("tmp{inode}"),
        identity: (side == Side::Local).then(|| who(inode)),
    })
}

fn some_facts() -> impl Strategy<Value = BaseFacts> {
    (0..5_u64, any::<bool>(), any::<bool>()).prop_map(|(version, hashed, folder)| BaseFacts {
        kind: if folder {
            BaseKind::Folder
        } else {
            BaseKind::File
        },
        local_hash: (hashed && !folder).then(|| format!("here-{version}")),
        ..facts(version)
    })
}

fn update() -> impl Strategy<Value = BaseUpdate> {
    let maybe = || prop::option::weighted(0.3, some_id());
    (
        prop::option::weighted(0.95, some_id()),
        maybe(),
        maybe(),
        prop::option::of((some_id(), "[a-c]")),
        prop::option::of(some_facts()),
        prop::collection::vec(some_id(), 0..3),
        prop::option::of((some_side(), 0..6_i64)),
    )
        .prop_map(
            |(id, forget, replaces, place, facts, remove, deleted)| BaseUpdate {
                id,
                forget,
                replaces,
                place,
                facts,
                remove,
                deleted: deleted.map(|(side, at)| Deleted { side, at }),
            },
        )
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        8 => update().prop_map(Op::Update),
        2 => (some_id(), some_id(), some_facts(), prop::option::of(some_interim())).prop_map(
            |(id, parent, facts, interim)| Op::Whole(BaseItem {
                id,
                parent,
                name: "whole".to_owned(),
                kind: facts.kind,
                size: facts.size,
                hash: facts.hash,
                etag: facts.etag,
                ctag: facts.ctag,
                modified_ms: facts.modified_ms,
                local: facts.local,
                local_hash: facts.local_hash,
                interim,
                removing: None,
            })
        ),
        2 => (some_id(), some_interim()).prop_map(|(id, interim)| Op::Interim(id, interim)),
        2 => (prop::collection::vec(some_id(), 0..4), prop::option::of(some_side()))
            .prop_map(|(ids, side)| Op::Removing(ids, side)),
        1 => some_id().prop_map(Op::RootId),
        1 => (some_id(), 0..5_u64).prop_map(|(id, inode)| Op::Rebind(id, inode)),
        1 => Just(Op::ClearDeletions),
    ]
}

/// What the database has of one root.
fn read(store: &Store, drive: DriveKey, which: usize) -> Bound {
    let bound = store.sync_roots(drive).unwrap().remove(which);
    let items: BTreeMap<_, _> = (0..IDS)
        .filter_map(|number| {
            let item = id(&format!("item!{number}"));
            store.base_item(bound.key, &item).unwrap()
        })
        .map(|item| (item.id.clone(), item))
        .collect();
    for item in items.values() {
        let beside = store.base_children(bound.key, &item.parent).unwrap();
        assert!(beside.contains(item));
        let same = store
            .base_by_identity(bound.key, &item.local.identity)
            .unwrap();
        assert!(same.contains(item));
    }
    let deletions = [Side::Local, Side::Remote]
        .map(|side| SINCE.map(|since| store.recent_deletions(bound.key, side, since).unwrap()));
    Bound {
        folder: bound.remote_folder,
        identity: bound.identity,
        items,
        deletions,
    }
}

/// How an operation is stopped: at which of its steps, and as what.
fn stop() -> impl Strategy<Value = Option<(u32, Stop)>> {
    prop::option::of((
        0..5_u32,
        prop_oneof![Just(Stop::Crash), Just(Stop::DiskFull)],
    ))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(common::cases(128)))]

    /// Any steps on two roots, stopped anywhere, against a map.
    #[test]
    fn the_base_is_what_the_steps_made_it(
        ops in prop::collection::vec((0..2_usize, op(), stop()), 1..40),
    ) {
        let (mut store, drive) = memory_store();
        let keys = [
            bind(&mut store, drive, "root-a", 1),
            bind(&mut store, drive, "root-b", 2),
        ];
        let mut model = [read(&store, drive, 0), read(&store, drive, 1)];
        for (which, op, stop) in &ops {
            let next = after(&model[*which], &model[1 - which].folder, op);
            if let Some((step, how)) = *stop {
                stop_after(step, how);
            }
            let byte = [1, 2][*which];
            let ended = catch_unwind(AssertUnwindSafe(|| {
                perform(&mut store, keys[*which], byte, op)
            }));
            let stopped = stop.is_some() && !never_stopped();
            match ended {
                Err(payload) => {
                    prop_assert!(stopped && payload.is::<Crashed>(), "{op:?}");
                }
                Ok(Err(error)) if stopped => {
                    prop_assert!(matches!(error, Error::Io { .. }), "{op:?}: {error:?}");
                }
                Ok(result) => {
                    prop_assert_eq!(result.is_ok(), next.is_some(), "{:?}: {:?}", op, result);
                    if let Some(next) = next {
                        model[*which] = next;
                    }
                }
            }
            prop_assert_eq!(&read(&store, drive, 0), &model[0], "{:?}", op);
            prop_assert_eq!(&read(&store, drive, 1), &model[1], "{:?}", op);
        }
        store.check_integrity().unwrap();
    }
}

/// Set in this test binary's environment when it runs itself as the writer that is killed.
const WRITER: &str = "MY_DRIVE_STATE_TEST_BASE_WRITER";

/// Items that the writer removes, one with each step.
const DOOMED: u64 = 300;

fn moving(number: u64) -> String {
    format!("moving!{number}")
}

/// Step `number`: the folder gets another id and name, a new version is known of it, and one item
/// goes.
fn numbered(number: u64) -> BaseUpdate {
    BaseUpdate {
        replaces: Some(id(&moving(number - 1))),
        remove: vec![id(&format!("doomed!{number}"))],
        ..new_item(&moving(number), "root", &format!("{number}"), number)
    }
}

/// How far the writer came.
fn reached(store: &Store, root: RootKey) -> u64 {
    let found: Vec<_> = store
        .base_children(root, &id("root"))
        .unwrap()
        .into_iter()
        .filter(|item| item.id.as_str().starts_with("moving!"))
        .collect();
    let [item] = found.as_slice() else {
        panic!("{found:?}");
    };
    let number = item.size.unwrap();
    assert_eq!(item.id, id(&moving(number)));
    assert_eq!(item.name, format!("{number}"));
    number
}

#[test]
fn a_writer_killed_at_any_moment_leaves_whole_steps() {
    if let Some(folder) = std::env::var_os(WRITER) {
        let mut store = Store::open(Path::new(&folder), &account(), None)
            .unwrap()
            .store;
        let drive = store.drive(&drive_id()).unwrap().unwrap();
        let root = store.sync_roots(drive).unwrap()[0].key;
        for number in reached(&store, root) + 1..=u64::MAX {
            store.update_base(root, &numbered(number)).unwrap();
            // Not `println!`, which the test harness keeps to itself.
            std::io::stdout().write_all(b"!").unwrap();
            std::io::stdout().flush().unwrap();
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (mut store, drive) = store_in(dir.path());
    let root = bind(&mut store, drive, "root", 1);
    store
        .update_base(root, &new_item(&moving(0), "root", "0", 0))
        .unwrap();
    store
        .update_base(root, &new_item("inside", &moving(0), "inside", 1))
        .unwrap();
    for number in 1..=DOOMED {
        let doomed = new_item(&format!("doomed!{number}"), "root", "doomed", 1);
        store.update_base(root, &doomed).unwrap();
    }
    store.close().unwrap();
    let mut before = 0;
    for attempt in 0..12_u64 {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "a_writer_killed_at_any_moment_leaves_whole_steps",
                "--test-threads=1",
            ])
            .env(WRITER, dir.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // However busy the machine is: only once it writes, and then at any moment.
        let mut said = child.stdout.take().unwrap();
        let mut byte = [0];
        while byte != *b"!" {
            said.read_exact(&mut byte).unwrap();
        }
        std::thread::sleep(Duration::from_millis((attempt * 37) % 150));
        child.kill().unwrap();
        child.wait().unwrap();
        let opened = Store::open(dir.path(), &account(), None).unwrap();
        assert_eq!(opened.event, OpenEvent::Opened);
        let store = opened.store;
        store.check_integrity().unwrap();
        let number = reached(&store, root);
        assert!(number > before);
        before = number;
        let inside = store.base_item(root, &id("inside")).unwrap().unwrap();
        assert_eq!(inside.parent, id(&moving(number)));
        let left = store.base_children(root, &id("root")).unwrap().len() - 1;
        assert_eq!(u64::try_from(left).unwrap(), DOOMED.saturating_sub(number));
        store.close().unwrap();
    }
}
