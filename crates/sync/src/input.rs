//! What the planner compares: the [`Base`], the [`RemoteTree`] and the [`LocalTree`], as plain
//! values. Each is checked when it is made, so the planner itself cannot fail.
//!
//! The types are this crate's own: `my-drive-state` and `crates/local` are mapped to them, and the
//! planner depends on neither.

use std::{
    fmt,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    sync::Arc,
};

use crate::names::NameRules;

/// "No index".
pub(crate) const NONE: u32 = u32::MAX;

pub(crate) fn at(index: u32) -> usize {
    index as usize
}

/// An index as it is kept. The trees refuse more items than fit.
pub(crate) fn index(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(NONE)
}

/// The provider's id of an item.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemoteId(Arc<str>);

impl RemoteId {
    /// `id` as it is: its shape is checked where it is read (`my-drive-state`'s `ItemId`).
    #[must_use]
    pub fn new(id: &str) -> Self {
        Self(Arc::from(id))
    }

    /// The id.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for RemoteId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{:?}", self.0)
    }
}

/// A content hash as the provider writes it. A missing hash is `None` where one is expected:
/// unknown, never equal to anything.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hash(Box<str>);

impl Hash {
    /// `text` as a hash.
    #[must_use]
    pub fn new(text: &str) -> Self {
        Self(text.into())
    }

    /// The hash.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A point in time as the file system gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Timestamp {
    /// Seconds since 1970.
    pub sec: i64,
    /// Nanoseconds.
    pub nsec: u32,
}

impl Timestamp {
    /// A time no file has: one recorded with it never looks unchanged.
    pub const NEVER: Self = Self {
        sec: i64::MIN,
        nsec: 0,
    };
}

/// Who a local file or folder is (ARCHITECTURE §6, "Identity").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Identity {
    /// `statfs`'s `f_fsid`.
    pub fs_id: u64,
    /// The inode number.
    pub inode: u64,
    /// The birth time, where the file system has one. Without it an identity found at another
    /// path may be a reused inode, so it is never taken for a move.
    pub birth: Option<Timestamp>,
}

/// Whether something is a file or a folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A folder.
    Folder,
    /// A file.
    File,
}

/// One of the two sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    /// This computer.
    Local,
    /// The provider.
    Remote,
}

/// Input that breaks a tree's rules: a fault of the caller, never something a user or a provider
/// can cause.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum InputError {
    /// Two items have one id.
    #[error("the id {0:?} is there twice")]
    DuplicateId(RemoteId),
    /// Two entries of one folder have one name.
    #[error("a local folder has two entries of one name")]
    DuplicateName,
    /// A local name that no folder can hold.
    #[error("a local entry has a name no folder can hold")]
    ImpossibleName,
    /// The entry a local entry was added to is not a folder of the tree.
    #[error("a local entry was added to something that is not a folder of the tree")]
    NotAFolder,
    /// More items than the planner can count.
    #[error("the tree has too many items")]
    TooMany,
}

/// The local side of a base item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalFacts {
    /// Who it is.
    pub identity: Identity,
    /// Its size in bytes.
    pub size: u64,
    /// Its modification time.
    pub mtime: Timestamp,
}

/// A name my-drive itself gave an item for a moment, to let two items swap names. It is written
/// down before the renaming and removed with the next recorded position, so after a crash the
/// name is not taken for the user's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interim {
    /// Where the item has that name.
    pub side: Side,
    /// The name.
    pub name: String,
    /// For [`Side::Local`]: who was given it. That is not always who the base knows, since an
    /// edited file may be a new one.
    pub identity: Option<Identity>,
}

