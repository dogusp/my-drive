//! Opening, creating, setting aside and deleting an account's database (ARCHITECTURE §6, "The
//! state database").
//!
//! # The files
//!
//! `<folder>/<account id>.sqlite3`, with SQLite's `-wal` and `-shm` beside it; the folder is
//! `$XDG_STATE_HOME/my-drive/state`, 0700, and every file in it 0600. `<account id>.lock` is
//! locked for as long as a [`Store`] lives, so no second process works on the same database. The
//! final name only ever holds a whole, initialised database: a new one is built as `<name>.new`
//! (rollback journal, synced), then renamed into place without replacing anything, and the folder
//! synced. A `<name>.new` left by a crash is removed at the next open. On a file system that
//! cannot rename that way a file has both names for a moment (`Folder::rename_new`); a crash
//! then leaves both, and the next open drops the newer one and starts the step again.
//!
//! # Checks at open
//!
//! The SQLite library's version; the folder and the file (ours, not links); the file's
//! application id and schema version; `PRAGMA integrity_check`, which also checks the schema's
//! `CHECK`s (every rule this crate applies when it reads a value back), and `foreign_key_check`;
//! that every text is UTF-8; the account it belongs to. A file SQLite calls damaged or not a database, one that fails the
//! checks, or one that holds no my-drive data under the final name is **set aside**: renamed to
//! `<name>.unreadable-<unix seconds>` with its `-wal`, `-shm` and `-journal`. Any other failure
//! (I/O, a lock, a full disk, a newer schema, another program's or another account's file) leaves
//! it where it is.
//!
//! # Replacing a database
//!
//! An account's exclusions and sync roots are in its database and nowhere else, so an empty one
//! must never pass for an account that is simply new. The new database is therefore built whole,
//! with the record of what it replaces, before the old file is touched: a full disk then leaves
//! the old one in place, to be tried again. Only then is the old one renamed aside and the new one
//! renamed into place. A crash between the two leaves no database but a copy set aside, and that
//! is how the next open knows ([`OpenEvent::Replaced`], and [`Origin`] in the new database for as
//! long as it lives). A database that is gone is noticed by a caller that knew it, or by the log
//! it left behind ([`OpenEvent::Lost`]). An empty state then means "nothing known yet", never "everything
//! deleted": the engine compares only with what it knows, and a new remote tree is incomplete
//! until a full enumeration ends.
//!
//! At most [`MAX_SET_ASIDE`] copies are kept, or a failing disk would fill itself with them. The
//! ones that hold no choice of the user's go first: a database made in place of an unreadable one
//! is often unreadable before anyone has used it. Of the ones that cannot be read at all the
//! oldest is kept, the database the user had when it began, and of those that show choices the
//! newest. Which copy is older is in their names, which only ever count up, whatever the clock
//! says.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, config::DbConfig, types::ValueRef};
use tracing::{info, warn};

use crate::{
    error::{Error, from_sqlite, is_constraint, is_corruption},
    folder::{Entry, Folder, Lock},
    ids::{AccountKey, DatabaseId, DriveId},
    model::HashKind,
    schema,
    steps::step,
};

/// The oldest SQLite this crate runs with: the oldest libsqlite3-sys builds against. Only a
/// distribution's own library can be older (the bundled one is newer).
const MIN_SQLITE: i32 = 3_045_003;
const MIN_SQLITE_TEXT: &str = "3.45.3";

/// How long a statement waits for another connection's lock before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The same on a file system without the write-ahead log, where a reader waits for a whole page of
/// changes to be written, and the writer for the readers. The longest write measured in review
/// took 6.7 seconds.
const REMOTE_BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// The largest the write-ahead log stays after a checkpoint, in bytes.
const WAL_SIZE_LIMIT: i64 = 32 * 1024 * 1024;

/// How many unreadable databases are kept for each account (the module documentation says which).
pub const MAX_SET_ASIDE: usize = 5;

/// What follows a database's name in the name of a copy set aside, before the time.
const UNREADABLE: &str = ".unreadable-";
/// What follows it in the name of SQLite files found without their database.
const ORPHANED: &str = ".orphaned-";

/// The files SQLite keeps beside a database.
const SIDECARS: [&str; 3] = ["-wal", "-shm", "-journal"];

/// A drive in a database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DriveKey(pub(crate) i64);

/// How a database came to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// Created for an account that had none.
    New,
    /// Created in place of one that could not be read, which was set aside under this file
    /// name in the same folder. Kept in the database, so the fact survives a restart.
    ReplacedUnreadable {
        /// The set-aside file's name.
        set_aside_as: String,
    },
    /// Created because there had been one and it was gone, with nothing set aside.
    Lost,
}

/// What a database is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreInfo {
    /// Made with the file: the core keeps it to notice a database that was lost or exchanged.
    pub database_id: DatabaseId,
    /// The account it belongs to.
    pub account: AccountKey,
    /// When it was created, seconds since 1970.
    pub created_at: i64,
    /// How it came to be.
    pub origin: Origin,
}

/// What [`Store::open`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OpenEvent {
    /// The account's database was there and passed every check.
    Opened,
    /// The account had no database: a new, empty one was made.
    Created,
    /// The database could not be read: it was set aside, not deleted, and a new one made. The
    /// exclusions, the sync roots and the base are not known any more.
    Replaced {
        /// Where the old one is now.
        set_aside: PathBuf,
        /// What was wrong with it.
        reason: String,
    },
    /// The account had a database (the caller knew it, or its log is still there), and it is gone,
    /// with no copy set aside: a new one was made. As after [`Replaced`](Self::Replaced), what it
    /// held is not known any more.
    Lost,
    /// A good database of this account is there, but not the one the caller knew: a replacement
    /// it was never told of (the program stopped too early; [`StoreInfo::origin`] says), or a
    /// file put there by hand. What the caller has kept about the old one does not hold for it.
    Exchanged,
}

