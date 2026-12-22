//! What a drive's whole tree holds, worked out in one pass ([`Outline`]): every folder's totals,
//! the summary, and what is held back.
//!
//! The totals of one folder need everything below it, so asking folder by folder would read the
//! same items again and again. Instead the index of what each folder holds is read twice from
//! end to end (what is directly in each folder, then the folders themselves) and added up in
//! memory, where only folders and what cannot be reached are kept: a drive of half a million files
//! costs what its folders cost. That is still far more than one level of the tree
//! ([`Tree::folder`]), so a caller keeps the result and asks again only when
//! [`TreeStatus::revision`](crate::TreeStatus::revision) has moved.

use std::collections::{HashMap, HashSet};

use rusqlite::OptionalExtension as _;

use crate::{
    error::Error,
    ids::ItemId,
    model::{ItemKind, ItemState, UnusableReason},
    tree::{MAX_DEPTH, Tree, conversion, count},
};

/// What each folder holds directly, by kind. Read from the index alone, in its order.
pub(crate) const DIRECT: &str = "\
    SELECT parent_id, kind, count(*), CAST(total(size) AS INTEGER) \
      FROM remote_item INDEXED BY remote_item_children \
     WHERE drive_key = ?1 AND state = 'present' GROUP BY parent_id, kind";

/// The items that can hold others or are held back, whether anything is in them or not.
pub(crate) const HOLDERS: &str = "\
    SELECT item_id, parent_id, kind FROM remote_item INDEXED BY remote_item_children \
     WHERE drive_key = ?1 AND state = 'present' \
       AND (kind IN ('root', 'folder') OR kind GLOB 'unusable_*')";

/// What a folder holds, everything below it counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Contents {
    /// Files.
    pub files: u64,
    /// Folders below it (not itself).
    pub folders: u64,
    /// The files' sizes, in bytes.
    pub bytes: u64,
}

/// The whole reachable tree, and what of it is kept on this computer (everything not under an
/// excluded folder).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TreeSummary {
    /// Folders below the root.
    pub folders: u64,
    /// Of those, the ones not excluded or under an excluded folder.
    pub kept_folders: u64,
    /// Files.
    pub files: u64,
    /// Of those, the ones kept.
    pub kept_files: u64,
    /// The files' sizes, in bytes.
    pub bytes: u64,
    /// Of those, the kept files' sizes.
    pub kept_bytes: u64,
}

/// Why present items have no path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum HeldReason {
    /// The item itself cannot be used; it is held back with everything below it.
    Unusable(UnusableReason),
    /// The folder is gone, but the provider lists items in it.
    FolderGone,
    /// The provider lists items in a folder it never listed.
    FolderUnknown,
    /// The folder is, by the parents the provider gave, somewhere inside itself.
    Loop,
    /// The folder is so deep that nothing in it can have a path on this computer.
    TooDeep,
}

/// Present items without a path, by the one item that is the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBack {
    /// The item that is the reason: the unusable item, or the folder the reason speaks of.
    pub id: ItemId,
    /// What is wrong.
    pub reason: HeldReason,
    /// How many present items are below it, all held back (an unusable item among them is
    /// reported for itself too, and what is below that counts for both).
    pub below: u64,
}

/// What a drive's tree holds, at one revision of it. See the module's documentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outline {
    revision: u64,
    summary: TreeSummary,
    folders: HashMap<ItemId, Contents>,
    held_back: Vec<HeldBack>,
}

impl Outline {
    /// The [`TreeStatus::revision`](crate::TreeStatus::revision) it was worked out from: out of
    /// date when the drive's differs.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The whole tree's size, and what of it is kept on this computer.
    #[must_use]
    pub fn summary(&self) -> TreeSummary {
        self.summary
    }

    /// Everything below the folder `id` (or the root); `None` when it is not a folder that can
    /// be reached through folders.
    #[must_use]
    pub fn contents(&self, id: &ItemId) -> Option<Contents> {
        self.folders.get(id).copied()
    }

    /// The present items without a path, by what is wrong, ordered by id: what the user is told
    /// about ([`Tree::describe`] gives names and paths, for as many as are shown). An item held
    /// back is neither deleted nor changed: its local copy stays as it is.
    #[must_use]
    pub fn held_back(&self) -> &[HeldBack] {
        &self.held_back
    }
}

/// How an item is joined to the root.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
enum Reach {
    /// It is not: it has no path.
    #[default]
    None,
    /// Through items that can be used, not all of them folders: it has a path, and is not counted.
    Path,
    /// Through folders only: it is counted.
    Folders,
}

/// An item that has others below it, or could.
#[derive(Default)]
struct Node {
    parent: Option<ItemId>,
    /// None when the item is gone, or was never listed.
    kind: Option<ItemKind>,
    known: bool,
    files: u64,
    bytes: u64,
    /// Every present item directly in it.
    direct: u64,
    /// Every present item below it.
    below: u64,
    contents: Contents,
    depth: usize,
    reach: Reach,
    excluded: bool,
}

