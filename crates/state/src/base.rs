//! Sync roots and the base: what both sides had at the last successful sync of each item
//! (ARCHITECTURE §6, "Three trees"). M3 and M4 build on these; M2 only keeps them.
//!
//! Local files are known by (file system id, inode, birth time), never `st_dev`; hard links
//! share an inode, so one local identity may belong to several base items.

use std::{
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, TransactionBehavior};

use crate::{
    error::{Error, from_sqlite, is_constraint},
    ids::ItemId,
    steps::step,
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

/// What a sync root is known by besides its folder's identity (ARCHITECTURE §6, "The root is known
/// by its identity and a marker").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RootMark {
    /// The random number in the folder's marker file.
    pub id: [u8; 16],
    /// The UUID of the folder's file system, where the kernel told it.
    pub disk: Option<[u8; 16]>,
    /// How often the marker was counted on ([`Store::record_round`]).
    pub round: u64,
}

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
    /// What else it is known by.
    pub mark: RootMark,
    /// When it was bound, seconds since 1970.
    pub created_at: i64,
}

/// One of the two sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Side {
    /// This computer.
    Local,
    /// The provider.
    Remote,
}

impl Side {
    fn as_sql(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }

    fn from_sql(column: usize, side: Option<String>) -> rusqlite::Result<Option<Self>> {
        side.map(|side| match side.as_str() {
            "local" => Ok(Self::Local),
            "remote" => Ok(Self::Remote),
            _ => Err(bad(column, "an unknown side")),
        })
        .transpose()
    }
}

/// A name my-drive itself gave an item for a moment, to let two items swap names. It is written
/// down before the renaming and removed with the next recorded position, so after a crash the
/// name is not taken for the user's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Interim {
    /// Where the item has that name.
    pub side: Side,
    /// The name.
    pub name: String,
    /// Who was given it, for [`Side::Local`] and only then. That is not always who the base knows,
    /// since an edited file may be a new one.
    pub identity: Option<LocalIdentity>,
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
    /// The remote size, as the provider describes it.
    pub size: Option<u64>,
    /// The remote content hash, as the provider describes it.
    pub hash: Option<String>,
    /// The remote `eTag`.
    pub etag: Option<String>,
    /// The remote `cTag`.
    pub ctag: Option<String>,
    /// The remote file system time, milliseconds since 1970.
    pub modified_ms: Option<i64>,
    /// The local side.
    pub local: LocalState,
    /// The hash of the content here, of the drive's [`HashKind`](crate::HashKind); `None` when it
    /// is not known, and for a folder. `OneDrive` serves some files otherwise than it describes
    /// them (ARCHITECTURE §5): then this and [`LocalState::size`] are what it served, and differ
    /// from [`hash`](Self::hash) and [`size`](Self::size). The local file is only ever compared
    /// with these two, the remote file only with the others.
    pub local_hash: Option<String>,
    /// A name given for a moment, when a plan was cut short in the middle of a swap.
    pub interim: Option<Interim>,
    /// The side my-drive itself began to delete it on, written down before it does: after a crash
    /// in between, its absence there is our own doing.
    pub removing: Option<Side>,
}

/// What both sides have now of an item, as a step read or wrote it: the fields are
/// [`BaseItem`]'s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseFacts {
    /// What it is.
    pub kind: BaseKind,
    /// The remote size, as the provider describes it.
    pub size: Option<u64>,
    /// The remote content hash, as the provider describes it.
    pub hash: Option<String>,
    /// The remote `eTag`.
    pub etag: Option<String>,
    /// The remote `cTag`.
    pub ctag: Option<String>,
    /// The remote file system time, milliseconds since 1970.
    pub modified_ms: Option<i64>,
    /// The local side.
    pub local: LocalState,
    /// The hash of the content here. `None` keeps the one recorded before.
    pub local_hash: Option<String>,
}

