//! The account file, `$XDG_STATE_HOME/my-drive/accounts.json`: what the daemon keeps about each
//! account between runs, and the sign-ins still to delete from the password store. Never a
//! token (ARCHITECTURE §8: refresh tokens live only in the Secret Service).
//!
//! # Writing
//!
//! Every change writes the whole file again, atomically: a new file `.accounts.json.<random>.tmp`
//! is created beside it (`O_EXCL | O_NOFOLLOW`, mode 0600 whatever the umask), written, synced,
//! renamed over `accounts.json`, and the folder is synced. A crash at any point leaves either the
//! old file or the new one, never a mixture; temporary files a crash left behind are removed when
//! the file is next loaded. The folder is the user's own, mode 0700 (the window keeps its own
//! `window.toml` in it too), and nothing in it is followed through a symbolic link.
//!
//! # Changes cut short
//!
//! An account being added is written with `pending: "adding"` before its sign-in is stored, and
//! one being signed out with `pending: "signing_out"` before its sign-in is deleted; the mark is
//! removed once that is done. A record still marked when the file is loaded (the daemon stopped
//! in between) is removed and its sign-in queued for deletion, so neither a half-added account
//! nor a sign-in without an account survives a crash.
//!
//! # Reading
//!
//! A file of a newer format (`version` above [`VERSION`]) stops the daemon rather than being
//! overwritten. Every new field or value this file may hold raises [`VERSION`], so a version-1
//! file with a field or value this build does not know was not written by my-drive: unknown
//! fields are refused, not carried along. A file that cannot be read (not JSON, an unknown
//! field at the top, more than [`MAX_ACCOUNTS`] accounts) is set aside as
//! `accounts.json.set-aside-<unix time>` and the daemon starts without accounts. A record that
//! breaks a rule (unreadable, an unknown field, an id that is not an id, a duplicate id, an
//! unknown provider) is dropped and logged, and the original file is set aside the same way
//! before the cleaned one is written, so nothing a person may want back is lost; the sign-in of
//! a dropped record is left in the password store, never queued for deletion (the record may be
//! the account of a newer my-drive). Only the cut-short changes below are finished without
//! setting the file aside. The queue holds at most [`MAX_QUEUED`] ids: past it the oldest entry
//! is given up (its sign-in stays in the password store, logged), which takes a password store
//! out of reach for longer than thousands of sign-outs.

use std::{
    collections::HashSet,
    io::{self, Read as _, Write as _},
    os::fd::OwnedFd,
    path::PathBuf,
};

use my_drive_ipc::types::{StatusReason, check_name, is_id};
use my_drive_onedrive::{AccountIdentity, ClientId, IdentityParts, Quota};
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

/// The file's name in the state folder.
pub(crate) const FILE: &str = "accounts.json";

/// The format this version writes and the newest it reads.
pub(crate) const VERSION: u32 = 1;

/// The largest file read, in bytes: far beyond any real number of accounts, so a file grown by
/// mistake cannot exhaust memory.
const FILE_LIMIT: u64 = 16 * 1024 * 1024;

/// The most accounts the daemon keeps: far beyond any real use. A sign-in of one more is
/// refused, and a file with more is set aside.
pub(crate) const MAX_ACCOUNTS: usize = 1000;

/// The most sign-ins waiting to be deleted.
pub(crate) const MAX_QUEUED: usize = 10_000;

/// The permissions of the state folder and the file: the user's alone.
const FOLDER_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

/// What the account file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Stored {
    /// The accounts, in the order they were added.
    pub(crate) accounts: Vec<AccountRecord>,
    /// The account ids whose sign-in is still to be deleted from the password store.
    pub(crate) pending_key_deletions: Vec<String>,
}

/// One account as it is kept between runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AccountRecord {
    /// 32 hexadecimal digits, random, never reused; also the key of its sign-in in the password
    /// store.
    pub(crate) id: String,
    /// The provider, `onedrive`.
    pub(crate) provider: String,
    /// The name shown ("Personal", the organisation's name, "Work", or the user's choice).
    pub(crate) name: String,
    /// The canonical identity of its first sign-in (ARCHITECTURE §5), replaced only when the same
    /// person's drive was replaced and the account has no folder.
    pub(crate) identity: AccountIdentity,
    /// The client id its stored sign-in was issued to: the built-in one or the user's own.
    pub(crate) client_id: ClientId,
    /// The client id it had before a change of client id that may have been cut short: the
    /// stored sign-in is for one of the two (see [`crate::account`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) previous_client_id: Option<ClientId>,
    /// Signed out, and why; its stored sign-in is not used again until a new sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) signed_out: Option<SignedOut>,
    /// The last storage figures and when they were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) storage: Option<StoredStorage>,
    /// A change cut short if the daemon stops now (see the module documentation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) pending: Option<Pending>,
}

impl PartialEq for AccountRecord {
    fn eq(&self, other: &Self) -> bool {
        // `AccountIdentity` compares accounts, not values: its stored form is compared here.
        let parts = |record: &Self| IdentityParts::from(record.identity.clone());
        self.id == other.id
            && self.provider == other.provider
            && self.name == other.name
            && parts(self) == parts(other)
            && self.client_id == other.client_id
            && self.previous_client_id == other.previous_client_id
            && self.signed_out == other.signed_out
            && self.storage == other.storage
            && self.pending == other.pending
    }
}

