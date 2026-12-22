//! Applying the provider's change feed: each page in one transaction together with its link,
//! so a crash leaves the tree and the cursor of the same page, never one without the other.
//!
//! # The cursor
//!
//! A drive's cursor is its `next_link` while a sequence is in progress, else its `delta_link`
//! once a sequence has completed, else the start of a full enumeration ([`Position`]), with the
//! generation it belongs to. A page is applied only with the cursor it was fetched with, so a
//! page fetched before a restart or a resync can never be applied after it, even one fetched from
//! the start or with the same link.
//!
//! # Generations
//!
//! Each attempt at a sequence has a generation of its own: the drive's generation goes up when
//! a sequence completes, restarts or a full enumeration begins. Every item a page lists
//! carries the generation that listed it, so at its last page a sequence knows exactly what it
//! listed, and an item listed only by an abandoned attempt is not taken as listed.
//!
//! # What the provider does not say
//!
//! A personal drive reports only a deleted folder, not what was in it; and Graph promises no
//! order within a sequence, so the folder's tombstone may come before or after the entries
//! that moved something out of it first. The tombstone alone therefore changes nothing below
//! it: until the sequence's last page, what is below is present but unreachable (it has no
//! path), like any item whose parent has not arrived yet. When the last page is applied, every
//! present item below a folder the sequence reported deleted has gone with it
//! ([`ItemState::WentWithFolder`](crate::ItemState::WentWithFolder)), except what the sequence
//! listed itself (an item moved out, or listed as present below it) and what is below that.
//!
//! A sequence that starts without a delta link (the first, or after a resync) lists every item
//! that exists and, on Graph, not reliably the ones that were deleted. When it completes, every
//! present item it did not list becomes [`ItemState::Missing`](crate::ItemState::Missing).
//!
//! Both are conclusions from silence, and a provider can leave something out by mistake, or move it
//! while it is being listed. No later sequence of changes settles that, since it says nothing of
//! an item that did not change. So they are kept apart from what the provider said, and are
//! questions to it, by the item's id, before anything may act on them: see
//! [`Store::record_answers`](crate::Store::record_answers).
//!
//! # What comes back
//!
//! A folder restored from the recycle bin may be listed alone too, and then nothing says which of
//! the items that were in it are back: those that went with it probably, one deleted before it
//! not, and one that was moved into it just before may be known only from a tombstone that does
//! not say where it was. Showing the folder empty would leave its files out for good, and bringing
//! back what we think was in it would be a guess. So when a sequence of changes brings back a
//! folder that was gone before it, the drive is listed in full once more ([`Relisting`]), and
//! stays unsettled until that is done. It is no resync: nothing else the tree or the base says is
//! in doubt. It counts with the failures below, so a provider that brings a folder back in every
//! sequence does not have the drive listed without a pause.
//!
//! # What contradicts itself
//!
//! At the end of a sequence an item can be present in a folder that is not: the provider left the
//! folder out, or reported it deleted and the item not. The item has no path, so it is held back,
//! and every folder above it that is gone is marked `held`, so nothing acts on their absence. The
//! same mark is on every folder above something the provider has yet to answer for: deleting a
//! folder deletes what is in it.
//!
//! # A settled tree
//!
//! From a sequence's first page to its last the tree is a mixture: a deleted folder is a
//! tombstone while what was moved out of it still seems to be in it. That does not end with a
//! restart, which keeps what the abandoned attempt applied until the new one lists it again. The
//! drive is [`Settled`](crate::TreePhase::Settled) only once a sequence has completed, and
//! nothing is planned against a tree that is not.
//!
//! # A new root id
//!
//! A drive's root can get another id. Only a full enumeration can take that in: a root it lists
//! takes the place of one that this attempt has not listed, which becomes missing. Two roots
//! listed by one attempt are refused, and a change sequence that lists another root is refused
//! with [`Error::RootReplaced`]. Every other item may have a new id too; then all the old ones end
//! missing and all the new ones are new, though nothing changed. Whether the drive still has a
//! root is judged when the whole page is written, since the last entry for an item counts.
//!
//! # When it cannot go on
//!
//! A link can be refused, the provider can ask for a full enumeration, a page can break a rule, a
//! sequence can go on for ever. [`Store::recover`] is the one way out of all of them, a ladder
//! that ends: it tries the same position again, then a full enumeration, and after
//! [`MAX_FAILURES`] failures without a completed sequence of changes it gives up. One count for
//! all, since one fault can show as any of them in turn.

use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior};
use tracing::{info, warn};

use crate::{
    error::{Error, from_sqlite, is_constraint},
    ids::{DeltaLink, ItemId},
    model::{
        Applied, Cursor, DeltaItem, DeltaPage, Failure, ItemKind, PageLink, Position, Recovery,
        Relisting, RemoteEntry, ResyncKind, Tombstone, UnusableItem,
    },
    store::{DriveKey, Store},
};

/// The most pages in a row that may list nothing the sequence had not listed, before it counts
/// as one that never ends ([`Error::Endless`]). Graph may send empty pages, and pages that repeat
/// items, in a sequence that does end; this many in a row is far beyond those.
pub const MAX_IDLE_PAGES: u32 = 100;

