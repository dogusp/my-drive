//! Whether a unit file is one only the system can change: the file systemd names must lie in one
//! of the system's unit folders, and every folder, symbolic link and file on the way to it, from
//! `/` on, must belong to a trusted owner (root) and be writable by nobody else (ARCHITECTURE §4).
//!
//! The walk follows symbolic links itself, one component at a time, so a link is judged like
//! any other step: NixOS's `/etc/systemd/user/…` links into the root-owned, read-only
//! `/nix/store` pass, a link into the user's home does not. Nothing here is a race: an object
//! that belongs to root and that no one else may write cannot be changed by the user between the
//! check and its use.
//!
//! Reading goes through [`Fs`], so every failure (`EACCES`, `ENOENT`, a loop) can be tested
//! without root; [`RealFs`] is the file system itself. Its calls block, so the caller runs the
//! walk in `spawn_blocking`.

use std::{
    collections::VecDeque,
    io,
    os::unix::fs::{FileTypeExt as _, MetadataExt as _},
    path::{Component, Path, PathBuf},
};

/// The folders a user unit may be loaded from that only root can change, as systemd searches
/// them (`systemd.unit(5)`, "User Unit Search Path"), in that order. The user's own folders
/// (`~/.config/systemd/user`, `$XDG_RUNTIME_DIR/systemd/…`) and the generator folders are not
/// among them.
pub const SYSTEM_UNIT_FOLDERS: [&str; 3] = [
    "/etc/systemd/user",
    "/usr/local/lib/systemd/user",
    "/usr/lib/systemd/user",
];

/// How many symbolic links one path may pass through, as the kernel's own limit (`ELOOP` after
/// 40).
const MAX_LINKS: usize = 40;

/// The permission bits that let the group or everyone else write.
const WRITABLE_BY_OTHERS: u32 = 0o022;

/// The sticky bit: in a folder that has it, only an entry's owner (or root) may remove or rename
/// the entry, whoever else may write to the folder.
const STICKY: u32 = 0o1000;

/// Where unit files may come from and who may own them.
///
/// [`UnitFiles::system`] is the rule of every installed program: the folders of
/// [`SYSTEM_UNIT_FOLDERS`], owned by root. `UnitFiles::trusting` (feature `test-support`) makes
/// another, for tests that cannot write as root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitFiles {
    folders: Vec<PathBuf>,
    owners: Vec<u32>,
}

impl UnitFiles {
    /// The system's unit folders ([`SYSTEM_UNIT_FOLDERS`]), everything on the way owned by root.
    #[must_use]
    pub fn system() -> Self {
        Self {
            folders: SYSTEM_UNIT_FOLDERS.iter().map(PathBuf::from).collect(),
            owners: vec![0],
        }
    }

    /// Unit files in `folders`, everything on the way owned by one of `owners`. For tests only
    /// (the `test-support` feature, enabled from dev-dependencies): the window and the CLI use
    /// [`UnitFiles::system`].
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn trusting(
        folders: impl IntoIterator<Item = PathBuf>,
        owners: impl IntoIterator<Item = u32>,
    ) -> Self {
        Self {
            folders: folders.into_iter().collect(),
            owners: owners.into_iter().collect(),
        }
    }

    /// The folders unit files may be in.
    #[must_use]
    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }

    /// The user ids that may own the files and the folders on their way.
    #[must_use]
    pub fn owners(&self) -> &[u32] {
        &self.owners
    }
}

