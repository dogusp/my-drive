//! Whether a folder can be a sync root: every refusal of DESIGN §7.4, typed.
//!
//! Folders are compared by what they are on the disk (device and inode), not only by their paths,
//! so a link, a bind mount or another spelling of `~/.config` is still `~/.config`.

use std::{
    ffi::{OsStr, OsString},
    ops::ControlFlow,
    os::{
        fd::OwnedFd,
        unix::ffi::{OsStrExt as _, OsStringExt as _},
    },
    path::{Component, Path, PathBuf},
};

use rustix::{
    fs::{Access, AtFlags, Mode, OFlags},
    io::Errno,
};

use crate::{
    beneath::Beneath,
    error::{During as _, Error, Unexpected},
    filesystem::{FileSystem, Kind},
    item::{Identity, Stat},
    name::{NAME_MAX, Name, PATH_MAX, RelPath},
    people::Groups,
    root::{RootProblem, RootRecord, SyncRoot, open_folder},
    scan::{Place, ScanEvent, ScanOptions, scan},
};

/// How many items of a chosen folder are counted before the count ends with "more".
const COUNTED: u64 = 100_000;

/// The folders of this user and this system a sync root has to keep away from.
#[derive(Debug, Clone)]
pub struct Places {
    /// The home folder.
    pub home: PathBuf,
    /// Settings, data, state and caches of programs.
    pub settings: Vec<PathBuf>,
    /// Private keys.
    pub keys: Vec<PathBuf>,
    /// Folders of programs that can be run by name.
    pub programs: Vec<PathBuf>,
    /// Trash folders.
    pub trash: Vec<PathBuf>,
    /// my-drive's own data.
    pub own: Vec<PathBuf>,
    /// Folders the system empties.
    pub temporary: Vec<PathBuf>,
    /// Whether file systems in memory are temporary folders too; only tests turn it off.
    pub refuse_memory: bool,
    /// The sandbox, when running as a Flatpak.
    pub sandbox: Option<Sandbox>,
}

impl Places {
    /// The places of the user whose home folder is `home` and whose environment `variable` reads;
    /// `login_path` is the `PATH` of the user's login session (from systemd's user environment).
    #[must_use]
    pub fn new(
        home: &Path,
        variable: impl Fn(&str) -> Option<OsString>,
        login_path: &OsStr,
    ) -> Self {
        let mut settings = Vec::new();
        let mut own = Vec::new();
        let mut trash = Vec::new();
        for (name, default) in [
            ("XDG_CONFIG_HOME", ".config"),
            ("XDG_DATA_HOME", ".local/share"),
            ("XDG_STATE_HOME", ".local/state"),
            ("XDG_CACHE_HOME", ".cache"),
        ] {
            // The defaults count too: other programs may not see our environment.
            let mut folders = vec![home.join(default)];
            if let Some(folder) = variable(name).map(PathBuf::from)
                && folder.is_absolute()
                && folder != folders[0]
            {
                folders.push(folder);
            }
            for folder in folders {
                own.push(folder.join("my-drive"));
                if name == "XDG_DATA_HOME" {
                    trash.push(folder.join("Trash"));
                }
                settings.push(folder);
            }
        }
        settings.extend([home.join(".local/bin"), home.join(".var")]);
        let mut programs = vec![home.join("bin")];
        programs.extend(
            std::env::split_paths(login_path)
                .filter(|folder| folder.is_absolute() && folder != Path::new("/"))
                .filter(|folder| folder != home),
        );
        Self {
            home: home.to_owned(),
            settings,
            keys: vec![home.join(".ssh"), home.join(".gnupg")],
            programs,
            trash,
            own,
            temporary: ["/tmp", "/var/tmp", "/dev/shm"].map(PathBuf::from).into(),
            refuse_memory: true,
            sandbox: None,
        }
    }
}