/// How often the change feed may fail before a sequence of changes completes; the next failure
/// gives up ([`Store::recover`]).
pub const MAX_FAILURES: u32 = 3;

/// The present items below the folders a sequence reported deleted, which it did not list itself.
/// The walk stops at an item the sequence listed, and `UNION` ends it on a loop. It goes on through
/// what was gone before: a full enumeration may have missed a folder and listed what is in it, and
/// that went with the folder above both.
const GO_WITH_FOLDER: &str = "\
    WITH RECURSIVE below (item_id) AS ( \
      SELECT item_id FROM remote_item INDEXED BY remote_item_tombstones \
       WHERE drive_key = ?1 AND state = 'deleted' AND seen_generation = ?2 \
      UNION \
      SELECT child.item_id FROM below \
          CROSS JOIN remote_item AS child INDEXED BY remote_item_children \
          ON child.drive_key = ?1 AND child.parent_id = below.item_id \
         AND child.state = 'present' AND child.seen_generation < ?2 \
      UNION \
      SELECT child.item_id FROM below \
          CROSS JOIN remote_item AS child INDEXED BY remote_item_gone_children \
          ON child.drive_key = ?1 AND child.parent_id = below.item_id \
         AND child.state <> 'present' AND child.seen_generation < ?2) \
    UPDATE remote_item SET state = 'with_folder' \
     WHERE drive_key = ?1 AND state = 'present' AND item_id IN (SELECT item_id FROM below)";

/// Whether a folder came back that was gone before the sequence (one that is unusable now may be a
/// folder too).
const FOLDER_CAME_BACK: &str = "\
    SELECT EXISTS ( \
      SELECT 1 FROM remote_item INDEXED BY remote_item_turned \
       WHERE drive_key = ?1 AND before = 'gone' AND state = 'present' \
         AND (kind = 'folder' OR kind GLOB 'unusable_*'))";

/// Whether a sequence of changes listed what may be a folder for the first time.
const FOLDER_IS_NEW: &str = "\
    SELECT EXISTS ( \
      SELECT 1 FROM remote_item INDEXED BY remote_item_turned \
       WHERE drive_key = ?1 AND before = 'unknown' AND state = 'present')";

/// Forgets what was gone or present before the sequence, which has ended.
const FORGET_BEFORE: &str = "\
    UPDATE remote_item INDEXED BY remote_item_turned SET before = NULL \
     WHERE drive_key = ?1 AND before IS NOT NULL";

/// What a full enumeration did not list.
const MISS: &str = "\
    UPDATE remote_item SET state = 'missing' \
     WHERE drive_key = ?1 AND state = 'present' AND seen_generation < ?2";

const RELEASE_HELD: &str = "\
    UPDATE remote_item INDEXED BY remote_item_held SET held = 0 \
     WHERE drive_key = ?1 AND held = 1";

/// Marks the folders that are gone while something below them is present, and every one above
/// those that is gone.
const HOLD_ABOVE_PRESENT: &str = "\
    WITH RECURSIVE held (item_id) AS ( \
      SELECT folder.item_id FROM ( \
          SELECT DISTINCT parent_id FROM remote_item INDEXED BY remote_item_children \
           WHERE drive_key = ?1 AND state = 'present' AND parent_id IS NOT NULL) AS parents \
          CROSS JOIN remote_item AS folder \
          ON folder.drive_key = ?1 AND folder.item_id = parents.parent_id \
         AND folder.state <> 'present' \
      UNION \
      SELECT above.item_id FROM held \
          CROSS JOIN remote_item AS this ON this.drive_key = ?1 AND this.item_id = held.item_id \
          CROSS JOIN remote_item AS above ON above.drive_key = ?1 \
         AND above.item_id = this.parent_id AND above.state <> 'present') \
    UPDATE remote_item SET held = 1 \
     WHERE drive_key = ?1 AND state <> 'present' AND item_id IN (SELECT item_id FROM held)";

/// The same above what the provider has yet to answer for: a folder it reported deleted takes its
/// contents with it, so nobody may act on it while one of them may be somewhere else.
const HOLD_ABOVE_UNANSWERED: &str = "\
    WITH RECURSIVE held (item_id) AS ( \
      SELECT folder.item_id FROM remote_item AS this INDEXED BY remote_item_unanswered \
          CROSS JOIN remote_item AS folder ON folder.drive_key = ?1 \
         AND folder.item_id = this.parent_id AND folder.state <> 'present' \
       WHERE this.drive_key = ?1 AND this.state IN ('with_folder', 'missing') \
      UNION \
      SELECT above.item_id FROM held \
          CROSS JOIN remote_item AS this ON this.drive_key = ?1 AND this.item_id = held.item_id \
          CROSS JOIN remote_item AS above ON above.drive_key = ?1 \
         AND above.item_id = this.parent_id AND above.state <> 'present') \
    UPDATE remote_item SET held = 1 \
     WHERE drive_key = ?1 AND state <> 'present' AND item_id IN (SELECT item_id FROM held)";

