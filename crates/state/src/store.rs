//! Opening, creating and setting aside an account's database (ARCHITECTURE §6, "The state
//! database").
//!
//! # The file
//!
//! `<folder>/<account id>.sqlite3`, with SQLite's `-wal` and `-shm` beside it; the folder is
//! `$XDG_STATE_HOME/my-drive/state`, 0700, and every file in it 0600. The final name only ever
//! holds a whole, initialised database: a new one is built as `<name>.new` (rollback journal,
//! synced), then renamed into place without replacing anything, and the folder synced. A
//! `<name>.new` left by a crash is removed at the next open; nothing else is ever removed.
//!
//! # Checks at open
//!
//! The SQLite library's version; the folder and the file (ours, not links); the file's
//! application id and schema version; `PRAGMA integrity_check` and `foreign_key_check`; the
//! account it belongs to. A file SQLite calls damaged or not a database, one that fails the
//! checks, or one that holds no my-drive data under the final name is **set aside**, never
//! deleted: renamed to `<name>.unreadable-<unix seconds>` with its `-wal`, `-shm` and
//! `-journal`, and a new database is made, which records that it replaced one. The caller is
//! told ([`OpenEvent::Replaced`]): an empty state then means "nothing known yet", never
//! "everything deleted" (the engine compares only with what it knows, and a new remote tree is
//! incomplete until a full enumeration ends). Any other failure (I/O, a lock, a full disk, a
//! newer schema, another program's or another account's file) leaves the file exactly as it is.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use rusqlite::{Connection, OpenFlags, OptionalExtension as _, config::DbConfig};
use tracing::{info, warn};

use crate::{
    error::{Error, from_sqlite, is_corruption},
    folder::{Entry, Folder},
    ids::{AccountKey, DriveId},
    model::HashKind,
    schema,
};

/// The oldest SQLite this crate runs with: the oldest libsqlite3-sys builds against. Only a
/// distribution's own library can be older (the bundled one is newer).
const MIN_SQLITE: i32 = 3_045_003;
const MIN_SQLITE_TEXT: &str = "3.45.3";

/// How long a statement waits for another connection's lock before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest the write-ahead log stays after a checkpoint, in bytes.
const WAL_SIZE_LIMIT: i64 = 32 * 1024 * 1024;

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
}

/// What a database is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreInfo {
    /// 32 hexadecimal digits, random, made with the file: the core keeps it to notice a
    /// database that was replaced or lost.
    pub database_id: String,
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
    /// The database could not be read: it was set aside, not deleted, and a new one made.
    Replaced {
        /// Where the old one is now.
        set_aside: PathBuf,
        /// What was wrong with it.
        reason: String,
    },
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
/// account at a time (the daemon's bus name is the lock); readers on other threads use
/// [`Store::reader`].
#[derive(Debug)]
pub struct Store {
    pub(crate) conn: Connection,
    pub(crate) path: PathBuf,
    info: StoreInfo,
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
fn new_database_id() -> Result<String, Error> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| Error::Io {
        what: "create",
        path: PathBuf::from("the database id"),
        source: std::io::Error::other(error.to_string()),
    })?;
    Ok(bytes
        .iter()
        .fold(String::with_capacity(32), |mut text, byte| {
            // Writing to a `String` cannot fail.
            let _ = std::fmt::Write::write_fmt(&mut text, format_args!("{byte:02x}"));
            text
        }))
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
        ("replaced_unreadable", Some(set_aside_as)) => Origin::ReplacedUnreadable { set_aside_as },
        _ => return Err("its record of how it was made is not one this version knows".to_owned()),
    };
    if database_id.len() != 32 || !database_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err("its id is not an id".to_owned());
    }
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
    Ok(broken.map(|table| format!("a reference in {table} points at nothing")))
}