impl Eq for AccountRecord {}

/// Why an account is signed out: an answer of Microsoft's that stops the account's session
/// and that asking again cannot change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SignedOut {
    /// Microsoft ended the sign-in (`sign_in_again`).
    Ended,
    /// The stored sign-in belongs to another account.
    AccountMismatch,
    /// The organisation requires its administrator to approve the app.
    AdminConsentRequired,
    /// A policy of the organisation blocks the sign-in.
    BlockedByPolicy,
    /// The sign-in no longer grants a permission my-drive needs.
    PermissionsNotGranted,
    /// Microsoft refuses the app registration, or answers the refresh with another lasting
    /// error.
    ClientRefused,
}

impl SignedOut {
    /// The reason the interface gives.
    pub(crate) fn reason(self) -> StatusReason {
        match self {
            Self::Ended => StatusReason::Ended,
            Self::AccountMismatch => StatusReason::AccountMismatch,
            Self::AdminConsentRequired => StatusReason::AdminConsentRequired,
            Self::BlockedByPolicy => StatusReason::BlockedByPolicy,
            Self::PermissionsNotGranted => StatusReason::PermissionsNotGranted,
            Self::ClientRefused => StatusReason::ClientRefused,
        }
    }
}

/// A change in progress.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pending {
    /// The account is being added: its sign-in may be in the password store or not yet.
    Adding,
    /// The account is being signed out: its sign-in may be deleted already.
    SigningOut,
}

/// The storage figures as Microsoft gave them, and when (seconds since 1970).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StoredStorage {
    pub(crate) total: Option<u64>,
    pub(crate) used: Option<u64>,
    pub(crate) remaining: Option<u64>,
    pub(crate) deleted: Option<u64>,
    pub(crate) state: Option<String>,
    pub(crate) checked_at: i64,
}

impl StoredStorage {
    /// The figures of `quota`, read at `checked_at`.
    pub(crate) fn new(quota: &Quota, checked_at: i64) -> Self {
        Self {
            total: quota.total,
            used: quota.used,
            remaining: quota.remaining,
            deleted: quota.deleted,
            state: quota.state.clone(),
            checked_at,
        }
    }

    /// The figures as a [`Quota`] again.
    pub(crate) fn quota(&self) -> Quota {
        let mut quota = Quota::default();
        quota.total = self.total;
        quota.used = self.used;
        quota.remaining = self.remaining;
        quota.deleted = self.deleted;
        quota.state.clone_from(&self.state);
        quota
    }
}

/// The file as written.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OnDisk {
    version: u32,
    #[serde(default)]
    accounts: Vec<serde_json::Value>,
    #[serde(default)]
    pending_key_deletions: Vec<serde_json::Value>,
}

/// Why the account file cannot be used.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FileError {
    /// The state folder is not a folder of the user's own (a symbolic link, a file, another
    /// user's folder); it is left as it is.
    #[error("{path} is not a folder of the user's own; it is left as it is")]
    NotOurs {
        /// The folder.
        path: PathBuf,
    },
    /// A newer version of my-drive wrote the file: this one does not overwrite it.
    #[error(
        "{path} was written by a newer my-drive (format {found}, this one reads up to \
         {VERSION}); start the newer version"
    )]
    Newer {
        /// The file.
        path: PathBuf,
        /// The format it has.
        found: u32,
    },
    /// The folder or the file could not be read or written.
    #[error("cannot {what} {path}")]
    Io {
        /// What failed: "read", "write", "create".
        what: &'static str,
        /// The folder or file.
        path: PathBuf,
        /// The system's error.
        #[source]
        source: io::Error,
    },
}

/// The account file in a state folder.
#[derive(Debug, Clone)]
pub(crate) struct AccountFile {
    /// `$XDG_STATE_HOME/my-drive`.
    folder: PathBuf,
}

impl AccountFile {
    /// The file in `folder` (`$XDG_STATE_HOME/my-drive`); nothing is read or made yet.
    pub(crate) fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    /// The file's path.
    pub(crate) fn path(&self) -> PathBuf {
        self.folder.join(FILE)
    }

    /// Reads the file (an empty [`Stored`] when there is none), removes the records of changes
    /// cut short (queuing their sign-ins for deletion) and the temporary files of writes cut
    /// short. Blocking: run it in `spawn_blocking`. Returns whether anything was cleaned up, in
    /// which case the caller writes the file again.
    ///
    /// # Errors
    ///
    /// [`FileError::Newer`] for a newer format, [`FileError::NotOurs`] and [`FileError::Io`]
    /// when the folder or file cannot be used.
    pub(crate) fn load(&self) -> Result<(Stored, bool), FileError> {
        let folder = self.open_folder()?;
        remove_temporaries(&folder);
        let Some(bytes) = self.read(&folder)? else {
            return Ok((Stored::default(), false));
        };
        match parse(&bytes) {
            Parsed::Unreadable(why) => {
                Self::set_aside(&folder, &why.to_string(), Aside::Move);
                Ok((Stored::default(), false))
            }
            Parsed::Newer(found) => Err(FileError::Newer {
                path: self.path(),
                found,
            }),
            Parsed::Read(stored, cleaned) => {
                if cleaned.set_aside {
                    // A copy: the file stays in place until the cleaned one replaces it, so a
                    // crash in between loses nothing.
                    Self::set_aside(
                        &folder,
                        "records that break a rule were dropped",
                        Aside::Copy,
                    );
                }
                Ok((stored, cleaned.changed))
            }
        }
    }

