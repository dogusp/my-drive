//! `WindowMemory`, the `QObject` that gives the window the size and state it opens with and
//! hears about every change of them (DESIGN §4.1). The decisions are [`crate::window_state`]'s:
//! what is read, how it is fitted to the screen, which sizes are kept; `main` writes the file
//! when the window closes ([`crate::window_state::save_current`]).

use std::pin::Pin;

use cxx_qt::CxxQtType as _;

use crate::window_state::{self, Size, Visibility, WindowState};

#[cxx_qt::bridge]
pub(crate) mod qobject {
    extern "RustQt" {
        /// The window's remembered size. One per window, created by `App.qml`.
        #[qobject]
        #[qml_element]
        #[qproperty(i32, width, READ, NOTIFY)]
        #[qproperty(i32, height, READ, NOTIFY)]
        #[qproperty(bool, maximized, READ, CONSTANT)]
        type WindowMemory = super::WindowMemoryRust;

        /// The window's size (logical pixels) or visibility (`Window.visibility`) changed.
        #[qinvokable]
        fn report(self: &WindowMemory, width: i32, height: i32, visibility: i32);

        /// The window moved to another screen (`Window.screen` changed): until the user resizes
        /// it, the remembered size is fitted to that screen again, and `width` and `height`
        /// change when that gives another size.
        #[qinvokable]
        #[cxx_name = "screenChanged"]
        fn screen_changed(self: Pin<&mut WindowMemory>);

        /// The window's first frame has been shown: a size reported from now on is the user's
        /// (before it, the window system's, as it maps the window).
        #[qinvokable]
        fn shown(self: &WindowMemory);
    }

    impl cxx_qt::Initialize for WindowMemory {}
}

/// The Rust side of `WindowMemory`: what the window opens with.
pub struct WindowMemoryRust {
    width: i32,
    height: i32,
    maximized: bool,
}

impl Default for WindowMemoryRust {
    fn default() -> Self {
        Self::from(&WindowState::default())
    }
}

impl From<&WindowState> for WindowMemoryRust {
    fn from(state: &WindowState) -> Self {
        Self {
            width: side(state.size.width),
            height: side(state.size.height),
            maximized: state.maximized,
        }
    }
}

fn side(value: u32) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// A screen's available area as a [`Size`]; `None` when it is empty: Qt's placeholder screen,
/// which stands in while a Wayland compositor has no output (as when Qt reconnects to a
/// compositor that restarted), is no screen to fit the window to.
fn size((width, height): (i32, i32)) -> Option<Size> {
    Some(Size {
        width: u32::try_from(width).ok().filter(|width| *width > 0)?,
        height: u32::try_from(height).ok().filter(|height| *height > 0)?,
    })
}

impl cxx_qt::Initialize for qobject::WindowMemory {
    /// Reads what was remembered, fits it to the largest available area among the screens (the
    /// screen the window will open on is not known before it is shown; it is refitted once it
    /// is, see `screenChanged`) and starts following the window.
    fn initialize(mut self: Pin<&mut Self>) {
        let remembered = window_state::home()
            .map(|home| window_state::load(&home))
            .unwrap_or_default();
        let screen = super::window_system::largest_available_size().and_then(size);
        let opened = window_state::fit(remembered.size, screen);
        tracing::info!(
            width = opened.width,
            height = opened.height,
            remembered_width = remembered.size.width,
            remembered_height = remembered.size.height,
            maximized = remembered.maximized,
            "the window opens with its remembered size"
        );
        *self.as_mut().rust_mut() = WindowMemoryRust {
            width: side(opened.width),
            height: side(opened.height),
            maximized: remembered.maximized,
        };
        window_state::begin(remembered, opened);
    }
}

impl qobject::WindowMemory {
    #[allow(
        clippy::unused_self,
        reason = "an invokable is called on its object; what it hears is the window's, not the object's"
    )]
    fn report(&self, width: i32, height: i32, visibility: i32) {
        tracing::debug!(
            width,
            height,
            visibility,
            "the window system reports the window"
        );
        window_state::report(width, height, Visibility::from_qt(visibility));
    }

    #[allow(
        clippy::unused_self,
        reason = "an invokable is called on its object; what it hears is the window's, not the object's"
    )]
    fn shown(&self) {
        tracing::debug!("the window's first frame is shown");
        window_state::shown();
    }

    fn screen_changed(mut self: Pin<&mut Self>) {
        let available = super::window_system::window_screen_available_size().and_then(size);
        if let Some(fitted) = window_state::refit(available) {
            tracing::debug!(
                width = fitted.width,
                height = fitted.height,
                "the window's remembered size was fitted to its new screen"
            );
            {
                let mut rust = self.as_mut().rust_mut();
                rust.width = side(fitted.width);
                rust.height = side(fitted.height);
            }
            self.as_mut().width_changed();
            self.as_mut().height_changed();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_screen_is_no_screen_to_fit_to() {
        assert_eq!(size((0, 0)), None);
        assert_eq!(size((1280, 0)), None);
        assert_eq!(size((-1, 800)), None);
        assert_eq!(
            size((1280, 800)),
            Some(Size {
                width: 1280,
                height: 800
            })
        );
    }
}