/// What a step of a plan changes in the base ([`Store::update_base`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaseUpdate {
    /// The id the item has after the step. Needed with `replaces`, `place` and `facts`.
    pub id: Option<ItemId>,
    /// The item to forget. A step that must not find it after a crash records this alone, before
    /// it acts; the same id again afterwards changes nothing.
    pub forget: Option<ItemId>,
    /// The id the item had until now, which `id` replaces, also as the parent of what is in it.
    pub replaces: Option<ItemId>,
    /// The parent and the name both sides agree on now. Takes [`BaseItem::interim`] away.
    pub place: Option<(ItemId, String)>,
    /// What both sides have now. Takes [`BaseItem::removing`] away.
    pub facts: Option<BaseFacts>,
    /// The items that are gone on both sides.
    pub remove: Vec<ItemId>,
    /// Set when my-drive itself deleted what `remove` names: where and when. The files among them
    /// are counted with it ([`Store::recent_deletions`]). Not set for a deletion that the user was
    /// asked about and agreed to, which would only make the next stop come sooner.
    pub deleted: Option<Deleted>,
}

/// A deletion by my-drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Deleted {
    /// Where it deleted.
    pub side: Side,
    /// When, in seconds since 1970, as the clock says.
    pub at: i64,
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

fn sql_round(round: u64) -> Result<i64, Error> {
    i64::try_from(round).map_err(|_| Error::InvalidBase("a round out of range".to_owned()))
}

const ROOT_COLUMNS: &str = "root_key, drive_key, remote_folder_id, local_path, fs_id, inode, birth_sec, birth_nsec, created_at, marker_id, disk_uuid, round";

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
        mark: RootMark {
            id: row.get(9)?,
            disk: row.get(10)?,
            round: u64::try_from(row.get::<_, i64>(11)?)
                .map_err(|_| bad(11, "a negative round"))?,
        },
    })
}

const BASE_COLUMNS: &str = "item_id, parent_id, name, kind, size, content_hash, etag, ctag, \
     modified_ms, local_fs_id, local_inode, local_birth_sec, local_birth_nsec, local_size, \
     local_mtime_sec, local_mtime_nsec, local_hash, interim_side, interim_name, removing, \
     interim_fs_id, interim_inode, interim_birth_sec, interim_birth_nsec";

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
        local_hash: row.get(16)?,
        interim: match (Side::from_sql(17, row.get(17)?)?, row.get(18)?) {
            (Some(on), Some(name)) => Some(Interim {
                side: on,
                name,
                identity: match (row.get::<_, Option<Vec<u8>>>(20)?, row.get(21)?) {
                    (Some(fs_id), Some(inode)) => Some(LocalIdentity {
                        fs_id: fs_id_from(20, &fs_id)?,
                        inode: unbits(inode),
                        birth: birth(22, row.get(22)?, row.get(23)?)?,
                    }),
                    (None, None) => None,
                    _ => return Err(bad(20, "half an identity")),
                },
            }),
            (None, None) => None,
            _ => return Err(bad(17, "half a name given for a moment")),
        },
        removing: Side::from_sql(19, row.get(19)?)?,
    })
}

/// How long a count of deletions is kept at least, in seconds: 30 days, far beyond any window the
/// safety limits look at.
const KEPT_SECONDS: i64 = 30 * 24 * 60 * 60;

/// How many counts of deletions are kept at least for a root and a side, however old they look.
const KEPT_COUNTS: i64 = 1_000;

/// Whether `?2` is in itself, however far up. `UNION` ends the walk.
pub(crate) const IN_ITSELF: &str = "\
    WITH RECURSIVE above (item_id) AS ( \
      SELECT parent_id FROM base_item WHERE root_key = ?1 AND item_id = ?2 \
      UNION \
      SELECT item.parent_id FROM above CROSS JOIN base_item AS item \
          ON item.root_key = ?1 AND item.item_id = above.item_id) \
    SELECT EXISTS (SELECT 1 FROM above WHERE item_id = ?2 COLLATE NOCASE)";

/// The id `?2` as the drive's tree has it, when it does: ids are the same in any letter case, but
/// are written one way only.
const SPELLED: &str = "coalesce((SELECT item_id FROM remote_item WHERE item_id = ?2 AND drive_key = \
     (SELECT drive_key FROM sync_root WHERE root_key = ?1)), ?2)";