/// An opened database and what opening it found.
#[derive(Debug)]
pub struct Opened {
    /// The database.
    pub store: Store,
    /// What opening it found; anything but [`OpenEvent::Opened`] is worth telling the user.
    pub event: OpenEvent,
}

/// One account's state database: the connection that writes it.
///
/// Blocking: the daemon runs it on a thread of its own or in `spawn_blocking`. One `Store` per
/// account at a time, in all processes: it holds the account's lock until it is dropped. Readers
/// on other threads use [`Store::reader`].
#[derive(Debug)]
pub struct Store {
    // Closed before the lock is released: fields are dropped in this order.
    pub(crate) conn: Connection,
    pub(crate) path: PathBuf,
    info: StoreInfo,
    /// On a file system of another machine, where readers and the writer wait for each other.
    remote: bool,
    /// None only for a database in memory.
    lock: Option<Lock>,
}

/// A read-only connection to a store's database, for another thread (the daemon answering a
/// D-Bus call while the engine writes). With the write-ahead log it reads the last committed
/// state without waiting for the writer.
#[derive(Debug)]
pub struct Reader {
    pub(crate) conn: Connection,
    pub(crate) path: PathBuf,
}

/// What a connection is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Writer,
    Reader,
}

/// The outcome of trying to open an existing file.
enum Attempt {
    Opened(Store),
    /// Unreadable: set it aside.
    Unreadable(String),
    Failed(Error),
}

/// Seconds since 1970, now.
pub(crate) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Checks the SQLite library's version.
fn check_library(version: i32, text: &str) -> Result<(), Error> {
    if version < MIN_SQLITE {
        Err(Error::SqliteTooOld {
            found: text.to_owned(),
            required: MIN_SQLITE_TEXT,
        })
    } else {
        Ok(())
    }
}

/// Sets what every connection needs; see ARCHITECTURE §6, "The state database", for why.
fn configure(conn: &Connection, role: Role) -> rusqlite::Result<()> {
    // No SQL can corrupt the file on purpose (writable_schema, shadow tables).
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    // Double-quoted strings are identifiers only, never strings.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)?;
    // Functions in the schema run only when they are harmless.
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    // Damage in a page is found when the page is read, not passed on.
    conn.pragma_update(None, "cell_size_check", true)?;
    match role {
        Role::Writer => {
            // A commit is on the disk when it returns: every plan step is recorded before it
            // runs (sync-safety, invariant 6), and that record must survive a power cut.
            conn.pragma_update(None, "synchronous", "FULL")?;
            // Deleted rows (upload addresses, later) are overwritten, not left in free pages.
            conn.pragma_update(None, "secure_delete", true)?;
            conn.pragma_update(None, "journal_size_limit", WAL_SIZE_LIMIT)?;
        }
        Role::Reader => conn.pragma_update(None, "query_only", true)?,
    }
    Ok(())
}

/// The flags every connection opens with: no links followed, no `file:` addresses, no
/// creating (a new file is made by [`Folder::create_new`] first).
fn flags(role: Role) -> OpenFlags {
    let access = match role {
        Role::Writer => OpenFlags::SQLITE_OPEN_READ_WRITE,
        Role::Reader => OpenFlags::SQLITE_OPEN_READ_ONLY,
    };
    access | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_NO_MUTEX
}

/// A new database id: 128 random bits as 32 hexadecimal digits.
fn new_database_id() -> Result<DatabaseId, Error> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| Error::Io {
        what: "create",
        path: PathBuf::from("the database id"),
        source: std::io::Error::other(error.to_string()),
    })?;
    let text = bytes
        .iter()
        .fold(String::with_capacity(32), |mut text, byte| {
            // Writing to a `String` cannot fail.
            let _ = std::fmt::Write::write_fmt(&mut text, format_args!("{byte:02x}"));
            text
        });
    DatabaseId::new(&text).map_err(|error| Error::Io {
        what: "create",
        path: PathBuf::from("the database id"),
        source: std::io::Error::other(error.to_string()),
    })
}

/// The `store` row: database id, account id, creation time, origin, replaced file.
type StoreRow = (String, String, i64, String, Option<String>);

/// Reads the `store` row.
fn read_info(conn: &Connection) -> rusqlite::Result<Option<StoreRow>> {
    conn.query_row(
        "SELECT database_id, account_id, created_at, origin, replaced_file FROM store",
        [],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )
    .optional()
}

/// The info of a `store` row, or why it cannot be used.
fn parse_info(row: StoreRow) -> Result<StoreInfo, String> {
    let (database_id, account, created_at, origin, replaced_file) = row;
    let account = AccountKey::new(&account).map_err(|error| error.to_string())?;
    let origin = match (origin.as_str(), replaced_file) {
        ("new", None) => Origin::New,
        ("lost", None) => Origin::Lost,
        ("replaced_unreadable", Some(set_aside_as)) => Origin::ReplacedUnreadable { set_aside_as },
        _ => return Err("its record of how it was made is not one this version knows".to_owned()),
    };
    let database_id = DatabaseId::new(&database_id).map_err(|error| error.to_string())?;
    Ok(StoreInfo {
        database_id,
        account,
        created_at,
        origin,
    })
}

/// Runs a full `integrity_check` and `foreign_key_check`: `Ok(None)` when both pass,
/// `Ok(Some(what))` when they found damage.
fn integrity(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let mut statement = conn.prepare("PRAGMA integrity_check")?;
    let report: Vec<String> = statement
        .query_map([], |row| row.get(0))?
        .take(10)
        .collect::<rusqlite::Result<_>>()?;
    if report != ["ok"] {
        return Ok(Some(format!("integrity check: {}", report.join("; "))));
    }
    let broken: Option<String> = conn
        .query_row("PRAGMA foreign_key_check", [], |row| row.get(0))
        .optional()?;
    if let Some(table) = broken {
        return Ok(Some(format!("a reference in {table} points at nothing")));
    }
    broken_text(conn)
}

