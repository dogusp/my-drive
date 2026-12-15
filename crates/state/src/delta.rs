//! Applying the provider's change feed: each page in one transaction together with its link,
//! so a crash leaves the tree and the cursor of the same page, never one without the other.
//!
//! # The cursor
//!
//! A drive's cursor is its `next_link` while a sequence is in progress, else its `delta_link`
//! once a sequence has completed, else the start of a full enumeration ([`Cursor`]). A page is
//! applied only with the cursor it was fetched with, so a page fetched before a restart or a
//! resync can never be applied after it.
//!
//! # Generations
//!
//! Each attempt at a sequence has a generation of its own: the drive's generation goes up when
//! a sequence completes, restarts or a full enumeration begins. Every item a page lists
//! carries the generation that listed it, so at its last page a sequence knows exactly what it
//! listed, and an item listed only by an abandoned attempt is not taken as listed.
//!
//! # Deleted folders
//!
//! A personal drive reports only a deleted folder, not what was in it; and Graph promises no
//! order within a sequence, so the folder's tombstone may come before or after the entries
//! that moved something out of it first. The tombstone alone therefore deletes nothing below
//! it: until the sequence's last page, what is below is present but unreachable (it has no
//! path), like any item whose parent has not arrived yet. When the last page is applied, every
//! present item below a folder the sequence reported deleted is deleted too, except what the
//! sequence listed itself (an item moved out, or listed as present below it) and what is below
//! that.
//!
//! # Full enumerations
//!
//! A sequence that starts without a delta link (the first, or after [`Store::begin_resync`])
//! lists every item that exists and, on Graph, not reliably the ones that were deleted. When it
//! completes, every present item it did not list becomes [`crate::ItemState::Missing`].

use rusqlite::{OptionalExtension as _, Transaction, TransactionBehavior};

use crate::{
    error::{Error, from_sqlite},
    ids::{DeltaLink, ItemId},
    model::{
        Applied, Cursor, DeltaItem, DeltaPage, ItemKind, PageLink, RemoteEntry, ResyncKind,
        Tombstone,
    },
    store::{DriveKey, Store},
};

/// A drive's cursor columns.
struct DriveRow {
    delta_link: Option<DeltaLink>,
    next_link: Option<DeltaLink>,
    generation: i64,
    revision: i64,
}

fn drive_row(conn: &rusqlite::Connection, drive: DriveKey) -> rusqlite::Result<Option<DriveRow>> {
    conn.query_row(
        "SELECT delta_link, next_link, generation, revision FROM drive WHERE drive_key = ?1",
        [drive.0],
        |row| {
            Ok(DriveRow {
                delta_link: row.get(0)?,
                next_link: row.get(1)?,
                generation: row.get(2)?,
                revision: row.get(3)?,
            })
        },
    )
    .optional()
}

fn cursor_of(row: &DriveRow) -> Cursor {
    match (&row.next_link, &row.delta_link) {
        (Some(next), _) => Cursor::Resume(next.clone()),
        (None, Some(delta)) => Cursor::Changes(delta.clone()),
        (None, None) => Cursor::Start,
    }
}

/// `value` as SQLite's signed integer.
fn to_sql_size(value: u64, id: &ItemId) -> Result<i64, Error> {
    i64::try_from(value)
        .map_err(|_| Error::InvalidPage(format!("the size of {id} is beyond any file")))
}

