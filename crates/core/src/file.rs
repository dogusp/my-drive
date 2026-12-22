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
//! overwritten. A file of format 1 is converted to [`VERSION`] as it is read and written back so
//! (see "Formats"). Every new field or value this file may hold raises [`VERSION`], so a file
//! with a field or value this build does not know was not written by my-drive: unknown fields are
//! refused, not carried along. A file that cannot be read (not JSON, an unknown field at the
//! top, more than [`MAX_ACCOUNTS`] accounts) is set aside and the daemon starts without accounts.
//! A record that breaks a rule (unreadable, an unknown field, an id that is not an id, a
//! duplicate id, an unknown provider) is dropped and logged, and the original file is set aside
//! before the cleaned one is written, so nothing a person may want back is lost; the sign-in of
//! a dropped record is left in the password store, never queued for deletion (the record may be
//! the account of a newer my-drive). Only the cut-short changes above and the conversion are
//! finished without setting the file aside.
//!
//! # Files set aside
//!
//! `accounts.json.set-aside-<unix time>`, with `-2`, `-3`… when that name is taken. A file whose
//! very bytes are set aside already is not kept twice (the daemon may stop between setting it
//! aside and writing the cleaned file, again and again), and only the newest [`KEPT_ASIDE`] are
//! kept. When the original cannot be kept, the daemon does not start: it never overwrites a file
//! it could not read without keeping it ([`FileError::NotKept`]).
//!
//! They hold the accounts' e-mail addresses and names, so none is kept for good: each is removed
//! [`KEPT_ASIDE_FOR`] after it was set aside, at a start or by a look once a day while the daemon
//! runs (decided 2026-12-22: a month is enough to notice missing accounts and look for them). The
//! time is the one in its name; one from the future (the clock was ahead) counts from when it is
//! first seen so. A clock that jumps ahead removes one early: it is a copy for a person to look
//! at, and no sign-in is lost with it.
//!
//! # The queue of sign-ins to delete
//!
//! Each entry holds the account's id and the prompts through which the password store may still
//! save the sign-in later ([`LeftPrompts`]), which decide when it ends ([`crate::deletions`]). It
//! holds no time: no entry ends because of its age. No entry is ever given up to make room:
//! at [`MAX_QUEUED`] a new "Remove anyway" and a new account are refused instead, which takes a
//! password store out of reach for thousands of sign-outs. What must be queued without asking
//! (an addition cut short, a sign-out that found nothing) still is; there is room for that.
//!
//! # The queue of state databases to delete
//!
//! The database of an account that is removed is deleted after the account is gone from this
//! file, or is marked there as signing out, never before: the write that removes the record puts
//! its id in the queue, so a crash
//! in between leaves neither an account without its database nor a database nobody remembers.
//! A record a crash left marked puts its id in both queues. A record that is dropped because it
//! cannot be read does not: its database, like its sign-in, may be a newer my-drive's.
//!
//! # Formats
//!
//! - 1 (2026-12-15): `signed_out` is the reason alone, `previous_client_id` one id, the queue a
//!   list of ids.
//! - 2 (2026-12-22): `signed_out` is `{reason, details}`, `details` the text behind **Show
//!   details** (DESIGN §5.2); `other_client_ids` a list; an account's `prompts`; the queue's
//!   entries `{account, prompts}`. Reading format 1: a reason has no details, one previous id
//!   becomes the list, and there are no prompts.
//! - 3 (2026-12-22): an account's `database_id`, the state database it last used
//!   (`crates/state`), so one that is lost or exchanged is noticed; `tree_notice`, what
//!   happened to it, until the user dismisses it; `replaced_drives`, the drives it had before,
//!   whose trees are still to be removed from that database; and `pending_database_deletions`, the ids of
//!   removed accounts whose state databases are still to delete. Reading formats 1 and 2: no
//!   account has a database, and none is to delete.

use std::{
    collections::HashSet,
    io::{self, Read as _, Write as _},
    os::fd::OwnedFd,
    path::PathBuf,
};

use my_drive_ipc::types::{StatusReason, TreeNotice, check_name, is_id};
use my_drive_onedrive::{AccountIdentity, ClientId, IdentityParts, Quota};
use my_drive_secrets::PromptOwner;
use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::{
    details::{self, Known},
    names::Names,
};

/// The file's name in the state folder.
pub(crate) const FILE: &str = "accounts.json";

/// The format this version writes and the newest it reads.
pub(crate) const VERSION: u32 = 3;

/// The largest file read, in bytes: far beyond any real number of accounts, so a file grown by
/// mistake cannot exhaust memory.
const FILE_LIMIT: u64 = 16 * 1024 * 1024;

/// The most accounts the daemon keeps: far beyond any real use. A sign-in of one more is
/// refused, and a file with more is set aside.
pub(crate) const MAX_ACCOUNTS: usize = 1000;

/// How many sign-ins may wait to be deleted before a new "Remove anyway" or a new account is
/// refused.
pub(crate) const MAX_QUEUED: usize = 10_000;

/// The most entries of the queue read: what [`MAX_QUEUED`] lets in, and the entries that are
/// queued without asking (one for each account at most, and for the sign-ins running at once).
const QUEUE_LIMIT: usize = MAX_QUEUED + MAX_ACCOUNTS + 100;

/// How many files set aside are kept, the newest.
const KEPT_ASIDE: usize = 5;

/// How long a file set aside is kept, in seconds: 30 days.
pub(crate) const KEPT_ASIDE_FOR: i64 = 30 * DAY;

/// A day, in seconds: also how far ahead of the clock the time of a file set aside may be before
/// it counts as wrong.
const DAY: i64 = 24 * 60 * 60;

/// The most client ids an account keeps beside its current one: each is a change of client id
/// cut short while the password store was saving it, which no one has sixteen of.
pub(crate) const MAX_OTHER_CLIENT_IDS: usize = 16;

/// The permissions of the state folder and the file: the user's alone.
const FOLDER_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

/// What the account file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Stored {
    /// The accounts, in the order they were added.
    pub(crate) accounts: Vec<AccountRecord>,
    /// The sign-ins still to be deleted from the password store, the oldest first.
    pub(crate) pending_key_deletions: Vec<QueuedDeletion>,
    /// The removed accounts whose state databases are still to delete, the oldest first.
    pub(crate) pending_database_deletions: Vec<String>,
}

/// A sign-in to delete from the password store.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct QueuedDeletion {
    /// The id of the account it was for, the key of its item.
    pub(crate) account: String,
    /// The prompts through which the password store may still save the sign-in, after it was
    /// deleted: the entry stays as long as there may be one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) prompts: Vec<LeftPrompts>,
}