/// The first table with a text that is not UTF-8, which no check of SQLite's finds and which would
/// fail each time it is read.
fn broken_text(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let tables: Vec<String> = conn
        .prepare(
            "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT GLOB 'sqlite_*'",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    for table in tables {
        let mut statement = conn.prepare(&format!("SELECT * FROM \"{table}\""))?;
        let columns = statement.column_count();
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            for column in 0..columns {
                if let ValueRef::Text(text) = row.get_ref(column)?
                    && std::str::from_utf8(text).is_err()
                {
                    return Ok(Some(format!("a text in {table} is not UTF-8")));
                }
            }
        }
    }
    Ok(None)
}

impl Store {
    /// Opens `account`'s database in `folder` (`$XDG_STATE_HOME/my-drive/state`), creating the
    /// folder and the database when needed, and setting an unreadable one aside (see the
    /// module documentation). `known` is the id of the database the caller last used for the
    /// account, if it ever had one ([`StoreInfo::database_id`]): with it, a database that is gone
    /// or was exchanged is reported instead of passing for a new account's. Blocking.
    ///
    /// # Errors
    ///
    /// [`Error::InUse`] when another process has it open; [`Error::SqliteTooOld`],
    /// [`Error::NotOurs`], [`Error::Foreign`], [`Error::OtherAccount`], [`Error::Newer`]: nothing
    /// was changed. [`Error::Io`], [`Error::Unavailable`] (a full disk, a permission): the
    /// database's content is as it was, and opening again goes on from there; when an unreadable
    /// one was being replaced, it is either still in place or already set aside, and the next open
    /// reports the replacement either way. [`Error::Corrupt`] only when a database just made fails
    /// its own checks (a failing disk).
    pub fn open(
        folder: &Path,
        account: &AccountKey,
        known: Option<&DatabaseId>,
    ) -> Result<Opened, Error> {
        check_library(rusqlite::version_number(), rusqlite::version())?;
        let folder = Folder::open(folder)?;
        let name = file_name(account);
        let lock = take_lock(&folder, account)?;
        remove_unfinished(&folder, &name)?;
        undo_half_set_aside(&folder, &name)?;
        for sidecar in SIDECARS {
            folder.entry(&format!("{name}{sidecar}"))?;
        }
        let (mut store, event) = match folder.entry(&name)? {
            Entry::Absent => create_missing(&folder, &name, account, known)?,
            Entry::File => match open_existing(&folder, &name, account) {
                Attempt::Opened(store) => {
                    let event = match known {
                        Some(known) if *known != store.info.database_id => OpenEvent::Exchanged,
                        _ => OpenEvent::Opened,
                    };
                    (store, event)
                }
                Attempt::Failed(error) => return Err(error),
                Attempt::Unreadable(reason) => replace(&folder, &name, account, reason)?,
            },
        };
        store.lock = Some(lock);
        Ok(Opened { store, event })
    }

    /// Deletes everything the state folder has of `account`: its database, SQLite's files beside
    /// it, the copies set aside, and the lock file. For an account the user removes: names of the
    /// user's files are in all of them. Deleting what is not there is a success, so after an
    /// error, or a crash, it is called again until it succeeds. Blocking.
    ///
    /// Readers of the account ([`Store::reader`]) are closed first: they would go on reading the
    /// deleted file.
    ///
    /// The account inside the file has to be this one, as at opening: a file put there by hand is
    /// not deleted for its name. One that cannot be read is: it is under the account's name, it is
    /// most likely the account's, and it would keep the names of the user's files on the disk
    /// after they asked for them to be removed, with nothing in the app left to remove it.
    ///
    /// # Errors
    ///
    /// [`Error::InUse`] while a [`Store`] has it open, here or in another process,
    /// [`Error::OtherAccount`], [`Error::Foreign`], [`Error::Unavailable`] (it could not be looked
    /// at now): nothing is deleted. [`Error::NotOurs`], [`Error::Io`]: some of it may be deleted
    /// already.
    pub fn delete(folder: &Path, account: &AccountKey) -> Result<(), Error> {
        let folder = Folder::open(folder)?;
        let name = file_name(account);
        let _lock = take_lock(&folder, account)?;
        if folder.entry(&name)? == Entry::File {
            may_delete(&folder.file(&name), account)?;
        }
        // The copies first and the database last: while the database is there, opening the
        // account again finds it, and not a copy that says one was lost.
        for prefix in [UNREADABLE, ORPHANED] {
            for copy in folder.names(&format!("{name}{prefix}"))? {
                step("remove a copy")?;
                folder.remove_ours(&copy)?;
            }
        }
        remove_unfinished(&folder, &name)?;
        step("remove the database")?;
        folder.remove_ours(&name)?;
        for sidecar in SIDECARS {
            step("remove a file beside the database")?;
            folder.remove_ours(&format!("{name}{sidecar}"))?;
        }
        step("remove the lock")?;
        folder.remove_ours(&lock_name(account))?;
        folder.sync()
    }

    /// A database in memory, for the fuzz target and tests.
    #[cfg(any(test, feature = "fuzzing"))]
    pub(crate) fn in_memory(account: &AccountKey) -> Result<Self, Error> {
        let path = PathBuf::from(":memory:");
        let fail = |error| from_sqlite(&path, error);
        let mut conn = Connection::open_in_memory().map_err(fail)?;
        configure(&conn, Role::Writer).map_err(fail)?;
        schema::migrate(&mut conn).map_err(fail)?;
        let database_id = new_database_id()?;
        let created_at = now_secs();
        conn.execute(
            "INSERT INTO store (singleton, database_id, account_id, created_at, origin) \
             VALUES (1, ?1, ?2, ?3, 'new')",
            (database_id.as_str(), account.as_str(), created_at),
        )
        .map_err(fail)?;
        Ok(Self {
            conn,
            path,
            info: StoreInfo {
                database_id,
                account: account.clone(),
                created_at,
                origin: Origin::New,
            },
            remote: false,
            lock: None,
        })
    }

    /// The database file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What the database is.
    #[must_use]
    pub fn info(&self) -> &StoreInfo {
        &self.info
    }

