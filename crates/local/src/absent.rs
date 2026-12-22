//! What a scan proves, and the only way to conclude that something is gone.

use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
};

use crate::{
    error::Error,
    item::{Brief, Identity, Item},
    name::{RelPath, TempName},
    root::{RootId, RootProblem, SyncRoot},
    scan::ScanSummary,
    steps::step,
    write::TempRecord,
};

/// Who an item is, in 8 bytes: a scan keeps one for each item it told. Two items with the same one
/// would only keep a deletion back, never cause one. The file system's id is left out: a scan never
/// leaves it.
pub(crate) fn key(identity: &Identity) -> u64 {
    let mut hasher = DefaultHasher::new();
    (identity.inode, identity.birth).hash(&mut hasher);
    hasher.finish()
}

/// A folder a scan has read, with what it told of what is directly in it.
#[derive(Debug)]
pub(crate) struct Folder {
    /// As it was before it was read.
    pub(crate) stat: Brief,
    /// Who it is.
    pub(crate) key: u64,
    /// It changed while it was read.
    pub(crate) is_changed: bool,
    pub(crate) told: Told,
    /// Which reading of the scan this was: 0 for the first, then one more for each that went on.
    pub(crate) pass: u32,
}

/// What was told of what is directly in a folder; its subfolders that were read have their own.
#[derive(Debug, Default)]
pub(crate) struct Told {
    pub(crate) files: u64,
    pub(crate) skipped: u64,
    pub(crate) unreadable: u64,
    pub(crate) too_deep: u64,
    /// Who its items are ([`key`]).
    pub(crate) keys: Vec<u64>,
    pub(crate) temporaries: Vec<TempName>,
}

/// A finished scan.
#[derive(Debug)]
pub struct Scanned {
    pub(crate) start: RelPath,
    pub(crate) folders: BTreeMap<RelPath, Folder>,
    /// Those that changed after they were read.
    pub(crate) moved: Vec<RelPath>,
    pub(crate) pass: u32,
    summary: ScanSummary,
    /// The root it was of.
    pub(crate) root: Option<RootId>,
    /// Whether it was of the whole root, which was there when it began.
    pub(crate) is_whole: bool,
    #[cfg(any(test, feature = "testing"))]
    pub(crate) most_held: usize,
}

/// Something the base has and a scan did not tell at its path: nothing is there, or another item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// Its path in the base.
    pub path: RelPath,
    /// Its identity in the base.
    pub identity: Identity,
    /// How many other paths of the base the scan told with this same identity: the file's other
    /// hard links, still where they were. Nearly always 0. When the scan told the identity more
    /// often than that, the item was moved, and is not absent.
    pub links_left: usize,
}

/// An item of the base that is certainly not in the root any more: the item with its identity is not
/// at its path, and the scan met it nowhere. Deleting anything on the provider's side because it is
/// gone here requires one; only [`SyncRoot::absent`] makes it.
///
/// **It is not an order to delete.** Another item may be at the path ([`instead`](Self::instead)),
/// and what that means only the planner can say. A folder in the place of a file is a deletion and a
/// new folder. A file in the place of a file is nearly always an edit: most editors save by renaming
/// a new file, with a new identity, over the old one. Whoever acts on this looks at `instead` first,
/// and deletes nothing where a file has taken a file's place unless the plan says so for that very
/// file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Absent {
    path: RelPath,
    identity: Identity,
    instead: Option<Item>,
    root: RootId,
}

/// What is at the path of an item of the base.
enum AtPlace {
    /// The item itself, or nobody can say.
    Unclear,
    Nothing,
    /// Certainly another file or folder.
    Other(Item),
}

impl AtPlace {
    /// What is there instead of the item.
    fn instead(&self) -> Option<&Item> {
        match self {
            Self::Other(item) => Some(item),
            Self::Unclear | Self::Nothing => None,
        }
    }
}

