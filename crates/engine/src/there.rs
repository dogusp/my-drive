//! The drive's side and the base, read from the state database for the planner.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
};

use my_drive_state::{
    Error, Fate, ItemId, ItemKind, ItemState, ResyncKind, SettledTree, Side, Store, SyncRoot,
    UnusableReason,
};
use my_drive_sync::{
    Base, BaseItem, Binding, Existence, Kind, Lately, NameRules, RemoteId, RemoteItem, RemoteKind,
    RemoteTree,
};

use crate::{convert, issues::Group};

/// How many rows are read at a time.
const PAGE: usize = 1000;

/// Something of the drive that the user is told about whatever the plan is.
#[derive(Debug)]
pub(crate) struct Odd {
    pub(crate) id: String,
    pub(crate) path: PathBuf,
    pub(crate) group: Group,
    pub(crate) detail: Option<String>,
}

/// Both of them, from one state of the database.
#[derive(Debug)]
pub(crate) struct There {
    pub(crate) base: Base,
    pub(crate) tree: RemoteTree,
    /// The remote folder's id now.
    pub(crate) root: ItemId,
    pub(crate) resync: Option<ResyncKind>,
    pub(crate) odd: Vec<Odd>,
    /// The folder and the name of each of the drive's folders.
    pub(crate) folders: HashMap<RemoteId, (Option<RemoteId>, String)>,
}

/// Why there is nothing to plan with.
#[derive(Debug)]
pub(crate) enum NotNow {
    /// The change feed has to go on first.
    Feed,
    Database(String),
}

impl From<Error> for NotNow {
    fn from(error: Error) -> Self {
        match error {
            Error::NotSettled | Error::Enumerating => Self::Feed,
            other => Self::Database(other.to_string()),
        }
    }
}

/// How far back the safety limits count, in seconds (`my_drive_sync::Lately`).
const LATELY: i64 = 24 * 60 * 60;

/// Reads them, `now`. `asked` is what the drive said of items its tree has never had.
pub(crate) fn read(
    store: &Store,
    root: &SyncRoot,
    rules: &dyn NameRules,
    asked: &HashMap<String, Existence>,
    now: i64,
) -> Result<There, NotNow> {
    let mut missing_root = false;
    let there = store.tree(root.drive).settled(|tree| {
        let status = tree.settled_status();
        let bound = tree.item(&root.remote_folder)?;
        let top = match bound {
            Some(item)
                if item.state == ItemState::Present && item.kind == Some(ItemKind::Folder) =>
            {
                Some(item)
            }
            _ => tree.root()?,
        };
        let Some(top) = top else {
            missing_root = true;
            return Err(Error::NotSettled);
        };
        let (items, known) = remote_items(tree, &top.id)?;
        let base = base_items(store, root, &known)?;
        let deleted = |side| {
            let files = store.recent_deletions(root.key, side, now.saturating_sub(LATELY));
            files.map(|files| usize::try_from(files).unwrap_or(usize::MAX))
        };
        let lately = Lately {
            local: deleted(Side::Local)?,
            remote: deleted(Side::Remote)?,
        };
        Ok((status, top.id, items, base, lately))
    });
    if missing_root {
        tracing::warn!("the drive has no top folder");
    }
    let (status, top, (items, mut odd), base, lately) = there?;
    let input = |error: my_drive_sync::InputError| NotNow::Database(error.to_string());
    let base = Base::new(
        Binding {
            remote_root: convert::remote_id(&root.remote_folder),
            local_root: convert::identity(convert::root_record(root).identity),
        },
        base,
    )
    .map_err(input)?
    .deleted_lately(lately);
    let items = complete(items, &base, asked);
    odd.extend(served_otherwise(&base));
    let folders = items
        .iter()
        .filter(|item| item.kind == RemoteKind::Folder)
        .map(|item| (item.id.clone(), (item.parent.clone(), item.name.clone())))
        .collect();
    let tree = RemoteTree::new(&convert::remote_id(&top), items, rules).map_err(input)?;
    Ok(There {
        base,
        tree,
        root: top,
        resync: status.resync,
        odd,
        folders,
    })
}

type Items = (Vec<RemoteItem>, Vec<Odd>);

