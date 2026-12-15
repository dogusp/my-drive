//! The D-Bus interface between the my-drive daemon (`my-drived`) and its clients, the window
//! (`my-drive`) and the command-line tool (`my-drive-cli`).
//!
//! This crate owns the names on the bus ([`BUS_NAME`], [`OBJECT_PATH`], [`INTERFACE`]), the
//! client side ([`start_daemon`], [`OwnerCheck`], [`DaemonClient`], [`connect`],
//! [`watch_owner`], [`DaemonProxy`]) and the server side ([`DaemonInterface`], [`serve`]) of the
//! interface, so both ends are always built from one definition (ARCHITECTURE §4).
//!
//! # Trusting the name's owner
//!
//! A client sends the daemon nothing before it knows the owner of [`BUS_NAME`] is our daemon:
//! [`OwnerCheck::check`] asks the user's systemd manager, vouched for by the system's, which unit
//! the owner's process runs in (see [`OwnerCheck`]), and [`DaemonClient`], the way the window and
//! the CLI call the daemon, is made only from the [`CheckedOwner`] it returns, on the bus it was
//! checked on, and sends every call to that owner's unique name. A [`DaemonProxy`] made by hand
//! calls whoever owns the well-known name: the workspace's `clippy.toml` refuses
//! `DaemonProxy::new` and `DaemonProxy::builder` outside [`DaemonClient::proxy`], and the tests of
//! the interface itself mark each use they make. Starting the daemon goes to the bus alone
//! ([`start_daemon`], `StartServiceByName`), never to the owner.
//!
//! # Features
//!
//! - `test-support`: the constructors tests use to trust their own unit folders and a fake
//!   system bus (`OwnerCheck::systemd_trusting`, `OwnerCheck::with_timeout`,
//!   `UnitFiles::trusting`, `SystemBus::at`). Enabled only from dev-dependencies.
//! - `dev-unchecked-daemon`: together with debug assertions (both are needed, since packagers can
//!   turn debug assertions on in a release build), lets [`OwnerCheck::for_this_program`] skip the
//!   check when [`DEVELOPMENT_VARIABLE`] is `1`. Not a default feature; a shipped program's
//!   normal build never enables it (a CI check).
//!
//! # The interface, `io.github.dogusp.MyDrive.Daemon1`
//!
//! | Member | Kind | Type | Meaning |
//! | --- | --- | --- | --- |
//! | `Version` | read-only property, never changes | `s` | the daemon's version, as in its `Cargo.toml` |
//!
//! The interface carries file names, states and progress, never tokens, pre-authenticated URLs or
//! file contents. Every argument a method receives is untrusted input.
//!
//! # Error names
//!
//! The daemon's own errors are named under [`ERROR_PREFIX`] (`io.github.dogusp.MyDrive.Error.*`),
//! never `org.freedesktop.DBus.Error.*`: zbus keeps only the name of an
//! `org.freedesktop.DBus.Error.*` reply, not who sent it, so the client tells the bus's answers
//! from the daemon's by name alone ([`Error`] lists how). The only
//! `org.freedesktop.DBus.Error.*` answers the daemon gives are those its object server gives to a
//! call it does not understand (`UnknownMethod`, `UnknownProperty`, `InvalidArgs`…), which the
//! client counts as the daemon's. The server's tests check every way the interface can fail.
//!
//! # Owning the name is the lock
//!
//! One daemon runs per user session: [`serve`] asks the bus for [`BUS_NAME`] without queueing and
//! without allowing replacement, so a second daemon gets [`Error::AlreadyRunning`] and no other
//! program can take the name away while the daemon holds it.

mod client;
mod error;
mod owner;
mod server;

pub use client::{
    Activation, CONNECT_TIMEOUT, DaemonClient, DaemonProxy, OwnerStream, Started, connect,
    connect_on, start_daemon, watch_owner,
};
pub use error::Error;
pub use owner::{
    CheckedOwner, DEVELOPMENT_VARIABLE, FileDistrust, OwnerCheck, OwnerError, SYSTEM_UNIT_FOLDERS,
    SystemBus, UNIT, UnitFiles, Verification,
};
pub use server::{DaemonInterface, Registration, serve};

/// The prefix of the names of the daemon's own D-Bus errors; see "Error names" above.
pub const ERROR_PREFIX: &str = "io.github.dogusp.MyDrive.Error.";

/// The daemon's answer to a call only our own window and CLI may make, from a caller it does not
/// take for ours (DESIGN §4.5): [`Error::NotAllowed`] on the client side.
pub const NOT_ALLOWED: &str = "io.github.dogusp.MyDrive.Error.NotAllowed";

/// The well-known bus name the daemon owns on the session bus.
///
/// The window's application id, `io.github.dogusp.MyDrive`, is a different name: it belongs to
/// the window, which uses it to stay single-instance.
pub const BUS_NAME: &str = "io.github.dogusp.MyDrive.Daemon";

/// The object path at which the daemon serves [`INTERFACE`].
pub const OBJECT_PATH: &str = "/io/github/dogusp/MyDrive/Daemon";

/// The name of the daemon's D-Bus interface. The trailing `1` is its major version: a change
/// that breaks existing clients gets a new interface name, `Daemon2`, served alongside.
pub const INTERFACE: &str = "io.github.dogusp.MyDrive.Daemon1";