    /// Writes `stored` atomically (see the module documentation). Blocking: run it in
    /// `spawn_blocking`.
    ///
    /// # Errors
    ///
    /// [`FileError::NotOurs`] and [`FileError::Io`]; the old file is then left as it was.
    pub(crate) fn save(&self, stored: &Stored) -> Result<(), FileError> {
        let folder = self.open_folder()?;
        let write_error = |source: io::Error| FileError::Io {
            what: "write",
            path: self.path(),
            source,
        };
        let text = render(stored).map_err(write_error)?;
        let temporary = temporary_name().map_err(write_error)?;
        let file = rustix::fs::openat(
            &folder,
            temporary.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::from_raw_mode(FILE_MODE),
        )
        .map_err(|error| write_error(error.into()))?;
        let written = (|| {
            // The mode asked for is lowered by the umask; make sure it is exactly 0600.
            rustix::fs::fchmod(&file, Mode::from_raw_mode(FILE_MODE))?;
            let mut file = std::fs::File::from(file);
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            rustix::fs::renameat(&folder, temporary.as_str(), &folder, FILE)?;
            rustix::fs::fsync(&folder)?;
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = written {
            let _ = rustix::fs::unlinkat(&folder, temporary.as_str(), AtFlags::empty());
            return Err(write_error(error));
        }
        debug!("the account file was written");
        Ok(())
    }

    /// Makes the state folder if needed (0700, its parents too, as the XDG base directory rules
    /// ask), and opens it without following a symbolic link, after checking it is the user's
    /// own; makes it 0700 when it is not.
    fn open_folder(&self) -> Result<OwnedFd, FileError> {
        let io_error = |what, source| FileError::Io {
            what,
            path: self.folder.clone(),
            source,
        };
        if let Some(parent) = self.folder.parent() {
            std::os::unix::fs::DirBuilderExt::mode(
                std::fs::DirBuilder::new().recursive(true),
                FOLDER_MODE,
            )
            .create(parent)
            .map_err(|error| io_error("create", error))?;
        }
        match std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), FOLDER_MODE)
            .create(&self.folder)
        {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io_error("create", error)),
        }
        let folder = match rustix::fs::open(
            &self.folder,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(folder) => folder,
            Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
                return Err(FileError::NotOurs {
                    path: self.folder.clone(),
                });
            }
            Err(error) => return Err(io_error("read", error.into())),
        };
        let stat = rustix::fs::fstat(&folder).map_err(|error| io_error("read", error.into()))?;
        if stat.st_uid != rustix::process::geteuid().as_raw() {
            return Err(FileError::NotOurs {
                path: self.folder.clone(),
            });
        }
        if stat.st_mode & 0o7777 != FOLDER_MODE {
            rustix::fs::fchmod(&folder, Mode::from_raw_mode(FOLDER_MODE))
                .map_err(|error| io_error("write", error.into()))?;
        }
        Ok(folder)
    }

    /// The file's bytes, `None` when there is none.
    fn read(&self, folder: &OwnedFd) -> Result<Option<Vec<u8>>, FileError> {
        let read_error = |source: io::Error| FileError::Io {
            what: "read",
            path: self.path(),
            source,
        };
        // Non-blocking, so a FIFO put in its place cannot hang the start; it is refused below as
        // not a regular file.
        let file = match rustix::fs::openat(
            folder,
            FILE,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
        ) {
            Ok(file) => file,
            Err(rustix::io::Errno::NOENT) => return Ok(None),
            Err(error) => return Err(read_error(error.into())),
        };
        let stat = rustix::fs::fstat(&file).map_err(|error| read_error(error.into()))?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
            return Err(read_error(io::Error::other("not a regular file")));
        }
        let mut bytes = Vec::new();
        std::fs::File::from(file)
            .take(FILE_LIMIT + 1)
            .read_to_end(&mut bytes)
            .map_err(read_error)?;
        if bytes.len() as u64 > FILE_LIMIT {
            return Err(read_error(io::Error::other("larger than 16 MiB")));
        }
        Ok(Some(bytes))
    }

    /// Renames the file aside (`accounts.json.set-aside-<unix time>`, with `-2`, `-3`… when
    /// that name is taken), so it is kept for a person to look at and never overwritten. `why`
    /// is logged. What the daemon could not read of it is lost to the daemon; the sign-ins stay
    /// in the password store.
    fn set_aside(folder: &OwnedFd, why: &str, how: Aside) {
        let base = format!("{FILE}.set-aside-{}", crate::unix_now());
        let mut last = None;
        for n in 1..=100_u32 {
            let aside = if n == 1 {
                base.clone()
            } else {
                format!("{base}-{n}")
            };
            let done = match how {
                Aside::Move => rustix::fs::renameat_with(
                    folder,
                    FILE,
                    folder,
                    aside.as_str(),
                    rustix::fs::RenameFlags::NOREPLACE,
                ),
                // A second name for the same file: the cleaned file replaces the first by a
                // rename, so this one keeps the original bytes.
                Aside::Copy => rustix::fs::linkat(
                    folder,
                    FILE,
                    folder,
                    aside.as_str(),
                    rustix::fs::AtFlags::empty(),
                ),
            };
            match done {
                Ok(()) => {
                    warn!(why, "the account file was set aside as {aside}");
                    return;
                }
                Err(rustix::io::Errno::EXIST) => {}
                Err(error) => {
                    last = Some(error);
                    break;
                }
            }
        }
        warn!(
            why,
            error = ?last,
            "the account file could not be set aside; it will be overwritten"
        );
    }
}

