//! Opening the sign-in page in the user's browser, from the daemon (ARCHITECTURE §4, §8).
//!
//! 1. **The OpenURI portal** (`org.freedesktop.portal.OpenURI.OpenURI` on
//!    `org.freedesktop.portal.Desktop`): the freedesktop way for any app, sandboxed or not. The
//!    portal starts the user's default browser outside our process, so the browser neither
//!    inherits the daemon unit's sandbox nor dies with the daemon.
//! 2. **`xdg-open`, when the portal cannot do it**: no portal on the bus (some window-manager
//!    sessions), a portal without OpenURI, or a portal that answered with an error. Never after
//!    the user closed the portal's own chooser (that is their answer), never when the portal
//!    accepted the request but did not answer in time (a chooser may still be open: a second
//!    browser would be one too many), and never in the Flatpak, where `xdg-open` is a front for
//!    the same portal. A portal call that does not return within the call timeout counts as no
//!    portal (the request never reached a chooser), so the fallback runs; a call the bus ends
//!    with `NoReply` (the portal quit while it held the request) counts as not answered in time.
//!    `xdg-open` runs in a transient systemd user service of its own
//!    (`app-io.github.dogusp.MyDrive-xdg\x2dopen@<random>.service`, `Type=exec`,
//!    `ExitType=cgroup`, `CollectMode=inactive-or-failed`), so a browser it starts lives in its
//!    own unit, outside the daemon's sandbox and lifetime, and nothing of it is left once it
//!    ends. Its command line goes to systemd as `ExecStartEx` with the `no-env-expand` flag, so
//!    systemd passes every argument as it is; the daemon's `DISPLAY` and `WAYLAND_DISPLAY` go
//!    with it as `Environment=`, for desktops that do not import them into the user manager.
//!    Only where no systemd user manager is on the bus (a distribution without systemd, where
//!    the daemon has no unit sandbox either) is it a child process, in a process group of its
//!    own.
//!
//! When nothing opened a browser, [`Browser::open`] returns [`NotOpened`], which the window
//! shows as "my-drive couldn't open a browser" with the address to copy (`docs/DESIGN.md` §7.3).
//!
//! Only [`SignInAddress`]es are opened: Microsoft's authorize addresses on [`SIGN_IN_HOST`],
//! checked when one is made. The address itself is never logged; it holds the sign-in's `state`
//! and PKCE challenge.

use std::{
    ffi::OsString,
    fmt,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    pin::pin,
    process::Stdio,
    time::Duration,
};

use futures_util::StreamExt;
use zbus::{
    Connection, MessageStream, OwnedObjectPath, OwnedVariant, Variant, message::Type as MessageType,
};

/// The only host a sign-in address may point to: Microsoft's identity platform.
pub const SIGN_IN_HOST: &str = "login.microsoftonline.com";

/// The longest sign-in address accepted, in bytes. Microsoft's authorize addresses are a few
/// hundred bytes; browsers and portals handle far more, but nothing of ours needs it.
pub const SIGN_IN_ADDRESS_MAX: usize = 8192;

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const OPEN_URI_INTERFACE: &str = "org.freedesktop.portal.OpenURI";
const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const SYSTEMD_NAME: &str = "org.freedesktop.systemd1";
const SYSTEMD_PATH: &str = "/org/freedesktop/systemd1";
const MANAGER_INTERFACE: &str = "org.freedesktop.systemd1.Manager";
const UNIT_INTERFACE: &str = "org.freedesktop.systemd1.Unit";
const SERVICE_INTERFACE: &str = "org.freedesktop.systemd1.Service";
const PROPERTIES_INTERFACE: &str = "org.freedesktop.DBus.Properties";
const BUS_NAME: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";

/// How long the portal may take to answer a request it accepted, by default.
pub const PORTAL_TIMEOUT: Duration = Duration::from_secs(60);

/// How long one call to the portal or to systemd may take, by default: a little under the
/// reference bus's own 25 seconds, so ours ends first and is told from the bus's `NoReply`.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// The variables of the daemon's environment the `xdg-open` unit gets: what a browser needs to
/// find the display, which some sessions do not import into the systemd user manager. The
/// manager itself sets `XDG_RUNTIME_DIR` for every unit.
pub const DISPLAY_VARIABLES: &[&str] = &["DISPLAY", "WAYLAND_DISPLAY"];

/// How long `xdg-open` is watched for an early failure, by default. One that still runs after
/// this is starting a browser (some wait for it to quit), so it counts as opened.
pub const LAUNCH_GRACE: Duration = Duration::from_secs(5);

/// How often the transient unit's state is read while it is watched.
const UNIT_POLL: Duration = Duration::from_millis(100);

/// `waitid`'s code for a process that exited (`CLD_EXITED`), as systemd reports it.
const CLD_EXITED: i32 = 1;

/// systemd's exit status for a program it could not execute (`EXIT_EXEC`).
const EXIT_EXEC: i32 = 203;

