//! Opening a folder in the user's file manager, and showing a file in its folder (ARCHITECTURE
//! §8).
//!
//! 1. **The OpenURI portal**, `OpenFile` for a folder and `OpenDirectory` to show something in its
//!    folder. It is given an open file, not a path, so what is shown is what the caller opened
//!    inside the sync root, whatever was renamed or linked since.
//! 2. **`org.freedesktop.FileManager1`**, the file managers' own standard, where no portal can do
//!    it; never in the Flatpak, never after the user closed the portal's chooser, and never when
//!    the portal took the request without answering (a window may still come).
//!
//! The portal refuses some open files (xdg-desktop-portal 1.22, `xdp_app_info_get_path_for_fd` and
//! `handle_open_in_thread_func`): one opened with `O_PATH` and `O_NOFOLLOW`, and, from the Flatpak,
//! any it could write to, which an `O_PATH` one counts as when the user may write there. So what
//! the caller opened is opened again for reading only, through its descriptor, not its path.
//!
//! Only folders are opened. A file is shown, never opened: opening it could run it.

use std::{
    fmt::Write as _,
    fs::File,
    io,
    os::{
        fd::{AsRawFd as _, OwnedFd},
        unix::{ffi::OsStrExt as _, fs::MetadataExt as _},
    },
    path::{Path, PathBuf},
    time::Duration,
};

use zbus::{Connection, Fd, Variant};

use crate::{
    ActivationToken, PortalFailure, Surroundings, Unavailable,
    bus::Service,
    portal::{Options, Portal, PortalOutcome},
};

/// The longest one call may take, by default.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the portal may take to answer a request it accepted, by default: the user may be
/// choosing a file manager.
pub const PORTAL_TIMEOUT: Duration = Duration::from_secs(60);

const OPEN_URI_INTERFACE: &str = "org.freedesktop.portal.OpenURI";

/// What showed it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShownBy {
    /// The OpenURI portal.
    Portal,
    /// The file manager, asked directly.
    FileManager,
}