/// Gives the children of `?2` its spelling, the present ones and the others.
pub(crate) const RESPELL: [&str; 5] = [
    "UPDATE remote_item INDEXED BY remote_item_children SET parent_id = ?2 \
      WHERE drive_key = ?1 AND parent_id = ?2 AND state = 'present' \
        AND parent_id <> ?2 COLLATE BINARY",
    "UPDATE remote_item INDEXED BY remote_item_gone_children SET parent_id = ?2 \
      WHERE drive_key = ?1 AND parent_id = ?2 AND state <> 'present' \
        AND parent_id <> ?2 COLLATE BINARY",
    // The base may have it first, from the answer to an upload.
    "UPDATE base_item SET item_id = ?2 \
      WHERE root_key IN (SELECT root_key FROM sync_root WHERE drive_key = ?1) \
        AND item_id = ?2 AND item_id <> ?2 COLLATE BINARY",
    "UPDATE base_item INDEXED BY base_item_children SET parent_id = ?2 \
      WHERE root_key IN (SELECT root_key FROM sync_root WHERE drive_key = ?1) \
        AND parent_id = ?2 AND parent_id <> ?2 COLLATE BINARY",
    "UPDATE sync_root SET remote_folder_id = ?2 \
      WHERE drive_key = ?1 AND remote_folder_id = ?2 AND remote_folder_id <> ?2 COLLATE BINARY",
];

const PRESENT_ROOT: &str = "\
    SELECT item_id, seen_generation FROM remote_item INDEXED BY remote_item_one_root \
     WHERE drive_key = ?1 AND kind = 'root' AND state = 'present'";

/// A drive's cursor columns.
pub(crate) struct DriveRow {
    pub(crate) delta_link: Option<DeltaLink>,
    pub(crate) next_link: Option<DeltaLink>,
    pub(crate) generation: i64,
    pub(crate) revision: i64,
    pub(crate) idle_pages: i64,
    pub(crate) failures: i64,
    pub(crate) listed_any: bool,
    pub(crate) listed_in: i64,
    pub(crate) settled: bool,
}

pub(crate) fn drive_row(
    conn: &rusqlite::Connection,
    drive: DriveKey,
) -> rusqlite::Result<Option<DriveRow>> {
    conn.query_row(
        "SELECT delta_link, next_link, generation, revision, idle_pages, failures, listed_any, \
                listed_in, settled \
         FROM drive WHERE drive_key = ?1",
        [drive.0],
        |row| {
            Ok(DriveRow {
                delta_link: row.get(0)?,
                next_link: row.get(1)?,
                generation: row.get(2)?,
                revision: row.get(3)?,
                idle_pages: row.get(4)?,
                failures: row.get(5)?,
                listed_any: row.get(6)?,
                listed_in: row.get(7)?,
                settled: row.get(8)?,
            })
        },
    )
    .optional()
}

fn cursor_of(drive: DriveKey, row: &DriveRow) -> Cursor {
    Cursor {
        drive: drive.0,
        generation: row.generation,
        position: match (&row.next_link, &row.delta_link) {
            (Some(next), _) => Position::Resume(next.clone()),
            (None, Some(delta)) => Position::Changes(delta.clone()),
            (None, None) => Position::Start,
        },
    }
}

/// `value` as SQLite's signed integer.
pub(crate) fn to_sql_size(value: u64, id: &ItemId) -> Result<i64, Error> {
    i64::try_from(value)
        .map_err(|_| Error::InvalidPage(format!("the size of {id} is beyond any file")))
}

/// Checks the rules a page's entries must keep before anything is written.
pub(crate) fn check(items: &[DeltaItem]) -> Result<(), Error> {
    for item in items {
        match item {
            DeltaItem::Present(entry) => {
                match (entry.kind, &entry.parent) {
                    (ItemKind::Unusable(_), _) => {
                        return Err(Error::InvalidPage(format!(
                            "{} is unusable, but listed as usable",
                            entry.id
                        )));
                    }
                    (ItemKind::Root, Some(_)) => {
                        return Err(Error::InvalidPage(format!(
                            "the root {} has a parent",
                            entry.id
                        )));
                    }
                    (
                        ItemKind::Folder
                        | ItemKind::File
                        | ItemKind::Package
                        | ItemKind::Shortcut
                        | ItemKind::Unknown,
                        None,
                    ) => {
                        return Err(Error::InvalidPage(format!("{} has no parent", entry.id)));
                    }
                    _ => {}
                }
                if entry.parent.as_ref() == Some(&entry.id) {
                    return Err(Error::InvalidPage(format!(
                        "{} is its own parent",
                        entry.id
                    )));
                }
                if let Some(size) = entry.size {
                    to_sql_size(size, &entry.id)?;
                }
            }
            DeltaItem::Unusable(item) => {
                if item.parent.as_ref() == Some(&item.id) {
                    return Err(Error::InvalidPage(format!("{} is its own parent", item.id)));
                }
            }
            DeltaItem::Deleted(tombstone) => {
                if tombstone.parent.as_ref() == Some(&tombstone.id) {
                    return Err(Error::InvalidPage(format!(
                        "{} is its own parent",
                        tombstone.id
                    )));
                }
            }
        }
    }
    Ok(())
}

