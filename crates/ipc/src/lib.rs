//! The D-Bus interface between the my-drive daemon (`my-drived`) and its clients, the window
//! (`my-drive`) and the command-line tool (`my-drive-cli`).
//!
//! This crate owns the names on the bus ([`BUS_NAME`], [`OBJECT_PATH`], [`INTERFACE`]), the
//! client side ([`start_daemon`], [`OwnerCheck`], [`DaemonClient`], [`connect`],
//! [`watch_owner`], [`DaemonProxy`]), the server side ([`DaemonInterface`], [`Backend`],
//! [`CallerPolicy`], [`serve`], [`emit`]) and the values it carries ([`types`]), so both ends are
//! always built from one definition (ARCHITECTURE §4).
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
//!   `UnitFiles::trusting`, `SystemBus::at`), to take the test program for the daemon's own
//!   caller (`CallerPolicy::trusting`), and a fake core (`testing::FakeBackend`,
//!   `DaemonInterface::for_tests`). Enabled only from dev-dependencies.
//! - `dev-unchecked-daemon`: together with debug assertions (both are needed, since packagers can
//!   turn debug assertions on in a release build), lets [`OwnerCheck::for_this_program`] skip the
//!   check when [`DEVELOPMENT_VARIABLE`] is `1`. Not a default feature; a shipped program's
//!   normal build never enables it (a CI check).
//!
//! # The interface, `io.github.dogusp.MyDrive.Daemon1`
//!
//! DESIGN §15.8 decides what the window needs; this is how it is carried. Records are `a{sv}`
//! dictionaries and choices snake-case strings ([`types`]), so a later version adds keys and
//! values without a new interface name; a client reads what it does not know as `Unknown`.
//! "Any" members answer every admitted caller, "own" members only our own window and CLI
//! ([`CallerPolicy`]); everything else gets `io.github.dogusp.MyDrive.Error.NotAllowed`.
//!
//! | Member | Kind | Signature | Who | Meaning |
//! | --- | --- | --- | --- | --- |
//! | `Version` | property, constant | `s` | any | the daemon's version, as in its `Cargo.toml` |
//! | `Providers` | property, constant | `a(ss)` | any | `(id, name)` of the providers: `("onedrive", "OneDrive")` |
//! | `RedirectUri` | property, constant | `s` | any | the redirect address a user's own client id registers (`http://localhost`) |
//! | `ListAccounts` | method | `() → aa{sv}` | any | [`types::AccountSummary`] per account, in the order added |
//! | `AccountStatus` | method | `(s account) → a{sv}` | any | [`types::AccountStatus`] |
//! | `AccountStorage` | method | `(s account) → a{sv}` | any | [`types::AccountStorage`] |
//! | `AccountDetails` | method | `(s account) → a{sv}` | any | [`types::AccountDetails`] |
//! | `AccountProblem` | method | `(s account) → a{sv}` | own | [`types::AccountProblem`]: the details behind an error state |
//! | `CheckNow` | method | `(s account) → ()` | any | check the sign-in and the storage now; ignored while one runs or within 30 s of the last |
//! | `CheckSecretStore` | method | `() → a{sv}` | any | [`types::SecretStoreState`] |
//! | `UnlockKeyring` | method | `() → ()` | any | ask the store to unlock (or create) its default keyring; returns at once |
//! | `BeginSignIn` | method | `(s provider, s client_id) → s id` | own | add an account; `client_id` empty for the built-in one |
//! | `CancelSignIn` | method | `(s id) → ()` | own | stop a sign-in this connection started |
//! | `SignInAddress` | method | `(s id) → s` | own | the sign-in page's address, for **Copy sign-in address** |
//! | `ReauthenticateAccount` | method | `(s account) → s id` | own | sign an account in again, as the same account only |
//! | `SetClientId` | method | `(s account, s client_id) → s id` | own | sign in again with another client id (empty: built-in); kept only when it succeeds |
//! | `RenameAccount` | method | `(s account, s name) → s` | own | [`types::RenameResult`] |
//! | `SignOut` | method | `(s account, s when_store_unreachable) → s id` | own | `refuse` or `defer` ([`types::WhenStoreUnreachable`]) |
//! | `CancelSignOut` | method | `(s id) → ()` | own | stop a sign-out while its sign-in is not deleted yet |
//! | `ReportView` | method | `(s account, s page, b focused) → ()` | own | what the window shows ([`types::Page`]); `account` empty for none |
//! | `FolderTreeStatus` | method | `(s account) → a{sv}` | any | [`types::FolderTreeStatus`]: how far the folder tree can be trusted, no names |
//! | `FolderTreeSummary` | method | `(s account) → a{sv}` | own | [`types::FolderTreeSummary`]: folders, files and bytes, and what of them is kept |
//! | `ListRemoteFolders` | method | `(s account, s folder, s after_name, s after_id, u limit) → a{sv}` | own | [`types::RemoteFolderPage`]: a folder (empty: the top level) and up to 500 of its subfolders, after the one named |
//! | `FindRemoteFolder` | method | `(s account, as path) → a{sv}` | own | [`types::FoundFolder`]: the folder at a path a person typed |
//! | `ListUnusableItems` | method | `(s account, s after_id, u limit) → a{sv}` | own | [`types::UnusableItemPage`]: what has no place in the tree, and why |
//! | `Selection` | method | `(s account) → a{sv}` | own | [`types::Selection`]: the excluded folders' ids |
//! | `SetSelection` | method | `(s account, as excluded) → ()` | own | replace them, at most 10,000, all or none; stored only, until M5 syncs by them |
//! | `DismissTreeNotice` | method | `(s account) → ()` | own | the user has seen `FolderTreeStatus`' `notice` |
//! | `ProposedSyncRoot` | method | `(s account) → s` | own | the path proposed for the sync folder |
//! | `CheckSyncRoot` | method | `(s account, s path) → a{sv}` | own | [`types::FolderCheck`]: whether a folder can be the sync folder, with a `check_token` |
//! | `FinishSetup` | method | `(s account, s check_token, as excluded) → a{sv}` | own | [`types::SetupAnswer`]: make the checked folder the sync folder and start syncing |
//! | `LocateSyncRoot` | method | `(s account, s path) → a{sv}` | own | [`types::FolderCheck`]: the sync folder found again (`same`, and it goes on), or another |
//! | `UseSyncRoot` | method | `(s account, s check_token) → a{sv}` | own | [`types::SetupAnswer`]: sync with the checked folder in place of the account's, as a merge |
//! | `DownloadAgain` | method | `(s account) → a{sv}` | own | [`types::SetupAnswer`]: download everything again into a folder that is gone or was emptied |
//! | `ContinueWithFolder` | method | `(s account) → a{sv}` | own | [`types::SetupAnswer`]: go on with a folder that lost only its marker |
//! | `PrepareAdoptDrive` | method | `(s account) → a{sv}` | own | [`types::DriveAdoption`]: what syncing with the drive that replaced the account's means |
//! | `AdoptReplacedDrive` | method | `(s account, s drive_token) → s` | own | [`types::AdoptResult`]: sync with that drive, as a merge |
//! | `SyncRootStatus` | method | `(s account) → a{sv}` | any | [`types::SyncRootStatus`]: free space, and the trash |
//! | `SyncProgress` | method | `(s account) → a{sv}` | any | [`types::SyncProgress`]: what syncs right now |
//! | `Activity` | method | `(s account, t before, u limit) → a{sv}` | any | [`types::ActivityPage`]: what was done, the newest first, before that entry (0: from the newest) |
//! | `SyncIssues` | method | `(s account) → a{sv}` | any | [`types::SyncIssues`]: what does not sync, counted by group, no names |
//! | `SyncIssueItems` | method | `(s account, s group, s section, s after_id, u limit) → a{sv}` | own | [`types::IssuePage`]: the files of one group |
//! | `RetrySyncIssues` | method | `(s account, s group) → ()` | any | try a group again in the next sync |
//! | `DismissSyncIssues` | method | `(s account, s group) → ()` | own | the user has seen a group's news |
//! | `SafetyStops` | method | `(s account) → aa{sv}` | any | [`types::SafetyStop`] for each decision that waits, in the order to look at them |
//! | `SafetyStopFiles` | method | `(s account, s stop, u offset, u limit, s sort) → a{sv}` | own | [`types::StopFilePage`], sorted by [`types::StopSort`] |
//! | `ResolveSafetyStop` | method | `(s account, s stop, s choice) → s` | own | [`types::StopAnswer`] to a [`types::StopChoice`], for exactly the stop's files |
//! | `Pause`, `Resume` | method | `(s account) → ()` | any | stop syncing, over restarts too, and go on |
//! | `OpenSyncRoot` | method | `(s account, s activation_token) → s` | any | [`types::ShowResult`]: open the sync folder in the file manager |
//! | `ShowInFolder` | method | `(s account, s path, s activation_token) → s` | any | [`types::ShowResult`]: show something in the sync folder there; it is never opened |
//! | `AccountsChanged` | signal, to all | `()` | | the list changed: read `ListAccounts` again |
//! | `AccountChanged` | signal, to all | `(s account)` | | an account's status, storage, details, safety stops, or its folder's disk and trash changed |
//! | `FolderTreeChanged` | signal, to all | `(s account)` | | the tree, its status or the excluded folders changed; at most about once a second while a drive is listed |
//! | `SyncProgressChanged` | signal, to all | `(s account)` | | `SyncProgress` changed; at most twice a second, as the two below |
//! | `ActivityChanged` | signal, to all | `(s account)` | | something was done |
//! | `SyncIssuesChanged` | signal, to all | `(s account)` | | the files that do not sync changed |
//! | `SignInProgress` | signal, to the caller only | `(s id, s step, a{sv} data)` | | [`types::SignInStep`] |
//! | `SignOutProgress` | signal, to the caller only | `(s id, s step, a{sv} data)` | | [`types::SignOutStep`] |
//!
//! Progress signals are sent with the destination set to the connection that started the
//! operation (a unicast signal): they carry e-mail addresses and Microsoft's messages, which are
//! own-only. A client subscribes to them before it starts the operation. Ids are 32 hexadecimal
//! digits ([`types::is_id`]); an operation id belongs to the connection that got it.
//!
//! The daemon's errors ([`DaemonError`]): `NotAllowed`, `UnknownAccount`, `UnknownSignIn`,
//! `UnknownSignOut`, `InvalidArgument`, `Busy`, `TooManyAccounts`, `TooManySignIns`,
//! `UnknownFolder`, `TreeNotReady`, `NoSyncRoot`, `HasSyncRoot`, `UnknownCheck`, `UnknownStop`,
//! `NotReplaced`, `Failed`, all under [`ERROR_PREFIX`].
//!
//! The interface carries names, states and progress, never tokens, pre-authenticated URLs or
//! file contents. Every argument a method receives is untrusted input: ids are checked for their
//! shape, choices parsed, texts bounded before the core sees them.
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

mod caller;
mod client;
mod error;
mod owner;
mod server;
#[cfg(feature = "test-support")]
pub mod testing;
pub mod types;

pub use caller::{Admitted, CallerPolicy, OWN_PROGRAMS, Refusal};
pub use client::{
    Activation, CONNECT_TIMEOUT, DaemonClient, DaemonProxy, OwnerStream, Started, connect,
    connect_on, start_daemon, watch_owner,
};
pub use error::{DaemonError, Error};
pub use owner::{
    CheckedOwner, DEVELOPMENT_VARIABLE, FileDistrust, OwnerCheck, OwnerError, SYSTEM_UNIT_FOLDERS,
    SystemBus, UNIT, UnitFiles, Verification,
};
pub use server::{About, Backend, BoxFuture, DaemonInterface, Event, Registration, emit, serve};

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
