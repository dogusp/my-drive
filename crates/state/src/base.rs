//! Sync roots and the base: what both sides had at the last successful sync of each item
//! (ARCHITECTURE §6, "Three trees"). M3 and M4 build on these; M2 only keeps them.
//!
//! Local files are known by (file system id, inode, birth time), never `st_dev`; hard links
//! share an inode, so one local identity may belong to several base items.

use std::{
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
};

use rusqlite::{OptionalExtension as _, Row};

use crate::{
    error::{Error, from_sqlite},
    ids::ItemId,
    store::{DriveKey, Store, now_secs},
};

/// The longest sync root path kept, in bytes: Linux's `PATH_MAX`.
const MAX_PATH: usize = 4096;

/// A point in time as the file system gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Timestamp {
    /// Seconds since 1970.
    pub sec: i64,
    /// Nanoseconds, 0 to 999,999,999.
    pub nsec: u32,
}

/// Who a local file or folder is (ARCHITECTURE §6, "Identity").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalIdentity {
    /// `statfs`'s `f_fsid`, its 64 bits.
    pub fs_id: u64,
    /// The inode number.
    pub inode: u64,
    /// `statx`'s birth time, where the file system has one.
    pub birth: Option<Timestamp>,
}

/// A sync root in a database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RootKey(i64);

/// A local folder bound to a drive folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncRoot {
    /// Its key.
    pub key: RootKey,
    /// The drive.
    pub drive: DriveKey,
    /// The drive folder it mirrors (phase 1: the root).
    pub remote_folder: ItemId,
    /// The local folder's path.
    pub local_path: PathBuf,
    /// The local folder's identity when it was bound; a folder is the same root only when
    /// this matches (ARCHITECTURE §6, "Rebinding a sync root").
    pub identity: LocalIdentity,
    /// When it was bound, seconds since 1970.
    pub created_at: i64,
}

/// What a base item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BaseKind {
    /// A folder.
    Folder,
    /// A file.
    File,
}

/// The local side of a base item: its identity, and what tells a change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalState {
    /// Who it is.
    pub identity: LocalIdentity,
    /// Its size in bytes.
    pub size: u64,
    /// Its modification time.
    pub mtime: Timestamp,
}

/// An item as both sides had it at its last successful sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseItem {
    /// The remote item's id.
    pub id: ItemId,
    /// Its parent's id.
    pub parent: ItemId,
    /// The name both sides had.
    pub name: String,
    /// What it is.
    pub kind: BaseKind,
    /// The remote size.
    pub size: Option<u64>,
    /// The remote content hash.
    pub hash: Option<String>,
    /// The remote `eTag`.
    pub etag: Option<String>,
    /// The remote `cTag`.
    pub ctag: Option<String>,
    /// The remote file system time, milliseconds since 1970.
    pub modified_ms: Option<i64>,
    /// The local side.
    pub local: LocalState,
}

fn bits(value: u64) -> i64 {
    i64::from_ne_bytes(value.to_ne_bytes())
}

fn unbits(value: i64) -> u64 {
    u64::from_ne_bytes(value.to_ne_bytes())
}

fn bad(column: usize, what: &'static str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(column, rusqlite::types::Type::Integer, what.into())
}

fn fs_id_from(column: usize, bytes: &[u8]) -> rusqlite::Result<u64> {
    <[u8; 8]>::try_from(bytes)
        .map(u64::from_be_bytes)
        .map_err(|_| bad(column, "a file system id that is not 8 bytes"))
}

fn timestamp(column: usize, sec: i64, nsec: i64) -> rusqlite::Result<Timestamp> {
    let nsec = u32::try_from(nsec)
        .ok()
        .filter(|nsec| *nsec < 1_000_000_000)
        .ok_or_else(|| bad(column, "nanoseconds out of range"))?;
    Ok(Timestamp { sec, nsec })
}

fn birth(
    column: usize,
    sec: Option<i64>,
    nsec: Option<i64>,
) -> rusqlite::Result<Option<Timestamp>> {
    match (sec, nsec) {
        (Some(sec), Some(nsec)) => timestamp(column, sec, nsec).map(Some),
        (None, None) => Ok(None),
        _ => Err(bad(column, "half a birth time")),
    }
}

fn check_timestamp(timestamp: Timestamp) -> Result<(), Error> {
    if timestamp.nsec < 1_000_000_000 {
        Ok(())
    } else {
        Err(Error::InvalidBase("nanoseconds out of range".to_owned()))
    }
}

const ROOT_COLUMNS: &str = "root_key, drive_key, remote_folder_id, local_path, fs_id, inode, birth_sec, birth_nsec, created_at";