/// A sign-in address that may be opened: Microsoft's authorize endpoint,
/// `https://login.microsoftonline.com/{tenant}/oauth2/v2.0/authorize`, optionally followed by
/// `?` and a query, at most [`SIGN_IN_ADDRESS_MAX`] bytes.
///
/// - The host is a byte prefix followed by `/`, so it is exactly [`SIGN_IN_HOST`]: nothing
///   before it can be read as a user name, nothing after it as a port or another host.
/// - The tenant is `common`, `organizations`, `consumers` or a GUID; the rest of the path is
///   exactly `oauth2/v2.0/authorize`.
/// - Only the characters RFC 3986 allows in a path and a query are accepted: letters, digits,
///   `-._~`, `!&'()*+,;=`, `:@/?`, and `%` followed by two hex digits. Everything else is
///   refused, `$` included (systemd and shells give it a meaning), and so are `#`, `[`, `]`,
///   `\`, spaces, control characters and anything outside ASCII, so no browser or launcher
///   can read the address differently from this check.
#[derive(Clone, PartialEq, Eq)]
pub struct SignInAddress(String);

/// Why an address is not a [`SignInAddress`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AddressRefused {
    /// It does not start with `https://login.microsoftonline.com/`.
    #[error("the address is not an https address on {SIGN_IN_HOST}")]
    NotSignInHost,
    /// It is longer than [`SIGN_IN_ADDRESS_MAX`] bytes.
    #[error("the address is longer than {SIGN_IN_ADDRESS_MAX} bytes")]
    TooLong,
    /// It holds a character RFC 3986 does not allow in a path or query, a `$`, or a `%` not
    /// followed by two hex digits.
    #[error("the address holds a character that is not allowed in a sign-in address")]
    BadCharacter,
    /// Its path is not `/{tenant}/oauth2/v2.0/authorize` with a tenant of `common`,
    /// `organizations`, `consumers` or a GUID.
    #[error("the address is not Microsoft's authorize endpoint")]
    NotAuthorizeEndpoint,
}

impl SignInAddress {
    /// Checks `address`.
    ///
    /// # Errors
    ///
    /// [`AddressRefused`] says which rule it breaks.
    pub fn new(address: &str) -> Result<Self, AddressRefused> {
        if address.len() > SIGN_IN_ADDRESS_MAX {
            return Err(AddressRefused::TooLong);
        }
        let prefix = concat!("https://", "login.microsoftonline.com", "/");
        let Some(rest) = address.strip_prefix(prefix) else {
            return Err(AddressRefused::NotSignInHost);
        };
        if !uri_characters(rest) {
            return Err(AddressRefused::BadCharacter);
        }
        let path = rest.split_once('?').map_or(rest, |(path, _query)| path);
        match path.split('/').collect::<Vec<_>>().as_slice() {
            [tenant, "oauth2", "v2.0", "authorize"] if is_tenant(tenant) => {
                Ok(Self(address.to_owned()))
            }
            _ => Err(AddressRefused::NotAuthorizeEndpoint),
        }
    }

    /// The address as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SignInAddress {
    /// Shows the path only: the query holds the sign-in's `state` and PKCE challenge.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.0.split('?').next().unwrap_or_default();
        if path.len() == self.0.len() {
            f.debug_tuple("SignInAddress").field(&path).finish()
        } else {
            f.debug_tuple("SignInAddress")
                .field(&format_args!("{path}?…"))
                .finish()
        }
    }
}

/// Whether `text` holds only what RFC 3986 allows in a path and a query, without `$`, and every
/// `%` starts a percent-encoded byte.
fn uri_characters(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut index = 0;
    while let Some(&byte) = bytes.get(index) {
        match byte {
            b'%' => {
                let encoded = bytes.get(index + 1..index + 3);
                if !encoded.is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit)) {
                    return false;
                }
                index += 3;
                continue;
            }
            // Unreserved, sub-delimiters but `$`, and what a path and a query add.
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'.'
            | b'_'
            | b'~'
            | b'!'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b';'
            | b'='
            | b':'
            | b'@'
            | b'/'
            | b'?' => {}
            _ => return false,
        }
        index += 1;
    }
    true
}

/// Whether `tenant` is one Microsoft's authorize endpoint takes for a public client:
/// `common`, `organizations`, `consumers`, or a directory's GUID.
fn is_tenant(tenant: &str) -> bool {
    if matches!(tenant, "common" | "organizations" | "consumers") {
        return true;
    }
    let groups: Vec<&str> = tenant.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, length)| {
            group.len() == length && group.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
}

/// What opened the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opened {
    /// The OpenURI portal.
    Portal,
    /// `xdg-open`, in a transient systemd user service of its own.
    XdgOpenUnit,
    /// `xdg-open`, as a child process (no systemd user manager on the bus).
    XdgOpenProcess,
}

/// Nothing opened a browser: the window shows "my-drive couldn't open a browser" and offers the
/// address to copy (`docs/DESIGN.md` §7.3).
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NotOpened {
    /// The user closed the chooser the portal showed. Nothing else is tried.
    #[error("the browser chooser was closed")]
    Cancelled,
    /// The portal accepted the request but did not answer within its time; nothing else is
    /// tried, because a chooser may still be open.
    #[error("the desktop did not answer the request to open a browser in time")]
    PortalTimedOut,
    /// Neither the portal nor the fallback could open it. `fallback` is `None` where there is
    /// no fallback (the Flatpak).
    #[error("no browser could be opened")]
    Failed {
        /// Why the portal could not.
        portal: PortalFailure,
        /// Why `xdg-open` could not, when it was tried.
        fallback: Option<FallbackFailure>,
    },
}