/// What a Flatpak may reach besides the home folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sandbox {
    /// The app's id.
    pub app_id: String,
    /// Folders the user has let it write to.
    pub granted: Vec<PathBuf>,
}

impl Sandbox {
    /// From the content of `/.flatpak-info`.
    #[must_use]
    pub fn from_flatpak_info(info: &str) -> Option<Self> {
        let mut section = "";
        let mut app_id = None;
        let mut granted = Vec::new();
        for line in info.lines() {
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|line| line.strip_suffix(']'))
            {
                section = name;
            } else if let Some((key, value)) = line.split_once('=') {
                match (section, key) {
                    ("Application", "name") => app_id = Some(value.to_owned()),
                    ("Context", "filesystems") => {
                        granted = list(value)
                            .iter()
                            .map(String::as_str)
                            .map(|entry| entry.strip_suffix(":create").unwrap_or(entry))
                            .map(|entry| entry.strip_suffix(":rw").unwrap_or(entry))
                            .filter(|entry| entry.starts_with('/') && !entry.ends_with(":ro"))
                            .map(PathBuf::from)
                            .collect();
                    }
                    _ => {}
                }
            }
        }
        Some(Self {
            app_id: app_id?,
            granted,
        })
    }

    /// The command that lets the app reach `path`, when it can be given safely in one.
    fn command(&self, path: &Path) -> Option<String> {
        let path = path.to_str()?;
        let unsafe_in_command =
            |letter: char| matches!(letter, '\'' | '\\' | ':') || letter.is_control();
        // A portal's path is only the document's, not the folder's own.
        if path.contains(unsafe_in_command) || path.starts_with("/run/") {
            return None;
        }
        Some(format!(
            "flatpak override --user --filesystem='{path}' {}",
            self.app_id
        ))
    }
}

/// The entries of a list in a key file (`g_key_file_get_string_list`): between semicolons, with
/// `\;` for one that belongs to an entry.
fn list(value: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut entry = String::new();
    let mut letters = value.chars();
    while let Some(letter) = letters.next() {
        match letter {
            ';' => entries.push(std::mem::take(&mut entry)),
            '\\' => match letters.next() {
                Some('s') => entry.push(' '),
                Some('n') => entry.push('\n'),
                Some('t') => entry.push('\t'),
                Some('r') => entry.push('\r'),
                Some(other) => entry.push(other),
                None => {}
            },
            letter => entry.push(letter),
        }
    }
    entries.push(entry);
    entries
}

/// A folder already synced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherRoot {
    /// Whose it is, as the caller names accounts.
    pub account: String,
    /// Its path.
    pub path: PathBuf,
}

/// Why a folder cannot be a sync root (DESIGN §7.4 has the wording of each).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum Refusal {
    /// It is not a full path.
    #[error("not a full path")]
    NotFullPath,
    /// The path is not valid UTF-8, or it or a name in it is too long.
    #[error("the path is not text or too long")]
    UnusablePath,
    /// It is outside home in the Flatpak; with the command that would let it in, when the path can
    /// be given safely.
    #[error("outside the sandbox")]
    OutsideSandbox {
        /// The command for the user to run.
        command: Option<String>,
    },
    /// It is the home folder.
    #[error("the home folder")]
    Home,
    /// It contains the home folder.
    #[error("contains the home folder")]
    ContainsHome,
    /// It is, contains or is in my-drive's own data.
    #[error("my-drive's own data")]
    OwnData,
    /// It is, contains or is in a folder of private keys.
    #[error("a folder of private keys")]
    Keys,
    /// It is, contains or is in a trash folder.
    #[error("a trash folder")]
    Trash,
    /// It is, contains or is in a folder of settings or programs.
    #[error("a folder of settings and programs")]
    Settings,
    /// It is, contains or is in a folder of programs that can be run by name.
    #[error("a folder of programs that can be run by name")]
    Programs,
    /// It is a hidden folder of the home folder or in one, or it is, contains or is in what one of
    /// those leads to (settings kept elsewhere and linked).
    #[error("a hidden folder")]
    Hidden,
    /// It is a temporary folder, or in one.
    #[error("a temporary folder")]
    Temporary,
    /// It is already synced.
    #[error("already a sync folder")]
    AlreadySynced {
        /// Whose it is.
        account: String,
    },
    /// It is in a folder that is already synced.
    #[error("inside a sync folder")]
    InsideOther {
        /// Whose that one is.
        account: String,
    },
    /// It contains a folder that is already synced.
    #[error("contains a sync folder")]
    ContainsOther {
        /// Whose that one is.
        account: String,
    },
    /// It is a file.
    #[error("a file, not a folder")]
    AFile,
    /// It is on a network or virtual file system.
    #[error("on a network or virtual file system ({0})")]
    Remote(String),
    /// It is on a file system that cannot tell files apart.
    #[error("on an unsuitable file system ({0})")]
    Unsuitable(String),
    /// It belongs to another user.
    #[error("another user's folder")]
    NotYours,
    /// Other users can change a folder above it.
    #[error("other users can change a folder above it")]
    OthersAbove,
    /// Other users can write to it: what they put there would go into the account.
    #[error("other users can write to it")]
    OthersWrite,
    /// The user cannot write there.
    #[error("not writable")]
    NotWritable,
}