impl Absent {
    /// The path it had.
    #[must_use]
    pub fn path(&self) -> &RelPath {
        &self.path
    }

    /// Who it was.
    #[must_use]
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// The file or folder that is at its path now; `None` when nothing is.
    #[must_use]
    pub fn instead(&self) -> Option<&Item> {
        self.instead.as_ref()
    }
}

/// Why nothing at all counts as absent.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NoAbsence {
    /// The scan was not of the whole root: what is missing in one folder may be in another.
    #[error("only a part of the sync folder was scanned")]
    Partial,
    /// Something changed while it was scanned: an item may have moved past the scan. Go on with
    /// [`SyncRoot::scan_again`].
    #[error("the sync folder changed while it was scanned")]
    Unsettled,
    /// Something could not be read, or is too deep to be: what is missing may have been moved into
    /// it.
    #[error("a part of the sync folder could not be read")]
    Unread,
    /// The last cycle of work did not finish ([`SyncRoot::is_unfinished`]): what is missing may
    /// have been synced after this copy of the disk was made. It is brought back, not deleted.
    #[error("the last cycle of work did not finish")]
    Unfinished,
    /// The root is not there, or not itself.
    #[error(transparent)]
    Root(#[from] RootProblem),
}

impl Scanned {
    /// A scan of `folders`, of which those in `moved` changed since.
    pub(crate) fn new(
        start: RelPath,
        folders: BTreeMap<RelPath, Folder>,
        moved: Vec<RelPath>,
        pass: u32,
    ) -> Self {
        let mut summary = ScanSummary {
            // The one it began at is not counted.
            folders: (folders.len() as u64).saturating_sub(1),
            ..ScanSummary::default()
        };
        for folder in folders.values() {
            summary.files += folder.told.files;
            summary.skipped += folder.told.skipped;
            summary.unreadable += folder.told.unreadable;
            summary.too_deep += folder.told.too_deep;
            summary.changed += u64::from(folder.is_changed);
        }
        Self {
            start,
            folders,
            moved,
            pass,
            summary,
            root: None,
            is_whole: false,
            #[cfg(any(test, feature = "testing"))]
            most_held: 0,
        }
    }

    /// How much was found.
    #[must_use]
    pub fn summary(&self) -> ScanSummary {
        self.summary
    }

    /// The folders that changed between their own reading and the end of the scan: what was told
    /// of them is outdated, and an item may have moved into one unseen.
    /// [`SyncRoot::scan_again`] reads them again.
    #[must_use]
    pub fn changed_since(&self) -> &[RelPath] {
        &self.moved
    }

    /// Whether there was a moment at which the disk was as the scan told it (but for what it could
    /// not read, and said so).
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.moved.is_empty() && self.summary.changed == 0
    }

    /// The most names of subfolders held at one time.
    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn most_held(&self) -> usize {
        self.most_held
    }

    /// Whether `record`, for which [`recover`](SyncRoot::recover) found nothing, can be forgotten:
    /// the whole root was read, to the last folder, and its temporary name is nowhere in it.
    #[must_use]
    pub fn closes(&self, record: &TempRecord) -> bool {
        self.is_whole
            && self.is_settled()
            && self.summary.is_complete()
            && !self
                .folders
                .values()
                .any(|folder| folder.told.temporaries.contains(&record.name))
    }

    /// The keys of everything that was told, sorted; of an item with several names, each time.
    fn keys(&self) -> Vec<u64> {
        let mut keys: Vec<u64> = self
            .folders
            .values()
            .flat_map(|folder| folder.told.keys.iter().copied().chain([folder.key]))
            .collect();
        keys.sort_unstable();
        keys
    }
}