/// A fresh temporary file name: `.accounts.json.<32 hex digits>.tmp`.
fn temporary_name() -> io::Result<String> {
    Ok(format!(".{FILE}.{}.tmp", crate::ids::new_id()?))
}

/// Whether `name` is one of our temporary files.
fn is_temporary(name: &str) -> bool {
    name.strip_prefix(".accounts.json.")
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .is_some_and(is_id)
}

/// Removes the temporary files of writes cut short. Failures are only logged: they cost a few
/// bytes, never a file.
fn remove_temporaries(folder: &OwnedFd) {
    let Ok(duplicate) = rustix::io::fcntl_dupfd_cloexec(folder, 0) else {
        return;
    };
    let Ok(mut entries) = rustix::fs::Dir::new(duplicate) else {
        return;
    };
    let mut names = Vec::new();
    while let Some(Ok(entry)) = entries.next() {
        if let Ok(name) = entry.file_name().to_str()
            && is_temporary(name)
        {
            names.push(name.to_owned());
        }
    }
    for name in names {
        match rustix::fs::unlinkat(folder, name.as_str(), AtFlags::empty()) {
            Ok(()) => debug!("removed a temporary file of a write cut short"),
            Err(error) => warn!(%error, "cannot remove a temporary file of a write cut short"),
        }
    }
}

/// The file as it is written.
#[derive(Serialize)]
struct Rendered<'a> {
    version: u32,
    accounts: &'a [AccountRecord],
    pending_key_deletions: &'a [String],
}

/// The file's text for `stored`.
fn render(stored: &Stored) -> io::Result<String> {
    let mut text = serde_json::to_string_pretty(&Rendered {
        version: VERSION,
        accounts: &stored.accounts,
        pending_key_deletions: &stored.pending_key_deletions,
    })
    .map_err(io::Error::other)?;
    text.push('\n');
    Ok(text)
}

/// How [`AccountFile::set_aside`] keeps the original.
#[derive(Debug, Clone, Copy)]
enum Aside {
    /// Renamed away: nothing of it is read.
    Move,
    /// Kept under a second name as well, until the cleaned file replaces it.
    Copy,
}

/// Why the file cannot be read.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unreadable {
    /// It is not JSON of the file's shape (line and column of the first error).
    #[error("it is not an account file (line {line}, column {column})")]
    Shape {
        /// Where JSON's parser stopped.
        line: usize,
        /// Where JSON's parser stopped.
        column: usize,
    },
    /// It holds more accounts than the daemon keeps.
    #[error("it holds {0} accounts, more than the {MAX_ACCOUNTS} the daemon keeps")]
    TooManyAccounts(usize),
}

impl From<serde_json::Error> for Unreadable {
    fn from(error: serde_json::Error) -> Self {
        Self::Shape {
            line: error.line(),
            column: error.column(),
        }
    }
}

/// What cleaning a parsed file did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Cleaned {
    /// Something was removed or changed: the cleaned file is written back.
    pub(crate) changed: bool,
    /// Something other than a cut-short change was removed or changed: the original file is set
    /// aside before the cleaned one replaces it.
    pub(crate) set_aside: bool,
}

/// What the file's bytes are.
#[derive(Debug)]
pub(crate) enum Parsed {
    /// Not a file this daemon can read.
    Unreadable(Unreadable),
    /// A file of a newer version.
    Newer(u32),
    /// The accounts and the queue, cleaned by the module's rules, and what cleaning did.
    Read(Stored, Cleaned),
}

/// Only the version, read before anything else: a newer file may have any other shape.
#[derive(Deserialize)]
struct VersionOnly {
    version: u32,
}

/// Parses the file's bytes. Total: any bytes give one of the three answers.
pub(crate) fn parse(bytes: &[u8]) -> Parsed {
    let value: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(error) => return Parsed::Unreadable(error.into()),
    };
    match VersionOnly::deserialize(&value) {
        Ok(VersionOnly { version }) if version > VERSION => return Parsed::Newer(version),
        Ok(_) => {}
        Err(error) => return Parsed::Unreadable(error.into()),
    }
    match OnDisk::deserialize(value) {
        Err(error) => Parsed::Unreadable(error.into()),
        Ok(parsed) if parsed.accounts.len() > MAX_ACCOUNTS => {
            Parsed::Unreadable(Unreadable::TooManyAccounts(parsed.accounts.len()))
        }
        Ok(parsed) => {
            let (stored, cleaned) = clean(parsed);
            Parsed::Read(stored, cleaned)
        }
    }
}

/// The file's text for `stored`, for the fuzz entry point.
#[cfg(feature = "fuzzing")]
pub(crate) fn render_for_fuzzing(stored: &Stored) -> io::Result<String> {
    render(stored)
}

/// The queue of sign-ins to delete, as it is cleaned: in order, without duplicates, at most
/// [`MAX_QUEUED`] ids.
#[derive(Default)]
struct Queue {
    ids: Vec<String>,
    known: HashSet<String>,
}

