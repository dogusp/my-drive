//! The interface's calls about an account's folder tree: one level at a time, totals, the
//! excluded folders and what cannot be synced (ARCHITECTURE §4, "The folder tree in M2").

use std::sync::Arc;

use my_drive_ipc::{
    DaemonError,
    types::{
        FindResult, FolderContents, FolderTreeStatus, FolderTreeSummary, FoundFolder,
        RemoteFolderPage, RemoteSubfolder, Selection, UnusableItem, UnusableItemPage,
        UnusableReason,
    },
};
use my_drive_state::{
    Contents, DriveId, HeldReason, ItemId, ItemKind, Lookup, UnusableReason as StateReason,
};

use crate::{
    Running, shared,
    tree::{AccountTree, Figures, TreeError},
};

/// The most bytes of names one page of unusable items gives: their paths can be thousands of
/// levels deep. At least one item is always given.
const PAGE_BYTES: usize = 4 * 1024 * 1024;

/// An account's tree, open.
struct Opened {
    tree: Arc<AccountTree>,
    drive: DriveId,
}

fn contents(contents: Contents) -> FolderContents {
    FolderContents {
        folders: contents.folders,
        files: contents.files,
        bytes: contents.bytes,
    }
}

fn item_id(id: &str) -> Result<ItemId, DaemonError> {
    ItemId::new(id)
        .map_err(|_| DaemonError::UnknownFolder("the drive has no folder with this id".to_owned()))
}

fn size(limit: u32) -> usize {
    usize::try_from(limit).unwrap_or(usize::MAX)
}

fn reason(reason: HeldReason) -> UnusableReason {
    match reason {
        HeldReason::Unusable(StateReason::Name) => UnusableReason::Name,
        HeldReason::Unusable(StateReason::OtherDrive) => UnusableReason::OtherDrive,
        HeldReason::Unusable(_) => UnusableReason::Folder,
        HeldReason::FolderGone | HeldReason::FolderUnknown => UnusableReason::FolderMissing,
        HeldReason::Loop => UnusableReason::Loop,
        HeldReason::TooDeep => UnusableReason::TooDeep,
        _ => UnusableReason::Unknown,
    }
}

impl Running {
    /// The account's tree, its database open.
    async fn opened(&self, account: &str) -> Result<Opened, DaemonError> {
        let tree = self.visible(account, |live| Arc::clone(&live.tree))?;
        tree.open(&self.shared, account)
            .await
            .map_err(TreeError::reply)?;
        let drive = self.visible(account, |live| live.record.identity.drive_id().to_owned())?;
        let drive =
            DriveId::new(&drive).map_err(|error| TreeError::Local(error.to_string()).reply())?;
        Ok(Opened { tree, drive })
    }

    pub(crate) fn folder_tree_status(
        &self,
        account: &str,
    ) -> Result<FolderTreeStatus, DaemonError> {
        self.visible(account, shared::Live::tree_status)
    }

    pub(crate) async fn folder_tree_summary(
        &self,
        account: &str,
    ) -> Result<FolderTreeSummary, DaemonError> {
        let opened = self.opened(account).await?;
        let Some(figures) = opened.outline().await? else {
            return Ok(FolderTreeSummary::default());
        };
        // Until the tree is settled again, which can take hours, nobody knows what is kept now.
        let kept = |figure: u64| (!figures.old_selection).then_some(figure);
        let outline = figures.outline;
        let summary = outline.summary();
        Ok(FolderTreeSummary {
            folders: Some(summary.folders),
            kept_folders: kept(summary.kept_folders),
            files: Some(summary.files),
            kept_files: kept(summary.kept_files),
            bytes: Some(summary.bytes),
            kept_bytes: kept(summary.kept_bytes),
            unusable: Some(outline.held_back().len().try_into().unwrap_or(u64::MAX)),
            revision: Some(outline.revision()),
        })
    }

    pub(crate) async fn list_remote_folders(
        &self,
        account: &str,
        folder: Option<&str>,
        after: Option<(String, String)>,
        limit: u32,
    ) -> Result<RemoteFolderPage, DaemonError> {
        let folder = folder.map(item_id).transpose()?;
        let opened = self.opened(account).await?;
        let level = opened
            .tree
            .level(opened.drive.clone(), folder, after, size(limit))
            .await
            .map_err(TreeError::reply)?
            .ok_or_else(|| TreeError::NotReady.reply())?;
        let listing = &level.listing;
        let mut page = RemoteFolderPage {
            id: level.folder.as_str().to_owned(),
            path: listing.path.clone(),
            excluded: level.excluded,
            files: listing.files,
            file_bytes: listing.file_bytes,
            contents: None,
            subfolders: listing.subfolders[level.range.clone()]
                .iter()
                .map(|subfolder| RemoteSubfolder {
                    excluded: level.excluded || level.exclusions.contains(&subfolder.id),
                    id: subfolder.id.as_str().to_owned(),
                    name: subfolder.name.clone(),
                    has_subfolders: subfolder.has_subfolders,
                    contents: None,
                })
                .collect(),
            more: level.range.end < listing.subfolders.len(),
        };
        // What a folder holds does not depend on the choice of folders.
        if let Some(Figures { outline, .. }) = opened.outline().await? {
            let below = |id: &str| {
                ItemId::new(id)
                    .ok()
                    .and_then(|id| outline.contents(&id))
                    .map(contents)
            };
            page.contents = below(&page.id);
            for subfolder in &mut page.subfolders {
                subfolder.contents = below(&subfolder.id);
            }
        }
        Ok(page)
    }

