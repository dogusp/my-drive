//! What the window remembers between runs (DESIGN §4.1): its normal size in logical pixels,
//! whether it was maximised, and the account it showed last, in
//! `$XDG_STATE_HOME/my-drive/window.toml` (`~/.local/state/my-drive/window.toml` by default; in
//! the Flatpak, the sandbox's own state folder).
//!
//! - **Reading** ([`load`]): a missing or unreadable file, one that is not a regular file of its
//!   own, another user's, or one larger than [`FILE_LIMIT`] gives the defaults; so does a folder
//!   that is a symbolic link, another user's, or one its group or others may write in. A key that
//!   is missing, of the wrong type or out of range gives that key's default; unknown keys are
//!   ignored ([`parse`]).
//! - **Fitting** ([`fit`]): the size is shrunk to the available area of the screen the window
//!   opens on, never below the minimum.
//! - **Following** ([`Tracker`]): the window reports its size and visibility as they change;
//!   only a *normal* (windowed) size is kept, so a maximised window remembers the size it returns
//!   to.
//! - **Writing** ([`save`]): when the window closes, the whole file is written to a temporary
//!   file in the same private folder (0700), opened without following links and created 0600,
//!   flushed to disk, and renamed over the old one. A failure is returned for the caller to log;
//!   nothing else happens. Once the new file is in place, a failure to flush the folder is only
//!   logged.

use std::{
    io::{self, Read as _, Write as _},
    os::fd::OwnedFd,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use tracing::{debug, warn};

use crate::private_folder;

/// The file's name in the window's state folder.
pub const FILE: &str = "window.toml";

/// The largest file read; a larger one gives the defaults.
pub const FILE_LIMIT: u64 = 4096;

/// The largest width or height taken from the file, in logical pixels.
pub const SIDE_LIMIT: u32 = 32_768;

/// The longest account id kept.
pub const ACCOUNT_LIMIT: usize = 64;

/// A window size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    /// The width.
    pub width: u32,
    /// The height.
    pub height: u32,
}

/// The size the window opens with when nothing is remembered (DESIGN §4.1; `Theme.windowWidth`
/// and `Theme.windowHeight`).
pub const DEFAULT_SIZE: Size = Size {
    width: 820,
    height: 600,
};

/// The smallest size of the window (DESIGN §2; `Theme.windowMinWidth`,
/// `Theme.windowMinHeight`).
pub const MINIMUM_SIZE: Size = Size {
    width: 640,
    height: 480,
};

/// What is remembered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowState {
    /// The last normal (not maximised) size.
    pub size: Size,
    /// Whether the window was maximised.
    pub maximized: bool,
    /// The id of the account shown last, an opaque id (never an address).
    pub account: Option<String>,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            size: DEFAULT_SIZE,
            maximized: false,
            account: None,
        }
    }
}

/// Why the state could not be written.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// Neither `XDG_STATE_HOME` nor `HOME` is an absolute path.
    #[error("there is no state folder: neither XDG_STATE_HOME nor HOME is an absolute path")]
    NoHome,
    /// The state folder is not a private folder of the user's own.
    #[error("the window's state folder cannot be used")]
    Folder(#[from] private_folder::Error),
    /// Writing the file failed.
    #[error("cannot write {path}")]
    Write {
        /// The file.
        path: PathBuf,
        /// What went wrong.
        #[source]
        source: io::Error,
    },
}

/// The state home: `$XDG_STATE_HOME` when it is absolute, `$HOME/.local/state` otherwise.
#[must_use]
pub fn home() -> Option<PathBuf> {
    private_folder::base("XDG_STATE_HOME", ".local/state")
}

/// Whether `account` is kept: 1 to [`ACCOUNT_LIMIT`] ASCII letters, digits, `-` or `_`. The
/// daemon's ids are of that shape; anything else is not one, and is never written back.
#[must_use]
pub fn is_account_id(account: &str) -> bool {
    !account.is_empty()
        && account.len() <= ACCOUNT_LIMIT
        && account
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// The state in `bytes`, each key checked on its own: a key that is missing, of the wrong type
/// or out of range takes its default. Text that is not UTF-8 or not TOML gives the defaults.
#[must_use]
pub fn parse(bytes: &[u8]) -> WindowState {
    let defaults = WindowState::default();
    let Ok(text) = std::str::from_utf8(bytes) else {
        return defaults;
    };
    let Ok(document) = text.parse::<toml_edit::DocumentMut>() else {
        return defaults;
    };
    let side = |key: &str, minimum: u32, default: u32| {
        document
            .get(key)
            .and_then(toml_edit::Item::as_integer)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| (minimum..=SIDE_LIMIT).contains(value))
            .unwrap_or(default)
    };
    WindowState {
        size: Size {
            width: side("width", MINIMUM_SIZE.width, defaults.size.width),
            height: side("height", MINIMUM_SIZE.height, defaults.size.height),
        },
        maximized: document
            .get("maximized")
            .and_then(toml_edit::Item::as_bool)
            .unwrap_or(defaults.maximized),
        account: document
            .get("account")
            .and_then(toml_edit::Item::as_str)
            .filter(|account| is_account_id(account))
            .map(ToOwned::to_owned),
    }
}

/// The file's text for `state`. An account id that [`is_account_id`] refuses is left out.
#[must_use]
pub fn render(state: &WindowState) -> String {
    let mut text = format!(
        "# my-drive remembers the window here; it is rewritten when the window closes.\n\
         width = {}\nheight = {}\nmaximized = {}\n",
        state.size.width, state.size.height, state.maximized
    );
    if let Some(account) = state.account.as_deref().filter(|id| is_account_id(id)) {
        // Letters, digits, `-` and `_` need no escaping in a TOML string.
        text.push_str("account = \"");
        text.push_str(account);
        text.push_str("\"\n");
    }
    text
}

