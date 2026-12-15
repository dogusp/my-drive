//! Reading a drive's remote tree: items by id and by path, a folder's subfolders with what
//! they hold (the tree selective sync shows), the whole tree's summary, and the selective-sync
//! exclusions.
//!
//! The tree is read as the provider last described it. Within a change sequence a child may
//! arrive before its parent and a move may briefly close a loop, so every walk is bounded and
//! takes only items joined to the root through present folders ("reachable"); anything else
//! has no path and no place in a listing until the provider's later pages put it back.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior};

use crate::{
    error::{Error, from_sqlite},
    ids::ItemId,
    model::{ItemKind, ItemState, RemoteItem, ResyncKind},
    store::{DriveKey, Reader, Store},
};

/// The most levels a path may have: a path within Linux's `PATH_MAX` (4096 bytes) has at
/// most 2048 components. Deeper items are not reachable.
pub const MAX_DEPTH: usize = 2048;

/// The columns [`item_from_row`] reads, in its order.
const ITEM_COLUMNS: &str =
    "item_id, parent_id, name, kind, size, content_hash, etag, ctag, modified_ms, state";

fn conversion(column: usize, what: &'static str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Text, what.into())
}

/// A [`RemoteItem`] from a row of [`ITEM_COLUMNS`].
fn item_from_row(row: &Row<'_>) -> rusqlite::Result<RemoteItem> {
    let kind: Option<String> = row.get(3)?;
    let kind = kind
        .map(|kind| ItemKind::from_sql(&kind).ok_or_else(|| conversion(3, "an unknown kind")))
        .transpose()?;
    let size: Option<i64> = row.get(4)?;
    let size = size
        .map(|size| u64::try_from(size).map_err(|_| conversion(4, "a negative size")))
        .transpose()?;
    let state: String = row.get(9)?;
    let state = ItemState::from_sql(&state).ok_or_else(|| conversion(9, "an unknown state"))?;
    Ok(RemoteItem {
        id: row.get(0)?,
        parent: row.get(1)?,
        name: row.get(2)?,
        kind,
        size,
        hash: row.get(5)?,
        etag: row.get(6)?,
        ctag: row.get(7)?,
        modified_ms: row.get(8)?,
        state,
    })
}

fn count(value: i64) -> u64 {
    // Counts and sums of non-negative values are never negative.
    u64::try_from(value).unwrap_or(0)
}

/// Where a drive's change feed stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeStatus {
    /// A change sequence has reached its last page at least once: the tree describes the whole
    /// drive (as of the last completed sequence, plus the pages since). Until then the tree is
    /// partial, and the engine plans nothing against it.
    pub complete: bool,
    /// A sequence is in progress (more pages to fetch).
    pub in_progress: bool,
    /// A full enumeration is running or due (the first one, or a resync).
    pub enumerating: bool,
    /// Bumped by every applied page.
    pub revision: u64,
    /// A resync the engine has not reconciled yet, and why it happened; kept through the
    /// enumeration, restarts and crashes until [`Store::clear_resync`].
    pub resync: Option<ResyncKind>,
}

/// What a path names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// One present item.
    Found(RemoteItem),
    /// Nothing present.
    NotFound,
    /// More than one present item has the name at some level (possible while a change
    /// sequence is in progress, for example two siblings swapping names); their ids at the
    /// first level where it happened.
    Ambiguous(Vec<ItemId>),
}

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

/// A subfolder in a [`FolderListing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subfolder {
    /// The folder.
    pub item: RemoteItem,
    /// Whether it has subfolders of its own (the tree's disclosure chevron).
    pub has_subfolders: bool,
    /// Everything below it.
    pub contents: Contents,
}

/// One level of the folder tree: what selective sync shows for a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderListing {
    /// The folder.
    pub folder: RemoteItem,
    /// Its path from the root (empty for the root).
    pub path: Vec<String>,
    /// The files directly in it ("Files outside folders" for the root): their number and
    /// bytes.
    pub files: u64,
    /// Their sizes, in bytes.
    pub file_bytes: u64,
    /// Its subfolders, by name.
    pub subfolders: Vec<Subfolder>,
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