/// Why the OpenURI portal did not open the address.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PortalFailure {
    /// No portal answers on the bus, or the one there has no OpenURI.
    #[error("no OpenURI portal is available")]
    Absent(#[source] Box<zbus::Error>),
    /// The portal refused the request with an error.
    #[error("the OpenURI portal refused the request")]
    Refused(#[source] Box<zbus::Error>),
    /// The portal tried and failed (its response code 2, or another it does not define).
    #[error("the OpenURI portal could not open the address (response {0})")]
    Failed(u32),
    /// The portal did not return from the call within the call timeout: it never got as far as
    /// showing anything.
    #[error("the OpenURI portal did not answer the call")]
    NotAnswered,
    /// The request could not be sent or followed (our bus connection failed).
    #[error("the request to the OpenURI portal failed")]
    Bus(#[source] Box<zbus::Error>),
}

/// Why `xdg-open` did not open the address.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FallbackFailure {
    /// `xdg-open` is not installed (the `xdg-utils` package).
    #[error("`xdg-open` is not installed")]
    NotInstalled,
    /// It exited with this status (3: no tool to open it with, 4: the tool failed).
    #[error("`xdg-open` exited with status {0}")]
    Exited(i32),
    /// It was killed by this signal.
    #[error("`xdg-open` was killed by signal {0}")]
    Killed(i32),
    /// systemd refused to start it, or its unit could not be followed.
    #[error("systemd could not start `xdg-open`")]
    Systemd(#[source] Box<zbus::Error>),
    /// systemd did not answer a call within the call timeout.
    #[error("systemd did not answer in time")]
    SystemdTimedOut,
    /// It could not be started as a child process.
    #[error("`xdg-open` could not be started")]
    Spawn(#[source] std::io::Error),
    /// The random unit name could not be made.
    #[error("the system's random number generator failed")]
    Random,
}

/// The program the address is handed to when the portal cannot open it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    /// The program: an absolute path, or a name looked up in `PATH`.
    pub program: PathBuf,
    /// Arguments given before the address.
    pub arguments: Vec<OsString>,
}

impl Launcher {
    /// `xdg-open <address>`.
    #[must_use]
    pub fn xdg_open() -> Self {
        Self {
            program: PathBuf::from("xdg-open"),
            arguments: Vec::new(),
        }
    }
}

/// Opens sign-in addresses in the user's browser; see the module documentation for the order.
#[derive(Debug, Clone)]
pub struct Browser {
    connection: Connection,
    fallback: Option<Launcher>,
    portal_timeout: Duration,
    call_timeout: Duration,
    launch_grace: Duration,
    environment: Vec<String>,
}

impl Browser {
    /// A browser opener on `connection`, the daemon's session bus. In the Flatpak (when
    /// `/.flatpak-info` exists) only the portal is used; elsewhere `xdg-open` is the fallback.
    /// The [`DISPLAY_VARIABLES`] of the daemon's environment are read now, for the `xdg-open`
    /// unit.
    #[must_use]
    pub fn new(connection: Connection) -> Self {
        let sandboxed = Path::new("/.flatpak-info").exists();
        let environment = DISPLAY_VARIABLES
            .iter()
            .filter_map(|name| Some(((*name).to_owned(), std::env::var(name).ok()?)))
            .collect::<Vec<_>>();
        Self {
            connection,
            fallback: (!sandboxed).then(Launcher::xdg_open),
            portal_timeout: PORTAL_TIMEOUT,
            call_timeout: CALL_TIMEOUT,
            launch_grace: LAUNCH_GRACE,
            environment: Vec::new(),
        }
        .with_unit_environment(environment)
    }

    /// Gives the `xdg-open` unit these variables instead of the daemon's
    /// [`DISPLAY_VARIABLES`]. Variables with an empty value, a name that is not a shell
    /// identifier, or a control character are left out.
    #[must_use]
    pub fn with_unit_environment(mut self, variables: Vec<(String, String)>) -> Self {
        self.environment = variables
            .into_iter()
            .filter(|(name, value)| {
                let mut chars = name.chars();
                let identifier = chars
                    .next()
                    .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                    && chars.all(|next| next.is_ascii_alphanumeric() || next == '_');
                identifier && !value.is_empty() && !value.chars().any(char::is_control)
            })
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        self
    }

    /// How long one call to the portal or to systemd may take ([`CALL_TIMEOUT`] by default).
    #[must_use]
    pub fn with_call_timeout(mut self, timeout: Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// Uses `fallback` when the portal cannot open the address, or nothing when `None`.
    #[must_use]
    pub fn with_fallback(mut self, fallback: Option<Launcher>) -> Self {
        self.fallback = fallback;
        self
    }

    /// How long the portal may take to answer a request it accepted ([`PORTAL_TIMEOUT`] by
    /// default).
    #[must_use]
    pub fn with_portal_timeout(mut self, timeout: Duration) -> Self {
        self.portal_timeout = timeout;
        self
    }

    /// How long the fallback is watched for an early failure ([`LAUNCH_GRACE`] by default).
    #[must_use]
    pub fn with_launch_grace(mut self, grace: Duration) -> Self {
        self.launch_grace = grace;
        self
    }

    /// Opens `address` in the user's browser.
    ///
    /// # Errors
    ///
    /// [`NotOpened`] when no browser was opened, with the reasons.
    pub async fn open(&self, address: &SignInAddress) -> Result<Opened, NotOpened> {
        let portal = match self.open_with_portal(address).await {
            Ok(()) => return Ok(Opened::Portal),
            Err(PortalOutcome::Cancelled) => return Err(NotOpened::Cancelled),
            Err(PortalOutcome::TimedOut) => return Err(NotOpened::PortalTimedOut),
            Err(PortalOutcome::Failed(failure)) => failure,
        };
        tracing::info!(reason = %portal, "the OpenURI portal could not open the sign-in page");
        let Some(launcher) = &self.fallback else {
            return Err(NotOpened::Failed {
                portal,
                fallback: None,
            });
        };
        match self.open_with_launcher(launcher, address).await {
            Ok(opened) => Ok(opened),
            Err(failure) => {
                tracing::info!(reason = %failure, "xdg-open could not open the sign-in page");
                Err(NotOpened::Failed {
                    portal,
                    fallback: Some(failure),
                })
            }
        }
    }

    async fn open_with_portal(&self, address: &SignInAddress) -> Result<(), PortalOutcome> {
        let token = random_hex().map_err(|()| {
            PortalOutcome::Failed(PortalFailure::Bus(Box::new(zbus::Error::Failure(
                "the system's random number generator failed".to_owned(),
            ))))
        })?;
        let token = format!("my_drive_{token}");
        let bus_error = |error| PortalOutcome::Failed(PortalFailure::Bus(Box::new(error)));
        // Subscribe before asking, so the response cannot come first (the portal's own
        // documentation for `handle_token`). The subscription is not tied to a path: a portal
        // older than `handle_token` (before version 0.9) picks its own, and may respond before
        // its reply has been read. Responses are taken only from the portal that answered the
        // call, and only on the path it returned.
        let mut responses = self.responses().await.map_err(bus_error)?;
        let options = std::collections::HashMap::from([
            ("handle_token", Variant::from(token.as_str())),
            ("ask", Variant::from(false)),
        ]);
        let arguments = ("", address.as_str(), options);
        let call = self.connection.call_method(
            Some(PORTAL_NAME),
            PORTAL_PATH,
            Some(OPEN_URI_INTERFACE),
            "OpenURI",
            &arguments,
        );
        let reply = match tokio::time::timeout(self.call_timeout, call).await {
            Ok(Ok(reply)) => reply,
            // The portal quit, or the bus gave up, while it held the request: a chooser may
            // have been shown.
            Ok(Err(error)) if error_name(&error).as_deref() == Some(NO_REPLY) => {
                return Err(PortalOutcome::TimedOut);
            }
            Ok(Err(error)) => return Err(PortalOutcome::Failed(portal_call_failure(error))),
            Err(_) => return Err(PortalOutcome::Failed(PortalFailure::NotAnswered)),
        };
        let portal = reply
            .header()
            .sender()
            .map(zbus::names::UniqueName::to_owned)
            .ok_or_else(|| bus_error(zbus::Error::InvalidReply))?;
        let handle: OwnedObjectPath = reply.body().deserialize().map_err(bus_error)?;
        let response = tokio::time::timeout(self.portal_timeout, async {
            loop {
                match responses.next().await {
                    Some(Ok(message)) => {
                        let header = message.header();
                        let from_portal = header.sender().is_some_and(|sender| *sender == portal);
                        let on_handle = header.path().is_some_and(|path| *path == *handle);
                        if from_portal && on_handle {
                            return Some(message);
                        }
                    }
                    Some(Err(_)) => {}
                    None => return None,
                }
            }
        })
        .await
        .map_err(|_| PortalOutcome::TimedOut)?;
        let Some(message) = response else {
            return Err(bus_error(zbus::Error::InvalidReply));
        };
        let (code, _results): (u32, std::collections::HashMap<String, OwnedVariant>) =
            message.body().deserialize().map_err(bus_error)?;
        match code {
            0 => Ok(()),
            1 => Err(PortalOutcome::Cancelled),
            other => Err(PortalOutcome::Failed(PortalFailure::Failed(other))),
        }
    }

    /// Every portal `Response` signal that reaches us, adding the match within the call timeout.
    async fn responses(&self) -> zbus::Result<MessageStream> {
        let rule = zbus::MatchRule::builder()
            .msg_type(MessageType::Signal)
            .interface(REQUEST_INTERFACE)
            .member("Response")
            .build()?;
        let stream = MessageStream::for_match_rule(rule, &self.connection, NonZeroUsize::new(16));
        tokio::time::timeout(self.call_timeout, stream)
            .await
            .map_err(|_| zbus::Error::Failure("the bus did not answer in time".to_owned()))?
    }

    async fn open_with_launcher(
        &self,
        launcher: &Launcher,
        address: &SignInAddress,
    ) -> Result<Opened, FallbackFailure> {
        let program = resolve(&launcher.program).ok_or(FallbackFailure::NotInstalled)?;
        if self.systemd_present().await {
            self.open_in_unit(&program, launcher, address).await?;
            Ok(Opened::XdgOpenUnit)
        } else {
            self.open_as_child(&program, launcher, address).await?;
            Ok(Opened::XdgOpenProcess)
        }
    }

    /// Whether the user's systemd manager is on the session bus (without starting anything).
    async fn systemd_present(&self) -> bool {
        let call = self.connection.call_method(
            Some(BUS_NAME),
            BUS_PATH,
            Some(BUS_NAME),
            "NameHasOwner",
            &(SYSTEMD_NAME,),
        );
        tokio::time::timeout(self.call_timeout, call)
            .await
            .ok()
            .and_then(Result::ok)
            .and_then(|reply| reply.body().deserialize::<bool>().ok())
            .unwrap_or(false)
    }

    async fn open_in_unit(
        &self,
        program: &Path,
        launcher: &Launcher,
        address: &SignInAddress,
    ) -> Result<(), FallbackFailure> {
        let random = random_hex().map_err(|()| FallbackFailure::Random)?;
        let unit = format!("app-io.github.dogusp.MyDrive-xdg\\x2dopen@{random}.service");
        let program_text = program.to_string_lossy().into_owned();
        let mut argv = vec![program_text.clone()];
        argv.extend(
            launcher
                .arguments
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned()),
        );
        argv.push(address.as_str().to_owned());
        let started = match self
            .start_unit(&unit, Exec::Literal(&program_text, &argv))
            .await
        {
            // A manager older than `ExecStartEx` or its `no-env-expand` flag (systemd 243, 2019)
            // refuses the property. `ExecStart` is safe there too: a sign-in address holds no
            // `$`, and systemd expands no `%` specifiers in properties set over D-Bus.
            Err(FallbackFailure::Systemd(error)) if is_unknown_property(&error) => {
                tracing::debug!("systemd has no ExecStartEx; starting xdg-open with ExecStart");
                self.start_unit(&unit, Exec::Plain(&program_text, &argv))
                    .await
            }
            other => other,
        };
        started?;
        // `AddRef` keeps the unit loaded, with its exit status, until we let go of it; then
        // `CollectMode=inactive-or-failed` removes it whatever its result.
        let path = match self.manager_call("GetUnit", &(unit.as_str(),)).await {
            Ok(reply) => reply
                .body()
                .deserialize::<OwnedObjectPath>()
                .map_err(|error| FallbackFailure::Systemd(Box::new(error)))?,
            // Already gone: a manager that ignored `AddRef` collected it after a clean exit.
            Err(FallbackFailure::Systemd(error)) if is_no_such_unit(&error) => return Ok(()),
            Err(error) => return Err(error),
        };
        let pin = UnitPin {
            connection: self.connection.clone(),
            path,
            timeout: self.call_timeout,
            held: true,
        };
        let result = self.watch_unit(&pin.path).await;
        pin.release().await;
        result
    }

    /// Watches the main process of the unit at `path` for the launch grace.
    async fn watch_unit(&self, path: &OwnedObjectPath) -> Result<(), FallbackFailure> {
        let deadline = tokio::time::Instant::now() + self.launch_grace;
        loop {
            let code: i32 = self.property(path, "ExecMainCode").await?;
            let status: i32 = self.property(path, "ExecMainStatus").await?;
            match (code, status) {
                (CLD_EXITED, 0) => return Ok(()),
                (CLD_EXITED, EXIT_EXEC) => return Err(FallbackFailure::NotInstalled),
                (CLD_EXITED, status) => return Err(FallbackFailure::Exited(status)),
                // Killed or dumped: the status is the signal.
                (code, signal) if code != 0 => return Err(FallbackFailure::Killed(signal)),
                _ => {}
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(());
            }
            tokio::time::sleep(UNIT_POLL).await;
        }
    }

    async fn start_unit(&self, unit: &str, exec: Exec<'_>) -> Result<(), FallbackFailure> {
        let mut properties: Vec<(&str, Variant<'_>)> = vec![
            (
                "Description",
                Variant::from("Browser for my-drive's sign-in"),
            ),
            ("Type", Variant::from("exec")),
            // The unit lives as long as anything in it (the browser xdg-open may start), not
            // only as long as xdg-open itself, which returns at once.
            ("ExitType", Variant::from("cgroup")),
            ("Slice", Variant::from("app.slice")),
            // Removed once it ends and we let go, failed or not: no failed unit is left behind
            // in `systemctl --user --failed`.
            ("CollectMode", Variant::from("inactive-or-failed")),
            ("AddRef", Variant::from(true)),
        ];
        if !self.environment.is_empty() {
            properties.push(("Environment", Variant::from(self.environment.clone())));
        }
        match exec {
            Exec::Literal(program, argv) => properties.push((
                "ExecStartEx",
                Variant::from(vec![(
                    program.to_owned(),
                    argv.to_vec(),
                    vec!["no-env-expand".to_owned()],
                )]),
            )),
            Exec::Plain(program, argv) => properties.push((
                "ExecStart",
                Variant::from(vec![(program.to_owned(), argv.to_vec(), false)]),
            )),
        }
        let auxiliary: Vec<(&str, Vec<(&str, Variant<'_>)>)> = Vec::new();
        self.manager_call("StartTransientUnit", &(unit, "fail", properties, auxiliary))
            .await
            .map(drop)
    }

    /// A call to the systemd manager, limited to the call timeout.
    async fn manager_call<B>(
        &self,
        method: &str,
        arguments: &B,
    ) -> Result<zbus::message::Message, FallbackFailure>
    where
        B: zbus::export::serde::Serialize + zbus::DynamicType,
    {
        let call = self.connection.call_method(
            Some(SYSTEMD_NAME),
            SYSTEMD_PATH,
            Some(MANAGER_INTERFACE),
            method,
            arguments,
        );
        match tokio::time::timeout(self.call_timeout, call).await {
            Ok(result) => result.map_err(|error| FallbackFailure::Systemd(Box::new(error))),
            Err(_) => Err(FallbackFailure::SystemdTimedOut),
        }
    }

    async fn property<T>(&self, path: &OwnedObjectPath, name: &str) -> Result<T, FallbackFailure>
    where
        T: TryFrom<OwnedVariant>,
        T::Error: Into<zbus::Error>,
    {
        let arguments = (SERVICE_INTERFACE, name);
        let call = self.connection.call_method(
            Some(SYSTEMD_NAME),
            path.as_str(),
            Some(PROPERTIES_INTERFACE),
            "Get",
            &arguments,
        );
        let reply = match tokio::time::timeout(self.call_timeout, call).await {
            Ok(result) => result.map_err(|error| FallbackFailure::Systemd(Box::new(error)))?,
            Err(_) => return Err(FallbackFailure::SystemdTimedOut),
        };
        let value: OwnedVariant = reply
            .body()
            .deserialize()
            .map_err(|error| FallbackFailure::Systemd(Box::new(error)))?;
        T::try_from(value).map_err(|error| FallbackFailure::Systemd(Box::new(error.into())))
    }

    async fn open_as_child(
        &self,
        program: &Path,
        launcher: &Launcher,
        address: &SignInAddress,
    ) -> Result<(), FallbackFailure> {
        let mut child = tokio::process::Command::new(program)
            .args(&launcher.arguments)
            .arg(address.as_str())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Its own process group: a signal to the daemon's group (Ctrl+C in a terminal)
            // does not reach the browser.
            .process_group(0)
            .spawn()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => FallbackFailure::NotInstalled,
                _ => FallbackFailure::Spawn(error),
            })?;
        let waited = {
            let wait = pin!(child.wait());
            tokio::time::timeout(self.launch_grace, wait).await
        };
        match waited {
            Ok(Ok(status)) => match (
                status.code(),
                std::os::unix::process::ExitStatusExt::signal(&status),
            ) {
                (Some(0), _) => Ok(()),
                (Some(code), _) => Err(FallbackFailure::Exited(code)),
                (None, Some(signal)) => Err(FallbackFailure::Killed(signal)),
                (None, None) => Err(FallbackFailure::Killed(0)),
            },
            Ok(Err(error)) => Err(FallbackFailure::Spawn(error)),
            Err(_) => {
                // Still running: it is starting the browser. Reap it whenever it ends.
                tokio::spawn(async move {
                    let _ = child.wait().await;
                });
                Ok(())
            }
        }
    }
}

/// The command line of the `xdg-open` unit, and how systemd gets it.
enum Exec<'a> {
    /// `ExecStartEx` with `no-env-expand`: every argument as it is.
    Literal(&'a str, &'a [String]),
    /// `ExecStart`, for managers without `ExecStartEx`.
    Plain(&'a str, &'a [String]),
}

/// Our reference on a transient unit (`AddRef`), released with `Unit.Unref` by
/// [`UnitPin::release`] or, when dropped still held (the caller dropped `open`), from a task of
/// its own. systemd also drops it when our bus connection closes.
struct UnitPin {
    connection: Connection,
    path: OwnedObjectPath,
    timeout: Duration,
    held: bool,
}

impl UnitPin {
    async fn release(mut self) {
        self.held = false;
        unref(&self.connection, &self.path, self.timeout).await;
    }
}

impl Drop for UnitPin {
    fn drop(&mut self) {
        if !self.held {
            return;
        }
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let connection = self.connection.clone();
            let path = self.path.clone();
            let timeout = self.timeout;
            runtime.spawn(async move { unref(&connection, &path, timeout).await });
        }
    }
}