/// `size` shrunk to `available` (the screen's available area, when known), never below
/// [`MINIMUM_SIZE`]: on a screen smaller than the minimum, the minimum wins and the desktop
/// handles the rest.
#[must_use]
pub fn fit(size: Size, available: Option<Size>) -> Size {
    let (width, height) = match available {
        Some(area) => (size.width.min(area.width), size.height.min(area.height)),
        None => (size.width, size.height),
    };
    Size {
        width: width.max(MINIMUM_SIZE.width),
        height: height.max(MINIMUM_SIZE.height),
    }
}

/// The state in `home/my-drive/window.toml`, or the defaults when it cannot be used (see the
/// module's documentation). Never fails; why the defaults were taken is logged.
#[must_use]
pub fn load(home: &Path) -> WindowState {
    match read(home) {
        Ok(Some(bytes)) => parse(&bytes),
        Ok(None) => WindowState::default(),
        Err(reason) => {
            warn!(reason = %reason, "the window's remembered size is not used");
            WindowState::default()
        }
    }
}

/// The file's bytes, `None` when there is no file (or no folder), or why it is not read.
fn read(home: &Path) -> Result<Option<Vec<u8>>, String> {
    let folder = match private_folder::open_private(home) {
        Ok(folder) => folder,
        Err(private_folder::Error::Io { source, .. })
            if source.kind() == io::ErrorKind::NotFound =>
        {
            return Ok(None);
        }
        Err(error) => return Err(my_drive_log::chain(&error)),
    };
    let file = match rustix::fs::openat(
        &folder,
        FILE,
        // NONBLOCK: a FIFO in its place must not hang the start.
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOCTTY,
        Mode::empty(),
    ) {
        Ok(file) => file,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(rustix::io::Errno::LOOP) => return Err(format!("{FILE} is a symbolic link")),
        Err(error) => return Err(format!("{FILE} cannot be opened: {error}")),
    };
    let stat = rustix::fs::fstat(&file).map_err(|error| format!("{FILE}: {error}"))?;
    if let Some(problem) = refusal(
        FileType::from_raw_mode(stat.st_mode),
        stat.st_uid,
        rustix::process::getuid().as_raw(),
    ) {
        return Err(problem);
    }
    let mut bytes = Vec::new();
    std::fs::File::from(file)
        .take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{FILE} cannot be read: {error}"))?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(format!("{FILE} is larger than {FILE_LIMIT} bytes"));
    }
    Ok(Some(bytes))
}

/// Why the opened file is not read: it is not a regular file, or it belongs to another user
/// than `uid` (a file another user could change, in a folder of ours they cannot write in, can
/// only be a hard link to their file).
fn refusal(file_type: FileType, owner: u32, uid: u32) -> Option<String> {
    if file_type != FileType::RegularFile {
        return Some(format!("{FILE} is not a regular file"));
    }
    if owner != uid {
        return Some(format!("{FILE} belongs to another user"));
    }
    None
}

/// Writes `state` to `home/my-drive/window.toml`, whole and atomically (see the module's
/// documentation). Makes the folder private first.
///
/// # Errors
///
/// [`Error::Folder`] when the folder cannot be made private (a link or another user's folder in
/// its place included), [`Error::Write`] when the file cannot be written; the old file, if any,
/// is then left as it was.
pub fn save(home: &Path, state: &WindowState) -> Result<(), Error> {
    save_with(home, state, |folder| {
        rustix::fs::fsync(folder).map_err(Into::into)
    })
}

/// [`save`], flushing the folder after the rename with `flush`.
fn save_with(
    home: &Path,
    state: &WindowState,
    flush: impl FnOnce(&OwnedFd) -> io::Result<()>,
) -> Result<(), Error> {
    let (path, folder) = private_folder::make(home)?;
    let target = path.join(FILE);
    let write_error = |source: io::Error| Error::Write {
        path: target.clone(),
        source,
    };
    let temporary = format!(".{FILE}.{}.tmp", std::process::id());
    // A temporary file left by a crash of a process with the same id.
    match rustix::fs::unlinkat(&folder, temporary.as_str(), AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => {}
        Err(error) => return Err(write_error(error.into())),
    }
    let file = rustix::fs::openat(
        &folder,
        temporary.as_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )
    .map_err(|error| write_error(error.into()))?;
    let written = (|| {
        // The mode asked for is lowered by the umask; make sure it is exactly 0600.
        rustix::fs::fchmod(&file, Mode::from_raw_mode(0o600))?;
        let mut file = std::fs::File::from(file);
        file.write_all(render(state).as_bytes())?;
        file.sync_all()?;
        rustix::fs::renameat(&folder, temporary.as_str(), &folder, FILE)?;
        Ok::<_, io::Error>(())
    })();
    if let Err(error) = written {
        let _ = rustix::fs::unlinkat(&folder, temporary.as_str(), AtFlags::empty());
        return Err(write_error(error));
    }
    // The new file is in place: a failure to flush the folder only means the rename may not
    // survive a crash of the system, and the old file would then be read. Said, not failed.
    if let Err(error) = flush(&folder) {
        warn!(%error, "cannot flush the window's state folder after writing its size");
    }
    debug!("the window's size was remembered");
    Ok(())
}

/// The window's visibility as Qt reports it (`QWindow::Visibility`), for [`Tracker::report`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// Not shown (`Hidden`, or `AutomaticVisibility` before it is).
    Hidden,
    /// A normal window.
    Windowed,
    /// Minimised.
    Minimized,
    /// Maximised.
    Maximized,
    /// Full screen.
    FullScreen,
}

impl Visibility {
    /// The value of `QWindow::Visibility` (`Window.visibility` in QML); an unknown one is
    /// [`Visibility::Hidden`], which changes nothing.
    #[must_use]
    pub fn from_qt(value: i32) -> Self {
        match value {
            2 => Self::Windowed,
            3 => Self::Minimized,
            4 => Self::Maximized,
            5 => Self::FullScreen,
            _ => Self::Hidden,
        }
    }
}

