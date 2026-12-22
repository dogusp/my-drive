//! What the interface carries about an account's sync folder: setting it up, what the engine is
//! doing, what does not sync, and the safety stops (ARCHITECTURE §4, "Syncing on the interface").
//!
//! Paths inside the sync folder are given in two parts, `folder` (relative to the sync folder, empty
//! for its top level) and `name`. Both are text for people: a name on the disk that is not UTF-8 has
//! replacement characters in it, and cannot be given back to the daemon as a path.

use serde::{Deserialize, Serialize};
use zbus::{DeserializeDict, SerializeDict, Type};

/// The longest path of a folder taken, in bytes (Linux's `PATH_MAX`, the closing NUL left out).
pub const FOLDER_PATH_MAX: usize = 4095;

/// The longest id of a file that does not sync, in bytes.
pub const ISSUE_ID_MAX: usize = 16 * 1024;

/// The longest activation token used, in bytes; one that is longer or not printable ASCII is left
/// out, as showing a folder does not depend on it.
pub const ACTIVATION_TOKEN_MAX: usize = 512;

/// The most transfers `SyncProgress` names; the rest are counted.
pub const TRANSFERS_MAX: usize = 50;

/// What an account does before its first files move ([`super::AccountState::GettingReady`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// OneDrive is being listed whole.
    Listing,
    /// The files in the sync folder are being looked through.
    Scanning,
    /// Files are being compared more closely.
    Comparing,
    /// A phase this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// What is wrong with the sync folder ([`super::AccountState::FolderProblem`], DESIGN §5.6). In all of
/// them nothing counts as deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum FolderProblem {
    /// Nothing is at its path.
    Missing,
    /// The disk it is on is not there.
    DiskNotConnected,
    /// Something else is at its path: another folder, another root's, a file, or a file system that
    /// cannot be used.
    Replaced,
    /// The folder and what my-drive recorded of it are from different times (a restored backup).
    OtherTime,
    /// It is the same folder, without its marker and without files.
    Emptied,
    /// It is the same folder with files, and without its marker.
    Unmarked,
    /// Other users can write to it.
    OthersCanWrite,
    /// It cannot be opened or read; `AccountProblem` has the details.
    Unreadable,
    /// It is on a file system that can only be read at the moment.
    ReadOnly,
    /// A problem this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Whether a folder can be the sync folder: the answer of `CheckSyncRoot` and `LocateSyncRoot`
/// (DESIGN §7.4, §5.2).
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct FolderCheck {
    /// What was found.
    pub result: FolderCheckResult,
    /// The folder's full path, links followed; absent when what was given is no path.
    pub path: Option<String>,
    /// The folder a link leads to, when a link was given: it is [`path`](Self::path) then.
    pub link_to: Option<String>,
    /// For [`FolderCheckResult::Holds`] and [`FolderCheckResult::Same`]: the files in it.
    pub files: Option<u64>,
    /// The folders in it.
    pub folders: Option<u64>,
    /// There are more: the count was ended at 100,000.
    pub more: Option<bool>,
    /// Bytes free on its disk for this user.
    pub free_bytes: Option<u64>,
    /// The disk's size in bytes.
    pub disk_bytes: Option<u64>,
    /// Bytes to download, at most: absent until OneDrive was listed whole once. What the folder holds
    /// already is not taken off, since what of it is the same is known only once it was compared.
    pub needed_bytes: Option<u64>,
    /// Whether that fits; absent with [`needed_bytes`](Self::needed_bytes).
    pub space: Option<Space>,
    /// What `FinishSetup` or `UseSyncRoot` takes, for a folder that can be used: 32 hexadecimal digits,
    /// valid for the connection that asked, until it leaves the bus or asks for many more.
    pub check_token: Option<String>,
    /// For [`FolderCheckResult::Refused`]: why.
    pub reason: Option<FolderRefusal>,
    /// The name of the account whose folder is in the way, for the refusals that speak of one.
    pub account_name: Option<String>,
    /// The file system's type, for the refusals that speak of it.
    pub file_system: Option<String>,
    /// A command for the user to run that makes the folder usable, when there is one that can be given
    /// safely. my-drive never runs it.
    pub command: Option<String>,
    /// For [`FolderCheckResult::Failed`]: plain text for **Show details**.
    pub details: Option<String>,
}