/// Why a folder did not become a sync root.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CheckError {
    /// It cannot be one.
    #[error(transparent)]
    Refused(#[from] Refusal),
    /// It is not the folder that was checked any more: show the user the new result.
    #[error("the folder changed since it was checked")]
    Changed(Box<Checked>),
    /// It cannot be opened as one.
    #[error(transparent)]
    Root(#[from] RootProblem),
    /// It could not be looked at, or created.
    #[error(transparent)]
    Failed(#[from] Error),
}

/// What is in a chosen folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Contents {
    /// Files.
    pub files: u64,
    /// Folders.
    pub folders: u64,
    /// Links, special files and what could not be read.
    pub others: u64,
    /// There are more: the count was ended.
    pub more: bool,
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// Nothing is there: the folder will be created.
    New,
    /// An empty folder.
    Empty,
    /// A folder that holds something, which will be merged.
    Holds(Contents),
}

/// The folder a check was about: created, moved or bound only while it is the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckToken {
    path: PathBuf,
    /// The folder's identity, or that of the nearest folder above it that exists.
    identity: Identity,
    /// The names still to be created in that one.
    missing: Vec<Name>,
}

impl CheckToken {
    /// The folder's own path, free of links.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// A folder that can be a sync root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// What is there.
    pub found: Found,
    /// The folder a link leads to, when a link was chosen: that folder will be used.
    pub link_to: Option<PathBuf>,
    /// To be given back to [`bind`].
    pub token: CheckToken,
}

/// Reads what a person typed: `~` and `~/…` stand for the home folder.
///
/// # Errors
///
/// [`Refusal::NotFullPath`].
pub fn full_path(typed: &OsStr, home: &Path) -> Result<PathBuf, Refusal> {
    let bytes = typed.as_bytes();
    let path = match bytes.strip_prefix(b"~") {
        Some(b"") => home.to_owned(),
        Some([b'/', rest @ ..]) => {
            let rest = rest
                .iter()
                .position(|byte| *byte != b'/')
                .map(|at| &rest[at..]);
            home.join(OsStr::from_bytes(rest.unwrap_or_default()))
        }
        _ => PathBuf::from(typed),
    };
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(Refusal::NotFullPath)
    }
}

/// Which folder on the disk, for as long as the system runs.
type Spot = ((u32, u32), u64);

fn spot(stat: &Stat) -> Spot {
    (stat.volume.device, stat.inode)
}

/// The spots of a folder and of every folder above it, itself first. For a path that does not
/// exist, of what exists of it.
struct Lineage {
    exists: bool,
    spots: Vec<Spot>,
}

