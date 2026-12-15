//! Property tests against a model of a remote drive. Random operations (create, rename, move,
//! edit, delete, restore from the recycle bin) change the model; a sync sends what changed as
//! Graph's delta does (each changed item's latest state, in a random order, split into random
//! pages, the children of a deleted folder sometimes left out); a resync enumerates everything
//! again. After every sync:
//!
//! - the database's present items are exactly the model's, each with the model's path, kind,
//!   name and size, and nothing is unreachable (no orphans, no loops);
//! - the same history applied as one page per sync gives exactly the same database
//!   (page by page equals all at once);
//! - after every page, mid-sequence, the readers keep their rules (bounded walks, consistent
//!   listings and lookups).
//!
//! Run with `PROPTEST_CASES=10000` before finishing a change to the state crate.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests: a panic is how a test fails"
)]

mod common;

use std::collections::{BTreeMap, BTreeSet};

use common::{id, link};
use my_drive_state::{
    Cursor, DeltaItem, DeltaPage, DriveKey, ItemKind, ItemState, PageLink, RemoteEntry, ResyncKind,
    Store, Tombstone,
    fuzzing::{check_tree, memory_store},
};
use proptest::prelude::*;

const NAMES: &[&str] = &["a", "b", "A", "c.txt", "Docs", "same", "x y"];

#[derive(Debug, Clone)]
enum Op {
    Create {
        folder: bool,
        parent: usize,
        name: usize,
    },
    Rename {
        target: usize,
        name: usize,
    },
    Move {
        target: usize,
        parent: usize,
    },
    Edit {
        target: usize,
        size: u64,
    },
    Delete {
        target: usize,
    },
    Restore {
        target: usize,
    },
    Sync {
        seed: u64,
        omit_children: bool,
    },
    Resync {
        seed: u64,
    },
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (any::<bool>(), any::<usize>(), 0..NAMES.len())
            .prop_map(|(folder, parent, name)| Op::Create { folder, parent, name }),
        1 => (any::<usize>(), 0..NAMES.len()).prop_map(|(target, name)| Op::Rename { target, name }),
        2 => (any::<usize>(), any::<usize>()).prop_map(|(target, parent)| Op::Move { target, parent }),
        1 => (any::<usize>(), 0..1000_u64).prop_map(|(target, size)| Op::Edit { target, size }),
        1 => any::<usize>().prop_map(|target| Op::Delete { target }),
        1 => any::<usize>().prop_map(|target| Op::Restore { target }),
        2 => (any::<u64>(), any::<bool>()).prop_map(|(seed, omit_children)| Op::Sync { seed, omit_children }),
        1 => any::<u64>().prop_map(|seed| Op::Resync { seed }),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Node {
    parent: String,
    name: String,
    folder: bool,
    size: u64,
    alive: bool,
}

/// A small, fast, seeded random source for orders and page splits.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0.max(1);
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound.max(1)).unwrap()).unwrap()
    }

    fn shuffle<T>(&mut self, items: &mut [T]) {
        for index in (1..items.len()).rev() {
            items.swap(index, self.below(index + 1));
        }
    }
}

#[derive(Default)]
struct Model {
    nodes: BTreeMap<String, Node>,
    next: u32,
    /// Changed since the last sync: each is sent with its latest state.
    changed: BTreeSet<String>,
    /// Changed by an operation of its own (not only by its folder's deletion).
    touched: BTreeSet<String>,
    /// The items deleted together, by the deleted top item: what a restore brings back.
    deleted_with: BTreeMap<String, Vec<String>>,
}