impl FolderCheck {
    /// An answer that says only `result`.
    #[must_use]
    pub fn new(result: FolderCheckResult) -> Self {
        Self {
            result,
            path: None,
            link_to: None,
            files: None,
            folders: None,
            more: None,
            free_bytes: None,
            disk_bytes: None,
            needed_bytes: None,
            space: None,
            check_token: None,
            reason: None,
            account_name: None,
            file_system: None,
            command: None,
            details: None,
        }
    }

    /// The refusal `reason`.
    #[must_use]
    pub fn refused(reason: FolderRefusal) -> Self {
        Self {
            reason: Some(reason),
            ..Self::new(FolderCheckResult::Refused)
        }
    }
}

/// What a check of a folder found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum FolderCheckResult {
    /// Nothing is there: my-drive will create it, for the user alone.
    New,
    /// An empty folder.
    Empty,
    /// A folder that holds something: it is merged, nothing is overwritten.
    Holds,
    /// `LocateSyncRoot` only: the folder the account synced, found again. Syncing goes on with it, and
    /// nothing is left to confirm.
    Same,
    /// It cannot be used; [`FolderCheck::reason`] says why.
    Refused,
    /// It could not be looked at.
    Failed,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Whether what has to be downloaded fits on the disk (DESIGN §7.4, §8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum Space {
    /// It fits.
    Fits,
    /// It fits, and leaves less than a tenth of the disk or 2 GB.
    Tight,
    /// It does not.
    TooSmall,
    /// A value this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Why a folder cannot be a sync folder; DESIGN §7.4 has the wording of each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum FolderRefusal {
    /// It is not a full path.
    NotFullPath,
    /// The path is not text, or it is too long.
    UnusablePath,
    /// It is outside home in the Flatpak; with a command when the path can be given safely.
    OutsideSandbox,
    /// The home folder.
    Home,
    /// It contains the home folder.
    ContainsHome,
    /// my-drive's own data.
    OwnData,
    /// Private keys.
    Keys,
    /// A trash folder.
    Trash,
    /// Settings and data of programs.
    Settings,
    /// Programs that can be run by name.
    Programs,
    /// A hidden folder of the home folder.
    Hidden,
    /// A temporary folder.
    Temporary,
    /// The sync folder of another account, or of this one ([`FolderCheck::account_name`]).
    AlreadySynced,
    /// Inside one.
    InsideOther,
    /// It contains one.
    ContainsOther,
    /// A file.
    AFile,
    /// On a network or virtual file system ([`FolderCheck::file_system`]).
    RemoteFileSystem,
    /// On a file system my-drive cannot sync safely on ([`FolderCheck::file_system`]).
    UnsuitableFileSystem,
    /// Another user's folder.
    NotYours,
    /// Other users can change a folder above it.
    OthersAbove,
    /// Other users can write to it.
    OthersCanWrite,
    /// The user cannot write there.
    NotWritable,
    /// Its disk has no trash my-drive can use; with a command when one makes it.
    NoTrash,
    /// It is in a Btrfs subvolume nothing can be moved to a trash from.
    TrashOutOfReach,
    /// A link that leads nowhere.
    DeadLink,
    /// It holds a file with the name of my-drive's marker that is not my-drive's.
    ForeignMarker,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// What became of a step that sets the sync folder: the answer of `FinishSetup`, `UseSyncRoot`,
/// `DownloadAgain` and `ContinueWithFolder`.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SetupAnswer {
    /// How it ended.
    pub result: SetupResult,
    /// For [`SetupResult::Changed`]: what the folder is now, with a new token when it can be used.
    pub check: Option<FolderCheck>,
    /// For [`SetupResult::Failed`]: plain text for **Show details**.
    pub details: Option<String>,
}

/// How a step that sets the sync folder ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum SetupResult {
    /// Done, and kept: syncing begins, or goes on.
    Ok,
    /// The folder is not what was checked any more: nothing was done.
    Changed,
    /// The account's state does not offer this now: nothing was done. `AccountStatus` says which it is.
    NotOffered,
    /// Something on this computer failed. The account is as it was.
    Failed,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// The new OneDrive of an account whose old one was replaced: `PrepareAdoptDrive`'s answer (DESIGN
/// §5.2, **Sync with the new OneDrive…**).
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct DriveAdoption {
    /// The files in the sync folder, which are merged with the new drive.
    pub files: u64,
    /// The folders that were excluded and will not be any more.
    pub excluded_folders: u64,
    /// Names the new drive for `AdoptReplacedDrive`; valid as [`FolderCheck::check_token`].
    pub drive_token: String,
}

/// How `AdoptReplacedDrive` ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum AdoptResult {
    /// The new drive is recorded, and merged with the folder.
    Ok,
    /// The account's drive is not the one the token names any more: nothing was done.
    Changed,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// The disk and the trash of a sync folder: `SyncRootStatus`' answer (DESIGN §5.3, §9.4).
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SyncRootStatus {
    /// Bytes free on its disk for this user; absent while the folder cannot be looked at.
    pub free_bytes: Option<u64>,
    /// The disk's size in bytes.
    pub disk_bytes: Option<u64>,
    /// Less than a tenth of the disk or 2 GB is free.
    pub low_space: bool,
    /// Bytes my-drive put in the trash of this disk and that are still there, about.
    pub trashed_bytes: u64,
    /// Why the trash cannot be used, while it cannot.
    pub trash_problem: Option<TrashProblem>,
    /// How many changes wait for the trash.
    pub trash_waiting: u64,
    /// A command for the user to run that makes a trash on this disk, when one does.
    pub trash_command: Option<String>,
}

/// Why the trash cannot take anything of a sync folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum TrashProblem {
    /// Its disk has none that can be used.
    NoTrash,
    /// It is in a Btrfs subvolume nothing can be moved to a trash from.
    OutOfReach,
    /// The trash is there and does not work; `AccountProblem` has the details.
    Failed,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// What syncs right now: `SyncProgress`' answer (DESIGN §5.7).
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SyncProgress {
    /// Files being downloaded or waiting for their turn.
    pub downloading: u64,
    /// Files being uploaded or waiting for their turn; always 0 while my-drive only downloads (M3).
    pub uploading: u64,
    /// Bytes all of these have left.
    pub bytes_left: u64,
    /// Renames, moves, new folders and removals still to be done.
    pub applying: u64,
    /// Files OneDrive is still asked about: whether they were really deleted.
    pub confirming: u64,
    /// Files in step on both sides; absent while not known.
    pub synced_files: Option<u64>,
    /// Files there are to sync; absent until OneDrive was listed whole once.
    pub total_files: Option<u64>,
    /// The files on their way, running ones first, then waiting ones; at most [`TRANSFERS_MAX`].
    pub transfers: Vec<Transfer>,
    /// How many more there are.
    pub more_transfers: u64,
}

/// A file on its way.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct Transfer {
    /// Its name.
    pub name: String,
    /// The folder it is in.
    pub folder: String,
    /// Which way it goes.
    pub direction: Direction,
    /// Bytes done.
    pub done: u64,
    /// Bytes in all, when that is known.
    pub size: Option<u64>,
    /// It waits for its turn.
    pub queued: bool,
}

