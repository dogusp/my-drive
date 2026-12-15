//! The window's cache folder, `$XDG_CACHE_HOME/my-drive` (`~/.cache/my-drive` by default),
//! where Qt keeps what it caches (`QStandardPaths`' cache location for an application named
//! `my-drive`). Qt makes it readable by everyone (0755) and would follow a symbolic link put in
//! its place; the window makes it first, private (0700), and refuses one that is a link or
//! another user's. Qt's caches that are read back are off anyway (`bridge::disk_caches`); this
//! keeps whatever else Qt writes there to the user.

use std::{io, path::Path, path::PathBuf};

use crate::private_folder;

/// The folder's name inside the cache home: the application's name, as Qt names it.
pub const FOLDER: &str = private_folder::NAME;

/// Why the cache folder is not private.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Neither `XDG_CACHE_HOME` nor `HOME` is set to an absolute path (a relative one is
    /// ignored, as the XDG base directory rules say).
    #[error("there is no cache folder: neither XDG_CACHE_HOME nor HOME is an absolute path")]
    NoHome,
    /// The folder could not be made or opened.
    #[error("cannot make the cache folder {path} private")]
    Io {
        /// The folder.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: io::Error,
    },
    /// Something other than a folder of the user's own is in its place: a symbolic link, a file,
    /// or another user's folder. It is left as it is.
    #[error("the cache folder {path} is not a folder of the user's own; it is left as it is")]
    NotOurs {
        /// The folder.
        path: PathBuf,
    },
}

impl From<private_folder::Error> for Error {
    fn from(error: private_folder::Error) -> Self {
        match error {
            private_folder::Error::Io { path, source } => Self::Io { path, source },
            // `make` never refuses for this (it makes the folder private); were it to, the folder
            // is not as the user's alone should be.
            private_folder::Error::NotOurs { path }
            | private_folder::Error::OthersMayWrite { path } => Self::NotOurs { path },
        }
    }
}

/// The cache home: `$XDG_CACHE_HOME` when it is absolute, `$HOME/.cache` otherwise (the XDG
/// base directory rules).
#[must_use]
pub fn home() -> Option<PathBuf> {
    private_folder::base("XDG_CACHE_HOME", ".cache")
}

/// Makes the window's cache folder in the cache [`home`] private; see [`make_private`].
///
/// # Errors
///
/// As [`make_private`], and [`Error::NoHome`] without a cache home.
pub fn prepare() -> Result<PathBuf, Error> {
    let home = home().ok_or(Error::NoHome)?;
    make_private(&home)
}

/// Makes `home/my-drive` a private folder (0700): creates it so, or, when it exists, changes
/// its mode through a descriptor opened without following a symbolic link, after checking it is
/// the user's. Creates `home` itself if needed, private too, as the XDG base directory rules
/// ask, and leaves it as it is when it exists. Returns the folder.
///
/// # Errors
///
/// [`Error::NotOurs`] when a symbolic link, a file or another user's folder is in its place;
/// [`Error::Io`] when it cannot be made or changed.
pub fn make_private(home: &Path) -> Result<PathBuf, Error> {
    let (path, _folder) = private_folder::make(home)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    #[test]
    fn a_new_folder_is_private_and_so_is_a_missing_cache_home() {
        let home = tempfile::tempdir().unwrap();
        let cache = home.path().join("missing").join("cache");
        let folder = make_private(&cache).unwrap();
        assert_eq!(folder, cache.join(FOLDER));
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&cache), 0o700);
        assert_eq!(mode(&home.path().join("missing")), 0o700);
    }

    #[test]
    fn an_existing_cache_home_is_left_as_it_is() {
        let home = tempfile::tempdir().unwrap();
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        make_private(home.path()).unwrap();
        assert_eq!(mode(home.path()), 0o755);
    }

    #[test]
    fn a_folder_open_to_everyone_is_made_private() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(FOLDER);
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        make_private(home.path()).unwrap();
        assert_eq!(mode(&folder), 0o700);
        // Already private: nothing to change.
        make_private(home.path()).unwrap();
        assert_eq!(mode(&folder), 0o700);
    }

    #[test]
    fn a_symbolic_link_in_its_place_is_refused_and_not_followed() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = home.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.path().join(FOLDER)).unwrap();
        assert!(matches!(
            make_private(home.path()),
            Err(Error::NotOurs { .. })
        ));
        assert_eq!(mode(&elsewhere), 0o755);
    }

    #[test]
    fn a_file_in_its_place_is_refused() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(FOLDER), "").unwrap();
        assert!(matches!(
            make_private(home.path()),
            Err(Error::NotOurs { .. })
        ));
    }
}
