//! What the planner is told besides the trees ([`Options`]), and what it answers ([`Plan`]).

use std::{ffi::OsStr, os::unix::ffi::OsStrExt as _, path::Path, path::PathBuf, sync::Arc};

use crate::input::{Hash, Identity, LocalFacts, LocalRef, RemoteId, RemoteRef, Side};

/// Which way changes go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Both sides follow each other.
    TwoWay,
    /// Only this computer follows (M3). Nothing on the provider's side is ever changed: what is
    /// new, edited, moved or deleted here stays so, and what is edited on both sides is kept in
    /// both versions here.
    DownloadOnly,
}

/// Why the drive is being compared after a full enumeration, as the provider said.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resync {
    /// The provider's version wins wherever the local one is still what was synced.
    ApplyDifferences,
    /// The provider may be behind: what it no longer has is uploaded again, unless it listed the
    /// very item as deleted; what differs is kept in both versions.
    UploadDifferences,
}

/// The safety limits (ARCHITECTURE §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    percent: u8,
    files: u32,
}

impl Limits {
    /// Stop when more than `percent` of the synced files or more than `files` files would be
    /// deleted, with those that were deleted lately ([`Lately`](crate::Lately)); `None` outside
    /// 1 to 90 % and 1 to 10,000 files.
    #[must_use]
    pub fn new(percent: u8, files: u32) -> Option<Self> {
        ((1..=90).contains(&percent) && (1..=10_000).contains(&files))
            .then_some(Self { percent, files })
    }

    pub(crate) fn exceeded(self, deleted: usize, synced: usize) -> bool {
        deleted > self.files as usize
            || deleted as u128 * 100 > synced as u128 * u128::from(self.percent)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            percent: 30,
            files: 500,
        }
    }
}

/// What the user chose for one file of a [`Stop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Choice {
    /// Delete it on the other side too.
    Delete,
    /// Bring it back from the other side. A file that somebody moved, there, into a folder that is
    /// not synced stays here as a new one.
    BringBack,
}

/// The user's answer for one file. It is given with every plan until one [is
/// empty](Plan::is_empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// The side the file would be deleted on ([`Stop::side`]).
    pub side: Side,
    /// The file.
    pub id: RemoteId,
    /// What to do.
    pub choice: Choice,
}

/// What the planner is told besides the three trees.
#[derive(Debug, Clone)]
pub struct Options {
    /// Which way changes go.
    pub mode: Mode,
    /// The safety limits.
    pub limits: Limits,
    /// This computer's name in conflict copies, as the settings keep it (DESIGN §9.2).
    pub device: String,
    /// Today's date in conflict copies, `YYYY-MM-DD`. The planner has no clock.
    pub date: String,
    /// The resync the engine has not finished yet.
    pub resync: Option<Resync>,
    /// The user's answers to safety stops.
    pub decisions: Vec<Decision>,
    /// The most bytes a path below the sync folder may have: what programs can open, less the sync
    /// folder's own path. `new_name` of `crates/local` has the last word.
    pub path_limit: usize,
}

/// A place below the sync folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LocalPath {
    /// The folder, relative to the sync folder; empty for the sync folder itself.
    pub folder: Arc<Path>,
    /// The name in it: always a single component.
    pub name: Box<OsStr>,
}

impl LocalPath {
    pub(crate) fn new(folder: Arc<Path>, name: &[u8]) -> Self {
        Self {
            folder,
            name: OsStr::from_bytes(name).into(),
        }
    }

    /// The whole path, relative to the sync folder.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.folder.join(&*self.name)
    }
}

/// A step's place in [`Plan::steps`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StepId(pub u32);

/// A remote folder something is put into.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RemoteFolder {
    /// It exists.
    Id(RemoteId),
    /// An earlier step makes it.
    MadeBy(StepId),
}

/// Why a local item goes to the trash.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Why {
    /// It was deleted on the other side.
    Deleted,
    /// The user chose not to sync the folder it is in. The other side keeps it.
    Excluded,
}