/// Which way a file goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// To this computer.
    Download,
    /// To OneDrive.
    Upload,
    /// A way this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// A page of what was done, the newest first: `Activity`'s answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct ActivityPage {
    /// The entries, by falling id.
    pub entries: Vec<ActivityEntry>,
    /// Whether older ones follow: ask again with the last one's id.
    pub more: bool,
}

/// Something my-drive did. Ten or more files of one kind, in one folder, in one sync are one entry.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct ActivityEntry {
    /// Its number: later entries have higher ones, and one that still grows keeps its own.
    pub id: u64,
    /// What was done.
    pub kind: ActivityKind,
    /// The file or folder; absent when [`count`](Self::count) is not 1.
    pub name: Option<String>,
    /// The folder it is in.
    pub folder: String,
    /// How many files.
    pub count: u64,
    /// When, in seconds since 1970; for several, the last of them.
    pub at: i64,
    /// For [`ActivityKind::Moved`]: where it was, relative to the sync folder.
    pub moved_from: Option<String>,
    /// For [`ActivityKind::KeptBoth`]: the name the user's own version has now.
    pub other_name: Option<String>,
}

/// What was done. Values are added as my-drive learns to do more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// A new file came.
    Downloaded,
    /// A newer version came; the old one is in the trash.
    Updated,
    /// Changed in two places: both versions were kept.
    KeptBoth,
    /// A folder was made.
    FolderAdded,
    /// Moved or renamed.
    Moved,
    /// Deleted on OneDrive, and moved to the trash here.
    Trashed,
    /// Something this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// What does not sync, counted: `SyncIssues`' answer (DESIGN §10.6). It has no names.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SyncIssues {
    /// The groups that have files, in the order they are shown.
    pub groups: Vec<IssueCount>,
}

