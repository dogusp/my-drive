//! What the core needs from outside, as traits so the tests can stand in for them: the browser
//! that opens a sign-in page, and the Microsoft endpoints a client id signs in at.

use std::{path::PathBuf, sync::Arc, time::Duration};

use my_drive_desktop::{Browser, NotOpened, SignInAddress};
use my_drive_ipc::BoxFuture;
use my_drive_onedrive::{ClientId, Error as ProviderError, OAuthClient};
use my_drive_secrets::SecretStore;
use tracing::{debug, info};

/// Opens a sign-in address in the user's browser.
pub trait OpenBrowser: Send + Sync + 'static {
    /// Opens `address`; `true` when a browser was started (or the desktop took the request),
    /// `false` when none could be: the window then offers the address to copy.
    fn open<'a>(&'a self, address: &'a str) -> BoxFuture<'a, bool>;
}

/// The desktop's browser, through the OpenURI portal or `xdg-open` (`crates/desktop`). Only
/// Microsoft's authorize endpoint is ever opened: any other address is refused and reported as
/// "couldn't open a browser".
#[derive(Debug)]
pub struct DesktopBrowser(Browser);

impl DesktopBrowser {
    /// The browser of `browser`'s session.
    #[must_use]
    pub fn new(browser: Browser) -> Self {
        Self(browser)
    }
}

impl OpenBrowser for DesktopBrowser {
    fn open<'a>(&'a self, address: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let address = match SignInAddress::new(address) {
                Ok(address) => address,
                Err(refused) => {
                    info!(reason = %refused, "a sign-in address was not opened");
                    return false;
                }
            };
            match self.0.open(&address).await {
                Ok(_) => true,
                Err(NotOpened::Cancelled) => {
                    debug!("the user closed the browser chooser");
                    false
                }
                Err(not_opened) => {
                    info!(reason = %not_opened, "no browser could be opened for a sign-in");
                    false
                }
            }
        })
    }
}

/// Makes the sign-in client of a client id.
pub trait Microsoft: Send + Sync + 'static {
    /// The client signing in with `client_id`.
    ///
    /// # Errors
    ///
    /// [`ProviderError::Local`] when the HTTP client cannot be set up.
    fn client(&self, client_id: ClientId) -> Result<OAuthClient, ProviderError>;
}

/// Microsoft's own endpoints.
#[derive(Debug, Clone, Copy, Default)]
pub struct MicrosoftOnline;

impl Microsoft for MicrosoftOnline {
    fn client(&self, client_id: ClientId) -> Result<OAuthClient, ProviderError> {
        OAuthClient::new(client_id)
    }
}

/// How often the core does things by itself; [`Timing::default`] is the product's, tests make
/// them short.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How often an account's storage is read again (DESIGN §5.5: 30 minutes).
    pub refresh: Duration,
    /// How old a figure may be when the window starts showing the account (5 minutes).
    pub stale: Duration,
    /// How soon after a check `CheckNow` is ignored (30 seconds).
    pub check_now_gap: Duration,
    /// The first wait after a check failed (offline, Microsoft's error, a password store that
    /// does not answer); it doubles up to [`Timing::retry_max`].
    pub retry_min: Duration,
    /// The longest wait after failures.
    pub retry_max: Duration,
    /// How long Microsoft's `Throttled` without a time is waited out.
    pub throttled: Duration,
    /// How often a drive's changes are read when nobody asks. Five minutes: a check without
    /// changes is one small request, well below what Microsoft throttles, and until local
    /// folders are synced nothing waits for it.
    pub changes: Duration,
    /// How long the change feed rests once a drive's changes could not be followed several times
    /// in a row, or keep asking for the whole drive again (6 hours): each try may list the whole
    /// drive.
    pub rest: Duration,
    /// How soon after the feed began to rest `CheckNow` may end the rest (5 minutes).
    pub rest_gap: Duration,
    /// The least time between two signals of a folder tree that only grew (1 second).
    pub tree_signal_gap: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            refresh: Duration::from_secs(30 * 60),
            stale: Duration::from_secs(5 * 60),
            check_now_gap: Duration::from_secs(30),
            retry_min: Duration::from_secs(60),
            retry_max: Duration::from_secs(30 * 60),
            throttled: Duration::from_secs(5 * 60),
            changes: Duration::from_secs(5 * 60),
            rest: Duration::from_secs(6 * 60 * 60),
            rest_gap: Duration::from_secs(5 * 60),
            tree_signal_gap: Duration::from_secs(1),
        }
    }
}

/// Everything [`crate::Core::start`] needs.
pub struct Environment {
    /// The user's Secret Service.
    pub store: SecretStore,
    /// The browser sign-ins open.
    pub browser: Arc<dyn OpenBrowser>,
    /// Microsoft's endpoints.
    pub microsoft: Arc<dyn Microsoft>,
    /// The state folder, `$XDG_STATE_HOME/my-drive`.
    pub state_folder: PathBuf,
    /// How often things happen.
    pub timing: Timing,
}

impl std::fmt::Debug for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Environment")
            .field("state_folder", &self.state_folder)
            .field("timing", &self.timing)
            .finish_non_exhaustive()
    }
}

/// The state folder from the environment: `$XDG_STATE_HOME/my-drive` when `XDG_STATE_HOME` is
/// an absolute path, otherwise `$HOME/.local/state/my-drive` (the XDG base directory rules: a
/// relative path is ignored). `None` without either.
#[must_use]
pub fn state_folder() -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
    };
    absolute("XDG_STATE_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".local/state")))
        .map(|base| base.join("my-drive"))
}