fn root_from_row(row: &Row<'_>) -> rusqlite::Result<SyncRoot> {
    let path: Vec<u8> = row.get(3)?;
    let fs_id: Vec<u8> = row.get(4)?;
    Ok(SyncRoot {
        key: RootKey(row.get(0)?),
        drive: DriveKey(row.get(1)?),
        remote_folder: row.get(2)?,
        local_path: PathBuf::from(std::ffi::OsString::from_vec(path)),
        identity: LocalIdentity {
            fs_id: fs_id_from(4, &fs_id)?,
            inode: unbits(row.get(5)?),
            birth: birth(6, row.get(6)?, row.get(7)?)?,
        },
        created_at: row.get(8)?,
    })
}

const BASE_COLUMNS: &str = "item_id, parent_id, name, kind, size, content_hash, etag, ctag, \
     modified_ms, local_fs_id, local_inode, local_birth_sec, local_birth_nsec, local_size, \
     local_mtime_sec, local_mtime_nsec";

fn base_from_row(row: &Row<'_>) -> rusqlite::Result<BaseItem> {
    let kind: String = row.get(3)?;
    let kind = match kind.as_str() {
        "folder" => BaseKind::Folder,
        "file" => BaseKind::File,
        _ => return Err(bad(3, "an unknown kind")),
    };
    let size: Option<i64> = row.get(4)?;
    let size = size
        .map(|size| u64::try_from(size).map_err(|_| bad(4, "a negative size")))
        .transpose()?;
    let fs_id: Vec<u8> = row.get(9)?;
    let local_size: i64 = row.get(13)?;
    Ok(BaseItem {
        id: row.get(0)?,
        parent: row.get(1)?,
        name: row.get(2)?,
        kind,
        size,
        hash: row.get(5)?,
        etag: row.get(6)?,
        ctag: row.get(7)?,
        modified_ms: row.get(8)?,
        local: LocalState {
            identity: LocalIdentity {
                fs_id: fs_id_from(9, &fs_id)?,
                inode: unbits(row.get(10)?),
                birth: birth(11, row.get(11)?, row.get(12)?)?,
            },
            size: u64::try_from(local_size).map_err(|_| bad(13, "a negative size"))?,
            mtime: timestamp(14, row.get(14)?, row.get(15)?)?,
        },
    })
}