/// One group of files that do not sync.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct IssueCount {
    /// Which.
    pub group: IssueGroup,
    /// Where it is shown. A file that waited for 24 hours is counted under [`IssueSection::Fix`], so a
    /// group can be there twice.
    pub section: IssueSection,
    /// How many files.
    pub count: u64,
    /// Since when the one that waits longest does, in seconds since 1970.
    pub oldest_at: Option<i64>,
    /// When the first of them is tried again by itself, in seconds since 1970.
    pub retry_at: Option<i64>,
    /// The user has not seen it since a file joined it (`DismissSyncIssues`).
    pub news: bool,
}

/// Why files do not sync, in the order in which one is chosen when several are true. Values are
/// added as my-drive learns to do more.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum IssueGroup {
    /// This computer cannot take their names.
    RenameThere,
    /// Something that does not sync is in their place.
    NameTakenHere,
    /// They cannot be read.
    Unreadable,
    /// What OneDrive sends is not what it lists.
    NotAsListed,
    /// They could not be removed or replaced.
    StillHere,
    /// Another program has them open.
    InUse,
    /// OneDrive is not ready to give them.
    TryLater,
    /// Of a Live Photo only the still picture is here.
    LivePhoto,
    /// They differ from what OneDrive stores.
    AsServed,
    /// Shared folders and notebooks.
    NotSupported,
    /// OneDrive does not say where they belong.
    NoPlace,
    /// Another disk begins there.
    OtherDisk,
    /// A group this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// The parts of the page of files that do not sync.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, Type,
)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum IssueSection {
    /// **To fix**: the user has to do something.
    Fix,
    /// **Waiting**: my-drive tries again by itself.
    Waiting,
    /// **Good to know**: nothing is to be done.
    Info,
    /// A part this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// A page of the files of one group: `SyncIssueItems`' answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct IssuePage {
    /// The files, in the order of their ids: by folder and name, about.
    pub items: Vec<IssueItem>,
    /// Whether more follow: ask again with the last one's id.
    pub more: bool,
}

/// A file that does not sync.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct IssueItem {
    /// Names it for the next page and nothing else; at most [`ISSUE_ID_MAX`] bytes, not to be shown.
    pub id: String,
    /// Its name.
    pub name: String,
    /// The folder it is in.
    pub folder: String,
    /// Why, for the groups that have several reasons.
    pub reason: Option<IssueReason>,
    /// More that is known, as plain text for **Show details**.
    pub detail: Option<String>,
    /// It is on this computer, and `ShowInFolder` takes its folder and name.
    pub local: bool,
    /// Since when, in seconds since 1970.
    pub since: i64,
    /// When it is tried again by itself, in seconds since 1970.
    pub retry_at: Option<i64>,
}

/// Why one file of a group does not sync, where the group has several reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum IssueReason {
    /// `rename_there`: the name cannot be used on this computer.
    Name,
    /// `rename_there`: another item of its folder has the same name.
    SameName,
    /// `rename_there`: its whole path is too long.
    PathTooLong,
    /// `still_here`: the trash did not take it.
    TrashRefused,
    /// `still_here`: the folder holds files that do not sync.
    HoldsUnsynced,
    /// `no_place`: OneDrive does not say which folder it is in.
    Folder,
    /// `no_place`: OneDrive never listed the folder it is in, or that was deleted.
    FolderMissing,
    /// `no_place`: the folders above it contain each other.
    Loop,
    /// `no_place`: it is too many folders deep.
    TooDeep,
    /// `no_place`: OneDrive says it is in another drive.
    OtherDrive,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Something that would delete more than the safety limits allow, waiting for the user (DESIGN §6).
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct SafetyStop {
    /// Names exactly these files: 32 hexadecimal digits. A stop about others has another.
    pub id: String,
    /// Where the files disappeared.
    pub side: StopSide,
    /// Why my-drive stopped.
    pub reason: StopReason,
    /// How many files.
    pub count: u64,
    /// How many of a hundred synced files these are, rounded down.
    pub percent: u32,
    /// The folder most of them are in; absent when that is the top level or none stands out.
    pub main_folder: Option<String>,
    /// The limits that hold: of a hundred synced files…
    pub limit_percent: u32,
    /// … and files in one sync.
    pub limit_files: u64,
    /// How many days OneDrive's recycle bin keeps things, when known; for [`StopSide::Local`].
    pub retention_days: Option<u32>,
    /// The answers `ResolveSafetyStop` takes, the recommended one first; none when only looking again
    /// helps (`CheckNow`).
    pub choices: Vec<StopChoice>,
}