impl SyncRoot {
    /// Which of `items`, items of the base that `scanned` did not tell at their paths, are gone.
    /// One is left out when it is there after all, when the scan told the same item elsewhere (it
    /// was moved, not deleted), and when what is at its path cannot be told from it: that cannot be
    /// looked at, or has the same inode number where a birth time is not known on both sides. It
    /// is left out too when a link or a special file is there: the user may have the content
    /// elsewhere and still see it here. Another file or folder at the path is no obstacle, and is
    /// told ([`Absent::instead`]).
    ///
    /// The proof is of one moment. Right before the deletion it leads to, ask
    /// [`still_absent`](Self::still_absent).
    ///
    /// # Errors
    ///
    /// [`NoAbsence`]: none of them counts as absent.
    pub fn absent(
        &self,
        scanned: &Scanned,
        items: impl IntoIterator<Item = Missing>,
    ) -> Result<Vec<Absent>, NoAbsence> {
        let root = self.record().id;
        if !scanned.is_whole || scanned.root != Some(root) {
            // Also when the root was not there when the scan began: this says why.
            self.still_there()?;
            return Err(NoAbsence::Partial);
        }
        if self.is_unfinished() {
            return Err(NoAbsence::Unfinished);
        }
        if !scanned.is_settled() {
            return Err(NoAbsence::Unsettled);
        }
        if !scanned.summary.is_complete() {
            return Err(NoAbsence::Unread);
        }
        let told = scanned.keys();
        let mut absent = Vec::new();
        for item in items {
            let key = key(&item.identity);
            let first = told.partition_point(|told| *told < key);
            let times = told[first..].partition_point(|told| *told == key);
            // The last look also finds what a damaged folder kept from the scan without an error.
            if times > item.links_left {
                continue;
            }
            let place = self.at_place_of(&item.path, &item.identity);
            if matches!(place, AtPlace::Unclear) {
                continue;
            }
            absent.push(Absent {
                instead: place.instead().copied(),
                path: item.path,
                identity: item.identity,
                root,
            });
        }
        step("look at the sync folder again").map_err(RootProblem::from)?;
        self.still_there()?;
        Ok(absent)
    }

    /// Looks once more, right before `absent` leads to a deletion: whether the item is still not at
    /// its path, and what is there instead is still the same, or still nothing. A file that was
    /// saved there meanwhile makes it `false`: plan again.
    ///
    /// # Errors
    ///
    /// A [`RootProblem`]: nothing counts as deleted.
    pub fn still_absent(&self, absent: &Absent) -> Result<bool, RootProblem> {
        let place = self.at_place_of(&absent.path, &absent.identity);
        let is_same = absent.root == self.record().id
            && !matches!(place, AtPlace::Unclear)
            && place.instead().map(Item::identity) == absent.instead().map(Item::identity);
        self.still_there()?;
        Ok(is_same)
    }

    /// What is at `path`, where the item `identity` was.
    fn at_place_of(&self, path: &RelPath, identity: &Identity) -> AtPlace {
        match self.look(path) {
            Ok(None) => AtPlace::Nothing,
            Ok(Some(item @ (Item::File(_) | Item::Folder(_)))) => {
                let here = item.identity();
                let is_other = here.inode != identity.inode
                    || here
                        .birth
                        .zip(identity.birth)
                        .is_some_and(|(here, then)| here != then);
                if is_other {
                    AtPlace::Other(item)
                } else {
                    AtPlace::Unclear
                }
            }
            Err(Error::NotAFolder) if self.is_below_a_file(path) => AtPlace::Nothing,
            _ => AtPlace::Unclear,
        }
    }

    /// Whether a file has the name of a folder on the way to `path`, or nothing has by now. Where a
    /// link has a folder's place, the user has the content elsewhere and still sees it here.
    fn is_below_a_file(&self, path: &RelPath) -> bool {
        let mut above = RelPath::root();
        for name in path.names() {
            above = above.join(&name);
            match self.look(&above) {
                Ok(Some(Item::Folder(_))) => {}
                Ok(None | Some(Item::File(_))) => return true,
                _ => return false,
            }
        }
        false
    }
}