impl Model {
    fn alive(&self, folders_only: bool) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|(_, node)| node.alive && (!folders_only || node.folder))
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn folders_with_root(&self) -> Vec<String> {
        let mut folders = vec!["root".to_owned()];
        folders.extend(self.alive(true));
        folders
    }

    fn below(&self, top: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut queue = vec![top.to_owned()];
        while let Some(current) = queue.pop() {
            for (id, node) in &self.nodes {
                if node.parent == current && node.alive {
                    found.push(id.clone());
                    queue.push(id.clone());
                }
            }
        }
        found
    }

    fn path(&self, id: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut current = id;
        while current != "root" {
            let node = &self.nodes[current];
            names.push(node.name.clone());
            current = &node.parent;
        }
        names.reverse();
        names
    }

    fn touch(&mut self, id: &str) {
        self.changed.insert(id.to_owned());
        self.touched.insert(id.to_owned());
    }

    fn apply(&mut self, op: &Op) {
        match *op {
            Op::Create {
                folder,
                parent,
                name,
            } => {
                let parents = self.folders_with_root();
                let parent = parents[parent % parents.len()].clone();
                self.next += 1;
                let id = format!("n{}", self.next);
                self.nodes.insert(
                    id.clone(),
                    Node {
                        parent,
                        name: NAMES[name].to_owned(),
                        folder,
                        size: if folder { 0 } else { u64::from(self.next) },
                        alive: true,
                    },
                );
                self.touch(&id);
            }
            Op::Rename { target, name } => {
                let alive = self.alive(false);
                if let Some(id) = alive.get(target % alive.len().max(1)).cloned() {
                    NAMES[name].clone_into(&mut self.nodes.get_mut(&id).unwrap().name);
                    self.touch(&id);
                }
            }
            Op::Move { target, parent } => {
                let alive = self.alive(false);
                let Some(id) = alive.get(target % alive.len().max(1)).cloned() else {
                    return;
                };
                let below: BTreeSet<String> = self.below(&id).into_iter().collect();
                let parents: Vec<String> = self
                    .folders_with_root()
                    .into_iter()
                    .filter(|folder| *folder != id && !below.contains(folder))
                    .collect();
                self.nodes
                    .get_mut(&id)
                    .unwrap()
                    .parent
                    .clone_from(&parents[parent % parents.len()]);
                self.touch(&id);
            }
            Op::Edit { target, size } => {
                let files: Vec<String> = self
                    .alive(false)
                    .into_iter()
                    .filter(|id| !self.nodes[id].folder)
                    .collect();
                if let Some(id) = files.get(target % files.len().max(1)).cloned() {
                    self.nodes.get_mut(&id).unwrap().size = size;
                    self.touch(&id);
                }
            }
            Op::Delete { target } => {
                let alive = self.alive(false);
                let Some(id) = alive.get(target % alive.len().max(1)).cloned() else {
                    return;
                };
                let mut group = self.below(&id);
                group.push(id.clone());
                for member in &group {
                    self.nodes.get_mut(member).unwrap().alive = false;
                    self.changed.insert(member.clone());
                }
                self.touched.insert(id.clone());
                self.deleted_with.insert(id, group);
            }
            Op::Restore { target } => {
                let restorable: Vec<String> = self
                    .deleted_with
                    .keys()
                    .filter(|top| {
                        let parent = &self.nodes[*top].parent;
                        parent == "root" || self.nodes[parent].alive
                    })
                    .cloned()
                    .collect();
                if let Some(top) = restorable.get(target % restorable.len().max(1)).cloned() {
                    let group = self.deleted_with.remove(&top).unwrap();
                    for member in group {
                        self.nodes.get_mut(&member).unwrap().alive = true;
                        self.touch(&member);
                    }
                }
            }
            Op::Sync { .. } | Op::Resync { .. } => {}
        }
        // A deleted top whose group was partly deleted again cannot be restored as it was.
        let nodes = &self.nodes;
        self.deleted_with.retain(|top, group| {
            !nodes[top].alive && group.iter().all(|member| !nodes[member].alive)
        });
    }

    fn entry(&self, id: &str) -> DeltaItem {
        let node = &self.nodes[id];
        DeltaItem::Present(RemoteEntry {
            id: common::id(id),
            parent: Some(common::id(&node.parent)),
            name: node.name.clone(),
            kind: if node.folder {
                ItemKind::Folder
            } else {
                ItemKind::File
            },
            size: Some(node.size),
            hash: (!node.folder).then(|| format!("hash-{}", node.size)),
            etag: Some(format!("{id}-{}-{}", node.size, node.name)),
            ctag: None,
            modified_ms: None,
        })
    }

    fn root_entry() -> DeltaItem {
        common::root()
    }

    /// What changed since the last sync, as Graph's delta sends it (in no particular order).
    fn delta(&mut self, rng: &mut Rng, omit_children: bool) -> Vec<DeltaItem> {
        let mut items = Vec::new();
        for id in std::mem::take(&mut self.changed) {
            let node = &self.nodes[&id];
            if node.alive {
                items.push(self.entry(&id));
                continue;
            }
            let parent_dead = node.parent != "root" && !self.nodes[&node.parent].alive;
            // A personal drive reports only the deleted folder; its untouched children go
            // with it.
            if omit_children && parent_dead && !self.touched.contains(&id) {
                continue;
            }
            let with_details = rng.below(2) == 0;
            items.push(DeltaItem::Deleted(Tombstone {
                id: common::id(&id),
                parent: with_details.then(|| common::id(&node.parent)),
                name: with_details.then(|| node.name.clone()),
                kind: None,
            }));
        }
        self.touched.clear();
        rng.shuffle(&mut items);
        items
    }

    /// Every item that exists, as a full enumeration sends it.
    fn enumeration(&mut self, rng: &mut Rng) -> Vec<DeltaItem> {
        self.changed.clear();
        self.touched.clear();
        let mut items: Vec<DeltaItem> = self.alive(false).iter().map(|id| self.entry(id)).collect();
        items.push(Self::root_entry());
        rng.shuffle(&mut items);
        items
    }
}