/// A read view of one drive's tree, through a [`Store`] or a [`Reader`].
#[derive(Debug, Clone, Copy)]
pub struct Tree<'c> {
    conn: &'c Connection,
    path: &'c std::path::Path,
    drive: DriveKey,
}

impl Store {
    /// A view of `drive`'s tree.
    #[must_use]
    pub fn tree(&self, drive: DriveKey) -> Tree<'_> {
        Tree {
            conn: &self.conn,
            path: &self.path,
            drive,
        }
    }

    /// Replaces `drive`'s selective-sync exclusions with `folders` (DESIGN §8.2: everything
    /// not excluded is kept, new folders included). Each must be a present folder of the
    /// drive (not the root); a list with any other is refused whole. Removing local copies is
    /// the engine's (ARCHITECTURE §6, "Excluding a folder"): this only stores the choice.
    ///
    /// # Errors
    ///
    /// [`Error::NotAFolder`] naming the first id that is not a folder of the tree;
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn set_exclusions(&mut self, drive: DriveKey, folders: &[ItemId]) -> Result<(), Error> {
        let path = self.path.clone();
        let fail = |error| from_sqlite(&path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let known: Option<i64> = transaction
            .query_row(
                "SELECT drive_key FROM drive WHERE drive_key = ?1",
                [drive.0],
                |row| row.get(0),
            )
            .optional()
            .map_err(fail)?;
        if known.is_none() {
            return Err(Error::UnknownDrive);
        }
        for folder in folders {
            let is_folder: bool = transaction
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM remote_item WHERE drive_key = ?1 \
                     AND item_id = ?2 AND state = 'present' AND kind = 'folder')",
                    (drive.0, folder),
                    |row| row.get(0),
                )
                .map_err(fail)?;
            if !is_folder {
                return Err(Error::NotAFolder(folder.clone()));
            }
        }
        transaction
            .execute(
                "DELETE FROM excluded_folder WHERE drive_key = ?1",
                [drive.0],
            )
            .map_err(fail)?;
        for folder in folders {
            transaction
                .execute(
                    "INSERT OR IGNORE INTO excluded_folder (drive_key, item_id) VALUES (?1, ?2)",
                    (drive.0, folder),
                )
                .map_err(fail)?;
        }
        transaction.commit().map_err(fail)
    }
}

impl Reader {
    /// A view of `drive`'s tree.
    #[must_use]
    pub fn tree(&self, drive: DriveKey) -> Tree<'_> {
        Tree {
            conn: &self.conn,
            path: &self.path,
            drive,
        }
    }
}

/// The ids and names from an item up to the root, the root last.
type Chain = Vec<(ItemId, Option<String>)>;

/// The parts of an item a walk up the tree needs.
struct Link {
    parent: Option<ItemId>,
    name: Option<String>,
    kind: Option<ItemKind>,
    state: ItemState,
}

