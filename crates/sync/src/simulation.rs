//! A simulation of both sides with a reference executor, for the property tests and the fuzz
//! target: a small disk, a small drive with a change feed that leaves things out, users who change
//! both at any moment, scans that cannot read everything, steps that fail, and crashes at every
//! point of a step.
//!
//! [`run`] reads its whole course from bytes, and checks after everything the engine does that no
//! content is lost, and at the end that both sides agree and nothing is left to do.

#![allow(
    clippy::expect_used,
    reason = "fuzzing and tests only: a failure is a finding"
)]
//!
//! Contents are numbers. One is *let go* once a user edits, overwrites or deletes a copy of it;
//! every other one must be on the disk or in the drive at any moment, not merely in a trash.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use crate::{
    Action, Base, BaseItem, Binding, Check, Choice, Decision, Existence, Hash, Identity, Interim,
    Kind, Lately, Limits, LocalFacts, LocalHash, LocalItem, LocalKind, LocalPath, LocalRef,
    LocalTree, Mode, NameRules, Options, Plan, Question, RemoteFolder, RemoteId, RemoteItem,
    RemoteKind, RemoteRef, RemoteTree, Resync, Side, Step, StopReason, Timestamp, Why, plan,
};

/// A fault put into the engine on purpose, to show that the simulation notices it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bug {
    /// None: the engine as it is.
    None,
    /// Steps do not look again right before they act.
    NoChecks,
    /// What an enumeration left out counts as deleted, and the drive is not asked for it.
    TrustOmissions,
    /// A folder that could not be listed counts as listed.
    TrustPartialScans,
    /// A folder is removed without looking at what is in it.
    FoldersUnseen,
    /// A conflict is taken for a newer remote version.
    OverwriteConflicts,
    /// A missing remote hash counts as the local file's.
    MissingHashIsEqual,
    /// What a step records before it acts is only recorded after it.
    ForgetsLate,
    /// What the engine itself deletes is not marked before.
    DeletesUnmarked,
    /// The safety limits are far too high.
    NoStops,
    /// The safety limits see one plan only.
    DeletionsForgotten,
}

/// What a run did, to see that the runs reach everything.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(missing_docs)] // The names say it.
pub struct Seen {
    pub plans: usize,
    pub steps: usize,
    pub refused: usize,
    pub crashes: usize,
    pub stops: usize,
    pub asked: usize,
    pub conflicts: usize,
    pub trashed: usize,
    pub recycled: usize,
    pub interim: usize,
}

/// The bytes a run is read from; zeros after their end.
struct Script<'b> {
    bytes: &'b [u8],
}

impl Script<'_> {
    fn next(&mut self) -> usize {
        match self.bytes.split_first() {
            Some((first, rest)) => {
                self.bytes = rest;
                usize::from(*first)
            }
            None => 0,
        }
    }

    fn below(&mut self, count: usize) -> usize {
        self.next() % count.max(1)
    }

    /// True for about one byte in `count`, never once the script has ended.
    fn one_in(&mut self, count: usize) -> bool {
        self.next() % count == count - 1
    }
}

/// Rules for names as simple as the names here.
#[derive(Debug, Clone, Copy)]
pub struct Names;

impl NameRules for Names {
    fn fits_there(&self, name: &[u8], _folder: bool, at_top: bool) -> bool {
        std::str::from_utf8(name)
            .is_ok_and(|name| !name.contains(':') && name != "con" && !(at_top && name == "s~"))
    }

    fn fits_here(&self, name: &str, at_top: bool) -> bool {
        name != "nul" && !(at_top && name == "E.txt")
    }

    fn clash_key(&self, name: &str) -> String {
        name.to_uppercase()
    }
}

fn fold(name: &str) -> String {
    Names.clash_key(name)
}

type Content = u32;

/// Small, so that different contents often have one size.
fn size(content: Content) -> u64 {
    u64::from(content % 2) + 1
}

fn hash(content: Content) -> Hash {
    Hash::new(&format!("h{content}"))
}

#[derive(Debug, Clone)]
struct Entry {
    /// The same for the hard links of one file.
    inode: usize,
    parent: usize,
    name: String,
    /// `None` for a folder.
    content: Option<Content>,
    link: bool,
    mtime: i64,
    birth: i64,
}

/// The sync folder. Entry 0 is the folder itself.
#[derive(Debug, Clone, Default)]
struct Disk {
    entries: BTreeMap<usize, Entry>,
    /// The file system gives no birth times, and uses the lowest free inode again.
    old: bool,
}

#[derive(Debug, Clone)]
struct Item {
    parent: String,
    name: String,
    kind: RemoteKind,
    content: Content,
    etag: u64,
    ctag: u64,
    changed: u64,
    hashed: bool,
    /// Described with another size and hash than it is served with.
    altered: bool,
}

/// The drive.
#[derive(Debug, Clone, Default)]
struct Drive {
    root: String,
    items: BTreeMap<String, Item>,
    /// Deleted items a delta names: the id, its last item, and when.
    deleted: BTreeMap<String, (Item, u64)>,
    clock: u64,
}

/// What the engine keeps.
struct Engine {
    base: BTreeMap<RemoteId, BaseItem>,
    binding: Binding,
    seen: BTreeMap<String, RemoteItem>,
    cursor: Option<u64>,
    resync: Option<Resync>,
    hashes: BTreeMap<usize, (LocalFacts, Content)>,
    decisions: Vec<Decision>,
    /// What it deleted lately: in which cycle, where, how many files.
    lately: Vec<(usize, Side, usize)>,
    excluded: BTreeSet<String>,
    skip: bool,
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent switches of a course"
)]
struct World<'b> {
    script: Script<'b>,
    bug: Bug,
    disk: Disk,
    drive: Drive,
    engine: Engine,
    contents: Content,
    let_go: BTreeSet<Content>,
    mode: Mode,
    odd: bool,
    /// Personal drives name only the folder that was deleted.
    personal: bool,
    /// Tags are missing, as on some drives.
    bare: bool,
    /// The drive describes some files otherwise than it serves them, and changes some of those it
    /// is sent.
    meddling: bool,
    /// Folders below others that are below others are too deep to be read.
    shallow: bool,
    quiet: bool,
    /// Quiet, and the whole drive was listed since.
    settled: bool,
    /// The excluded folders the last plan was made with.
    planned: BTreeSet<String>,
    /// And what it knew of the drive.
    planned_with: BTreeMap<String, RemoteItem>,
    planned_disk: Disk,
    cycles: usize,
    /// Which of the steps that may run now runs next.
    order: u64,
    /// What was deleted without asking, counted without the engine.
    deleted: Vec<(usize, Side, BTreeSet<RemoteId>)>,
    done: Seen,
    fault: Option<&'static str>,
    /// The remote items the last empty plan reported.
    reported: BTreeSet<String>,
    /// The entries here it reported.
    reported_here: BTreeSet<usize>,
    log: String,
}

/// For how many cycles a deletion counts towards the limits.
const WINDOW: usize = 5;

const NAMES: &[&str] = &["a", "b", "c", "d.txt", "e.txt"];
const ODD: &[&str] = &["A", "x:y", "con", "B", "s~", "E.txt", "nul"];

impl Disk {
    fn child(&self, parent: usize, name: &str) -> Option<usize> {
        self.entries
            .iter()
            .find(|(id, entry)| **id != 0 && entry.parent == parent && entry.name == name)
            .map(|(id, _)| *id)
    }

    fn children(&self, parent: usize) -> Vec<usize> {
        self.entries
            .iter()
            .filter(|(id, entry)| **id != 0 && entry.parent == parent)
            .map(|(id, _)| *id)
            .collect()
    }

    fn below(&self, parent: usize) -> Vec<usize> {
        let mut found = Vec::new();
        let mut open = vec![parent];
        while let Some(folder) = open.pop() {
            let children = self.children(folder);
            found.extend(&children);
            open.extend(children);
        }
        found
    }

    fn is_folder(&self, id: usize) -> bool {
        let entry = &self.entries[&id];
        entry.content.is_none() && !entry.link
    }

    fn folders(&self) -> Vec<usize> {
        self.entries
            .keys()
            .copied()
            .filter(|id| self.is_folder(*id))
            .collect()
    }

    fn inside(&self, mut id: usize, folder: usize) -> bool {
        loop {
            if id == folder {
                return true;
            }
            if id == 0 {
                return false;
            }
            id = self.entries[&id].parent;
        }
    }

    fn add(&mut self, parent: usize, name: &str, content: Option<Content>, now: i64) -> usize {
        let id = if self.old {
            let used = |id: &usize| {
                self.entries.contains_key(id)
                    || self.entries.values().any(|entry| entry.inode == *id)
            };
            let most = 2 * self.entries.len() + 1;
            (1..=most).find(|id| !used(id)).unwrap_or(most)
        } else {
            1 + usize::try_from(now).unwrap_or(0)
        };
        self.entries.insert(
            id,
            Entry {
                inode: id,
                parent,
                name: name.to_owned(),
                content,
                link: false,
                mtime: now,
                birth: now,
            },
        );
        id
    }

    /// Writes to a file, or only touches it, through any of its names.
    fn write(&mut self, id: usize, content: Option<Content>, now: i64) {
        let inode = self.entries[&id].inode;
        for entry in self
            .entries
            .values_mut()
            .filter(|entry| entry.inode == inode)
        {
            entry.content = content.or(entry.content);
            entry.mtime = now;
        }
    }