/// Writes an item listed as existing. `before` keeps what it was when the sequence first changed
/// that, through every later entry and attempt.
pub(crate) fn write_present(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    generation: i64,
    entry: &RemoteEntry,
    size: Option<i64>,
) -> rusqlite::Result<()> {
    transaction
        .prepare_cached(
            "INSERT INTO remote_item (drive_key, item_id, parent_id, name, kind, size, \
             content_hash, etag, ctag, modified_ms, state, seen_generation, was_root, before) \
             VALUES (?1, ?2, \
                     coalesce((SELECT item_id FROM remote_item \
                                WHERE drive_key = ?1 AND item_id = ?3), ?3), ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'present', ?11, ?5 = 'root', \
                     CASE WHEN ?5 = 'folder' AND EXISTS (SELECT 1 FROM drive \
                       WHERE drive_key = ?1 AND delta_link IS NOT NULL) THEN 'unknown' END) \
             ON CONFLICT (drive_key, item_id) DO UPDATE SET parent_id = excluded.parent_id, \
             name = excluded.name, kind = excluded.kind, size = excluded.size, \
             content_hash = excluded.content_hash, etag = excluded.etag, ctag = excluded.ctag, \
             modified_ms = excluded.modified_ms, state = 'present', held = 0, vouched = 0, \
             was_root = max(was_root, excluded.was_root), \
             before = CASE WHEN state = 'present' THEN before \
                      ELSE coalesce(before, 'gone') END, \
             seen_generation = excluded.seen_generation",
        )
        .and_then(|mut statement| {
            statement.execute((
                drive.0,
                &entry.id,
                entry.parent.as_ref(),
                &entry.name,
                entry.kind.as_sql(),
                size,
                entry.hash.as_deref(),
                entry.etag.as_deref(),
                entry.ctag.as_deref(),
                entry.modified_ms,
                generation,
            ))
        })
        .map(drop)
}

/// Writes an item that exists but cannot be used, over whatever was known of it: its content
/// is not kept, since it is never compared or synced (the base still has what was).
pub(crate) fn write_unusable(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    generation: i64,
    item: &UnusableItem,
) -> rusqlite::Result<()> {
    transaction
        .prepare_cached(
            "INSERT INTO remote_item (drive_key, item_id, parent_id, name, kind, state, \
             seen_generation, before) VALUES (?1, ?2, \
                     coalesce((SELECT item_id FROM remote_item \
                                WHERE drive_key = ?1 AND item_id = ?3), ?3), \
                     ?4, ?5, 'present', ?6, \
                     CASE WHEN EXISTS (SELECT 1 FROM drive \
                       WHERE drive_key = ?1 AND delta_link IS NOT NULL) THEN 'unknown' END) \
             ON CONFLICT (drive_key, item_id) DO UPDATE SET parent_id = excluded.parent_id, \
             name = excluded.name, kind = excluded.kind, size = NULL, content_hash = NULL, \
             etag = NULL, ctag = NULL, modified_ms = NULL, state = 'present', held = 0, \
             vouched = 0, \
             before = CASE WHEN state = 'present' THEN before \
                      ELSE coalesce(before, 'gone') END, \
             seen_generation = excluded.seen_generation",
        )
        .and_then(|mut statement| {
            statement.execute((
                drive.0,
                &item.id,
                item.parent.as_ref(),
                item.name.as_deref(),
                ItemKind::Unusable(item.reason).as_sql(),
                generation,
            ))
        })
        .map(drop)
}

fn write_deleted(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    generation: i64,
    tombstone: &Tombstone,
) -> rusqlite::Result<()> {
    // What the provider leaves out keeps its last known value: a tombstone can still say what
    // was deleted, and where. What was the root stays one, whatever facets come with it.
    transaction
        .prepare_cached(
            "INSERT INTO remote_item (drive_key, item_id, parent_id, name, kind, state, \
             seen_generation, was_root) VALUES (?1, ?2, \
                     coalesce((SELECT item_id FROM remote_item \
                                WHERE drive_key = ?1 AND item_id = ?3), ?3), \
                     ?4, ?5, 'deleted', ?6, ?5 IS 'root') \
             ON CONFLICT (drive_key, item_id) DO UPDATE SET \
             parent_id = coalesce(excluded.parent_id, parent_id), \
             name = coalesce(excluded.name, name), \
             kind = CASE WHEN kind = 'root' THEN kind \
                    ELSE coalesce(excluded.kind, kind) END, \
             was_root = max(was_root, excluded.was_root), \
             before = CASE WHEN state = 'present' THEN coalesce(before, 'present') \
                      ELSE before END, \
             state = 'deleted', seen_generation = excluded.seen_generation",
        )
        .and_then(|mut statement| {
            statement.execute((
                drive.0,
                &tombstone.id,
                tombstone.parent.as_ref(),
                tombstone.name.as_deref(),
                tombstone.kind.map(ItemKind::as_sql),
                generation,
            ))
        })
        .map(drop)
}

