//! What has to outlive the program besides the state database: each temporary file with what it is
//! for, and the issues with the time each began.
//!
//! It is a small SQLite database of the engine's own. A temporary file's line is written before
//! the file is made and goes after the base has what it brought, so between the two databases no
//! common transaction is needed: whatever is done twice after a crash is the same both times.
//!
//! A journal that cannot be read is set aside and a new one begun. That costs downloads begun
//! before, never a file: a temporary file without a line is not removed.

use std::{
    ffi::OsStr,
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use my_drive_local::{
    FileState, Identity, Name, RelPath, RootId, Sealed, TempName, TempRecord, Timestamp,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// `PRAGMA application_id`: "mdjn".
const APPLICATION_ID: i32 = 0x6d64_6a6e;
/// The only version so far.
const VERSION: i32 = 1;

const SCHEMA: &str = "\
    CREATE TABLE temp_file (
        -- The temporary name, random.
        name TEXT NOT NULL PRIMARY KEY,
        -- The marker of the root it is in: a folder bound again has nothing to do with it.
        root BLOB NOT NULL CHECK (length(root) = 16),
        entry TEXT NOT NULL CHECK (json_valid(entry))
    ) STRICT;
    CREATE TABLE issue (
        root BLOB NOT NULL CHECK (length(root) = 16),
        key TEXT NOT NULL,
        entry TEXT NOT NULL CHECK (json_valid(entry)),
        PRIMARY KEY (root, key)
    ) STRICT, WITHOUT ROWID;";

/// Why the journal cannot be used now.
#[derive(Debug, thiserror::Error)]
#[error("the engine's journal cannot be used: {0}")]
pub struct JournalError(String);

impl From<rusqlite::Error> for JournalError {
    fn from(error: rusqlite::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<serde_json::Error> for JournalError {
    fn from(error: serde_json::Error) -> Self {
        Self(error.to_string())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct KeptIdentity {
    fs_id: u64,
    inode: u64,
    birth: Option<(i64, u32)>,
}

impl From<Identity> for KeptIdentity {
    fn from(identity: Identity) -> Self {
        Self {
            fs_id: identity.fs_id,
            inode: identity.inode,
            birth: identity.birth.map(|birth| (birth.sec(), birth.nsec())),
        }
    }
}

impl From<KeptIdentity> for Identity {
    fn from(identity: KeptIdentity) -> Self {
        Self {
            fs_id: identity.fs_id,
            inode: identity.inode,
            birth: identity
                .birth
                .and_then(|(sec, nsec)| Timestamp::new(sec, nsec)),
        }
    }
}

/// A file as it was when it was to be replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct KeptFile {
    identity: KeptIdentity,
    size: u64,
    mtime: (i64, u32),
    ctime: (i64, u32),
    mode: u32,
    links: u32,
}

impl From<&FileState> for KeptFile {
    fn from(file: &FileState) -> Self {
        Self {
            identity: file.identity.into(),
            size: file.size,
            mtime: (file.mtime.sec(), file.mtime.nsec()),
            ctime: (file.ctime.sec(), file.ctime.nsec()),
            mode: file.mode,
            links: file.links,
        }
    }
}

impl KeptFile {
    pub(crate) fn state(&self) -> Option<FileState> {
        Some(FileState {
            identity: self.identity.into(),
            size: self.size,
            mtime: Timestamp::new(self.mtime.0, self.mtime.1)?,
            ctime: Timestamp::new(self.ctime.0, self.ctime.1)?,
            mode: self.mode,
            links: self.links,
        })
    }
}

/// What becomes of the file that has the name a download is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Purpose {
    /// There is none.
    New,
    /// It is the older version: to the trash with it, or under the name `copy` when that cannot
    /// be.
    Replace { expected: KeptFile, copy: String },
    /// It is the user's own version: it gets the name `copy`.
    KeepBoth { expected: KeptFile, copy: String },
}

impl Purpose {
    pub(crate) fn expected(&self) -> Option<FileState> {
        match self {
            Self::New => None,
            Self::Replace { expected, .. } | Self::KeepBoth { expected, .. } => expected.state(),
        }
    }
}

/// What the base gets once the file has its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Coming {
    pub(crate) id: String,
    pub(crate) forget: Option<String>,
    pub(crate) replaces: Option<String>,
    pub(crate) place: Option<(String, String)>,
    pub(crate) size: Option<u64>,
    pub(crate) hash: Option<String>,
    pub(crate) etag: Option<String>,
    pub(crate) ctag: Option<String>,
    pub(crate) modified_ms: Option<i64>,
    pub(crate) local_hash: String,
}

/// A temporary file and what it is for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entry {
    name: String,
    folder: Vec<u8>,
    folder_identity: Option<KeptIdentity>,
    identity: Option<KeptIdentity>,
    sealed: Option<(u64, i64, u32)>,
    /// The remote file.
    pub(crate) item: String,
    /// The version of it, as [`version_key`] writes it.
    pub(crate) version: String,
    /// The name it is for.
    target: Vec<u8>,
    pub(crate) purpose: Purpose,
    /// Written with the seal.
    pub(crate) coming: Option<Coming>,
}

/// What tells one version of a file's content from another.
pub(crate) fn version_key(item: &my_drive_state::RemoteItem) -> String {
    let tag = item.ctag.as_ref().or(item.etag.as_ref());
    match (&item.hash, tag) {
        (Some(hash), _) => format!("{:?} {hash}", item.size),
        (None, tag) => format!("{:?} tag {tag:?}", item.size),
    }
}

impl Entry {
    pub(crate) fn new(
        name: &TempName,
        folder: &RelPath,
        target: &Name,
        purpose: Purpose,
        item: &my_drive_state::RemoteItem,
    ) -> Self {
        Self {
            name: name.as_name().as_os_str().to_string_lossy().into_owned(),
            folder: folder.as_path().as_os_str().as_bytes().to_vec(),
            folder_identity: None,
            identity: None,
            sealed: None,
            item: item.id.as_str().to_owned(),
            version: version_key(item),
            target: target.as_os_str().as_bytes().to_vec(),
            purpose,
            coming: None,
        }
    }

    /// Takes in what `record` says: who the file is, where, and whether it is sealed.
    pub(crate) fn take(&mut self, record: &TempRecord) {
        self.folder = record.folder.as_path().as_os_str().as_bytes().to_vec();
        self.folder_identity = Some(record.folder_identity.into());
        self.identity = Some(record.identity.into());
        self.sealed = record
            .sealed
            .map(|sealed| (sealed.size, sealed.mtime.sec(), sealed.mtime.nsec()));
    }

    pub(crate) fn temp_name(&self) -> Option<TempName> {
        TempName::from_name(&Name::from_disk(&self.name).ok()?)
    }

    pub(crate) fn folder(&self) -> Option<RelPath> {
        crate::convert::rel_path(Path::new(OsStr::from_bytes(&self.folder)))
    }

    pub(crate) fn move_to(&mut self, folder: &RelPath) {
        self.folder = folder.as_path().as_os_str().as_bytes().to_vec();
    }

    pub(crate) fn target(&self) -> Option<Name> {
        Name::from_disk(OsStr::from_bytes(&self.target)).ok()
    }

    pub(crate) fn is_in(&self, folder: &RelPath) -> bool {
        self.folder == folder.as_path().as_os_str().as_bytes()
    }

    /// The same content for another plan's step.
    pub(crate) fn is_now_for(&mut self, target: &Name, purpose: Purpose) {
        self.target = target.as_os_str().as_bytes().to_vec();
        self.purpose = purpose;
        self.coming = None;
    }

    /// The record; `None` while only the name is known.
    pub(crate) fn record(&self) -> Option<TempRecord> {
        Some(TempRecord {
            folder: self.folder()?,
            folder_identity: self.folder_identity?.into(),
            name: self.temp_name()?,
            identity: self.identity?.into(),
            sealed: match self.sealed {
                Some((size, sec, nsec)) => Some(Sealed {
                    size,
                    mtime: Timestamp::new(sec, nsec)?,
                }),
                None => None,
            },
        })
    }
}

/// The open journal.
#[derive(Debug)]
pub(crate) struct Journal {
    connection: Connection,
}

impl Journal {
    /// Opens the journal at `path`, or begins one.
    pub(crate) fn open(path: &Path) -> Result<Self, JournalError> {
        match Self::try_open(path) {
            Err(Attempt::Unreadable(reason)) => {
                let mut aside = path.as_os_str().to_owned();
                aside.push(format!(".unreadable-{}", crate::now_nanos()));
                tracing::warn!(
                    reason,
                    "the engine's journal cannot be read; a new one begins"
                );
                std::fs::rename(path, PathBuf::from(aside))
                    .map_err(|error| JournalError(error.to_string()))?;
                for sidecar in ["-wal", "-shm"] {
                    let mut name = path.as_os_str().to_owned();
                    name.push(sidecar);
                    match std::fs::remove_file(PathBuf::from(name)) {
                        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                            return Err(JournalError(error.to_string()));
                        }
                        _ => {}
                    }
                }
                Self::try_open(path).map_err(Attempt::into_error)
            }
            result => result.map_err(Attempt::into_error),
        }
    }

    fn try_open(path: &Path) -> Result<Self, Attempt> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(5))?;
        connection.pragma_update(None, "journal_mode", "wal")?;
        // On the disk when a call returns: the order of the writes is what makes a crash harmless.
        connection.pragma_update(None, "synchronous", "full")?;
        let read = |name| connection.pragma_query_value(None, name, |row| row.get::<_, i32>(0));
        match (read("application_id")?, read("user_version")?) {
            (0, 0) => {
                let tables: i64 =
                    connection
                        .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
                if tables != 0 {
                    return Err(Attempt::Unreadable("it is another program's".to_owned()));
                }
                connection.execute_batch(&format!(
                    "BEGIN IMMEDIATE; {SCHEMA} PRAGMA application_id = {APPLICATION_ID}; \
                     PRAGMA user_version = {VERSION}; COMMIT;"
                ))?;
            }
            (APPLICATION_ID, VERSION) => {
                let check: String =
                    connection.pragma_query_value(None, "quick_check", |row| row.get(0))?;
                if check != "ok" {
                    return Err(Attempt::Unreadable(check));
                }
            }
            (APPLICATION_ID, newer) => {
                return Err(Attempt::Failed(JournalError(format!(
                    "it was written by a newer my-drive (version {newer})"
                ))));
            }
            _ => return Err(Attempt::Unreadable("it is another program's".to_owned())),
        }
        Ok(Self { connection })
    }

    /// The temporary files of `root`.
    pub(crate) fn temp_files(&self, root: RootId) -> Result<Vec<Entry>, JournalError> {
        self.list(
            "SELECT entry FROM temp_file WHERE root = ?1 ORDER BY name",
            root,
        )
    }

    fn list<T: DeserializeOwned>(&self, sql: &str, root: RootId) -> Result<Vec<T>, JournalError> {
        let texts: Vec<String> = self
            .connection
            .prepare_cached(sql)?
            .query_map([root.to_bytes()], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        texts
            .iter()
            .map(|text| serde_json::from_str(text).map_err(JournalError::from))
            .collect()
    }

    /// Writes down `entry`, new or again.
    pub(crate) fn write(&self, root: RootId, entry: &Entry) -> Result<(), JournalError> {
        crate::step("write the journal").map_err(JournalError)?;
        self.connection
            .prepare_cached(
                "INSERT INTO temp_file (name, root, entry) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (name) DO UPDATE SET entry = excluded.entry",
            )?
            .execute((&entry.name, root.to_bytes(), serde_json::to_string(entry)?))?;
        Ok(())
    }

    /// Closes the line of `entry`.
    pub(crate) fn close(&self, entry: &Entry) -> Result<(), JournalError> {
        crate::step("close a line of the journal").map_err(JournalError)?;
        self.connection
            .prepare_cached("DELETE FROM temp_file WHERE name = ?1")?
            .execute([&entry.name])?;
        Ok(())
    }

    /// The issues of `root`.
    pub(crate) fn issues<T: DeserializeOwned>(&self, root: RootId) -> Result<Vec<T>, JournalError> {
        self.list("SELECT entry FROM issue WHERE root = ?1 ORDER BY key", root)
    }

    /// Writes the issues that changed and removes those that are gone, all or none.
    pub(crate) fn change_issues<T: Serialize>(
        &mut self,
        root: RootId,
        changed: &[(String, T)],
        gone: &[String],
    ) -> Result<(), JournalError> {
        if changed.is_empty() && gone.is_empty() {
            return Ok(());
        }
        let transaction = self.connection.transaction()?;
        for (key, issue) in changed {
            transaction
                .prepare_cached(
                    "INSERT INTO issue (root, key, entry) VALUES (?1, ?2, ?3) \
                     ON CONFLICT (root, key) DO UPDATE SET entry = excluded.entry",
                )?
                .execute((root.to_bytes(), key, serde_json::to_string(issue)?))?;
        }
        for key in gone {
            transaction
                .prepare_cached("DELETE FROM issue WHERE root = ?1 AND key = ?2")?
                .execute((root.to_bytes(), key))?;
        }
        transaction.commit()?;
        Ok(())
    }
}

/// How an attempt to open the journal ended badly.
enum Attempt {
    Unreadable(String),
    Failed(JournalError),
}

impl Attempt {
    fn into_error(self) -> JournalError {
        match self {
            Self::Unreadable(reason) => JournalError(reason),
            Self::Failed(error) => error,
        }
    }
}

impl From<rusqlite::Error> for Attempt {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt) => {
                Self::Unreadable(error.to_string())
            }
            _ => Self::Failed(error.into()),
        }
    }
}

/// A path as JSON keeps it: its bytes, for it need not be text.
pub(crate) mod path_bytes {
    use std::{
        os::unix::ffi::{OsStrExt as _, OsStringExt as _},
        path::{Path, PathBuf},
    };

    use serde::{Deserialize as _, Deserializer, Serializer};

    pub(crate) fn serialize<S: Serializer>(path: &Path, to: S) -> Result<S::Ok, S::Error> {
        to.collect_seq(path.as_os_str().as_bytes())
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<PathBuf, D::Error> {
        Vec::<u8>::deserialize(from).map(|bytes| std::ffi::OsString::from_vec(bytes).into())
    }
}