    fn depth(&self, id: usize) -> usize {
        self.path(id).matches('/').count()
    }

    fn remove(&mut self, id: usize) -> Vec<Content> {
        let mut gone = self.below(id);
        gone.push(id);
        gone.iter()
            .filter_map(|id| self.entries.remove(id))
            .filter_map(|entry| entry.content)
            .collect()
    }

    fn facts(&self, id: usize) -> LocalFacts {
        let entry = &self.entries[&id];
        LocalFacts {
            identity: Identity {
                fs_id: 7,
                inode: entry.inode as u64,
                birth: (!self.old).then_some(Timestamp {
                    sec: entry.birth,
                    nsec: 0,
                }),
            },
            size: entry.content.map_or(0, size),
            mtime: Timestamp {
                sec: entry.mtime,
                nsec: 0,
            },
        }
    }

    fn find(&self, path: &std::path::Path) -> Option<usize> {
        path.iter().try_fold(0, |folder, name| {
            self.child(folder, name.to_str().unwrap_or_default())
        })
    }

    fn tree(&self) -> BTreeMap<String, Option<Content>> {
        self.entries
            .keys()
            .filter(|id| **id != 0)
            .map(|id| (self.path(*id), self.entries[id].content))
            .collect()
    }

    fn path(&self, mut id: usize) -> String {
        let mut names = Vec::new();
        while id != 0 {
            names.push(self.entries[&id].name.as_str());
            id = self.entries[&id].parent;
        }
        names.reverse();
        names.join("/")
    }
}

impl Drive {
    fn children(&self, parent: &str) -> Vec<String> {
        self.items
            .iter()
            .filter(|(_, item)| item.parent == parent)
            .map(|(id, _)| id.clone())
            .collect()
    }

    fn below(&self, parent: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut open = vec![parent.to_owned()];
        while let Some(folder) = open.pop() {
            let children = self.children(&folder);
            found.extend(children.iter().cloned());
            open.extend(children);
        }
        found
    }

    fn taken(&self, parent: &str, name: &str, but: Option<&str>) -> bool {
        self.items.iter().any(|(id, item)| {
            item.parent == parent && fold(&item.name) == fold(name) && Some(id.as_str()) != but
        })
    }

    fn folders(&self) -> Vec<String> {
        std::iter::once(self.root.clone())
            .chain(
                self.items
                    .iter()
                    .filter(|(_, item)| item.kind == RemoteKind::Folder)
                    .map(|(id, _)| id.clone()),
            )
            .collect()
    }

    fn is_folder(&self, id: &str) -> bool {
        id == self.root
            || self
                .items
                .get(id)
                .is_some_and(|item| item.kind == RemoteKind::Folder)
    }

    fn inside(&self, id: &str, folder: &str) -> bool {
        let mut id = id.to_owned();
        while id != folder {
            match self.items.get(&id) {
                Some(item) => id.clone_from(&item.parent),
                None => return false,
            }
        }
        true
    }

    fn tick(&mut self) -> u64 {
        self.clock += 1;
        self.clock
    }

    fn add(&mut self, parent: &str, name: &str, content: Option<Content>, hashed: bool) -> String {
        let now = self.tick();
        let id = format!("i{now}");
        self.items.insert(
            id.clone(),
            Item {
                parent: parent.to_owned(),
                name: name.to_owned(),
                kind: if content.is_some() {
                    RemoteKind::File
                } else {
                    RemoteKind::Folder
                },
                content: content.unwrap_or(0),
                etag: now,
                ctag: now,
                changed: now,
                hashed,
                altered: false,
            },
        );
        id
    }

    fn change(&mut self, id: &str, content: bool, with: impl FnOnce(&mut Item)) {
        let now = self.tick();
        if let Some(item) = self.items.get_mut(id) {
            with(item);
            item.etag = now;
            item.changed = now;
            if content {
                item.ctag = now;
            }
        }
    }

    /// Moves an item to the recycle bin; returns the contents that went.
    fn remove(&mut self, id: &str, personal: bool) -> Vec<Content> {
        let now = self.tick();
        let mut gone = Vec::new();
        for (place, id) in std::iter::once(id.to_owned())
            .chain(self.below(id))
            .enumerate()
        {
            if let Some(item) = self.items.remove(&id) {
                if item.kind == RemoteKind::File {
                    gone.push(item.content);
                }
                if place == 0 || !personal {
                    self.deleted.insert(id, (item, now));
                }
            }
        }
        gone
    }

    fn tree(&self) -> BTreeMap<String, Option<Content>> {
        self.items
            .keys()
            .map(|id| {
                let item = &self.items[id];
                (
                    self.path(id),
                    (item.kind == RemoteKind::File).then_some(item.content),
                )
            })
            .collect()
    }

    fn path(&self, id: &str) -> String {
        let mut names = Vec::new();
        let mut id = id;
        while let Some(item) = self.items.get(id) {
            names.push(item.name.as_str());
            id = &item.parent;
        }
        names.reverse();
        names.join("/")
    }
}

/// How a step ended.
enum End {
    Done,
    /// A check did not hold, or the call failed.
    Refused,
    Crashed,
}