impl Queue {
    /// Adds `id` unless it is queued already; when the queue is full, the oldest entry is given
    /// up. Returns whether something was given up.
    fn push(&mut self, id: &str) -> bool {
        if self.known.contains(id) {
            return false;
        }
        let mut gave_up = false;
        if self.ids.len() >= MAX_QUEUED {
            let oldest = self.ids.remove(0);
            self.known.remove(&oldest);
            warn!(account = %oldest, "the deletion queue is full; the oldest entry is given up and its sign-in stays in the password store");
            gave_up = true;
        }
        self.known.insert(id.to_owned());
        self.ids.push(id.to_owned());
        gave_up
    }
}

/// Applies the rules of the module documentation to a parsed file.
fn clean(parsed: OnDisk) -> (Stored, Cleaned) {
    /// Something other than a cut-short change was removed or changed.
    fn dropped(cleaned: &mut Cleaned) {
        cleaned.changed = true;
        cleaned.set_aside = true;
    }
    let mut cleaned = Cleaned::default();
    let mut queue = Queue::default();
    for value in parsed.pending_key_deletions {
        match value.as_str() {
            Some(id) if is_id(id) && queue.known.contains(id) => {
                warn!("dropped a second entry of the deletion queue for the same account");
                dropped(&mut cleaned);
            }
            Some(_) if queue.ids.len() >= MAX_QUEUED => {
                warn!(
                    "dropped an entry of the deletion queue past its limit; its sign-in stays in the password store"
                );
                dropped(&mut cleaned);
            }
            Some(id) if is_id(id) => {
                queue.push(id);
            }
            _ => {
                warn!("dropped an entry of the deletion queue that is not an account id");
                dropped(&mut cleaned);
            }
        }
    }
    let mut accounts: Vec<AccountRecord> = Vec::new();
    let mut seen = HashSet::new();
    for value in parsed.accounts {
        let record = match AccountRecord::deserialize(&value) {
            Ok(record) if is_id(&record.id) => record,
            Ok(_) | Err(_) => {
                warn!(
                    "dropped an account record that cannot be read; its sign-in is left in the password store"
                );
                dropped(&mut cleaned);
                continue;
            }
        };
        // Something the record's parts read past (a field inside the identity this build does
        // not know) would be lost at the next write: the original is kept.
        if serde_json::to_value(&record).ok().as_ref() != Some(&value) {
            warn!(account = %record.id, "an account record holds something this build does not keep; the original file is kept beside the new one");
            dropped(&mut cleaned);
        }
        if !seen.insert(record.id.clone()) {
            warn!(account = %record.id, "dropped a second record with the same account id");
            dropped(&mut cleaned);
            continue;
        }
        if record.provider != my_drive_ipc::types::PROVIDER_ONEDRIVE {
            warn!(account = %record.id, "dropped an account of an unknown provider; its sign-in is left in the password store");
            dropped(&mut cleaned);
            continue;
        }
        if let Some(pending) = record.pending {
            debug!(account = %record.id, ?pending, "finishing a change cut short: the account is removed and its sign-in queued for deletion");
            if queue.push(&record.id) {
                cleaned.set_aside = true;
            }
            cleaned.changed = true;
            continue;
        }
        accounts.push(record);
    }
    // Names that break the rules get the default name, one no other account has.
    for index in 0..accounts.len() {
        let name = &accounts[index].name;
        if check_name(name).as_deref() == Ok(name.as_str()) {
            continue;
        }
        warn!(account = %accounts[index].id, "an account's name broke the rules; it gets its default name again");
        let fixed = crate::names::default_name(&accounts[index].identity, |candidate| {
            accounts
                .iter()
                .enumerate()
                .any(|(other, record)| other != index && record.name == candidate)
        });
        accounts[index].name = fixed;
        dropped(&mut cleaned);
    }
    // An account that still exists never has its own sign-in queued for deletion: the ids are
    // never reused, so such an entry can only come from a file edited by hand.
    let live: HashSet<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    let before = queue.ids.len();
    queue.ids.retain(|id| !live.contains(id.as_str()));
    if queue.ids.len() != before {
        warn!("dropped deletions queued for accounts that still exist");
        dropped(&mut cleaned);
    }
    (
        Stored {
            accounts,
            pending_key_deletions: queue.ids,
        },
        cleaned,
    )
}