impl Node {
    fn holds_folders(&self) -> bool {
        matches!(self.kind, Some(ItemKind::Root | ItemKind::Folder))
    }

    /// Whether the walk down starts at it: nothing present is above it.
    fn is_top(&self) -> bool {
        self.kind.is_none() || self.parent.is_none()
    }
}

struct Forest {
    ids: Vec<ItemId>,
    nodes: Vec<Node>,
    index: HashMap<ItemId, usize>,
}

impl Forest {
    fn node(&mut self, id: ItemId) -> &mut Node {
        let next = self.nodes.len();
        let at = *self.index.entry(id.clone()).or_insert(next);
        if at == next {
            self.ids.push(id);
            self.nodes.push(Node::default());
        }
        &mut self.nodes[at]
    }

    /// The nodes in an order where each comes after the one above it, and every node of a loop
    /// with the one its loop was cut open at (the first by id), which comes before the others.
    fn order(&self) -> (Vec<usize>, HashMap<usize, usize>) {
        let mut children: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for (at, node) in self.nodes.iter().enumerate() {
            if !node.is_top()
                && let Some(parent) = self.above(at)
            {
                children[parent].push(at);
            }
        }
        let mut placed = vec![false; self.nodes.len()];
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut walk = |from: usize| {
            let mut next = order.len();
            placed[from] = true;
            order.push(from);
            while let Some(&at) = order.get(next) {
                next += 1;
                for &child in &children[at] {
                    if !placed[child] {
                        placed[child] = true;
                        order.push(child);
                    }
                }
            }
        };
        for (at, node) in self.nodes.iter().enumerate() {
            if node.is_top() {
                walk(at);
            }
        }
        // What is left is in a loop or below one.
        let mut loops = HashMap::new();
        let mut on_the_way = vec![usize::MAX; self.nodes.len()];
        let left: HashSet<usize> = {
            let placed: HashSet<usize> = order.iter().copied().collect();
            (0..self.nodes.len())
                .filter(|at| !placed.contains(at))
                .collect()
        };
        for &start in &left {
            let mut at = start;
            while on_the_way[at] == usize::MAX {
                on_the_way[at] = start;
                match self.above(at) {
                    Some(parent) => at = parent,
                    None => break,
                }
            }
            if on_the_way[at] != start {
                continue;
            }
            // `at` is in a loop that was not met before.
            let mut members = vec![at];
            let mut current = at;
            while let Some(parent) = self.above(current) {
                if parent == at {
                    break;
                }
                members.push(parent);
                current = parent;
            }
            if let Some(&first) = members.iter().min_by_key(|member| &self.ids[**member]) {
                loops.extend(members.into_iter().map(|member| (member, first)));
            }
        }
        let is_cut = |at: &usize| loops.get(at) == Some(at);
        for &at in loops.keys().filter(|at| is_cut(at)) {
            let mut next = order.len();
            order.push(at);
            while let Some(&at) = order.get(next) {
                next += 1;
                order.extend(children[at].iter().filter(|child| !is_cut(child)));
            }
        }
        (order, loops)
    }

    fn above(&self, at: usize) -> Option<usize> {
        let parent = self.nodes[at].parent.as_ref()?;
        self.index.get(parent).copied()
    }
}

impl Tree<'_> {
    /// Works out what the whole tree holds. Its cost grows with the drive (ARCHITECTURE §6 has
    /// measurements), so it is not for answering a call directly: keep it while its revision is
    /// the drive's.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn outline(&self) -> Result<Outline, Error> {
        self.consistent(|tree| {
            let revision = tree.status()?.revision;
            let excluded: HashSet<ItemId> = tree.exclusions()?.into_iter().collect();
            let forest = tree.forest().map_err(|error| tree.fail(error))?;
            Ok(add_up(revision, forest, &excluded))
        })
    }

    fn forest(&self) -> rusqlite::Result<Forest> {
        let kind_of = |text: String| {
            ItemKind::from_sql(&text).ok_or_else(|| conversion(1, "an unknown kind"))
        };
        let mut forest = Forest {
            ids: Vec::new(),
            nodes: Vec::new(),
            index: HashMap::new(),
        };
        let mut statement = self.conn.prepare_cached(HOLDERS)?;
        let mut rows = statement.query([self.drive.0])?;
        while let Some(row) = rows.next()? {
            let parent = row.get(1)?;
            let kind = kind_of(row.get(2)?)?;
            let node = forest.node(row.get(0)?);
            node.parent = parent;
            node.kind = Some(kind);
            node.known = true;
        }
        let mut statement = self.conn.prepare_cached(DIRECT)?;
        let mut rows = statement.query([self.drive.0])?;
        while let Some(row) = rows.next()? {
            // The root's, and an unusable item's without a parent.
            let Some(parent) = row.get::<_, Option<ItemId>>(0)? else {
                continue;
            };
            let kind = kind_of(row.get(1)?)?;
            let number = count(row.get(2)?);
            let bytes = count(row.get(3)?);
            let node = forest.node(parent);
            node.direct += number;
            if kind == ItemKind::File {
                node.files = number;
                node.bytes = bytes;
            }
        }
        // What has items in it but is no folder, or not present. Few, so one by one; what is
        // above them can be another of them.
        let mut next = 0;
        while next < forest.nodes.len() {
            if !forest.nodes[next].known {
                let row: Option<(Option<ItemId>, Option<String>, String)> = self
                    .conn
                    .prepare_cached(
                        "SELECT parent_id, kind, state FROM remote_item \
                         WHERE drive_key = ?1 AND item_id = ?2",
                    )?
                    .query_row((self.drive.0, &forest.ids[next]), |row| {
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                    })
                    .optional()?;
                let node = &mut forest.nodes[next];
                if let Some((parent, kind, state)) = row {
                    node.known = true;
                    if ItemState::from_sql(&state) == Some(ItemState::Present) {
                        node.parent = parent;
                        node.kind = kind.map(kind_of).transpose()?;
                    }
                }
            }
            next += 1;
        }
        Ok(forest)
    }
}