/// Follows the window's size and state, to remember the normal size and whether it is
/// maximised.
///
/// When the window is maximised (or made full screen), Qt reports the new state and the new size
/// as two changes, in an order that depends on the window system: on Wayland the state comes
/// first, still with the normal size, then the maximised size; on X11 the maximised size can come
/// first, reported as a windowed size, then the state. So the first size reported with the
/// enlarged state is *suspect* when it equals the normal size: if another size follows while
/// the window stays enlarged, it was the normal size (state first) and is kept; if none does, it
/// was the maximised size arriving early (size first), and the normal size is the one before it.
///
/// The window may open smaller than the remembered size, fitted to its screen ([`fit`]). Until
/// the user resizes it, that fitted size is not the user's choice: the remembered size is kept,
/// written back as it was, and fitted again when the window moves to another screen
/// ([`Tracker::refit`]). Nor is a size or state the window system gives the window before its
/// first frame is shown ([`Tracker::shown`]): a compositor that fits the window to the screen, its
/// panels or a tiling layout does so while mapping it, before the user can have touched it. And
/// while the window is at such a size, other than the remembered one, becoming maximised is not
/// remembered either: on that screen the window already fills what it can, and a desktop
/// maximises a window that large on its own, just after its first frame (GNOME's Mutter does,
/// with its `auto-maximize` setting). Un-maximising is always the user's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tracker {
    state: WindowState,
    /// The normal size before the latest one, and what `opened_at` was then.
    previous: (Size, Option<Size>),
    /// The window is maximised or full screen.
    enlarged: bool,
    /// The size reported when the window became enlarged equals the normal size, and no other
    /// size has followed yet.
    suspect: bool,
    /// The size the window was opened (or refitted, or fitted by the window system) at, until
    /// the user resizes it.
    opened_at: Option<Size>,
    /// The window's first frame has been shown: from then on a new size is the user's.
    shown: bool,
}

impl Tracker {
    /// Starts from what was restored, at its own size, already shown.
    #[must_use]
    pub fn new(restored: WindowState) -> Self {
        let opened = restored.size;
        let mut tracker = Self::opened(restored, opened);
        tracker.shown();
        tracker
    }

    /// Starts from what was restored (`remembered`), with the window opened at `opened` (the
    /// remembered size fitted to the screen).
    #[must_use]
    pub fn opened(remembered: WindowState, opened: Size) -> Self {
        Self {
            previous: (remembered.size, Some(opened)),
            state: remembered,
            enlarged: false,
            suspect: false,
            opened_at: Some(opened),
            shown: false,
        }
    }

    /// The window's first frame has been shown: a size reported from now on, other than the one
    /// it opened at, is the user's choice.
    pub fn shown(&mut self) {
        self.shown = true;
    }

    /// The window is now on a screen whose available area is `available`: until the user has
    /// resized it, and while it is not maximised, the remembered size is fitted again; the new
    /// size when it differs from the one the window has.
    pub fn refit(&mut self, available: Option<Size>) -> Option<Size> {
        let opened = self.opened_at?;
        if self.enlarged || self.state.maximized {
            return None;
        }
        let fitted = fit(self.state.size, available);
        if fitted == opened {
            return None;
        }
        self.opened_at = Some(fitted);
        Some(fitted)
    }

    /// The window reports its size (logical pixels) and visibility.
    pub fn report(&mut self, width: i32, height: i32, visibility: Visibility) {
        let size = match (u32::try_from(width), u32::try_from(height)) {
            (Ok(width), Ok(height)) if width > 0 && height > 0 => Some(Size { width, height }),
            _ => None,
        };
        match visibility {
            Visibility::Windowed => {
                if self.enlarged {
                    if self.suspect {
                        (self.state.size, self.opened_at) = self.previous;
                    }
                    self.enlarged = false;
                    self.suspect = false;
                }
                if self.shown {
                    self.state.maximized = false;
                }
                match size {
                    // The size the window was opened at: not the user's choice.
                    Some(size) if self.opened_at == Some(size) => {}
                    // The window system's, while it maps the window: not the user's either.
                    Some(size) if !self.shown && self.opened_at.is_some() => {
                        self.opened_at = Some(size);
                    }
                    Some(size) if size != self.state.size => {
                        self.previous = (self.state.size, self.opened_at);
                        self.opened_at = None;
                        self.state.size = size;
                    }
                    _ => {}
                }
            }
            Visibility::Maximized | Visibility::FullScreen => {
                if !self.enlarged {
                    self.enlarged = true;
                    self.suspect = size == Some(self.state.size);
                } else if self.suspect && size.is_some_and(|size| size != self.state.size) {
                    self.suspect = false;
                }
                // Not the user's: before the first frame, or while the window is at a size it
                // was fitted to, smaller than the remembered one (see the type's description).
                if visibility == Visibility::Maximized && self.shown && !self.fitted() {
                    self.state.maximized = true;
                }
            }
            Visibility::Minimized | Visibility::Hidden => {}
        }
    }

    /// The normal size as it stands: the one before a suspect size that nothing has cleared.
    fn normal_size(&self) -> Size {
        if self.suspect {
            self.previous.0
        } else {
            self.state.size
        }
    }

    /// The window is at a size it was fitted to (by [`fit`] or by the window system as it
    /// mapped the window) that is not the remembered one; judged, like the normal size, from
    /// before a suspect size (a maximised size that arrived as a windowed one).
    fn fitted(&self) -> bool {
        let (remembered, opened) = if self.suspect {
            self.previous
        } else {
            (self.state.size, self.opened_at)
        };
        opened.is_some_and(|opened| opened != remembered)
    }

    /// What is remembered now.
    #[must_use]
    pub fn state(&self) -> WindowState {
        WindowState {
            size: self.normal_size(),
            ..self.state.clone()
        }
    }
}

/// The open window's state, for `main` to write when the window closes.
static CURRENT: Mutex<Option<Tracker>> = Mutex::new(None);

/// The window was restored with `remembered` and opens at `opened` (see [`Tracker::opened`]):
/// from now on [`report`] follows it and [`save_current`] writes it.
pub fn begin(remembered: WindowState, opened: Size) {
    *CURRENT.lock().unwrap_or_else(PoisonError::into_inner) =
        Some(Tracker::opened(remembered, opened));
}

/// The open window's first frame has been shown (see [`Tracker::shown`]).
pub fn shown() {
    if let Some(tracker) = CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        tracker.shown();
    }
}