/// What a step does. Paths are what they are when the steps it comes [`after`](Step::after) ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing but the base: both sides already agree.
    Record {
        /// The local item.
        local: LocalRef,
        /// The remote item.
        remote: RemoteRef,
    },
    /// Nothing but the base: the item takes no part any more ([`BaseUpdate::forget`]).
    Forget,
    /// Make a local folder.
    CreateLocalFolder {
        /// The remote folder it stands for.
        remote: RemoteRef,
        /// Where.
        to: LocalPath,
    },
    /// Rename or move a local item, never over anything.
    MoveLocal {
        /// The item.
        local: LocalRef,
        /// The remote item whose place it follows, when it has one.
        remote: Option<RemoteRef>,
        /// Where it is.
        from: LocalPath,
        /// Where it goes.
        to: LocalPath,
        /// The new name is only for a moment, to make room. It is written into the item's base
        /// ([`Interim`](crate::Interim)) before the renaming.
        interim: bool,
    },
    /// Make a remote folder, failing when the name is taken.
    CreateRemoteFolder {
        /// The local folder it stands for.
        local: LocalRef,
        /// Where that is.
        from: LocalPath,
        /// In which folder.
        parent: RemoteFolder,
        /// Its name.
        name: String,
    },
    /// Rename or move a remote item, in one request, failing when the name is taken.
    MoveRemote {
        /// The item.
        remote: RemoteRef,
        /// The folder it goes to; `None` when it stays in its own.
        parent: Option<RemoteFolder>,
        /// Its name afterwards.
        name: String,
        /// As for [`MoveLocal`](Self::MoveLocal).
        interim: bool,
    },
    /// Download a file that is not here, never over anything.
    Download {
        /// The remote file.
        remote: RemoteRef,
        /// Where it goes.
        to: LocalPath,
    },
    /// Download a file over its older version.
    Replace {
        /// The remote file.
        remote: RemoteRef,
        /// The older version.
        local: LocalRef,
        /// Where it is.
        at: LocalPath,
        /// The name for the older version when, once exchanged, it is not certain to be the file
        /// that was expected (`Displaced::as_expected` of `crates/local`: no, or unknown).
        /// Otherwise it goes to the trash.
        copy: String,
    },
    /// Keep two versions: download the remote one to a temporary file; when its content turns out
    /// to be the local one's, only record that; otherwise put it in the place of the local one,
    /// which gets the name `copy`, never over anything. The copy is a new file, uploaded by the
    /// next plan.
    KeepBoth {
        /// The remote version.
        remote: RemoteRef,
        /// The local version.
        local: LocalRef,
        /// Where it is.
        at: LocalPath,
        /// The local version's new name, in the same folder.
        copy: String,
    },
    /// Upload a file the provider does not have, failing when the name is taken.
    Upload {
        /// The local file.
        local: LocalRef,
        /// Where it is.
        from: LocalPath,
        /// In which folder.
        parent: RemoteFolder,
        /// Its name.
        name: String,
    },
    /// Upload a file as the new version of a remote one. When its content turns out to be the
    /// remote one's (only the time changed), nothing is sent.
    Update {
        /// The remote file.
        remote: RemoteRef,
        /// The local file.
        local: LocalRef,
        /// Where it is.
        from: LocalPath,
    },
    /// Move a local item, with everything in it, to the trash. When the trash refuses, it stays.
    TrashLocal {
        /// The item.
        local: LocalRef,
        /// Where it is.
        at: LocalPath,
        /// Everything below it.
        contents: Vec<LocalRef>,
        /// Why.
        why: Why,
        /// For [`Why::Excluded`]: each file that goes, with the remote copy it must still equal.
        copies: Vec<(LocalRef, RemoteRef)>,
    },
    /// Move a remote item, with everything in it, to the recycle bin.
    DeleteRemote {
        /// The item.
        remote: RemoteRef,
        /// Everything below it.
        contents: Vec<RemoteRef>,
        /// Everything that must be gone here, itself first: where the base has it, by the folders
        /// as they are now, and who it was.
        absent: Vec<(LocalPath, Identity)>,
    },
}