    /// A read-only connection to the same database, for another thread.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`]; [`Error::Corrupt`] when the file at the path is no longer this
    /// database.
    pub fn reader(&self) -> Result<Reader, Error> {
        let fail = |error| from_sqlite(&self.path, error);
        let conn = Connection::open_with_flags(&self.path, flags(Role::Reader)).map_err(fail)?;
        configure(&conn, Role::Reader).map_err(fail)?;
        if self.remote {
            conn.busy_timeout(REMOTE_BUSY_TIMEOUT).map_err(fail)?;
        }
        let id: Option<String> = conn
            .query_row("SELECT database_id FROM store", [], |row| row.get(0))
            .optional()
            .map_err(fail)?;
        if id.as_deref() != Some(self.info.database_id.as_str()) {
            return Err(Error::Corrupt {
                path: self.path.clone(),
                detail: "the file was replaced while in use".to_owned(),
            });
        }
        Ok(Reader {
            conn,
            path: self.path.clone(),
        })
    }

    /// Runs SQLite's full integrity check now (it runs at every open too).
    ///
    /// # Errors
    ///
    /// [`Error::Corrupt`] when it finds damage, [`Error::Unavailable`] when it cannot run.
    pub fn check_integrity(&self) -> Result<(), Error> {
        match integrity(&self.conn).map_err(|error| from_sqlite(&self.path, error))? {
            None => Ok(()),
            Some(detail) => Err(Error::Corrupt {
                path: self.path.clone(),
                detail,
            }),
        }
    }

    /// Adds `drive` to the database, or finds it there.
    ///
    /// # Errors
    ///
    /// [`Error::HashKindChanged`] when it is there with another hash kind;
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn add_drive(&mut self, drive: &DriveId, hash: HashKind) -> Result<DriveKey, Error> {
        let fail = |error| from_sqlite(&self.path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(fail)?;
        let found: Option<(i64, String)> = transaction
            .query_row(
                "SELECT drive_key, hash_kind FROM drive WHERE drive_id = ?1",
                [drive],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(fail)?;
        let key = if let Some((key, kind)) = found {
            if HashKind::from_sql(&kind) != Some(hash) {
                return Err(Error::HashKindChanged);
            }
            key
        } else {
            transaction
                .execute(
                    "INSERT INTO drive (drive_id, hash_kind) VALUES (?1, ?2)",
                    (drive, hash.as_sql()),
                )
                .map_err(fail)?;
            transaction.last_insert_rowid()
        };
        transaction.commit().map_err(fail)?;
        Ok(DriveKey(key))
    }

    /// The drive `drive`, if it is in the database.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn drive(&self, drive: &DriveId) -> Result<Option<DriveKey>, Error> {
        find_drive(&self.conn, &self.path, drive)
    }

    /// Removes everything known of `drive`, its tree and its exclusions: for a drive the account
    /// does not have any more, because another one was put in its place. Its key is never given to
    /// another drive, so what is still under way for it is refused.
    ///
    /// # Errors
    ///
    /// [`Error::DriveHasRoots`] while a folder is bound to it (nothing is removed: what becomes
    /// of the folder is decided first); [`Error::UnknownDrive`], [`Error::Unavailable`],
    /// [`Error::Corrupt`].
    pub fn remove_drive(&mut self, drive: DriveKey) -> Result<(), Error> {
        match self
            .conn
            .execute("DELETE FROM drive WHERE drive_key = ?1", [drive.0])
        {
            Ok(0) => Err(Error::UnknownDrive),
            Ok(_) => Ok(()),
            Err(error) if is_constraint(&error) => Err(Error::DriveHasRoots),
            Err(error) => Err(from_sqlite(&self.path, error)),
        }
    }

    /// Closes the database, checkpointing its write-ahead log.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`] when SQLite could not close it cleanly (what is committed is
    /// safe either way).
    pub fn close(self) -> Result<(), Error> {
        let path = self.path;
        self.conn
            .close()
            .map_err(|(_, error)| from_sqlite(&path, error))
    }
}

impl Reader {
    /// The drive `drive`, if it is in the database.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn drive(&self, drive: &DriveId) -> Result<Option<DriveKey>, Error> {
        find_drive(&self.conn, &self.path, drive)
    }
}

fn find_drive(conn: &Connection, path: &Path, drive: &DriveId) -> Result<Option<DriveKey>, Error> {
    conn.query_row(
        "SELECT drive_key FROM drive WHERE drive_id = ?1",
        [drive],
        |row| row.get(0),
    )
    .optional()
    .map(|key| key.map(DriveKey))
    .map_err(|error| from_sqlite(path, error))
}

/// The name of `account`'s database.
fn file_name(account: &AccountKey) -> String {
    format!("{account}.sqlite3")
}

/// The name of the file whose lock says who works on `account`'s database.
fn lock_name(account: &AccountKey) -> String {
    format!("{account}.lock")
}

fn take_lock(folder: &Folder, account: &AccountKey) -> Result<Lock, Error> {
    folder
        .lock(&lock_name(account))?
        .ok_or_else(|| Error::InUse {
            path: folder.file(&file_name(account)),
        })
}

/// The name a database is built under before it is renamed into place.
fn unfinished(name: &str) -> String {
    format!("{name}.new")
}

/// When a copy of `name` was set aside, and its number among those of that second; `None` for
/// any other file, SQLite's files beside a copy included.
fn set_aside_at(name: &str, copy: &str) -> Option<(u64, u32)> {
    let rest = copy.strip_prefix(name)?.strip_prefix(UNREADABLE)?;
    match rest.split_once('-') {
        None => Some((rest.parse().ok()?, 0)),
        Some((time, number)) => Some((time.parse().ok()?, number.parse().ok()?)),
    }
}

