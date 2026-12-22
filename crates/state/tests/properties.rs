//! Property tests against a model of a remote drive. Random operations (create, rename, move,
//! edit, delete, restore from the recycle bin) change the model; a sync sends what changed as
//! Graph's delta does (each changed item's latest state, in a random order, split into random
//! pages, the children of a deleted folder sometimes left out); a resync enumerates everything
//! again, sometimes with a new id for every item, the root included. Items sometimes come
//! without a usable name or parent, a restored folder sometimes alone; a full enumeration
//! sometimes misses items that are there; and some attempts at a sequence are abandoned after a
//! few pages and restarted. After every sync the drive is asked about what it did not list, and
//! then:
//!
//! - nothing that exists was ever taken for gone, before the drive answered or after;
//! - the database's present items are exactly the model's, each with the model's path, kind,
//!   name and size; what is unreachable is exactly the unusable items and what is below them (no
//!   orphans, no loops), all of it reported. The one thing the database cannot know is that an
//!   item last listed without a parent went with its folder when the provider does not say so:
//!   exactly those items (and what is below them) stay, held back, until they are listed again
//!   or a full enumeration ends;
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
    Answer, DeltaItem, DeltaPage, DriveKey, Error, Fate, HeldReason, ItemKind, ItemState, PageLink,
    Position, Question, RemoteEntry, ResyncKind, SettledTree, Store, Tombstone, UnusableItem,
    UnusableReason,
    fuzzing::{abandon, all_items, check_tree, memory_store, resync},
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
        /// The provider lists only the restored item, not what came back in it, as far as it had
        /// listed that before (an item it never listed is always news).
        alone: bool,
    },
    /// The provider describes the item without a usable name or parent, until it is renamed or
    /// moved.
    Break {
        target: usize,
        reason: UnusableReason,
    },
    Sync {
        seed: u64,
        omit_children: bool,
    },
    Resync {
        seed: u64,
        /// Every item has another id from now on.
        new_ids: bool,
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
        1 => (any::<usize>(), any::<bool>())
            .prop_map(|(target, alone)| Op::Restore { target, alone }),
        2 => (any::<u64>(), any::<bool>()).prop_map(|(seed, omit_children)| Op::Sync { seed, omit_children }),
        1 => (any::<u64>(), any::<bool>()).prop_map(|(seed, new_ids)| Op::Resync { seed, new_ids }),
        1 => (any::<usize>(), prop_oneof![
            Just(UnusableReason::Name),
            Just(UnusableReason::NoParent),
            Just(UnusableReason::InvalidParent),
            Just(UnusableReason::OwnParent),
        ]).prop_map(|(target, reason)| Op::Break { target, reason }),
    ]
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Node {
    parent: String,
    name: String,
    folder: bool,
    size: u64,
    alive: bool,
    broken: Option<UnusableReason>,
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
    /// How often every item got a new id.
    ids: u32,
    /// Changed since the last sync: each is sent with its latest state.
    changed: BTreeSet<String>,
    /// Changed by an operation of its own (not only by its folder's deletion).
    touched: BTreeSet<String>,
    /// The items deleted together, by the deleted top item: what a restore brings back.
    deleted_with: BTreeMap<String, Vec<String>>,
    /// Deleted, but the provider left them out and the database cannot tell: they were last
    /// listed without a parent, or below an item that was.
    untold: BTreeSet<String>,
    /// Deleted when the last sync ended, and the database knew it. One of these restored and
    /// deleted again without a word stays deleted there, rightly.
    known_gone: BTreeSet<String>,
    /// Every id the provider ever listed, as it sent it.
    listed: BTreeSet<my_drive_state::ItemId>,
}

impl Model {
    /// The id the provider gives the item now.
    fn sent_id(&self, id: &str) -> my_drive_state::ItemId {
        if self.ids == 0 {
            common::id(id)
        } else {
            common::id(&format!("{id}~{}", self.ids))
        }
    }

    /// Whether the item or a folder above it is unusable.
    fn held_back(&self, id: &str) -> bool {
        let mut current = id;
        while current != "root" {
            let node = &self.nodes[current];
            if node.broken.is_some() {
                return true;
            }
            current = &node.parent;
        }
        false
    }