/// What must still be true right before a step acts. When one is not (`crates/local` says
/// `Changed`), the step does nothing, the steps that wait for it do nothing either, and the next plan
/// starts from what is there then.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// The item at the path is still this one: the same kind and identity, and for a file the same
    /// size and time. A folder's own size and time do not count.
    LocalAsScanned(LocalRef, LocalPath),
    /// Nothing is at the path; made certain by the call itself (`RENAME_NOREPLACE`).
    LocalFree(LocalPath),
    /// The folder holds exactly these entries, each as scanned, with their own names and places.
    LocalHoldsOnly(LocalRef, Vec<LocalRef>),
    /// The provider's item still has the `eTag` it was seen with, or the one an earlier step of
    /// this plan got for it (`If-Match`). Without an `eTag`: the same folder, name, size and hash.
    RemoteAsSeen(RemoteRef),
    /// The provider still says that the item with this id does not exist.
    RemoteGone(RemoteId),
    /// The provider's folder holds exactly these items, each as seen.
    RemoteHoldsOnly(RemoteRef, Vec<RemoteRef>),
    /// The provider refuses the call when the name is taken (`conflictBehavior` = `fail`).
    RemoteNameFree,
    /// The item with this identity is not in the sync folder any more: not at the path, where
    /// something else may be by now (a folder made in the file's place), and nowhere else in the
    /// scan. `SyncRoot::absent` of `crates/local` takes exactly this pair, and `still_absent` looks
    /// again right before the deletion. That a file has taken the file's place is no obstacle
    /// (`Absent::instead`): the planner has seen it, and it is no newer version of this one.
    LocalStillAbsent(LocalPath, Identity),
    /// The local file's content, read now, has the hash the remote file was seen with.
    ContentMatches(LocalRef, RemoteRef),
}

/// The local side an item gets in the base before an [`Action::Update`], and before an
/// [`Action::Replace`] when the file that was synced is, or may be, still here under another name.
///
/// From then on the item is the file at its place, and the other one is nobody's old version. And
/// once an upload has begun, the content that was synced counts for nothing: whoever puts it back
/// here, after a crash hid that the upload was finished, made a new version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopt {
    /// For [`BaseItem::local`](crate::BaseItem::local). Its time is
    /// [`Timestamp::NEVER`](crate::Timestamp::NEVER), so no file is taken for unchanged by it.
    pub local: LocalFacts,
    /// For [`BaseItem::local_hash`](crate::BaseItem::local_hash); none before an update.
    pub local_hash: Option<Hash>,
}

/// What a step changes in the base. One transaction with the journal entry that ends the step.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BaseUpdate {
    /// Forget this item, *before* the step changes anything (a download is finished first, and
    /// one that has to wait changes nothing): from then on both versions count as new, so a
    /// crash in the middle of [`Action::KeepBoth`] leaves two files that both stay.
    pub forget: Option<RemoteId>,
    /// What to write into the base of the item [`Step::id`] names, *before* the step changes
    /// anything. When the step then does nothing, the next plan has the same to do.
    pub adopt: Option<Adopt>,
    /// After it: this item was known by this other id, which is replaced, also as the folder of
    /// the items in it.
    pub replaces: Option<RemoteId>,
    /// After it: the place both sides now agree on. The folder's own place is recorded by then, by
    /// an earlier step where it changes, so no folder is ever recorded inside itself. Clears
    /// an [`Interim`](crate::Interim) name.
    pub place: Option<(RemoteFolder, String)>,
    /// After it: record the local identity, size, time and content hash as the step read or wrote
    /// them (an uploaded file's only once the upload is confirmed), and the remote size, hash and
    /// tags as the provider describes the item after it. The
    /// two hashes can differ ([`BaseItem::local_hash`](crate::BaseItem::local_hash)). For
    /// [`Action::Record`] they are those the plan was made with; a local hash that was not known
    /// stays as it was.
    pub facts: bool,
    /// After it: forget the item and everything that went with it, by the ids the base has.
    /// *Before* it acts, all of them are marked ([`BaseItem::removing`](crate::BaseItem::removing));
    /// a step that did nothing takes the mark back.
    ///
    /// An [`Action::Forget`] has it for what an earlier step deleted before a crash; that one's
    /// marks stay as they are.
    pub remove: Vec<RemoteId>,
    /// Where my-drive itself deleted the files among [`remove`](Self::remove): they are added to
    /// what was deleted lately ([`Lately`](crate::Lately)). `None` when the user was asked about
    /// all of them, or chose not to sync their folder.
    pub deleted: Option<Side>,
}