/// Two databases with one history: `paged` gets each sync in random pages, `whole` as one.
struct Pair {
    paged: (Store, DriveKey),
    whole: (Store, DriveKey),
    syncs: u32,
}

impl Pair {
    fn new() -> Self {
        Self {
            paged: memory_store(),
            whole: memory_store(),
            syncs: 0,
        }
    }

    fn send(&mut self, items: Vec<DeltaItem>, rng: &mut Rng) {
        self.syncs += 1;
        let final_link = link(&format!("final-{}", self.syncs));
        // Paged: cut at random places; a reader checks every intermediate state.
        let (store, drive) = (&mut self.paged.0, self.paged.1);
        let mut rest = items.clone();
        let mut page = 0;
        loop {
            let take = if rest.is_empty() {
                0
            } else {
                rng.below(rest.len() + 1)
            };
            let chunk: Vec<DeltaItem> = rest.drain(..take).collect();
            let last = rest.is_empty();
            page += 1;
            let delta = DeltaPage {
                items: chunk,
                link: if last {
                    PageLink::Final(final_link.clone())
                } else {
                    PageLink::Next(link(&format!("next-{}-{page}", self.syncs)))
                },
            };
            let cursor = store.cursor(drive).unwrap();
            let applied = store.apply_delta_page(drive, &cursor, &delta).unwrap();
            assert_eq!(applied.completed, last);
            check_tree(&store.tree(drive));
            if last {
                break;
            }
        }
        // Whole: one page.
        let (store, drive) = (&mut self.whole.0, self.whole.1);
        let cursor = store.cursor(drive).unwrap();
        store
            .apply_delta_page(
                drive,
                &cursor,
                &DeltaPage {
                    items,
                    link: PageLink::Final(final_link),
                },
            )
            .unwrap();
    }

    fn resync(&mut self) {
        for (store, drive) in [&mut self.paged, &mut self.whole] {
            assert_eq!(
                store
                    .begin_resync(*drive, ResyncKind::UploadDifferences)
                    .unwrap(),
                Cursor::Start
            );
        }
    }
}

