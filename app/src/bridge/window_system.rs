//! The window system's part of single instance and of the remembered size, in C++
//! (`app/cpp/window_system.*`): the launch ids taken out of the environment and handed to the
//! compositor or the X server, the window shown for another start, the screens' sizes, and the
//! quit a signal asks for (DESIGN §4.1). What to do is decided in Rust ([`crate::launch`],
//! [`crate::single_instance`], [`crate::window_state`]); these functions carry it out.

use std::{
    pin::Pin,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use cxx_qt_lib::QQmlEngine;
use tracing::{debug, info};

use crate::{
    launch::LaunchIds,
    single_instance::{Answer, Closing, Deliveries, LogSpacing, Next, WindowSystem},
};

#[cxx::bridge(namespace = "my_drive")]
mod ffi {
    /// What the window is shown with for another start; empty strings for none.
    #[derive(Debug, Default)]
    struct ShowRequest {
        /// The start's xdg-activation token.
        token: String,
        /// The start's startup-notification id.
        startup_id: String,
        /// The message that ends the start's startup sequence on X11.
        remove_message: String,
        /// With [`ShowStep::Wait`], the milliseconds to wait before asking again.
        wait: i32,
    }

    /// What the Qt thread does next for the starts that asked.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum ShowStep {
        /// Show the window with the request.
        Show,
        /// Ask again after the request's `wait`: the window was shown too often just now.
        Wait,
        /// Nothing asked, or the window is closing.
        Nothing,
    }

    /// How the window was shown for another start.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Shown {
        /// Wayland, activated with the start's token.
        WithToken,
        /// Wayland, without a usable token.
        WithoutToken,
        /// X11.
        OnX11,
        /// X11, and the start's startup sequence ended.
        OnX11SequenceEnded,
        /// Another platform.
        Raised,
    }

    /// The window system Qt runs on.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Platform {
        /// Wayland.
        Wayland,
        /// X11.
        X11,
        /// Another platform (offscreen, in the tests).
        Other,
    }

    extern "Rust" {
        /// On the Qt thread, in the call `post_show_window` queued: whether to show the window
        /// now, and the request to show it with, merged from every start since.
        fn take_show_request(request: &mut ShowRequest) -> ShowStep;

        /// On the Qt thread: the window was shown for another start.
        fn window_shown(how: Shown);

        /// On the Qt thread, from `attach_window`: the window system the window is on.
        fn platform_known(platform: Platform);

        /// On the Qt thread, when the last window has closed: later starts no longer reach it.
        fn window_closed();
    }

    unsafe extern "C++" {
        include!("cxx-qt-lib/qqmlengine.h");
        include!("my-drive/cpp/window_system.h");

        /// Qt's QML engine.
        #[namespace = ""]
        type QQmlEngine = cxx_qt_lib::QQmlEngine;

        /// See `window_system.h`.
        ///
        /// # Safety
        ///
        /// Changes the environment: call it only while the process has one thread.
        unsafe fn forget_launch_environment();
        /// See `window_system.h`.
        fn give_startup_id(startup_id: &str, time: u32);
        /// See `window_system.h`.
        fn attach_window(engine: Pin<&mut QQmlEngine>);
        /// See `window_system.h`.
        fn activate_shown_window(token: &str);
        /// See `window_system.h`.
        fn post_show_window();
        /// See `window_system.h`.
        fn alert_window();
        /// See `window_system.h`.
        fn post_quit();
        /// See `window_system.h`.
        fn largest_available_size(width: &mut i32, height: &mut i32) -> bool;
        /// See `window_system.h`.
        fn window_screen_available_size(width: &mut i32, height: &mut i32) -> bool;
    }
}

/// Requests from later starts, waiting for the window (see [`Deliveries`]).
static DELIVERIES: Deliveries = Deliveries::new();

/// The window system, once the window is attached.
static WINDOW_SYSTEM: OnceLock<WindowSystem> = OnceLock::new();

/// Spaces out the info lines about showing the window for other starts.
static SHOWN_LOG: Mutex<LogSpacing> = Mutex::new(LogSpacing::new());

/// Whether the application runs its event loop, so a quit may be posted to it. Held while one is
/// posted, so [`detach`] returns only once none is under way.
static RUNNING: Mutex<bool> = Mutex::new(false);

/// Removes the launch ids from the environment. The one call into C++ this crate wraps in
/// `unsafe` by hand.
///
/// # Safety
///
/// Changing the environment while another thread may read it is undefined behaviour: call it
/// only while the process has one thread ([`crate::launch::take`] checks that first).
pub(crate) unsafe fn forget_launch_environment() {
    // SAFETY: the caller guarantees the process has one thread.
    unsafe { ffi::forget_launch_environment() }
}

/// Before the window is first shown: on X11, hands Qt this start's startup id and its time.
pub fn give_startup_id(ids: &LaunchIds) {
    if let Some(id) = &ids.startup_id {
        ffi::give_startup_id(id, ids.startup_time().unwrap_or(0));
    }
}

/// After the engine has loaded the window: remembers it, and on Wayland activates it with this
/// start's token. From then on, requests of later starts reach it ([`deliver`]); one that came
/// earlier is carried out now.
pub fn attach(engine: Pin<&mut QQmlEngine>, ids: &LaunchIds) {
    ffi::attach_window(engine);
    if let Some(token) = &ids.activation_token {
        ffi::activate_shown_window(token);
    }
    let system = WINDOW_SYSTEM.get().copied().unwrap_or(WindowSystem::Other);
    DELIVERIES.open(system, ffi::post_show_window);
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = true;
}

/// As soon as the event loop has returned, before anything else: later requests are refused
/// ([`Closing`]), so a start that asks now opens a window of its own, and [`post_quit`] does
/// nothing. Returns once no request or quit is being queued.
pub fn detach() {
    DELIVERIES.close();
    *RUNNING.lock().unwrap_or_else(PoisonError::into_inner) = false;
}