    /// Whether the way up from the item, as the database knows it, ends before a folder in
    /// `told` (the deletions the provider sent): at an item listed without a parent.
    fn cut_off(&self, id: &str, told: &BTreeSet<String>) -> bool {
        let mut current = id;
        while !told.contains(current) {
            let node = &self.nodes[current];
            if node
                .broken
                .is_some_and(|reason| reason != UnusableReason::Name)
            {
                return true;
            }
            current = &node.parent;
        }
        false
    }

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

    fn break_item(&mut self, target: usize, reason: UnusableReason) {
        let alive = self.alive(false);
        if let Some(id) = alive.get(target % alive.len().max(1)).cloned() {
            self.nodes.get_mut(&id).unwrap().broken = Some(reason);
            self.touch(&id);
        }
    }

    fn restore(&mut self, target: usize, alone: bool) {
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
                if !alone || member == top || !self.listed.contains(&self.sent_id(&member)) {
                    self.touch(&member);
                } else if !self.touched.contains(&member) {
                    self.changed.remove(&member);
                }
            }
        }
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
                        broken: None,
                    },
                );
                self.touch(&id);
            }
            Op::Rename { target, name } => {
                let alive = self.alive(false);
                if let Some(id) = alive.get(target % alive.len().max(1)).cloned() {
                    let node = self.nodes.get_mut(&id).unwrap();
                    NAMES[name].clone_into(&mut node.name);
                    node.broken = None;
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
                let node = self.nodes.get_mut(&id).unwrap();
                node.parent.clone_from(&parents[parent % parents.len()]);
                node.broken = None;
                self.touch(&id);
            }
            Op::Break { target, reason } => self.break_item(target, reason),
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
            Op::Restore { target, alone } => self.restore(target, alone),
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
        if let Some(reason) = node.broken {
            return DeltaItem::Unusable(UnusableItem {
                id: self.sent_id(id),
                reason,
                name: Some(format!("{}/", node.name)),
                parent: (reason == UnusableReason::Name).then(|| self.sent_id(&node.parent)),
            });
        }
        DeltaItem::Present(RemoteEntry {
            id: self.sent_id(id),
            parent: Some(self.sent_id(&node.parent)),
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

    fn root_entry(&self) -> DeltaItem {
        match common::root() {
            DeltaItem::Present(root) => DeltaItem::Present(RemoteEntry {
                id: self.sent_id("root"),
                ..root
            }),
            other => other,
        }
    }

    /// What changed since the last sync, as Graph's delta sends it (in no particular order).
    fn delta(&mut self, rng: &mut Rng, omit_children: bool) -> Vec<DeltaItem> {
        let mut items = Vec::new();
        let mut told = BTreeSet::new();
        let mut left_out = Vec::new();
        for id in std::mem::take(&mut self.changed) {
            self.untold.remove(&id);
            let node = &self.nodes[&id];
            if node.alive {
                items.push(self.entry(&id));
                continue;
            }
            let parent_dead = node.parent != "root" && !self.nodes[&node.parent].alive;
            // A personal drive reports only the deleted folder; its untouched children go
            // with it.
            if omit_children && parent_dead && !self.touched.contains(&id) {
                left_out.push(id);
                continue;
            }
            let with_details = rng.below(2) == 0;
            items.push(DeltaItem::Deleted(Tombstone {
                id: self.sent_id(&id),
                parent: with_details.then(|| self.sent_id(&node.parent)),
                name: with_details.then(|| node.name.clone()),
                kind: None,
            }));
            told.insert(id);
        }
        self.listed
            .extend(items.iter().map(|item| item.id().clone()));
        left_out.retain(|id| !self.known_gone.contains(id) && self.cut_off(id, &told));
        self.untold.extend(left_out);
        self.touched.clear();
        rng.shuffle(&mut items);
        items
    }

    /// The item as the provider answers for it, asked by the id it had when it was sent.
    fn answer(&self, sent: &my_drive_state::ItemId) -> Answer {
        self.nodes
            .iter()
            .find(|(id, node)| node.alive && self.sent_id(id) == *sent)
            .map_or(Answer::NotFound, |(id, _)| Answer::Item(self.entry(id)))
    }

    /// Every item that exists, as a full enumeration sends it. One that `misses` some leaves out
    /// a few it had listed before: they were moved while it ran, or it is just wrong.
    fn enumeration(&mut self, rng: &mut Rng, misses: bool) -> Vec<DeltaItem> {
        self.changed.clear();
        self.touched.clear();
        self.untold.clear();
        let mut items: Vec<DeltaItem> = self.alive(false).iter().map(|id| self.entry(id)).collect();
        if misses {
            items.retain(|item| !self.listed.contains(item.id()) || rng.below(6) != 0);
        }
        items.push(self.root_entry());
        self.listed
            .extend(items.iter().map(|item| item.id().clone()));
        rng.shuffle(&mut items);
        items
    }
}

/// Two databases with one history: `paged` gets each sync in random pages, `whole` as one.
struct Pair {
    paged: (Store, DriveKey),
    whole: (Store, DriveKey),
    syncs: u32,
    /// Answers the drive gave in an earlier sync that have not been recorded yet, for `paged` and
    /// for `whole`: by now they may be wrong.
    late: [Vec<(Question, Answer)>; 2],
}

impl Pair {
    fn new() -> Self {
        Self {
            paged: memory_store(),
            whole: memory_store(),
            syncs: 0,
            late: [Vec::new(), Vec::new()],
        }
    }

    fn send(&mut self, items: Vec<DeltaItem>, rng: &mut Rng) {
        self.syncs += 1;
        // Graph writes an id in either case, each time as it likes.
        let items: Vec<DeltaItem> = items
            .into_iter()
            .map(|item| in_any_case(item, rng))
            .collect();
        let final_link = link(&format!("final-{}", self.syncs));
        // Paged: cut at random places; a reader checks every intermediate state.
        let (store, drive) = (&mut self.paged.0, self.paged.1);
        // Sometimes a first attempt gets only so far, and the sequence starts again: nothing it
        // applied may show in the end.
        for attempt in 0..rng.below(3) {
            let before = store.cursor(drive).unwrap();
            let applied = store
                .apply_delta_page(
                    drive,
                    &before,
                    &DeltaPage {
                        items: items[..rng.below(items.len() + 1)].to_vec(),
                        link: PageLink::Next(link(&format!("lost-{}-{attempt}", self.syncs))),
                    },
                )
                .unwrap();
            assert!(!applied.completed);
            assert_eq!(abandon(store, drive).unwrap().position(), before.position());
            assert!(!store.tree(drive).status().unwrap().settled());
            check_tree(&store.tree(drive));
        }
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

    fn wants_everything(&self) -> bool {
        let [paged, whole] = [&self.paged, &self.whole].map(|(store, drive)| {
            assert_eq!(
                store.tree(*drive).status().unwrap().settled(),
                *store.cursor(*drive).unwrap().position() != Position::Start
            );
            !store.tree(*drive).status().unwrap().settled()
        });
        assert_eq!(paged, whole);
        paged
    }

    fn resync(&mut self) {
        for (store, drive) in [&mut self.paged, &mut self.whole] {
            assert_eq!(
                *resync(store, *drive, ResyncKind::UploadDifferences)
                    .unwrap()
                    .position(),
                Position::Start
            );
        }
    }
}

fn in_any_case(mut item: DeltaItem, rng: &mut Rng) -> DeltaItem {
    let mut write = |id: &mut my_drive_state::ItemId| {
        if rng.below(4) == 0 {
            *id = common::id(&id.as_str().to_ascii_uppercase());
        }
    };
    let (id, parent) = match &mut item {
        DeltaItem::Present(item) => (&mut item.id, &mut item.parent),
        DeltaItem::Unusable(item) => (&mut item.id, &mut item.parent),
        DeltaItem::Deleted(item) => (&mut item.id, &mut item.parent),
    };
    write(id);
    if let Some(parent) = parent {
        write(parent);
    }
    item
}

/// Nothing that exists is gone, as far as the engine is told.
fn nothing_alive_is_gone(model: &Model, tree: &SettledTree<'_>) -> Result<(), Error> {
    for id in model.alive(false) {
        let fate = tree.fate(&model.sent_id(&id))?;
        assert!(!matches!(fate, Fate::Gone(_)), "{id}: {fate:?}");
    }
    Ok(())
}

/// Everything the database asks about, after a look at what it tells the engine.
fn questions(model: &Model, store: &Store, drive: DriveKey) -> Vec<Question> {
    store
        .tree(drive)
        .settled(|tree| {
            nothing_alive_is_gone(model, tree)?;
            let mut questions = Vec::new();
            for item in all_items(tree) {
                if let Fate::Ask(question) = tree.fate(&item.id)? {
                    questions.push(question);
                }
            }
            for question in tree.questions(None, usize::MAX)? {
                assert!(questions.contains(&question));
            }
            Ok(questions)
        })
        .unwrap()
}

/// Asks the drive about everything it did not list, in both databases, and lists it in full when
/// they want that. Whatever they made of its silence, nothing that exists is gone. With `slow`
/// the answers are there, but recorded only after the next sync; then `false`.
fn ask(model: &mut Model, pair: &mut Pair, rng: &mut Rng, slow: bool) -> bool {
    loop {
        let mut asked = false;
        let mut open = BTreeSet::new();
        let stores = [&mut pair.paged, &mut pair.whole];
        for ((store, drive), late) in stores.into_iter().zip(&mut pair.late) {
            if !store.tree(*drive).status().unwrap().settled() {
                continue;
            }
            // What came late is used only when it is still true.
            let given = std::mem::take(late);
            let answered = store.record_answers(*drive, &given).unwrap();
            assert_eq!(answered.refused, []);
            check_tree(&store.tree(*drive));
            if !store.tree(*drive).status().unwrap().settled() {
                asked = true;
                continue;
            }
            asked = true;
            // A folder that is gone makes questions of what was in it.
            for round in 0..=20 {
                assert!(round < 20, "the questions do not end");
                let questions = questions(model, store, *drive);
                if questions.is_empty() {
                    break;
                }
                let answers: Vec<_> = questions
                    .into_iter()
                    .map(|question| {
                        let answer = model.answer(question.id());
                        (question, answer)
                    })
                    .collect();
                if slow {
                    open.extend(answers.iter().map(|(question, _)| question.id().clone()));
                    *late = answers;
                    break;
                }
                let answered = store.record_answers(*drive, &answers).unwrap();
                assert_eq!(answered.refused, []);
                assert_eq!(answered.deleted + answered.present, answers.len());
                check_tree(&store.tree(*drive));
                if !store.tree(*drive).status().unwrap().settled() {
                    break;
                }
            }
        }
        if !pair.wants_everything() {
            assert!(asked);
            // What the database asks about is not there for it, whatever became of it.
            model.known_gone = model
                .nodes
                .iter()
                .filter(|(id, node)| {
                    let asked_about = open.contains(&model.sent_id(id));
                    asked_about || !node.alive && !model.untold.contains(*id)
                })
                .map(|(id, _)| id.clone())
                .collect();
            return open.is_empty();
        }
        let items = model.enumeration(rng, false);
        pair.send(items, rng);
    }
}

/// The database holds exactly the model's tree.
fn check_against(model: &Model, store: &Store, drive: DriveKey) {
    let tree = store.tree(drive);
    assert!(tree.status().unwrap().settled());
    let present: BTreeSet<String> = all_items(&tree)
        .into_iter()
        .filter(|item| item.state == ItemState::Present && item.kind != Some(ItemKind::Root))
        .map(|item| item.id.as_str().to_ascii_lowercase())
        .collect();
    let mut alive: BTreeSet<String> = model.alive(false).into_iter().collect();
    // Never fewer than there are, and more only where the database could not be told; those are
    // all held back below, so nothing is ever synced with them.
    assert!(model.untold.iter().all(|id| model.held_back(id)));
    alive.extend(model.untold.iter().cloned());
    let sent = |ids: &BTreeSet<String>| -> BTreeSet<String> {
        ids.iter()
            .map(|id| model.sent_id(id).as_str().to_owned())
            .collect()
    };
    assert_eq!(present, sent(&alive));
    // Unusable items and what is below them exist, have no path, and are all accounted for.
    let held: BTreeSet<String> = alive
        .iter()
        .filter(|id| model.held_back(id))
        .cloned()
        .collect();
    let unreachable: BTreeSet<String> = common::without_path(&tree)
        .iter()
        .map(|id| id.as_str().to_ascii_lowercase())
        .collect();
    assert_eq!(unreachable, sent(&held));
    let outline = tree.outline().unwrap();
    let reported: BTreeSet<_> = outline
        .held_back()
        .iter()
        .map(|held| {
            (
                held.id.as_str().to_ascii_lowercase(),
                format!("{:?}", held.reason),
            )
        })
        .collect();
    let broken: BTreeSet<_> = alive
        .iter()
        .filter_map(|id| {
            let reason = model.nodes[id].broken?;
            Some((
                model.sent_id(id).as_str().to_owned(),
                format!("{:?}", HeldReason::Unusable(reason)),
            ))
        })
        .collect();
    assert_eq!(reported, broken);
    alive.retain(|id| !held.contains(id));
    for id in &alive {
        let node = &model.nodes[id];
        let item = tree.item(&model.sent_id(id)).unwrap().unwrap();
        assert_eq!(item.name.as_deref(), Some(node.name.as_str()));
        assert_eq!(item.parent, Some(model.sent_id(&node.parent)));
        assert_eq!(
            item.kind,
            Some(if node.folder {
                ItemKind::Folder
            } else {
                ItemKind::File
            })
        );
        assert_eq!(item.size, Some(node.size));
        assert_eq!(
            tree.path_of(&model.sent_id(id)).unwrap(),
            Some(model.path(id))
        );
    }
    let summary = outline.summary();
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
        let all_answered = match *op {
            Op::Sync {
                seed,
                omit_children,
            } => {
                let mut rng = Rng(seed);
                let items = if enumerated {
                    model.delta(&mut rng, omit_children)
                } else {
                    model.enumeration(&mut rng, false)
                };
                pair.send(items, &mut rng);
                enumerated = true;
                // A folder came back, and the database does not know with what: it asks for
                // everything, as it did for both.
                if pair.wants_everything() {
                    let items = model.enumeration(&mut rng, true);
                    pair.send(items, &mut rng);
                }
                let slow = rng.below(3) == 0;
                ask(&mut model, &mut pair, &mut rng, slow)
            }
            Op::Resync { seed, new_ids } if enumerated => {
                let mut rng = Rng(seed);
                model.ids += u32::from(new_ids);
                pair.resync();
                let items = model.enumeration(&mut rng, true);
                pair.send(items, &mut rng);
                let slow = rng.below(3) == 0;
                ask(&mut model, &mut pair, &mut rng, slow)
            }
            _ => continue,
        };
        if all_answered {
            check_against(&model, &pair.paged.0, pair.paged.1);
        }
        assert_eq!(
            all_items(&pair.paged.0.tree(pair.paged.1)),
            all_items(&pair.whole.0.tree(pair.whole.1)),
            "page by page and all at once differ"
        );
        assert_eq!(
            pair.paged.0.cursor(pair.paged.1).unwrap().position(),
            pair.whole.0.cursor(pair.whole.1).unwrap().position()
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
        if round % 5 == 2 {
            ops.push(Op::Break {
                target: round * 19,
                reason: UnusableReason::Name,
            });
        }
        if round % 4 == 1 {
            ops.push(Op::Delete { target: round * 17 });
        }
        if round % 6 == 3 {
            ops.push(Op::Restore {
                target: round,
                alone: round % 12 == 3,
            });
        }
        ops.push(Op::Sync {
            seed: u64::try_from(round).unwrap() + 1,
            omit_children: round % 2 == 0,
        });
        if round % 10 == 9 {
            ops.push(Op::Resync {
                seed: u64::try_from(round).unwrap(),
                new_ids: round == 19,
            });
        }
    }
    run(&ops);
}

#[test]
fn ids_are_shared_with_the_helpers() {
    assert_eq!(id("root").as_str(), "root");
}