/// Why a unit file is not one only the system can change.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum FileDistrust {
    /// The path is not absolute, or has `.`, `..` or empty components: systemd never names a
    /// unit file that way.
    #[error("the path is not absolute and normal")]
    NotNormal,
    /// The path is not inside one of the trusted folders.
    #[error("the file is outside the system's unit folders")]
    OutsideFolders,
    /// A step of the path could not be read (`ENOENT`, `EACCES`…).
    #[error("{at} cannot be read ({kind})")]
    Unreadable {
        /// The step that failed.
        at: PathBuf,
        /// What the system said.
        kind: io::ErrorKind,
    },
    /// A step of the path belongs to a user that is not trusted.
    #[error("{at} belongs to user {uid}")]
    WrongOwner {
        /// The step.
        at: PathBuf,
        /// Its owner.
        uid: u32,
    },
    /// A step of the path may be written by its group or by everyone.
    #[error("{at} can be changed by others (mode {mode:o})")]
    WritableByOthers {
        /// The step.
        at: PathBuf,
        /// Its permission bits.
        mode: u32,
    },
    /// A step before the last is neither a folder nor a symbolic link.
    #[error("{at} is not a folder")]
    NotAFolder {
        /// The step.
        at: PathBuf,
    },
    /// The path ends in something other than a regular file.
    #[error("{at} is not a regular file")]
    NotAFile {
        /// The step.
        at: PathBuf,
    },
    /// The path passes through more than 40 symbolic links.
    #[error("too many symbolic links")]
    TooManyLinks,
}

/// What [`Fs::lstat`] says of one step, without following it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Meta {
    pub(crate) kind: Kind,
    pub(crate) uid: u32,
    /// The permission bits (`st_mode & 0o7777`).
    pub(crate) mode: u32,
}

/// The kinds of file system object the walk tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Folder,
    Link,
    /// A device, a socket or a FIFO.
    Other,
}

/// The file system as the walk reads it.
pub(crate) trait Fs {
    /// `lstat(2)`: the object at `path` itself, a symbolic link not followed.
    fn lstat(&self, path: &Path) -> io::Result<Meta>;
    /// `readlink(2)`.
    fn read_link(&self, path: &Path) -> io::Result<PathBuf>;
}

/// The real file system. Its calls block.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RealFs;

impl Fs for RealFs {
    fn lstat(&self, path: &Path) -> io::Result<Meta> {
        let metadata = std::fs::symlink_metadata(path)?;
        let file_type = metadata.file_type();
        let kind = if file_type.is_symlink() {
            Kind::Link
        } else if file_type.is_dir() {
            Kind::Folder
        } else if file_type.is_file() {
            Kind::File
        } else {
            debug_assert!(
                file_type.is_block_device()
                    || file_type.is_char_device()
                    || file_type.is_fifo()
                    || file_type.is_socket()
            );
            Kind::Other
        };
        Ok(Meta {
            kind,
            uid: metadata.uid(),
            mode: metadata.mode() & 0o7777,
        })
    }

    fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::read_link(path)
    }
}

/// Checks that `path`, as systemd names it, is a unit file only the owners `rules` trusts can
/// change.
///
/// # Errors
///
/// The first [`FileDistrust`] found, walking from `/`.
pub(crate) fn check_unit_file(
    fs: &impl Fs,
    rules: &UnitFiles,
    path: &str,
) -> Result<(), FileDistrust> {
    let named = normal_absolute(path).ok_or(FileDistrust::NotNormal)?;
    let inside = rules.folders.iter().any(|folder| {
        named
            .strip_prefix(folder)
            .is_ok_and(|rest| rest.components().next().is_some())
    });
    if !inside {
        return Err(FileDistrust::OutsideFolders);
    }
    walk(fs, rules, &named)
}

/// `path` as a [`PathBuf`] when it is absolute and every component is a plain name: no `.`,
/// `..` or empty component, no trailing `/`. `None` otherwise.
fn normal_absolute(path: &str) -> Option<PathBuf> {
    let rest = path.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    let plain = rest
        .split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..");
    plain.then(|| PathBuf::from(path))
}