/// The prompts of one password store service that asked the user to let a sign-in be saved and
/// may not be answered yet. The daemon stops waiting for one (a sign-in cancelled, a sign-out, the
/// daemon stopping) but never closes it (ARCHITECTURE §8), so the user may still accept it, and the
/// service then saves the sign-in. Nothing tells whether it was answered once the daemon stopped
/// listening; it is over for certain when the service left the bus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LeftPrompts {
    /// The bus the service is on ([`PromptOwner::bus`]).
    pub(crate) bus: String,
    /// Its unique name there ([`PromptOwner::service`]).
    pub(crate) service: String,
    /// How many there may be, at least 1.
    pub(crate) open: u32,
}

impl LeftPrompts {
    /// The service; `None` when a file edited by hand holds something else.
    pub(crate) fn owner(&self) -> Option<PromptOwner> {
        PromptOwner::new(&self.bus, &self.service)
    }

    fn is_of(&self, owner: &PromptOwner) -> bool {
        self.bus == owner.bus() && self.service == owner.service()
    }

    /// Counts a prompt `owner` is about to show in `list`.
    pub(crate) fn opened(list: &mut Vec<Self>, owner: &PromptOwner) {
        match list.iter_mut().find(|left| left.is_of(owner)) {
            Some(left) => left.open = left.open.saturating_add(1),
            None => list.push(Self {
                bus: owner.bus().to_owned(),
                service: owner.service().to_owned(),
                open: 1,
            }),
        }
    }

    /// Takes a prompt of `owner` that was answered out of `list`.
    pub(crate) fn answered(list: &mut Vec<Self>, owner: &PromptOwner) {
        for left in list.iter_mut().filter(|left| left.is_of(owner)) {
            left.open = left.open.saturating_sub(1);
        }
        list.retain(|left| left.open > 0);
    }

    /// Drops from `list` what the daemon never writes; returns whether there was any.
    fn tidy(list: &mut Vec<Self>) -> bool {
        let count = list.len();
        let mut seen = HashSet::new();
        list.retain(|left| {
            left.open > 0
                && left.owner().is_some()
                && seen.insert((left.bus.clone(), left.service.clone()))
        });
        list.len() != count
    }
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
    /// The other client ids its stored sign-in may be for, after changes of client id that may
    /// have been cut short: it is for one of them or for `client_id` (see [`crate::account`]).
    /// At most [`MAX_OTHER_CLIENT_IDS`], none of them `client_id`, none twice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) other_client_ids: Vec<ClientId>,
    /// The prompts through which the password store may still save a sign-in for it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) prompts: Vec<LeftPrompts>,
    /// Signed out, and why; its stored sign-in is not used again until a new sign-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) signed_out: Option<SignedOutRecord>,
    /// The last storage figures and when they were read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) storage: Option<StoredStorage>,
    /// The id of the state database it last used ([`my_drive_state::DatabaseId`]): given to
    /// every opening of it, which then notices one that was lost or exchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) database_id: Option<String>,
    /// What happened to its state database, until the user dismisses it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) tree_notice: Option<TreeNoticeRecord>,
    /// The drives it had before another one was put in their place, while the state database may
    /// still know them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) replaced_drives: Vec<String>,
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
            && self.other_client_ids == other.other_client_ids
            && self.prompts == other.prompts
            && self.signed_out == other.signed_out
            && self.storage == other.storage
            && self.database_id == other.database_id
            && self.tree_notice == other.tree_notice
            && self.replaced_drives == other.replaced_drives
            && self.pending == other.pending
    }
}

impl Eq for AccountRecord {}

/// Something that happened to an account's state database, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TreeNoticeRecord {
    pub(crate) what: DatabaseEvent,
    /// Seconds since 1970.
    pub(crate) at: i64,
}

/// What can happen to a state database.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DatabaseEvent {
    /// It could not be read, was set aside, and a new one was made.
    Replaced,
    /// It was gone, and a new one was made.
    Lost,
    /// Another one of the account was in its place.
    Exchanged,
}

impl DatabaseEvent {
    /// The notice the interface gives.
    pub(crate) fn notice(self) -> TreeNotice {
        match self {
            Self::Replaced => TreeNotice::Replaced,
            Self::Lost => TreeNotice::Lost,
            Self::Exchanged => TreeNotice::Exchanged,
        }
    }
}

/// Why an account is signed out, and what Microsoft said.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SignedOutRecord {
    pub(crate) reason: SignedOut,
    /// The text behind **Show details** (DESIGN §5.2), as [`details::tidy`] leaves it. `None` for a reason recorded by format 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) details: Option<String>,
}

impl SignedOutRecord {
    /// `reason` with `details`, made fit to be kept.
    pub(crate) fn new(reason: SignedOut, details: &str) -> Self {
        Self {
            reason,
            details: Some(details::tidy(details, &Known::default())),
        }
    }
}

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