/// A request of a later start, from the bus's thread: the window shows itself and asks for the
/// focus with `ids` (DESIGN §4.1). The start is answered once the Qt thread has taken the
/// request to show the window, or refused if the window closes first.
///
/// # Errors
///
/// [`Closing`] once the window is closing ([`detach`]).
pub fn deliver(ids: LaunchIds) -> Result<Answer, Closing> {
    DELIVERIES.deliver(ids, Instant::now(), ffi::post_show_window)
}

/// On the Qt thread: asks the desktop to point the user to the window, unless it is active
/// (DESIGN §7.3).
pub(super) fn alert() {
    ffi::alert_window();
}

/// The request the Qt thread shows the window with.
fn take_show_request(request: &mut ffi::ShowRequest) -> ffi::ShowStep {
    let ids = match DELIVERIES.take(Instant::now()) {
        Next::Show(ids) => ids,
        Next::Wait(wait) => {
            request.wait = whole_milliseconds(wait);
            return ffi::ShowStep::Wait;
        }
        Next::Nothing => return ffi::ShowStep::Nothing,
    };
    request.remove_message = ids.startup_remove_message().unwrap_or_default();
    request.token = ids.activation_token.unwrap_or_default();
    request.startup_id = ids.startup_id.unwrap_or_default();
    ffi::ShowStep::Show
}

/// `wait` in milliseconds, rounded up, so a timer of that length does not end before it.
fn whole_milliseconds(wait: Duration) -> i32 {
    i32::try_from(wait.as_micros().div_ceil(1000)).unwrap_or(i32::MAX)
}

/// The window was shown for another start: at info at most once per `LOG_SPACING`, as the
/// requests themselves are, and at debug otherwise.
fn window_shown(how: ffi::Shown) {
    let how = match how {
        ffi::Shown::WithToken => "activated with its launch token",
        ffi::Shown::WithoutToken => "no launch token, Qt asks for one",
        ffi::Shown::OnX11 => "raised and activated on X11",
        ffi::Shown::OnX11SequenceEnded => "raised and activated on X11, its startup sequence ended",
        // `Raised`; cxx's enums are open.
        _ => "raised and activated",
    };
    let line = SHOWN_LOG
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .line(Instant::now());
    if let Some(skipped) = line {
        info!(
            earlier_not_logged = skipped,
            "shown for another start: {how}"
        );
    } else {
        debug!("shown for another start: {how}");
    }
}

/// The window system the window is on.
fn platform_known(platform: ffi::Platform) {
    // Set once: a process has one Qt platform.
    let _ = WINDOW_SYSTEM.set(match platform {
        ffi::Platform::Wayland => WindowSystem::Wayland,
        ffi::Platform::X11 => WindowSystem::X11,
        _ => WindowSystem::Other,
    });
}

/// The window closed (the user closed it): from now on, later starts open their own window,
/// and so does one whose request was queued but not yet taken.
fn window_closed() {
    DELIVERIES.close();
}

/// From any thread: the application quits as if its window were closed. Later starts, and one
/// queued but not yet taken, are refused first, so none is answered that the window would not
/// show. False, and nothing is
/// done, before [`attach`] and after [`detach`].
pub fn post_quit() -> bool {
    let running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    if *running {
        DELIVERIES.close();
        ffi::post_quit();
    }
    *running
}

/// The size of the largest available area among the screens in logical pixels, or `None`
/// without a screen.
#[must_use]
pub fn largest_available_size() -> Option<(i32, i32)> {
    let (mut width, mut height) = (0, 0);
    ffi::largest_available_size(&mut width, &mut height).then_some((width, height))
}

/// The size of the available area of the screen the window is on, or `None` before the window
/// is attached or without a screen.
#[must_use]
pub fn window_screen_available_size() -> Option<(i32, i32)> {
    let (mut width, mut height) = (0, 0);
    ffi::window_screen_available_size(&mut width, &mut height).then_some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user closed the window: from then on every start is refused, and so opens its own.
    #[test]
    fn a_start_is_refused_once_the_user_closed_the_window() {
        assert!(deliver(LaunchIds::default()).is_ok());
        window_closed();
        assert!(matches!(deliver(LaunchIds::default()), Err(Closing)));
        // Nothing runs that a signal could ask to quit.
        assert!(!post_quit());
    }

    #[test]
    fn a_wait_is_rounded_up_to_whole_milliseconds() {
        for (wait, milliseconds) in [
            (Duration::from_micros(1), 1),
            (Duration::from_millis(500), 500),
            (Duration::from_micros(500_001), 501),
            (Duration::MAX, i32::MAX),
        ] {
            assert_eq!(whole_milliseconds(wait), milliseconds, "{wait:?}");
        }
    }

    /// The vendored protocol is the file its README records, byte for byte, and `build.rs`
    /// checks it against that same hash before it generates anything from it.
    #[test]
    fn the_protocol_hash_checked_is_the_one_recorded() {
        let readme = include_str!("../../cpp/protocols/README.md");
        let checked = env!("MY_DRIVE_PROTOCOL_SHA256_XDG_ACTIVATION_V1");
        assert_eq!(checked.len(), 64);
        assert!(
            readme.contains(&format!("| `xdg-activation-v1.xml` | `{checked}` |")),
            "{checked}"
        );
        let file = include_bytes!("../../cpp/protocols/xdg-activation-v1.xml");
        let actual = <sha2::Sha256 as sha2::Digest>::digest(file)
            .iter()
            .fold(String::new(), |hex, byte| format!("{hex}{byte:02x}"));
        assert_eq!(actual, checked);
    }
}
