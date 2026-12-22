//! What is in the sync folder: a scan of `crates/local` gathered, and made into the planner's
//! [`LocalTree`].

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::ControlFlow,
    os::unix::ffi::OsStrExt as _,
    path::PathBuf,
    time::Duration,
};

use my_drive_local::{
    Error, FileState, FolderState, Identity, Item, Name, Reading, RelPath, ScanEvent, ScanOptions,
    Scanned, SkipReason, SyncRoot, TempName,
};
use my_drive_sync::{
    Hash, InputError, LocalFacts, LocalHash, LocalItem, LocalKind, LocalRef, LocalTree, Timestamp,
};

use crate::convert;

/// Who is there cannot be told: no item of a base is this one.
const NOBODY: LocalFacts = LocalFacts {
    identity: my_drive_sync::Identity {
        fs_id: 0,
        inode: 0,
        birth: None,
    },
    size: 0,
    mtime: Timestamp { sec: 0, nsec: 0 },
};

#[derive(Debug)]
enum Entry {
    File(FileState),
    Skipped(SkipReason),
    Unreadable,
}

#[derive(Debug)]
struct Folder {
    state: FolderState,
    entries: Vec<(Name, Entry)>,
    is_read: bool,
}

/// Which files programs have open for writing, as the watcher says.
#[derive(Debug, Clone)]
pub(crate) struct OpenFiles {
    /// Those known.
    pub(crate) paths: HashSet<PathBuf>,
    /// There may be others: a file changed within this time is taken for one.
    pub(crate) recent: Option<Duration>,
}

/// The hash of each file that was read, as it was then.
pub(crate) type Hashes = HashMap<Identity, (FileState, String)>;

/// What a scan found.
#[derive(Debug)]
pub(crate) struct Found {
    folders: BTreeMap<RelPath, Folder>,
    /// Folders not certain to be complete.
    pub(crate) unsettled: HashSet<RelPath>,
    pub(crate) scanned: Scanned,
}

/// An entry of the planner's tree, as it is on the disk.
#[derive(Debug, Clone)]
pub(crate) struct Place {
    pub(crate) folder: LocalRef,
    pub(crate) name: Name,
    pub(crate) item: Option<Item>,
}

/// The planner's tree with what each entry of it is.
#[derive(Debug)]
pub(crate) struct Here {
    pub(crate) tree: LocalTree,
    /// By entry; the sync folder itself is not in it.
    pub(crate) places: HashMap<LocalRef, Place>,
    /// Some file counts as open only because it is recent: look again in this time.
    pub(crate) look_again: bool,
}

/// Reads the whole folder. `stopped` is asked between two items.
pub(crate) fn scan(root: &SyncRoot, stopped: &dyn Fn() -> bool) -> Result<Found, Error> {
    let mut folders = BTreeMap::new();
    let mut sink = |event: ScanEvent<'_>| {
        if stopped() {
            return ControlFlow::Break(());
        }
        take(&mut folders, event);
        ControlFlow::Continue(())
    };
    let mut scanned = root.scan(&RelPath::root(), ScanOptions::default(), &mut sink)?;
    if !scanned.is_settled() {
        scanned = root.scan_again(scanned, ScanOptions::default(), &mut sink)?;
    }
    let unsettled = scanned.changed_since().iter().cloned().collect();
    Ok(Found {
        folders,
        unsettled,
        scanned,
    })
}

fn take(folders: &mut BTreeMap<RelPath, Folder>, event: ScanEvent<'_>) {
    let (folder, name, entry) = match event {
        ScanEvent::Folder { path, state } => {
            folders.insert(
                path.clone(),
                Folder {
                    state,
                    entries: Vec::new(),
                    is_read: false,
                },
            );
            return;
        }
        ScanEvent::FolderEnd { path, reading } => {
            if let Some(folder) = folders.get_mut(path) {
                folder.is_read = reading == Reading::Complete;
            }
            return;
        }
        ScanEvent::Again { path } => {
            if let Some(folder) = folders.get_mut(path) {
                folder.entries.clear();
                folder.is_read = false;
            }
            return;
        }
        ScanEvent::NoLonger { path } => {
            let below: Vec<RelPath> = folders
                .range(path.clone()..)
                .map(|(folder, _)| folder)
                .take_while(|folder| {
                    folder
                        .as_path()
                        .as_os_str()
                        .as_bytes()
                        .starts_with(path.as_path().as_os_str().as_bytes())
                })
                .filter(|folder| folder.as_path().starts_with(path.as_path()))
                .cloned()
                .collect();
            for folder in below {
                folders.remove(&folder);
            }
            return;
        }
        ScanEvent::File {
            folder,
            name,
            state,
        } => (folder, name, Entry::File(state)),
        ScanEvent::Skipped {
            folder,
            name,
            reason,
        } => (folder, name, Entry::Skipped(reason)),
        ScanEvent::Unreadable { folder, name, .. } => (folder, name, Entry::Unreadable),
        _ => return,
    };
    if let Some(folder) = folders.get_mut(folder) {
        folder.entries.push((name.clone(), entry));
    }
}

impl Found {
    /// Whether what it does not tell is not there.
    pub(crate) fn is_whole(&self) -> bool {
        self.scanned.is_settled() && self.scanned.summary().is_complete()
    }

