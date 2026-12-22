//! Reading a drive's remote tree: items by id and by path, one level of folders at a time (the
//! tree selective sync shows), and the selective-sync exclusions. What whole folders hold is in
//! [`Outline`](crate::Outline).
//!
//! The tree is read as the provider last described it. Within a change sequence a child may
//! arrive before its parent and a move may briefly close a loop, so every walk is bounded, and
//! only items joined to the root through present items have a path; anything else has none and no
//! place in a listing until the provider's later pages put it back. An item that cannot be used
//! ([`ItemKind::Unusable`]) has no path either, nor has anything below it.
//!
//! Every method reads one committed state of the database, even through a [`Reader`] while the
//! writer applies pages; [`Tree::consistent`] does the same for several of them. The engine plans
//! only inside [`Tree::settled`].

use std::{collections::HashSet, ops::Deref};

use rusqlite::{Connection, OptionalExtension as _, Row, TransactionBehavior};

use crate::{
    error::{Error, from_sqlite},
    ids::ItemId,
    model::{Certainty, ItemKind, ItemState, RemoteItem, ResyncKind},
    outline::HeldBack,
    store::{DriveKey, Reader, Store},
};

/// The most levels a path may have: a path within Linux's `PATH_MAX` (4096 bytes) has at
/// most 2048 components. Deeper items are not reachable.
pub const MAX_DEPTH: usize = 2048;

/// The items named `?3` in the folder `?2`. Every kind an item with a path can have is named, so
/// the index is searched by name within each.
const NAMED: &str = "\
      FROM remote_item INDEXED BY remote_item_children \
     WHERE drive_key = ?1 AND parent_id = ?2 AND state = 'present' \
       AND kind IN ('folder', 'file', 'package', 'shortcut', 'unknown') AND name = ?3 \
     ORDER BY item_id";

/// The names in the folder `?2` of everything that can have a path.
const NAMES: &str = "\
    SELECT item_id, name FROM remote_item INDEXED BY remote_item_children \
     WHERE drive_key = ?1 AND parent_id = ?2 AND state = 'present' \
       AND kind IN ('folder', 'file', 'package', 'shortcut', 'unknown') ORDER BY item_id";

/// The files directly in the folder `?2`.
const FILES: &str = "\
    SELECT count(*), CAST(total(size) AS INTEGER) \
      FROM remote_item INDEXED BY remote_item_children \
     WHERE drive_key = ?1 AND parent_id = ?2 AND state = 'present' AND kind = 'file'";

/// The folders directly in the folder `?2`, and whether each has folders of its own.
const SUBFOLDERS: &str = "\
    SELECT child.item_id, child.name, EXISTS ( \
             SELECT 1 FROM remote_item AS below INDEXED BY remote_item_children \
              WHERE below.drive_key = ?1 AND below.parent_id = child.item_id \
                AND below.state = 'present' AND below.kind = 'folder') \
      FROM remote_item AS child INDEXED BY remote_item_children \
     WHERE child.drive_key = ?1 AND child.parent_id = ?2 AND child.state = 'present' \
       AND child.kind = 'folder' \
     ORDER BY child.name, child.item_id";

/// The columns [`item_from_row`] reads, in its order.
const ITEM_COLUMNS: &str =
    "item_id, parent_id, name, kind, size, content_hash, etag, ctag, modified_ms, state, held";

pub(crate) fn conversion(column: usize, what: &'static str) -> rusqlite::Error {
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
        held: row.get(10)?,
    })
}

/// A count or a total of sizes. Sizes are added with SQLite's `total`, exact up to 2^53 bytes
/// (8 PiB) and then rounded: `sum` fails altogether once it passes 2^63, so two items with an
/// absurd size would leave the whole tree unreadable.
pub(crate) fn count(value: i64) -> u64 {
    // Counts and sums of non-negative values are never negative.
    u64::try_from(value).unwrap_or(0)
}

/// How much a drive's tree can be trusted, from its change feed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreePhase {
    /// The first full enumeration is due or running: the tree is partial.
    First,
    /// A full enumeration is due or running again: the tree is the old one with the pages since.
    Resync,
    /// A change sequence has applied some of its pages, or was abandoned after some. The tree is
    /// a mixture until one completes: a folder can show as deleted whose contents were moved
    /// out first.
    Changing,
    /// The tree is exactly what the last completed sequence left. The engine plans only now.
    Settled,
}

