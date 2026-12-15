//! `my-drive`, the window: a Qt Quick client of the daemon `my-drived` (ARCHITECTURE §4).
//!
//! The window decides nothing about files or accounts; it shows what the daemon says and sends
//! the user's requests to it. The Rust side holds every bit of state the views show, so the QML
//! only draws and reports input:
//!
//! - [`connection`]: the window's link to the daemon over D-Bus, a state machine and the task
//!   that runs it on Tokio; it activates the daemon once, at start, and again only when the user
//!   asks (DESIGN §4.5).
//! - [`appearance`]: light or dark, high contrast, reduced motion and the text scale, from the
//!   Settings portal, followed live (DESIGN §3).
//! - [`icons`]: the bundled Lucide icons turned into path data the views stroke in any colour.
//! - [`text`]: text from outside shown safely (cut to a bounded length, control characters and
//!   bidirectional overrides escaped, DESIGN §14).
//! - [`runtime`]: the one Tokio runtime the window's D-Bus work runs on.
//!
//! The window logs through `my_drive_log`, as the daemon does: one escaped, bounded line per
//! event (ARCHITECTURE §12).
//!
//! The cxx-qt bridge, the only code that touches Qt, lives in a private module and turns these
//! into `QObject`s for QML: `DaemonStatus`, `Appearance` and `IconSet`. [`network_guard`]
//! makes the QML engine refuse every network request (ARCHITECTURE §10).

pub mod appearance;
pub mod cache;
pub mod connection;
pub mod icons;
pub mod runtime;
pub mod text;

mod bridge;

pub use bridge::{disk_caches, network_guard, qt_messages};

/// The window's version, as in its `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The window's application id: its Wayland app id and the name of its desktop file
/// (ARCHITECTURE §4). The daemon's bus name is a different one, [`my_drive_ipc::BUS_NAME`].
pub const APP_ID: &str = "io.github.dogusp.MyDrive";

/// The URI of the QML module that holds the window's views, controls and Rust objects.
pub const QML_MODULE: &str = "io.github.dogusp.MyDrive";

/// Where `App.qml`, the window with its real link to the daemon, is in the Qt resources: the
/// module's default import path plus the file's path in the crate.
pub const APP_QML: &str = "qrc:/qt/qml/io/github/dogusp/MyDrive/qml/App.qml";