/// Whether this attempt at the sequence has listed `id` already; `None` when nobody ever did.
fn is_listed(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    generation: i64,
    id: &ItemId,
) -> rusqlite::Result<Option<bool>> {
    transaction
        .prepare_cached(
            "SELECT seen_generation = ?3 FROM remote_item WHERE drive_key = ?1 AND item_id = ?2",
        )
        .and_then(|mut statement| {
            statement
                .query_row((drive.0, id, generation), |row| row.get(0))
                .optional()
        })
}

/// Gives what arrived before its folder `id` the folder's own spelling of the id, which is the one
/// kept from here on: an id is written one way everywhere in the database.
fn respell_children(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    id: &ItemId,
) -> rusqlite::Result<()> {
    for sql in RESPELL {
        transaction.prepare_cached(sql)?.execute((drive.0, id))?;
    }
    Ok(())
}

/// The drive's present root and the generation that listed it.
fn present_root(
    transaction: &Transaction<'_>,
    drive: DriveKey,
) -> rusqlite::Result<Option<(ItemId, i64)>> {
    transaction
        .prepare_cached(PRESENT_ROOT)
        .and_then(|mut statement| {
            statement
                .query_row([drive.0], |row| Ok((row.get(0)?, row.get(1)?)))
                .optional()
        })
}

/// Makes room for the root `id` when the drive's present root is another item (see the module
/// documentation, "A new root id").
fn supersede_root(
    transaction: &Transaction<'_>,
    path: &std::path::Path,
    drive: DriveKey,
    row: &DriveRow,
    id: &ItemId,
) -> Result<(), Error> {
    let fail = |error| from_sqlite(path, error);
    let Some((old, seen)) = present_root(transaction, drive).map_err(fail)? else {
        return Ok(());
    };
    if old == *id {
        return Ok(());
    }
    if seen == row.generation {
        return Err(Error::InvalidPage(format!("{old} and {id} are both roots")));
    }
    if row.delta_link.is_some() {
        return Err(Error::RootReplaced);
    }
    warn!(%old, new = %id, "the drive's root has a new id");
    transaction
        .execute(
            "UPDATE remote_item SET state = 'missing' \
             WHERE drive_key = ?1 AND item_id = ?2",
            (drive.0, &old),
        )
        .map_err(fail)?;
    Ok(())
}

/// Writes one entry of a page, unless it breaks a rule of the tree.
fn write_item(
    transaction: &Transaction<'_>,
    path: &std::path::Path,
    drive: DriveKey,
    row: &DriveRow,
    item: &DeltaItem,
    applied: &mut Applied,
) -> Result<(), Error> {
    match item {
        DeltaItem::Present(entry) => {
            if entry.kind == ItemKind::Root {
                supersede_root(transaction, path, drive, row, &entry.id)?;
            }
            let size = entry
                .size
                .map(|size| to_sql_size(size, &entry.id))
                .transpose()?;
            write_present(transaction, drive, row.generation, entry, size)
                .map_err(|error| item_error(path, error))?;
            applied.present += 1;
        }
        DeltaItem::Unusable(item) => {
            write_unusable(transaction, drive, row.generation, item)
                .map_err(|error| item_error(path, error))?;
            applied.unusable += 1;
        }
        DeltaItem::Deleted(tombstone) => {
            write_deleted(transaction, drive, row.generation, tombstone)
                .map_err(|error| item_error(path, error))?;
            applied.deleted += 1;
        }
    }
    Ok(())
}

/// A constraint an item broke (a second root) refuses the page; anything else is SQLite's.
fn item_error(path: &std::path::Path, error: rusqlite::Error) -> Error {
    if is_constraint(&error) {
        Error::InvalidPage(format!("it breaks a rule of the tree: {error}"))
    } else {
        from_sqlite(path, error)
    }
}

/// Judges the drive's root once a whole page is written: a drive that had one still has one, and
/// only a full enumeration may have put another in its place.
fn check_root(
    before: Option<&ItemId>,
    after: Option<&ItemId>,
    enumerating: bool,
) -> Result<(), Error> {
    match (before, after) {
        (Some(before), None) => Err(Error::InvalidPage(format!(
            "the root {before} is reported deleted or as another kind of item"
        ))),
        (Some(before), Some(after)) if before != after && !enumerating => Err(Error::RootReplaced),
        _ => Ok(()),
    }
}

/// What a sequence that ended leaves to do.
struct Concluded {
    /// The drive has to be listed in full.
    relist: bool,
    /// What was said of deletions before is out of date (`drive.doubted_before`).
    doubted: bool,
}