/// Where a drive's change feed stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeStatus {
    /// How much the tree can be trusted.
    pub phase: TreePhase,
    /// Bumped by every applied page and every change of the exclusions.
    pub revision: u64,
    /// A resync the engine has not reconciled yet, and why it happened; kept through the
    /// enumeration, restarts and crashes until [`Store::clear_resync`].
    pub resync: Option<ResyncKind>,
}

impl TreeStatus {
    /// Whether a sequence has completed at least once: there is a whole tree to show, though it
    /// may be of another moment. Not enough to plan with: that is [`settled`](Self::settled).
    #[must_use]
    pub fn complete(&self) -> bool {
        self.phase != TreePhase::First
    }

    /// Whether the engine may plan against the tree.
    #[must_use]
    pub fn settled(&self) -> bool {
        self.phase == TreePhase::Settled
    }

    /// Whether a full enumeration is due or running.
    #[must_use]
    pub fn enumerating(&self) -> bool {
        matches!(self.phase, TreePhase::First | TreePhase::Resync)
    }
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

/// A subfolder in a [`FolderListing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subfolder {
    /// The folder's id; what it holds is [`Outline::contents`](crate::Outline::contents).
    pub id: ItemId,
    /// Its name.
    pub name: String,
    /// Whether it has subfolders of its own (the tree's disclosure chevron).
    pub has_subfolders: bool,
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

/// Something held back, for the report to the user ([`Tree::describe`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldBackItem {
    /// The item that is the reason, as last described; `None` when the provider never listed it.
    /// Its name, if it has any, is only to be shown, as plain text.
    pub item: Option<RemoteItem>,
    /// The path of the folder it is in, when that is known and has one.
    pub parent_path: Option<Vec<String>>,
}

/// A read view of one drive's tree, through a [`Store`] or a [`Reader`].
#[derive(Debug, Clone, Copy)]
pub struct Tree<'c> {
    pub(crate) conn: &'c Connection,
    pub(crate) path: &'c std::path::Path,
    pub(crate) drive: DriveKey,
}

/// What the engine may take as true of an item ([`SettledTree::fate`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fate {
    /// It exists, and has a path.
    Present(RemoteItem),
    /// It is gone: the provider said so, or did not list it in two sequences; and nothing that
    /// is, or may be, still there is below it. Only now may its absence be acted on.
    Gone(RemoteItem),
    /// Nothing may be done because of it: it exists but is held back, or its absence is not
    /// certain enough ([`RemoteItem::state`] and [`RemoteItem::held`] say which).
    Wait(RemoteItem),
    /// The provider never listed it. That is no deletion.
    Unknown,
}

/// A drive's tree known to be settled, for as long as [`Tree::settled`] runs: what the engine
/// plans against. Nothing else makes one, so a plan cannot be made from a tree in the middle of a
/// change sequence.
#[derive(Debug)]
pub struct SettledTree<'c> {
    tree: Tree<'c>,
    status: TreeStatus,
}

impl<'c> Deref for SettledTree<'c> {
    type Target = Tree<'c>;

    fn deref(&self) -> &Tree<'c> {
        &self.tree
    }
}