/// The copies of `name` set aside, the oldest first.
fn copies(folder: &Folder, name: &str) -> Result<Vec<String>, Error> {
    let mut copies: Vec<((u64, u32), String)> = folder
        .names(&format!("{name}{UNREADABLE}"))?
        .into_iter()
        .filter_map(|copy| Some((set_aside_at(name, &copy)?, copy)))
        .collect();
    copies.sort();
    Ok(copies.into_iter().map(|(_, copy)| copy).collect())
}

/// Removes a database a crash left half built, with SQLite's files beside it.
fn remove_unfinished(folder: &Folder, name: &str) -> Result<(), Error> {
    let building = unfinished(name);
    for sidecar in SIDECARS {
        folder.remove_ours(&format!("{building}{sidecar}"))?;
    }
    folder.remove_ours(&building)
}

/// A database being set aside when the program stopped can have both names (see the module
/// documentation, "The files"): it goes back to where it was, and is set aside again.
fn undo_half_set_aside(folder: &Folder, name: &str) -> Result<(), Error> {
    for copy in copies(folder, name)? {
        if folder.is_one_file(name, &copy)? {
            folder.remove_ours(&copy)?;
        }
    }
    Ok(())
}

/// Whether a file beside `name`, or one found without it before, shows that there was a database.
fn left_a_trace(folder: &Folder, name: &str) -> Result<bool, Error> {
    for sidecar in SIDECARS {
        if folder.entry(&format!("{name}{sidecar}"))? == Entry::File {
            return Ok(true);
        }
    }
    Ok(!folder.names(&format!("{name}{ORPHANED}"))?.is_empty())
}

/// The name to set `name` aside under: later than every copy there is, whatever the clock says.
fn next_copy(folder: &Folder, name: &str) -> Result<String, Error> {
    let now = u64::try_from(now_secs()).unwrap_or(0);
    let last = copies(folder, name)?
        .pop()
        .and_then(|copy| set_aside_at(name, &copy));
    let (time, first) = match last {
        Some((time, number)) if time >= now => (time, number.saturating_add(1)),
        _ => (now, 0),
    };
    folder.free_name(&format!("{name}{UNREADABLE}{time}"), first, &SIDECARS)
}

/// Opens the database at `path` only to look at it: nothing is written, not even beside it, and
/// its log is not read.
fn peek(path: &Path) -> rusqlite::Result<Connection> {
    use std::os::unix::ffi::OsStrExt as _;
    let mut address = String::from("file:");
    for byte in path.as_os_str().as_bytes() {
        // Writing to a `String` cannot fail.
        let _ = std::fmt::Write::write_fmt(&mut address, format_args!("%{byte:02X}"));
    }
    address.push_str("?immutable=1");
    let conn =
        Connection::open_with_flags(address, flags(Role::Reader) | OpenFlags::SQLITE_OPEN_URI)?;
    configure(&conn, Role::Reader)?;
    Ok(conn)
}

/// Whether the database at `path` may be deleted as `account`'s (see [`Store::delete`]).
fn may_delete(path: &Path, account: &AccountKey) -> Result<(), Error> {
    let look = || -> rusqlite::Result<(i32, Option<String>)> {
        let conn = peek(path)?;
        let application = schema::application_id(&conn)?;
        if application == 0 && schema::version(&conn)? == 0 {
            // Blank, as a truncated file is: opening would set it aside.
            return Ok((schema::APPLICATION_ID, None));
        }
        if application != schema::APPLICATION_ID {
            return Ok((application, None));
        }
        let owner = conn
            .query_row("SELECT account_id FROM store", [], |row| row.get(0))
            .optional()?;
        Ok((application, owner))
    };
    match look() {
        // Without a record of whose it is.
        Ok((schema::APPLICATION_ID, None)) => Ok(()),
        Ok((schema::APPLICATION_ID, Some(owner))) if owner == account.as_str() => Ok(()),
        Ok((schema::APPLICATION_ID, Some(_))) => Err(Error::OtherAccount {
            path: path.to_owned(),
        }),
        Ok(_) => Err(Error::Foreign {
            path: path.to_owned(),
        }),
        // Not readable as a database of ours: damaged, or without the table.
        Err(error)
            if is_corruption(&error)
                || error.sqlite_error_code() == Some(rusqlite::ErrorCode::Unknown)
                || matches!(
                    error,
                    rusqlite::Error::InvalidColumnType(..)
                        | rusqlite::Error::FromSqlConversionFailure(..)
                ) =>
        {
            Ok(())
        }
        Err(error) => Err(from_sqlite(path, error)),
    }
}

/// Makes the database of an account that has none: a new account's, unless `known`, a copy set
/// aside or a log left behind says there was one.
fn create_missing(
    folder: &Folder,
    name: &str,
    account: &AccountKey,
    known: Option<&DatabaseId>,
) -> Result<(Store, OpenEvent), Error> {
    let copy = copies(folder, name)?.pop();
    let (origin, event) = match (copy, known) {
        (Some(copy), _) => (
            Origin::ReplacedUnreadable {
                set_aside_as: copy.clone(),
            },
            OpenEvent::Replaced {
                set_aside: folder.file(&copy),
                reason: "it could not be read and was set aside before".to_owned(),
            },
        ),
        (None, Some(_)) => (Origin::Lost, OpenEvent::Lost),
        (None, None) if left_a_trace(folder, name)? => (Origin::Lost, OpenEvent::Lost),
        (None, None) => (Origin::New, OpenEvent::Created),
    };
    match &event {
        OpenEvent::Created => info!("a new state database was created"),
        event => warn!(?event, "the state database was gone; a new one is made"),
    }
    build_unfinished(folder, name, account, &origin)?;
    // A write-ahead log left under the final name would be replayed into the new file. When a
    // crash came between setting a database aside and its log, the log belongs to the copy.
    let copy = match &origin {
        Origin::ReplacedUnreadable { set_aside_as } => Some(set_aside_as.as_str()),
        Origin::New | Origin::Lost => None,
    };
    move_orphaned_sidecars(folder, name, copy)?;
    let store = put_in_place(folder, name, account)?;
    Ok((store, event))
}