impl Lineage {
    fn of(path: &Path) -> Self {
        let resolved = std::fs::canonicalize(path);
        let exists = resolved.is_ok();
        // The deepest part that exists, with the links on the way followed.
        let resolved = resolved.ok().or_else(|| {
            path.ancestors()
                .skip(1)
                .find_map(|above| std::fs::canonicalize(above).ok())
        });
        let spots = resolved
            .iter()
            .flat_map(|path| path.ancestors())
            .filter_map(|folder| Stat::at(rustix::fs::CWD, folder).ok())
            .map(|stat| spot(&stat))
            .collect();
        Self { exists, spots }
    }

    /// Whether `path` is one of these folders.
    fn holds(&self, path: &Path) -> bool {
        Stat::at(rustix::fs::CWD, path).is_ok_and(|stat| self.spots.contains(&spot(&stat)))
    }

    fn itself(&self) -> Option<Spot> {
        self.spots.first().copied().filter(|_| self.exists)
    }
}

/// How the candidate stands to another folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Relation {
    Apart,
    Same,
    Inside,
    Contains,
}

/// The folder being checked.
struct Candidate {
    /// Free of links as far as it exists.
    path: PathBuf,
    lineage: Lineage,
}

impl Candidate {
    fn relation(&self, other: &Path) -> Relation {
        let theirs = Lineage::of(other);
        // By path first: neither may exist yet.
        let resolved = std::fs::canonicalize(other).unwrap_or_else(|_| other.to_owned());
        if let (Some(mine), Some(their)) = (self.lineage.itself(), theirs.itself())
            && mine == their
        {
            return Relation::Same;
        }
        let by_path = [other, &resolved];
        if by_path.iter().any(|other| self.path == **other) {
            Relation::Same
        } else if by_path.iter().any(|other| self.path.starts_with(other))
            || theirs
                .itself()
                .is_some_and(|their| self.lineage.spots.contains(&their))
        {
            Relation::Inside
        } else if by_path.iter().any(|other| other.starts_with(&self.path))
            || self
                .lineage
                .itself()
                .is_some_and(|mine| theirs.spots.contains(&mine))
        {
            Relation::Contains
        } else {
            Relation::Apart
        }
    }

    fn touches(&self, places: &[PathBuf]) -> bool {
        places
            .iter()
            .any(|place| self.relation(place) != Relation::Apart)
    }

    fn in_or_at(&self, places: &[PathBuf]) -> bool {
        places
            .iter()
            .any(|place| matches!(self.relation(place), Relation::Same | Relation::Inside))
    }
}

/// Whether `path` can be a sync root beside the roots `others`. Changes nothing.
///
/// # Errors
///
/// [`CheckError::Refused`] with the most specific reason; [`CheckError::Failed`] when the folder
/// cannot be looked at.
pub fn check(path: &Path, places: &Places, others: &[OtherRoot]) -> Result<Checked, CheckError> {
    let typed = path;
    let (path, missing, link_to) = resolve(path)?;
    if let Some(sandbox) = &places.sandbox {
        let home = std::fs::canonicalize(&places.home).unwrap_or_else(|_| places.home.clone());
        if !path.starts_with(home)
            && !sandbox.granted.iter().any(|folder| {
                path.starts_with(folder)
                    || std::fs::canonicalize(folder).is_ok_and(|folder| path.starts_with(folder))
            })
        {
            return Err(Refusal::OutsideSandbox {
                command: sandbox.command(&path),
            }
            .into());
        }
    }
    let candidate = Candidate {
        lineage: Lineage::of(&path),
        path,
    };
    refuse_place(&candidate, places)?;
    refuse_hidden(typed, &candidate, places)?;
    refuse_overlap(&candidate, others)?;

    // The folder itself, or the nearest one above it that exists.
    let mut existing = candidate.path.clone();
    for _ in &missing {
        existing.pop();
    }
    let folder = match open_folder(&existing) {
        Ok(folder) => folder,
        Err(Errno::NOTDIR) => return Err(Refusal::AFile.into()),
        Err(Errno::ACCESS) => return Err(unreadable_folder(&existing).into()),
        Err(errno) => return Err(Error::os("open the folder", errno).into()),
    };
    let stat = Stat::of(&folder).during("read the folder")?;
    let file_system = refuse_file_system(&folder, places)?;
    refuse_people(&existing, &stat, !missing.is_empty())?;
    if rustix::fs::accessat(
        &folder,
        c".",
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    )
    .is_err()
    {
        return Err(Refusal::NotWritable.into());
    }
    let found = if missing.is_empty() {
        contents(folder, file_system.id, &candidate.path)?
    } else {
        Found::New
    };
    Ok(Checked {
        found,
        link_to,
        token: CheckToken {
            path: candidate.path,
            identity: stat.identity(file_system.id),
            missing,
        },
    })
}