impl SettledTree<'_> {
    /// Where the change feed stands, [`TreePhase::Settled`]; its
    /// [`resync`](TreeStatus::resync) says how the tree has to be compared with the base.
    #[must_use]
    pub fn settled_status(&self) -> TreeStatus {
        self.status
    }

    /// What may be taken as true of `id`.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn fate(&self, id: &ItemId) -> Result<Fate, Error> {
        let Some(item) = self.item(id)? else {
            return Ok(Fate::Unknown);
        };
        Ok(match item.state {
            ItemState::Present if self.ancestry(id)?.is_some() => Fate::Present(item),
            ItemState::Deleted
            | ItemState::WentWithFolder(Certainty::Confirmed)
            | ItemState::Missing(Certainty::Confirmed)
                if !item.held =>
            {
                Fate::Gone(item)
            }
            _ => Fate::Wait(item),
        })
    }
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
    /// drive (not the root) or be excluded already, whatever has become of it since: a choice the
    /// user made is not lost, nor in the way of the next one, because a folder is gone or cannot
    /// be used for now. A list with any other is refused whole. Removing local copies is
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
        let before: HashSet<ItemId> = {
            let tree = Tree {
                conn: &transaction,
                path: &path,
                drive,
            };
            tree.status()?;
            tree.exclusions()?.into_iter().collect()
        };
        let wanted: HashSet<ItemId> = folders.iter().cloned().collect();
        if wanted == before {
            return Ok(());
        }
        for folder in folders.iter().filter(|folder| !before.contains(*folder)) {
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
        // What of the tree is kept has changed.
        transaction
            .execute(
                "UPDATE drive SET revision = revision + 1 WHERE drive_key = ?1",
                [drive.0],
            )
            .map_err(fail)?;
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

/// Whether two names are the same to OneDrive but for upper and lower case: compared character
/// by character by their single upper-case form, as NTFS does it, so `ß` is not `SS`. A letter
/// whose upper case is plain ASCII while it is not (the dotless `ı`) is only itself.
fn same_but_for_case(a: &str, b: &str) -> bool {
    fn upper(letter: char) -> char {
        let mut upper = letter.to_uppercase();
        match (upper.next(), upper.next()) {
            (Some(single), None) if letter.is_ascii() || !single.is_ascii() => single,
            _ => letter,
        }
    }
    a.chars().map(upper).eq(b.chars().map(upper))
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
    pub(crate) fn fail(&self, error: rusqlite::Error) -> Error {
        from_sqlite(self.path, error)
    }

    /// Runs `read` against one committed state of the database: whatever a writer commits
    /// meanwhile, everything `read` sees belongs together. Keep it short, since the log cannot
    /// shrink past the state it reads.
    ///
    /// # Errors
    ///
    /// What `read` returns; [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn consistent<T>(&self, read: impl FnOnce(&Self) -> Result<T, Error>) -> Result<T, Error> {
        // Already inside one.
        if !self.conn.is_autocommit() {
            return read(self);
        }
        let transaction = self
            .conn
            .unchecked_transaction()
            .map_err(|error| self.fail(error))?;
        let value = read(self)?;
        transaction.commit().map_err(|error| self.fail(error))?;
        Ok(value)
    }

    /// Runs `plan` with the tree when it is settled, checked and read in one committed state of the
    /// database: the only way to a [`SettledTree`]. As short as [`consistent`](Self::consistent).
    ///
    /// # Errors
    ///
    /// [`Error::NotSettled`]; what `plan` returns; [`Error::UnknownDrive`],
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn settled<T>(
        &self,
        plan: impl FnOnce(&SettledTree<'_>) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.consistent(|tree| {
            let status = tree.status()?;
            if !status.settled() {
                return Err(Error::NotSettled);
            }
            plan(&SettledTree {
                tree: *tree,
                status,
            })
        })
    }

    /// Where the drive's change feed stands.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn status(&self) -> Result<TreeStatus, Error> {
        self.conn
            .query_row(
                "SELECT complete, delta_link IS NULL, settled, revision, resync \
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
                    let phase = match (row.get(0)?, row.get(1)?, row.get(2)?) {
                        (false, _, _) => TreePhase::First,
                        (true, true, _) => TreePhase::Resync,
                        (true, false, false) => TreePhase::Changing,
                        (true, false, true) => TreePhase::Settled,
                    };
                    Ok(TreeStatus {
                        phase,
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

    /// Up to `limit` items of the drive in any state, what is gone included, in the order of their
    /// ids, starting after the id `after`: how the whole drive is read, a page at a time, inside
    /// one [`consistent`](Self::consistent) or [`settled`](Self::settled). The last page has fewer
    /// than `limit`.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn items(&self, after: Option<&ItemId>, limit: usize) -> Result<Vec<RemoteItem>, Error> {
        // Every id sorts after the empty text.
        let after = after.map_or("", ItemId::as_str);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        self.conn
            .prepare_cached(&format!(
                "SELECT {ITEM_COLUMNS} FROM remote_item \
                 WHERE drive_key = ?1 AND item_id > ?2 ORDER BY item_id LIMIT ?3"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map((self.drive.0, after, limit), item_from_row)?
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

    /// The present items whose parent is `parent`, by name (then id), the unusable ones included.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn children(&self, parent: &ItemId) -> Result<Vec<RemoteItem>, Error> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {ITEM_COLUMNS} FROM remote_item INDEXED BY remote_item_children \
                 WHERE drive_key = ?1 AND parent_id = ?2 AND state = 'present' \
                 ORDER BY name, item_id"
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
    /// not reachable (absent, not present or unusable, under an item that is, in a loop, or
    /// deeper than [`MAX_DEPTH`]).
    fn ancestry(&self, id: &ItemId) -> Result<Option<Chain>, Error> {
        self.consistent(|tree| tree.walk_up(id))
    }

    fn walk_up(&self, id: &ItemId) -> Result<Option<Chain>, Error> {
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
            if link.state != ItemState::Present || matches!(link.kind, Some(ItemKind::Unusable(_)))
            {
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
    /// byte for byte; an unusable item is not found by its name.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn lookup<S: AsRef<str>>(&self, path: &[S]) -> Result<Lookup, Error> {
        self.consistent(|tree| tree.walk_down(path, false))
    }

    /// The item at `path`, as a person may type it: at each level the name byte for byte, and
    /// where nothing has it, the one that differs only in upper and lower case (OneDrive does not
    /// tell them apart). More than one such is [`Lookup::Ambiguous`]. Not for comparing with the
    /// local folder, where such names are different files.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn lookup_any_case<S: AsRef<str>>(&self, path: &[S]) -> Result<Lookup, Error> {
        self.consistent(|tree| tree.walk_down(path, true))
    }

    fn walk_down<S: AsRef<str>>(&self, path: &[S], any_case: bool) -> Result<Lookup, Error> {
        let Some(root) = self.root()? else {
            return Ok(Lookup::NotFound);
        };
        if path.len() > MAX_DEPTH {
            return Ok(Lookup::NotFound);
        }
        let mut current = root.id.clone();
        for name in path {
            let mut found = self.named(&current, name.as_ref())?;
            if found.is_empty() && any_case {
                found = self.named_in_any_case(&current, name.as_ref())?;
            }
            current = match <[ItemId; 1]>::try_from(found) {
                Ok([id]) => id,
                Err(found) if found.is_empty() => return Ok(Lookup::NotFound),
                Err(found) => return Ok(Lookup::Ambiguous(found)),
            };
        }
        Ok(self.item(&current)?.map_or(Lookup::NotFound, Lookup::Found))
    }

    fn named(&self, folder: &ItemId, name: &str) -> Result<Vec<ItemId>, Error> {
        self.conn
            .prepare_cached(&format!("SELECT item_id {NAMED}"))
            .and_then(|mut statement| {
                statement
                    .query_map((self.drive.0, folder, name), |row| row.get(0))?
                    .collect()
            })
            .map_err(|error| self.fail(error))
    }

    fn named_in_any_case(&self, folder: &ItemId, name: &str) -> Result<Vec<ItemId>, Error> {
        let mut found = Vec::new();
        self.conn
            .prepare_cached(NAMES)
            .and_then(|mut statement| {
                let mut rows = statement.query((self.drive.0, folder))?;
                while let Some(row) = rows.next()? {
                    if same_but_for_case(row.get_ref(1)?.as_str()?, name) {
                        found.push(row.get(0)?);
                    }
                }
                Ok(())
            })
            .map_err(|error| self.fail(error))?;
        Ok(found)
    }

    /// The subfolders of the reachable folder `folder` (or the root) and the files directly in
    /// it: one level of the tree selective sync shows. Its cost is that of the level, not of what
    /// is below; what each subfolder holds is [`Outline::contents`](crate::Outline::contents).
    ///
    /// # Errors
    ///
    /// [`Error::NotAFolder`] when `folder` is not a reachable folder or the root;
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn folder(&self, folder: &ItemId) -> Result<FolderListing, Error> {
        self.consistent(|tree| tree.list(folder))
    }

    fn list(&self, folder: &ItemId) -> Result<FolderListing, Error> {
        let item = self.item(folder)?;
        let is_folder = item.as_ref().is_some_and(|item| {
            item.state == ItemState::Present
                && matches!(item.kind, Some(ItemKind::Folder | ItemKind::Root))
        });
        let (Some(item), true) = (item, is_folder) else {
            return Err(Error::NotAFolder(folder.clone()));
        };
        let Some(path) = self.path_of(folder)? else {
            return Err(Error::NotAFolder(folder.clone()));
        };
        let fail = |error| self.fail(error);
        let key = (self.drive.0, folder);
        let (files, file_bytes): (i64, i64) = self
            .conn
            .prepare_cached(FILES)
            .and_then(|mut statement| {
                statement.query_row(key, |row| Ok((row.get(0)?, row.get(1)?)))
            })
            .map_err(fail)?;
        let subfolders = self
            .conn
            .prepare_cached(SUBFOLDERS)
            .and_then(|mut statement| {
                statement
                    .query_map(key, |row| {
                        Ok(Subfolder {
                            id: row.get(0)?,
                            name: row.get(1)?,
                            has_subfolders: row.get(2)?,
                        })
                    })?
                    .collect()
            })
            .map_err(fail)?;
        Ok(FolderListing {
            folder: item,
            path,
            files: count(files),
            file_bytes: count(file_bytes),
            subfolders,
        })
    }

    /// What the user is told about something the [`Outline`](crate::Outline) holds back.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn describe(&self, held_back: &HeldBack) -> Result<HeldBackItem, Error> {
        self.consistent(|tree| {
            let item = tree.item(&held_back.id)?;
            let parent_path = match item.as_ref().and_then(|item| item.parent.as_ref()) {
                Some(parent) => tree.path_of(parent)?,
                None => None,
            };
            Ok(HeldBackItem { item, parent_path })
        })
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
        self.consistent(|tree| {
            let Some(chain) = tree.ancestry(id)? else {
                return Ok(None);
            };
            let excluded: HashSet<ItemId> = tree.exclusions()?.into_iter().collect();
            Ok(Some(chain.iter().any(|(id, _)| excluded.contains(id))))
        })
    }
}

/// How SQLite runs `sql` on an empty database of this version, without statistics: one step per
/// line.
#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests only")]
pub(crate) fn plan_of(sql: &str) -> String {
    let (store, _) = crate::fuzzing::memory_store();
    let mut statement = store
        .conn
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let nothing = vec![rusqlite::types::Null; statement.parameter_count()];
    let steps: Vec<String> = statement
        .query_map(rusqlite::params_from_iter(nothing), |row| row.get(3))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    steps.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One level of the tree is found through the index, by the folder it is in; the whole tree
    /// is added up from the index without touching the table.
    #[test]
    fn the_readers_use_the_index_of_what_a_folder_holds() {
        let index = "COVERING INDEX remote_item_children (drive_key=? AND parent_id=?";
        let named = format!("SELECT item_id {NAMED}");
        for (sql, wanted) in [
            (
                named.as_str(),
                format!("SEARCH remote_item USING {index} AND kind=? AND name=?)"),
            ),
            (
                NAMES,
                format!("SEARCH remote_item USING {index} AND kind=?)"),
            ),
            (
                FILES,
                format!("SEARCH remote_item USING {index} AND kind=?)"),
            ),
            (
                SUBFOLDERS,
                format!("SEARCH child USING {index} AND kind=?)"),
            ),
            (
                SUBFOLDERS,
                format!("SEARCH below USING {index} AND kind=?)"),
            ),
            (
                crate::outline::DIRECT,
                "SEARCH remote_item USING COVERING INDEX remote_item_children (drive_key=?)"
                    .to_owned(),
            ),
            (
                crate::outline::HOLDERS,
                "SEARCH remote_item USING COVERING INDEX remote_item_children (drive_key=?)"
                    .to_owned(),
            ),
        ] {
            let plan = plan_of(sql);
            assert!(plan.contains(&wanted), "{sql}\nlacks {wanted}:\n{plan}");
            assert!(!plan.contains("SCAN remote_item"), "{sql}\n{plan}");
            // Grouping comes with the index's order.
            assert!(!plan.contains("GROUP BY"), "{sql}\n{plan}");
        }
    }

    #[test]
    fn names_that_differ_only_in_case() {
        for (a, b, same) in [
            ("Docs", "dOCS", true),
            ("\u{c9}t\u{e9}", "\u{e9}T\u{c9}", true),
            ("\u{3c3}\u{3c2}", "\u{3a3}\u{3a3}", true),
            ("stra\u{df}e", "STRASSE", false),
            ("\u{131}", "I", false),
            ("a", "ab", false),
        ] {
            assert_eq!(same_but_for_case(a, b), same, "{a} {b}");
        }
    }
}