/// An item as both sides had it at its last successful sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseItem {
    /// The remote id.
    pub id: RemoteId,
    /// Its folder's remote id.
    pub parent: RemoteId,
    /// The name both sides had.
    pub name: String,
    /// What it is.
    pub kind: Kind,
    /// The remote size, as the provider describes it.
    pub size: Option<u64>,
    /// The remote content hash, as the provider describes it.
    pub hash: Option<Hash>,
    /// The remote `eTag`.
    pub etag: Option<Box<str>>,
    /// The remote `cTag`.
    pub ctag: Option<Box<str>>,
    /// The local side.
    pub local: LocalFacts,
    /// The hash of the content here. `OneDrive` serves some healthy files (protected Office files,
    /// some `SharePoint` files, Live Photos) with another size and hash than it describes; then this
    /// is what was served, and differs from [`hash`](Self::hash). The local file is only ever
    /// compared with this one, and the remote file with the other.
    pub local_hash: Option<Hash>,
    /// A name given for a moment, when a plan was cut short in the middle of a swap.
    pub interim: Option<Interim>,
    /// The side my-drive itself began to delete it on, written down before
    /// [`Action::TrashLocal`](crate::Action::TrashLocal) and
    /// [`Action::DeleteRemote`](crate::Action::DeleteRemote) act. After a crash in between, its
    /// absence there is our own doing, and no reason to delete what came back on the other side.
    pub removing: Option<Side>,
}

impl BaseItem {
    /// Whether the provider serves this file otherwise than it describes it: then its description
    /// proves nothing about the copy here.
    pub(crate) fn served_otherwise(&self) -> bool {
        match (&self.hash, &self.local_hash) {
            (Some(there), Some(here)) => there != here,
            _ => self.size.is_some_and(|size| size != self.local.size),
        }
    }
}

/// Which folders a base belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// The remote folder's id.
    pub remote_root: RemoteId,
    /// The local folder.
    pub local_root: Identity,
}

/// How many files my-drive deleted lately on each side, without those the user was asked about.
/// The safety limits count them, or many small plans would pass below them. "Lately" is the last
/// 24 hours, since the user last answered a safety stop (ARCHITECTURE §6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Lately {
    /// Moved to this computer's trash.
    pub local: usize,
    /// Moved to the provider's recycle bin.
    pub remote: usize,
}

/// What both sides had at the last successful sync of each item. Empty for a new root, a
/// replaced database or a folder bound again: then nothing can look deleted.
///
/// After a crash an item's folder may be missing from it, so whoever walks up a base must stop at
/// an id it does not have; and after no more steps than it has items, whatever a damaged database
/// says.
#[derive(Debug, Clone)]
pub struct Base {
    pub(crate) binding: Binding,
    pub(crate) lately: Lately,
    /// By id.
    pub(crate) items: Vec<BaseItem>,
}

impl Base {
    /// The base of the root bound as `binding`.
    ///
    /// # Errors
    ///
    /// [`InputError::DuplicateId`], [`InputError::TooMany`].
    pub fn new(binding: Binding, mut items: Vec<BaseItem>) -> Result<Self, InputError> {
        if items.len() >= at(NONE) / 4 {
            return Err(InputError::TooMany);
        }
        items.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        if let Some(pair) = items.windows(2).find(|pair| pair[0].id == pair[1].id) {
            return Err(InputError::DuplicateId(pair[0].id.clone()));
        }
        Ok(Self {
            binding,
            lately: Lately::default(),
            items,
        })
    }

    /// The same with what was deleted lately ([`BaseUpdate::deleted`](crate::BaseUpdate::deleted)).
    /// Without it the safety limits see one plan only.
    #[must_use]
    pub fn deleted_lately(mut self, lately: Lately) -> Self {
        self.lately = lately;
        self
    }

    /// The items, by id.
    #[must_use]
    pub fn items(&self) -> &[BaseItem] {
        &self.items
    }
}

/// What a remote item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RemoteKind {
    /// A folder.
    Folder,
    /// A file.
    File,
    /// Something that exists, has a name and is never synced: a package, a shortcut to another
    /// drive, an item of no known kind.
    Other,
}