/// One step of a plan.
///
/// A step whose check does not hold, or whose call fails, did nothing: the steps that wait for it
/// are left out and the others go on. When the *database* cannot be written the whole plan ends at
/// once, for later steps count on what earlier ones recorded, also where no
/// [`after`](Self::after) says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// What to do.
    pub action: Action,
    /// The item this is about, by the id the base has for it, or its remote id when the base does
    /// not have it; `None` when the provider gives it one only now.
    pub id: Option<RemoteId>,
    /// The steps that must have succeeded before it. All of them come earlier in the plan.
    pub after: Vec<StepId>,
    /// What to record.
    pub base: BaseUpdate,
}

impl Step {
    /// What must still be true right before it acts.
    #[must_use]
    pub fn checks(&self) -> Vec<Check> {
        match &self.action {
            Action::Record { .. } | Action::Forget => Vec::new(),
            Action::CreateLocalFolder { remote, to } | Action::Download { remote, to } => {
                vec![Check::RemoteAsSeen(*remote), Check::LocalFree(to.clone())]
            }
            Action::MoveLocal {
                local,
                remote,
                from,
                to,
                ..
            } => {
                let mut checks = vec![
                    Check::LocalAsScanned(*local, from.clone()),
                    Check::LocalFree(to.clone()),
                ];
                checks.extend(remote.map(Check::RemoteAsSeen));
                checks
            }
            Action::CreateRemoteFolder { local, from, .. } | Action::Upload { local, from, .. } => {
                vec![
                    Check::LocalAsScanned(*local, from.clone()),
                    Check::RemoteNameFree,
                ]
            }
            Action::MoveRemote { remote, .. } => {
                vec![Check::RemoteAsSeen(*remote), Check::RemoteNameFree]
            }
            Action::Replace {
                remote, local, at, ..
            }
            | Action::KeepBoth {
                remote, local, at, ..
            }
            | Action::Update {
                remote,
                local,
                from: at,
            } => vec![
                Check::RemoteAsSeen(*remote),
                Check::LocalAsScanned(*local, at.clone()),
            ],
            Action::TrashLocal {
                local,
                at,
                contents,
                why,
                copies,
            } => {
                let mut checks = vec![
                    Check::LocalAsScanned(*local, at.clone()),
                    Check::LocalHoldsOnly(*local, contents.clone()),
                ];
                if *why == Why::Deleted {
                    checks.extend(self.id.clone().map(Check::RemoteGone));
                }
                checks.extend(copies.iter().flat_map(|(local, remote)| {
                    [
                        Check::RemoteAsSeen(*remote),
                        Check::ContentMatches(*local, *remote),
                    ]
                }));
                checks
            }
            Action::DeleteRemote {
                remote,
                contents,
                absent,
            } => {
                let mut checks = vec![
                    Check::RemoteAsSeen(*remote),
                    Check::RemoteHoldsOnly(*remote, contents.clone()),
                ];
                checks.extend(
                    absent
                        .iter()
                        .map(|(path, who)| Check::LocalStillAbsent(path.clone(), *who)),
                );
                checks
            }
        }
    }
}