fn add_up(revision: u64, mut forest: Forest, excluded: &HashSet<ItemId>) -> Outline {
    let (order, loops) = forest.order();
    let is_cut = |at: usize| loops.get(&at) == Some(&at);
    let mut summary = TreeSummary::default();
    for &at in &order {
        let above = if forest.nodes[at].is_top() || is_cut(at) {
            None
        } else {
            forest.above(at).map(|parent| {
                let parent = &forest.nodes[parent];
                (
                    parent.depth,
                    if parent.holds_folders() {
                        parent.reach
                    } else {
                        parent.reach.min(Reach::Path)
                    },
                    parent.excluded,
                )
            })
        };
        let is_excluded = excluded.contains(&forest.ids[at]);
        let node = &mut forest.nodes[at];
        let usable = node.kind.is_some() && !matches!(node.kind, Some(ItemKind::Unusable(_)));
        if let Some((depth, reach, excluded)) = above {
            node.depth = depth + 1;
            if usable && node.depth <= MAX_DEPTH {
                node.reach = reach;
            }
            node.excluded = excluded || is_excluded;
        } else if node.kind == Some(ItemKind::Root) {
            // The root cannot be excluded.
            node.reach = Reach::Folders;
        }
        if node.reach != Reach::Folders || !node.holds_folders() {
            continue;
        }
        let kept = u64::from(!node.excluded);
        if node.kind == Some(ItemKind::Folder) {
            summary.folders += 1;
            summary.kept_folders += kept;
        }
        if node.depth < MAX_DEPTH {
            node.contents.files = node.files;
            node.contents.bytes = node.bytes;
            summary.files += node.files;
            summary.kept_files += kept * node.files;
            summary.bytes = summary.bytes.saturating_add(node.bytes);
            summary.kept_bytes = summary.kept_bytes.saturating_add(kept * node.bytes);
        }
    }
    let mut folders = HashMap::new();
    for &at in order.iter().rev() {
        let node = &mut forest.nodes[at];
        node.below += node.direct;
        let (below, contents) = (node.below, node.contents);
        let counted = node.reach == Reach::Folders && node.holds_folders();
        if counted {
            folders.insert(forest.ids[at].clone(), contents);
        }
        if forest.nodes[at].is_top() || is_cut(at) {
            continue;
        }
        if let Some(parent) = forest.above(at) {
            let parent = &mut forest.nodes[parent];
            parent.below += below;
            if counted {
                parent.contents.files += contents.files;
                parent.contents.folders += contents.folders + 1;
                parent.contents.bytes = parent.contents.bytes.saturating_add(contents.bytes);
            }
        }
    }
    Outline {
        revision,
        summary,
        folders,
        held_back: held_back(&forest, &order, &loops),
    }
}

/// What is held back, by id, once everything below each node is counted.
fn held_back(forest: &Forest, order: &[usize], loops: &HashMap<usize, usize>) -> Vec<HeldBack> {
    let mut held_back: Vec<HeldBack> = order
        .iter()
        .filter_map(|&at| {
            let node = &forest.nodes[at];
            let reason = match node.kind {
                Some(ItemKind::Unusable(reason)) => HeldReason::Unusable(reason),
                None if node.known => HeldReason::FolderGone,
                None => HeldReason::FolderUnknown,
                Some(_) if loops.get(&at) == Some(&at) => HeldReason::Loop,
                Some(_)
                    if node.reach != Reach::None && node.depth == MAX_DEPTH && node.direct > 0 =>
                {
                    HeldReason::TooDeep
                }
                Some(_) => return None,
            };
            Some(HeldBack {
                id: forest.ids[at].clone(),
                reason,
                // Below an item of a loop is the whole loop and what hangs from it, but itself. The
                // one it was cut open at has counted all that.
                below: loops
                    .get(&at)
                    .map_or(node.below, |&first| forest.nodes[first].below - 1),
            })
        })
        .collect();
    held_back.sort_by(|a, b| a.id.cmp(&b.id));
    held_back
}