/// Checks the rules a page's entries must keep before anything is written.
fn check(page: &DeltaPage) -> Result<(), Error> {
    for item in &page.items {
        match item {
            DeltaItem::Present(entry) => {
                match (entry.kind, &entry.parent) {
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
            DeltaItem::Deleted(tombstone) => {
                if tombstone.kind == Some(ItemKind::Root) {
                    return Err(Error::InvalidPage(format!(
                        "the root {} is reported deleted",
                        tombstone.id
                    )));
                }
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

fn write_present(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    generation: i64,
    entry: &RemoteEntry,
    size: Option<i64>,
) -> rusqlite::Result<()> {
    transaction
        .prepare_cached(
            "INSERT INTO remote_item (drive_key, item_id, parent_id, name, kind, size, \
             content_hash, etag, ctag, modified_ms, state, seen_generation) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'present', ?11) \
             ON CONFLICT (drive_key, item_id) DO UPDATE SET parent_id = excluded.parent_id, \
             name = excluded.name, kind = excluded.kind, size = excluded.size, \
             content_hash = excluded.content_hash, etag = excluded.etag, ctag = excluded.ctag, \
             modified_ms = excluded.modified_ms, state = 'present', \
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

/// Whether `id` is the drive's present root: a drive's root is never deleted, so a tombstone
/// for it is a provider fault, and applying it would leave the whole tree without a path.
fn is_present_root(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    id: &ItemId,
) -> rusqlite::Result<bool> {
    transaction
        .prepare_cached(
            "SELECT 1 FROM remote_item WHERE drive_key = ?1 AND item_id = ?2 \
             AND kind = 'root' AND state = 'present'",
        )
        .and_then(|mut statement| statement.exists((drive.0, id)))
}

fn write_deleted(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    generation: i64,
    tombstone: &Tombstone,
) -> rusqlite::Result<()> {
    // What the provider leaves out keeps its last known value: a tombstone can still say what
    // was deleted, and where.
    transaction
        .prepare_cached(
            "INSERT INTO remote_item (drive_key, item_id, parent_id, name, kind, state, \
             seen_generation) VALUES (?1, ?2, ?3, ?4, ?5, 'deleted', ?6) \
             ON CONFLICT (drive_key, item_id) DO UPDATE SET \
             parent_id = coalesce(excluded.parent_id, parent_id), \
             name = coalesce(excluded.name, name), kind = coalesce(excluded.kind, kind), \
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

/// At the end of a sequence: what is still present below a folder the sequence reported
/// deleted, and was not listed by the sequence itself, went with the folder (see the module
/// documentation). The walk stops at an item the sequence listed, and `UNION` ends it on a
/// loop. Returns how many items it deleted.
fn delete_below_tombstones(
    transaction: &Transaction<'_>,
    drive: DriveKey,
    generation: i64,
) -> rusqlite::Result<usize> {
    transaction.execute(
        "WITH RECURSIVE below (item_id) AS ( \
           SELECT child.item_id FROM remote_item AS top JOIN remote_item AS child \
               ON child.drive_key = top.drive_key AND child.parent_id = top.item_id \
              AND child.state = 'present' AND child.seen_generation < ?2 \
            WHERE top.drive_key = ?1 AND top.state = 'deleted' AND top.seen_generation = ?2 \
           UNION \
           SELECT child.item_id FROM below JOIN remote_item AS child \
               ON child.drive_key = ?1 AND child.parent_id = below.item_id \
              AND child.state = 'present' AND child.seen_generation < ?2) \
         UPDATE remote_item SET state = 'deleted' \
          WHERE drive_key = ?1 AND state = 'present' AND item_id IN (SELECT item_id FROM below)",
        (drive.0, generation),
    )
}

/// A constraint an item broke (a second root) refuses the page; anything else is SQLite's.
fn item_error(path: &std::path::Path, error: rusqlite::Error) -> Error {
    if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) {
        Error::InvalidPage(format!("it breaks a rule of the tree: {error}"))
    } else {
        from_sqlite(path, error)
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
        Ok(cursor_of(&row))
    }

    /// Applies `page`, fetched with `fetched_with`, and its link, in one transaction: all of it
    /// or, on any error, nothing (the cursor does not move either).
    ///
    /// # Errors
    ///
    /// [`Error::StaleCursor`] when `fetched_with` is no longer the drive's cursor;
    /// [`Error::InvalidPage`] when the page breaks a rule of the tree; [`Error::UnknownDrive`],
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn apply_delta_page(
        &mut self,
        drive: DriveKey,
        fetched_with: &Cursor,
        page: &DeltaPage,
    ) -> Result<Applied, Error> {
        check(page)?;
        let path = self.path.clone();
        let fail = |error| from_sqlite(&path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let row = drive_row(&transaction, drive)
            .map_err(fail)?
            .ok_or(Error::UnknownDrive)?;
        if cursor_of(&row) != *fetched_with {
            return Err(Error::StaleCursor);
        }
        let mut applied = Applied::default();
        for item in &page.items {
            match item {
                DeltaItem::Present(entry) => {
                    if entry.kind != ItemKind::Root
                        && is_present_root(&transaction, drive, &entry.id).map_err(fail)?
                    {
                        return Err(Error::InvalidPage(format!(
                            "the root {} is listed as another kind",
                            entry.id
                        )));
                    }
                    let size = entry
                        .size
                        .map(|size| to_sql_size(size, &entry.id))
                        .transpose()?;
                    write_present(&transaction, drive, row.generation, entry, size)
                        .map_err(|error| item_error(&path, error))?;
                    applied.present += 1;
                }
                DeltaItem::Deleted(tombstone) => {
                    if is_present_root(&transaction, drive, &tombstone.id).map_err(fail)? {
                        return Err(Error::InvalidPage(format!(
                            "the root {} is reported deleted",
                            tombstone.id
                        )));
                    }
                    write_deleted(&transaction, drive, row.generation, tombstone)
                        .map_err(|error| item_error(&path, error))?;
                    applied.deleted += 1;
                }
            }
        }
        let revision = row.revision.saturating_add(1);
        match &page.link {
            PageLink::Next(next) => {
                transaction
                    .execute(
                        "UPDATE drive SET next_link = ?2, revision = ?3 WHERE drive_key = ?1",
                        (drive.0, next, revision),
                    )
                    .map_err(fail)?;
            }
            PageLink::Final(delta) => {
                applied.deleted +=
                    delete_below_tombstones(&transaction, drive, row.generation).map_err(fail)?;
                if row.delta_link.is_none() {
                    // A full enumeration lists the root; one that did not is not a whole answer,
                    // and would leave every item without a path.
                    let listed_root = transaction
                        .query_row(
                            "SELECT EXISTS (SELECT 1 FROM remote_item WHERE drive_key = ?1 \
                             AND kind = 'root' AND state = 'present' AND seen_generation = ?2)",
                            (drive.0, row.generation),
                            |row| row.get::<_, bool>(0),
                        )
                        .map_err(fail)?;
                    if !listed_root {
                        return Err(Error::InvalidPage(
                            "the full enumeration ended without listing the root".to_owned(),
                        ));
                    }
                    // A full enumeration ends: what it did not list is gone.
                    applied.missing = transaction
                        .execute(
                            "UPDATE remote_item SET state = 'missing' WHERE drive_key = ?1 \
                             AND state = 'present' AND seen_generation < ?2",
                            (drive.0, row.generation),
                        )
                        .map_err(fail)?;
                }
                transaction
                    .execute(
                        "UPDATE drive SET delta_link = ?2, next_link = NULL, complete = 1, \
                         generation = generation + 1, revision = ?3 WHERE drive_key = ?1",
                        (drive.0, delta, revision),
                    )
                    .map_err(fail)?;
                applied.completed = true;
            }
        }
        transaction.commit().map_err(fail)?;
        applied.revision = u64::try_from(revision).unwrap_or(0);
        Ok(applied)
    }

    /// Gives up the sequence in progress (its next link failed or expired) and starts it again,
    /// with a new generation, from the last delta link, or from the start when it was a full
    /// enumeration. Nothing in the tree changes: what the abandoned attempt applied stays, and
    /// the new attempt lists it again.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn restart_sequence(&mut self, drive: DriveKey) -> Result<Cursor, Error> {
        self.update_cursor(
            drive,
            "UPDATE drive SET next_link = NULL, generation = generation + 1 WHERE drive_key = ?1",
            None,
        )
    }

    /// Starts a full enumeration because the provider refused the delta link (Graph's
    /// `410 Gone` and its resync codes), and records why. The tree stays as it is until the
    /// enumeration completes; then items it did not list become [`crate::ItemState::Missing`].
    /// Nothing is ever deleted locally by this alone: the engine compares with the base and
    /// keeps its safety limits. A second resync before the first was reconciled keeps the more
    /// careful kind ([`ResyncKind::UploadDifferences`]).
    ///
    /// # Errors
    ///
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn begin_resync(&mut self, drive: DriveKey, kind: ResyncKind) -> Result<Cursor, Error> {
        self.update_cursor(
            drive,
            "UPDATE drive SET delta_link = NULL, next_link = NULL, generation = generation + 1, \
             resync = CASE WHEN resync = 'upload_differences' THEN resync ELSE ?2 END \
             WHERE drive_key = ?1",
            Some(kind.as_sql()),
        )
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

    fn update_cursor(
        &mut self,
        drive: DriveKey,
        sql: &str,
        resync: Option<&str>,
    ) -> Result<Cursor, Error> {
        let path = self.path.clone();
        let fail = |error| from_sqlite(&path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let changed = match resync {
            Some(kind) => transaction.execute(sql, (drive.0, kind)),
            None => transaction.execute(sql, [drive.0]),
        }
        .map_err(fail)?;
        if changed == 0 {
            return Err(Error::UnknownDrive);
        }
        let row = drive_row(&transaction, drive)
            .map_err(fail)?
            .ok_or(Error::UnknownDrive)?;
        transaction.commit().map_err(fail)?;
        Ok(cursor_of(&row))
    }
}