/// What is known of a remote item's existence. Only [`Deleted`](Self::Deleted) and
/// [`NotFound`](Self::NotFound) are proof that it is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Existence {
    /// It exists. When no chain of present folders joins it to the root it counts as
    /// [`Waiting`](Self::Waiting).
    Present,
    /// The provider itself listed this very item as deleted.
    Deleted,
    /// The provider was asked for this item by its id and answered that it does not exist.
    NotFound,
    /// It is only concluded to be gone: a full enumeration did not list it, or a folder above it
    /// was deleted. No proof, since later changes never correct an omission: the plan asks for it
    /// ([`Question::Exists`](crate::Question::Exists)). An id the tree does not have at all is
    /// treated the same.
    Unlisted,
    /// Nothing may be concluded, and asking does not help: it exists but cannot be used, or its
    /// absence is only presumed yet.
    Waiting,
}

/// A remote item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteItem {
    /// Its id.
    pub id: RemoteId,
    /// Its folder's id; for what is gone, the last known one.
    pub parent: Option<RemoteId>,
    /// Its name; for what is gone, the last known one, or empty.
    pub name: String,
    /// What it is.
    pub kind: RemoteKind,
    /// Its size in bytes.
    pub size: Option<u64>,
    /// Its content hash.
    pub hash: Option<Hash>,
    /// Its `eTag`.
    pub etag: Option<Box<str>>,
    /// Its `cTag`.
    pub ctag: Option<Box<str>>,
    /// Whether it exists.
    pub existence: Existence,
    /// The user chose not to sync this folder. Everything below it counts as excluded too.
    pub excluded: bool,
    /// A pattern skips it. Everything below it counts as skipped too.
    pub skipped: bool,
}

/// A remote item of a [`RemoteTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemoteRef(pub(crate) u32);

/// How a remote item takes part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    Synced,
    Excluded,
    Out,
}

/// The remote folder's tree, from a settled state of the provider's change feed only.
#[derive(Debug, Clone)]
pub struct RemoteTree {
    /// By id.
    pub(crate) items: Vec<RemoteItem>,
    pub(crate) root: u32,
    pub(crate) parent: Vec<u32>,
    /// Joined to the root through present folders.
    pub(crate) reachable: Vec<bool>,
    pub(crate) scope: Vec<Scope>,
    /// The present items by folder, then by their hashed clash keys, then by name and id.
    children: Vec<u32>,
    first: Vec<u32>,
    /// Each name's clash key, hashed: whole keys would double the names' memory.
    keys: Vec<u64>,
    /// The reachable items below the root, each after its folder.
    pub(crate) order: Vec<u32>,
}