/// Checks the folder of `token` again and makes it a sync root: creates it if it is new, for the
/// user alone, and marks it.
///
/// # Errors
///
/// [`CheckError::Changed`] when it is not the folder that was checked, or it now holds something
/// and did not then; [`CheckError::Refused`]; [`CheckError::Root`] and [`CheckError::Failed`] when
/// it cannot be created or marked.
pub fn bind(
    token: &CheckToken,
    found: &Found,
    places: &Places,
    others: &[OtherRoot],
) -> Result<SyncRoot, CheckError> {
    bind_with(token, found, places, others, None)
}

/// As [`bind`], for a folder that is a copy of the sync root `original`, marker included: it gets a
/// marker of its own, so that the two are never taken for one. For when the state database says
/// that the marker is another root's and the user wants this folder all the same. A folder without
/// that marker is bound as usual.
///
/// # Errors
///
/// As for [`bind`]; [`RootProblem::Original`] when the folder is `original` itself, whose marker is
/// then kept.
pub fn bind_copy(
    token: &CheckToken,
    found: &Found,
    places: &Places,
    others: &[OtherRoot],
    original: &RootRecord,
) -> Result<SyncRoot, CheckError> {
    bind_with(token, found, places, others, Some(original))
}

fn bind_with(
    token: &CheckToken,
    found: &Found,
    places: &Places,
    others: &[OtherRoot],
    original: Option<&RootRecord>,
) -> Result<SyncRoot, CheckError> {
    let now = check(&token.path, places, others)?;
    let same_find = std::mem::discriminant(&now.found) == std::mem::discriminant(found);
    if now.token != *token || !same_find {
        return Err(CheckError::Changed(Box::new(now)));
    }
    let mut existing = token.path.clone();
    for _ in &token.missing {
        existing.pop();
    }
    let changed = || Error::Changed(Unexpected::Other);
    let mut folder = open_folder(&existing).map_err(|_| changed())?;
    let stat = Stat::of(&folder).during("read the folder")?;
    if (stat.inode, stat.birth) != (token.identity.inode, token.identity.birth) {
        return Err(changed().into());
    }
    for name in &token.missing {
        rustix::fs::mkdirat(&folder, name.as_os_str(), Mode::RWXU).during("create the folder")?;
        rustix::fs::fsync(&folder).during("write a folder to the disk")?;
        folder = rustix::fs::openat(
            &folder,
            name.as_os_str(),
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .during("open the folder")?;
    }
    // The path has to lead to the folder that was opened, not only to have led to it.
    let there = open_folder(&token.path)
        .and_then(Stat::of)
        .map_err(|_| changed())?;
    let here = Stat::of(&folder).during("read the folder")?;
    if spot(&there) != spot(&here) || there.volume != here.volume {
        return Err(changed().into());
    }
    Ok(SyncRoot::bind(token.path.clone(), folder, original)?)
}

/// The path free of links, the names of it that do not exist, and where a link at its end leads.
fn resolve(path: &Path) -> Result<(PathBuf, Vec<Name>, Option<PathBuf>), CheckError> {
    if !path.is_absolute() {
        return Err(Refusal::NotFullPath.into());
    }
    let usable = |path: &Path| {
        path.to_str().is_some()
            && path.as_os_str().len() <= PATH_MAX
            && path.iter().all(|name| name.len() <= NAME_MAX)
            && !path.as_os_str().as_bytes().contains(&0)
    };
    if !usable(path) {
        return Err(Refusal::UnusablePath.into());
    }
    let mut existing = path.to_owned();
    let mut missing = Vec::new();
    let resolved = loop {
        match std::fs::canonicalize(&existing) {
            Ok(resolved) => break resolved,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // A link to nothing is there, though what it leads to is not.
                if Stat::at(rustix::fs::CWD, &existing).is_ok() {
                    return Err(Error::NotFound.into());
                }
                let Some(Component::Normal(name)) = existing.components().next_back() else {
                    return Err(Refusal::NotFullPath.into());
                };
                missing.push(Name::from_disk(name).map_err(|_| Refusal::UnusablePath)?);
                existing.pop();
            }
            Err(error) => {
                return Err(match Errno::from_io_error(&error) {
                    Some(Errno::NOTDIR) => Refusal::AFile.into(),
                    Some(Errno::ACCESS) => Refusal::NotWritable.into(),
                    _ => Error::io("find the folder", error).into(),
                });
            }
        }
    };
    missing.reverse();
    let is_link = missing.is_empty()
        && std::fs::symlink_metadata(without_end_slash(path))
            .is_ok_and(|found| found.file_type().is_symlink());
    let mut full = resolved;
    full.extend(missing.iter().map(Name::as_os_str));
    if !usable(&full) {
        return Err(Refusal::UnusablePath.into());
    }
    Ok((full.clone(), missing, is_link.then_some(full)))
}