impl Store {
    /// Opens `account`'s database in `folder` (`$XDG_STATE_HOME/my-drive/state`), creating the
    /// folder and the database when needed, and setting an unreadable one aside (see the
    /// module documentation). Blocking.
    ///
    /// # Errors
    ///
    /// [`Error::SqliteTooOld`], [`Error::NotOurs`], [`Error::Foreign`],
    /// [`Error::OtherAccount`], [`Error::Newer`], [`Error::Io`], [`Error::Unavailable`]: the
    /// file is then left exactly as it was. [`Error::Corrupt`] only when a database just made
    /// fails its own checks (a failing disk); an unreadable one found before it was set aside
    /// and kept.
    pub fn open(folder: &Path, account: &AccountKey) -> Result<Opened, Error> {
        check_library(rusqlite::version_number(), rusqlite::version())?;
        let folder = Folder::open(folder)?;
        let name = format!("{account}.sqlite3");
        remove_unfinished(&folder, &name)?;
        match folder.entry(&name)? {
            Entry::Absent => {
                create(&folder, &name, account, &Origin::New)?;
                info!("a new state database was created");
                let store = open_created(&folder, &name, account)?;
                Ok(Opened {
                    store,
                    event: OpenEvent::Created,
                })
            }
            Entry::File => {
                for sidecar in SIDECARS {
                    folder.entry(&format!("{name}{sidecar}"))?;
                }
                match open_existing(&folder.file(&name), account) {
                    Attempt::Opened(store) => Ok(Opened {
                        store,
                        event: OpenEvent::Opened,
                    }),
                    Attempt::Failed(error) => Err(error),
                    Attempt::Unreadable(reason) => {
                        let aside = set_aside(&folder, &name)?;
                        warn!(
                            file = %aside,
                            reason = %reason,
                            "the state database could not be read; it was set aside and a new one made"
                        );
                        create(
                            &folder,
                            &name,
                            account,
                            &Origin::ReplacedUnreadable {
                                set_aside_as: aside.clone(),
                            },
                        )?;
                        let store = open_created(&folder, &name, account)?;
                        Ok(Opened {
                            store,
                            event: OpenEvent::Replaced {
                                set_aside: folder.file(&aside),
                                reason,
                            },
                        })
                    }
                }
            }
        }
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
            (&database_id, account.as_str(), created_at),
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

/// The name a database is built under before it is renamed into place.
fn unfinished(name: &str) -> String {
    format!("{name}.new")
}

/// Removes a database a crash left half built, with SQLite's files beside it.
fn remove_unfinished(folder: &Folder, name: &str) -> Result<(), Error> {
    let building = unfinished(name);
    for sidecar in SIDECARS {
        folder.remove_ours(&format!("{building}{sidecar}"))?;
    }
    folder.remove_ours(&building)
}

/// Builds a new database for `account` under a temporary name and renames it to `name`.
fn create(folder: &Folder, name: &str, account: &AccountKey, origin: &Origin) -> Result<(), Error> {
    let building = unfinished(name);
    folder.create_new(&building)?;
    let built = build(folder, &building, account, origin).and_then(|()| {
        folder.sync_file(&building)?;
        // A write-ahead log left under the final name would be replayed into the new file.
        move_orphaned_sidecars(folder, name)?;
        if !folder.rename_new(&building, name)? {
            return Err(Error::Io {
                what: "create",
                path: folder.file(name),
                source: std::io::ErrorKind::AlreadyExists.into(),
            });
        }
        folder.sync()
    });
    if built.is_err() {
        // Best effort: whatever is left is removed at the next open anyway.
        let _ = remove_unfinished(folder, name);
    }
    built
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
        Origin::ReplacedUnreadable { set_aside_as } => {
            ("replaced_unreadable", Some(set_aside_as.as_str()))
        }
    };
    conn.execute(
        "INSERT INTO store (singleton, database_id, account_id, created_at, origin, replaced_file) \
         VALUES (1, ?1, ?2, ?3, ?4, ?5)",
        (
            new_database_id()?,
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
/// while they stayed) out of the way, keeping them.
fn move_orphaned_sidecars(folder: &Folder, name: &str) -> Result<(), Error> {
    let stamp = format!("{name}.orphaned-{}", now_secs());
    for sidecar in SIDECARS {
        let from = format!("{name}{sidecar}");
        if folder.entry(&from)? == Entry::File {
            folder.set_aside(&from, &stamp, sidecar)?;
        }
    }
    Ok(())
}

/// Renames an unreadable database and its SQLite files aside; returns its new name.
fn set_aside(folder: &Folder, name: &str) -> Result<String, Error> {
    let to = format!("{name}.unreadable-{}", now_secs());
    let Some(aside) = folder.set_aside(name, &to, "")? else {
        return Err(Error::Io {
            what: "rename",
            path: folder.file(name),
            source: std::io::ErrorKind::NotFound.into(),
        });
    };
    for sidecar in SIDECARS {
        folder.set_aside(&format!("{name}{sidecar}"), &aside, sidecar)?;
    }
    folder.sync()?;
    Ok(aside)
}

/// Opens a database just created; it must pass every check.
fn open_created(folder: &Folder, name: &str, account: &AccountKey) -> Result<Store, Error> {
    match open_existing(&folder.file(name), account) {
        Attempt::Opened(store) => Ok(store),
        Attempt::Failed(error) => Err(error),
        Attempt::Unreadable(detail) => Err(Error::Corrupt {
            path: folder.file(name),
            detail,
        }),
    }
}

/// Opens and checks the database at `path`.
fn open_existing(path: &Path, account: &AccountKey) -> Attempt {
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
    if let Err(error) = configure(&conn, Role::Writer) {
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
    match conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0)) {
        Ok(mode) if mode.eq_ignore_ascii_case("wal") => {}
        // A file system without shared memory for the log keeps the rollback journal, which
        // is as safe, only without concurrent readers.
        Ok(mode) => warn!(%mode, "the state database could not use a write-ahead log"),
        Err(error) => return classify(error),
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
    Attempt::Opened(Store {
        conn,
        path: path.to_owned(),
        info,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|byte| byte.is_ascii_hexdigit()));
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