/// Where files disappeared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StopSide {
    /// On this computer; never while my-drive only downloads (M3).
    Local,
    /// On OneDrive.
    Remote,
    /// A side this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Why my-drive stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// More would be deleted than the limits allow.
    Limit,
    /// OneDrive suddenly looks empty.
    LooksEmpty,
    /// A reason this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// An answer to a safety stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StopChoice {
    /// Bring the files back to the side they disappeared on; from M4.
    BringBack,
    /// Keep them on this computer, no longer synced: while my-drive only downloads (M3).
    KeepHere,
    /// Delete them on the other side too: into the trash, or OneDrive's recycle bin.
    ApplyDeletions,
    /// An answer this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// What became of an answer to a safety stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StopAnswer {
    /// It holds, for exactly the files of the stop.
    Ok,
    /// The stop is another one by now, or gone: nothing was done.
    Changed,
    /// The stop does not offer it: nothing was done.
    NotOffered,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// A page of a stop's files: `SafetyStopFiles`' answer.
#[derive(Debug, Clone, PartialEq, Eq, Default, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct StopFilePage {
    /// The files, sorted as asked.
    pub files: Vec<StopFile>,
    /// Whether more follow.
    pub more: bool,
}

/// A file of a safety stop.
#[derive(Debug, Clone, PartialEq, Eq, SerializeDict, DeserializeDict, Type)]
#[zbus(signature = "a{sv}")]
pub struct StopFile {
    /// Its name.
    pub name: String,
    /// The folder it is in.
    pub folder: String,
    /// Its bytes, when known.
    pub size: Option<u64>,
}

/// How the files of a safety stop are sorted: names and folders rising, sizes falling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum StopSort {
    /// By name, then folder.
    Name,
    /// By folder, then name.
    Folder,
    /// The largest first.
    Size,
}

/// What became of showing a folder or a file: the answer of `OpenSyncRoot` and `ShowInFolder`
/// (DESIGN §5.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[zbus(signature = "s")]
#[serde(rename_all = "snake_case")]
pub enum ShowResult {
    /// The desktop took it.
    Shown,
    /// It is not there any more.
    Gone,
    /// A folder was asked for, and it is none.
    NotAFolder,
    /// The user may not read it.
    Unreadable,
    /// The user closed the desktop's own question.
    Cancelled,
    /// The desktop has not answered yet; a window may still come.
    TimedOut,
    /// No file manager could be opened.
    Failed,
    /// A result this version does not know (sent by a newer daemon).
    #[serde(other)]
    Unknown,
}