fn hashed(key: &str) -> u64 {
    // The same in every run of a program, which is as long as a tree lives.
    let mut hasher = DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

/// Sorts `items` by folder: for each folder `f` its items are
/// `children[first[f]..first[f + 1]]`.
fn by_folder(
    parent: &[u32],
    listed: impl Fn(u32) -> bool,
    compare: impl Fn(u32, u32) -> std::cmp::Ordering,
) -> (Vec<u32>, Vec<u32>) {
    let mut children: Vec<u32> = (0..index(parent.len()))
        .filter(|item| parent[at(*item)] != NONE && listed(*item))
        .collect();
    children.sort_unstable_by(|a, b| {
        parent[at(*a)]
            .cmp(&parent[at(*b)])
            .then_with(|| compare(*a, *b))
    });
    let mut first = vec![0; parent.len() + 1];
    for child in &children {
        first[at(parent[at(*child)]) + 1] += 1;
    }
    for folder in 0..parent.len() {
        first[folder + 1] += first[folder];
    }
    (children, first)
}

impl RemoteTree {
    /// The tree below the folder `root`, which itself is not among `items`.
    ///
    /// # Errors
    ///
    /// [`InputError::DuplicateId`] (also for an item with the root's id), [`InputError::TooMany`].
    pub fn new(
        root: &RemoteId,
        mut items: Vec<RemoteItem>,
        rules: &dyn NameRules,
    ) -> Result<Self, InputError> {
        if items.len() >= at(NONE) / 4 {
            return Err(InputError::TooMany);
        }
        items.push(RemoteItem {
            id: root.clone(),
            parent: None,
            name: String::new(),
            kind: RemoteKind::Folder,
            size: None,
            hash: None,
            etag: None,
            ctag: None,
            existence: Existence::Present,
            excluded: false,
            skipped: false,
        });
        items.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        if let Some(pair) = items.windows(2).find(|pair| pair[0].id == pair[1].id) {
            return Err(InputError::DuplicateId(pair[0].id.clone()));
        }
        let find = |id: &RemoteId| {
            items
                .binary_search_by(|item| item.id.cmp(id))
                .map_or(NONE, index)
        };
        let root = find(root);
        let parent: Vec<u32> = items
            .iter()
            .map(|item| item.parent.as_ref().map_or(NONE, find))
            .collect();
        let keys: Vec<u64> = items
            .iter()
            .map(|item| hashed(&rules.clash_key(&item.name)))
            .collect();
        let (children, first) = by_folder(
            &parent,
            |item| items[at(item)].existence == Existence::Present,
            |a, b| {
                keys[at(a)]
                    .cmp(&keys[at(b)])
                    .then_with(|| items[at(a)].name.cmp(&items[at(b)].name))
                    .then_with(|| a.cmp(&b))
            },
        );
        let mut tree = Self {
            reachable: vec![false; items.len()],
            scope: vec![Scope::Synced; items.len()],
            order: Vec::with_capacity(children.len()),
            items,
            root,
            parent,
            children,
            first,
            keys,
        };
        tree.walk();
        Ok(tree)
    }

    /// Finds what is joined to the root, and each item's scope from its folder's.
    fn walk(&mut self) {
        self.reachable[at(self.root)] = true;
        let mut next = 0;
        let mut folder = self.root;
        loop {
            for place in self.first[at(folder)]..self.first[at(folder) + 1] {
                let child = self.children[at(place)];
                let item = &self.items[at(child)];
                // The root is nobody's child, whatever its parent says.
                if child == self.root {
                    continue;
                }
                self.reachable[at(child)] = true;
                self.scope[at(child)] = match self.scope[at(folder)] {
                    Scope::Synced if item.skipped || item.kind == RemoteKind::Other => Scope::Out,
                    Scope::Synced if item.excluded => Scope::Excluded,
                    above => above,
                };
                self.order.push(child);
            }
            // Only folders hold anything.
            loop {
                let Some(child) = self.order.get(next) else {
                    return;
                };
                next += 1;
                if self.items[at(*child)].kind == RemoteKind::Folder {
                    folder = *child;
                    break;
                }
            }
        }
    }

    /// The item `item` stands for.
    #[must_use]
    pub fn get(&self, item: RemoteRef) -> &RemoteItem {
        &self.items[at(item.0)]
    }

    pub(crate) fn item(&self, item: u32) -> &RemoteItem {
        &self.items[at(item)]
    }

    pub(crate) fn find(&self, id: &RemoteId) -> u32 {
        self.items
            .binary_search_by(|item| item.id.cmp(id))
            .map_or(NONE, index)
    }

    /// The present items of `folder`.
    pub(crate) fn children(&self, folder: u32) -> &[u32] {
        if folder == NONE {
            return &[];
        }
        &self.children[at(self.first[at(folder)])..at(self.first[at(folder) + 1])]
    }

    /// The present items of `folder` whose name has the clash key `key`.
    pub(crate) fn named<'t>(
        &'t self,
        folder: u32,
        key: &'t str,
        rules: &'t dyn NameRules,
    ) -> impl Iterator<Item = u32> + 't {
        let all = self.children(folder);
        let wanted = hashed(key);
        let start = all.partition_point(|item| self.keys[at(*item)] < wanted);
        all[start..]
            .iter()
            .copied()
            .take_while(move |item| self.keys[at(*item)] == wanted)
            .filter(move |item| rules.clash_key(&self.item(*item).name) == key)
    }
}