/// Replaces the unreadable database `name`, setting it aside (see the module documentation,
/// "Replacing a database").
fn replace(
    folder: &Folder,
    name: &str,
    account: &AccountKey,
    reason: String,
) -> Result<(Store, OpenEvent), Error> {
    let copy = next_copy(folder, name)?;
    build_unfinished(
        folder,
        name,
        account,
        &Origin::ReplacedUnreadable {
            set_aside_as: copy.clone(),
        },
    )?;
    step("set the database aside")?;
    rename(folder, name, &copy)?;
    for sidecar in SIDECARS {
        let from = format!("{name}{sidecar}");
        if folder.entry(&from)? == Entry::File {
            step("set a file beside the database aside")?;
            rename(folder, &from, &format!("{copy}{sidecar}"))?;
        }
    }
    step("sync the folder")?;
    folder.sync()?;
    warn!(
        file = %copy,
        reason = %reason,
        "the state database could not be read; it was set aside and a new one made"
    );
    let store = put_in_place(folder, name, account)?;
    forget_copies(folder, name, &copy);
    Ok((
        store,
        OpenEvent::Replaced {
            set_aside: folder.file(&copy),
            reason,
        },
    ))
}

/// What a copy set aside shows of the user's choices (exclusions and sync roots).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choices {
    /// It can be read that far, and holds none.
    None,
    /// It cannot be told.
    Unknown,
    /// It holds some.
    Some,
}

fn choices(folder: &Folder, copy: &str) -> Choices {
    let count = peek(&folder.file(copy)).and_then(|conn| {
        conn.query_row(
            "SELECT (SELECT count(*) FROM excluded_folder) + (SELECT count(*) FROM sync_root)",
            [],
            |row| row.get::<_, i64>(0),
        )
    });
    match count {
        // A log beside it, which was not read, may hold them.
        Ok(0) => {
            let has_log = ["-wal", "-journal"]
                .iter()
                .any(|log| folder.entry(&format!("{copy}{log}")).ok() != Some(Entry::Absent));
            if has_log {
                Choices::Unknown
            } else {
                Choices::None
            }
        }
        Err(_) => Choices::Unknown,
        Ok(_) => Choices::Some,
    }
}

/// Which of `copies`, the oldest first, to remove so that [`MAX_SET_ASIDE`] are left (see the
/// module documentation). The newest was just made, and always stays.
fn surplus(copies: &[(String, Choices)]) -> Vec<&str> {
    let surplus = copies.len().saturating_sub(MAX_SET_ASIDE);
    let Some((_, older)) = copies.split_last() else {
        return Vec::new();
    };
    let of = |wanted: Choices| {
        older
            .iter()
            .filter(move |(_, choices)| *choices == wanted)
            .map(|(copy, _)| copy.as_str())
    };
    let shown = of(Choices::Some).count();
    of(Choices::None)
        .chain(of(Choices::Unknown).skip(1))
        .chain(of(Choices::Some).take(shown.saturating_sub(1)))
        .take(surplus)
        .collect()
}

/// Removes the copies beyond [`MAX_SET_ASIDE`], never `newest`. What cannot be removed now is
/// tried again when the next one is set aside; the new database is good either way.
fn forget_copies(folder: &Folder, name: &str, newest: &str) {
    let forget = || -> Result<(), Error> {
        let copies = copies(folder, name)?;
        if copies.len() <= MAX_SET_ASIDE {
            return Ok(());
        }
        let copies: Vec<(String, Choices)> = copies
            .into_iter()
            .map(|copy| {
                let choices = choices(folder, &copy);
                (copy, choices)
            })
            .collect();
        for copy in surplus(&copies).into_iter().filter(|copy| *copy != newest) {
            step("remove an old copy")?;
            folder.remove_ours(copy)?;
            for sidecar in SIDECARS {
                folder.remove_ours(&format!("{copy}{sidecar}"))?;
            }
        }
        Ok(())
    };
    if let Err(error) = forget() {
        warn!(%error, "old copies of an unreadable state database could not be removed");
    }
}

/// Renames `from` to `to`, which was free a moment ago; the folder is the user's alone and the
/// account is locked, so nothing should have taken it since.
fn rename(folder: &Folder, from: &str, to: &str) -> Result<(), Error> {
    if folder.rename_new(from, to)? {
        return Ok(());
    }
    Err(Error::Io {
        what: "rename",
        path: folder.file(to),
        source: std::io::ErrorKind::AlreadyExists.into(),
    })
}

/// Builds a new database for `account` as `<name>.new`, whole and synced.
fn build_unfinished(
    folder: &Folder,
    name: &str,
    account: &AccountKey,
    origin: &Origin,
) -> Result<(), Error> {
    let building = unfinished(name);
    step("create the new database")?;
    folder.create_new(&building)?;
    let built = step("write the new database")
        .and_then(|()| build(folder, &building, account, origin))
        .and_then(|()| step("sync the new database"))
        .and_then(|()| folder.sync_file(&building));
    if built.is_err() {
        // Best effort: whatever is left is removed at the next open anyway.
        let _ = remove_unfinished(folder, name);
    }
    built
}

/// Renames the finished `<name>.new` to `name` and opens it.
fn put_in_place(folder: &Folder, name: &str, account: &AccountKey) -> Result<Store, Error> {
    step("put the new database in place")?;
    rename(folder, &unfinished(name), name)?;
    step("sync the folder")?;
    folder.sync()?;
    step("open the new database")?;
    match open_existing(folder, name, account) {
        Attempt::Opened(store) => Ok(store),
        Attempt::Failed(error) => Err(error),
        Attempt::Unreadable(detail) => Err(Error::Corrupt {
            path: folder.file(name),
            detail,
        }),
    }
}