/// `path` without a closing `/`, which would make the system follow a link at its end.
fn without_end_slash(path: &Path) -> PathBuf {
    let mut bytes = path.as_os_str().as_bytes().to_vec();
    while bytes.len() > 1 && bytes.ends_with(b"/") {
        bytes.pop();
    }
    PathBuf::from(OsString::from_vec(bytes))
}

fn refuse_place(candidate: &Candidate, places: &Places) -> Result<(), Refusal> {
    match candidate.relation(&places.home) {
        Relation::Same => return Err(Refusal::Home),
        Relation::Contains => return Err(Refusal::ContainsHome),
        Relation::Inside | Relation::Apart => {}
    }
    // A folder around these holds settings too, which says more to the user.
    if candidate.in_or_at(&places.own) {
        return Err(Refusal::OwnData);
    }
    if candidate.in_or_at(&places.trash) {
        return Err(Refusal::Trash);
    }
    for (folders, refusal) in [
        (&places.keys, Refusal::Keys),
        (&places.settings, Refusal::Settings),
        (&places.programs, Refusal::Programs),
        (&places.trash, Refusal::Trash),
        (&places.own, Refusal::OwnData),
    ] {
        if candidate.touches(folders) {
            return Err(refusal);
        }
    }
    // The trash at the top of another disk.
    if candidate.path.iter().any(|name| {
        Name::from_disk(name)
            .is_ok_and(|name| name.is_system_at_top() && name.as_os_str() != "lost+found")
    }) {
        return Err(Refusal::Trash);
    }
    if candidate.in_or_at(&places.temporary) {
        return Err(Refusal::Temporary);
    }
    Ok(())
}