/// What a local entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalKind {
    /// A folder.
    Folder,
    /// A regular file.
    File,
    /// A symbolic link: never followed, never synced.
    Link,
    /// A socket, a pipe or a device: never synced.
    Special,
    /// A folder that is not entered: another file system or Btrfs subvolume, a path longer than
    /// programs can open. One of the sync folder's own file system may hide what was moved into it,
    /// so while it is there nothing counts as deleted.
    NotEntered,
}

/// What is known of a local file's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalHash {
    /// Not worked out. The plan asks where it matters
    /// ([`Question::Hash`](crate::Question::Hash)).
    Unknown,
    /// Its hash, of the kind the provider uses, of exactly the size and time given with it.
    Known(Hash),
    /// It cannot be read (permissions, an input/output error).
    Unreadable,
    /// A program has it open and may be writing to it (`crates/watch` says so): a changed content
    /// is not looked at before it is closed.
    Open,
}

/// A local file or folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalItem {
    /// Its name: any bytes but NUL and `/`.
    pub name: Box<[u8]>,
    /// What it is.
    pub kind: LocalKind,
    /// Who it is, its size and its modification time.
    pub facts: LocalFacts,
    /// A file's content.
    pub hash: LocalHash,
    /// A pattern skips it, or it is one of our own temporary files. Everything below it counts
    /// as skipped too, and need not be scanned. A synced item that is moved into a skipped folder
    /// has therefore left the sync folder, and is deleted on the other side, into its recycle bin.
    pub skipped: bool,
}

/// An entry of a [`LocalTree`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LocalRef(pub(crate) u32);

impl LocalRef {
    /// The sync folder itself.
    pub const ROOT: Self = Self(0);
}

/// What is in the sync folder. Made with [`LocalTree::scan`], or [`LocalTree::missing`] when the
/// folder is not there, is another one or has lost its marker, before the scan or after it
/// (`still_there` of `crates/local`).
///
/// When only some places were looked at again and the rest is taken from an earlier scan, the
/// other names of every hard-linked file in those places have to be looked at too: a change
/// through one name is a change of all.
#[derive(Debug, Clone)]
pub struct LocalTree {
    /// The root, then every entry after its folder.
    pub(crate) items: Vec<LocalItem>,
    pub(crate) parent: Vec<u32>,
    /// Folders whose listing may lack entries.
    pub(crate) partial: Vec<bool>,
    pub(crate) skipped: Vec<bool>,
    pub(crate) present: bool,
    pub(crate) complete: bool,
    children: Vec<u32>,
    first: Vec<u32>,
}

/// A scan in the making.
#[derive(Debug)]
pub struct Scan {
    tree: LocalTree,
}

impl LocalTree {
    /// Begins a scan of the folder `root`.
    #[must_use]
    pub fn scan(root: Identity) -> Scan {
        Scan {
            tree: Self {
                items: vec![LocalItem {
                    name: Box::default(),
                    kind: LocalKind::Folder,
                    facts: LocalFacts {
                        identity: root,
                        size: 0,
                        mtime: Timestamp { sec: 0, nsec: 0 },
                    },
                    hash: LocalHash::Unknown,
                    skipped: false,
                }],
                parent: vec![NONE],
                partial: vec![false],
                skipped: vec![false],
                present: true,
                complete: true,
                children: Vec::new(),
                first: vec![0, 0],
            },
        }
    }

    /// The sync folder is not there, or cannot be opened: nothing at all is known.
    #[must_use]
    pub fn missing() -> Self {
        let nobody = Identity {
            fs_id: 0,
            inode: 0,
            birth: None,
        };
        Self {
            present: false,
            complete: false,
            ..Self::scan(nobody).tree
        }
    }