/// Writes the schema and the `store` row into the empty file `building`.
fn build(
    folder: &Folder,
    building: &str,
    account: &AccountKey,
    origin: &Origin,
) -> Result<(), Error> {
    let path = folder.file(building);
    let fail = |error| from_sqlite(&path, error);
    let mut conn = Connection::open_with_flags(&path, flags(Role::Writer)).map_err(fail)?;
    configure(&conn, Role::Writer).map_err(fail)?;
    // Built with a rollback journal, which is gone once committed, so the one file is the
    // whole database when it is renamed; it switches to the write-ahead log when opened.
    conn.pragma_update(None, "journal_mode", "DELETE")
        .map_err(fail)?;
    schema::migrate(&mut conn).map_err(fail)?;
    let (origin, replaced) = match origin {
        Origin::New => ("new", None),
        Origin::Lost => ("lost", None),
        Origin::ReplacedUnreadable { set_aside_as } => {
            ("replaced_unreadable", Some(set_aside_as.as_str()))
        }
    };
    conn.execute(
        "INSERT INTO store (singleton, database_id, account_id, created_at, origin, replaced_file) \
         VALUES (1, ?1, ?2, ?3, ?4, ?5)",
        (
            new_database_id()?.as_str(),
            account.as_str(),
            now_secs(),
            origin,
            replaced,
        ),
    )
    .map_err(fail)?;
    conn.close().map_err(|(_, error)| fail(error))
}

/// Moves SQLite's files that have no database beside them (one set aside or removed by hand
/// while they stayed) out of the way, keeping them: beside the copy they belong to when a crash
/// kept them from following it, else under a name of their own.
fn move_orphaned_sidecars(folder: &Folder, name: &str, copy: Option<&str>) -> Result<(), Error> {
    let stamp = folder.free_name(&format!("{name}{ORPHANED}{}", now_secs()), 0, &SIDECARS)?;
    for sidecar in SIDECARS {
        let from = format!("{name}{sidecar}");
        if folder.entry(&from)? == Entry::Absent {
            continue;
        }
        step("move a file without its database")?;
        let followed = match copy {
            Some(copy) => folder.rename_new(&from, &format!("{copy}{sidecar}"))?,
            None => false,
        };
        if !followed {
            rename(folder, &from, &format!("{stamp}{sidecar}"))?;
        }
    }
    Ok(())
}

/// Chooses how changes are journalled. The write-ahead log lets the daemon read while the engine
/// writes, but its index is memory shared by the processes of one machine, so on a file system of
/// another machine (a home folder on NFS) it can damage the database: there the rollback journal
/// is used, as safe, only without readers beside a writer.
fn set_journal(conn: &Connection, remote: bool) -> rusqlite::Result<()> {
    let wanted = if remote { "delete" } else { "wal" };
    if remote {
        // A database left with a write-ahead log can be read here without shared memory only
        // while no one else may (the account is locked, so no one is).
        conn.pragma_update(None, "locking_mode", "EXCLUSIVE")?;
    }
    let mode =
        conn.pragma_update_and_check(None, "journal_mode", wanted, |row| row.get::<_, String>(0))?;
    if remote {
        conn.pragma_update(None, "locking_mode", "NORMAL")?;
        // The exclusive lock is given up by the next statement that reads the file.
        conn.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    }
    if !mode.eq_ignore_ascii_case(wanted) {
        // A file system without shared memory for the log keeps the rollback journal.
        warn!(%mode, wanted, "the state database could not use the journal it should");
    }
    Ok(())
}

/// Opens and checks the database `name`.
fn open_existing(folder: &Folder, name: &str, account: &AccountKey) -> Attempt {
    match folder.is_remote() {
        Ok(remote) => open_existing_on(folder, name, account, remote),
        Err(error) => Attempt::Failed(error),
    }
}