async fn unref(connection: &Connection, path: &OwnedObjectPath, timeout: Duration) {
    let call = connection.call_method(
        Some(SYSTEMD_NAME),
        path.as_str(),
        Some(UNIT_INTERFACE),
        "Unref",
        &(),
    );
    if !matches!(tokio::time::timeout(timeout, call).await, Ok(Ok(_))) {
        tracing::debug!(
            "could not release the xdg-open unit; systemd releases it with our connection"
        );
    }
}

/// How the portal attempt ended, when it did not open the address.
enum PortalOutcome {
    Cancelled,
    TimedOut,
    Failed(PortalFailure),
}

/// Errors that mean no portal (with OpenURI) is there to ask.
const PORTAL_ABSENT: &[&str] = &[
    "org.freedesktop.DBus.Error.ServiceUnknown",
    "org.freedesktop.DBus.Error.NameHasNoOwner",
    "org.freedesktop.DBus.Error.UnknownMethod",
    "org.freedesktop.DBus.Error.UnknownInterface",
    "org.freedesktop.DBus.Error.UnknownObject",
];

/// Prefixes of the errors of a portal that could not be started.
const START_FAILURES: &[&str] = &[
    "org.freedesktop.DBus.Error.Spawn.",
    "org.freedesktop.systemd1.",
];