/// The drive's items, and every id that can be a folder's.
fn remote_items(tree: &SettledTree<'_>, top: &ItemId) -> Result<(Items, Vec<ItemId>), Error> {
    let excluded: HashSet<ItemId> = tree.exclusions()?.into_iter().collect();
    let (mut items, mut odd, mut folders) = (Vec::new(), Vec::new(), vec![top.clone()]);
    let mut after: Option<ItemId> = None;
    loop {
        let page = tree.items(after.as_ref(), PAGE)?;
        let is_last = page.len() < PAGE;
        after = page.last().map(|item| item.id.clone());
        for item in page {
            if item.kind != Some(ItemKind::File) {
                folders.push(item.id.clone());
            }
            if item.id == *top || item.kind == Some(ItemKind::Root) {
                continue;
            }
            let existence = match (item.state, item.kind) {
                (ItemState::Present, Some(ItemKind::Unusable(reason))) => {
                    odd.push(unusable(&item, reason));
                    Existence::Waiting
                }
                (ItemState::Present, kind) => {
                    if !matches!(kind, Some(ItemKind::Folder | ItemKind::File)) {
                        odd.push(Odd {
                            id: item.id.as_str().to_owned(),
                            path: item.name.clone().unwrap_or_default().into(),
                            group: Group::NotSupported,
                            detail: None,
                        });
                    }
                    Existence::Present
                }
                // What is gone is asked for one by one.
                _ => match tree.fate(&item.id)? {
                    Fate::Gone(_) => Existence::Deleted,
                    Fate::Ask(_) => Existence::Unlisted,
                    Fate::Present(_) | Fate::Wait(_) | Fate::Unknown => Existence::Waiting,
                },
            };
            let is_excluded = excluded.contains(&item.id);
            items.push(convert::remote_item(&item, existence, is_excluded));
        }
        if is_last {
            return Ok(((items, odd), folders));
        }
    }
}

fn unusable(item: &my_drive_state::RemoteItem, reason: UnusableReason) -> Odd {
    let (group, detail) = match reason {
        UnusableReason::Name => (
            Group::RenameThere,
            "This name cannot be used on this computer.",
        ),
        UnusableReason::OtherDrive => (Group::NoPlace, "Its folder is on another drive."),
        _ => (
            Group::NoPlace,
            "OneDrive does not say which folder it is in.",
        ),
    };
    Odd {
        id: item.id.as_str().to_owned(),
        path: item.name.clone().unwrap_or_default().into(),
        group,
        detail: Some(detail.to_owned()),
    }
}

/// Everything the base has. There is no list of it all, so it is read folder by folder: from every
/// id a folder of the drive ever had, for a base item may be in one that is not in the base itself.
fn base_items(store: &Store, root: &SyncRoot, folders: &[ItemId]) -> Result<Vec<BaseItem>, Error> {
    let mut items = Vec::new();
    let mut seen: HashSet<ItemId> = HashSet::new();
    let mut todo: Vec<ItemId> = folders.to_vec();
    todo.push(root.remote_folder.clone());
    while let Some(folder) = todo.pop() {
        if !seen.insert(folder.clone()) {
            continue;
        }
        for item in store.base_children(root.key, &folder)? {
            if item.kind == my_drive_state::BaseKind::Folder {
                todo.push(item.id.clone());
            }
            items.push(convert::base_item(&item));
        }
    }
    Ok(items)
}

/// Adds what the drive said of items that are in the base and that its tree has never had.
fn complete(
    mut items: Vec<RemoteItem>,
    base: &Base,
    asked: &HashMap<String, Existence>,
) -> Vec<RemoteItem> {
    if asked.is_empty() {
        return items;
    }
    let known: HashSet<&str> = items.iter().map(|item| item.id.as_str()).collect();
    let more: Vec<RemoteItem> = base
        .items()
        .iter()
        .filter(|item| !known.contains(item.id.as_str()))
        .filter_map(|item| {
            Some(RemoteItem {
                id: item.id.clone(),
                parent: Some(item.parent.clone()),
                name: item.name.clone(),
                kind: match item.kind {
                    Kind::Folder => RemoteKind::Folder,
                    Kind::File => RemoteKind::File,
                },
                size: None,
                hash: None,
                etag: None,
                ctag: None,
                existence: *asked.get(item.id.as_str())?,
                excluded: false,
                skipped: false,
            })
        })
        .collect();
    items.extend(more);
    items
}

/// The files whose content here is not what the drive describes, because it sends another.
fn served_otherwise(base: &Base) -> Vec<Odd> {
    base.items()
        .iter()
        .filter(|item| match (&item.hash, &item.local_hash) {
            (Some(there), Some(here)) => there != here,
            _ => false,
        })
        .map(|item| {
            let is_photo = item
                .name
                .rsplit_once('.')
                .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("heic"));
            Odd {
                id: item.id.as_str().to_owned(),
                path: base_path(base, &item.id),
                group: if is_photo {
                    Group::LivePhoto
                } else {
                    Group::AsServed
                },
                detail: None,
            }
        })
        .collect()
}

/// Where the base has `id`, relative to the sync folder.
pub(crate) fn base_path(base: &Base, id: &RemoteId) -> PathBuf {
    let items = base.items();
    let mut names = Vec::new();
    let mut at = id;
    while let Ok(place) = items.binary_search_by(|item| item.id.cmp(at)) {
        names.push(items[place].name.as_str());
        at = &items[place].parent;
        // The base has no loops; were there one, the path would be too long to be true.
        if names.len() > items.len() {
            break;
        }
    }
    names.iter().rev().collect()
}
