//! The window system's part of single instance and of the remembered size, in C++
//! (`app/cpp/window_system.*`): the launch ids taken out of the environment and handed to the
//! compositor or the X server, the window shown for another start, the screens' sizes, and the
//! quit a signal asks for (DESIGN §4.1). What to do is decided in Rust ([`crate::launch`],
//! [`crate::single_instance`], [`crate::window_state`]); these functions carry it out.

use std::{
    pin::Pin,
    sync::{Mutex, PoisonError},
    time::Instant,
};

use cxx_qt_lib::QQmlEngine;

use crate::{
    launch::LaunchIds,
    single_instance::{Answer, Closing, Deliveries},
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
    }

    extern "Rust" {
        /// On the Qt thread, in the call `post_show_window` queued: the request to show the
        /// window with, merged from every start since; false when there is none.
        fn take_show_request(request: &mut ShowRequest) -> bool;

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
        fn post_quit();
        /// See `window_system.h`.
        fn largest_available_size(width: &mut i32, height: &mut i32) -> bool;
        /// See `window_system.h`.
        fn window_screen_available_size(width: &mut i32, height: &mut i32) -> bool;
    }
}

/// Requests from later starts, waiting for the window (see [`Deliveries`]).
static DELIVERIES: Deliveries = Deliveries::new();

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
    DELIVERIES.open(ffi::post_show_window);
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

/// The request the Qt thread shows the window with.
fn take_show_request(request: &mut ffi::ShowRequest) -> bool {
    let Some(ids) = DELIVERIES.take() else {
        return false;
    };
    request.remove_message = ids.startup_remove_message().unwrap_or_default();
    request.token = ids.activation_token.unwrap_or_default();
    request.startup_id = ids.startup_id.unwrap_or_default();
    true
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