fn error_name(error: &zbus::Error) -> Option<String> {
    match error {
        zbus::Error::FDO(fdo_error) => Some(zbus::DBusError::name(&**fdo_error).to_string()),
        zbus::Error::MethodError(name, _, _) => Some(name.to_string()),
        _ => None,
    }
}

fn portal_call_failure(error: zbus::Error) -> PortalFailure {
    match error_name(&error) {
        Some(name)
            if PORTAL_ABSENT.contains(&name.as_str())
                || START_FAILURES.iter().any(|prefix| name.starts_with(prefix)) =>
        {
            PortalFailure::Absent(Box::new(error))
        }
        Some(_) => PortalFailure::Refused(Box::new(error)),
        None => PortalFailure::Bus(Box::new(error)),
    }
}

/// The bus's answer to a call whose destination quit or did not answer in the bus's own time.
const NO_REPLY: &str = "org.freedesktop.DBus.Error.NoReply";

/// Whether systemd refused a transient property it does not know (`PropertyReadOnly`, "Cannot
/// set property …, or unknown property") or a flag of it (`InvalidArgs`).
fn is_unknown_property(error: &zbus::Error) -> bool {
    matches!(
        error_name(error).as_deref(),
        Some(
            "org.freedesktop.DBus.Error.PropertyReadOnly"
                | "org.freedesktop.DBus.Error.InvalidArgs"
        )
    )
}