/// Something only the caller can find out. The items concerned are left alone in this plan; the
/// answer goes into the next one's input.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Question {
    /// Hash this file ([`LocalItem::hash`](crate::LocalItem::hash)).
    Hash(LocalRef),
    /// Ask the provider for this item by its id. Not found: it is
    /// [`Existence::NotFound`](crate::Existence::NotFound) from now on, until it is listed again.
    /// Found: an enumeration left it out, so it is present as answered, and the drive has to be
    /// listed in full again.
    Exists(RemoteId),
}

/// Why nothing is done until the user, or time, decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// The sync folder is not there.
    FolderMissing,
    /// The provider's folder suddenly has nothing in it. Deleting is never offered.
    LooksEmpty,
    /// More files would be deleted than the [`Limits`] allow.
    TooMany,
}

/// A safety stop: the plan has no steps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// Where the files would be deleted.
    pub side: Side,
    /// Why.
    pub reason: StopReason,
    /// The files that would be deleted, by id; those the user already decided on are not among
    /// them. They may be few, when many were deleted lately ([`Lately`](crate::Lately)).
    pub files: Vec<RemoteId>,
    /// How many files are synced: what the share is a share of.
    pub synced: usize,
}

/// Why something does not sync (DESIGN §10.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reason {
    /// The provider cannot hold its name; the provider's own check says why.
    LocalName,
    /// The sync folder cannot hold its name; `crates/local`'s own check says why.
    RemoteName,
    /// Another item of the folder has its name with other capitals.
    OnlyCase,
    /// Its name is taken by something here that does not sync.
    TakenHere,
    /// Its name is taken on the provider's side by something that does not sync.
    TakenThere,
    /// Two remote items of one folder have one name.
    SameName,
    /// It is a symbolic link.
    Link,
    /// It is a socket, a pipe or a device.
    Special,
    /// It is a folder that is not entered ([`LocalKind::NotEntered`](crate::LocalKind)).
    NotEntered,
    /// It has to do with a folder the user chose not to sync: it is in it and only here, or was
    /// moved out of it here in [`Mode::DownloadOnly`]. It stays.
    InExcluded,
    /// It is named like a folder the user chose not to sync.
    LikeExcluded,
    /// It cannot get its place: something is in the way that cannot move, for a reason that is
    /// reported too or because of what was changed here in [`Mode::DownloadOnly`].
    Blocked,
    /// The path would be too long, with the name of a conflict copy where one is needed.
    PathTooLong,
    /// It cannot be read. For a folder: nothing counts as deleted here until it can.
    Unreadable,
    /// It was deleted on the other side, but holds things that do not sync, so it stays here.
    HoldsUnsynced,
}

/// Something the user is told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Report {
    /// The local item.
    pub local: Option<LocalRef>,
    /// The remote item.
    pub remote: Option<RemoteRef>,
    /// What is wrong.
    pub reason: Reason,
}

/// What to do now.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Plan {
    /// The base belongs to another folder: empty it, and bind it to the folders planned with,
    /// before anything else. The plan took it as empty.
    pub fresh_base: bool,
    /// The remote folder had this id when it was bound, and has another now. Before anything else
    /// the binding takes the new one, and so does every base item directly in it as its folder.
    pub old_root: Option<RemoteId>,
    /// Why there are no steps, when there is something to decide.
    pub stops: Vec<Stop>,
    /// What to find out before the next plan.
    pub questions: Vec<Question>,
    /// The steps, in an order in which they can run one by one. Steps may run at the same time
    /// when neither comes [`after`](Step::after) the other.
    pub steps: Vec<Step>,
    /// What does not sync, and why.
    pub reports: Vec<Report>,
}

impl Plan {
    /// Whether there is nothing to do, to find out or to decide. A resync is finished when it was
    /// planned with and this is so.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.fresh_base
            && self.old_root.is_none()
            && self.stops.is_empty()
            && self.questions.is_empty()
            && self.steps.is_empty()
    }
}