/// The open window moved to a screen with the available area `available` (see
/// [`Tracker::refit`]).
pub fn refit(available: Option<Size>) -> Option<Size> {
    CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
        .and_then(|tracker| tracker.refit(available))
}

/// The open window reports its size and visibility (see [`Tracker::report`]).
pub fn report(width: i32, height: i32, visibility: Visibility) {
    if let Some(tracker) = CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        tracker.report(width, height, visibility);
    }
}

/// The window shows the account `account` now (none after the last one was signed out of): the
/// one it opens with next time. An id [`is_account_id`] refuses is never written.
pub fn show_account(account: Option<String>) {
    if let Some(tracker) = CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_mut()
    {
        tracker.state.account = account;
    }
}

/// The account remembered with the open window, once [`begin`] has read it.
#[must_use]
pub fn remembered_account() -> Option<String> {
    CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .and_then(|tracker| tracker.state.account.clone())
}

/// When the window has closed: writes what [`begin`] and [`report`] followed, if a window was
/// restored, to the state [`home`]. A failure is logged; nothing else happens.
pub fn save_current() {
    let Some(state) = CURRENT
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .map(|tracker| tracker.state())
    else {
        return;
    };
    let result = home()
        .ok_or(Error::NoHome)
        .and_then(|home| save(&home, &state));
    if let Err(error) = result {
        warn!(error = %my_drive_log::chain(&error), "cannot remember the window's size");
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use proptest::prelude::*;

    use super::*;

    fn size(width: u32, height: u32) -> Size {
        Size { width, height }
    }

    #[test]
    fn every_key_is_checked_on_its_own() {
        assert_eq!(
            parse(b"width = 1000\nheight = 700\nmaximized = true\naccount = \"0123abcd\"\n"),
            WindowState {
                size: size(1000, 700),
                maximized: true,
                account: Some("0123abcd".to_owned()),
            }
        );
        // Out of range, of the wrong type, missing: that key's default only.
        assert_eq!(
            parse(b"width = 639\nheight = 32768\nmaximized = \"yes\"\naccount = 5\nzoom = 2\n"),
            WindowState {
                size: size(820, 32_768),
                maximized: false,
                account: None,
            }
        );
        assert_eq!(parse(b"width = 32769\nheight = 479").size, DEFAULT_SIZE);
        assert_eq!(parse(b"width = -1\nheight = 1e3").size, DEFAULT_SIZE);
        assert_eq!(parse(b"width = 640\nheight = 480").size, MINIMUM_SIZE);
        assert_eq!(
            parse(b"width = 99999999999999999999").size,
            DEFAULT_SIZE,
            "an integer TOML cannot hold"
        );
        assert_eq!(parse(b"account = \"a/../b\"").account, None);
        assert_eq!(parse(b"account = \"\"").account, None);
        assert_eq!(parse(b"account = \"x\"").account.as_deref(), Some("x"));
        let long = format!("account = \"{}\"", "a".repeat(ACCOUNT_LIMIT + 1));
        assert_eq!(parse(long.as_bytes()).account, None);
        // A table where a value was expected; a key inside a table is not the top-level one.
        assert_eq!(parse(b"height = 700\n[width]\nx = 1").size, size(820, 700));
        assert_eq!(parse(b"[window]\nheight = 700").size, DEFAULT_SIZE);
    }

    /// The one test of the process-wide window: the account goes in and out through it.
    #[test]
    fn the_account_shown_last_is_kept_with_the_open_window() {
        assert_eq!(remembered_account(), None, "no window is open");
        show_account(Some("before".to_owned()));
        assert_eq!(remembered_account(), None, "nothing to keep it with");

        let remembered = WindowState {
            account: Some("first".to_owned()),
            ..WindowState::default()
        };
        begin(remembered, DEFAULT_SIZE);
        assert_eq!(remembered_account().as_deref(), Some("first"));
        show_account(Some("second".to_owned()));
        assert_eq!(remembered_account().as_deref(), Some("second"));
        let state = CURRENT.lock().unwrap().as_ref().unwrap().state();
        assert_eq!(state.account.as_deref(), Some("second"));
        assert_eq!(state.size, DEFAULT_SIZE, "nothing else changed");
        // The last account was signed out of.
        show_account(None);
        assert_eq!(remembered_account(), None);
        *CURRENT.lock().unwrap() = None;
    }

    #[test]
    fn text_that_is_not_toml_gives_the_defaults() {
        for broken in [
            &b"width = "[..],
            b"width = 900\nwidth = 901",
            b"\xff\xfe width = 900",
            b"width = 900\0",
            b"[[",
        ] {
            assert_eq!(parse(broken), WindowState::default(), "{broken:?}");
        }
        assert_eq!(parse(b""), WindowState::default());
    }

    #[test]
    fn what_is_written_reads_back() {
        let state = WindowState {
            size: size(1234, 777),
            maximized: true,
            account: Some("0123456789abcdef0123456789abcdef".to_owned()),
        };
        assert_eq!(parse(render(&state).as_bytes()), state);
        let without = WindowState::default();
        assert!(!render(&without).contains("account"));
        assert_eq!(parse(render(&without).as_bytes()), without);
        // An id that is not one is never written.
        let odd = WindowState {
            account: Some("\"\ninjected = true".to_owned()),
            ..WindowState::default()
        };
        assert!(!render(&odd).contains("injected"));
    }

    #[test]
    fn a_size_is_shrunk_to_the_screen_but_never_below_the_minimum() {
        assert_eq!(
            fit(size(2000, 1500), Some(size(1280, 770))),
            size(1280, 770)
        );
        assert_eq!(fit(size(900, 650), Some(size(1280, 770))), size(900, 650));
        assert_eq!(fit(size(900, 650), Some(size(600, 400))), MINIMUM_SIZE);
        assert_eq!(fit(size(900, 650), Some(size(800, 400))), size(800, 480));
        assert_eq!(fit(size(2000, 1500), None), size(2000, 1500));
        assert_eq!(fit(size(2000, 1500), Some(size(0, 0))), MINIMUM_SIZE);
    }

    #[test]
    fn only_a_normal_size_is_remembered() {
        let mut tracker = Tracker::new(WindowState::default());
        tracker.report(1000, 700, Visibility::Windowed);
        assert_eq!(tracker.state().size, size(1000, 700));
        // Wayland: the state first, with the normal size, then the maximised size.
        tracker.report(1000, 700, Visibility::Maximized);
        tracker.report(1280, 770, Visibility::Maximized);
        assert_eq!(tracker.state().size, size(1000, 700));
        assert!(tracker.state().maximized);
        // Back: the state first again, then the normal size.
        tracker.report(1280, 770, Visibility::Windowed);
        tracker.report(1000, 700, Visibility::Windowed);
        assert_eq!(tracker.state().size, size(1000, 700));
        assert!(!tracker.state().maximized);
        // X11, the other order: the maximised size first, reported as windowed.
        tracker.report(1280, 770, Visibility::Windowed);
        tracker.report(1280, 770, Visibility::Maximized);
        assert_eq!(tracker.state().size, size(1000, 700));
        assert!(tracker.state().maximized);
        // Minimised and hidden change nothing.
        tracker.report(0, 0, Visibility::Minimized);
        tracker.report(10, 10, Visibility::Hidden);
        assert_eq!(tracker.state().size, size(1000, 700));
        assert!(tracker.state().maximized);
        // Back, X11: the normal size while still maximised, then the state.
        tracker.report(1000, 700, Visibility::Maximized);
        tracker.report(1000, 700, Visibility::Windowed);
        assert_eq!(tracker.state().size, size(1000, 700));
        assert!(!tracker.state().maximized);
        // Nonsense sizes are not kept.
        tracker.report(-5, 700, Visibility::Windowed);
        tracker.report(900, 0, Visibility::Windowed);
        assert_eq!(tracker.state().size, size(1000, 700));
    }

    #[test]
    fn full_screen_keeps_the_normal_size_and_the_maximised_flag() {
        let mut tracker = Tracker::new(WindowState {
            size: size(900, 650),
            maximized: false,
            account: None,
        });
        tracker.report(900, 650, Visibility::FullScreen);
        tracker.report(1280, 800, Visibility::FullScreen);
        assert_eq!(tracker.state().size, size(900, 650));
        assert!(!tracker.state().maximized);
        tracker.report(900, 650, Visibility::Windowed);
        tracker.report(900, 650, Visibility::Maximized);
        tracker.report(1280, 770, Visibility::Maximized);
        tracker.report(1280, 800, Visibility::FullScreen);
        assert_eq!(tracker.state().size, size(900, 650));
        assert!(tracker.state().maximized);
    }

    /// A window restored maximised reports the restored size and then the maximised one, or only
    /// one of them (the offscreen platform reports only the restored size): the normal size stays
    /// the restored one either way.
    #[test]
    fn a_window_restored_maximised_keeps_its_normal_size() {
        let restored = WindowState {
            size: size(1000, 700),
            maximized: true,
            account: Some("abc".to_owned()),
        };
        for reports in [
            &[(1000, 700), (1280, 770)][..],
            &[(1280, 770)],
            &[(1000, 700)],
            &[],
        ] {
            let mut tracker = Tracker::new(restored.clone());
            for (width, height) in reports {
                tracker.report(*width, *height, Visibility::Maximized);
            }
            assert_eq!(tracker.state(), restored, "{reports:?}");
        }
    }

    #[test]
    fn qt_visibility_values_map() {
        assert_eq!(Visibility::from_qt(0), Visibility::Hidden);
        assert_eq!(Visibility::from_qt(1), Visibility::Hidden);
        assert_eq!(Visibility::from_qt(2), Visibility::Windowed);
        assert_eq!(Visibility::from_qt(3), Visibility::Minimized);
        assert_eq!(Visibility::from_qt(4), Visibility::Maximized);
        assert_eq!(Visibility::from_qt(5), Visibility::FullScreen);
        assert_eq!(Visibility::from_qt(99), Visibility::Hidden);
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o7777
    }

    #[test]
    fn a_saved_state_loads_back_from_a_private_folder_and_file() {
        let home = tempfile::tempdir().unwrap();
        let state_home = home.path().join("missing").join("state");
        assert_eq!(load(&state_home), WindowState::default());
        let state = WindowState {
            size: size(1100, 720),
            maximized: false,
            account: None,
        };
        save(&state_home, &state).unwrap();
        assert_eq!(load(&state_home), state);
        let folder = state_home.join(private_folder::NAME);
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(FILE)), 0o600);
        // No temporary file is left behind.
        let names: Vec<_> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE]);
        // Written again: replaced whole.
        let again = WindowState {
            maximized: true,
            ..state
        };
        save(&state_home, &again).unwrap();
        assert_eq!(load(&state_home), again);
    }

    #[test]
    fn a_file_open_to_others_is_made_private_when_rewritten() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(private_folder::NAME);
        std::fs::create_dir(&folder).unwrap();
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(folder.join(FILE), "width = 900\n").unwrap();
        std::fs::set_permissions(folder.join(FILE), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        assert_eq!(load(home.path()).size, size(900, 600));
        save(home.path(), &WindowState::default()).unwrap();
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(mode(&folder.join(FILE)), 0o600);
    }

    #[test]
    fn a_corrupt_file_gives_the_defaults() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(private_folder::NAME);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(FILE), b"\x00\x01width = 900 ][").unwrap();
        assert_eq!(load(home.path()), WindowState::default());
    }

    #[test]
    fn a_huge_file_is_not_read() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(private_folder::NAME);
        std::fs::create_dir(&folder).unwrap();
        // Valid TOML, just too large: refused by its size, not by its content.
        let mut text = String::from("width = 900\n");
        while text.len() as u64 <= FILE_LIMIT {
            text.push_str("# padding padding padding padding\n");
        }
        std::fs::write(folder.join(FILE), &text).unwrap();
        assert_eq!(load(home.path()), WindowState::default());
        // At the limit it is read.
        text.truncate(usize::try_from(FILE_LIMIT).unwrap());
        let cut = text.rfind('\n').unwrap() + 1;
        text.truncate(cut);
        std::fs::write(folder.join(FILE), &text).unwrap();
        assert_eq!(load(home.path()).size, size(900, 600));
    }

    #[test]
    fn symbolic_links_are_never_followed() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = home.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join(FILE), "width = 900\n").unwrap();

        // The file is a link: not read, and replaced (not written through) on save.
        let folder = home.path().join(private_folder::NAME);
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(elsewhere.join(FILE), folder.join(FILE)).unwrap();
        assert_eq!(load(home.path()), WindowState::default());
        save(home.path(), &WindowState::default()).unwrap();
        assert!(
            !std::fs::symlink_metadata(folder.join(FILE))
                .unwrap()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(elsewhere.join(FILE)).unwrap(),
            "width = 900\n"
        );

        // The folder is a link: not read, not written.
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&elsewhere, other.path().join(private_folder::NAME)).unwrap();
        assert_eq!(load(other.path()), WindowState::default());
        assert!(matches!(
            save(other.path(), &WindowState::default()),
            Err(Error::Folder(private_folder::Error::NotOurs { .. }))
        ));
        assert_eq!(
            std::fs::read_to_string(elsewhere.join(FILE)).unwrap(),
            "width = 900\n"
        );
    }

    #[test]
    fn something_else_in_the_files_place_is_not_read() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(private_folder::NAME);
        std::fs::create_dir(&folder).unwrap();
        std::fs::create_dir(folder.join(FILE)).unwrap();
        assert_eq!(load(home.path()), WindowState::default());
        // A FIFO does not hang the start.
        std::fs::remove_dir(folder.join(FILE)).unwrap();
        rustix::fs::mknodat(
            rustix::fs::CWD,
            folder.join(FILE).as_path(),
            FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        assert_eq!(load(home.path()), WindowState::default());
    }

    /// A folder of ours whose mode was changed (here to read-only) is made private (0700)
    /// again before the file is written, as the cache folder is.
    #[test]
    fn a_read_only_folder_of_ours_is_made_private_again_and_written() {
        let home = tempfile::tempdir().unwrap();
        save(home.path(), &WindowState::default()).unwrap();
        let folder = home.path().join(private_folder::NAME);
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o500)).unwrap();
        let state = WindowState {
            maximized: true,
            ..WindowState::default()
        };
        save(home.path(), &state).unwrap();
        assert_eq!(mode(&folder), 0o700);
        assert_eq!(load(home.path()), state);
    }

    /// A state home the user cannot write to: the folder cannot be made, the write fails, and
    /// nothing else happens.
    #[test]
    fn a_read_only_state_home_fails_without_harm() {
        let home = tempfile::tempdir().unwrap();
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let refused = save(home.path(), &WindowState::default());
        std::fs::set_permissions(home.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root ignores the mode; the check means something only for an ordinary user.
        if !rustix::process::geteuid().is_root() {
            assert!(matches!(refused, Err(Error::Folder(_))), "{refused:?}");
            assert!(!home.path().join(private_folder::NAME).exists());
        }
    }

    /// A write that fails half-way (here: something in the temporary file's place) keeps the
    /// old file as it was.
    #[test]
    fn a_failed_write_keeps_the_old_file() {
        let home = tempfile::tempdir().unwrap();
        let state = WindowState {
            size: size(1000, 700),
            ..WindowState::default()
        };
        save(home.path(), &state).unwrap();
        let folder = home.path().join(private_folder::NAME);
        let temporary = folder.join(format!(".{FILE}.{}.tmp", std::process::id()));
        std::fs::create_dir(&temporary).unwrap();
        std::fs::write(temporary.join("keep"), "").unwrap();
        let refused = save(
            home.path(),
            &WindowState {
                maximized: true,
                ..state.clone()
            },
        );
        assert!(matches!(refused, Err(Error::Write { .. })), "{refused:?}");
        assert_eq!(load(home.path()), state);
        assert!(temporary.join("keep").exists());
    }

    /// The new file is in place before the folder is flushed, so a failure to flush it is not a
    /// failed write.
    #[test]
    fn a_folder_that_cannot_be_flushed_does_not_fail_the_write() {
        let home = tempfile::tempdir().unwrap();
        let state = WindowState {
            size: size(1000, 700),
            ..WindowState::default()
        };
        let mut in_place = false;
        let saved = save_with(home.path(), &state, |_| {
            in_place = load(home.path()) == state;
            Err(io::Error::other("no space left on device"))
        });
        assert!(saved.is_ok(), "{saved:?}");
        assert!(in_place, "flushed before the file was in place");
        assert_eq!(load(home.path()), state);
    }

    #[test]
    fn a_fitted_window_closed_without_resizing_keeps_the_remembered_size() {
        let remembered = WindowState {
            size: size(2400, 1500),
            maximized: false,
            account: None,
        };
        let opened = fit(remembered.size, Some(size(1280, 770)));
        let mut tracker = Tracker::opened(remembered.clone(), opened);
        tracker.shown();
        // The window reports the size it opened at, and a minimise and restore.
        tracker.report(1280, 770, Visibility::Windowed);
        tracker.report(1280, 770, Visibility::Minimized);
        tracker.report(1280, 770, Visibility::Windowed);
        assert_eq!(tracker.state(), remembered);
        // On a larger screen it is fitted again, never above the remembered size.
        assert_eq!(
            tracker.refit(Some(size(1920, 1150))),
            Some(size(1920, 1150))
        );
        tracker.report(1920, 1150, Visibility::Windowed);
        assert_eq!(
            tracker.refit(Some(size(3840, 2100))),
            Some(size(2400, 1500))
        );
        assert_eq!(tracker.refit(Some(size(3840, 2100))), None);
        assert_eq!(tracker.state(), remembered);
        // The user resizes: from then on that is the size, and nothing is refitted.
        tracker.report(1700, 1000, Visibility::Windowed);
        assert_eq!(tracker.state().size, size(1700, 1000));
        assert_eq!(tracker.refit(Some(size(800, 600))), None);
        // Even back to the size it was fitted at.
        tracker.report(2400, 1500, Visibility::Windowed);
        assert_eq!(tracker.state().size, size(2400, 1500));
    }

    /// A compositor that fits the window while mapping it (to the work area, beside its panels)
    /// gives a size that is not the user's; after the first frame, a new size is.
    #[test]
    fn a_size_the_window_system_gives_before_the_first_frame_is_not_remembered() {
        let remembered = WindowState {
            size: size(2400, 1500),
            maximized: false,
            account: None,
        };
        let mut tracker = Tracker::opened(remembered.clone(), size(1280, 800));
        tracker.report(1280, 800, Visibility::Windowed);
        tracker.report(1280, 752, Visibility::Windowed);
        tracker.shown();
        // The same size again after the first frame: still the window system's.
        tracker.report(1280, 752, Visibility::Windowed);
        assert_eq!(tracker.state(), remembered);
        // Moved to the large monitor: fitted again, to the remembered size.
        assert_eq!(
            tracker.refit(Some(size(3840, 2100))),
            Some(size(2400, 1500))
        );
        tracker.report(2400, 1500, Visibility::Windowed);
        assert_eq!(tracker.state(), remembered);
        // The user resizes.
        tracker.report(2000, 1200, Visibility::Windowed);
        assert_eq!(tracker.state().size, size(2000, 1200));
        // A tracker started without a fit takes every size after the first frame.
        let mut plain = Tracker::opened(remembered.clone(), remembered.size);
        plain.report(900, 700, Visibility::Windowed);
        assert_eq!(plain.state(), remembered);
        plain.shown();
        plain.report(1000, 700, Visibility::Windowed);
        assert_eq!(plain.state().size, size(1000, 700));
    }

    /// A state the window system gives before the first frame is not the user's: a window
    /// remembered maximised stays so through the windowed sizes it is mapped with, and one
    /// maximised while it is mapped is not remembered maximised.
    #[test]
    fn a_state_the_window_system_gives_before_the_first_frame_is_not_remembered() {
        let normal = WindowState {
            size: size(900, 640),
            maximized: false,
            account: None,
        };
        let mut tracker = Tracker::opened(normal.clone(), size(900, 640));
        tracker.report(900, 640, Visibility::Windowed);
        tracker.report(1280, 768, Visibility::Maximized);
        tracker.shown();
        assert_eq!(tracker.state(), normal);
        // Un-maximised and maximised again by the user: theirs.
        tracker.report(900, 640, Visibility::Windowed);
        tracker.report(1280, 768, Visibility::Maximized);
        assert!(tracker.state().maximized);

        let maximised = WindowState {
            size: size(900, 640),
            maximized: true,
            account: None,
        };
        let mut tracker = Tracker::opened(maximised.clone(), size(900, 640));
        tracker.report(900, 640, Visibility::Windowed);
        tracker.report(1280, 768, Visibility::Maximized);
        tracker.shown();
        assert_eq!(tracker.state(), maximised);
    }

    /// What GNOME's Mutter reported (the desktop test, 2026-12-15) for a window remembered at
    /// 5000×4000 and opened fitted to a 1280×800 screen: it fits the window beside its top bar
    /// before the first frame, then sends the maximised size as a windowed one and maximises the
    /// window (`auto-maximize`). None of it is the user's.
    #[test]
    fn a_window_the_desktop_maximises_because_it_was_fitted_is_not_remembered_maximised() {
        let large = WindowState {
            size: size(5000, 4000),
            maximized: false,
            account: None,
        };
        let mut tracker = Tracker::opened(large.clone(), size(1280, 800));
        tracker.report(1280, 800, Visibility::Windowed);
        tracker.report(1278, 728, Visibility::Windowed);
        tracker.shown();
        tracker.report(1280, 730, Visibility::Windowed);
        tracker.report(1280, 730, Visibility::Maximized);
        tracker.report(1280, 730, Visibility::Hidden);
        assert_eq!(tracker.state(), large);

        // Un-maximised (back at its fitted size) and maximised again: still a fitted window.
        let mut tracker = Tracker::opened(large.clone(), size(1280, 800));
        tracker.shown();
        tracker.report(1280, 800, Visibility::Maximized);
        tracker.report(1280, 768, Visibility::Maximized);
        tracker.report(1280, 800, Visibility::Windowed);
        tracker.report(1280, 768, Visibility::Maximized);
        assert_eq!(tracker.state(), large);

        // Resized by the user, it is the user's window: a maximise is remembered, with the
        // user's size as the normal one.
        tracker.report(1280, 800, Visibility::Windowed);
        tracker.report(1000, 700, Visibility::Windowed);
        tracker.report(1280, 768, Visibility::Maximized);
        assert_eq!(
            tracker.state(),
            WindowState {
                size: size(1000, 700),
                maximized: true,
                account: None,
            }
        );
    }

    /// On X11 the maximised size can arrive first, as a windowed size: for a fitted window that
    /// size is not the user's, and the window stays a fitted one when it is un-maximised.
    #[test]
    fn a_maximised_size_that_arrives_first_does_not_end_the_fitting() {
        let large = WindowState {
            size: size(5000, 4000),
            maximized: false,
            account: None,
        };
        let mut tracker = Tracker::opened(large.clone(), size(1280, 800));
        tracker.shown();
        tracker.report(1280, 770, Visibility::Windowed);
        tracker.report(1280, 770, Visibility::Maximized);
        assert_eq!(tracker.state(), large);
        tracker.report(1280, 800, Visibility::Windowed);
        assert_eq!(tracker.state(), large);
        assert_eq!(
            tracker.refit(Some(size(1920, 1150))),
            Some(size(1920, 1150))
        );
    }

    #[test]
    fn a_maximised_window_is_not_refitted() {
        let remembered = WindowState {
            size: size(2400, 1500),
            maximized: true,
            account: None,
        };
        let mut tracker = Tracker::opened(remembered.clone(), size(1280, 770));
        assert_eq!(tracker.refit(Some(size(1920, 1150))), None);
        tracker.report(1280, 770, Visibility::Maximized);
        assert_eq!(tracker.refit(Some(size(1920, 1150))), None);
        assert_eq!(tracker.state(), remembered);
    }

    #[test]
    fn only_a_regular_file_of_the_users_own_is_read() {
        assert_eq!(refusal(FileType::RegularFile, 1000, 1000), None);
        assert!(
            refusal(FileType::RegularFile, 0, 1000).is_some_and(|why| why.contains("another user"))
        );
        assert!(refusal(FileType::RegularFile, 1001, 1000).is_some());
        for other in [
            FileType::Fifo,
            FileType::Socket,
            FileType::CharacterDevice,
            FileType::Directory,
        ] {
            assert!(
                refusal(other, 1000, 1000).is_some_and(|why| why.contains("not a regular file"))
            );
        }
    }

    #[test]
    fn a_folder_others_may_write_in_is_not_read() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(private_folder::NAME);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join(FILE), "width = 900\n").unwrap();
        for mode in [0o777, 0o770, 0o702, 0o720] {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(load(home.path()), WindowState::default(), "{mode:o}");
        }
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(load(home.path()).size, size(900, 600));
        // Writing makes it private again, and then it is read.
        std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o777)).unwrap();
        save(home.path(), &WindowState::default()).unwrap();
        assert_eq!(mode(&folder), 0o700);
    }

    proptest! {
        /// Whatever bytes are in the file, reading never fails, and every value read is in
        /// range.
        #[test]
        fn any_bytes_read_to_values_in_range(bytes in proptest::collection::vec(any::<u8>(), 0..512)) {
            let state = parse(&bytes);
            prop_assert!((MINIMUM_SIZE.width..=SIDE_LIMIT).contains(&state.size.width));
            prop_assert!((MINIMUM_SIZE.height..=SIDE_LIMIT).contains(&state.size.height));
            if let Some(account) = &state.account {
                prop_assert!(is_account_id(account));
            }
        }

        /// Any state written reads back the same (accounts that are ids).
        #[test]
        fn states_round_trip(
            width in MINIMUM_SIZE.width..=SIDE_LIMIT,
            height in MINIMUM_SIZE.height..=SIDE_LIMIT,
            maximized in any::<bool>(),
            account in proptest::option::of("[A-Za-z0-9_-]{1,64}"),
        ) {
            let state = WindowState { size: Size { width, height }, maximized, account };
            prop_assert_eq!(parse(render(&state).as_bytes()), state);
        }

        /// Whatever the window reports, the remembered size is the restored one or one the
        /// window reported; before its first frame is shown it is the restored one; and for a
        /// window shown before anything is reported, so is it while every normal size reported
        /// is the one it opened at. It is remembered maximised only after a maximise reported
        /// once the first frame is shown; and, opened fitted to a screen smaller than its
        /// remembered size and shown before anything is reported, not before a windowed size of
        /// the user's own.
        #[test]
        fn the_tracker_remembers_only_sizes_the_user_gave(
            width in MINIMUM_SIZE.width..=SIDE_LIMIT,
            height in MINIMUM_SIZE.height..=SIDE_LIMIT,
            area in (0_u32..5000, 0_u32..5000),
            shown_at in 0_usize..40,
            reports in proptest::collection::vec((0_i32..6000, 0_i32..6000, 0_i32..7), 0..40),
        ) {
            let remembered = WindowState { size: Size { width, height }, maximized: false, account: None };
            let opened = fit(remembered.size, Some(Size { width: area.0, height: area.1 }));
            let mut tracker = Tracker::opened(remembered.clone(), opened);
            let mut given = vec![remembered.size];
            let mut shown = false;
            let mut only_opened = true;
            let mut maximised_when_shown = false;
            let mut windowed_own = false;
            for (index, (report_width, report_height, visibility)) in reports.into_iter().enumerate() {
                if index == shown_at {
                    tracker.shown();
                    shown = true;
                }
                let visibility = Visibility::from_qt(visibility);
                tracker.report(report_width, report_height, visibility);
                let reported = u32::try_from(report_width).ok().zip(u32::try_from(report_height).ok());
                if shown
                    && visibility != Visibility::Minimized && visibility != Visibility::Hidden
                    && reported.is_some_and(|(w, h)| w > 0 && h > 0 && Size { width: w, height: h } != opened)
                {
                    only_opened = false;
                }
                if let Some((w, h)) = reported && w > 0 && h > 0 {
                    given.push(Size { width: w, height: h });
                    if shown && visibility == Visibility::Windowed && (Size { width: w, height: h }) != opened {
                        windowed_own = true;
                    }
                }
                if shown && visibility == Visibility::Maximized {
                    maximised_when_shown = true;
                }
                let state = tracker.state();
                prop_assert!(given.contains(&state.size), "{:?} not among {:?}", state.size, given);
                if !shown {
                    prop_assert_eq!(&state, &remembered);
                }
                // Shown before any report, nothing was fitted by the window system: only a size
                // other than the one it opened at changes what is remembered.
                if shown_at == 0 && only_opened {
                    prop_assert_eq!(state.size, remembered.size);
                }
                if state.maximized {
                    prop_assert!(maximised_when_shown);
                    prop_assert!(shown_at != 0 || opened == remembered.size || windowed_own);
                }
            }
        }

        /// A fitted size is never below the minimum, and never above the screen where the
        /// screen is larger than the minimum.
        #[test]
        fn fitted_sizes_stay_in_bounds(
            width in 0_u32..40_000, height in 0_u32..40_000,
            area_width in 0_u32..10_000, area_height in 0_u32..10_000,
        ) {
            let fitted = fit(Size { width, height }, Some(Size { width: area_width, height: area_height }));
            prop_assert!(fitted.width >= MINIMUM_SIZE.width && fitted.height >= MINIMUM_SIZE.height);
            prop_assert_eq!(fitted.width, width.min(area_width).max(MINIMUM_SIZE.width));
            prop_assert_eq!(fitted.height, height.min(area_height).max(MINIMUM_SIZE.height));
        }
    }
}