/// What was in `?2` is in `?3` now.
pub(crate) const MOVE_CHILDREN: &str = "\
    UPDATE base_item INDEXED BY base_item_children SET parent_id = coalesce((SELECT item_id FROM remote_item \
           WHERE item_id = ?3 AND drive_key = \
             (SELECT drive_key FROM sync_root WHERE root_key = ?1)), ?3) \
     WHERE root_key = ?1 AND parent_id = ?2";

const INSERT: &str = "\
    WITH known AS (SELECT item_id FROM remote_item WHERE drive_key = \
           (SELECT drive_key FROM sync_root WHERE root_key = ?1) AND item_id IN (?2, ?3)) \
    INSERT OR REPLACE INTO base_item (root_key, item_id, parent_id, name, kind, size, \
           content_hash, etag, ctag, modified_ms, local_fs_id, local_inode, local_birth_sec, \
           local_birth_nsec, local_size, local_mtime_sec, local_mtime_nsec, local_hash, \
           interim_side, interim_name, removing, interim_fs_id, interim_inode, \
           interim_birth_sec, interim_birth_nsec) \
    VALUES (?1, coalesce((SELECT item_id FROM known WHERE item_id = ?2), ?2), \
           coalesce((SELECT item_id FROM known WHERE item_id = ?3), ?3), ?4, ?5, ?6, ?7, ?8, ?9, \
           ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)";

/// A write to `sync_root` that broke one of its rules met another root.
fn taken(path: &Path, error: rusqlite::Error) -> Error {
    if is_constraint(&error) {
        Error::RootTaken
    } else {
        from_sqlite(path, error)
    }
}

fn check_interim(interim: &Interim) -> Result<(), Error> {
    if interim.identity.is_some() != (interim.side == Side::Local) {
        return Err(Error::InvalidBase(
            "a name given for a moment says who has it here, and only here".to_owned(),
        ));
    }
    match interim.identity.and_then(|identity| identity.birth) {
        Some(birth) => check_timestamp(birth),
        None => Ok(()),
    }
}

fn delete(conn: &Connection, root: RootKey, id: &ItemId) -> rusqlite::Result<bool> {
    conn.prepare_cached("DELETE FROM base_item WHERE root_key = ?1 AND item_id = ?2")?
        .execute((root.0, id))
        .map(|removed| removed > 0)
}

/// Removes `id`; whether it was a file.
fn remove(conn: &Connection, root: RootKey, id: &ItemId) -> rusqlite::Result<bool> {
    conn.prepare_cached(
        "DELETE FROM base_item WHERE root_key = ?1 AND item_id = ?2 RETURNING kind = 'file'",
    )?
    .query_row((root.0, id), |row| row.get(0))
    .optional()
    .map(|file| file.unwrap_or(false))
}

/// Counts `files` deleted files, and forgets the oldest counts. The clock alone never decides that:
/// one that is wrong for a while would have all of them forgotten.
fn count(conn: &Connection, root: RootKey, deleted: Deleted, files: i64) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO recent_deletion (root_key, side, deleted_at, files) VALUES (?1, ?2, ?3, ?4) \
         ON CONFLICT DO UPDATE SET files = files + excluded.files",
    )?
    .execute((root.0, deleted.side.as_sql(), deleted.at, files))?;
    conn.prepare_cached(
        "DELETE FROM recent_deletion WHERE root_key = ?1 AND side = ?2 AND deleted_at < ?3 \
            AND deleted_at < (SELECT deleted_at FROM recent_deletion \
                  WHERE root_key = ?1 AND side = ?2 ORDER BY deleted_at DESC LIMIT 1 OFFSET ?4)",
    )?
    .execute((
        root.0,
        deleted.side.as_sql(),
        deleted.at.saturating_sub(KEPT_SECONDS),
        KEPT_COUNTS - 1,
    ))?;
    Ok(())
}

fn select(conn: &Connection, root: RootKey, id: &ItemId) -> rusqlite::Result<Option<BaseItem>> {
    conn.prepare_cached(&format!(
        "SELECT {BASE_COLUMNS} FROM base_item WHERE root_key = ?1 AND item_id = ?2"
    ))?
    .query_row((root.0, id), base_from_row)
    .optional()
}