/// The database holds exactly the model's tree.
fn check_against(model: &Model, store: &Store, drive: DriveKey) {
    let tree = store.tree(drive);
    assert!(tree.status().unwrap().complete);
    assert!(
        tree.unreachable().unwrap().is_empty(),
        "{:?}",
        tree.unreachable()
    );
    let present: BTreeSet<String> = tree
        .all_items()
        .unwrap()
        .into_iter()
        .filter(|item| item.state == ItemState::Present && item.kind != Some(ItemKind::Root))
        .map(|item| item.id.as_str().to_owned())
        .collect();
    let alive: BTreeSet<String> = model.alive(false).into_iter().collect();
    assert_eq!(present, alive);
    for id in &alive {
        let node = &model.nodes[id];
        let item = tree.item(&common::id(id)).unwrap().unwrap();
        assert_eq!(item.name.as_deref(), Some(node.name.as_str()));
        assert_eq!(
            item.parent.as_ref().map(my_drive_state::ItemId::as_str),
            Some(node.parent.as_str())
        );
        assert_eq!(
            item.kind,
            Some(if node.folder {
                ItemKind::Folder
            } else {
                ItemKind::File
            })
        );
        assert_eq!(item.size, Some(node.size));
        assert_eq!(tree.path_of(&common::id(id)).unwrap(), Some(model.path(id)));
    }
    let summary = tree.summary().unwrap();
    let files = alive.iter().filter(|id| !model.nodes[*id].folder).count();
    assert_eq!(summary.files, u64::try_from(files).unwrap());
    assert_eq!(summary.folders, u64::try_from(alive.len() - files).unwrap());
    check_tree(&tree);
}

fn run(ops: &[Op]) {
    let mut model = Model::default();
    let mut pair = Pair::new();
    let mut enumerated = false;
    for op in ops {
        model.apply(op);
        match *op {
            Op::Sync {
                seed,
                omit_children,
            } => {
                let mut rng = Rng(seed);
                let items = if enumerated {
                    model.delta(&mut rng, omit_children)
                } else {
                    model.enumeration(&mut rng)
                };
                pair.send(items, &mut rng);
                enumerated = true;
            }
            Op::Resync { seed } if enumerated => {
                let mut rng = Rng(seed);
                pair.resync();
                let items = model.enumeration(&mut rng);
                pair.send(items, &mut rng);
                // Whatever the database had that the enumeration did not list is missing, and
                // the model agrees it is gone.
                let tree = pair.paged.0.tree(pair.paged.1);
                for item in tree.all_items().unwrap() {
                    if item.state == ItemState::Missing {
                        assert!(!model.nodes[item.id.as_str()].alive);
                    }
                }
            }
            _ => continue,
        }
        check_against(&model, &pair.paged.0, pair.paged.1);
        assert_eq!(
            pair.paged.0.tree(pair.paged.1).all_items().unwrap(),
            pair.whole.0.tree(pair.whole.1).all_items().unwrap(),
            "page by page and all at once differ"
        );
        assert_eq!(
            pair.paged.0.cursor(pair.paged.1).unwrap(),
            pair.whole.0.cursor(pair.whole.1).unwrap()
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(common::cases(64)))]

    #[test]
    fn the_database_follows_the_drive_through_any_history(ops in prop::collection::vec(op(), 1..60)) {
        run(&ops);
    }
}

#[test]
fn a_long_history_with_every_operation() {
    let mut ops = Vec::new();
    for round in 0..40_usize {
        ops.extend([
            Op::Create {
                folder: true,
                parent: round,
                name: round % NAMES.len(),
            },
            Op::Create {
                folder: false,
                parent: round * 3,
                name: (round + 1) % NAMES.len(),
            },
            Op::Create {
                folder: false,
                parent: round * 5,
                name: (round + 2) % NAMES.len(),
            },
            Op::Move {
                target: round * 7,
                parent: round * 11,
            },
            Op::Rename {
                target: round * 13,
                name: round % NAMES.len(),
            },
            Op::Edit {
                target: round,
                size: u64::try_from(round).unwrap(),
            },
        ]);
        if round % 4 == 1 {
            ops.push(Op::Delete { target: round * 17 });
        }
        if round % 6 == 3 {
            ops.push(Op::Restore { target: round });
        }
        ops.push(Op::Sync {
            seed: u64::try_from(round).unwrap() + 1,
            omit_children: round % 2 == 0,
        });
        if round % 10 == 9 {
            ops.push(Op::Resync {
                seed: u64::try_from(round).unwrap(),
            });
        }
    }
    run(&ops);
}

#[test]
fn ids_are_shared_with_the_helpers() {
    assert_eq!(id("root").as_str(), "root");
}