/// Draws the conclusions at the end of a sequence (see the module documentation); whether the
/// drive has to be listed in full to know them all.
fn conclude(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    row: &DriveRow,
    listed_any: bool,
    applied: &mut Applied,
) -> rusqlite::Result<Concluded> {
    // A sequence that listed nothing changed nothing.
    if !listed_any {
        return Ok(Concluded {
            relist: false,
            doubted: row.delta_link.is_none(),
        });
    }
    let run = |sql: &str| transaction.execute(sql, (drive.0, row.generation));
    let changes = row.delta_link.is_some();
    let relist = changes && transaction.query_row(FOLDER_CAME_BACK, [drive.0], |row| row.get(0))?;
    let doubted = !changes || transaction.query_row(FOLDER_IS_NEW, [drive.0], |row| row.get(0))?;
    applied.went_with_folder = run(GO_WITH_FOLDER)?;
    if !changes {
        applied.missing = run(MISS)?;
    }
    transaction.execute(FORGET_BEFORE, [drive.0])?;
    mark_held(transaction, drive)?;
    Ok(Concluded { relist, doubted })
}

/// Works out which absences nothing may act on.
pub(crate) fn mark_held(transaction: &Transaction<'_>, drive: DriveKey) -> rusqlite::Result<()> {
    transaction.execute(RELEASE_HELD, [drive.0])?;
    let held = transaction.execute(HOLD_ABOVE_PRESENT, [drive.0])?;
    transaction.execute(HOLD_ABOVE_UNANSWERED, [drive.0])?;
    if held > 0 {
        warn!(
            folders = held,
            "folders that are gone still hold items the provider lists; they are held back"
        );
    }
    Ok(())
}

/// Whether the drive is listed in full now or much later, after `failures` in a row.
pub(crate) fn relisting(failures: i64) -> Relisting {
    if failures > i64::from(MAX_FAILURES) {
        Relisting::Later
    } else {
        Relisting::Now
    }
}

/// Starts the sequence in progress again, from the same position it started from.
fn restart(conn: &rusqlite::Connection, drive: DriveKey) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE drive SET next_link = NULL, idle_pages = 0, generation = generation + 1 \
         WHERE drive_key = ?1",
        [drive.0],
    )
}

/// Starts a full enumeration.
fn resync(
    conn: &rusqlite::Connection,
    drive: DriveKey,
    kind: ResyncKind,
) -> rusqlite::Result<usize> {
    conn.execute(
        "UPDATE drive SET delta_link = NULL, next_link = NULL, settled = 0, idle_pages = 0, \
         generation = generation + 1, \
         resync = CASE WHEN resync = 'upload_differences' THEN resync ELSE ?2 END \
         WHERE drive_key = ?1",
        (drive.0, kind.as_sql()),
    )
}

/// What [`Store::recover`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The same position again, as a new attempt.
    Again,
    /// A full enumeration.
    Enumerate(ResyncKind),
}

/// The step after `failure` at `position`, the `failures`th in a row, and whether to give up
/// after taking it.
fn next_step(
    failure: Failure,
    position: &Position,
    enumerating: bool,
    failures: i64,
) -> (Step, bool) {
    let spent = failures > i64::from(MAX_FAILURES);
    let last = failures >= i64::from(MAX_FAILURES);
    let careful = Step::Enumerate(ResyncKind::UploadDifferences);
    match (failure, position) {
        // There is no link to blame, and nothing further back to start from.
        (Failure::LinkRefused | Failure::Resync(_), Position::Start) => (Step::Again, true),
        (Failure::Resync(kind), _) => (Step::Enumerate(kind), spent),
        (Failure::RootReplaced, _) | (Failure::LinkRefused, Position::Changes(_)) => {
            (careful, spent)
        }
        (Failure::LinkRefused | Failure::PageRefused, _) => {
            if enumerating || !last {
                (Step::Again, spent)
            } else {
                (careful, spent)
            }
        }
    }
}