impl Store {
    /// Binds the local folder `local_path`, whose identity is `identity`, to the drive folder
    /// `remote_folder`. The caller has checked the folder (ARCHITECTURE §6, "Where a sync root
    /// may be").
    ///
    /// # Errors
    ///
    /// [`Error::RootTaken`] when the drive folder or the local path is already a root;
    /// [`Error::InvalidBase`] for a path that is not absolute or longer than `PATH_MAX`;
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn add_sync_root(
        &mut self,
        drive: DriveKey,
        remote_folder: &ItemId,
        local_path: &Path,
        identity: LocalIdentity,
    ) -> Result<RootKey, Error> {
        let bytes = local_path.as_os_str().as_bytes();
        if !local_path.is_absolute() || bytes.len() > MAX_PATH {
            return Err(Error::InvalidBase(
                "a sync root's path must be absolute and at most 4096 bytes".to_owned(),
            ));
        }
        if let Some(birth) = identity.birth {
            check_timestamp(birth)?;
        }
        let result = self.conn.execute(
            "INSERT INTO sync_root (drive_key, remote_folder_id, local_path, fs_id, inode, \
             birth_sec, birth_nsec, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            (
                drive.0,
                remote_folder,
                bytes,
                identity.fs_id.to_be_bytes(),
                bits(identity.inode),
                identity.birth.map(|birth| birth.sec),
                identity.birth.map(|birth| birth.nsec),
                now_secs(),
            ),
        );
        match result {
            Ok(_) => Ok(RootKey(self.conn.last_insert_rowid())),
            Err(error) => Err(match error.sqlite_error_code() {
                Some(rusqlite::ErrorCode::ConstraintViolation) => {
                    if self.drive_exists(drive)? {
                        Error::RootTaken
                    } else {
                        Error::UnknownDrive
                    }
                }
                _ => from_sqlite(&self.path, error),
            }),
        }
    }

    fn drive_exists(&self, drive: DriveKey) -> Result<bool, Error> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM drive WHERE drive_key = ?1)",
                [drive.0],
                |row| row.get(0),
            )
            .map_err(|error| from_sqlite(&self.path, error))
    }

    /// The sync roots of `drive`.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn sync_roots(&self, drive: DriveKey) -> Result<Vec<SyncRoot>, Error> {
        self.conn
            .prepare(&format!(
                "SELECT {ROOT_COLUMNS} FROM sync_root WHERE drive_key = ?1 ORDER BY root_key"
            ))
            .and_then(|mut statement| statement.query_map([drive.0], root_from_row)?.collect())
            .map_err(|error| from_sqlite(&self.path, error))
    }

    /// Records `item` as synced under `root`, replacing what was recorded for its id.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownRoot`]; [`Error::InvalidBase`] for an item that is its own parent, a
    /// size beyond any file or a time out of range; [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn record_base(&mut self, root: RootKey, item: &BaseItem) -> Result<(), Error> {
        if item.parent == item.id {
            return Err(Error::InvalidBase(format!("{} is its own parent", item.id)));
        }
        let size = |value: u64| {
            i64::try_from(value).map_err(|_| {
                Error::InvalidBase(format!("the size of {} is beyond any file", item.id))
            })
        };
        let remote_size = item.size.map(size).transpose()?;
        let local_size = size(item.local.size)?;
        check_timestamp(item.local.mtime)?;
        if let Some(birth) = item.local.identity.birth {
            check_timestamp(birth)?;
        }
        let birth = item.local.identity.birth;
        let result = self
            .conn
            .prepare_cached(
                "INSERT OR REPLACE INTO base_item (root_key, item_id, parent_id, name, kind, size, \
                 content_hash, etag, ctag, modified_ms, local_fs_id, local_inode, \
                 local_birth_sec, local_birth_nsec, local_size, local_mtime_sec, \
                 local_mtime_nsec) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            )
            .and_then(|mut statement| {
                statement.execute(rusqlite::params![
                    root.0,
                    &item.id,
                    &item.parent,
                    &item.name,
                    match item.kind {
                        BaseKind::Folder => "folder",
                        BaseKind::File => "file",
                    },
                    remote_size,
                    item.hash.as_deref(),
                    item.etag.as_deref(),
                    item.ctag.as_deref(),
                    item.modified_ms,
                    item.local.identity.fs_id.to_be_bytes(),
                    bits(item.local.identity.inode),
                    birth.map(|birth| birth.sec),
                    birth.map(|birth| birth.nsec),
                    local_size,
                    item.local.mtime.sec,
                    item.local.mtime.nsec,
                ])
            });
        match result {
            Ok(_) => Ok(()),
            Err(error)
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) =>
            {
                Err(Error::UnknownRoot)
            }
            Err(error) => Err(from_sqlite(&self.path, error)),
        }
    }

    /// Forgets `id`'s base under `root`; whether there was one.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn forget_base(&mut self, root: RootKey, id: &ItemId) -> Result<bool, Error> {
        self.conn
            .execute(
                "DELETE FROM base_item WHERE root_key = ?1 AND item_id = ?2",
                (root.0, id),
            )
            .map(|removed| removed > 0)
            .map_err(|error| from_sqlite(&self.path, error))
    }

    /// The base of `id` under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn base_item(&self, root: RootKey, id: &ItemId) -> Result<Option<BaseItem>, Error> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {BASE_COLUMNS} FROM base_item WHERE root_key = ?1 AND item_id = ?2"
            ))
            .and_then(|mut statement| statement.query_row((root.0, id), base_from_row).optional())
            .map_err(|error| from_sqlite(&self.path, error))
    }

    /// The base items whose parent is `parent` under `root`, by name.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn base_children(&self, root: RootKey, parent: &ItemId) -> Result<Vec<BaseItem>, Error> {
        self.conn
            .prepare_cached(&format!(
                "SELECT {BASE_COLUMNS} FROM base_item WHERE root_key = ?1 AND parent_id = ?2 \
                 ORDER BY name, item_id"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map((root.0, parent), base_from_row)?
                    .collect()
            })
            .map_err(|error| from_sqlite(&self.path, error))
    }

    /// The base items whose local identity is `identity` under `root` (several for hard links),
    /// by id.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn base_by_identity(
        &self,
        root: RootKey,
        identity: &LocalIdentity,
    ) -> Result<Vec<BaseItem>, Error> {
        let found: Vec<BaseItem> = self
            .conn
            .prepare_cached(&format!(
                "SELECT {BASE_COLUMNS} FROM base_item WHERE root_key = ?1 AND local_fs_id = ?2 \
                 AND local_inode = ?3 ORDER BY item_id"
            ))
            .and_then(|mut statement| {
                statement
                    .query_map(
                        (root.0, identity.fs_id.to_be_bytes(), bits(identity.inode)),
                        base_from_row,
                    )?
                    .collect()
            })
            .map_err(|error| from_sqlite(&self.path, error))?;
        // A reused inode with another birth time is another file.
        Ok(found
            .into_iter()
            .filter(|item| item.local.identity.birth == identity.birth)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ids::{AccountKey, DriveId},
        model::HashKind,
    };

    fn store() -> (Store, DriveKey) {
        let mut store =
            Store::in_memory(&AccountKey::new("0123456789abcdef0123456789abcdef").unwrap())
                .unwrap();
        let drive = store
            .add_drive(&DriveId::new("drive").unwrap(), HashKind::QuickXor)
            .unwrap();
        (store, drive)
    }

    fn id(text: &str) -> ItemId {
        ItemId::new(text).unwrap()
    }

    fn identity(inode: u64, birth: Option<i64>) -> LocalIdentity {
        LocalIdentity {
            fs_id: 0xfeed_beef_0000_0001,
            inode,
            birth: birth.map(|sec| Timestamp { sec, nsec: 5 }),
        }
    }

    fn item(name: &str, inode: u64, birth: Option<i64>) -> BaseItem {
        BaseItem {
            id: id(name),
            parent: id("root"),
            name: name.to_owned(),
            kind: BaseKind::File,
            size: Some(3),
            hash: Some("hash".to_owned()),
            etag: Some("e".to_owned()),
            ctag: Some("c".to_owned()),
            modified_ms: Some(1_700_000_000_000),
            local: LocalState {
                identity: identity(inode, birth),
                size: 3,
                mtime: Timestamp {
                    sec: 1_700_000_000,
                    nsec: 999_999_999,
                },
            },
        }
    }

    #[test]
    fn a_root_is_bound_once_and_read_back_whole() {
        let (mut store, drive) = store();
        // A path that is not UTF-8, and an inode above i64::MAX.
        let path = PathBuf::from(std::ffi::OsString::from_vec(
            b"/home/u/One\xffDrive".to_vec(),
        ));
        let local = identity(u64::MAX - 1, None);
        let key = store
            .add_sync_root(drive, &id("root"), &path, local)
            .unwrap();
        let roots = store.sync_roots(drive).unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].key, key);
        assert_eq!(roots[0].local_path, path);
        assert_eq!(roots[0].identity, local);
        assert!(matches!(
            store.add_sync_root(drive, &id("root"), Path::new("/elsewhere"), local),
            Err(Error::RootTaken)
        ));
        assert!(matches!(
            store.add_sync_root(drive, &id("other"), &path, local),
            Err(Error::RootTaken)
        ));
        assert!(matches!(
            store.add_sync_root(drive, &id("other"), Path::new("relative"), local),
            Err(Error::InvalidBase(_))
        ));
        assert!(matches!(
            store.add_sync_root(DriveKey(99), &id("x"), Path::new("/x"), local),
            Err(Error::UnknownDrive)
        ));
    }

    #[test]
    fn base_items_are_found_by_id_parent_and_identity() {
        let (mut store, drive) = store();
        let root = store
            .add_sync_root(
                drive,
                &id("root"),
                Path::new("/home/u/OneDrive"),
                identity(1, Some(1)),
            )
            .unwrap();
        let a = item("a", 10, Some(100));
        // A hard link: another path with the same inode.
        let b = item("b", 10, Some(100));
        // The same inode number reused later: another birth time, another file.
        let c = item("c", 10, Some(200));
        for item in [&a, &b, &c] {
            store.record_base(root, item).unwrap();
        }
        assert_eq!(store.base_item(root, &id("a")).unwrap().as_ref(), Some(&a));
        assert_eq!(
            store.base_children(root, &id("root")).unwrap(),
            [a.clone(), b.clone(), c.clone()]
        );
        assert_eq!(
            store
                .base_by_identity(root, &identity(10, Some(100)))
                .unwrap(),
            [a.clone(), b.clone()]
        );
        assert_eq!(
            store
                .base_by_identity(root, &identity(10, Some(200)))
                .unwrap(),
            [c]
        );
        assert_eq!(
            store.base_by_identity(root, &identity(10, None)).unwrap(),
            Vec::<BaseItem>::new()
        );
        // Recorded again: replaced, not doubled.
        let mut renamed = a.clone();
        renamed.name = "a2".to_owned();
        store.record_base(root, &renamed).unwrap();
        assert_eq!(store.base_item(root, &id("a")).unwrap(), Some(renamed));
        assert!(store.forget_base(root, &id("a")).unwrap());
        assert!(!store.forget_base(root, &id("a")).unwrap());
        assert!(matches!(
            store.record_base(RootKey(99), &a),
            Err(Error::UnknownRoot)
        ));
        let mut own_parent = a.clone();
        own_parent.parent = own_parent.id.clone();
        assert!(matches!(
            store.record_base(root, &own_parent),
            Err(Error::InvalidBase(_))
        ));
        let mut huge = a;
        huge.local.size = u64::MAX;
        assert!(matches!(
            store.record_base(root, &huge),
            Err(Error::InvalidBase(_))
        ));
    }
}