fn is_no_such_unit(error: &zbus::Error) -> bool {
    matches!(
        error_name(error).as_deref(),
        Some("org.freedesktop.systemd1.NoSuchUnit" | "org.freedesktop.DBus.Error.UnknownObject")
    )
}

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// 16 random bytes as 32 lowercase hex digits.
fn random_hex() -> Result<String, ()> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ())?;
    let mut hex = String::with_capacity(32);
    for byte in bytes {
        hex.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        hex.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    Ok(hex)
}

/// `program` itself when it holds a `/`, otherwise the first executable file of that name in
/// `PATH`.
fn resolve(program: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let executable = |path: &Path| {
        path.metadata()
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
    };
    if program.components().count() > 1 || program.is_absolute() {
        return executable(program).then(|| program.to_owned());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .filter(|folder| folder.is_absolute())
        .map(|folder| folder.join(program))
        .find(|candidate| executable(candidate))
}

/// Whether the message is a portal `Response` (for tests of the match).
#[cfg(test)]
fn is_response(message: &zbus::message::Message) -> bool {
    message
        .header()
        .member()
        .is_some_and(|member| member == "Response")
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const AUTHORIZE: &str = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize";

    #[test]
    fn only_microsofts_authorize_endpoint_is_accepted() {
        for good in [
            format!("{AUTHORIZE}?client_id=x&state=y"),
            AUTHORIZE.to_owned(),
            format!("{AUTHORIZE}?"),
            "https://login.microsoftonline.com/organizations/oauth2/v2.0/authorize?a=b".to_owned(),
            "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize?a=b".to_owned(),
            "https://login.microsoftonline.com/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f0/oauth2/v2.0/authorize".to_owned(),
            "https://login.microsoftonline.com/0F1E2D3C-4B5A-6978-8796-A5B4C3D2E1F0/oauth2/v2.0/authorize".to_owned(),
            // What `url`'s form encoding produces, and the other characters RFC 3986 allows.
            format!("{AUTHORIZE}?scope=offline_access+Files.ReadWrite&redirect_uri=http%3A%2F%2F127.0.0.1%3A1234"),
            format!("{AUTHORIZE}?a=-._~!&'()*+,;=:@/?"),
        ] {
            assert_eq!(SignInAddress::new(&good).unwrap().as_str(), good);
        }
    }

    #[test]
    fn other_hosts_and_characters_are_refused() {
        for (bad, why) in [
            (
                "http://login.microsoftonline.com/common",
                AddressRefused::NotSignInHost,
            ),
            (
                "https://login.microsoftonline.com",
                AddressRefused::NotSignInHost,
            ),
            (
                "https://login.microsoftonline.com.evil.example/x",
                AddressRefused::NotSignInHost,
            ),
            (
                "https://login.microsoftonline.com:443/x",
                AddressRefused::NotSignInHost,
            ),
            (
                "https://user@login.microsoftonline.com/x",
                AddressRefused::NotSignInHost,
            ),
            (
                "https://evil.example/?https://login.microsoftonline.com/",
                AddressRefused::NotSignInHost,
            ),
            (
                "HTTPS://LOGIN.MICROSOFTONLINE.COM/x",
                AddressRefused::NotSignInHost,
            ),
            ("javascript:alert(1)", AddressRefused::NotSignInHost),
            ("file:///etc/passwd", AddressRefused::NotSignInHost),
            (
                "https://login.microsoftonline.com/a b",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/a\\b",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/a#frag",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/a\nb",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/ü",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/[::1]",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/a\"b",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/a<b>",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/a{b}",
                AddressRefused::BadCharacter,
            ),
            (
                "https://login.microsoftonline.com/a|b^`",
                AddressRefused::BadCharacter,
            ),
        ] {
            assert_eq!(SignInAddress::new(bad), Err(why), "{bad:?}");
        }
    }

    #[test]
    fn only_the_authorize_path_is_accepted() {
        for (bad, why) in [
            (
                "https://login.microsoftonline.com/x",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/common/oauth2/v2.0/token",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/common/oauth2/v2.0/authorize/",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/common/oauth2/authorize",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/evil/oauth2/v2.0/authorize",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/common/../common/oauth2/v2.0/authorize",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1f/oauth2/v2.0/authorize",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/0f1e2d3c-4b5a-6978-8796-a5b4c3d2e1fg/oauth2/v2.0/authorize",
                AddressRefused::NotAuthorizeEndpoint,
            ),
            (
                "https://login.microsoftonline.com/%63ommon/oauth2/v2.0/authorize",
                AddressRefused::NotAuthorizeEndpoint,
            ),
        ] {
            assert_eq!(SignInAddress::new(bad), Err(why), "{bad:?}");
        }
        let long = format!("{AUTHORIZE}?a={}", "a".repeat(SIGN_IN_ADDRESS_MAX));
        assert_eq!(SignInAddress::new(&long), Err(AddressRefused::TooLong));
    }

    #[test]
    fn dollar_signs_and_broken_percent_escapes_are_refused() {
        for bad in [
            "?a=$HOME",
            "?a=${HOME}",
            "?a=$$",
            "?a=%",
            "?a=%4",
            "?a=%zz",
            "?a=%4g",
            "?a=100%",
        ] {
            assert_eq!(
                SignInAddress::new(&format!("{AUTHORIZE}{bad}")),
                Err(AddressRefused::BadCharacter),
                "{bad}"
            );
        }
        assert!(SignInAddress::new(&format!("{AUTHORIZE}?a=%24HOME%2a")).is_ok());
    }

    #[test]
    fn debug_output_hides_the_query() {
        let address = SignInAddress::new(&format!("{AUTHORIZE}?state=secret-state")).unwrap();
        let printed = format!("{address:?}");
        assert_eq!(printed, format!("SignInAddress({AUTHORIZE}?…)"));
        let plain = SignInAddress::new(AUTHORIZE).unwrap();
        assert_eq!(
            format!("{plain:?}"),
            format!("SignInAddress({AUTHORIZE:?})")
        );
    }

    #[test]
    fn portal_errors_are_sorted() {
        let error = |name: &str| {
            zbus::Error::MethodError(
                zbus::names::OwnedErrorName::try_from(name).unwrap(),
                None,
                zbus::message::Message::method_call("/", "Ping")
                    .build(&())
                    .unwrap(),
            )
        };
        for absent in PORTAL_ABSENT {
            assert!(matches!(
                portal_call_failure(error(absent)),
                PortalFailure::Absent(_)
            ));
        }
        assert!(matches!(
            portal_call_failure(error("org.freedesktop.DBus.Error.Spawn.ChildExited")),
            PortalFailure::Absent(_)
        ));
        assert!(matches!(
            portal_call_failure(error("org.freedesktop.portal.Error.NotAllowed")),
            PortalFailure::Refused(_)
        ));
        assert!(matches!(
            portal_call_failure(zbus::Error::InvalidReply),
            PortalFailure::Bus(_)
        ));
        let reply =
            zbus::message::Message::signal("/a", "org.freedesktop.portal.Request", "Response")
                .build(&())
                .unwrap();
        assert!(is_response(&reply));
    }

    #[test]
    fn programs_are_resolved_in_path_or_taken_as_given() {
        assert_eq!(
            resolve(Path::new("/bin/sh")),
            Some(PathBuf::from("/bin/sh"))
        );
        assert!(resolve(Path::new("sh")).is_some());
        assert_eq!(resolve(Path::new("my-drive-no-such-program")), None);
        assert_eq!(resolve(Path::new("/nonexistent/xdg-open")), None);
        // A file that is not executable is not a program.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("plain");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(resolve(&file), None);
    }

    #[test]
    fn random_tokens_are_valid_in_object_paths_and_unit_names() {
        let token = random_hex().unwrap();
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(token, random_hex().unwrap());
    }

    /// The characters a query may hold, as single characters or percent escapes.
    fn query_piece() -> impl Strategy<Value = String> {
        prop_oneof!["[A-Za-z0-9._~!&'()*+,;=:@/?-]", "%[0-9A-Fa-f]{2}",]
    }

    proptest! {
        #[test]
        fn accepted_addresses_keep_the_endpoint_and_allowed_characters_only(tail in ".{0,200}") {
            let candidate = format!("{AUTHORIZE}?{tail}");
            if let Ok(address) = SignInAddress::new(&candidate) {
                let prefix = format!("{AUTHORIZE}?");
                let refused: &[u8] = b"$#[]\\\"<>{}|^`";
                let starts = address.as_str().starts_with(&prefix);
                let allowed = address
                    .as_str()
                    .bytes()
                    .all(|b| b.is_ascii_graphic() && !refused.contains(&b));
                prop_assert!(starts);
                prop_assert!(allowed);
            }
        }

        #[test]
        fn every_query_of_allowed_characters_is_accepted(
            pieces in proptest::collection::vec(query_piece(), 0..100),
        ) {
            let candidate = format!("{AUTHORIZE}?{}", pieces.concat());
            prop_assert!(SignInAddress::new(&candidate).is_ok(), "{candidate}");
        }

        #[test]
        fn nothing_else_is_accepted(any in ".{0,200}") {
            prop_assume!(!any.starts_with("https://login.microsoftonline.com/"));
            prop_assert!(SignInAddress::new(&any).is_err());
        }

        #[test]
        fn no_other_path_is_accepted(path in "[A-Za-z0-9./-]{0,80}") {
            prop_assume!(![
                "common/oauth2/v2.0/authorize",
                "organizations/oauth2/v2.0/authorize",
                "consumers/oauth2/v2.0/authorize",
            ].contains(&path.as_str()));
            prop_assume!(!path.ends_with("/oauth2/v2.0/authorize"));
            let candidate = format!("https://login.microsoftonline.com/{path}");
            prop_assert!(SignInAddress::new(&candidate).is_err());
        }
    }
}