/// Queues `id` in `queue` with the file's rules (no duplicates, at most [`MAX_QUEUED`], the
/// oldest given up past it), for the daemon's own changes.
pub(crate) fn queue_deletion(queue: &mut Vec<String>, id: &str) {
    if queue.iter().any(|known| known == id) {
        return;
    }
    if queue.len() >= MAX_QUEUED {
        let oldest = queue.remove(0);
        warn!(account = %oldest, "the deletion queue is full; the oldest entry is given up and its sign-in stays in the password store");
    }
    queue.push(id.to_owned());
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use my_drive_onedrive::{AccountKind, DriveType, TenantId};
    use proptest::prelude::*;
    use std::os::unix::fs::PermissionsExt as _;

    pub(crate) fn identity(n: u8) -> AccountIdentity {
        AccountIdentity::new(IdentityParts {
            kind: AccountKind::WorkOrSchool,
            user_id: format!("aaaaaaaa-bbbb-cccc-dddd-0000000000{n:02x}"),
            tenant_id: Some(TenantId::parse("11111111-2222-3333-4444-555555555555").unwrap()),
            drive_id: format!("b!drive{n}"),
            drive_type: DriveType::Business,
            email: format!("user{n}@example.com"),
            display_name: None,
            organisation: Some("Example".to_owned()),
        })
        .unwrap()
    }

    pub(crate) fn record(n: u8) -> AccountRecord {
        AccountRecord {
            id: format!("{n:032x}"),
            provider: "onedrive".to_owned(),
            name: format!("Account {n}"),
            identity: identity(n),
            client_id: ClientId::builtin(),
            previous_client_id: None,
            signed_out: None,
            storage: None,
            pending: None,
        }
    }

    fn folder() -> (tempfile::TempDir, AccountFile) {
        let dir = tempfile::tempdir().unwrap();
        let file = AccountFile::new(dir.path().join("state/my-drive"));
        (dir, file)
    }

    #[test]
    fn a_missing_file_is_no_accounts_and_the_folder_is_private() {
        let (_dir, file) = folder();
        assert_eq!(file.load().unwrap(), (Stored::default(), false));
        let mode = std::fs::metadata(file.folder.clone())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o700);
    }

    #[test]
    fn what_is_saved_is_loaded_and_the_file_is_private() {
        let (_dir, file) = folder();
        let mut second = record(2);
        second.signed_out = Some(SignedOut::AccountMismatch);
        second.previous_client_id =
            Some(ClientId::parse("00000000-0000-0000-0000-000000000001").unwrap());
        second.storage = Some(StoredStorage {
            total: Some(10),
            used: Some(5),
            remaining: Some(5),
            deleted: None,
            state: Some("normal".to_owned()),
            checked_at: 1_700_000_000,
        });
        let stored = Stored {
            accounts: vec![record(1), second],
            pending_key_deletions: vec![format!("{:032x}", 9)],
        };
        file.save(&stored).unwrap();
        assert_eq!(file.load().unwrap(), (stored, false));
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600);
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("\"version\": 1"), "{text}");
    }

    #[test]
    fn changes_cut_short_are_finished_at_load() {
        let (_dir, file) = folder();
        let mut adding = record(1);
        adding.pending = Some(Pending::Adding);
        let mut leaving = record(2);
        leaving.pending = Some(Pending::SigningOut);
        file.save(&Stored {
            accounts: vec![adding, leaving, record(3)],
            pending_key_deletions: vec![],
        })
        .unwrap();
        let (stored, changed) = file.load().unwrap();
        assert!(changed);
        assert_eq!(stored.accounts, [record(3)]);
        assert_eq!(
            stored.pending_key_deletions,
            [format!("{:032x}", 1), format!("{:032x}", 2)]
        );
    }

    #[test]
    fn a_newer_file_is_left_alone_and_an_unreadable_one_set_aside() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        std::fs::write(file.path(), "{\"version\": 2, \"accounts\": []}").unwrap();
        assert!(matches!(
            file.load(),
            Err(FileError::Newer { found: 2, .. })
        ));
        assert!(file.path().exists());

        std::fs::write(file.path(), "{ not json").unwrap();
        assert_eq!(file.load().unwrap(), (Stored::default(), false));
        assert!(!file.path().exists());
        let aside: Vec<_> = std::fs::read_dir(&file.folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(aside.len(), 1);
        assert!(
            aside[0].starts_with("accounts.json.set-aside-"),
            "{aside:?}"
        );
    }

    #[test]
    fn records_that_break_a_rule_are_dropped() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let mut renamed = serde_json::to_value(record(4)).unwrap();
        renamed["name"] = "a\u{202e}b".into();
        let mut other_provider = serde_json::to_value(record(5)).unwrap();
        other_provider["provider"] = "elsewhere".into();
        let text = serde_json::json!({
            "version": 1,
            "accounts": [
                serde_json::to_value(record(1)).unwrap(),
                serde_json::to_value(record(1)).unwrap(),
                {"id": "../../etc", "provider": "onedrive"},
                {"id": format!("{:032x}", 3), "provider": "onedrive"},
                renamed,
                other_provider,
            ],
            "pending_key_deletions": ["not an id", format!("{:032x}", 1), format!("{:032x}", 7)],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, changed) = file.load().unwrap();
        assert!(changed);
        let ids: Vec<&str> = stored.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, [format!("{:032x}", 1), format!("{:032x}", 4)]);
        assert_eq!(stored.accounts[1].name, "Example");
        // A record that cannot be read (3) or of an unknown provider (5) may be a newer
        // my-drive's: its sign-in is never queued for deletion.
        assert_eq!(stored.pending_key_deletions, [format!("{:032x}", 7)]);
        // The original is kept for a person to look at.
        let aside = set_aside(&file);
        assert_eq!(aside.len(), 1, "{aside:?}");
        assert_eq!(
            std::fs::read_to_string(file.folder.join(&aside[0])).unwrap(),
            text.to_string()
        );
    }

    /// Account `n`'s record as JSON, for files with many accounts.
    fn numbered(n: usize) -> serde_json::Value {
        let mut value = serde_json::to_value(record(1)).unwrap();
        value["id"] = format!("{n:032x}").into();
        value["name"] = format!("Account {n}").into();
        value
    }

    fn set_aside(file: &AccountFile) -> Vec<String> {
        std::fs::read_dir(&file.folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.starts_with("accounts.json.set-aside-"))
            .collect()
    }

    #[test]
    fn unknown_fields_are_refused_not_carried_along() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let mut extra = serde_json::to_value(record(1)).unwrap();
        extra["shared_with"] = "someone".into();
        let mut storage_extra = serde_json::to_value(record(2)).unwrap();
        storage_extra["storage"] = serde_json::json!({
            "used": 1, "total": 2, "state": "normal", "checked_at": 3, "trash": 4
        });
        let text = serde_json::json!({
            "version": 1,
            "accounts": [extra, storage_extra, serde_json::to_value(record(3)).unwrap()],
            "pending_key_deletions": [],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, changed) = file.load().unwrap();
        assert!(changed);
        let ids: Vec<&str> = stored.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, [format!("{:032x}", 3)]);
        assert_eq!(stored.pending_key_deletions, Vec::<String>::new());
        assert_eq!(set_aside(&file).len(), 1);

        // An unknown field inside a part of the record: the record is kept, the original too.
        let mut nested = serde_json::to_value(record(4)).unwrap();
        nested["identity"]["from_the_future"] = true.into();
        let text = serde_json::json!({
            "version": 1,
            "accounts": [nested],
            "pending_key_deletions": [],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, changed) = file.load().unwrap();
        assert!(changed);
        assert_eq!(stored.accounts.len(), 1);
        assert_eq!(set_aside(&file).len(), 2);

        // An unknown field at the top: the whole file is set aside.
        std::fs::write(
            file.path(),
            r#"{"version": 1, "accounts": [], "pending_key_deletions": [], "groups": []}"#,
        )
        .unwrap();
        assert_eq!(file.load().unwrap(), (Stored::default(), false));
        assert_eq!(set_aside(&file).len(), 3);
    }

    #[test]
    fn finishing_changes_cut_short_keeps_no_copy() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let mut adding = serde_json::to_value(record(1)).unwrap();
        adding["pending"] = "adding".into();
        let mut leaving = serde_json::to_value(record(2)).unwrap();
        leaving["pending"] = "signing_out".into();
        let text = serde_json::json!({
            "version": 1,
            "accounts": [adding, leaving, serde_json::to_value(record(3)).unwrap()],
            "pending_key_deletions": [format!("{:032x}", 1)],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, changed) = file.load().unwrap();
        assert!(changed);
        assert_eq!(stored.accounts.len(), 1);
        assert_eq!(
            stored.pending_key_deletions,
            [format!("{:032x}", 1), format!("{:032x}", 2)]
        );
        assert_eq!(set_aside(&file), Vec::<String>::new());
    }

    #[test]
    fn names_fixed_on_reading_stay_unique() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let mut broken = serde_json::to_value(record(1)).unwrap();
        broken["name"] = "".into();
        // Another account already has the name the broken one would get.
        let mut taken = serde_json::to_value(record(2)).unwrap();
        taken["name"] = "Example".into();
        let text = serde_json::json!({
            "version": 1,
            "accounts": [broken, taken],
            "pending_key_deletions": [],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, _) = file.load().unwrap();
        assert_eq!(stored.accounts.len(), 2);
        assert_ne!(stored.accounts[0].name, stored.accounts[1].name);
        assert_eq!(stored.accounts[1].name, "Example");
    }

    #[test]
    fn the_queue_is_bounded_and_without_duplicates() {
        let mut queue = Vec::new();
        for n in 0..MAX_QUEUED + 5 {
            queue_deletion(&mut queue, &format!("{n:032x}"));
            queue_deletion(&mut queue, &format!("{n:032x}"));
        }
        assert_eq!(queue.len(), MAX_QUEUED);
        // The oldest were given up.
        assert_eq!(queue[0], format!("{:032x}", 5));
        assert_eq!(queue.last().unwrap(), &format!("{:032x}", MAX_QUEUED + 4));
    }

    #[test]
    fn too_many_accounts_set_the_file_aside() {
        let accounts: Vec<_> = (0..=MAX_ACCOUNTS).map(numbered).collect();
        let text = serde_json::json!({
            "version": 1,
            "accounts": accounts,
            "pending_key_deletions": [],
        });
        assert!(matches!(
            parse(text.to_string().as_bytes()),
            Parsed::Unreadable(Unreadable::TooManyAccounts(n)) if n == MAX_ACCOUNTS + 1
        ));
    }

    /// The largest file the daemon accepts reads in bounded time: every rule is linear.
    #[test]
    fn the_largest_allowed_file_reads_quickly() {
        let accounts: Vec<_> = (0..MAX_ACCOUNTS).map(numbered).collect();
        let queue: Vec<String> = (0..MAX_QUEUED)
            .map(|n| format!("{:032x}", n + 1_000_000))
            .collect();
        let text = serde_json::json!({
            "version": 1,
            "accounts": accounts,
            "pending_key_deletions": queue,
        })
        .to_string();
        let started = std::time::Instant::now();
        let Parsed::Read(stored, _) = parse(text.as_bytes()) else {
            panic!("the largest allowed file was not read");
        };
        let took = started.elapsed();
        assert_eq!(stored.accounts.len(), MAX_ACCOUNTS);
        assert_eq!(stored.pending_key_deletions.len(), MAX_QUEUED);
        assert!(
            took < std::time::Duration::from_secs(5),
            "reading took {took:?}"
        );
    }

    #[test]
    fn a_fifo_in_place_of_the_file_does_not_hang_the_start() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        std::fs::remove_file(file.path()).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            file.path(),
            rustix::fs::FileType::Fifo,
            rustix::fs::Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let path = file.folder.clone();
        std::thread::spawn(move || {
            let _ = sender.send(AccountFile::new(path).load().map(drop).is_err());
        });
        let refused = receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("reading a FIFO hung");
        assert!(refused);
    }

    #[test]
    fn temporary_files_of_writes_cut_short_are_removed_and_others_kept() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let leftover = file.folder.join(format!(".accounts.json.{:032x}.tmp", 5));
        let other = file.folder.join("window.toml");
        std::fs::write(&leftover, "{ half").unwrap();
        std::fs::write(&other, "width = 1").unwrap();
        file.load().unwrap();
        assert!(!leftover.exists());
        assert!(other.exists());
    }

    #[test]
    fn a_link_or_another_folder_in_place_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere");
        std::fs::create_dir(&target).unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("my-drive")).unwrap();
        let file = AccountFile::new(dir.path().join("my-drive"));
        assert!(matches!(file.load(), Err(FileError::NotOurs { .. })));
        assert!(matches!(
            file.save(&Stored::default()),
            Err(FileError::NotOurs { .. })
        ));
        // A link where the file should be is not followed either.
        let real = AccountFile::new(dir.path().join("real"));
        real.save(&Stored::default()).unwrap();
        std::fs::remove_file(real.path()).unwrap();
        std::os::unix::fs::symlink(target.join("x"), real.path()).unwrap();
        assert!(matches!(real.load(), Err(FileError::Io { .. })));
    }

    /// Set in this test binary's environment when it runs itself as the writer that is killed.
    const WRITER: &str = "MY_DRIVE_CORE_TEST_WRITER";

    /// A process that writes the file over and over is killed at random moments: every load
    /// afterwards finds one whole version, never a mixture, and no temporary file survives it.
    #[test]
    fn a_write_killed_at_any_moment_leaves_a_whole_file() {
        if let Some(folder) = std::env::var_os(WRITER) {
            let file = AccountFile::new(PathBuf::from(folder));
            let mut round = 0_u32;
            loop {
                round = round.wrapping_add(1);
                let accounts = (0..=(round % 40))
                    .map(|n| record(u8::try_from(n).unwrap()))
                    .collect();
                file.save(&Stored {
                    accounts,
                    // Queued ids start with "f", which no record id of `record` does.
                    pending_key_deletions: vec![format!("f{round:031x}")],
                })
                .unwrap();
            }
        }
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        for attempt in 0..20_u64 {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "file::tests::a_write_killed_at_any_moment_leaves_a_whole_file",
                    "--test-threads=1",
                ])
                .env(WRITER, &file.folder)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20 + attempt * 7));
            child.kill().unwrap();
            child.wait().unwrap();
            let (stored, changed) = file.load().unwrap();
            assert!(!changed);
            // Each version is consistent: n accounts 0..n and one queued id.
            for (n, account) in stored.accounts.iter().enumerate() {
                assert_eq!(account, &record(u8::try_from(n).unwrap()));
            }
            assert!(stored.pending_key_deletions.len() <= 1);
            let names: Vec<String> = std::fs::read_dir(&file.folder)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(names, [FILE], "attempt {attempt}");
        }
    }

    fn any_record() -> impl Strategy<Value = AccountRecord> {
        (
            any::<u8>(),
            any::<Option<bool>>(),
            proptest::option::of((
                any::<Option<u64>>(),
                any::<Option<u64>>(),
                proptest::option::of("[a-z]{0,10}"),
                any::<i64>(),
            )),
            "[A-Za-z0-9 ]{1,20}",
        )
            .prop_map(|(n, signed_out, storage, name)| {
                let mut record = record(n);
                record.name = name.trim().to_owned();
                if record.name.is_empty() {
                    record.name = "x".to_owned();
                }
                record.signed_out = signed_out.map(|mismatch| {
                    if mismatch {
                        SignedOut::AccountMismatch
                    } else {
                        SignedOut::Ended
                    }
                });
                record.storage = storage.map(|(total, used, state, checked_at)| StoredStorage {
                    total,
                    used,
                    remaining: None,
                    deleted: None,
                    state,
                    checked_at,
                });
                record
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn any_saved_state_loads_back_the_same(
            records in proptest::collection::vec(any_record(), 0..6),
            queued in proptest::collection::vec(any::<u128>(), 0..4),
        ) {
            let mut seen = HashSet::new();
            let accounts: Vec<AccountRecord> = records
                .into_iter()
                .filter(|record| seen.insert(record.id.clone()))
                .collect();
            let mut pending_key_deletions: Vec<String> = Vec::new();
            for id in queued.into_iter().map(|n| format!("{n:032x}")) {
                if !seen.contains(&id) && !pending_key_deletions.contains(&id) {
                    pending_key_deletions.push(id);
                }
            }
            let stored = Stored { accounts, pending_key_deletions };
            let (_dir, file) = folder();
            file.save(&stored).unwrap();
            prop_assert_eq!(file.load().unwrap(), (stored, false));
        }

        #[test]
        fn any_text_in_the_file_loads_or_is_refused_without_panicking(text in ".{0,200}") {
            let (_dir, file) = folder();
            file.save(&Stored::default()).unwrap();
            std::fs::write(file.path(), &text).unwrap();
            let _ = file.load();
        }
    }
}
