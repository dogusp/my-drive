//! The cxx-qt bridge: the `QObject`s QML sees, each a thin layer over a Rust type.
//!
//! - `Accounts` (`accounts`): the account screens, for `Workspace.qml` and its pages.
//! - `DaemonStatus` (`daemon_status`): the window's link to the daemon, for `Main.qml`.
//! - `Appearance` (`appearance`): light or dark, contrast, motion and text scale, for `Theme`.
//! - `IconSet` (`icon_set`): the bundled icons' path data, for the `Icon` control.
//! - [`network_guard`]: the C++ guard that refuses every network request of the QML engine.
//! - [`qt_messages`]: Qt's own messages, sent to the window's log.
//! - `WindowMemory` (`window_memory`): the size and state the window opens with, for `Main.qml`.
//! - [`window_system`]: the launch ids handed to the compositor or the X server, the window
//!   raised for another start, the screens' sizes, the quit a signal asks for.
//!
//! These modules translate types and threads and nothing more: every decision is in the
//! modules they wrap. They are the only place unsafe code is allowed, and only because the
//! `#[cxx_qt::bridge]` macro declares `unsafe extern "C++"` blocks and generates the FFI glue.
//! One call is written by hand in an `unsafe` block, with its safety contract: removing the
//! launch ids from the environment (`window_system::forget_launch_environment`), which is sound
//! only while the process has one thread.

#![allow(
    unsafe_code,
    reason = "cxx-qt's generated FFI glue; no hand-written unsafe code (see the module docs)"
)]
#![allow(
    clippy::unnecessary_box_returns,
    reason = "cxx-qt generates the constructors that box each QObject's Rust struct"
)]
#![allow(
    unreachable_pub,
    reason = "cxx-qt generates `pub` items and needs the Rust structs `pub`; the module is private"
)]

pub(crate) mod accounts;
pub(crate) mod appearance;
pub(crate) mod daemon_status;
mod desktop;
pub mod disk_caches;
pub(crate) mod icon_set;
pub mod network_guard;
pub mod qt_messages;
#[cfg(test)]
mod test_objects;
pub(crate) mod window_memory;
pub mod window_system;