/// Hidden folders of the home folder, by their names and by where those lead: `~/.mozilla` can be a
/// link to another disk, and `~/.bashrc` one into a folder of dotfiles. The same for each name in
/// the folders of settings.
fn refuse_hidden(typed: &Path, candidate: &Candidate, places: &Places) -> Result<(), CheckError> {
    let home = std::fs::canonicalize(&places.home).unwrap_or_else(|_| places.home.clone());
    let is_hidden = |name: &OsStr| name.as_bytes().starts_with(b".");
    let below_home = |path: &Path| {
        [&places.home, &home]
            .into_iter()
            .find_map(|home| path.strip_prefix(home).ok())
            .and_then(|below| below.iter().next())
            .is_some_and(is_hidden)
    };
    if below_home(typed) || below_home(&candidate.path) {
        return Err(Refusal::Hidden.into());
    }
    let settings = places
        .settings
        .iter()
        .map(|folder| (folder, false, Refusal::Settings));
    for (folder, only_hidden, refusal) in
        std::iter::once((&home, true, Refusal::Hidden)).chain(settings)
    {
        let entries = match std::fs::read_dir(folder) {
            Ok(entries) => entries,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => return Err(Error::io("read a folder of settings", error).into()),
        };
        for entry in entries {
            let entry = entry.during("read a folder of settings")?;
            if only_hidden && !is_hidden(&entry.file_name()) {
                continue;
            }
            let target = target(&entry.path());
            // One that leads to the home folder or above it says nothing about the candidate.
            if home.starts_with(&target) || Lineage::of(&home).holds(&target) {
                continue;
            }
            if candidate.relation(&target) != Relation::Apart {
                return Err(refusal.into());
            }
        }
    }
    Ok(())
}

/// Where a name leads, also when nothing is there now (a disk that is not mounted).
fn target(path: &Path) -> PathBuf {
    if let Ok(target) = std::fs::canonicalize(path) {
        return target;
    }
    let folder = path.parent().unwrap_or(path);
    match std::fs::read_link(path) {
        // `..` in it is taken as written: with nothing there no link on the way can be asked.
        Ok(target) => {
            let mut full = PathBuf::new();
            for part in folder.join(target).components() {
                if part == Component::ParentDir {
                    full.pop();
                } else {
                    full.push(part);
                }
            }
            full
        }
        Err(_) => path.to_owned(),
    }
}

fn refuse_overlap(candidate: &Candidate, others: &[OtherRoot]) -> Result<(), Refusal> {
    for other in others {
        let account = other.account.clone();
        match candidate.relation(&other.path) {
            Relation::Same => return Err(Refusal::AlreadySynced { account }),
            Relation::Inside => return Err(Refusal::InsideOther { account }),
            Relation::Contains => return Err(Refusal::ContainsOther { account }),
            Relation::Apart => {}
        }
    }
    Ok(())
}

fn refuse_file_system(folder: &OwnedFd, places: &Places) -> Result<FileSystem, CheckError> {
    let file_system = FileSystem::of(folder).during("read the file system")?;
    match file_system.kind {
        Kind::Volatile if places.refuse_memory => Err(Refusal::Temporary.into()),
        Kind::Good { .. } | Kind::Volatile => Ok(file_system),
        Kind::Remote => Err(Refusal::Remote(file_system.name.to_owned()).into()),
        Kind::Unsuitable => Err(Refusal::Unsuitable(file_system.name.to_owned()).into()),
    }
}

fn unreadable_folder(path: &Path) -> Refusal {
    let mine = rustix::process::getuid().as_raw();
    match Stat::at(rustix::fs::CWD, path) {
        Ok(stat) if stat.uid != mine => Refusal::NotYours,
        _ => Refusal::NotWritable,
    }
}

fn others_can_write(stat: &Stat, path: &Path, groups: &Groups) -> Result<bool, Error> {
    path.to_str()
        .map_or(Err(Errno::INVAL), |path| {
            groups.others_can_write(stat, path)
        })
        .during("read a folder's permissions")
}