impl Pending {
    /// Which of `prompts` still matter once the account is given up. An account being added has
    /// one sign-in, which was saved or may be through the one prompt that asked for it: the first
    /// one found is that one, and nothing can come after it.
    pub(crate) fn left_prompts(self, prompts: Vec<LeftPrompts>) -> Vec<LeftPrompts> {
        match self {
            Self::Adding => Vec::new(),
            Self::SigningOut => prompts,
        }
    }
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
    #[serde(default)]
    pending_database_deletions: Vec<serde_json::Value>,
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
    /// The file holds something this my-drive cannot read, and the original could not be kept
    /// beside it (a full disk, a folder that cannot be written): it is left as it is.
    #[error(
        "{path} holds something my-drive cannot read, and it could not be kept beside a new \
         one; it is left as it is"
    )]
    NotKept {
        /// The file.
        path: PathBuf,
        /// The system's error.
        #[source]
        source: io::Error,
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
    /// short, and the files set aside too long ago. Blocking: run it in `spawn_blocking`. Returns
    /// what was cleaned up: when anything changed, the caller writes the file again.
    ///
    /// # Errors
    ///
    /// [`FileError::Newer`] for a newer format, [`FileError::NotKept`] when something in the
    /// file cannot be read and the original cannot be kept, [`FileError::NotOurs`] and
    /// [`FileError::Io`] when the folder or file cannot be used.
    pub(crate) fn load(&self) -> Result<(Stored, Cleaned), FileError> {
        let folder = self.open_folder()?;
        remove_temporaries(&folder);
        remove_old_copies(&folder, crate::unix_now());
        let Some(bytes) = self.read(&folder)? else {
            return Ok((Stored::default(), Cleaned::default()));
        };
        match parse(&bytes) {
            Parsed::Unreadable(why) => {
                self.set_aside(&folder, &bytes, &why.to_string())?;
                // Kept under its new name: nothing of it is read again.
                rustix::fs::unlinkat(&folder, FILE, AtFlags::empty())
                    .and_then(|()| rustix::fs::fsync(&folder))
                    .map_err(|error| FileError::Io {
                        what: "write",
                        path: self.path(),
                        source: error.into(),
                    })?;
                Ok((Stored::default(), Cleaned::default()))
            }
            Parsed::Newer(found) => Err(FileError::Newer {
                path: self.path(),
                found,
            }),
            Parsed::Read(stored, cleaned) => {
                if cleaned.set_aside {
                    // The file stays in place until the cleaned one replaces it, so a crash in
                    // between loses nothing.
                    self.set_aside(&folder, &bytes, "records that break a rule were dropped")?;
                }
                Ok((stored, cleaned))
            }
        }
    }

    /// Removes the files set aside too long ago. Blocking: run it in `spawn_blocking`. Failures are
    /// logged: the next look tries again.
    pub(crate) fn remove_old_copies(&self) {
        match self.open_folder() {
            Ok(folder) => remove_old_copies(&folder, crate::unix_now()),
            Err(error) => {
                warn!(error = %my_drive_log::chain(&error), "cannot look for old account files set aside");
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
            Ok::<_, io::Error>(())
        })();
        if let Err(error) = written {
            let _ = rustix::fs::unlinkat(&folder, temporary.as_str(), AtFlags::empty());
            return Err(write_error(error));
        }
        // The new file is in place: calling this a failure would have the caller undo in memory what
        // the file says. Only a power cut now could still bring the old one back.
        if let Err(error) = rustix::fs::fsync(&folder) {
            warn!(%error, "the account file was written, but its folder could not be synced");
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

    /// Keeps the file, whose content is `bytes`, under a second name beside it (see the module
    /// documentation), and drops the oldest of those kept before. `why` is logged. What the
    /// daemon could not read of it is lost to the daemon; the sign-ins stay in the password
    /// store.
    fn set_aside(&self, folder: &OwnedFd, bytes: &[u8], why: &str) -> Result<(), FileError> {
        let not_kept = |source: io::Error| FileError::NotKept {
            path: self.path(),
            source,
        };
        let kept = files_aside(folder).map_err(not_kept)?;
        if let Some(same) = kept
            .iter()
            .rev()
            .find(|aside| holds(folder, &aside.name(), bytes))
        {
            warn!(
                why,
                "the account file is set aside already, as {}",
                same.name()
            );
            return Ok(());
        }
        let at = crate::unix_now();
        // After those of this very second, so it is the newest of them.
        let n = kept
            .iter()
            .filter(|aside| aside.at == at)
            .map(|aside| aside.n)
            .max()
            .map_or(1, |n| n.saturating_add(1));
        let mut aside = Aside { at, n };
        while let Err(error) = keep(folder, &aside.name(), bytes) {
            // The name appeared since the folder was read: the next one.
            match aside.n.checked_add(1) {
                Some(n) if error.kind() == io::ErrorKind::AlreadyExists => aside.n = n,
                _ => return Err(not_kept(error)),
            }
        }
        warn!(why, "the account file was set aside as {}", aside.name());
        // The one just made always stays, whatever the clock says of the others.
        let surplus = (kept.len() + 1).saturating_sub(KEPT_ASIDE);
        for old in kept.iter().take(surplus) {
            match rustix::fs::unlinkat(folder, old.name().as_str(), AtFlags::empty()) {
                Ok(()) => debug!("removed the old account file {}", old.name()),
                Err(error) => warn!(%error, "cannot remove an old account file set aside"),
            }
        }
        Ok(())
    }
}

/// A file set aside, ordered by age.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Aside {
    /// When, in seconds since 1970.
    at: i64,
    /// 1 for the first of that second, then 2, 3…
    n: u32,
}

impl Aside {
    const PREFIX: &str = "accounts.json.set-aside-";

    fn name(self) -> String {
        match self.n {
            1 => format!("{}{}", Self::PREFIX, self.at),
            n => format!("{}{}-{n}", Self::PREFIX, self.at),
        }
    }

    /// The file `name` names; `None` when it is not exactly a name of ours, which is then
    /// never touched.
    fn parse(name: &str) -> Option<Self> {
        let rest = name.strip_prefix(Self::PREFIX)?;
        let (at, n) = rest.split_once('-').unwrap_or((rest, "1"));
        let aside = Self {
            at: at.parse().ok()?,
            n: n.parse().ok()?,
        };
        (aside.name() == name).then_some(aside)
    }
}

/// The files set aside in `folder`, the oldest first.
fn files_aside(folder: &OwnedFd) -> io::Result<Vec<Aside>> {
    let mut found: Vec<Aside> = file_names(folder)?
        .iter()
        .filter_map(|name| Aside::parse(name))
        .collect();
    found.sort_unstable();
    Ok(found)
}

/// Removes the files set aside more than [`KEPT_ASIDE_FOR`] before `now`, and dates those from
/// the future `now`, so their time comes too. Failures are logged; none is a reason not to start.
fn remove_old_copies(folder: &OwnedFd, now: i64) {
    let kept = match files_aside(folder) {
        Ok(kept) => kept,
        Err(error) => {
            warn!(%error, "cannot look for old account files set aside");
            return;
        }
    };
    for aside in kept {
        let name = aside.name();
        if now.saturating_sub(aside.at) > KEPT_ASIDE_FOR {
            match rustix::fs::unlinkat(folder, name.as_str(), AtFlags::empty()) {
                Ok(()) => debug!("removed the old account file {name}"),
                Err(error) => warn!(%error, "cannot remove an old account file set aside"),
            }
        } else if aside.at.saturating_sub(now) > DAY
            && let Err(error) = redate(folder, &name, now)
        {
            warn!(%error, "cannot give an account file set aside a date that is not in the future");
        }
    }
}

/// Renames the file set aside `name` to one of `now`, replacing none.
fn redate(folder: &OwnedFd, name: &str, now: i64) -> io::Result<()> {
    for n in 1..=u32::MAX {
        let new = Aside { at: now, n }.name();
        match rustix::fs::renameat_with(
            folder,
            name,
            folder,
            new.as_str(),
            rustix::fs::RenameFlags::NOREPLACE,
        ) {
            Err(rustix::io::Errno::EXIST) => {}
            other => return other.map_err(io::Error::from),
        }
    }
    Ok(())
}

/// Whether the file `name` in `folder` is a regular file holding exactly `bytes`.
fn holds(folder: &OwnedFd, name: &str, bytes: &[u8]) -> bool {
    let Ok(file) = rustix::fs::openat(
        folder,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    ) else {
        return false;
    };
    let same_size = rustix::fs::fstat(&file).is_ok_and(|stat| {
        FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile
            && u64::try_from(stat.st_size).ok() == u64::try_from(bytes.len()).ok()
    });
    let mut found = Vec::new();
    same_size
        && std::fs::File::from(file)
            .take(FILE_LIMIT + 1)
            .read_to_end(&mut found)
            .is_ok()
        && found == bytes
}

/// Keeps the account file, which holds `bytes`, as `name` as well; never replaces a file. A
/// copy, so an editor that changes the account file in place does not change what was kept; when
/// none can be written (a full disk), a second name for the same file, which takes no space.
fn keep(folder: &OwnedFd, name: &str, bytes: &[u8]) -> io::Result<()> {
    if let Err(error) = copy(folder, name, bytes) {
        if error.kind() == io::ErrorKind::AlreadyExists {
            return Err(error);
        }
        debug!(%error, "cannot copy the account file; giving it a second name instead");
        rustix::fs::linkat(folder, FILE, folder, name, AtFlags::empty())?;
    }
    rustix::fs::fsync(folder)?;
    Ok(())
}

/// Writes `bytes` to the new file `name`; leaves none behind when it fails.
fn copy(folder: &OwnedFd, name: &str, bytes: &[u8]) -> io::Result<()> {
    let file = rustix::fs::openat(
        folder,
        name,
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(FILE_MODE),
    )?;
    let mut file = std::fs::File::from(file);
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    if written.is_err() {
        let _ = rustix::fs::unlinkat(folder, name, AtFlags::empty());
    }
    written
}

/// The names in `folder` that are text.
fn file_names(folder: &OwnedFd) -> io::Result<Vec<String>> {
    // A descriptor of its own, so each reading starts at the folder's beginning.
    let again = rustix::fs::openat(
        folder,
        ".",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let mut names = Vec::new();
    for entry in rustix::fs::Dir::new(again)? {
        if let Ok(name) = entry?.file_name().to_str() {
            names.push(name.to_owned());
        }
    }
    Ok(names)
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
    let names = match file_names(folder) {
        Ok(names) => names,
        Err(error) => {
            warn!(%error, "cannot look for the temporary files of writes cut short");
            return;
        }
    };
    for name in names.iter().filter(|name| is_temporary(name)) {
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
    pending_key_deletions: &'a [QueuedDeletion],
    pending_database_deletions: &'a [String],
}

/// The file's text for `stored`.
fn render(stored: &Stored) -> io::Result<String> {
    let mut text = serde_json::to_string_pretty(&Rendered {
        version: VERSION,
        accounts: &stored.accounts,
        pending_key_deletions: &stored.pending_key_deletions,
        pending_database_deletions: &stored.pending_database_deletions,
    })
    .map_err(io::Error::other)?;
    text.push('\n');
    Ok(text)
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
    let version = match VersionOnly::deserialize(&value) {
        Ok(VersionOnly { version }) if version > VERSION => return Parsed::Newer(version),
        Ok(VersionOnly { version }) => version,
        Err(error) => return Parsed::Unreadable(error.into()),
    };
    match OnDisk::deserialize(value) {
        Err(error) => Parsed::Unreadable(error.into()),
        Ok(parsed) if parsed.accounts.len() > MAX_ACCOUNTS => {
            Parsed::Unreadable(Unreadable::TooManyAccounts(parsed.accounts.len()))
        }
        Ok(mut parsed) => {
            let converted = version < VERSION;
            if converted {
                convert(&mut parsed);
            }
            let (stored, mut cleaned) = clean(parsed);
            cleaned.changed |= converted;
            Parsed::Read(stored, cleaned)
        }
    }
}

/// Turns the parts of a file of format 1 that changed into this format's (see "Formats"); format
/// 2 only lacks what format 3 added. What is not of format 1's shape is left as it is, for the
/// rules to refuse.
fn convert(parsed: &mut OnDisk) {
    for entry in &mut parsed.pending_key_deletions {
        if entry.is_string() {
            *entry = serde_json::json!({ "account": entry.take() });
        }
    }
    for record in &mut parsed.accounts {
        let Some(record) = record.as_object_mut() else {
            continue;
        };
        if let Some(reason) = record
            .get_mut("signed_out")
            .filter(|value| value.is_string())
        {
            *reason = serde_json::json!({ "reason": reason.take() });
        }
        if !record.contains_key("other_client_ids")
            && let Some(previous) = record.remove("previous_client_id")
        {
            record.insert("other_client_ids".to_owned(), vec![previous].into());
        }
    }
}

/// The file's text for `stored`, for the fuzz entry point.
#[cfg(feature = "fuzzing")]
pub(crate) fn render_for_fuzzing(stored: &Stored) -> io::Result<String> {
    render(stored)
}

/// The queue of sign-ins to delete, as it is cleaned: in order, without duplicates.
#[derive(Default)]
struct Queue {
    entries: Vec<QueuedDeletion>,
    known: HashSet<String>,
}

impl Queue {
    /// Adds `entry`; `false` when the account's sign-in is queued already.
    fn push(&mut self, entry: QueuedDeletion) -> bool {
        let new = self.known.insert(entry.account.clone());
        if new {
            self.entries.push(entry);
        }
        new
    }
}

/// Something other than a cut-short change was removed or changed.
fn dropped(cleaned: &mut Cleaned) {
    cleaned.changed = true;
    cleaned.set_aside = true;
}

/// The queue of sign-ins to delete, without what breaks the rules.
fn key_queue(values: Vec<serde_json::Value>, cleaned: &mut Cleaned) -> Queue {
    let mut queue = Queue::default();
    for value in values {
        let mut entry = match QueuedDeletion::deserialize(value) {
            Ok(entry) if is_id(&entry.account) => entry,
            _ => {
                warn!("dropped an entry of the deletion queue that cannot be read");
                dropped(cleaned);
                continue;
            }
        };
        if LeftPrompts::tidy(&mut entry.prompts) {
            warn!("an entry of the deletion queue held something it may not; it was set right");
            dropped(cleaned);
        }
        if !queue.push(entry) {
            warn!("dropped a second entry of the deletion queue for the same account");
            dropped(cleaned);
        }
    }
    queue
}

/// The queue of state databases to delete, without what breaks the rules.
fn database_queue(values: Vec<serde_json::Value>, cleaned: &mut Cleaned) -> Vec<String> {
    let mut databases = Vec::new();
    let mut known = HashSet::new();
    for value in values {
        match value.as_str() {
            Some(id)
                if is_id(id) && databases.len() < QUEUE_LIMIT && known.insert(id.to_owned()) =>
            {
                databases.push(id.to_owned());
            }
            _ => {
                warn!("dropped an entry of the queue of databases to delete that cannot be read");
                dropped(cleaned);
            }
        }
    }
    databases
}

/// Applies the rules of the module documentation to a parsed file.
fn clean(parsed: OnDisk) -> (Stored, Cleaned) {
    let mut cleaned = Cleaned::default();
    let mut queue = key_queue(parsed.pending_key_deletions, &mut cleaned);
    let mut databases = database_queue(parsed.pending_database_deletions, &mut cleaned);
    let mut accounts: Vec<AccountRecord> = Vec::new();
    let mut seen = HashSet::new();
    for value in parsed.accounts {
        let mut record = match AccountRecord::deserialize(&value) {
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
        if tidy(&mut record) {
            warn!(account = %record.id, "an account record held something it may not; it was set right");
            dropped(&mut cleaned);
        }
        if let Some(pending) = record.pending {
            debug!(account = %record.id, ?pending, "finishing a change cut short: the account is removed and its sign-in queued for deletion");
            queue_database(&mut databases, &record.id);
            queue.push(QueuedDeletion {
                prompts: pending.left_prompts(record.prompts),
                account: record.id,
            });
            cleaned.changed = true;
            continue;
        }
        accounts.push(record);
    }
    // Names that break the rules get the default name, one no other account has.
    let valid = |name: &str| check_name(name).as_deref() == Ok(name);
    let mut names: Names = accounts
        .iter()
        .map(|record| record.name.as_str())
        .filter(|name| valid(name))
        .collect();
    for record in accounts.iter_mut().filter(|record| !valid(&record.name)) {
        warn!(account = %record.id, "an account's name broke the rules; it gets its default name again");
        record.name = names.take_default(&record.identity);
        dropped(&mut cleaned);
    }
    // An account that still exists never has its own sign-in queued for deletion: the ids are
    // never reused, so such an entry can only come from a file edited by hand.
    let live: HashSet<&str> = accounts.iter().map(|a| a.id.as_str()).collect();
    let before = queue.entries.len();
    queue
        .entries
        .retain(|entry| !live.contains(entry.account.as_str()));
    if queue.entries.len() != before {
        warn!("dropped deletions queued for accounts that still exist");
        dropped(&mut cleaned);
    }
    let before = databases.len();
    databases.retain(|id| !live.contains(id.as_str()));
    if databases.len() != before {
        warn!("dropped database deletions queued for accounts that still exist");
        dropped(&mut cleaned);
    }
    if queue.entries.len() > QUEUE_LIMIT {
        warn!(
            "dropped the entries of the deletion queue past its limit; their sign-ins stay in the password store"
        );
        queue.entries.truncate(QUEUE_LIMIT);
        dropped(&mut cleaned);
    }
    (
        Stored {
            accounts,
            pending_key_deletions: queue.entries,
            pending_database_deletions: databases,
        },
        cleaned,
    )
}

/// Sets right the parts of a record a file may hold but the daemon never writes; returns
/// whether there were any.
fn tidy(record: &mut AccountRecord) -> bool {
    let mut changed = LeftPrompts::tidy(&mut record.prompts);
    if let Some(details) = record
        .signed_out
        .as_mut()
        .and_then(|signed_out| signed_out.details.as_mut())
    {
        let tidied = details::tidy(details, &Known::default());
        changed |= tidied != *details;
        *details = tidied;
    }
    if record.database_id.as_deref().is_some_and(|id| !is_id(id)) {
        record.database_id = None;
        changed = true;
    }
    let count = record.other_client_ids.len();
    let mut seen = HashSet::from([record.client_id]);
    record.other_client_ids.retain(|id| seen.insert(*id));
    record.other_client_ids.truncate(MAX_OTHER_CLIENT_IDS);
    changed | (record.other_client_ids.len() != count)
}

/// Queues the state database of the removed account `id` for deletion; one queued already is not
/// queued twice.
pub(crate) fn queue_database(queue: &mut Vec<String>, id: &str) {
    if !queue.iter().any(|known| known == id) {
        queue.push(id.to_owned());
    }
}

/// Queues the sign-in of account `id` for deletion, which the password store may still save
/// through `prompts`. One queued already gets those added.
pub(crate) fn queue_deletion(queue: &mut Vec<QueuedDeletion>, id: &str, prompts: Vec<LeftPrompts>) {
    if let Some(known) = queue.iter_mut().find(|known| known.account == id) {
        for left in prompts {
            if !known.prompts.contains(&left) {
                known.prompts.push(left);
            }
        }
        LeftPrompts::tidy(&mut known.prompts);
        return;
    }
    queue.push(QueuedDeletion {
        account: id.to_owned(),
        prompts,
    });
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
            other_client_ids: Vec::new(),
            prompts: Vec::new(),
            signed_out: None,
            storage: None,
            database_id: None,
            tree_notice: None,
            replaced_drives: Vec::new(),
            pending: None,
        }
    }

    /// A client id of a user's own.
    fn client(n: u8) -> ClientId {
        ClientId::parse(&format!("12345678-0000-0000-0000-0000000000{n:02x}")).unwrap()
    }

    /// Account `n`'s sign-in, queued.
    fn queued(n: usize) -> QueuedDeletion {
        QueuedDeletion {
            account: format!("{n:032x}"),
            prompts: Vec::new(),
        }
    }

    /// `open` prompts left by the service `:1.{service}`.
    fn left(service: u32, open: u32) -> LeftPrompts {
        LeftPrompts {
            bus: "0123456789abcdef0123456789abcdef".to_owned(),
            service: format!(":1.{service}"),
            open,
        }
    }

    /// What a file that needed no cleaning loads as.
    fn clean_load(stored: Stored) -> (Stored, Cleaned) {
        (stored, Cleaned::default())
    }

    /// The accounts whose sign-ins are queued.
    fn queued_ids(stored: &Stored) -> Vec<&str> {
        stored
            .pending_key_deletions
            .iter()
            .map(|entry| entry.account.as_str())
            .collect()
    }

    fn folder() -> (tempfile::TempDir, AccountFile) {
        let dir = tempfile::tempdir().unwrap();
        let file = AccountFile::new(dir.path().join("state/my-drive"));
        (dir, file)
    }

    #[test]
    fn a_missing_file_is_no_accounts_and_the_folder_is_private() {
        let (_dir, file) = folder();
        assert_eq!(file.load().unwrap(), clean_load(Stored::default()));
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
        second.signed_out = Some(SignedOutRecord::new(
            SignedOut::AccountMismatch,
            "my-drive error: account_mismatch\n",
        ));
        second.other_client_ids = vec![client(1), client(2)];
        second.prompts = vec![left(7, 1), left(9, 3)];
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
            pending_key_deletions: vec![
                queued(8),
                QueuedDeletion {
                    prompts: vec![left(7, 2)],
                    ..queued(9)
                },
            ],
            pending_database_deletions: vec![format!("{:032x}", 9)],
        };
        file.save(&stored).unwrap();
        assert_eq!(file.load().unwrap(), clean_load(stored));
        let mode = std::fs::metadata(file.path()).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, 0o600);
        let text = std::fs::read_to_string(file.path()).unwrap();
        assert!(text.contains("\"version\": 3"), "{text}");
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
            pending_database_deletions: vec![],
        })
        .unwrap();
        let (stored, cleaned) = file.load().unwrap();
        assert!(cleaned.changed);
        assert_eq!(stored.accounts, [record(3)]);
        assert_eq!(
            queued_ids(&stored),
            [format!("{:032x}", 1), format!("{:032x}", 2)]
        );
        // Their state databases go with them.
        assert_eq!(
            stored.pending_database_deletions,
            [format!("{:032x}", 1), format!("{:032x}", 2)]
        );
    }

    /// The queue of databases: never one of an account that is there, nothing that is no id, none
    /// twice; and a record that is dropped as unreadable queues nothing.
    #[test]
    fn only_databases_of_removed_accounts_are_queued() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let gone = format!("{:032x}", 9);
        let mut unreadable = serde_json::to_value(record(2)).unwrap();
        unreadable["something"] = "new".into();
        let mut odd = serde_json::to_value(record(3)).unwrap();
        odd["database_id"] = "../etc".into();
        let text = serde_json::json!({
            "version": VERSION,
            "accounts": [record(1), unreadable, odd],
            "pending_key_deletions": [],
            "pending_database_deletions": [record(1).id, gone, gone, "../x", 5],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, cleaned) = file.load().unwrap();
        assert!(cleaned.changed);
        assert_eq!(stored.accounts, [record(1), record(3)]);
        assert_eq!(stored.pending_database_deletions, [gone]);
    }

    /// Format 2 only lacks what format 3 added.
    #[test]
    fn a_file_of_format_2_is_read_as_it_is() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let text = serde_json::json!({
            "version": 2,
            "accounts": [record(1)],
            "pending_key_deletions": [queued(9)],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, _) = file.load().unwrap();
        assert_eq!(stored.accounts, [record(1)]);
        assert_eq!(stored.pending_key_deletions, [queued(9)]);
        assert_eq!(stored.pending_database_deletions, Vec::<String>::new());
        assert_eq!(set_aside(&file), Vec::<String>::new());
    }

    #[test]
    fn a_newer_file_is_left_alone_and_an_unreadable_one_set_aside() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        std::fs::write(file.path(), "{\"version\": 4, \"accounts\": []}").unwrap();
        assert!(matches!(
            file.load(),
            Err(FileError::Newer { found: 4, .. })
        ));
        assert!(file.path().exists());

        std::fs::write(file.path(), "{ not json").unwrap();
        assert_eq!(file.load().unwrap(), clean_load(Stored::default()));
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
            "version": VERSION,
            "accounts": [
                serde_json::to_value(record(1)).unwrap(),
                serde_json::to_value(record(1)).unwrap(),
                {"id": "../../etc", "provider": "onedrive"},
                {"id": format!("{:032x}", 3), "provider": "onedrive"},
                renamed,
                other_provider,
            ],
            "pending_key_deletions": [
                {"account": "not an id"},
                format!("{:032x}", 8),
                queued(1),
                queued(7),
                queued(7),
            ],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, cleaned) = file.load().unwrap();
        assert!(cleaned.changed);
        let ids: Vec<&str> = stored.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, [format!("{:032x}", 1), format!("{:032x}", 4)]);
        assert_eq!(stored.accounts[1].name, "Example");
        // A record that cannot be read (3) or of an unknown provider (5) may be a newer
        // my-drive's: its sign-in is never queued for deletion.
        assert_eq!(stored.pending_key_deletions, [queued(7)]);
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
            "version": VERSION,
            "accounts": [extra, storage_extra, serde_json::to_value(record(3)).unwrap()],
            "pending_key_deletions": [],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, cleaned) = file.load().unwrap();
        assert!(cleaned.changed);
        let ids: Vec<&str> = stored.accounts.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, [format!("{:032x}", 3)]);
        assert_eq!(stored.pending_key_deletions, []);
        assert_eq!(set_aside(&file).len(), 1);

        // An unknown field inside a part of the record: the record is kept, the original too.
        let mut nested = serde_json::to_value(record(4)).unwrap();
        nested["identity"]["from_the_future"] = true.into();
        let text = serde_json::json!({
            "version": VERSION,
            "accounts": [nested],
            "pending_key_deletions": [],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, cleaned) = file.load().unwrap();
        assert!(cleaned.changed);
        assert_eq!(stored.accounts.len(), 1);
        assert_eq!(set_aside(&file).len(), 2);

        // An unknown field at the top: the whole file is set aside.
        std::fs::write(
            file.path(),
            r#"{"version": 3, "accounts": [], "pending_key_deletions": [], "groups": []}"#,
        )
        .unwrap();
        assert_eq!(file.load().unwrap(), clean_load(Stored::default()));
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
            "version": VERSION,
            "accounts": [adding, leaving, serde_json::to_value(record(3)).unwrap()],
            "pending_key_deletions": [queued(1)],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, cleaned) = file.load().unwrap();
        assert!(cleaned.changed);
        assert_eq!(stored.accounts.len(), 1);
        assert_eq!(
            queued_ids(&stored),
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
            "version": VERSION,
            "accounts": [broken, taken],
            "pending_key_deletions": [],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, _) = file.load().unwrap();
        assert_eq!(stored.accounts.len(), 2);
        assert_ne!(stored.accounts[0].name, stored.accounts[1].name);
        assert_eq!(stored.accounts[1].name, "Example");
    }

    /// Entries are never given up for new ones, and one account has one entry.
    #[test]
    fn the_queue_keeps_every_entry_once() {
        let mut queue = Vec::new();
        for n in 0..50 {
            queue_deletion(&mut queue, &format!("{n:032x}"), Vec::new());
            queue_deletion(&mut queue, &format!("{n:032x}"), vec![left(1, 1)]);
            queue_deletion(
                &mut queue,
                &format!("{n:032x}"),
                vec![left(1, 1), left(2, 1)],
            );
        }
        assert_eq!(queue.len(), 50);
        // The prompts of each are added to the entry there is.
        assert_eq!(queue[0].prompts, [left(1, 1), left(2, 1)]);
    }

    /// Finding duplicates is linear: comparing each entry with all before it takes 1.8
    /// billion comparisons here, not a fraction of a second.
    #[test]
    fn finding_duplicates_in_the_queue_is_linear() {
        const ENTRIES: usize = 60_000;
        let started = std::time::Instant::now();
        let mut queue = Queue::default();
        for n in 0..ENTRIES {
            assert!(queue.push(queued(n)));
        }
        assert!(!queue.push(queued(ENTRIES - 1)));
        assert_eq!(queue.entries.len(), ENTRIES);
        let took = started.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    /// The file format 1 wrote reads as format 2, and is written back so, with nothing lost.
    #[test]
    fn a_file_of_format_1_is_converted() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let mut ended = serde_json::to_value(record(1)).unwrap();
        ended["signed_out"] = "blocked_by_policy".into();
        let mut changing = serde_json::to_value(record(2)).unwrap();
        changing["previous_client_id"] = client(1).to_string().into();
        let text = serde_json::json!({
            "version": 1,
            "accounts": [ended, changing, serde_json::to_value(record(3)).unwrap()],
            "pending_key_deletions": [format!("{:032x}", 9)],
        });
        std::fs::write(file.path(), text.to_string()).unwrap();
        let (stored, cleaned) = file.load().unwrap();
        assert!(cleaned.changed);
        let mut first = record(1);
        first.signed_out = Some(SignedOutRecord {
            reason: SignedOut::BlockedByPolicy,
            details: None,
        });
        let mut second = record(2);
        second.other_client_ids = vec![client(1)];
        assert_eq!(stored.accounts, [first, second, record(3)]);
        assert_eq!(queued_ids(&stored), [format!("{:032x}", 9)]);
        assert_eq!(stored.pending_key_deletions, [queued(9)]);
        // A conversion is no damage: nothing is set aside.
        assert_eq!(set_aside(&file), Vec::<String>::new());
        file.save(&stored).unwrap();
        assert_eq!(file.load().unwrap(), clean_load(stored));
    }

    /// Prompts are counted per service, one by one, and what only a file edited by hand holds is
    /// set right.
    #[test]
    fn prompts_left_open_are_counted_per_service() {
        let owner = |n: u32| left(n, 1).owner().unwrap();
        let mut list = Vec::new();
        LeftPrompts::opened(&mut list, &owner(1));
        LeftPrompts::opened(&mut list, &owner(2));
        LeftPrompts::opened(&mut list, &owner(1));
        assert_eq!(list, [left(1, 2), left(2, 1)]);
        LeftPrompts::answered(&mut list, &owner(1));
        LeftPrompts::answered(&mut list, &owner(2));
        LeftPrompts::answered(&mut list, &owner(2));
        assert_eq!(list, [left(1, 1)]);

        let mut one = record(1);
        let bad_bus = LeftPrompts {
            bus: "not an id".to_owned(),
            ..left(4, 1)
        };
        let bad_service = LeftPrompts {
            service: "org.example.Name".to_owned(),
            ..left(4, 1)
        };
        one.prompts = vec![left(1, 1), bad_bus, bad_service, left(1, 5), left(2, 0)];
        let entry = QueuedDeletion {
            prompts: one.prompts.clone(),
            ..queued(2)
        };
        let text = render(&Stored {
            accounts: vec![one],
            pending_key_deletions: vec![entry],
            pending_database_deletions: vec![],
        })
        .unwrap();
        let Parsed::Read(stored, cleaned) = parse(text.as_bytes()) else {
            panic!("the file was not read");
        };
        assert!(cleaned.set_aside);
        assert_eq!(stored.accounts[0].prompts, [left(1, 1)]);
        assert_eq!(stored.pending_key_deletions[0].prompts, [left(1, 1)]);
    }

    /// A sign-out cut short keeps the prompts with the sign-in it queues; an addition has no
    /// other sign-in than the one a prompt may save.
    #[test]
    fn a_sign_out_cut_short_queues_its_prompts() {
        let mut leaving = record(1);
        leaving.prompts = vec![left(1, 1)];
        leaving.pending = Some(Pending::SigningOut);
        let mut adding = record(2);
        adding.prompts = vec![left(1, 1)];
        adding.pending = Some(Pending::Adding);
        let text = render(&Stored {
            accounts: vec![leaving, adding],
            pending_key_deletions: Vec::new(),
            pending_database_deletions: Vec::new(),
        })
        .unwrap();
        let Parsed::Read(stored, cleaned) = parse(text.as_bytes()) else {
            panic!("the file was not read");
        };
        assert!(cleaned.changed && !cleaned.set_aside);
        let first = QueuedDeletion {
            prompts: vec![left(1, 1)],
            ..queued(1)
        };
        assert_eq!(stored.pending_key_deletions, [first, queued(2)]);
    }

    /// Files set aside hold e-mail addresses: each goes after 30 days, at a start and at the
    /// daily look, whatever else there is to do.
    #[test]
    fn files_set_aside_go_after_30_days() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let now = crate::unix_now();
        let put = |at: i64| {
            let name = Aside { at, n: 1 }.name();
            std::fs::write(file.folder.join(name), "person@example.com").unwrap();
        };
        let kept = |file: &AccountFile| {
            let mut names = set_aside(file);
            names.sort();
            names
        };
        let young = now - KEPT_ASIDE_FOR + 3600;
        put(now - KEPT_ASIDE_FOR - 5);
        put(young);
        std::fs::write(file.folder.join("accounts.json.set-aside-notes"), "mine").unwrap();
        let left = [
            Aside { at: young, n: 1 }.name(),
            "accounts.json.set-aside-notes".to_owned(),
        ];
        assert_eq!(file.load().unwrap(), clean_load(Stored::default()));
        assert_eq!(kept(&file), left);
        put(now - KEPT_ASIDE_FOR - 5);
        file.remove_old_copies();
        assert_eq!(kept(&file), left);

        // Set aside while the clock was ahead: dated today, so its time comes too, and never
        // over another one.
        put(now + 400 * DAY);
        let folder = file.open_folder().unwrap();
        std::fs::write(file.folder.join(Aside { at: now, n: 1 }.name()), "another").unwrap();
        remove_old_copies(&folder, now);
        assert_eq!(aside_holding(&file, "another"), 1);
        assert_eq!(
            std::fs::read_to_string(file.folder.join(Aside { at: now, n: 2 }.name())).unwrap(),
            "person@example.com"
        );
        remove_old_copies(&folder, now + KEPT_ASIDE_FOR + 1);
        assert_eq!(kept(&file), ["accounts.json.set-aside-notes"]);
    }

    /// The files set aside that hold `content`.
    fn aside_holding(file: &AccountFile, content: &str) -> usize {
        set_aside(file)
            .iter()
            .filter(|name| std::fs::read_to_string(file.folder.join(name)).unwrap() == content)
            .count()
    }

    #[test]
    fn only_the_newest_files_set_aside_are_kept() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        // Not names of ours: never touched.
        let strangers = [
            "accounts.json.set-aside-007",
            "accounts.json.set-aside-notes",
            "accounts.json.set-aside-1-1",
        ];
        for name in strangers {
            std::fs::write(file.folder.join(name), "mine").unwrap();
        }
        for n in 0..12 {
            std::fs::write(file.path(), format!("{{ broken {n}")).unwrap();
            assert_eq!(file.load().unwrap(), clean_load(Stored::default()));
            assert!(!file.path().exists());
        }
        assert_eq!(aside_holding(&file, "mine"), strangers.len());
        assert_eq!(set_aside(&file).len(), strangers.len() + KEPT_ASIDE);
        for n in 7..12 {
            assert_eq!(aside_holding(&file, &format!("{{ broken {n}")), 1, "{n}");
        }
        // One from a clock that was ahead: the newest file is kept all the same.
        std::fs::write(
            file.folder.join("accounts.json.set-aside-99999999999"),
            "ahead",
        )
        .unwrap();
        std::fs::write(file.path(), "{ the newest").unwrap();
        file.load().unwrap();
        assert_eq!(aside_holding(&file, "{ the newest"), 1);
        assert_eq!(set_aside(&file).len(), strangers.len() + KEPT_ASIDE);
    }

    /// The daemon stops between setting the file aside and writing the cleaned one, again and
    /// again: one copy is enough, and it does not push the older ones out.
    #[test]
    fn a_file_set_aside_already_is_not_kept_twice() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        std::fs::write(file.path(), "{ older").unwrap();
        file.load().unwrap();
        let text = serde_json::json!({
            "version": VERSION,
            "accounts": [serde_json::to_value(record(1)).unwrap(), {"id": "?"}],
            "pending_key_deletions": [],
        })
        .to_string();
        std::fs::write(file.path(), &text).unwrap();
        for _ in 0..10 {
            let (stored, cleaned) = file.load().unwrap();
            assert!(cleaned.changed);
            assert_eq!(stored.accounts, [record(1)]);
        }
        assert_eq!(aside_holding(&file, &text), 1);
        assert_eq!(aside_holding(&file, "{ older"), 1);
        assert_eq!(set_aside(&file).len(), 2);
    }

    /// When the original cannot be kept, the daemon does not start, and leaves it alone.
    #[test]
    fn a_file_that_cannot_be_kept_stops_the_start() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let folder_fd = file.open_folder().unwrap();
        for text in [
            "{ not json".to_owned(),
            serde_json::json!({
                "version": VERSION, "accounts": [{"id": "?"}], "pending_key_deletions": [],
            })
            .to_string(),
        ] {
            std::fs::write(file.path(), &text).unwrap();
            // The last name of this second and the next ones is taken.
            let now = crate::unix_now();
            for at in now..now + 20 {
                let last = Aside { at, n: u32::MAX }.name();
                std::fs::write(file.folder.join(last), "").unwrap();
            }
            let refused = file.load();
            assert!(
                matches!(refused, Err(FileError::NotKept { .. })),
                "{refused:?}"
            );
            assert_eq!(std::fs::read_to_string(file.path()).unwrap(), text);
            for name in file_names(&folder_fd).unwrap() {
                if Aside::parse(&name).is_some() {
                    std::fs::remove_file(file.folder.join(name)).unwrap();
                }
            }
        }
    }

    /// Neither way of keeping the file replaces another one.
    #[test]
    fn keeping_a_file_never_replaces_another() {
        let (_dir, file) = folder();
        file.save(&Stored::default()).unwrap();
        let folder = file.open_folder().unwrap();
        copy(&folder, "one", b"first").unwrap();
        assert!(holds(&folder, "one", b"first"));
        let again = copy(&folder, "one", b"second").unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert!(holds(&folder, "one", b"first"));
        let again = keep(&folder, "one", b"second").unwrap_err();
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert!(holds(&folder, "one", b"first"));
        let mode = std::fs::metadata(file.folder.join("one"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o600);
    }

    #[test]
    fn too_many_accounts_set_the_file_aside() {
        let accounts: Vec<_> = (0..=MAX_ACCOUNTS).map(numbered).collect();
        let text = serde_json::json!({
            "version": VERSION,
            "accounts": accounts,
            "pending_key_deletions": [],
        });
        assert!(matches!(
            parse(text.to_string().as_bytes()),
            Parsed::Unreadable(Unreadable::TooManyAccounts(n)) if n == MAX_ACCOUNTS + 1
        ));
    }

    /// The largest file the daemon accepts reads in bounded time, whatever it holds: here every
    /// account's name breaks the rules and falls back to the same one, and every sign-in is
    /// queued.
    #[test]
    fn the_largest_allowed_file_reads_quickly() {
        let accounts: Vec<_> = (0..MAX_ACCOUNTS)
            .map(|n| {
                let mut account = numbered(n);
                account["name"] = "".into();
                account
            })
            .collect();
        let queue: Vec<_> = (0..QUEUE_LIMIT + 5)
            .map(|n| queued(n + 1_000_000))
            .collect();
        let text = serde_json::json!({
            "version": VERSION,
            "accounts": accounts,
            "pending_key_deletions": queue,
        })
        .to_string();
        let started = std::time::Instant::now();
        let Parsed::Read(stored, cleaned) = parse(text.as_bytes()) else {
            panic!("the largest allowed file was not read");
        };
        let took = started.elapsed();
        assert_eq!(stored.accounts.len(), MAX_ACCOUNTS);
        let names: HashSet<&str> = stored.accounts.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names.len(), MAX_ACCOUNTS);
        assert!(names.contains("Example 1000"));
        assert_eq!(stored.pending_key_deletions.len(), QUEUE_LIMIT);
        assert!(cleaned.set_aside);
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
                    pending_key_deletions: vec![QueuedDeletion {
                        account: format!("f{round:031x}"),
                        prompts: Vec::new(),
                    }],
                    pending_database_deletions: Vec::new(),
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
            let (stored, cleaned) = file.load().unwrap();
            assert_eq!(cleaned, Cleaned::default());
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
            any::<Option<(bool, Option<String>)>>(),
            0_u8..4,
            proptest::option::of((
                any::<Option<u64>>(),
                any::<Option<u64>>(),
                proptest::option::of("[a-z]{0,10}"),
                any::<i64>(),
            )),
            "[A-Za-z0-9 ]{1,20}",
            any::<Option<(u128, Option<i64>)>>(),
        )
            .prop_map(|(n, signed_out, others, storage, name, database)| {
                let mut record = record(n);
                if let Some((id, notice)) = database {
                    record.database_id = Some(format!("{id:032x}"));
                    record.tree_notice = notice.map(|at| TreeNoticeRecord {
                        what: DatabaseEvent::Exchanged,
                        at,
                    });
                }
                record.name = name.trim().to_owned();
                if record.name.is_empty() {
                    record.name = "x".to_owned();
                }
                record.signed_out = signed_out.map(|(mismatch, details)| SignedOutRecord {
                    reason: if mismatch {
                        SignedOut::AccountMismatch
                    } else {
                        SignedOut::Ended
                    },
                    details: details.map(|details| details::tidy(&details, &Known::default())),
                });
                record.other_client_ids = (0..others).map(client).collect();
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
            queued in proptest::collection::vec((any::<u128>(), 0_u32..3), 0..4),
            databases in proptest::collection::vec(any::<u128>(), 0..4),
        ) {
            let mut seen = HashSet::new();
            let accounts: Vec<AccountRecord> = records
                .into_iter()
                .filter(|record| seen.insert(record.id.clone()))
                .collect();
            let mut pending_key_deletions: Vec<QueuedDeletion> = Vec::new();
            for (n, open) in queued {
                let id = format!("{n:032x}");
                if seen.insert(id.clone()) {
                    pending_key_deletions.push(QueuedDeletion {
                        account: id,
                        prompts: (1..=open).map(|n| left(n, n)).collect(),
                    });
                }
            }
            let pending_database_deletions = databases
                .into_iter()
                .map(|n| format!("{n:032x}"))
                .filter(|id| seen.insert(id.clone()))
                .collect();
            let stored = Stored {
                accounts,
                pending_key_deletions,
                pending_database_deletions,
            };
            let (_dir, file) = folder();
            file.save(&stored).unwrap();
            prop_assert_eq!(file.load().unwrap(), clean_load(stored));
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