/// The item `id` after `update`, when `before` was known of it; `None` when that is too little to
/// know it by.
fn updated(id: &ItemId, before: Option<BaseItem>, update: &BaseUpdate) -> Option<BaseItem> {
    let mut item = match (before, &update.place, &update.facts) {
        (Some(before), ..) => before,
        (None, Some((parent, name)), Some(facts)) => BaseItem {
            id: id.clone(),
            parent: parent.clone(),
            name: name.clone(),
            kind: facts.kind,
            size: None,
            hash: None,
            etag: None,
            ctag: None,
            modified_ms: None,
            local: facts.local,
            local_hash: None,
            interim: None,
            removing: None,
        },
        _ => return None,
    };
    item.id = id.clone();
    if let Some((parent, name)) = &update.place {
        item.parent = parent.clone();
        item.name.clone_from(name);
        item.interim = None;
    }
    if let Some(facts) = &update.facts {
        item.kind = facts.kind;
        item.size = facts.size;
        item.hash.clone_from(&facts.hash);
        item.etag.clone_from(&facts.etag);
        item.ctag.clone_from(&facts.ctag);
        item.modified_ms = facts.modified_ms;
        item.local = facts.local;
        if facts.local_hash.is_some() || facts.kind == BaseKind::Folder {
            item.local_hash.clone_from(&facts.local_hash);
        }
        item.removing = None;
    }
    Some(item)
}

fn insert(conn: &Connection, path: &Path, root: RootKey, item: &BaseItem) -> Result<(), Error> {
    if item.parent == item.id {
        return Err(Error::InvalidBase(format!("{} is its own parent", item.id)));
    }
    if item.kind == BaseKind::Folder && item.local_hash.is_some() {
        return Err(Error::InvalidBase(format!(
            "{} is a folder with a content hash",
            item.id
        )));
    }
    let size = |value: u64| {
        i64::try_from(value)
            .map_err(|_| Error::InvalidBase(format!("the size of {} is beyond any file", item.id)))
    };
    let remote_size = item.size.map(size).transpose()?;
    let local_size = size(item.local.size)?;
    check_timestamp(item.local.mtime)?;
    let birth = item.local.identity.birth;
    if let Some(birth) = birth {
        check_timestamp(birth)?;
    }
    if let Some(interim) = &item.interim {
        check_interim(interim)?;
    }
    let given = item.interim.as_ref().and_then(|interim| interim.identity);
    let given_birth = given.and_then(|identity| identity.birth);
    conn.prepare_cached(INSERT)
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
                item.local_hash.as_deref(),
                item.interim.as_ref().map(|interim| interim.side.as_sql()),
                item.interim.as_ref().map(|interim| &interim.name),
                item.removing.map(Side::as_sql),
                given.map(|identity| identity.fs_id.to_be_bytes()),
                given.map(|identity| bits(identity.inode)),
                given_birth.map(|birth| birth.sec),
                given_birth.map(|birth| birth.nsec),
            ])
        })
        .map_err(|error| from_sqlite(path, error))?;
    // Only a write of an item can put it in itself, so with this no loop is ever stored.
    let in_itself: bool = conn
        .prepare_cached(IN_ITSELF)
        .and_then(|mut statement| statement.query_row((root.0, &item.id), |row| row.get(0)))
        .map_err(|error| from_sqlite(path, error))?;
    if in_itself {
        return Err(Error::InvalidBase(format!("{} is in itself", item.id)));
    }
    Ok(())
}