/// Who owns the folder, and who can change it or one above it. `stat` is the folder's own, or, when
/// the folder is `new`, that of the one it will be created in.
fn refuse_people(path: &Path, stat: &Stat, new: bool) -> Result<(), CheckError> {
    let mine = rustix::process::getuid().as_raw();
    if !new && stat.uid != mine {
        return Err(Refusal::NotYours.into());
    }
    let groups = Groups::read();
    if !new && others_can_write(stat, path, &groups)? {
        return Err(Refusal::OthersWrite.into());
    }
    for folder in path.ancestors().skip(usize::from(!new)) {
        let stat = Stat::at(rustix::fs::CWD, folder).during("read a folder")?;
        if stat.uid != mine && !groups.is_root(stat.uid) {
            return Err(Refusal::OthersAbove.into());
        }
        let sticky = stat.mode & 0o1000 != 0 && groups.is_root(stat.uid);
        if !sticky && others_can_write(&stat, folder, &groups)? {
            return Err(Refusal::OthersAbove.into());
        }
    }
    Ok(())
}

fn contents(folder: OwnedFd, fs_id: u64, path: &Path) -> Result<Found, CheckError> {
    let tree = Beneath::new(folder).during("open the folder")?;
    let mut contents = Contents::default();
    let result = scan(
        &Place {
            tree: &tree,
            fs_id,
            outer_len: path.as_os_str().len() + 1,
            is_root: true,
        },
        &RelPath::root(),
        ScanOptions::default(),
        &mut |event| {
            match event {
                ScanEvent::File { .. } => contents.files += 1,
                ScanEvent::Folder { path, .. } if !path.is_root() => contents.folders += 1,
                ScanEvent::Skipped { .. } | ScanEvent::Unreadable { .. } => contents.others += 1,
                ScanEvent::Folder { .. }
                | ScanEvent::FolderEnd { .. }
                | ScanEvent::Again { .. }
                | ScanEvent::NoLonger { .. } => {}
            }
            if contents.files + contents.folders + contents.others < COUNTED {
                ControlFlow::Continue(())
            } else {
                contents.more = true;
                ControlFlow::Break(())
            }
        },
    );
    match result {
        Ok(_) | Err(Error::Stopped) => {}
        Err(error) => return Err(error.into()),
    }
    Ok(if contents == Contents::default() {
        Found::Empty
    } else {
        Found::Holds(contents)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_path_must_be_full() {
        let home = Path::new("/home/u");
        let read = |typed: &str| full_path(OsStr::new(typed), home);
        assert_eq!(read("~/OneDrive"), Ok("/home/u/OneDrive".into()));
        assert_eq!(read("~//etc"), Ok("/home/u/etc".into()));
        assert_eq!(read("~"), Ok("/home/u".into()));
        assert_eq!(read("/data/x"), Ok("/data/x".into()));
        for typed in ["", "OneDrive", "~other/x", "./x"] {
            assert_eq!(read(typed), Err(Refusal::NotFullPath), "{typed:?}");
        }
    }

    #[test]
    fn a_flatpak_reaches_what_the_user_granted() {
        let info = "[Application]\nname=io.github.dogusp.MyDrive\n\n[Context]\nshared=network;\n\
                    filesystems=home;/data;/mnt/a:rw;/mnt/b:ro;xdg-run/x;/new:create;/a\\;b\\sc;\n";
        let sandbox = Sandbox::from_flatpak_info(info).unwrap();
        assert_eq!(
            sandbox.granted,
            ["/data", "/mnt/a", "/new", "/a;b c"].map(PathBuf::from)
        );
        assert_eq!(
            sandbox.command(Path::new("/data/my files")).as_deref(),
            Some("flatpak override --user --filesystem='/data/my files' io.github.dogusp.MyDrive")
        );
        for path in ["/a'b", "/a\\b", "/a:ro", "/a\nb", "/run/user/1000/doc/x"] {
            assert_eq!(sandbox.command(Path::new(path)), None, "{path:?}");
        }
        assert_eq!(Sandbox::from_flatpak_info(""), None);
    }
}