    pub(crate) async fn find_remote_folder(
        &self,
        account: &str,
        path: Vec<String>,
    ) -> Result<FoundFolder, DaemonError> {
        let opened = self.opened(account).await?;
        let found = opened
            .tree
            .read(opened.drive, move |tree| {
                if tree.root()?.is_none() {
                    return Ok(None);
                }
                tree.lookup_any_case(&path).map(Some)
            })
            .await
            .map_err(TreeError::reply)?
            .ok_or_else(|| TreeError::NotReady.reply())?;
        let (result, id) = match found {
            Lookup::Found(item) if matches!(item.kind, Some(ItemKind::Folder | ItemKind::Root)) => {
                (FindResult::Found, Some(item.id.as_str().to_owned()))
            }
            Lookup::Found(_) => (FindResult::NotAFolder, None),
            Lookup::NotFound => (FindResult::NotFound, None),
            Lookup::Ambiguous(_) => (FindResult::Ambiguous, None),
        };
        Ok(FoundFolder { result, id })
    }

    pub(crate) async fn list_unusable_items(
        &self,
        account: &str,
        after: Option<&str>,
        limit: u32,
    ) -> Result<UnusableItemPage, DaemonError> {
        let after = after.map(item_id).transpose()?;
        let opened = self.opened(account).await?;
        let Some(Figures { outline, .. }) = opened.outline().await? else {
            return Err(TreeError::NotReady.reply());
        };
        let held = outline.held_back();
        let from = after.map_or(0, |after| held.partition_point(|entry| entry.id <= after));
        let entries: Vec<_> = held[from..].iter().take(size(limit)).cloned().collect();
        let left = held.len() - from;
        let items = opened
            .tree
            .read(opened.drive, move |tree| {
                let mut items = Vec::with_capacity(entries.len());
                let mut bytes = 0_usize;
                for entry in entries {
                    let described = tree.describe(&entry)?;
                    let name = described.item.and_then(|item| item.name);
                    bytes += name.as_ref().map_or(0, String::len);
                    bytes += described
                        .parent_path
                        .iter()
                        .flatten()
                        .map(String::len)
                        .sum::<usize>();
                    if bytes > PAGE_BYTES && !items.is_empty() {
                        break;
                    }
                    items.push(UnusableItem {
                        id: entry.id.as_str().to_owned(),
                        name,
                        parent_path: described.parent_path,
                        reason: reason(entry.reason),
                        below: entry.below,
                    });
                }
                Ok(items)
            })
            .await
            .map_err(TreeError::reply)?;
        Ok(UnusableItemPage {
            more: items.len() < left,
            items,
        })
    }

    #[expect(
        clippy::redundant_closure_for_method_calls,
        reason = "the method's path is for one lifetime of the tree, the closure for any: only it compiles"
    )]
    pub(crate) async fn selection(&self, account: &str) -> Result<Selection, DaemonError> {
        let opened = self.opened(account).await?;
        let excluded = opened
            .tree
            .read(opened.drive, |tree| tree.exclusions())
            .await;
        match excluded {
            Ok(excluded) => Ok(Selection {
                excluded: excluded.iter().map(|id| id.as_str().to_owned()).collect(),
            }),
            // Nothing of the drive is known, so nothing of it is excluded.
            Err(TreeError::NotReady) => Ok(Selection::default()),
            Err(error) => Err(error.reply()),
        }
    }

    pub(crate) async fn set_selection(
        &self,
        account: &str,
        excluded: &[String],
    ) -> Result<(), DaemonError> {
        let folders = excluded
            .iter()
            .map(|id| item_id(id))
            .collect::<Result<Vec<_>, _>>()?;
        let opened = self.opened(account).await?;
        opened
            .tree
            .exclude(&self.shared, account, opened.drive, folders)
            .await
            .map_err(TreeError::reply)
    }

    pub(crate) async fn dismiss_tree_notice(&self, account: &str) -> Result<(), DaemonError> {
        let notice = self.visible(account, |live| live.record.tree_notice)?;
        if notice.is_none() {
            return Ok(());
        }
        self.shared.update(account, |live| {
            // Not one that came up since: nobody has seen it.
            live.record.tree_notice.take_if(|now| Some(*now) == notice);
        });
        if let Err(error) = self.shared.persist().await {
            self.shared.update(account, |live| {
                // Unless something new happened meanwhile.
                live.record.tree_notice = live.record.tree_notice.or(notice);
            });
            return Err(DaemonError::Failed(format!(
                "cannot write the account file: {}",
                my_drive_log::chain(&error)
            )));
        }
        Ok(())
    }
}

impl Opened {
    async fn outline(&self) -> Result<Option<Figures>, DaemonError> {
        self.tree
            .outline(self.drive.clone())
            .await
            .map_err(TreeError::reply)
    }
}