impl Store {
    /// Binds the local folder `local_path`, whose identity is `identity` and which is marked
    /// as `mark` says, to the drive folder `remote_folder`. The caller has checked the folder
    /// (ARCHITECTURE §6, "Where a sync root may be").
    ///
    /// # Errors
    ///
    /// [`Error::RootTaken`] when the drive folder or the local path is already a root, or the
    /// marker is one's (the folder is a copy of it, or the same folder at another path);
    /// [`Error::InvalidBase`] for a path that is not absolute or longer than `PATH_MAX`, or a
    /// round beyond `i64::MAX`;
    /// [`Error::UnknownDrive`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn add_sync_root(
        &mut self,
        drive: DriveKey,
        remote_folder: &ItemId,
        local_path: &Path,
        identity: LocalIdentity,
        mark: &RootMark,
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
        let round = sql_round(mark.round)?;
        let result = self.conn.execute(
            "INSERT INTO sync_root (drive_key, remote_folder_id, local_path, fs_id, inode, \
             birth_sec, birth_nsec, created_at, marker_id, disk_uuid, round) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            (
                drive.0,
                remote_folder,
                bytes,
                identity.fs_id.to_be_bytes(),
                bits(identity.inode),
                identity.birth.map(|birth| birth.sec),
                identity.birth.map(|birth| birth.nsec),
                now_secs(),
                mark.id,
                mark.disk,
                round,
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

    /// Records that `root`'s marker was counted on to `round`. The marker is counted first, and this
    /// is on the disk when it returns: before a cycle's first change, and again after the last
    /// change to the base. So the marker is never behind, and at most one ahead.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidBase`] unless `round` is the recorded one or the next (nothing is
    /// written): anything else is another copy of the folder or of the database;
    /// [`Error::UnknownRoot`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn record_round(&mut self, root: RootKey, round: u64) -> Result<(), Error> {
        let fail = |error| from_sqlite(&self.path, error);
        let new = sql_round(round)?;
        let changed = self
            .conn
            .prepare_cached(
                "UPDATE sync_root SET round = ?2 WHERE root_key = ?1 AND ?2 - round IN (0, 1)",
            )
            .and_then(|mut statement| statement.execute((root.0, new)))
            .map_err(fail)?;
        if changed > 0 {
            return Ok(());
        }
        let recorded: Option<i64> = self
            .conn
            .query_row(
                "SELECT round FROM sync_root WHERE root_key = ?1",
                [root.0],
                |row| row.get(0),
            )
            .optional()
            .map_err(fail)?;
        Err(recorded.map_or(Error::UnknownRoot, |recorded| {
            Error::InvalidBase(format!("the round {round} does not follow {recorded}"))
        }))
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

    /// Records `item` whole as synced under `root`, replacing what was recorded for its id. A step
    /// of a plan is recorded with [`update_base`](Self::update_base) instead.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownRoot`]; [`Error::InvalidBase`] for an item that is in itself, however deep, a
    /// folder with a content hash, a size beyond any file, a time out of range or a name given for
    /// a moment that does not say who has it here; [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn record_base(&mut self, root: RootKey, item: &BaseItem) -> Result<(), Error> {
        self.with_root(root, |transaction, path| {
            insert(transaction, path, root, item)
        })
    }