/// Walks `path` from `/`, following symbolic links, and judges every step. The walk must end
/// on a regular file it judged: a last link whose target is `/`, `.`, `..` or `x/..` ends on a
/// folder, which is refused.
fn walk(fs: &impl Fs, rules: &UnitFiles, path: &Path) -> Result<(), FileDistrust> {
    let root = PathBuf::from("/");
    judge(rules, &root, fs.lstat(&root), Kind::Folder)?;
    let mut current = root.clone();
    let mut pending: VecDeque<PathBuf> = names(path).collect();
    let mut links = 0_usize;
    // Set only by the judgement of a regular file as the very last step.
    let mut ended_on_a_file = false;
    while let Some(name) = pending.pop_front() {
        ended_on_a_file = false;
        if name.as_os_str() == ".." {
            // Only from a link's target. Every folder `current` passed through, from `/`, was
            // judged on the way in, so its parent was too.
            current.pop();
            continue;
        }
        let at = current.join(&name);
        let last = pending.is_empty();
        let meta = fs.lstat(&at);
        let kind = meta.as_ref().map_or(Kind::Other, |meta| meta.kind);
        match kind {
            Kind::Link => {
                judge(rules, &at, meta, Kind::Link)?;
                links += 1;
                if links > MAX_LINKS {
                    return Err(FileDistrust::TooManyLinks);
                }
                let target = fs
                    .read_link(&at)
                    .map_err(|error| FileDistrust::Unreadable {
                        at: at.clone(),
                        kind: error.kind(),
                    })?;
                if target.is_absolute() {
                    current.clone_from(&root);
                }
                // The target's components come first, then what was left of the path.
                for component in target.components().rev() {
                    match component {
                        Component::Normal(part) => pending.push_front(PathBuf::from(part)),
                        Component::ParentDir => pending.push_front(PathBuf::from("..")),
                        Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
                    }
                }
            }
            _ if last => {
                judge(rules, &at, meta, Kind::File)?;
                ended_on_a_file = true;
            }
            _ => {
                judge(rules, &at, meta, Kind::Folder)?;
                current = at;
            }
        }
    }
    if ended_on_a_file {
        Ok(())
    } else {
        Err(FileDistrust::NotAFile { at: current })
    }
}

/// The plain names of an absolute path, without its root.
fn names(path: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    path.components().filter_map(|component| match component {
        Component::Normal(part) => Some(PathBuf::from(part)),
        _ => None,
    })
}