    /// The entry `item` stands for.
    #[must_use]
    pub fn get(&self, item: LocalRef) -> &LocalItem {
        &self.items[at(item.0)]
    }

    pub(crate) fn item(&self, item: u32) -> &LocalItem {
        &self.items[at(item)]
    }

    /// The entries of `folder`, by name.
    pub(crate) fn children(&self, folder: u32) -> &[u32] {
        if folder == NONE {
            return &[];
        }
        &self.children[at(self.first[at(folder)])..at(self.first[at(folder) + 1])]
    }

    pub(crate) fn named(&self, folder: u32, name: &[u8]) -> u32 {
        let all = self.children(folder);
        all.binary_search_by(|item| (*self.item(*item).name).cmp(name))
            .map_or(NONE, |place| all[place])
    }
}

impl Scan {
    /// Adds `item` to `folder`, which was added before it.
    ///
    /// # Errors
    ///
    /// [`InputError::NotAFolder`], [`InputError::ImpossibleName`], [`InputError::TooMany`].
    pub fn add(&mut self, folder: LocalRef, item: LocalItem) -> Result<LocalRef, InputError> {
        let tree = &mut self.tree;
        if tree
            .items
            .get(at(folder.0))
            .is_none_or(|folder| folder.kind != LocalKind::Folder)
        {
            return Err(InputError::NotAFolder);
        }
        if item.name.is_empty()
            || &*item.name == b"."
            || &*item.name == b".."
            || item.name.contains(&b'/')
            || item.name.contains(&0)
        {
            return Err(InputError::ImpossibleName);
        }
        if tree.items.len() >= at(NONE) / 4 {
            return Err(InputError::TooMany);
        }
        let added = index(tree.items.len());
        // What is missing elsewhere may have been moved into a folder that is not entered; into
        // another file system it would have been copied, as something new.
        if item.kind == LocalKind::NotEntered
            && !(item.skipped || tree.skipped[at(folder.0)])
            && item.facts.identity.fs_id == tree.items[0].facts.identity.fs_id
        {
            tree.complete = false;
        }
        tree.skipped
            .push(item.skipped || tree.skipped[at(folder.0)]);
        tree.items.push(item);
        tree.parent.push(folder.0);
        tree.partial.push(false);
        Ok(LocalRef(added))
    }

    /// Says that `folder` was not read completely: it is unreadable, changed while it was read, or
    /// no end was told for it. While any such place is there,
    /// nothing in the whole folder counts as deleted, since it may have been moved there.
    pub fn incomplete(&mut self, folder: LocalRef) {
        if let Some(partial) = self.tree.partial.get_mut(at(folder.0)) {
            *partial = true;
            // What is skipped is not looked at, so nothing can be missing there.
            if !self.tree.skipped[at(folder.0)] {
                self.tree.complete = false;
            }
        }
    }

    /// Says that nothing counts as deleted by this scan, though every folder in it was read: the
    /// disk changed meanwhile, the last cycle of work did not finish, or for any other reason
    /// `absent` of `crates/local` would prove nothing.
    pub fn prove_nothing(&mut self) {
        self.tree.complete = false;
    }

    /// Ends the scan.
    ///
    /// # Errors
    ///
    /// [`InputError::DuplicateName`].
    pub fn finish(self) -> Result<LocalTree, InputError> {
        let mut tree = self.tree;
        let (children, first) = by_folder(
            &tree.parent,
            |_| true,
            |a, b| tree.items[at(a)].name.cmp(&tree.items[at(b)].name),
        );
        if children.windows(2).any(|pair| {
            tree.parent[at(pair[0])] == tree.parent[at(pair[1])]
                && tree.items[at(pair[0])].name == tree.items[at(pair[1])].name
        }) {
            return Err(InputError::DuplicateName);
        }
        tree.children = children;
        tree.first = first;
        Ok(tree)
    }
}