    /// Records in the base what a step of a plan changed: all of `update` or, when it fails,
    /// nothing, also after a crash. What is recorded with [`BaseUpdate::forget`] before the step
    /// acts is a call of its own.
    ///
    /// Of an item the base does not have, only one with a place *and* facts is recorded: with
    /// less it stays unknown, which is a new item and never a deleted one. To remove or forget
    /// what is not there changes nothing.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownRoot`]; [`Error::InvalidBase`] as [`record_base`](Self::record_base), or
    /// for something to record without the item's id; [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn update_base(&mut self, root: RootKey, update: &BaseUpdate) -> Result<(), Error> {
        self.with_root(root, |transaction, path| {
            let fail = |error| from_sqlite(path, error);
            if let Some(forget) = &update.forget {
                delete(transaction, root, forget).map_err(fail)?;
            }
            let mut files = 0;
            for id in &update.remove {
                files += i64::from(remove(transaction, root, id).map_err(fail)?);
            }
            step("record a step: what is gone")?;
            if let Some(deleted) = update.deleted
                && files > 0
            {
                count(transaction, root, deleted, files).map_err(fail)?;
                step("record a step: how much was deleted")?;
            }
            if update.replaces.is_none() && update.place.is_none() && update.facts.is_none() {
                return Ok(());
            }
            let Some(id) = &update.id else {
                return Err(Error::InvalidBase(
                    "a step without its item's id".to_owned(),
                ));
            };
            let mut before = None;
            for known in update.replaces.iter().chain([id]) {
                if before.is_none() {
                    before = select(transaction, root, known).map_err(fail)?;
                }
            }
            if let Some(old) = &update.replaces {
                for known in [old, id] {
                    delete(transaction, root, known).map_err(fail)?;
                }
                transaction
                    .prepare_cached(MOVE_CHILDREN)
                    .and_then(|mut statement| statement.execute((root.0, old, id)))
                    .map_err(fail)?;
            }
            step("record a step: the other id")?;
            if let Some(item) = updated(id, before, update) {
                insert(transaction, path, root, &item)?;
            }
            step("record a step: the item")
        })
    }

    /// Writes down that `id` is about to get the name `interim` for a moment, before it does. The
    /// next place recorded for it takes that away. Whether the base has the item: without one there
    /// is nothing to take the name for the user's.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidBase`] unless it says who has the name exactly when that is here, or for a
    /// time out of range; [`Error::UnknownRoot`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn mark_interim(
        &mut self,
        root: RootKey,
        id: &ItemId,
        interim: &Interim,
    ) -> Result<bool, Error> {
        check_interim(interim)?;
        self.with_root(root, |transaction, path| {
            let given = interim.identity;
            let birth = given.and_then(|identity| identity.birth);
            transaction
                .prepare_cached(
                    "UPDATE base_item SET interim_side = ?3, interim_name = ?4, \
                     interim_fs_id = ?5, interim_inode = ?6, interim_birth_sec = ?7, \
                     interim_birth_nsec = ?8 WHERE root_key = ?1 AND item_id = ?2",
                )
                .and_then(|mut statement| {
                    statement.execute((
                        root.0,
                        id,
                        interim.side.as_sql(),
                        &interim.name,
                        given.map(|identity| identity.fs_id.to_be_bytes()),
                        given.map(|identity| bits(identity.inode)),
                        birth.map(|birth| birth.sec),
                        birth.map(|birth| birth.nsec),
                    ))
                })
                .map(|changed| changed > 0)
                .map_err(|error| from_sqlite(path, error))
        })
    }

    /// Writes down that my-drive is about to delete `ids` on `side`, before it does; with `None`,
    /// that it did not. All of them or none. An id the base does not have is passed over.
    ///
    /// # Errors
    ///
    /// [`Error::UnknownRoot`], [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn mark_removing(
        &mut self,
        root: RootKey,
        ids: &[ItemId],
        side: Option<Side>,
    ) -> Result<(), Error> {
        self.with_root(root, |transaction, path| {
            for id in ids {
                transaction
                    .prepare_cached(
                        "UPDATE base_item SET removing = ?3 WHERE root_key = ?1 AND item_id = ?2",
                    )
                    .and_then(|mut statement| {
                        statement.execute((root.0, id, side.map(Side::as_sql)))
                    })
                    .map_err(|error| from_sqlite(path, error))?;
                step("mark what is about to be deleted")?;
            }
            Ok(())
        })
    }

    /// The drive folder `root` is bound to has another id now, `new`: the binding takes it, and so
    /// does every base item directly in it as its parent.
    ///
    /// # Errors
    ///
    /// [`Error::RootTaken`] when another root is bound to `new`; [`Error::UnknownRoot`],
    /// [`Error::Unavailable`], [`Error::Corrupt`]. Nothing is changed then.
    pub fn replace_root_id(&mut self, root: RootKey, new: &ItemId) -> Result<(), Error> {
        self.with_root(root, |transaction, path| {
            let fail = |error| from_sqlite(path, error);
            let old: ItemId = transaction
                .query_row(
                    "SELECT remote_folder_id FROM sync_root WHERE root_key = ?1",
                    [root.0],
                    |row| row.get(0),
                )
                .map_err(fail)?;
            // The folder itself is never in its base.
            delete(transaction, root, new).map_err(fail)?;
            transaction
                .execute(MOVE_CHILDREN, (root.0, &old, new))
                .map_err(fail)?;
            step("give a root its new id")?;
            transaction
                .execute(
                    &format!(
                        "UPDATE sync_root SET remote_folder_id = {SPELLED} WHERE root_key = ?1"
                    ),
                    (root.0, new),
                )
                .map(|_| ())
                .map_err(|error| taken(path, error))
        })
    }

    /// Binds `root` again, to the drive folder `remote_folder` and to another folder at its path,
    /// which is `identity` and marked `mark`, and empties its base: nothing that was synced before
    /// says anything about that folder, so nothing in it can look deleted. What other roots have,
    /// and what is known of the drive, stays.
    ///
    /// # Errors
    ///
    /// [`Error::RootTaken`] when the drive folder or the marker is another root's;
    /// [`Error::InvalidBase`] as [`add_sync_root`](Self::add_sync_root); [`Error::UnknownRoot`],
    /// [`Error::Unavailable`], [`Error::Corrupt`]. Nothing is changed then.
    pub fn rebind_root(
        &mut self,
        root: RootKey,
        remote_folder: &ItemId,
        identity: LocalIdentity,
        mark: &RootMark,
    ) -> Result<(), Error> {
        if let Some(birth) = identity.birth {
            check_timestamp(birth)?;
        }
        let round = sql_round(mark.round)?;
        self.with_root(root, |transaction, path| {
            transaction
                .execute("DELETE FROM base_item WHERE root_key = ?1", [root.0])
                .map_err(|error| from_sqlite(path, error))?;
            step("bind a root again")?;
            transaction
                .execute(
                    &format!(
                        "UPDATE sync_root SET remote_folder_id = {SPELLED}, fs_id = ?3, \
                         inode = ?4, birth_sec = ?5, birth_nsec = ?6, created_at = ?7, \
                         marker_id = ?8, disk_uuid = ?9, round = ?10 WHERE root_key = ?1"
                    ),
                    (
                        root.0,
                        remote_folder,
                        identity.fs_id.to_be_bytes(),
                        bits(identity.inode),
                        identity.birth.map(|birth| birth.sec),
                        identity.birth.map(|birth| birth.nsec),
                        now_secs(),
                        mark.id,
                        mark.disk,
                        round,
                    ),
                )
                .map(|_| ())
                .map_err(|error| taken(path, error))
        })
    }

    /// How many files my-drive deleted on `side` since `since` (seconds since 1970), without those
    /// before the last [`clear_deletions`](Self::clear_deletions). What a clock that was put back
    /// since then leaves in the future counts too; one that was put forward looks like time that
    /// has passed.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn recent_deletions(&self, root: RootKey, side: Side, since: i64) -> Result<u64, Error> {
        self.conn
            .prepare_cached(
                "SELECT coalesce(sum(files), 0) FROM recent_deletion \
                  WHERE root_key = ?1 AND side = ?2 AND deleted_at >= ?3",
            )
            .and_then(|mut statement| {
                statement.query_row((root.0, side.as_sql(), since), |row| {
                    u64::try_from(row.get::<_, i64>(0)?).map_err(|_| bad(0, "a negative count"))
                })
            })
            .map_err(|error| from_sqlite(&self.path, error))
    }

    /// Begins to count the deletions of `root` anew, on both sides: the user was asked, and has
    /// answered.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn clear_deletions(&mut self, root: RootKey) -> Result<(), Error> {
        self.conn
            .execute("DELETE FROM recent_deletion WHERE root_key = ?1", [root.0])
            .map(|_| ())
            .map_err(|error| from_sqlite(&self.path, error))
    }

    /// Runs `write` in one transaction, for a root that is there.
    fn with_root<T>(
        &mut self,
        root: RootKey,
        write: impl FnOnce(&Transaction<'_>, &Path) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let path = &self.path;
        let fail = |error| from_sqlite(path, error);
        let transaction = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(fail)?;
        let known: bool = transaction
            .prepare_cached("SELECT EXISTS (SELECT 1 FROM sync_root WHERE root_key = ?1)")
            .and_then(|mut statement| statement.query_row([root.0], |row| row.get(0)))
            .map_err(fail)?;
        if !known {
            return Err(Error::UnknownRoot);
        }
        let result = write(&transaction, path)?;
        step("commit what the base has now")?;
        transaction.commit().map_err(fail)?;
        Ok(result)
    }

    /// Forgets `id`'s base under `root`; whether there was one.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn forget_base(&mut self, root: RootKey, id: &ItemId) -> Result<bool, Error> {
        delete(&self.conn, root, id).map_err(|error| from_sqlite(&self.path, error))
    }

    /// The base of `id` under `root`.
    ///
    /// # Errors
    ///
    /// [`Error::Unavailable`], [`Error::Corrupt`].
    pub fn base_item(&self, root: RootKey, id: &ItemId) -> Result<Option<BaseItem>, Error> {
        select(&self.conn, root, id).map_err(|error| from_sqlite(&self.path, error))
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

    fn mark(byte: u8) -> RootMark {
        RootMark {
            id: [byte; 16],
            disk: None,
            round: 1,
        }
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
            local_hash: Some("hash".to_owned()),
            interim: None,
            removing: None,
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
        let marked = RootMark {
            disk: Some([7; 16]),
            ..mark(0xa5)
        };
        let key = store
            .add_sync_root(drive, &id("root"), &path, local, &marked)
            .unwrap();
        let roots = store.sync_roots(drive).unwrap();
        assert_eq!(roots.len(), 1);
        assert_eq!(roots[0].key, key);
        assert_eq!(roots[0].local_path, path);
        assert_eq!(roots[0].identity, local);
        assert_eq!(roots[0].mark, marked);
        // A copy of the folder, with the marker in it.
        assert!(matches!(
            store.add_sync_root(
                drive,
                &id("other"),
                Path::new("/copy"),
                identity(5, None),
                &mark(0xa5)
            ),
            Err(Error::RootTaken)
        ));
        assert!(matches!(
            store.add_sync_root(drive, &id("root"), Path::new("/elsewhere"), local, &mark(1)),
            Err(Error::RootTaken)
        ));
        assert!(matches!(
            store.add_sync_root(drive, &id("other"), &path, local, &mark(1)),
            Err(Error::RootTaken)
        ));
        assert!(matches!(
            store.add_sync_root(drive, &id("other"), Path::new("relative"), local, &mark(1)),
            Err(Error::InvalidBase(_))
        ));
        assert!(matches!(
            store.add_sync_root(DriveKey(99), &id("x"), Path::new("/x"), local, &mark(1)),
            Err(Error::UnknownDrive)
        ));
    }

    /// The marker is counted first, so the database follows by one, and never goes back or jumps.
    #[test]
    fn a_round_follows_the_one_before_it() {
        let (mut store, drive) = store();
        let path = Path::new("/home/u/OneDrive");
        let root = store
            .add_sync_root(drive, &id("root"), path, identity(1, None), &mark(1))
            .unwrap();
        for round in [1, 2, 2, 3] {
            store.record_round(root, round).unwrap();
            assert_eq!(store.sync_roots(drive).unwrap()[0].mark.round, round);
        }
        for round in [0, 2, 5, u64::MAX] {
            assert!(matches!(
                store.record_round(root, round),
                Err(Error::InvalidBase(_))
            ));
        }
        assert_eq!(store.sync_roots(drive).unwrap()[0].mark.round, 3);
        assert!(matches!(
            store.record_round(RootKey(99), 1),
            Err(Error::UnknownRoot)
        ));
        let beyond = RootMark {
            round: u64::MAX,
            ..mark(2)
        };
        let other = Path::new("/home/u/Other");
        assert!(matches!(
            store.add_sync_root(drive, &id("other"), other, identity(2, None), &beyond),
            Err(Error::InvalidBase(_))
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
                &mark(1),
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
        // Served otherwise than described: both are kept, each in its place.
        let mut otherwise = a.clone();
        otherwise.size = Some(20);
        otherwise.local_hash = Some("served".to_owned());
        store.record_base(root, &otherwise).unwrap();
        assert_eq!(store.base_item(root, &id("a")).unwrap(), Some(otherwise));
        // In the middle of a swap, and of a deletion.
        for (side, removing) in [(Side::Local, Side::Remote), (Side::Remote, Side::Local)] {
            let mut halfway = a.clone();
            halfway.interim = Some(Interim {
                side,
                name: ".my-drive-tmp-1".to_owned(),
                identity: (side == Side::Local).then(|| identity(u64::MAX, Some(3))),
            });
            halfway.removing = Some(removing);
            store.record_base(root, &halfway).unwrap();
            // The id in other letters is the same item.
            assert_eq!(store.base_item(root, &id("A")).unwrap(), Some(halfway));
        }
        assert_eq!(store.base_children(root, &id("ROOT")).unwrap().len(), 3);
        let mut folder = a.clone();
        folder.kind = BaseKind::Folder;
        assert!(matches!(
            store.record_base(root, &folder),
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