/// Judges one step: it could be read, is of the kind `expected`, belongs to a trusted owner and
/// is writable by no one else. A symbolic link's own permission bits mean nothing, so only its
/// owner is judged. A folder others may write to passes when it is sticky (as `/tmp`, or
/// NixOS's `/nix/store`): others may add entries there but not replace or rename one of a
/// trusted owner, and the next step is judged by its own owner.
fn judge(
    rules: &UnitFiles,
    at: &Path,
    meta: io::Result<Meta>,
    expected: Kind,
) -> Result<(), FileDistrust> {
    let meta = meta.map_err(|error| FileDistrust::Unreadable {
        at: at.to_path_buf(),
        kind: error.kind(),
    })?;
    match (expected, meta.kind) {
        (Kind::Folder, Kind::Folder) | (Kind::File, Kind::File) | (Kind::Link, Kind::Link) => {}
        (Kind::File, _) => {
            return Err(FileDistrust::NotAFile {
                at: at.to_path_buf(),
            });
        }
        _ => {
            return Err(FileDistrust::NotAFolder {
                at: at.to_path_buf(),
            });
        }
    }
    if !rules.owners.contains(&meta.uid) {
        return Err(FileDistrust::WrongOwner {
            at: at.to_path_buf(),
            uid: meta.uid,
        });
    }
    let sticky_folder = meta.kind == Kind::Folder && meta.mode & STICKY != 0;
    if meta.kind != Kind::Link && !sticky_folder && meta.mode & WRITABLE_BY_OTHERS != 0 {
        return Err(FileDistrust::WritableByOthers {
            at: at.to_path_buf(),
            mode: meta.mode,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use proptest::prelude::*;

    use super::*;

    /// A file system in memory: every object by its full path.
    #[derive(Debug, Default, Clone)]
    struct FakeFs {
        objects: HashMap<PathBuf, Object>,
    }

    #[derive(Debug, Clone)]
    enum Object {
        Present(Meta, Option<PathBuf>),
        Failing(io::ErrorKind),
    }

    const ROOT: u32 = 0;
    const USER: u32 = 1000;

    impl FakeFs {
        /// `/`, `/usr`, `/usr/lib`, `/usr/lib/systemd`, `/usr/lib/systemd/user`, `/etc`… as on a
        /// real system, and the packaged unit file.
        fn system() -> Self {
            let mut fs = Self::default();
            for folder in [
                "/",
                "/usr",
                "/usr/lib",
                "/usr/lib/systemd",
                "/usr/lib/systemd/user",
                "/usr/local",
                "/usr/local/lib",
                "/usr/local/lib/systemd",
                "/usr/local/lib/systemd/user",
                "/etc",
                "/etc/systemd",
                "/etc/systemd/user",
                "/home",
            ] {
                fs.folder(folder, ROOT, 0o755);
            }
            fs.folder("/home/user", USER, 0o700);
            fs.file("/usr/lib/systemd/user/my-drived.service", ROOT, 0o644);
            fs
        }

        fn folder(&mut self, path: &str, uid: u32, mode: u32) -> &mut Self {
            self.put(path, Kind::Folder, uid, mode, None)
        }

        fn file(&mut self, path: &str, uid: u32, mode: u32) -> &mut Self {
            self.put(path, Kind::File, uid, mode, None)
        }

        fn link(&mut self, path: &str, uid: u32, target: &str) -> &mut Self {
            self.put(path, Kind::Link, uid, 0o777, Some(PathBuf::from(target)))
        }

        fn failing(&mut self, path: &str, kind: io::ErrorKind) -> &mut Self {
            self.objects
                .insert(PathBuf::from(path), Object::Failing(kind));
            self
        }

        fn put(
            &mut self,
            path: &str,
            kind: Kind,
            uid: u32,
            mode: u32,
            target: Option<PathBuf>,
        ) -> &mut Self {
            self.objects.insert(
                PathBuf::from(path),
                Object::Present(Meta { kind, uid, mode }, target),
            );
            self
        }
    }

    impl Fs for FakeFs {
        fn lstat(&self, path: &Path) -> io::Result<Meta> {
            match self.objects.get(path) {
                Some(Object::Present(meta, _)) => Ok(*meta),
                Some(Object::Failing(kind)) => Err((*kind).into()),
                None => Err(io::ErrorKind::NotFound.into()),
            }
        }

        fn read_link(&self, path: &Path) -> io::Result<PathBuf> {
            match self.objects.get(path) {
                Some(Object::Present(_, Some(target))) => Ok(target.clone()),
                Some(Object::Failing(kind)) => Err((*kind).into()),
                _ => Err(io::ErrorKind::InvalidInput.into()),
            }
        }
    }

    fn check(fs: &FakeFs, path: &str) -> Result<(), FileDistrust> {
        check_unit_file(fs, &UnitFiles::system(), path)
    }

    #[test]
    fn the_packaged_unit_file_is_trusted_in_each_system_folder() {
        let mut fs = FakeFs::system();
        fs.file("/etc/systemd/user/my-drived.service", ROOT, 0o644)
            .file("/usr/local/lib/systemd/user/my-drived.service", ROOT, 0o444);
        for path in SYSTEM_UNIT_FOLDERS {
            assert_eq!(check(&fs, &format!("{path}/my-drived.service")), Ok(()));
        }
        // A drop-in in its own folder below one of them.
        fs.folder("/etc/systemd/user/my-drived.service.d", ROOT, 0o755)
            .file(
                "/etc/systemd/user/my-drived.service.d/10-local.conf",
                ROOT,
                0o644,
            );
        assert_eq!(
            check(&fs, "/etc/systemd/user/my-drived.service.d/10-local.conf"),
            Ok(())
        );
    }

    #[test]
    fn a_file_outside_the_system_folders_is_refused() {
        let mut fs = FakeFs::system();
        fs.folder("/home/user/.config", USER, 0o755)
            .file("/home/user/.config/my-drived.service", ROOT, 0o644)
            .folder("/run", ROOT, 0o755)
            .file("/run/my-drived.service", ROOT, 0o644);
        for path in [
            "/home/user/.config/my-drived.service",
            "/run/my-drived.service",
            // A sibling folder that shares the prefix.
            "/usr/lib/systemd/user2/my-drived.service",
            // The folder itself is not a file in it.
            "/usr/lib/systemd/user",
        ] {
            assert_eq!(
                check(&fs, path),
                Err(FileDistrust::OutsideFolders),
                "{path}"
            );
        }
    }

    #[test]
    fn a_path_that_is_not_absolute_and_normal_is_refused() {
        let fs = FakeFs::system();
        for path in [
            "",
            "/",
            "my-drived.service",
            "usr/lib/systemd/user/my-drived.service",
            "/usr/lib/systemd/user/../../../../home/user/x.service",
            "/usr/lib/systemd/user/./my-drived.service",
            "/usr/lib/systemd/user//my-drived.service",
            "/usr/lib/systemd/user/my-drived.service/",
        ] {
            assert_eq!(check(&fs, path), Err(FileDistrust::NotNormal), "{path:?}");
        }
    }

    #[test]
    fn a_file_not_owned_by_root_is_refused() {
        let mut fs = FakeFs::system();
        fs.file("/etc/systemd/user/my-drived.service", USER, 0o644);
        assert_eq!(
            check(&fs, "/etc/systemd/user/my-drived.service"),
            Err(FileDistrust::WrongOwner {
                at: PathBuf::from("/etc/systemd/user/my-drived.service"),
                uid: USER
            })
        );
    }

    #[test]
    fn a_folder_on_the_way_not_owned_by_root_is_refused() {
        let mut fs = FakeFs::system();
        fs.folder("/etc/systemd/user/my-drived.service.d", USER, 0o755)
            .file(
                "/etc/systemd/user/my-drived.service.d/override.conf",
                ROOT,
                0o644,
            );
        assert!(matches!(
            check(&fs, "/etc/systemd/user/my-drived.service.d/override.conf"),
            Err(FileDistrust::WrongOwner { uid: USER, .. })
        ));
        // Higher up too: `/usr` itself.
        let mut fs = FakeFs::system();
        fs.folder("/usr", USER, 0o755);
        assert_eq!(
            check(&fs, "/usr/lib/systemd/user/my-drived.service"),
            Err(FileDistrust::WrongOwner {
                at: PathBuf::from("/usr"),
                uid: USER
            })
        );
    }

    #[test]
    fn anything_others_may_write_is_refused() {
        for (path, mode) in [
            ("/usr/lib/systemd/user/my-drived.service", 0o664),
            ("/usr/lib/systemd/user/my-drived.service", 0o646),
            ("/usr/lib/systemd/user", 0o775),
            ("/usr/lib/systemd/user", 0o777),
            ("/", 0o757),
            // The sticky bit means nothing on a file.
            ("/usr/lib/systemd/user/my-drived.service", 0o1666),
        ] {
            let mut fs = FakeFs::system();
            let kind = if path.ends_with(".service") {
                Kind::File
            } else {
                Kind::Folder
            };
            fs.put(path, kind, ROOT, mode, None);
            assert_eq!(
                check(&fs, "/usr/lib/systemd/user/my-drived.service"),
                Err(FileDistrust::WritableByOthers {
                    at: PathBuf::from(path),
                    mode
                }),
                "{path} {mode:o}"
            );
        }
        // Read-only and executable bits for others are fine.
        let mut fs = FakeFs::system();
        fs.file("/usr/lib/systemd/user/my-drived.service", ROOT, 0o755);
        assert_eq!(
            check(&fs, "/usr/lib/systemd/user/my-drived.service"),
            Ok(())
        );
    }

    /// In a sticky folder others may add entries but not replace root's: root's file passes,
    /// one another user put there does not.
    #[test]
    fn a_sticky_folder_others_may_write_passes_only_for_roots_entries() {
        let mut fs = FakeFs::system();
        fs.folder("/usr/lib/systemd/user", ROOT, 0o1777);
        assert_eq!(
            check(&fs, "/usr/lib/systemd/user/my-drived.service"),
            Ok(())
        );
        fs.file("/usr/lib/systemd/user/my-drived.service", USER, 0o644);
        assert!(matches!(
            check(&fs, "/usr/lib/systemd/user/my-drived.service"),
            Err(FileDistrust::WrongOwner { uid: USER, .. })
        ));
    }

    #[test]
    fn every_failure_to_read_is_refused() {
        for kind in [
            io::ErrorKind::NotFound,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Other,
        ] {
            for at in [
                "/",
                "/usr/lib",
                "/usr/lib/systemd/user",
                "/usr/lib/systemd/user/my-drived.service",
            ] {
                let mut fs = FakeFs::system();
                fs.failing(at, kind);
                assert_eq!(
                    check(&fs, "/usr/lib/systemd/user/my-drived.service"),
                    Err(FileDistrust::Unreadable {
                        at: PathBuf::from(at),
                        kind
                    }),
                    "{at} {kind:?}"
                );
            }
        }
        // A file that is not there.
        assert!(matches!(
            check(&FakeFs::system(), "/etc/systemd/user/my-drived.service"),
            Err(FileDistrust::Unreadable {
                kind: io::ErrorKind::NotFound,
                ..
            })
        ));
    }

    #[test]
    fn the_unit_must_be_a_regular_file_reached_through_folders() {
        let mut fs = FakeFs::system();
        fs.folder("/usr/lib/systemd/user/my-drived.service", ROOT, 0o755);
        assert!(matches!(
            check(&fs, "/usr/lib/systemd/user/my-drived.service"),
            Err(FileDistrust::NotAFile { .. })
        ));
        let mut fs = FakeFs::system();
        fs.put(
            "/usr/lib/systemd/user/my-drived.service",
            Kind::Other,
            ROOT,
            0o644,
            None,
        );
        assert!(matches!(
            check(&fs, "/usr/lib/systemd/user/my-drived.service"),
            Err(FileDistrust::NotAFile { .. })
        ));
        let mut fs = FakeFs::system();
        fs.file("/usr/lib/systemd/user/my-drived.service.d", ROOT, 0o644);
        assert!(matches!(
            check(&fs, "/usr/lib/systemd/user/my-drived.service.d/x.conf"),
            Err(FileDistrust::NotAFolder { .. })
        ));
    }

    /// A last link whose target leaves the walk on a folder (root's own, so every step passes)
    /// is not a unit file.
    #[test]
    fn a_link_that_ends_on_a_folder_is_refused() {
        for (target, folder) in [
            ("/", "/"),
            (".", "/etc/systemd/user"),
            ("..", "/etc/systemd"),
            ("../..", "/etc"),
            ("x/..", "/etc/systemd/user"),
            ("/usr/lib/systemd/user", "/usr/lib/systemd/user"),
            ("/usr/lib/systemd/user/", "/usr/lib/systemd/user"),
        ] {
            let mut fs = FakeFs::system();
            fs.folder("/etc/systemd/user/x", ROOT, 0o755).link(
                "/etc/systemd/user/my-drived.service",
                ROOT,
                target,
            );
            assert_eq!(
                check(&fs, "/etc/systemd/user/my-drived.service"),
                Err(FileDistrust::NotAFile {
                    at: PathBuf::from(folder)
                }),
                "{target}"
            );
        }
        // A link to a link to `/`.
        let mut fs = FakeFs::system();
        fs.link("/etc/systemd/user/a", ROOT, "/").link(
            "/etc/systemd/user/my-drived.service",
            ROOT,
            "a",
        );
        assert_eq!(
            check(&fs, "/etc/systemd/user/my-drived.service"),
            Err(FileDistrust::NotAFile {
                at: PathBuf::from("/")
            })
        );
    }

    /// NixOS: `/etc/systemd/user/my-drived.service` links into the root-owned store.
    #[test]
    fn links_owned_by_root_into_root_owned_folders_are_followed() {
        let mut fs = FakeFs::system();
        fs.folder("/nix", ROOT, 0o755)
            .folder("/nix/store", ROOT, 0o1775)
            .folder("/nix/store/abc-unit", ROOT, 0o555)
            .file("/nix/store/abc-unit/my-drived.service", ROOT, 0o444)
            .folder("/etc/static", ROOT, 0o755)
            .link("/etc/static/systemd", ROOT, "/nix/store/abc-unit")
            .link(
                "/etc/systemd/user/my-drived.service",
                ROOT,
                "../../static/systemd/my-drived.service",
            );
        // `/nix/store` is writable by the `nixbld` group, and sticky.
        assert_eq!(check(&fs, "/etc/systemd/user/my-drived.service"), Ok(()));
        // Without the sticky bit a build user could replace the unit's folder.
        fs.folder("/nix/store", ROOT, 0o775);
        assert_eq!(
            check(&fs, "/etc/systemd/user/my-drived.service"),
            Err(FileDistrust::WritableByOthers {
                at: PathBuf::from("/nix/store"),
                mode: 0o775
            })
        );
    }

    #[test]
    fn a_link_into_the_users_files_is_refused() {
        let mut fs = FakeFs::system();
        fs.file("/home/user/evil.service", USER, 0o644).link(
            "/etc/systemd/user/my-drived.service",
            ROOT,
            "/home/user/evil.service",
        );
        assert_eq!(
            check(&fs, "/etc/systemd/user/my-drived.service"),
            Err(FileDistrust::WrongOwner {
                at: PathBuf::from("/home/user"),
                uid: USER
            })
        );
        // A link the user owns, even pointing at the real file.
        let mut fs = FakeFs::system();
        fs.link(
            "/etc/systemd/user/my-drived.service",
            USER,
            "/usr/lib/systemd/user/my-drived.service",
        );
        assert!(matches!(
            check(&fs, "/etc/systemd/user/my-drived.service"),
            Err(FileDistrust::WrongOwner { uid: USER, .. })
        ));
    }

    #[test]
    fn a_link_loop_ends() {
        let mut fs = FakeFs::system();
        fs.link("/etc/systemd/user/a", ROOT, "b")
            .link("/etc/systemd/user/b", ROOT, "a");
        assert_eq!(
            check(&fs, "/etc/systemd/user/a"),
            Err(FileDistrust::TooManyLinks)
        );
        let mut fs = FakeFs::system();
        fs.failing("/etc/systemd/user/a", io::ErrorKind::PermissionDenied);
        assert!(matches!(
            check(&fs, "/etc/systemd/user/a"),
            Err(FileDistrust::Unreadable { .. })
        ));
    }

    #[test]
    fn the_real_file_system_is_read_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("unit.service");
        std::fs::write(&file, "[Service]\n").unwrap();
        let meta = RealFs.lstat(&file).unwrap();
        assert_eq!(meta.kind, Kind::File);
        assert_eq!(meta.uid, rustix::process::geteuid().as_raw());
        let link = dir.path().join("link");
        std::os::unix::fs::symlink("unit.service", &link).unwrap();
        assert_eq!(RealFs.lstat(&link).unwrap().kind, Kind::Link);
        assert_eq!(
            RealFs.read_link(&link).unwrap(),
            PathBuf::from("unit.service")
        );
        assert_eq!(RealFs.lstat(dir.path()).unwrap().kind, Kind::Folder);
        assert_eq!(
            RealFs
                .lstat(&dir.path().join("missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        assert_eq!(
            RealFs.lstat(Path::new("/dev/null")).unwrap().kind,
            Kind::Other
        );
    }

    proptest! {
        /// Whatever path systemd names, the walk ends, and it accepts only a normal path inside
        /// a trusted folder.
        #[test]
        fn any_path_is_judged_without_panicking(path in "(/|[a-z.]{0,4}){0,12}") {
            let fs = FakeFs::system();
            if check(&fs, &path).is_ok() {
                prop_assert!(path.starts_with("/usr/lib/systemd/user/"));
                prop_assert!(!path.contains("/./") && !path.contains("/../"));
            }
        }

        /// Whatever links the folders hold, the walk ends; and since none of these links can
        /// reach a regular file (only folders and other links), it never passes.
        #[test]
        fn any_links_end_and_never_pass_on_a_folder(
            targets in proptest::collection::vec("(/|\\.\\./|\\./|[ab]/?){0,6}", 1..6)
        ) {
            let mut fs = FakeFs::system();
            let names = ["a", "b", "c", "d", "e", "f"];
            for (name, target) in names.iter().zip(&targets) {
                fs.link(&format!("/etc/systemd/user/{name}"), ROOT, target);
            }
            prop_assert!(check(&fs, "/etc/systemd/user/a").is_err());
        }
    }
}