impl World<'_> {
    fn note(&mut self, line: &str) {
        let _ = writeln!(self.log, "{line}");
    }

    fn new_content(&mut self) -> Content {
        self.contents += 1;
        self.contents
    }

    fn user_name(&mut self, local: bool) -> String {
        if self.odd && self.script.one_in(4) {
            let name = ODD[self.script.below(ODD.len())];
            if local || Names.fits_there(name.as_bytes(), false, false) {
                return name.to_owned();
            }
        }
        NAMES[self.script.below(NAMES.len())].to_owned()
    }

    /// One change by the user here.
    #[allow(clippy::too_many_lines, reason = "one arm for each change")]
    fn use_disk(&mut self) {
        let now = i64::try_from(self.drive.tick()).unwrap_or(0);
        let folders = self.disk.folders();
        let folder = folders[self.script.below(folders.len())];
        let ids: Vec<usize> = self
            .disk
            .entries
            .keys()
            .copied()
            .filter(|id| *id != 0)
            .collect();
        let action = self.script.below(11);
        let picked = (!ids.is_empty()).then(|| ids[self.script.below(ids.len())]);
        let name = self.user_name(true);
        let free = self.disk.child(folder, &name).is_none();
        let line = match (action, picked) {
            (0 | 1, _) | (_, None) if free => {
                let content = self.new_content();
                self.disk.add(folder, &name, Some(content), now);
                format!("disk: new {name} = {content} in {folder}")
            }
            (2, _) if free => {
                self.disk.add(folder, &name, None, now);
                format!("disk: new folder {name} in {folder}")
            }
            (3 | 4, Some(id)) if self.disk.entries[&id].content.is_some() => {
                let content = self.new_content();
                let old = self.disk.entries[&id].clone();
                self.let_go.extend(old.content);
                let path = self.disk.path(id);
                if action == 3 {
                    self.disk.write(id, Some(content), now);
                } else {
                    // An editor's save by renaming.
                    self.disk.entries.remove(&id);
                    self.disk.add(old.parent, &old.name, Some(content), now);
                }
                format!("disk: edit {path} = {content}")
            }
            (5, Some(id)) => {
                let path = self.disk.path(id);
                let gone = self.disk.remove(id);
                self.let_go.extend(&gone);
                format!("disk: delete {path} with {gone:?}")
            }
            (6 | 7, Some(id)) if !self.disk.inside(folder, id) => {
                let path = self.disk.path(id);
                if let Some(other) = self.disk.child(folder, &name)
                    && other != id
                {
                    if self.disk.is_folder(other) || self.disk.is_folder(id) {
                        return;
                    }
                    let gone = self.disk.remove(other);
                    self.let_go.extend(gone);
                }
                if let Some(entry) = self.disk.entries.get_mut(&id) {
                    entry.parent = folder;
                    entry.name.clone_from(&name);
                }
                format!("disk: move {path} to {}", self.disk.path(id))
            }
            (8, Some(id)) => {
                let other = ids[self.script.below(ids.len())];
                if self.disk.inside(id, other) || self.disk.inside(other, id) {
                    return;
                }
                let line = format!(
                    "disk: swap {} {}",
                    self.disk.path(id),
                    self.disk.path(other)
                );
                let (a, b) = (
                    self.disk.entries[&id].clone(),
                    self.disk.entries[&other].clone(),
                );
                for (id, place) in [(id, b), (other, a)] {
                    if let Some(entry) = self.disk.entries.get_mut(&id) {
                        (entry.parent, entry.name) = (place.parent, place.name);
                    }
                }
                line
            }
            (9, Some(id)) => {
                if self.odd && self.disk.entries[&id].content.is_some() && self.script.one_in(4) {
                    // Moved elsewhere, with a link in its place.
                    let gone = self.disk.entries[&id].content;
                    self.let_go.extend(gone);
                    let old = self.disk.entries.remove(&id);
                    if let Some(old) = old {
                        let made = self.disk.add(old.parent, &old.name, None, now);
                        if let Some(entry) = self.disk.entries.get_mut(&made) {
                            entry.link = true;
                        }
                    }
                    return self.note("disk: a link in place of a file");
                }
                self.disk.write(id, None, now);
                format!("disk: touch {}", self.disk.path(id))
            }
            (10, Some(id)) if free && self.disk.entries[&id].content.is_some() => {
                let mut entry = self.disk.entries[&id].clone();
                let line = format!("disk: link {} as {name} in {folder}", self.disk.path(id));
                (entry.parent, entry.name) = (folder, name);
                let new = self.disk.add(folder, &entry.name, None, now);
                self.disk.entries.insert(new, entry);
                line
            }
            _ => return,
        };
        self.note(&line);
    }

    /// One change by somebody at the drive.
    fn use_drive(&mut self) {
        let folders = self.drive.folders();
        let folder = folders[self.script.below(folders.len())].clone();
        let ids: Vec<String> = self.drive.items.keys().cloned().collect();
        let action = self.script.below(10);
        let picked = (!ids.is_empty()).then(|| ids[self.script.below(ids.len())].clone());
        let name = self.user_name(false);
        let free = !self.drive.taken(&folder, &name, None);
        let hashed = !self.bare || self.script.one_in(2);
        let line = match (action, picked) {
            (0 | 1, _) | (_, None) if free => {
                let content = self.new_content();
                let id = self.drive.add(&folder, &name, Some(content), hashed);
                if self.meddling && self.script.one_in(2) {
                    self.drive.change(&id, true, |item| item.altered = true);
                }
                format!("drive: new {name} = {content} as {id} in {folder}")
            }
            (2, _) if free => {
                let id = self.drive.add(&folder, &name, None, true);
                if self.odd && self.script.one_in(4) {
                    self.drive
                        .change(&id, true, |item| item.kind = RemoteKind::Other);
                }
                format!("drive: new folder {name} as {id} in {folder}")
            }
            (3 | 4, Some(id)) if self.drive.items[&id].kind == RemoteKind::File => {
                let content = self.new_content();
                self.let_go.insert(self.drive.items[&id].content);
                if action == 3 {
                    self.drive.change(&id, true, |item| item.content = content);
                } else {
                    // Saved by deleting and creating.
                    let old = self.drive.items[&id].clone();
                    self.drive.remove(&id, self.personal);
                    self.drive
                        .add(&old.parent, &old.name, Some(content), hashed);
                }
                format!("drive: edit {id} = {content} ({action})")
            }
            (5, Some(id)) => {
                let gone = self.drive.remove(&id, self.personal);
                self.let_go.extend(&gone);
                format!("drive: delete {id} with {gone:?}")
            }
            (6 | 7, Some(id))
                if !self.drive.inside(&folder, &id)
                    && !self.drive.taken(&folder, &name, Some(&id)) =>
            {
                self.drive.change(&id, false, |item| {
                    item.parent.clone_from(&folder);
                    item.name.clone_from(&name);
                });
                format!("drive: move {id} to {}", self.drive.path(&id))
            }
            (8, Some(id)) => {
                let other = ids[self.script.below(ids.len())].clone();
                if self.drive.inside(&id, &other) || self.drive.inside(&other, &id) {
                    return;
                }
                let (a, b) = (
                    self.drive.items[&id].clone(),
                    self.drive.items[&other].clone(),
                );
                for (id, place) in [(&id, b), (&other, a)] {
                    self.drive.change(id, false, |item| {
                        (item.parent, item.name) = (place.parent, place.name);
                    });
                }
                format!("drive: swap {id} {other}")
            }
            (9, Some(id)) if self.odd && self.drive.is_folder(&id) => {
                if !self.engine.excluded.remove(&id) {
                    self.engine.excluded.insert(id.clone());
                }
                format!("exclude or include {id}")
            }
            _ => return,
        };
        self.note(&line);
    }

    fn users(&mut self, most: usize) {
        if self.quiet {
            return;
        }
        for _ in 0..self.script.below(most + 1) {
            if self.script.one_in(2) {
                self.use_disk();
            } else {
                self.use_drive();
            }
        }
    }

    fn describe(&self, id: &str) -> RemoteItem {
        let item = &self.drive.items[id];
        let file = item.kind == RemoteKind::File;
        RemoteItem {
            id: RemoteId::new(id),
            parent: Some(RemoteId::new(&item.parent)),
            name: item.name.clone(),
            kind: item.kind,
            size: file.then(|| size(item.content) + u64::from(item.altered)),
            hash: (file && item.hashed).then(|| {
                if item.altered {
                    Hash::new(&format!("described{}", item.content))
                } else {
                    hash(item.content)
                }
            }),
            etag: Some(item.etag.to_string().into()),
            ctag: (!self.bare).then(|| item.ctag.to_string().into()),
            existence: Existence::Present,
            excluded: false,
            skipped: false,
        }
    }

    /// Brings what the engine knows of the drive up to date: with the changes, or by listing all
    /// of it, which may leave things out and takes its time.
    fn read_drive(&mut self) {
        if !self.quiet && self.script.one_in(12) {
            self.engine.cursor = None;
            self.engine.resync = Some(if self.script.one_in(2) {
                Resync::ApplyDifferences
            } else {
                Resync::UploadDifferences
            });
            self.note("engine: resync");
        }
        let start = self.drive.clock;
        if let Some(cursor) = self.engine.cursor {
            let mut listed = BTreeSet::new();
            let changed: Vec<String> = self
                .drive
                .items
                .iter()
                .filter(|(_, item)| item.changed > cursor)
                .map(|(id, _)| id.clone())
                .collect();
            for id in changed {
                let item = self.describe(&id);
                self.engine.seen.insert(id.clone(), item);
                listed.insert(id);
            }
            for (id, (_, when)) in &self.drive.deleted {
                if *when > cursor
                    && let Some(seen) = self.engine.seen.get_mut(id)
                {
                    seen.existence = Existence::Deleted;
                    listed.insert(id.clone());
                }
            }
            // What was in a deleted folder and is not listed itself went with it, it seems.
            loop {
                let gone: Vec<String> = self
                    .engine
                    .seen
                    .iter()
                    .filter(|(id, item)| {
                        item.existence == Existence::Present
                            && !listed.contains(*id)
                            && item.parent.as_ref().is_some_and(|parent| {
                                self.engine
                                    .seen
                                    .get(parent.as_str())
                                    .is_some_and(|above| above.existence != Existence::Present)
                            })
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                if gone.is_empty() {
                    break;
                }
                for id in gone {
                    if let Some(item) = self.engine.seen.get_mut(&id) {
                        item.existence = Existence::Unlisted;
                    }
                }
            }
        } else {
            let mut listed: BTreeMap<String, RemoteItem> = BTreeMap::new();
            let ids: Vec<String> = self.drive.items.keys().cloned().collect();
            let half = ids.len() / 2;
            for (place, id) in ids.iter().enumerate() {
                if place == half {
                    self.users(2);
                }
                let left_out = !self.quiet && self.script.one_in(8);
                if self.drive.items.contains_key(id) && !left_out {
                    let item = self.describe(id);
                    listed.insert(id.clone(), item);
                }
            }
            for (id, item) in &mut self.engine.seen {
                if !listed.contains_key(id) && item.existence == Existence::Present {
                    item.existence = Existence::Unlisted;
                }
            }
            self.engine.seen.extend(listed);
        }
        self.engine.cursor = Some(start);
    }

    fn remote_tree(&mut self) -> RemoteTree {
        let mut items: Vec<RemoteItem> = self.engine.seen.values().cloned().collect();
        for item in &mut items {
            item.excluded = self.engine.excluded.contains(item.id.as_str());
            item.skipped = self.engine.skip && item.name.ends_with('~');
            if self.bug == Bug::TrustOmissions && item.existence == Existence::Unlisted {
                item.existence = Existence::Deleted;
            }
            if self.bug == Bug::MissingHashIsEqual
                && item.hash.is_none()
                && item.kind == RemoteKind::File
                && let Some(id) = self
                    .disk
                    .entries
                    .values()
                    .find(|entry| entry.name == item.name && entry.content.is_some())
            {
                item.hash = id.content.map(hash);
                item.size = id.content.map(size);
            }
        }
        // The order must not matter.
        if self.script.one_in(2) {
            items.reverse();
        }
        RemoteTree::new(&RemoteId::new(&self.drive.root), items, &Names).expect("ids are unique")
    }

    /// Scans the disk; also which entry is which file.
    fn scan(&mut self) -> Result<(LocalTree, Vec<usize>), String> {
        let mut scan = LocalTree::scan(self.disk.facts(0).identity);
        let mut files = vec![0];
        let mut next = 0;
        let mut refs = vec![LocalRef::ROOT];
        while let Some(folder) = files.get(next).copied() {
            let place = refs[next];
            next += 1;
            if !self.disk.is_folder(folder) || self.too_deep(folder) {
                continue;
            }
            let partial = !self.quiet && self.script.one_in(24);
            if partial && self.bug != Bug::TrustPartialScans {
                scan.incomplete(place);
            }
            for id in self.disk.children(folder) {
                if partial && self.script.one_in(2) {
                    continue;
                }
                let entry = self.disk.entries[&id].clone();
                let facts = self.disk.facts(id);
                let known = self
                    .engine
                    .hashes
                    .get(&id)
                    .filter(|(then, _)| *then == facts)
                    .map(|(_, content)| hash(*content));
                let added = scan
                    .add(
                        place,
                        LocalItem {
                            skipped: self.engine.skip && entry.name.ends_with('~'),
                            name: entry.name.into_bytes().into(),
                            kind: if entry.link {
                                LocalKind::Link
                            } else if self.too_deep(id) {
                                LocalKind::NotEntered
                            } else if entry.content.is_some() {
                                LocalKind::File
                            } else {
                                LocalKind::Folder
                            },
                            facts,
                            hash: if !self.quiet && self.script.one_in(32) {
                                if self.script.one_in(2) {
                                    LocalHash::Unreadable
                                } else {
                                    LocalHash::Open
                                }
                            } else {
                                known.map_or(LocalHash::Unknown, LocalHash::Known)
                            },
                        },
                    )
                    .expect("a folder that was added before");
                files.push(id);
                refs.push(added);
            }
        }
        let tree = scan.finish().map_err(|error| error.to_string())?;
        Ok((tree, files))
    }

    fn too_deep(&self, id: usize) -> bool {
        self.shallow && self.disk.is_folder(id) && self.disk.depth(id) >= 2
    }

    /// The base is a tree, whatever became of the steps. Folders may be missing from it.
    fn check_base(&self) -> Result<(), String> {
        let base = &self.engine.base;
        for item in base.values() {
            let mut above = &item.parent;
            for _ in 0..=base.len() {
                match base.get(above) {
                    Some(folder) => above = &folder.parent,
                    None => break,
                }
            }
            if base.contains_key(above) {
                return Err("the base has folders inside each other".to_owned());
            }
        }
        Ok(())
    }

    /// Whether an item goes because the user no longer syncs a folder the base has it in, or moved
    /// it here into one.
    fn is_chosen(&self, id: &RemoteId) -> bool {
        let identity = self.engine.base[id].local.identity;
        // As it was when the plan was made.
        let disk = &self.planned_disk;
        let mut here = disk
            .entries
            .keys()
            .copied()
            .find(|entry| disk.facts(*entry).identity == identity)
            .unwrap_or(0);
        while here != 0 {
            let identity = disk.facts(here).identity;
            let mut items = self.engine.base.values();
            // The excluded folder may have taken the place of another, and has its name.
            let entry = &disk.entries[&here];
            let mut excluded = self.planned.iter();
            if items.any(|item| item.local.identity == identity && self.is_below_chosen(&item.id))
                || excluded.any(|id| {
                    let known = self.planned_with.get(id);
                    known.is_some_and(|item| item.name == entry.name)
                })
            {
                return true;
            }
            here = entry.parent;
        }
        self.is_below_chosen(id)
    }

    fn is_below_chosen(&self, id: &RemoteId) -> bool {
        let mut above = id;
        loop {
            if self
                .planned
                .iter()
                .any(|id| stem(id) == stem(above.as_str()))
            {
                return true;
            }
            match self.engine.base.get(above) {
                Some(item) => above = &item.parent,
                // Its folder has left the base already, for that very reason.
                None => return *above != self.engine.binding.remote_root,
            }
        }
    }

    /// How many files a step deletes that nobody was asked about, and where.
    fn unasked(&self, step: &Step) -> Option<(Side, BTreeSet<RemoteId>)> {
        let side = match &step.action {
            Action::TrashLocal { .. } => Side::Local,
            Action::DeleteRemote { .. } => Side::Remote,
            _ => return None,
        };
        let counts = |id: &&RemoteId| {
            let decided = self.engine.decisions.iter().any(|decision| {
                decision.side == side && decision.id == **id && decision.choice == Choice::Delete
            });
            let chosen = matches!(
                &step.action,
                Action::TrashLocal {
                    why: Why::Excluded,
                    ..
                }
            ) && self.is_chosen(id);
            !decided && !chosen && self.engine.base[*id].kind == Kind::File
        };
        Some((
            side,
            step.base.remove.iter().filter(counts).cloned().collect(),
        ))
    }

    #[allow(clippy::too_many_lines, reason = "one plan from its input to its end")]
    fn cycle(&mut self) -> Result<bool, String> {
        self.cycles += 1;
        let recent = self.cycles.saturating_sub(WINDOW);
        self.engine.lately.retain(|(cycle, ..)| *cycle > recent);
        self.deleted.retain(|(cycle, ..)| *cycle > recent);
        self.read_drive();
        self.users(1);
        let (local, files) = self.scan()?;
        self.planned_disk.clone_from(&self.disk);
        let remote = self.remote_tree();
        self.planned.clone_from(&self.engine.excluded);
        self.planned_with.clone_from(&self.engine.seen);
        self.users(2);
        let base = Base::new(
            self.engine.binding.clone(),
            self.engine.base.values().cloned().collect(),
        )
        .map_err(|error| error.to_string())?;
        let lately = |side| {
            let of_side = self
                .engine
                .lately
                .iter()
                .filter(|(_, other, _)| *other == side);
            of_side.map(|(.., files)| files).sum()
        };
        let base = base.deleted_lately(Lately {
            local: lately(Side::Local),
            remote: lately(Side::Remote),
        });
        let options = Options {
            mode: self.mode,
            limits: if self.bug == Bug::NoStops {
                Limits::new(90, 10_000)
            } else {
                Limits::new(60, 6)
            }
            .ok_or("limits")?,
            device: "laptop".to_owned(),
            date: "2026-12-22".to_owned(),
            resync: self.engine.resync,
            decisions: self.engine.decisions.clone(),
            path_limit: 4000,
        };
        let plan = plan(&base, &remote, &local, &options, &Names);
        if plan != crate::plan(&base, &remote, &local, &options, &Names) {
            return Err("the same input gave two plans".to_owned());
        }
        self.done.plans += 1;
        let mut folders: Vec<_> = self
            .engine
            .base
            .values()
            .filter(|item| item.kind == Kind::Folder)
            .map(|item| item.local.identity.inode)
            .collect();
        folders.sort_unstable();
        if !self.disk.old && folders.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err("two base items are one local folder".to_owned());
        }
        check_form(&plan)?;
        if !plan.is_empty() {
            let text = format!(
                "plan: stops {:?} questions {:?} fresh {}",
                plan.stops, plan.questions, plan.fresh_base
            );
            self.note(&text);
            let trees = format!(
                "here  {:?}\nthere {:?}",
                self.disk.tree(),
                self.drive.tree()
            );
            self.note(&trees);
            let base: Vec<_> = self
                .engine
                .base
                .values()
                .map(|item| {
                    (
                        &item.id,
                        &item.parent,
                        &item.name,
                        item.local.identity.inode,
                    )
                })
                .collect();
            self.note(&format!("base  {base:?}"));
        }
        if plan.fresh_base {
            self.engine.base.clear();
            self.engine.binding = Binding {
                remote_root: RemoteId::new(&self.drive.root),
                local_root: self.disk.facts(0).identity,
            };
        }
        if let Some(old) = &plan.old_root {
            let root = RemoteId::new(&self.drive.root);
            for item in self.engine.base.values_mut() {
                if item.parent == *old {
                    item.parent = root.clone();
                }
            }
            self.engine.binding.remote_root = root;
        }
        self.answer(&plan, &local, &files);
        if plan.stops.is_empty() {
            self.count_deletions(&plan)?;
            self.execute(&plan, &remote, &local, &files)?;
        } else if !plan.steps.is_empty() {
            return Err("a stopped plan has steps".to_owned());
        }
        if plan.is_empty() && self.engine.resync.is_some() {
            self.engine.resync = None;
            return Ok(false);
        }
        if plan.is_empty() {
            self.engine.decisions.clear();
            let told: Vec<String> = plan
                .reports
                .iter()
                .map(|report| {
                    let id = report.local.map(|entry| files[entry.0 as usize]);
                    let here = id
                        .filter(|id| self.disk.entries.contains_key(id))
                        .map(|id| self.disk.path(id));
                    let there = report.remote.map(|item| remote.get(item).id.clone());
                    format!("{:?} {here:?} {there:?}", report.reason)
                })
                .collect();
            let (here, there) = (self.disk.tree(), self.drive.tree());
            self.note(&format!(
                "at rest: {told:?} excluded {:?}\nhere  {here:?}\nthere {there:?}",
                self.engine.excluded
            ));
            self.reported = plan
                .reports
                .iter()
                .filter_map(|report| report.remote)
                .map(|item| remote.get(item).id.as_str().to_owned())
                .collect();
            self.reported_here = plan
                .reports
                .iter()
                .filter_map(|report| report.local)
                .map(|entry| files[entry.0 as usize])
                .collect();
        }
        Ok(plan.is_empty() && self.engine.cursor.is_some())
    }

    fn answer(&mut self, plan: &Plan, local: &LocalTree, files: &[usize]) {
        for stop in &plan.stops {
            self.done.stops += 1;
            let choice = if stop.reason == StopReason::LooksEmpty || self.script.one_in(2) {
                Choice::BringBack
            } else {
                Choice::Delete
            };
            self.note(&format!("user: {choice:?}"));
            self.engine.lately.clear();
            self.deleted.clear();
            for id in &stop.files {
                self.engine
                    .decisions
                    .retain(|decision| (decision.side, &decision.id) != (stop.side, id));
                self.engine.decisions.push(Decision {
                    side: stop.side,
                    id: id.clone(),
                    choice,
                });
            }
        }
        for question in &plan.questions {
            match question {
                Question::Hash(entry) => {
                    let id = files[entry.0 as usize];
                    if let Some(content) =
                        self.disk.entries.get(&id).and_then(|entry| entry.content)
                        && self.disk.facts(id) == local.get(*entry).facts
                    {
                        self.engine
                            .hashes
                            .insert(id, (self.disk.facts(id), content));
                    }
                }
                Question::Exists(id) => {
                    self.done.asked += 1;
                    let id = id.as_str();
                    if self.drive.items.contains_key(id) {
                        let item = self.describe(id);
                        self.engine.seen.insert(id.to_owned(), item);
                        self.engine.cursor = None;
                    } else {
                        let gone = RemoteItem {
                            id: RemoteId::new(id),
                            parent: None,
                            name: String::new(),
                            kind: RemoteKind::File,
                            size: None,
                            hash: None,
                            etag: None,
                            ctag: None,
                            existence: Existence::NotFound,
                            excluded: false,
                            skipped: false,
                        };
                        self.engine
                            .seen
                            .entry(id.to_owned())
                            .or_insert(gone)
                            .existence = Existence::NotFound;
                    }
                }
            }
        }
    }

    /// The safety limits, counted again without the planner.
    fn count_deletions(&self, plan: &Plan) -> Result<(), String> {
        let files = self.engine.base.values();
        let files = files.filter(|item| item.kind == Kind::File).count();
        // What was deleted before a crash and came back.
        let back = |id: &&RemoteId| {
            plan.steps
                .iter()
                .any(|step| step.base.forget.as_ref() == Some(*id))
        };
        // One item counts once, though a crash made it go again.
        let lately = |side: Side| -> BTreeSet<RemoteId> {
            let of_side = self.deleted.iter().filter(|(_, other, _)| *other == side);
            let ids = of_side.flat_map(|(.., ids)| ids);
            ids.filter(|id| !back(id)).cloned().collect()
        };
        let counted: usize = self.engine.lately.iter().map(|(.., files)| files).sum();
        let before = files + counted.max(lately(Side::Local).len() + lately(Side::Remote).len());
        for side in [Side::Local, Side::Remote] {
            let now = plan.steps.iter().filter_map(|step| self.unasked(step));
            let now: BTreeSet<RemoteId> = now
                .filter(|(other, _)| *other == side)
                .flat_map(|(_, files)| files)
                .collect();
            let deleted = now.union(&lately(side)).count();
            if !now.is_empty() && (deleted > 6 || deleted * 100 > before * 60) {
                return Err(format!(
                    "{deleted} of {before} files deleted without asking: {:?} {:?} {:?}",
                    self.deleted, self.engine.lately, plan.steps
                ));
            }
        }
        Ok(())
    }

    fn execute(
        &mut self,
        plan: &Plan,
        remote: &RemoteTree,
        local: &LocalTree,
        files: &[usize],
    ) -> Result<(), String> {
        let mut synced_with = BTreeMap::new();
        for item in self.engine.base.values() {
            *synced_with.entry(item.local.identity.inode).or_insert(0) += 1;
        }
        let mut run = Run {
            synced_with,
            remote,
            local,
            files,
            made: vec![None; plan.steps.len()],
            etags: BTreeMap::new(),
        };
        let mut done = vec![false; plan.steps.len()];
        let mut left: Vec<usize> = (0..plan.steps.len()).collect();
        loop {
            // Any step may be next that waits for no other.
            let ready: Vec<usize> = (0..left.len())
                .filter(|place| {
                    let after = &plan.steps[left[*place]].after;
                    after.iter().all(|other| done[other.0 as usize])
                })
                .collect();
            if ready.is_empty() {
                break;
            }
            self.order ^= self.order << 13;
            self.order ^= self.order >> 7;
            self.order ^= self.order << 17;
            let next = usize::try_from(self.order >> 40).unwrap_or(0) % ready.len();
            let place = left.remove(ready[next]);
            let step = &plan.steps[place];
            if self.script.one_in(8) {
                self.users(1);
            }
            self.done.steps += 1;
            let before = self.mode == Mode::DownloadOnly;
            let drive = before.then(|| self.drive.tree());
            let counted = self.deleted.len();
            let end = self.step(&mut run, place, step);
            if matches!(end, End::Refused) {
                self.deleted.truncate(counted);
                self.mark(&step.base.remove, None);
            }
            let word = match end {
                End::Done => "done",
                End::Refused => "refused",
                End::Crashed => "crash",
            };
            self.note(&format!(
                "step {place}: {word}: {:?} {:?}",
                step.action, step.base
            ));
            if drive.is_some_and(|drive| drive != self.drive.tree()) {
                return Err("download-only changed the drive".to_owned());
            }
            if let Some(fault) = self.fault {
                return Err(fault.to_owned());
            }
            self.check_contents()?;
            self.check_base()?;
            if self.settled && matches!(end, End::Refused) {
                return Err("a step was refused though nothing changed".to_owned());
            }
            match end {
                End::Done => done[place] = true,
                End::Refused => {
                    self.done.refused += 1;
                    if self.quiet {
                        // Something is not as it expected, so it looks again.
                        self.engine.cursor = None;
                    }
                }
                End::Crashed => {
                    self.done.crashes += 1;
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    fn check_contents(&self) -> Result<(), String> {
        let here = self.disk.entries.values().filter_map(|entry| entry.content);
        let there = self.drive.items.values().map(|item| item.content);
        let kept: BTreeSet<Content> = here.chain(there).collect();
        match (1..=self.contents)
            .find(|content| !self.let_go.contains(content) && !kept.contains(content))
        {
            Some(lost) => Err(format!("content {lost} is lost")),
            None => Ok(()),
        }
    }

    fn holds(&self, run: &Run<'_>, check: &Check) -> bool {
        let as_scanned = |entry: LocalRef| {
            let id = run.files[entry.0 as usize];
            self.disk.entries.contains_key(&id) && {
                let (now, then) = (self.disk.facts(id), run.local.get(entry));
                let is_folder = self.disk.is_folder(id);
                now.identity == then.facts.identity
                    && is_folder == (then.kind == LocalKind::Folder)
                    && self.disk.entries[&id].link == (then.kind == LocalKind::Link)
                    && (is_folder || now == then.facts)
            }
        };
        let as_seen = |item: RemoteRef| {
            let seen = run.remote.get(item);
            let id = seen.id.as_str();
            self.drive.items.get(id).is_some_and(|now| {
                let expected = run.etags.get(id).copied();
                expected.map_or_else(
                    || seen.etag.as_deref() == Some(&*now.etag.to_string()),
                    |etag| etag == now.etag,
                )
            })
        };
        match check {
            Check::LocalAsScanned(entry, path) => {
                as_scanned(*entry)
                    && self.disk.find(&path.path()) == Some(run.files[entry.0 as usize])
            }
            Check::LocalFree(path) => self.disk.find(&path.path()).is_none(),
            Check::LocalHoldsOnly(entry, contents) => {
                self.bug == Bug::FoldersUnseen || {
                    let id = run.files[entry.0 as usize];
                    let now: BTreeSet<usize> = self.disk.below(id).into_iter().collect();
                    let then: BTreeSet<usize> = contents
                        .iter()
                        .map(|entry| run.files[entry.0 as usize])
                        .collect();
                    now == then && contents.iter().all(|entry| as_scanned(*entry))
                }
            }
            Check::RemoteAsSeen(item) => as_seen(*item),
            Check::RemoteGone(id) => {
                self.bug == Bug::TrustOmissions || !self.drive.items.contains_key(id.as_str())
            }
            Check::RemoteHoldsOnly(item, contents) => {
                self.bug == Bug::FoldersUnseen || {
                    let id = run.remote.get(*item).id.as_str();
                    let now: BTreeSet<String> = self.drive.below(id).into_iter().collect();
                    let then: BTreeSet<String> = contents
                        .iter()
                        .map(|item| run.remote.get(*item).id.as_str().to_owned())
                        .collect();
                    now == then && contents.iter().all(|item| as_seen(*item))
                }
            }
            // The call itself makes certain of it.
            Check::RemoteNameFree => true,
            Check::LocalStillAbsent(path, identity) => self
                .disk
                .find(&path.path())
                .is_none_or(|found| self.disk.facts(found).identity != *identity),
            Check::ContentMatches(entry, item) => {
                let id = run.files[entry.0 as usize];
                let here = self.disk.entries.get(&id).and_then(|entry| entry.content);
                here.is_some() && run.remote.get(*item).hash == here.map(hash)
            }
        }
    }

    fn folder(&self, path: &LocalPath) -> Option<usize> {
        self.disk
            .find(&path.folder)
            .filter(|folder| self.disk.is_folder(*folder))
    }

    #[allow(clippy::too_many_lines)] // One arm for each action.
    fn step(&mut self, run: &mut Run<'_>, place: usize, step: &Step) -> End {
        if !self.quiet && self.script.one_in(48) {
            return End::Crashed;
        }
        if self.bug != Bug::NoChecks && !step.checks().iter().all(|check| self.holds(run, check)) {
            return End::Refused;
        }
        if !self.quiet && self.script.one_in(48) {
            // These two only write the database: when that fails, nothing more may be done.
            return match &step.action {
                Action::Record { .. } | Action::Forget => End::Crashed,
                _ => End::Refused,
            };
        }
        // Without birth times a file that was moved cannot be told from a new one; nor can the one
        // of two items be told that a moved file belongs to, when both were synced with it.
        let unedited = matches!(&step.action, Action::KeepBoth { local, remote, .. }
            if !self.disk.old && self.engine.resync != Some(Resync::UploadDifferences)
                && self.engine.base.get(&run.remote.get(*remote).id)
                    .is_some_and(|base| base.local == run.local.get(*local).facts
                        && run.synced_with.get(&base.local.identity.inode) == Some(&1)));
        // Written down before the step acts.
        if let Some(id) = &step.base.forget
            && (self.bug != Bug::ForgetsLate || step.action == Action::Forget)
        {
            self.engine.base.remove(id);
            self.came_back(id);
        }
        if self.bug != Bug::ForgetsLate
            && let (Some(adopt), Some(id)) = (&step.base.adopt, &step.id)
            && let Some(base) = self.engine.base.get_mut(id)
        {
            base.local = adopt.local;
            base.local_hash.clone_from(&adopt.local_hash);
        }
        if let Action::MoveLocal {
            interim: true,
            local,
            to,
            ..
        } = &step.action
        {
            let identity = run.local.get(*local).facts.identity;
            self.interim(
                step,
                Side::Local,
                &to.name.to_string_lossy(),
                Some(identity),
            );
        }
        if let Action::MoveRemote {
            interim: true,
            name,
            ..
        } = &step.action
        {
            self.interim(step, Side::Remote, name, None);
        }
        let side = match &step.action {
            Action::TrashLocal { .. } => Side::Local,
            _ => Side::Remote,
        };
        // Forgetting what an earlier step deleted leaves the mark of that one.
        if self.bug != Bug::DeletesUnmarked && step.action != Action::Forget {
            self.mark(&step.base.remove, Some(side));
        }
        if !self.quiet && self.script.one_in(48) {
            return End::Crashed;
        }
        if !self.quiet
            && self.script.one_in(48)
            && !matches!(step.action, Action::Record { .. } | Action::Forget)
        {
            return End::Refused;
        }
        self.check_deletion(step, run);
        self.deleted.extend(
            self.unasked(step)
                .map(|(side, files)| (self.cycles, side, files)),
        );
        let now = i64::try_from(self.drive.tick()).unwrap_or(0);
        let remote_id = |item: RemoteRef| run.remote.get(item).id.as_str().to_owned();
        let file = |entry: LocalRef| run.files[entry.0 as usize];
        // What the step was about, for the base: the local entry and the remote id.
        let mut pair: Option<(usize, String)> = None;
        match &step.action {
            Action::Forget => {}
            Action::Record { local, remote } => {
                // Exactly what was compared, whatever is there by now.
                let entry = run.local.get(*local);
                let here = match &entry.hash {
                    LocalHash::Known(hash) => Some(hash.clone()),
                    _ => None,
                };
                self.record(
                    step,
                    run,
                    (entry.facts, here),
                    &run.remote.get(*remote).clone(),
                );
                return End::Done;
            }
            Action::CreateLocalFolder { remote, to } => {
                let Some(folder) = self.folder(to) else {
                    return End::Refused;
                };
                let id = self.disk.add(folder, &to.name.to_string_lossy(), None, now);
                pair = Some((id, remote_id(*remote)));
            }
            Action::Download { remote, to } => {
                let id = remote_id(*remote);
                let (Some(folder), Some(item)) = (self.folder(to), self.drive.items.get(&id))
                else {
                    return End::Refused;
                };
                let made =
                    self.disk
                        .add(folder, &to.name.to_string_lossy(), Some(item.content), now);
                pair = Some((made, id));
            }
            Action::MoveLocal { local, to, .. } => {
                let Some(folder) = self.folder(to) else {
                    return End::Refused;
                };
                let id = file(*local);
                if self.disk.inside(folder, id) {
                    return End::Refused;
                }
                if let Some(entry) = self.disk.entries.get_mut(&id) {
                    entry.parent = folder;
                    entry.name = to.name.to_string_lossy().into_owned();
                }
            }
            Action::CreateRemoteFolder {
                local,
                parent,
                name,
                ..
            }
            | Action::Upload {
                local,
                parent,
                name,
                ..
            } => {
                let Some(parent) = run.folder(parent) else {
                    return End::Refused;
                };
                let id = file(*local);
                let Some(content) = self.disk.entries.get(&id).map(|entry| entry.content) else {
                    return End::Refused;
                };
                if !self.drive.is_folder(&parent)
                    || self.is_taken(&parent, name, None)
                    || !Names.fits_there(name.as_bytes(), false, false)
                {
                    return End::Refused;
                }
                let hashed = !self.bare || self.script.one_in(2);
                let made = self.drive.add(&parent, name, content, hashed);
                run.made[place] = Some(made.clone());
                pair = Some((id, made));
            }
            Action::MoveRemote {
                remote,
                parent,
                name,
                ..
            } => {
                let id = remote_id(*remote);
                let Some(item) = self.drive.items.get(&id) else {
                    return End::Refused;
                };
                let folder = match parent {
                    None => item.parent.clone(),
                    Some(parent) => match run.folder(parent) {
                        Some(parent) => parent,
                        None => return End::Refused,
                    },
                };
                if !self.drive.is_folder(&folder)
                    || self.is_taken(&folder, name, Some(&id))
                    || self.drive.inside(&folder, &id)
                {
                    return End::Refused;
                }
                self.drive.change(&id, false, |item| {
                    item.parent = folder;
                    item.name.clone_from(name);
                });
                run.etags.insert(id.clone(), self.drive.items[&id].etag);
            }
            Action::Replace {
                remote, local, at, ..
            }
            | Action::KeepBoth {
                remote, local, at, ..
            } => {
                let id = remote_id(*remote);
                let old = file(*local);
                let (Some(folder), Some(item)) = (self.folder(at), self.drive.items.get(&id))
                else {
                    return End::Refused;
                };
                let content = item.content;
                let name = at.name.to_string_lossy().into_owned();
                if let Action::KeepBoth { copy, .. } = &step.action {
                    if self.disk.entries.get(&old).and_then(|entry| entry.content) == Some(content)
                    {
                        pair = Some((old, id));
                    } else if self.bug == Bug::OverwriteConflicts {
                        self.disk.entries.remove(&old);
                    } else {
                        if self.disk.child(folder, copy).is_some() {
                            return End::Refused;
                        }
                        self.done.conflicts += 1;
                        if unedited {
                            self.fault = Some("a conflict of an unedited file");
                        }
                        if let Some(entry) = self.disk.entries.get_mut(&old) {
                            entry.name.clone_from(copy);
                        }
                        if !self.quiet && self.script.one_in(8) {
                            return End::Crashed;
                        }
                    }
                } else {
                    self.disk.entries.remove(&old);
                }
                if pair.is_none() {
                    if self.disk.child(folder, &name).is_some() {
                        return End::Refused;
                    }
                    let made = self.disk.add(folder, &name, Some(content), now);
                    pair = Some((made, remote_id(*remote)));
                }
            }
            Action::Update { remote, local, .. } => {
                let id = remote_id(*remote);
                let from = file(*local);
                let Some(content) = self.disk.entries.get(&from).and_then(|entry| entry.content)
                else {
                    return End::Refused;
                };
                if !self.drive.items.contains_key(&id) {
                    return End::Refused;
                }
                if self.drive.items[&id].content != content {
                    self.drive.change(&id, true, |item| item.content = content);
                    run.etags.insert(id.clone(), self.drive.items[&id].etag);
                }
                pair = Some((from, id));
            }
            Action::TrashLocal { local, .. } => {
                self.disk.remove(file(*local));
                self.done.trashed += 1;
            }
            Action::DeleteRemote { remote, .. } => {
                self.drive.remove(&remote_id(*remote), self.personal);
                self.done.recycled += 1;
            }
        }
        if !self.quiet && self.script.one_in(48) {
            return End::Crashed;
        }
        if let Some((entry, id)) = &pair
            && !(self.disk.entries.contains_key(entry) && self.drive.items.contains_key(id))
        {
            // Only without the checks: then the call itself fails.
            return End::Refused;
        }
        if let Some(side) = step.base.deleted {
            let is_file = |id: &&RemoteId| {
                self.engine
                    .base
                    .get(*id)
                    .is_some_and(|item| item.kind == Kind::File)
            };
            let ids: BTreeSet<RemoteId> =
                step.base.remove.iter().filter(is_file).cloned().collect();
            let files = ids.len();
            if step.action == Action::Forget {
                self.deleted.push((self.cycles, side, ids));
            }
            if self.bug != Bug::DeletionsForgotten {
                self.engine.lately.push((self.cycles, side, files));
            }
        }
        let is_forget = step.action == Action::Forget;
        if let Some(id) = step.base.replaces.as_ref().or(step
            .base
            .forget
            .as_ref()
            .filter(|_| is_forget))
        {
            // Deleted before a crash, but it came back, or is still here by another hard link.
            self.came_back(id);
        }
        for id in step.base.remove.iter().chain(&step.base.forget) {
            self.engine.base.remove(id);
        }
        if let Some((entry, id)) = pair {
            let facts = self.disk.facts(entry);
            let item = self.describe(&id);
            let here = self.disk.entries[&entry].content.map(hash);
            self.record(step, run, (facts, here), &item);
            if matches!(step.action, Action::Upload { .. } | Action::Update { .. }) {
                self.meddle(&id);
            }
        } else if let (Some(id), Some((folder, name))) = (&step.id, &step.base.place)
            && let Some(folder) = run.folder(folder)
            && let Some(base) = self.engine.base.get_mut(id)
        {
            base.parent = RemoteId::new(&folder);
            base.name.clone_from(name);
            base.interim = None;
        }
        End::Done
    }

    /// The drive changes a file right after it was sent, sometimes.
    fn meddle(&mut self, id: &str) {
        if self.meddling && !self.quiet && self.script.one_in(3) {
            let content = self.new_content();
            let altered = self.script.one_in(2);
            self.let_go.insert(self.drive.items[id].content);
            self.drive.change(id, true, |item| {
                (item.content, item.altered) = (content, altered);
            });
            self.note(&format!("drive: makes {id} {content}"));
        }
    }

    /// What is deleted on one side because it was deleted on the other must really be gone there,
    /// even when its content would survive.
    fn check_deletion(&mut self, step: &Step, run: &Run<'_>) {
        let ids = &step.base.remove;
        match &step.action {
            Action::TrashLocal {
                why: Why::Deleted, ..
            } => {
                if ids
                    .iter()
                    .any(|id| self.drive.items.contains_key(id.as_str()))
                {
                    self.fault = Some("the drive still has what goes to the trash");
                }
            }
            // Without birth times a moved file is a deleted and a new one.
            Action::DeleteRemote { .. } if !self.disk.old => {
                let here = |id: &RemoteId| {
                    self.engine.base.get(id).is_some_and(|base| {
                        let identity = base.local.identity;
                        // Another item may be the same file, by another hard link.
                        let items = run.synced_with.get(&identity.inode).copied();
                        self.disk
                            .entries
                            .iter()
                            // Into a skipped folder is out of the sync folder.
                            .filter(|(id, entry)| {
                                let skipped =
                                    self.engine.skip && self.disk.path(**id).contains('~');
                                !entry.link && !skipped
                            })
                            .filter(|(entry, _)| {
                                // What was in a skipped folder then was as good as deleted.
                                self.planned_disk.entries.contains_key(entry)
                                    && !(self.engine.skip
                                        && self.planned_disk.path(**entry).contains('~'))
                                    && self.disk.facts(**entry).identity == identity
                            })
                            .count()
                            >= items.unwrap_or(1)
                    })
                };
                if ids.iter().any(here) {
                    self.fault = Some("this computer still has what goes to the recycle bin");
                }
            }
            _ => {}
        }
    }

    fn came_back(&mut self, id: &RemoteId) {
        for (.., ids) in &mut self.deleted {
            ids.remove(id);
        }
    }

    fn mark(&mut self, ids: &[RemoteId], side: Option<Side>) {
        for id in ids {
            if let Some(base) = self.engine.base.get_mut(id) {
                base.removing = side;
            }
        }
    }

    fn interim(&mut self, step: &Step, side: Side, name: &str, identity: Option<Identity>) {
        self.done.interim += 1;
        if let Some(base) = step.id.as_ref().and_then(|id| self.engine.base.get_mut(id)) {
            base.interim = Some(Interim {
                side,
                name: name.to_owned(),
                identity,
            });
        }
    }

    /// Records an item both sides have now.
    fn record(
        &mut self,
        step: &Step,
        run: &Run<'_>,
        (local, here): (LocalFacts, Option<Hash>),
        remote: &RemoteItem,
    ) {
        let old = step.base.replaces.as_ref().unwrap_or(&remote.id);
        let before = self.engine.base.remove(old);
        if let Some(old) = &step.base.replaces {
            for item in self.engine.base.values_mut() {
                if item.parent == *old {
                    item.parent = remote.id.clone();
                }
            }
        }
        let place =
            step.base.place.as_ref().and_then(|(folder, name)| {
                Some((RemoteId::new(&run.folder(folder)?), name.clone()))
            });
        let (parent, name, interim) = match (place, &before) {
            (Some((parent, name)), _) => (parent, name, None),
            (None, Some(before)) => (
                before.parent.clone(),
                before.name.clone(),
                before.interim.clone(),
            ),
            (None, None) => return,
        };
        let kind = if remote.kind == RemoteKind::Folder {
            Kind::Folder
        } else {
            Kind::File
        };
        let mut item = BaseItem {
            id: remote.id.clone(),
            parent,
            name,
            kind,
            size: remote.size,
            hash: remote.hash.clone(),
            etag: remote.etag.clone(),
            ctag: remote.ctag.clone(),
            local,
            local_hash: here
                .or_else(|| before.as_ref().and_then(|before| before.local_hash.clone())),
            interim,
            removing: None,
        };
        if let (false, Some(before)) = (step.base.facts, before) {
            (item.size, item.hash) = (before.size, before.hash);
            (item.etag, item.ctag, item.local) = (before.etag, before.ctag, before.local);
            item.local_hash = before.local_hash;
        }
        self.engine.base.insert(item.id.clone(), item);
    }

    /// Every id of the drive changes, the root's too.
    fn new_ids(&mut self) {
        let now = self.drive.tick();
        let new = |id: &str| format!("{id}n{now}");
        self.drive.root = new(&self.drive.root);
        let items = std::mem::take(&mut self.drive.items);
        for (id, mut item) in items {
            item.parent = new(&item.parent);
            self.drive.items.insert(new(&id), item);
        }
        self.engine.excluded = self.engine.excluded.iter().map(|id| new(id)).collect();
        self.engine.cursor = None;
        self.engine.resync = Some(Resync::UploadDifferences);
        self.note("drive: every id is new");
    }

    /// Whether an item or a folder it is in was reported.
    fn known_missing(&self, id: &str) -> bool {
        let mut above = id;
        loop {
            if self.reported.contains(above) {
                return true;
            }
            match self.drive.items.get(above) {
                Some(item) => above = &item.parent,
                None => return false,
            }
        }
    }

    /// Whether an item takes no part, for itself or for a folder it is in.
    fn is_out(&self, id: &str) -> bool {
        let mut above = id;
        while let Some(item) = self.drive.items.get(above) {
            if item.kind == RemoteKind::Other
                || self.engine.excluded.contains(above)
                || self.engine.skip && item.name.contains('~')
            {
                return true;
            }
            above = &item.parent;
        }
        false
    }

    /// Whether an entry here was reported, or a folder it is in.
    fn was_told(&self, entry: usize) -> bool {
        let mut above = entry;
        while above != 0 {
            // What is in the way of a remote item is told with that one.
            let path = self.disk.path(above);
            let is_path =
                |id: &String| self.drive.items.contains_key(id) && self.drive.path(id) == path;
            if self.reported_here.contains(&above) || self.reported.iter().any(is_path) {
                return true;
            }
            above = self.disk.entries[&above].parent;
        }
        false
    }

    /// Whether an item was synced, or a folder it is in below the root.
    fn is_known(&self, id: &str) -> bool {
        let mut above = id;
        while let Some(item) = self.drive.items.get(above) {
            let here = |known: &BaseItem| {
                stem(known.id.as_str()) == stem(above)
                    || known.parent.as_str() == item.parent && known.name == item.name
            };
            if self.engine.base.values().any(here) {
                return true;
            }
            above = &item.parent;
        }
        false
    }

    fn synced_as(&self, entry: usize) -> impl Iterator<Item = &BaseItem> {
        let identity = self.disk.facts(entry).identity;
        let items = self.engine.base.values();
        items.filter(move |item| item.local.identity == identity)
    }

    /// Whether an item was reported, or a folder it is in.
    fn is_in_told(&self, id: &str) -> bool {
        let mut above = id;
        while let Some(item) = self.drive.items.get(above) {
            if self.reported.contains(above) {
                return true;
            }
            above = &item.parent;
        }
        false
    }

    /// Whether an item may be synced with something in a folder here that was told.
    fn is_with_told(&self, id: &str) -> bool {
        let name = &self.drive.items[id].name;
        self.disk.entries.iter().any(|(entry, known)| {
            self.was_told(*entry)
                && (known.name == *name
                    || self.synced_as(*entry).any(|item| {
                        item.id.as_str() == id || !self.drive.items.contains_key(item.id.as_str())
                    }))
        })
    }

    /// The drive refuses a name that is taken. The engine did not expect that, so it lists the
    /// drive again; but it must not try what it could have known.
    fn is_taken(&mut self, parent: &str, name: &str, but: Option<&str>) -> bool {
        if !self.drive.taken(parent, name, but) {
            return false;
        }
        self.engine.cursor = None;
        let known = self.planned_with.iter().any(|(id, item)| {
            Some(id.as_str()) != but
                && !matches!(item.existence, Existence::Deleted | Existence::NotFound)
                && item
                    .parent
                    .as_ref()
                    .is_some_and(|other| other.as_str() == parent)
                && fold(&item.name) == fold(name)
                && self
                    .drive
                    .items
                    .get(id)
                    .is_some_and(|now| now.name == item.name && now.parent == parent)
        });
        if known && self.quiet {
            self.fault = Some("a name was wanted that is known to be taken");
        }
        true
    }

    /// The last check: nothing changes any more, and both sides are the same.
    fn compare(&self) -> Result<(), String> {
        self.check_contents()?;
        let (here, there) = (self.disk.tree(), self.drive.tree());
        if self.mode == Mode::DownloadOnly {
            let deep = self.disk.entries.keys().any(|entry| self.too_deep(*entry));
            // What cannot be downloaded, because the user put something in its place, is reported.
            for (id, item) in &self.drive.items {
                if item.kind == RemoteKind::File
                    && !self.let_go.contains(&item.content)
                    && !here.values().any(|other| *other == Some(item.content))
                    && !self.known_missing(id)
                    && !self.is_out(id)
                    && !self.is_with_told(id)
                    // Nothing is deleted while a folder cannot be read, so it is not missed.
                    && !(deep && self.is_known(id))
                {
                    let path = &item.name;
                    return Err(format!("{path} was not downloaded"));
                }
            }
            return Ok(());
        }
        if self.odd {
            return self.compare_odd();
        }
        if here != there {
            return Err(format!(
                "the sides differ:\nhere  {here:?}\nthere {there:?}"
            ));
        }
        if here.len() != self.engine.base.len() {
            return Err("the base does not have what both sides have".to_owned());
        }
        Ok(())
    }
}

impl World<'_> {
    /// With names one side cannot hold, links and folders that do not sync: whatever is not the
    /// same on both sides was reported, itself or a folder it is in.
    fn compare_odd(&self) -> Result<(), String> {
        let told = |entry| self.was_told(entry);
        let base_of = |entry| self.synced_as(entry);
        let deep = self.disk.entries.keys().any(|entry| self.too_deep(*entry));
        for (entry, known) in self.disk.entries.iter().filter(|(entry, _)| **entry != 0) {
            let path = self.disk.path(*entry);
            let does_not_sync = |entry: usize| {
                self.disk.entries[&entry].link
                    || self.engine.skip && self.disk.path(entry).contains('~')
                    || told(entry)
            };
            if does_not_sync(*entry) {
                continue;
            }
            // What is in a folder that somebody moved into a reported one there waits with it.
            let mut above = known.parent;
            let mut waits_there = false;
            while above != 0 && !waits_there {
                waits_there = base_of(above).any(|item| self.is_in_told(item.id.as_str()));
                above = self.disk.entries[&above].parent;
            }
            if waits_there {
                continue;
            }
            // A folder with nothing but such things is not made there; they are told. And one that
            // was deleted there stays while what is in it cannot go where it was moved there.
            let holds = |entry: usize| {
                does_not_sync(entry)
                    || base_of(entry).any(|item| {
                        let id = item.id.as_str();
                        self.drive.items.contains_key(id)
                            && (self.is_with_told(id) || self.is_in_told(id))
                    })
            };
            let is_folder = self.disk.is_folder(*entry);
            if is_folder && (holds(*entry) || self.disk.below(*entry).into_iter().any(holds)) {
                continue;
            }
            // Nothing is deleted or moved while a folder cannot be read.
            let named = |item: &BaseItem| item.name == known.name;
            let waits =
                deep && (self.engine.base.values().any(named) || base_of(*entry).next().is_some());
            let fine = waits
                || base_of(*entry).any(|item| {
                    let id = item.id.as_str();
                    self.drive.items.get(id).is_some_and(|there| {
                        self.known_missing(id)
                            || self.drive.path(id) == path
                                && (known.content.is_none() || known.content == Some(there.content))
                    })
                });
            if !fine {
                return Err(format!("nobody said that {path} is only here"));
            }
        }
        if deep {
            // Then what is missing here is not deleted there, which is told with the folder.
            return Ok(());
        }
        for (id, item) in &self.drive.items {
            let is_below = |other: &String| {
                let mut above = other.as_str();
                while above != id {
                    match self.drive.items.get(above) {
                        Some(item) => above = &item.parent,
                        None => return false,
                    }
                }
                true
            };
            let out = self.is_with_told(id)
                || self.known_missing(id)
                || self.is_out(id)
                || self.reported.iter().any(is_below)
                || self
                    .drive
                    .items
                    .keys()
                    .any(|other| is_below(other) && self.is_with_told(other));
            let here = self
                .engine
                .base
                .get(&RemoteId::new(id))
                .is_some_and(|base| {
                    let mut entries = self.disk.entries.keys();
                    entries.any(|entry| self.disk.facts(*entry).identity == base.local.identity)
                });
            if !out && !here {
                return Err(format!("nobody said that {} is only there", item.name));
            }
        }
        Ok(())
    }
}

/// An id without what it got when the drive gave everything a new one.
fn stem(id: &str) -> &str {
    id.split('n').next().unwrap_or(id)
}

struct Run<'r> {
    /// How many items each file was synced with when the plan was made.
    synced_with: BTreeMap<u64, usize>,
    remote: &'r RemoteTree,
    local: &'r LocalTree,
    /// The file each entry was.
    files: &'r [usize],
    /// The ids the provider gave.
    made: Vec<Option<String>>,
    /// The tags earlier steps left.
    etags: BTreeMap<String, u64>,
}

impl Run<'_> {
    fn folder(&self, folder: &RemoteFolder) -> Option<String> {
        match folder {
            RemoteFolder::Id(id) => Some(id.as_str().to_owned()),
            RemoteFolder::MadeBy(step) => self.made[step.0 as usize].clone(),
        }
    }
}

/// What holds for every plan, whatever it is about.
fn check_form(plan: &Plan) -> Result<(), String> {
    for (place, step) in plan.steps.iter().enumerate() {
        if step.after.iter().any(|other| other.0 as usize >= place) {
            return Err(format!("step {place} comes after a later one"));
        }
        let made = match &step.action {
            Action::CreateRemoteFolder { parent, .. }
            | Action::Upload { parent, .. }
            | Action::MoveRemote {
                parent: Some(parent),
                ..
            } => Some(parent),
            _ => None,
        };
        if let Some(RemoteFolder::MadeBy(other)) = made
            && !step.after.contains(other)
            && !step.after.iter().any(|step| *step > *other)
        {
            return Err(format!("step {place} does not wait for its folder"));
        }
    }
    Ok(())
}

/// Runs one course of events, with `bug` in the engine.
///
/// # Errors
///
/// What went wrong, and everything that happened before it.
pub fn run(bytes: &[u8], bug: Bug) -> Result<Seen, String> {
    let mut script = Script { bytes };
    let kind = script.next();
    let mut world = World {
        disk: Disk {
            entries: BTreeMap::new(),
            old: kind & 1 != 0 && kind & 2 != 0,
        },
        drive: Drive {
            root: "root".to_owned(),
            ..Drive::default()
        },
        engine: Engine {
            base: BTreeMap::new(),
            binding: Binding {
                remote_root: RemoteId::new("root"),
                local_root: Identity {
                    fs_id: 7,
                    inode: 0,
                    birth: None,
                },
            },
            seen: BTreeMap::new(),
            cursor: None,
            resync: None,
            hashes: BTreeMap::new(),
            decisions: Vec::new(),
            lately: Vec::new(),
            excluded: BTreeSet::new(),
            skip: false,
        },
        contents: 0,
        let_go: BTreeSet::new(),
        mode: if kind & 0b1_1100 == 0b1_1100 {
            Mode::DownloadOnly
        } else {
            Mode::TwoWay
        },
        odd: kind & 32 != 0 && kind & 64 != 0,
        personal: kind & 128 != 0,
        bare: kind & 0b110_0000 == 0b010_0000,
        meddling: kind & 0b110_0000 == 0b100_0000,
        shallow: kind & 32 != 0 && kind & 64 != 0 && kind & 2 != 0,
        quiet: false,
        settled: false,
        planned: BTreeSet::new(),
        planned_with: BTreeMap::new(),
        planned_disk: Disk::default(),
        cycles: 0,
        order: bytes.iter().fold(1, |order: u64, byte| {
            order.wrapping_mul(31).wrapping_add(u64::from(*byte))
        }) | 1,
        deleted: Vec::new(),
        done: Seen::default(),
        fault: None,
        reported: BTreeSet::new(),
        reported_here: BTreeSet::new(),
        log: String::new(),
        script,
        bug,
    };
    world.disk.entries.insert(
        0,
        Entry {
            inode: 0,
            parent: 0,
            name: String::new(),
            content: None,
            link: false,
            mtime: 0,
            birth: 0,
        },
    );
    world.engine.binding.local_root = world.disk.facts(0).identity;
    match course(&mut world) {
        Ok(()) => Ok(world.done),
        Err(error) => Err(format!("{error}\n{}", world.log)),
    }
}

fn course(world: &mut World<'_>) -> Result<(), String> {
    // Some files that both sides have before the first sync, a few of them the same.
    for _ in 0..world.script.below(6) {
        let content = world.new_content();
        let name = NAMES[world.script.below(NAMES.len())];
        if world.drive.taken("root", name, None) {
            world.let_go.insert(content);
        } else {
            let hashed = !world.bare;
            world.drive.add("root", name, Some(content), hashed);
            if world.script.one_in(3) && world.disk.child(0, name).is_none() {
                let now = i64::try_from(world.drive.tick()).unwrap_or(0);
                world.disk.add(0, name, Some(content), now);
            }
        }
    }
    let mut cycles = 0;
    while !world.script.bytes.is_empty() && cycles < 40 {
        cycles += 1;
        world.users(5);
        match world.script.below(48) {
            47 => world.new_ids(),
            46 => {
                // The database was replaced.
                world.engine.base.clear();
                world.engine.seen.clear();
                world.engine.cursor = None;
                world.engine.resync = None;
                world.engine.lately.clear();
                world.deleted.clear();
                world.note("engine: a new database");
            }
            45 if world.odd => world.engine.skip = !world.engine.skip,
            _ => {}
        }
        world.cycle()?;
    }
    world.quiet = true;
    world.note("quiet");
    // First with what the engine knows: what it does not know of may keep the sides apart, but not
    // the engine busy.
    let mut left = 40;
    while !world.cycle()? {
        left -= 1;
        if left == 0 {
            return Err("the engine does not come to rest".to_owned());
        }
    }
    // An item an enumeration left out is found by the next.
    world.settled = true;
    world.note("listed again");
    world.engine.cursor = None;
    for _ in 0..40 {
        if world.cycle()? {
            world.compare()?;
            // And nothing is left to do.
            return if world.cycle()? {
                Ok(())
            } else {
                Err("a plan followed an empty one".to_owned())
            };
        }
    }
    Err("the sides do not come to rest".to_owned())
}