impl Store {
    /// What to fetch next for `drive`.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn cursor(&self, drive: DriveKey) -> Result<Cursor, Error> {
        let row = drive_row(&self.conn, drive)
            .map_err(|error| from_sqlite(&self.path, error))?
            .ok_or(Error::UnknownDrive)?;
        Ok(cursor_of(drive, &row))
    }

    /// Applies `page`, fetched with `fetched_with`, and its link, in one transaction: all of it
    /// or, on any error, nothing (the cursor does not move either).
    ///
    /// # Errors
    ///
    /// [`Error::StaleCursor`] when `fetched_with` is no longer the drive's cursor;
    /// [`Error::InvalidPage`] when the page breaks a rule of the tree, [`Error::Endless`] when the
    /// sequence gets nowhere and [`Error::RootReplaced`] when a change sequence lists another
    /// root, all three for [`recover`](Self::recover); [`Error::UnknownDrive`],
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn apply_delta_page(
        &mut self,
        drive: DriveKey,
        fetched_with: &Cursor,
        page: &DeltaPage,
    ) -> Result<Applied, Error> {
        check(&page.items)?;
        let path = self.path.clone();
        let fail = |error| from_sqlite(&path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let row = drive_row(&transaction, drive)
            .map_err(fail)?
            .ok_or(Error::UnknownDrive)?;
        if cursor_of(drive, &row) != *fetched_with {
            return Err(Error::StaleCursor);
        }
        if let PageLink::Next(next) = &page.link
            && fetched_with.link() == Some(next)
        {
            return Err(Error::Endless);
        }
        let enumerating = row.delta_link.is_none();
        let root_before = present_root(&transaction, drive).map_err(fail)?;
        let mut applied = Applied::default();
        let mut brought_new = false;
        for item in &page.items {
            let listed = is_listed(&transaction, drive, row.generation, item.id()).map_err(fail)?;
            brought_new |= listed != Some(true);
            write_item(&transaction, &path, drive, &row, item, &mut applied)?;
            if listed.is_none() {
                respell_children(&transaction, drive, item.id()).map_err(fail)?;
            }
        }
        let root = present_root(&transaction, drive).map_err(fail)?;
        check_root(
            root_before.as_ref().map(|(id, _)| id),
            root.as_ref().map(|(id, _)| id),
            enumerating,
        )?;
        let revision = row.revision.saturating_add(1);
        let listed_any = row.listed_any || !page.items.is_empty();
        match &page.link {
            PageLink::Next(next) => {
                let idle_pages = if brought_new { 0 } else { row.idle_pages + 1 };
                if idle_pages > i64::from(MAX_IDLE_PAGES) {
                    return Err(Error::Endless);
                }
                transaction
                    .execute(
                        "UPDATE drive SET next_link = ?2, revision = ?3, settled = 0, \
                         idle_pages = ?4, listed_any = ?5 WHERE drive_key = ?1",
                        (drive.0, next, revision, idle_pages, listed_any),
                    )
                    .map_err(fail)?;
            }
            PageLink::Final(delta) => {
                // A full enumeration lists the root; one that did not is not a whole answer, and
                // would leave every item without a path.
                if enumerating && root.is_none_or(|(_, seen)| seen != row.generation) {
                    return Err(Error::InvalidPage(
                        "the full enumeration ended without listing the root".to_owned(),
                    ));
                }
                let Concluded { relist, doubted } =
                    conclude(&transaction, drive, &row, listed_any, &mut applied).map_err(fail)?;
                // Only a sequence of changes that leaves nothing to ask shows that the feed works.
                let failures = if relist {
                    row.failures.saturating_add(1)
                } else if enumerating {
                    row.failures
                } else {
                    0
                };
                if relist {
                    info!("a folder came back; the drive is listed in full to know what is in it");
                    applied.relisting = relisting(failures);
                }
                let link = (!relist).then_some(delta);
                transaction
                    .execute(
                        "UPDATE drive SET delta_link = ?2, next_link = NULL, complete = 1, \
                         settled = ?5, idle_pages = 0, listed_any = 0, failures = ?4, \
                         doubted_before = CASE WHEN ?6 THEN generation ELSE doubted_before END, \
                         listed_in = CASE WHEN ?7 THEN generation ELSE listed_in END, \
                         generation = generation + 1, revision = ?3 WHERE drive_key = ?1",
                        (
                            drive.0, link, revision, failures, !relist, doubted, listed_any,
                        ),
                    )
                    .map_err(fail)?;
                applied.completed = true;
            }
        }
        transaction.commit().map_err(fail)?;
        applied.revision = u64::try_from(revision).unwrap_or(0);
        Ok(applied)
    }

    /// Where to go on after the change feed failed at `failed`, the drive's cursor, for the
    /// reason `failure`. Call it once for each failure that says something about the feed itself,
    /// never for one that asking again may change (offline, throttled, a server error). What is
    /// already in the tree stays, and nothing is ever deleted because of it.
    ///
    /// - A resync, another root, or a refused delta link starts a full enumeration. The engine
    ///   compares its end with the base as the [`ResyncKind`] says
    ///   ([`ResyncKind::UploadDifferences`] unless the provider said otherwise; a second one
    ///   before the first was reconciled keeps the more careful kind).
    /// - A refused next link, or a refused page, tries the sequence again from where it began;
    ///   the [`MAX_FAILURES`]th failure of a sequence of changes starts a full enumeration.
    /// - A refused link or a resync at the start of an enumeration leaves nothing to try, so it
    ///   is [`Recovery::GiveUp`] at once; and so is every failure after [`MAX_FAILURES`]. The
    ///   cursor it gives is where to go on when it is tried again, much later or when the user
    ///   asks.
    ///
    /// The count is kept across restarts of the program and starts again only when a sequence of
    /// changes completes: a drive whose enumerations succeed and whose delta links never work
    /// must not be listed in full at every check.
    ///
    /// # Errors
    ///
    /// [`Error::StaleCursor`] when `failed` is no longer the drive's cursor (nothing changes);
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn recover(
        &mut self,
        drive: DriveKey,
        failed: &Cursor,
        failure: Failure,
    ) -> Result<Recovery, Error> {
        let path = self.path.clone();
        let fail = |error| from_sqlite(&path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let row = drive_row(&transaction, drive)
            .map_err(fail)?
            .ok_or(Error::UnknownDrive)?;
        if cursor_of(drive, &row) != *failed {
            return Err(Error::StaleCursor);
        }
        let failures = row.failures.saturating_add(1);
        let enumerating = row.delta_link.is_none();
        let (step, give_up) = next_step(failure, &failed.position, enumerating, failures);
        match step {
            Step::Again => restart(&transaction, drive),
            Step::Enumerate(kind) => resync(&transaction, drive, kind),
        }
        .map_err(fail)?;
        transaction
            .execute(
                "UPDATE drive SET failures = ?2 WHERE drive_key = ?1",
                (drive.0, failures),
            )
            .map_err(fail)?;
        let row = drive_row(&transaction, drive)
            .map_err(fail)?
            .ok_or(Error::UnknownDrive)?;
        transaction.commit().map_err(fail)?;
        warn!(
            ?failure,
            failures,
            ?step,
            give_up,
            "the drive's change feed could not go on"
        );
        let next = cursor_of(drive, &row);
        Ok(if give_up {
            Recovery::GiveUp(next)
        } else {
            Recovery::Retry(next)
        })
    }

    /// Marks the drive's resync reconciled: the engine has compared the completed enumeration
    /// with its base. Returns whether one was pending.
    ///
    /// # Errors
    ///
    /// [`Error::Enumerating`] while the enumeration has not completed (the resync stays);
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn clear_resync(&mut self, drive: DriveKey) -> Result<bool, Error> {
        let path = self.path.clone();
        let fail = |error| from_sqlite(&path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let (pending, enumerating): (bool, bool) = transaction
            .query_row(
                "SELECT resync IS NOT NULL, delta_link IS NULL FROM drive WHERE drive_key = ?1",
                [drive.0],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(fail)?
            .ok_or(Error::UnknownDrive)?;
        if !pending {
            return Ok(false);
        }
        if enumerating {
            return Err(Error::Enumerating);
        }
        transaction
            .execute(
                "UPDATE drive SET resync = NULL WHERE drive_key = ?1",
                [drive.0],
            )
            .map_err(fail)?;
        transaction.commit().map_err(fail)?;
        Ok(true)
    }

    /// Starts the sequence in progress again without counting a failure: how the tests abandon an
    /// attempt.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn restart_uncounted(&mut self, drive: DriveKey) -> Result<Cursor, Error> {
        restart(&self.conn, drive).map_err(|error| from_sqlite(&self.path, error))?;
        self.cursor(drive)
    }

    /// Starts a full enumeration without counting a failure, for the tests.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn resync_uncounted(
        &mut self,
        drive: DriveKey,
        kind: ResyncKind,
    ) -> Result<Cursor, Error> {
        resync(&self.conn, drive, kind).map_err(|error| from_sqlite(&self.path, error))?;
        self.cursor(drive)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::plan_of;

    /// The statements that end a sequence find what they look for through an index, never by
    /// reading the whole drive for each folder. (`MISS` and the scan in `HOLD_ABOVE_PRESENT`
    /// read it once, from end to end.)
    #[test]
    fn the_end_of_a_sequence_reads_through_its_indexes() {
        let children =
            "SEARCH child USING INDEX remote_item_children (drive_key=? AND parent_id=?)";
        let by_id = "USING PRIMARY KEY (drive_key=? AND item_id=?)";
        for (sql, wanted) in [
            (
                GO_WITH_FOLDER,
                &[
                    "SEARCH remote_item USING COVERING INDEX remote_item_tombstones \
                     (drive_key=? AND seen_generation=?)",
                    children,
                    "SEARCH child USING INDEX remote_item_gone_children (drive_key=? AND parent_id=?",
                    by_id,
                ][..],
            ),
            (
                crate::answers::WENT_WITH,
                &[
                    "SEARCH child USING COVERING INDEX remote_item_children (drive_key=? AND parent_id=?)",
                    "SEARCH child USING COVERING INDEX remote_item_gone_children (drive_key=? AND parent_id=?",
                    by_id,
                ],
            ),
            (
                FOLDER_CAME_BACK,
                &["INDEX remote_item_turned (drive_key=? AND before=? AND state=?)"],
            ),
            (
                HOLD_ABOVE_PRESENT,
                &["COVERING INDEX remote_item_children (drive_key=?", by_id],
            ),
            (
                HOLD_ABOVE_UNANSWERED,
                &["INDEX remote_item_unanswered (drive_key=?)", by_id],
            ),
            (
                FOLDER_IS_NEW,
                &["INDEX remote_item_turned (drive_key=? AND before=? AND state=?)"],
            ),
            (RELEASE_HELD, &["INDEX remote_item_held (drive_key=?)"]),
            (FORGET_BEFORE, &["INDEX remote_item_turned (drive_key=?"]),
            (
                PRESENT_ROOT,
                &["USING INDEX remote_item_one_root (drive_key=?)"],
            ),
        ] {
            let plan = plan_of(sql);
            for wanted in wanted {
                assert!(plan.contains(wanted), "{sql}\nlacks {wanted}:\n{plan}");
            }
            for line in plan.lines() {
                // Reading a table of the statement's own (the walk's queue, a list of ids).
                let own = ["below", "held", "parents", "CONSTANT"]
                    .iter()
                    .any(|name| line.contains(name));
                assert!(own || !line.starts_with("SCAN"), "{sql}\n{plan}");
            }
        }
    }
}