/// Whether `path` can name something inside a sync folder: relative, not empty, no longer than
/// [`FOLDER_PATH_MAX`], and without empty, `.` or `..` parts. Links on the way are for the core to
/// refuse, which opens it.
#[must_use]
pub fn is_relative_path(path: &str) -> bool {
    path.len() <= FOLDER_PATH_MAX
        && !path.contains('\0')
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

#[cfg(test)]
mod tests {
    use std::path::{Component, Path};

    use proptest::prelude::*;
    use zbus::wire::{LE, serialized::Context, to_bytes};

    use super::*;

    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de> + Type,
    {
        let encoded = to_bytes(Context::new(LE, 0), value).unwrap();
        encoded.deserialize().unwrap().0
    }

    #[test]
    fn records_are_dictionaries_and_choices_strings() {
        for (signature, expected) in [
            (FolderCheck::SIGNATURE, "a{sv}"),
            (SetupAnswer::SIGNATURE, "a{sv}"),
            (DriveAdoption::SIGNATURE, "a{sv}"),
            (SyncRootStatus::SIGNATURE, "a{sv}"),
            (SyncProgress::SIGNATURE, "a{sv}"),
            (ActivityPage::SIGNATURE, "a{sv}"),
            (SyncIssues::SIGNATURE, "a{sv}"),
            (IssuePage::SIGNATURE, "a{sv}"),
            (SafetyStop::SIGNATURE, "a{sv}"),
            (StopFilePage::SIGNATURE, "a{sv}"),
            (AdoptResult::SIGNATURE, "s"),
            (StopAnswer::SIGNATURE, "s"),
            (ShowResult::SIGNATURE, "s"),
        ] {
            assert_eq!(*signature, expected);
        }
    }

    #[test]
    fn a_check_inside_an_answer_survives_the_bus() {
        let check = FolderCheck {
            path: Some("/home/ada/OneDrive".to_owned()),
            link_to: Some("/home/ada/OneDrive".to_owned()),
            files: Some(3),
            folders: Some(0),
            more: Some(true),
            free_bytes: Some(u64::MAX),
            disk_bytes: Some(1),
            needed_bytes: Some(2),
            space: Some(Space::TooSmall),
            check_token: Some("0123456789abcdef0123456789abcdef".to_owned()),
            ..FolderCheck::new(FolderCheckResult::Holds)
        };
        let answer = SetupAnswer {
            result: SetupResult::Changed,
            check: Some(check),
            details: None,
        };
        assert_eq!(round_trip(&answer), answer);
        let refused = FolderCheck {
            command: Some("true".to_owned()),
            ..FolderCheck::refused(FolderRefusal::NoTrash)
        };
        assert_eq!(round_trip(&refused), refused);
    }

    #[test]
    fn lists_survive_the_bus() {
        let progress = SyncProgress {
            downloading: 2,
            transfers: vec![Transfer {
                name: "a\u{202e}b".to_owned(),
                folder: String::new(),
                direction: Direction::Download,
                done: 1,
                size: None,
                queued: true,
            }],
            total_files: Some(9),
            ..SyncProgress::default()
        };
        assert_eq!(round_trip(&progress), progress);
        let activity = ActivityPage {
            entries: vec![ActivityEntry {
                id: 7,
                kind: ActivityKind::Moved,
                name: Some("x".to_owned()),
                folder: "a/b".to_owned(),
                count: 1,
                at: -1,
                moved_from: Some("a/y".to_owned()),
                other_name: None,
            }],
            more: true,
        };
        assert_eq!(round_trip(&activity), activity);
        let issues = SyncIssues {
            groups: vec![IssueCount {
                group: IssueGroup::TryLater,
                section: IssueSection::Fix,
                count: 1,
                oldest_at: Some(1),
                retry_at: None,
                news: false,
            }],
        };
        assert_eq!(round_trip(&issues), issues);
        let page = IssuePage {
            items: vec![IssueItem {
                id: "a%2Fb".to_owned(),
                name: "b".to_owned(),
                folder: "a".to_owned(),
                reason: Some(IssueReason::SameName),
                detail: None,
                local: true,
                since: 5,
                retry_at: Some(6),
            }],
            more: false,
        };
        assert_eq!(round_trip(&page), page);
        let stop = SafetyStop {
            id: "0123456789abcdef0123456789abcdef".to_owned(),
            side: StopSide::Remote,
            reason: StopReason::Limit,
            count: 200,
            percent: 41,
            main_folder: Some("Photos".to_owned()),
            limit_percent: 10,
            limit_files: 50,
            retention_days: None,
            choices: vec![StopChoice::KeepHere, StopChoice::ApplyDeletions],
        };
        assert_eq!(round_trip(&vec![stop.clone()]), vec![stop]);
    }

    #[test]
    fn what_a_newer_daemon_says_reads_as_unknown() {
        let encoded = to_bytes(Context::new(LE, 0), &"from_a_newer_daemon").unwrap();
        let read: FolderProblem = encoded.deserialize().unwrap().0;
        assert_eq!(read, FolderProblem::Unknown);
        let read: IssueGroup = encoded.deserialize().unwrap().0;
        assert_eq!(read, IssueGroup::Unknown);
        let read: FolderRefusal = encoded.deserialize().unwrap().0;
        assert_eq!(read, FolderRefusal::Unknown);
    }

    #[test]
    fn a_relative_path_stays_inside() {
        for good in ["a", "a/b", "..a", ".hidden/x", "a b/ü"] {
            assert!(is_relative_path(good), "{good:?}");
        }
        for bad in ["", "/", "/a", "a/", "a//b", "..", "a/../b", "./a", "a/."] {
            assert!(!is_relative_path(bad), "{bad:?}");
        }
        assert!(is_relative_path(&"a".repeat(FOLDER_PATH_MAX)));
        assert!(!is_relative_path(&"a".repeat(FOLDER_PATH_MAX + 1)));
    }

    proptest! {
        /// Every path that is taken has only plain names in it, as the system reads it too.
        #[test]
        fn a_path_taken_never_leaves_its_folder(path in "[a./ \\PC]{0,12}") {
            if is_relative_path(&path) {
                prop_assert!(
                    Path::new(&path)
                        .components()
                        .all(|part| matches!(part, Component::Normal(_)))
                );
            }
        }
    }
}