fn open_existing_on(folder: &Folder, name: &str, account: &AccountKey, remote: bool) -> Attempt {
    let path = &folder.file(name);
    let classify = |error: rusqlite::Error| {
        if is_corruption(&error) {
            Attempt::Unreadable(error.to_string())
        } else {
            Attempt::Failed(from_sqlite(path, error))
        }
    };
    let mut conn = match Connection::open_with_flags(path, flags(Role::Writer)) {
        Ok(conn) => conn,
        Err(error) => return classify(error),
    };
    // SQLite opened it by its path: that must still be the file that was checked.
    match folder.holds(name) {
        Ok(true) => {}
        Ok(false) => {
            return Attempt::Failed(Error::NotOurs {
                path: path.to_owned(),
            });
        }
        Err(error) => return Attempt::Failed(error),
    }
    // The last connection to close applies the write-ahead log and deletes it: not for a file that
    // may be about to be set aside with its log, or that is not ours.
    if let Err(error) = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true) {
        return classify(error);
    }
    if let Err(error) = configure(&conn, Role::Writer) {
        return classify(error);
    }
    if remote
        && let Err(error) = conn
            .busy_timeout(REMOTE_BUSY_TIMEOUT)
            .and_then(|()| conn.pragma_update(None, "locking_mode", "EXCLUSIVE"))
    {
        return classify(error);
    }
    let header = schema::application_id(&conn).and_then(|id| Ok((id, schema::version(&conn)?)));
    let (application_id, version) = match header {
        Ok(header) => header,
        Err(error) => return classify(error),
    };
    if application_id == 0 && version == 0 {
        // Under the final name there is only ever a whole database: an empty or blank file
        // there was damaged (or truncated), so it is set aside, never taken as a new one.
        return Attempt::Unreadable("the file holds no my-drive data".to_owned());
    }
    if application_id != schema::APPLICATION_ID {
        return Attempt::Failed(Error::Foreign {
            path: path.to_owned(),
        });
    }
    if version > schema::LATEST {
        return Attempt::Failed(Error::Newer {
            path: path.to_owned(),
            found: version,
            supported: schema::LATEST,
        });
    }
    if version < 1 {
        return Attempt::Unreadable("its schema was never written".to_owned());
    }
    match integrity(&conn) {
        Ok(None) => {}
        Ok(Some(damage)) => return Attempt::Unreadable(damage),
        Err(error) => return classify(error),
    }
    if let Err(error) = set_journal(&conn, remote) {
        return classify(error);
    }
    if let Err(error) = schema::migrate(&mut conn) {
        return classify(error);
    }
    let info = match read_info(&conn) {
        Ok(Some(row)) => match parse_info(row) {
            Ok(info) => info,
            Err(reason) => return Attempt::Unreadable(reason),
        },
        Ok(None) => return Attempt::Unreadable("it has no record of what it is".to_owned()),
        Err(error) => return classify(error),
    };
    if info.account != *account {
        return Attempt::Failed(Error::OtherAccount {
            path: path.to_owned(),
        });
    }
    if let Err(error) = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, false) {
        return classify(error);
    }
    Attempt::Opened(Store {
        conn,
        path: path.to_owned(),
        info,
        remote,
        lock: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On a file system of another machine there is no write-ahead log, also for a database that
    /// was left with one; back on a local one there is again.
    #[test]
    fn a_remote_file_system_gets_the_rollback_journal() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state");
        let account = AccountKey::new("0123456789abcdef0123456789abcdef").unwrap();
        let name = file_name(&account);
        let mut store = Store::open(&path, &account, None).unwrap().store;
        store
            .add_drive(&DriveId::new("d").unwrap(), HashKind::QuickXor)
            .unwrap();
        // The log stays behind with the drive only in it, as after a kill.
        let killed = dir.path().join("killed");
        std::fs::create_dir(&killed).unwrap();
        for file in [name.clone(), format!("{name}-wal")] {
            std::fs::copy(path.join(&file), killed.join(&file)).unwrap();
        }
        let folder = Folder::open(&killed).unwrap();
        for (remote, mode) in [(true, "delete"), (false, "wal"), (true, "delete")] {
            let Attempt::Opened(store) = open_existing_on(&folder, &name, &account, remote) else {
                panic!("not opened");
            };
            let found: String = store
                .conn
                .pragma_query_value(None, "journal_mode", |row| row.get(0))
                .unwrap();
            assert_eq!(found, mode);
            assert!(store.drive(&DriveId::new("d").unwrap()).unwrap().is_some());
            // Nothing stays locked: a reader opens beside it.
            let reader = store.reader().unwrap();
            // They wait for each other, longer than the longest write.
            for conn in [&store.conn, &reader.conn] {
                let wait: i64 = conn
                    .pragma_query_value(None, "busy_timeout", |row| row.get(0))
                    .unwrap();
                assert_eq!(wait, if remote { 30_000 } else { 5_000 });
            }
            assert!(reader.drive(&DriveId::new("d").unwrap()).unwrap().is_some());
            assert_eq!(killed.join(format!("{name}-shm")).exists(), !remote);
        }
    }

    #[test]
    fn copies_set_aside_are_told_from_the_files_beside_them() {
        let name = "a.sqlite3";
        assert_eq!(set_aside_at(name, "a.sqlite3.unreadable-17"), Some((17, 0)));
        assert_eq!(
            set_aside_at(name, "a.sqlite3.unreadable-17-2"),
            Some((17, 2))
        );
        for other in [
            "a.sqlite3.unreadable-17-wal",
            "a.sqlite3.unreadable-17-2-shm",
            "a.sqlite3.unreadable-",
            "a.sqlite3.orphaned-17",
            "a.sqlite3",
            "b.sqlite3.unreadable-17",
        ] {
            assert_eq!(set_aside_at(name, other), None, "{other}");
        }
    }

    #[test]
    fn the_copy_with_the_users_choices_is_never_the_one_to_go() {
        use Choices::{None as Empty, Some as Shown, Unknown};
        for (choices, gone) in [
            (&[Unknown; 5][..], &[][..]),
            // The first one, from before it all began, and the newest stay.
            (&[Unknown; 7], &[1, 2]),
            (&[Unknown, Empty, Unknown, Empty, Empty, Unknown], &[1]),
            (
                &[Shown, Unknown, Empty, Unknown, Unknown, Unknown, Unknown],
                &[2, 3],
            ),
            (&[Shown, Shown, Shown, Shown, Shown, Shown, Shown], &[0, 1]),
            (&[Empty, Empty, Empty, Empty, Empty, Shown, Empty], &[0, 1]),
        ] {
            let copies: Vec<(String, Choices)> = choices
                .iter()
                .enumerate()
                .map(|(number, choices)| (number.to_string(), *choices))
                .collect();
            let gone: Vec<String> = gone.iter().map(i32::to_string).collect();
            assert_eq!(surplus(&copies), gone, "{choices:?}");
        }
        assert_eq!(surplus(&[]), Vec::<&str>::new());
    }

    #[test]
    fn an_old_library_is_refused() {
        assert!(matches!(
            check_library(3_045_002, "3.45.2"),
            Err(Error::SqliteTooOld { .. })
        ));
        check_library(3_045_003, "3.45.3").unwrap();
        check_library(rusqlite::version_number(), rusqlite::version()).unwrap();
    }

    #[test]
    fn database_ids_are_random_hex() {
        let a = new_database_id().unwrap();
        let b = new_database_id().unwrap();
        assert_eq!(a.as_str().len(), 32);
        assert!(a.as_str().bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn every_connection_is_configured() {
        let account = AccountKey::new("0123456789abcdef0123456789abcdef").unwrap();
        let store = Store::in_memory(&account).unwrap();
        let get = |pragma: &str| -> i64 {
            store
                .conn
                .pragma_query_value(None, pragma, |row| row.get(0))
                .unwrap()
        };
        assert_eq!(get("foreign_keys"), 1);
        assert_eq!(get("synchronous"), 2);
        assert_eq!(get("secure_delete"), 1);
        assert_eq!(get("cell_size_check"), 1);
        assert!(
            store
                .conn
                .execute_batch("PRAGMA writable_schema = ON; UPDATE sqlite_schema SET sql = 'x'")
                .is_err(),
            "defensive mode lets the schema be written"
        );
        // A string in double quotes is not a string.
        assert!(store.conn.execute("SELECT \"not a column\"", []).is_err());
    }
}