/// Why nothing was shown.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NotShown {
    /// Only folders are opened, and this is something else.
    #[error("this is not a folder")]
    NotAFolder,
    /// The open file could not be examined, or it was deleted meanwhile.
    #[error("the file or folder could not be found again")]
    Gone(#[source] io::Error),
    /// The folder may not be read.
    #[error("the folder cannot be read")]
    Unreadable(#[source] io::Error),
    /// The user closed the chooser the portal showed. Nothing else is tried.
    #[error("the desktop's chooser was closed")]
    Cancelled,
    /// The portal accepted the request but did not answer within its time; nothing else is tried.
    #[error("the desktop did not answer in time")]
    PortalTimedOut,
    /// Neither the portal nor the file manager could do it. `file_manager` is `None` in the
    /// Flatpak, where only the portal is asked.
    #[error("no file manager could be opened")]
    Failed {
        /// Why the portal could not.
        portal: PortalFailure,
        /// Why the file manager could not, when it was asked.
        file_manager: Option<Unavailable>,
    },
}

/// The user's file manager.
#[derive(Debug, Clone)]
pub struct FileManager {
    portal: Portal,
    direct: Option<Service>,
}

impl FileManager {
    /// A file manager reached over `session`, the session bus.
    #[must_use]
    pub fn new(session: Connection, surroundings: Surroundings) -> Self {
        let direct = Service {
            connection: session.clone(),
            name: "org.freedesktop.FileManager1",
            path: "/org/freedesktop/FileManager1",
            interface: "org.freedesktop.FileManager1",
            timeout: CALL_TIMEOUT,
        };
        Self {
            portal: Portal {
                connection: session,
                call_timeout: CALL_TIMEOUT,
                response_timeout: PORTAL_TIMEOUT,
            },
            direct: (surroundings == Surroundings::Native).then_some(direct),
        }
    }

    /// Changes how long one call may take, and how long the portal may take to answer a request
    /// it accepted.
    #[must_use]
    pub fn with_timeouts(mut self, call: Duration, response: Duration) -> Self {
        self.portal.call_timeout = call;
        self.portal.response_timeout = response;
        if let Some(direct) = &mut self.direct {
            direct.timeout = call;
        }
        self
    }

    /// Opens `folder`, an open folder (`O_PATH` is enough), in the file manager. With `token`,
    /// the file manager may take the focus.
    ///
    /// # Errors
    ///
    /// [`NotShown`] when no file manager was asked, with the reasons.
    pub async fn open_folder(
        &self,
        folder: OwnedFd,
        token: Option<&ActivationToken>,
    ) -> Result<ShownBy, NotShown> {
        let folder = File::from(folder);
        if !folder.metadata().map_err(NotShown::Gone)?.is_dir() {
            return Err(NotShown::NotAFolder);
        }
        let folder = reopen(folder).await.map_err(NotShown::Unreadable)?;
        let options = Options::from([("ask", Variant::from(false))]);
        self.show(&folder, token, "OpenFile", options, "ShowFolders")
            .await
    }

    /// Shows `item`, an open file or folder (`O_PATH`, with `O_NOFOLLOW` for a symbolic link), in
    /// the folder it is in, selected where the file manager can.
    ///
    /// The portal takes only what can be opened for reading. For a symbolic link, a pipe, a device
    /// or a file the user may not read, `parent`, the open folder it is in, is opened instead.
    ///
    /// # Errors
    ///
    /// [`NotShown`] when no file manager was asked, with the reasons.
    pub async fn show_in_folder(
        &self,
        item: OwnedFd,
        parent: OwnedFd,
        token: Option<&ActivationToken>,
    ) -> Result<ShownBy, NotShown> {
        let item = File::from(item);
        let kind = item.metadata().map_err(NotShown::Gone)?;
        // Opening a pipe or a device can wait, or do something.
        if kind.is_file() || kind.is_dir() {
            match reopen(item).await {
                Ok(item) => {
                    return self
                        .show(&item, token, "OpenDirectory", Options::new(), "ShowItems")
                        .await;
                }
                Err(error) => tracing::debug!(%error, "showing the folder of an unreadable item"),
            }
        }
        self.open_folder(parent, token).await
    }

    async fn show(
        &self,
        item: &File,
        token: Option<&ActivationToken>,
        portal_method: &str,
        mut options: Options<'_>,
        direct_method: &str,
    ) -> Result<ShownBy, NotShown> {
        if let Some(token) = token {
            options.insert("activation_token", Variant::from(token.as_str().to_owned()));
        }
        let portal = match self
            .portal
            .request(OPEN_URI_INTERFACE, portal_method, options, |options| {
                ("", Fd::from(std::os::fd::AsFd::as_fd(item)), options)
            })
            .await
        {
            Ok(_) => return Ok(ShownBy::Portal),
            Err(PortalOutcome::Cancelled) => return Err(NotShown::Cancelled),
            Err(PortalOutcome::TimedOut) => return Err(NotShown::PortalTimedOut),
            Err(PortalOutcome::Failed(failure)) => failure,
        };
        tracing::info!(reason = %portal, "the portal could not open the file manager");
        let Some(direct) = &self.direct else {
            return Err(NotShown::Failed {
                portal,
                file_manager: None,
            });
        };
        let address = file_address(&path_of(item).map_err(NotShown::Gone)?);
        let token = token.map_or("", ActivationToken::as_str);
        match direct.call(direct_method, &(vec![address], token)).await {
            Ok(_) => Ok(ShownBy::FileManager),
            Err(reason) => Err(NotShown::Failed {
                portal,
                file_manager: Some(reason),
            }),
        }
    }
}

/// Opens the folder or regular file `item` again, for reading only.
async fn reopen(item: File) -> io::Result<File> {
    // Opening can wait for a disk or a server.
    tokio::task::spawn_blocking(move || {
        let again = File::open(format!("/proc/self/fd/{}", item.as_raw_fd()))?;
        let (old, new) = (item.metadata()?, again.metadata()?);
        if (old.dev(), old.ino()) == (new.dev(), new.ino()) {
            Ok(again)
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    })
    .await
    .map_err(io::Error::other)?
}

/// Where `item` is now, checked to be the same file: the kernel marks a deleted one only by a
/// suffix another file's name could have too.
fn path_of(item: &File) -> io::Result<PathBuf> {
    let path = std::fs::read_link(format!("/proc/self/fd/{}", item.as_raw_fd()))?;
    let found = std::fs::symlink_metadata(&path)?;
    let opened = item.metadata()?;
    if (found.dev(), found.ino()) == (opened.dev(), opened.ino()) {
        Ok(path)
    } else {
        Err(io::ErrorKind::NotFound.into())
    }
}

/// The `file://` address of an absolute path: every byte but the unreserved ones of RFC 3986 and
/// `/` is percent-encoded.
fn file_address(path: &Path) -> String {
    let mut address = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            address.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(address, "%{byte:02X}");
        }
    }
    address
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt as _};

    use super::*;
    use proptest::prelude::*;

    #[test]
    fn a_path_becomes_an_address() {
        assert_eq!(
            file_address(Path::new("/home/a b/100%#?ü.txt")),
            "file:///home/a%20b/100%25%23%3F%C3%BC.txt"
        );
    }

    #[test]
    fn a_renamed_file_is_found_and_a_deleted_one_is_not() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        std::fs::write(root.join("a"), "").unwrap();
        let file = File::open(root.join("a")).unwrap();
        std::fs::rename(root.join("a"), root.join("b")).unwrap();
        assert_eq!(path_of(&file).unwrap(), root.join("b"));
        std::fs::remove_file(root.join("b")).unwrap();
        assert!(path_of(&file).is_err());
        // Another file with the name the kernel now reports is not taken for it.
        std::fs::write(root.join("b (deleted)"), "").unwrap();
        assert!(path_of(&file).is_err());
    }

    proptest! {
        #[test]
        fn every_path_survives_its_address(bytes in proptest::collection::vec(any::<u8>(), 0..60)) {
            let path = PathBuf::from(OsString::from_vec([b"/", bytes.as_slice()].concat()));
            let address = file_address(&path);
            prop_assert!(address.bytes().all(|b| b.is_ascii_graphic()));
            let mut rest = address.strip_prefix("file://").unwrap().bytes();
            let mut decoded = Vec::new();
            while let Some(byte) = rest.next() {
                if byte == b'%' {
                    let digits = [rest.next().unwrap(), rest.next().unwrap()];
                    let digits = std::str::from_utf8(&digits).unwrap();
                    decoded.push(u8::from_str_radix(digits, 16).unwrap());
                } else {
                    decoded.push(byte);
                }
            }
            prop_assert_eq!(decoded, path.as_os_str().as_bytes());
        }
    }
}