impl Tree<'_> {
    fn fail(&self, error: rusqlite::Error) -> Error {
        from_sqlite(self.path, error)
    }

    /// Where the drive's change feed stands.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn status(&self) -> Result<TreeStatus, Error> {
        self.conn
            .query_row(
                "SELECT complete, next_link IS NOT NULL, delta_link IS NULL, revision, resync \
                 FROM drive WHERE drive_key = ?1",
                [self.drive.0],
                |row| {
                    let resync = row
                        .get::<_, Option<String>>(4)?
                        .map(|text| {
                            ResyncKind::from_sql(&text)
                                .ok_or_else(|| conversion(4, "an unknown resync kind"))
                        })
                        .transpose()?;
                    Ok(TreeStatus {
                        complete: row.get(0)?,
                        in_progress: row.get(1)?,
                        enumerating: row.get(2)?,
                        revision: count(row.get(3)?),
                        resync,
                    })
                },
            )
            .optional()
            .map_err(|error| self.fail(error))?
            .ok_or(Error::UnknownDrive)
    }

    /// The item `id`, in whatever state.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn item(&self, id: &ItemId) -> Result<Option<RemoteItem>, Error> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {ITEM_COLUMNS} FROM remote_item WHERE drive_key = ?1 AND item_id = ?2"
            ))
            .and_then(|mut statement| {
                statement
                    .query_row((self.drive.0, id), item_from_row)
                    .optional()
            })
            .map_err(|error| self.fail(error))
    }

    /// Every item of the drive in any state, tombstones included, by id.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn all_items(&self) -> Result<Vec<RemoteItem>, Error> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {ITEM_COLUMNS} FROM remote_item WHERE drive_key = ?1 ORDER BY item_id"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map([self.drive.0], item_from_row)?
                    .collect()
            })
            .map_err(|error| self.fail(error))
    }

    /// The drive's root, when present.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn root(&self) -> Result<Option<RemoteItem>, Error> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {ITEM_COLUMNS} FROM remote_item WHERE drive_key = ?1 \
                     AND kind = 'root' AND state = 'present'"
                ),
                [self.drive.0],
                item_from_row,
            )
            .optional()
            .map_err(|error| self.fail(error))
    }

    /// The present items whose parent is `parent`, by name (then id).
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn children(&self, parent: &ItemId) -> Result<Vec<RemoteItem>, Error> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {ITEM_COLUMNS} FROM remote_item WHERE drive_key = ?1 AND parent_id = ?2 \
                 AND state = 'present' ORDER BY name, item_id"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map((self.drive.0, parent), item_from_row)?
                    .collect()
            })
            .map_err(|error| self.fail(error))
    }

    fn link(&self, id: &ItemId) -> Result<Option<Link>, Error> {
        self.conn
            .prepare_cached(
                "SELECT parent_id, name, kind, state FROM remote_item \
                 WHERE drive_key = ?1 AND item_id = ?2",
            )
            .and_then(|mut statement| {
                statement
                    .query_row((self.drive.0, id), |row| {
                        let kind: Option<String> = row.get(2)?;
                        let state: String = row.get(3)?;
                        Ok(Link {
                            parent: row.get(0)?,
                            name: row.get(1)?,
                            kind: kind
                                .map(|kind| {
                                    ItemKind::from_sql(&kind)
                                        .ok_or_else(|| conversion(2, "an unknown kind"))
                                })
                                .transpose()?,
                            state: ItemState::from_sql(&state)
                                .ok_or_else(|| conversion(3, "an unknown state"))?,
                        })
                    })
                    .optional()
            })
            .map_err(|error| self.fail(error))
    }

    /// Walks from `id` up to the root: the ids from `id` to the root, or `None` when `id` is
    /// not reachable (absent, not present, under an item that is not, in a loop, or deeper
    /// than [`MAX_DEPTH`]).
    fn ancestry(&self, id: &ItemId) -> Result<Option<Chain>, Error> {
        let mut chain = Vec::new();
        let mut seen = HashSet::new();
        let mut current = id.clone();
        loop {
            if !seen.insert(current.clone()) || chain.len() > MAX_DEPTH {
                return Ok(None);
            }
            let Some(link) = self.link(&current)? else {
                return Ok(None);
            };
            if link.state != ItemState::Present {
                return Ok(None);
            }
            let is_root = link.kind == Some(ItemKind::Root);
            chain.push((current, link.name));
            if is_root {
                return Ok(Some(chain));
            }
            match link.parent {
                Some(parent) => current = parent,
                None => return Ok(None),
            }
        }
    }

    /// The path of `id` from the root, one name per level (empty for the root); `None` when
    /// it is not reachable.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn path_of(&self, id: &ItemId) -> Result<Option<Vec<String>>, Error> {
        let Some(chain) = self.ancestry(id)? else {
            return Ok(None);
        };
        // The root is last; every other level has a name (a rule of the table).
        let mut names = Vec::with_capacity(chain.len().saturating_sub(1));
        for (_, name) in chain.into_iter().rev().skip(1) {
            match name {
                Some(name) => names.push(name),
                None => return Ok(None),
            }
        }
        Ok(Some(names))
    }

    /// The item at `path` from the root (the root itself for an empty path). Names compare
    /// byte for byte.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn lookup<S: AsRef<str>>(&self, path: &[S]) -> Result<Lookup, Error> {
        let Some(mut current) = self.root()? else {
            return Ok(Lookup::NotFound);
        };
        if path.len() > MAX_DEPTH {
            return Ok(Lookup::NotFound);
        }
        for name in path {
            let found: Vec<RemoteItem> = self
                .conn
                .prepare_cached(&format!(
                    "SELECT {ITEM_COLUMNS} FROM remote_item WHERE drive_key = ?1 \
                     AND parent_id = ?2 AND name = ?3 AND state = 'present' ORDER BY item_id"
                ))
                .and_then(|mut statement| {
                    statement
                        .query_map((self.drive.0, &current.id, name.as_ref()), item_from_row)?
                        .collect()
                })
                .map_err(|error| self.fail(error))?;
            current = match <[RemoteItem; 1]>::try_from(found) {
                Ok([item]) => item,
                Err(found) if found.is_empty() => return Ok(Lookup::NotFound),
                Err(found) => {
                    return Ok(Lookup::Ambiguous(
                        found.into_iter().map(|item| item.id).collect(),
                    ));
                }
            };
        }
        Ok(Lookup::Found(current))
    }

    /// The subfolders of the reachable folder `folder` (or the root) with everything below
    /// each, and the files directly in it: one level of the tree selective sync shows.
    ///
    /// # Errors
    ///
    /// [`Error::NotAFolder`] when `folder` is not a reachable folder or the root;
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn folder(&self, folder: &ItemId) -> Result<FolderListing, Error> {
        let item = self.item(folder)?;
        let is_folder = item.as_ref().is_some_and(|item| {
            item.state == ItemState::Present
                && matches!(item.kind, Some(ItemKind::Folder | ItemKind::Root))
        });
        let (Some(item), true) = (item, is_folder) else {
            return Err(Error::NotAFolder(folder.clone()));
        };
        // Reachable, so no walk down from it can enter a loop (a loop's items all have their
        // parent inside the loop).
        let Some(path) = self.path_of(folder)? else {
            return Err(Error::NotAFolder(folder.clone()));
        };
        let fail = |error| self.fail(error);
        let (files, file_bytes): (i64, i64) = self
            .conn
            .query_row(
                "SELECT count(*), coalesce(sum(size), 0) FROM remote_item WHERE drive_key = ?1 \
                 AND parent_id = ?2 AND state = 'present' AND kind = 'file'",
                (self.drive.0, folder),
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(fail)?;
        let depth = i64::try_from(MAX_DEPTH).unwrap_or(i64::MAX);
        let mut aggregates = HashMap::new();
        {
            let mut statement = self
                .conn
                .prepare_cached(
                    "WITH RECURSIVE below (top, item_id, kind, size, depth) AS ( \
                       SELECT item_id, item_id, kind, size, 0 FROM remote_item \
                        WHERE drive_key = ?1 AND parent_id = ?2 AND state = 'present' \
                          AND kind = 'folder' \
                       UNION ALL \
                       SELECT below.top, child.item_id, child.kind, child.size, below.depth + 1 \
                         FROM below JOIN remote_item AS child \
                           ON child.drive_key = ?1 AND child.parent_id = below.item_id \
                          AND child.state = 'present' \
                        WHERE below.kind = 'folder' AND below.depth < ?3) \
                     SELECT top, count(CASE WHEN kind = 'file' THEN 1 END), \
                            count(CASE WHEN kind = 'folder' AND depth > 0 THEN 1 END), \
                            coalesce(sum(CASE WHEN kind = 'file' THEN size END), 0) \
                       FROM below GROUP BY top",
                )
                .map_err(fail)?;
            let rows = statement
                .query_map((self.drive.0, folder, depth), |row| {
                    Ok((
                        row.get::<_, ItemId>(0)?,
                        Contents {
                            files: count(row.get(1)?),
                            folders: count(row.get(2)?),
                            bytes: count(row.get(3)?),
                        },
                    ))
                })
                .map_err(fail)?;
            for row in rows {
                let (id, contents) = row.map_err(fail)?;
                aggregates.insert(id, contents);
            }
        }
        let subfolders = self
            .children(folder)?
            .into_iter()
            .filter(|child| child.kind == Some(ItemKind::Folder))
            .map(|child| {
                let contents = aggregates.get(&child.id).copied().unwrap_or_default();
                Subfolder {
                    item: child,
                    has_subfolders: contents.folders > 0,
                    contents,
                }
            })
            .collect();
        Ok(FolderListing {
            folder: item,
            path,
            files: count(files),
            file_bytes: count(file_bytes),
            subfolders,
        })
    }

    /// The reachable tree's size, and what of it is kept on this computer.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn summary(&self) -> Result<TreeSummary, Error> {
        let depth = i64::try_from(MAX_DEPTH).unwrap_or(i64::MAX);
        self.conn
            .query_row(
                "WITH RECURSIVE below (item_id, kind, size, depth, excluded) AS ( \
                   SELECT item_id, kind, size, 0, 0 FROM remote_item \
                    WHERE drive_key = ?1 AND kind = 'root' AND state = 'present' \
                   UNION ALL \
                   SELECT child.item_id, child.kind, child.size, below.depth + 1, \
                          below.excluded OR child.item_id IN \
                            (SELECT item_id FROM excluded_folder WHERE drive_key = ?1) \
                     FROM below JOIN remote_item AS child \
                       ON child.drive_key = ?1 AND child.parent_id = below.item_id \
                      AND child.state = 'present' \
                    WHERE below.kind IN ('root', 'folder') AND below.depth < ?2) \
                 SELECT count(CASE WHEN kind = 'folder' THEN 1 END), \
                        count(CASE WHEN kind = 'folder' AND NOT excluded THEN 1 END), \
                        count(CASE WHEN kind = 'file' THEN 1 END), \
                        count(CASE WHEN kind = 'file' AND NOT excluded THEN 1 END), \
                        coalesce(sum(CASE WHEN kind = 'file' THEN size END), 0), \
                        coalesce(sum(CASE WHEN kind = 'file' AND NOT excluded THEN size END), 0) \
                   FROM below",
                (self.drive.0, depth),
                |row| {
                    Ok(TreeSummary {
                        folders: count(row.get(0)?),
                        kept_folders: count(row.get(1)?),
                        files: count(row.get(2)?),
                        kept_files: count(row.get(3)?),
                        bytes: count(row.get(4)?),
                        kept_bytes: count(row.get(5)?),
                    })
                },
            )
            .map_err(|error| self.fail(error))
    }

    /// The present items not reachable from the root (a parent not yet seen or not present, a
    /// loop, or too deep), by id. Only possible within a change sequence: after a completed
    /// sequence of a consistent drive there are none.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn unreachable(&self) -> Result<Vec<ItemId>, Error> {
        let depth = i64::try_from(MAX_DEPTH).unwrap_or(i64::MAX);
        self.conn
            .prepare(
                "WITH RECURSIVE reach (item_id, depth) AS ( \
                   SELECT item_id, 0 FROM remote_item \
                    WHERE drive_key = ?1 AND kind = 'root' AND state = 'present' \
                   UNION ALL \
                   SELECT child.item_id, reach.depth + 1 FROM reach JOIN remote_item AS child \
                       ON child.drive_key = ?1 AND child.parent_id = reach.item_id \
                      AND child.state = 'present' \
                    WHERE reach.depth < ?2) \
                 SELECT item_id FROM remote_item WHERE drive_key = ?1 AND state = 'present' \
                    AND item_id NOT IN (SELECT item_id FROM reach) ORDER BY item_id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map((self.drive.0, depth), |row| row.get(0))?
                    .collect()
            })
            .map_err(|error| self.fail(error))
    }

    /// The folders excluded from selective sync, by id (some may no longer be present).
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn exclusions(&self) -> Result<Vec<ItemId>, Error> {
        self.conn
            .prepare_cached(
                "SELECT item_id FROM excluded_folder WHERE drive_key = ?1 ORDER BY item_id",
            )
            .and_then(|mut statement| {
                statement
                    .query_map([self.drive.0], |row| row.get(0))?
                    .collect()
            })
            .map_err(|error| self.fail(error))
    }

    /// Whether `id` is excluded from selective sync: it or a folder above it is excluded.
    /// `None` when it is not reachable.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn is_excluded(&self, id: &ItemId) -> Result<Option<bool>, Error> {
        let Some(chain) = self.ancestry(id)? else {
            return Ok(None);
        };
        let excluded: HashSet<ItemId> = self.exclusions()?.into_iter().collect();
        Ok(Some(chain.iter().any(|(id, _)| excluded.contains(id))))
    }
}