    /// Our temporary files, and the folder each is in.
    pub(crate) fn temporaries(&self) -> HashMap<TempName, RelPath> {
        self.folders
            .iter()
            .flat_map(|(path, folder)| {
                folder.entries.iter().filter_map(|(name, entry)| {
                    let is_ours = matches!(entry, Entry::Skipped(SkipReason::Temporary));
                    let name = TempName::from_name(name).filter(|_| is_ours)?;
                    Some((name, path.clone()))
                })
            })
            .collect()
    }

    /// Everyone who is there.
    pub(crate) fn identities(&self) -> HashSet<my_drive_sync::Identity> {
        let folders = self.folders.values().map(|folder| folder.state.identity);
        let files = self.folders.values().flat_map(|folder| {
            folder.entries.iter().filter_map(|(_, entry)| match entry {
                Entry::File(state) => Some(state.identity),
                _ => None,
            })
        });
        folders.chain(files).map(convert::identity).collect()
    }

    /// The planner's tree of it. `now` is what a file changed a moment ago is compared with.
    pub(crate) fn tree(
        &self,
        hashes: &Hashes,
        unreadable: &HashSet<Identity>,
        open: &OpenFiles,
        now: i64,
    ) -> Result<Here, InputError> {
        let root = self
            .folders
            .get(&RelPath::root())
            .ok_or(InputError::NotAFolder)?;
        let mut scan = LocalTree::scan(convert::identity(root.state.identity));
        let mut places = HashMap::new();
        let mut refs: HashMap<&RelPath, LocalRef> = HashMap::new();
        let mut look_again = false;
        // A folder's path sorts before those of what is in it.
        for (path, folder) in &self.folders {
            let place = match path.split() {
                None => LocalRef::ROOT,
                Some((above, name)) => {
                    let above = *refs.get(&above).ok_or(InputError::NotAFolder)?;
                    let added = scan.add(
                        above,
                        LocalItem {
                            name: name.as_os_str().as_bytes().into(),
                            kind: LocalKind::Folder,
                            facts: LocalFacts {
                                identity: convert::identity(folder.state.identity),
                                ..NOBODY
                            },
                            hash: LocalHash::Unknown,
                            skipped: false,
                        },
                    )?;
                    let item = Some(Item::Folder(folder.state));
                    places.insert(
                        added,
                        Place {
                            folder: above,
                            name,
                            item,
                        },
                    );
                    added
                }
            };
            refs.insert(path, place);
            if !folder.is_read || self.unsettled.contains(path) {
                scan.incomplete(place);
            }
            for (name, entry) in &folder.entries {
                let is_open = |state: &FileState| {
                    if open.paths.contains(path.join(name).as_path()) {
                        return true;
                    }
                    let recent = open.recent.is_some_and(|recent| {
                        let age = now.saturating_sub(state.mtime.sec());
                        u64::try_from(age).is_ok_and(|age| age < recent.as_secs())
                    });
                    look_again |= recent;
                    recent
                };
                let item = local_item(name, entry, hashes, unreadable, is_open);
                if matches!(
                    entry,
                    Entry::Unreadable | Entry::Skipped(SkipReason::PathTooLong)
                ) {
                    scan.incomplete(place);
                }
                let added = scan.add(place, item)?;
                places.insert(
                    added,
                    Place {
                        folder: place,
                        name: name.clone(),
                        item: match entry {
                            Entry::File(state) => Some(Item::File(*state)),
                            _ => None,
                        },
                    },
                );
            }
        }
        Ok(Here {
            tree: scan.finish()?,
            places,
            look_again,
        })
    }
}

fn local_item(
    name: &Name,
    entry: &Entry,
    hashes: &Hashes,
    unreadable: &HashSet<Identity>,
    is_open: impl FnOnce(&FileState) -> bool,
) -> LocalItem {
    let (kind, facts, hash, skipped) = match entry {
        Entry::File(state) => {
            let hash = match hashes.get(&state.identity) {
                Some((then, hash)) if state.is_untouched(then) => LocalHash::Known(Hash::new(hash)),
                _ if unreadable.contains(&state.identity) => LocalHash::Unreadable,
                _ if is_open(state) => LocalHash::Open,
                _ => LocalHash::Unknown,
            };
            (LocalKind::File, convert::file_facts(state), hash, false)
        }
        Entry::Unreadable => (LocalKind::File, NOBODY, LocalHash::Unreadable, false),
        Entry::Skipped(reason) => {
            let (kind, skipped) = match reason {
                SkipReason::Link => (LocalKind::Link, false),
                SkipReason::Special => (LocalKind::Special, false),
                SkipReason::Temporary | SkipReason::Marker => (LocalKind::File, true),
                _ => (LocalKind::NotEntered, false),
            };
            (kind, NOBODY, LocalHash::Unknown, skipped)
        }
    };
    LocalItem {
        name: name.as_os_str().as_bytes().into(),
        kind,
        facts,
        hash,
        skipped,
    }
}

impl Here {
    /// The path of `entry` relative to the sync folder, as it was scanned.
    pub(crate) fn path(&self, entry: LocalRef) -> PathBuf {
        let mut names = Vec::new();
        let mut at = entry;
        while let Some(place) = self.places.get(&at) {
            names.push(place.name.as_os_str());
            at = place.folder;
        }
        names.iter().rev().collect()
    }
}
