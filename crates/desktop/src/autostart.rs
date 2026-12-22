//! Starting the daemon when the user logs in (ARCHITECTURE §8).
//!
//! - Natively, the systemd user unit `my-drived.service` is enabled or disabled through the user's
//!   systemd manager, as `systemctl --user enable` does. The running daemon is not touched.
//! - In the Flatpak, the Background portal is asked; the desktop may ask the user, and may refuse.
//!   The user's answer counts whenever it comes: the portal cannot take back its question, so an
//!   answer that nobody waits for any more is still listened for ([`Autostart::granted`]).

use std::{collections::HashMap, fmt, sync::Arc, time::Duration};

use tokio::sync::{Semaphore, oneshot, watch};
use zbus::{Connection, OwnedVariant, Variant};

use crate::{
    PortalFailure, Surroundings, Unavailable,
    bus::Service,
    portal::{Options, Portal, PortalOutcome},
};

/// The daemon's systemd user unit.
pub const UNIT: &str = "my-drived.service";
/// The daemon's program, started by the Flatpak at login.
const PROGRAM: &str = "my-drived";
/// Why the Background portal is asked, in words the desktop shows.
const REASON: &str = "Keeps your files in step after you close the window.";

/// The longest one call may take, by default.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);
/// How long the desktop may take to answer, by default: it may be asking the user.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

const BACKGROUND_INTERFACE: &str = "org.freedesktop.portal.Background";

/// The most questions to the desktop that may be open at once.
const MOST_OPEN: usize = 16;

/// Whether the daemon starts at login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartAtLogin {
    /// It does.
    On,
    /// It does not.
    Off,
    /// Nobody can say: the Background portal tells it only with its answer to a request, and there
    /// was none since the daemon started. What [`Autostart::granted`] told last, before that,
    /// holds.
    Untold,
}

/// Why starting at login could not be read or changed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum AutostartError {
    /// The user or the desktop refused ("Your desktop didn't allow my-drive to start at login",
    /// DESIGN §9.2).
    #[error("the desktop does not allow starting at login")]
    Denied,
    /// The desktop refused to turn it off, so what was before stays: my-drive may not run in the
    /// background, and then the portal does not touch its entry.
    #[error("the desktop does not let my-drive change starting at login")]
    NotTurnedOff,
    /// The desktop took the request and did not answer in time. The user may still answer, which
    /// [`Autostart::granted`] tells.
    #[error("the desktop did not answer in time")]
    Unanswered,
    /// The unit is not installed: the daemon runs from a build folder.
    #[error("{UNIT} is not installed")]
    NotInstalled,
    /// The unit is masked, which only whoever masked it should undo.
    #[error("{UNIT} is masked")]
    Masked,
    /// It is turned on for every user of this computer, so it stays on for this one.
    #[error("{UNIT} is enabled for all users of this computer")]
    OnForEveryone,
    /// The change was accepted and had no effect.
    #[error("the change had no effect")]
    NoEffect,
    /// The user's systemd manager cannot be used; a system without systemd has none.
    #[error("the systemd user manager cannot be used")]
    Systemd(#[source] Unavailable),
    /// The Background portal cannot be used.
    #[error("the Background portal cannot be used")]
    Portal(#[source] PortalFailure),
}

/// Starting at login, on or off.
#[derive(Clone)]
pub struct Autostart {
    route: Route,
    /// What the portal said last.
    told: Arc<watch::Sender<StartAtLogin>>,
    /// Open requests are listened to for as long as someone can be told.
    heard: watch::Receiver<StartAtLogin>,
    open: Arc<Semaphore>,
}

#[derive(Clone)]
enum Route {
    Systemd(Service),
    Portal(Portal),
}

impl fmt::Debug for Autostart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.route {
            Route::Systemd(_) => "Autostart(systemd)",
            Route::Portal(_) => "Autostart(portal)",
        })
    }
}

impl Autostart {
    /// Over `session`, the session bus.
    #[must_use]
    pub fn new(session: Connection, surroundings: Surroundings) -> Self {
        let route = match surroundings {
            Surroundings::Native => Route::Systemd(Service {
                connection: session,
                name: "org.freedesktop.systemd1",
                path: "/org/freedesktop/systemd1",
                interface: "org.freedesktop.systemd1.Manager",
                timeout: CALL_TIMEOUT,
            }),
            Surroundings::Flatpak => Route::Portal(Portal {
                connection: session,
                call_timeout: CALL_TIMEOUT,
                response_timeout: ANSWER_TIMEOUT,
            }),
        };
        let (told, heard) = watch::channel(StartAtLogin::Untold);
        Self {
            route,
            told: Arc::new(told),
            heard,
            open: Arc::new(Semaphore::new(MOST_OPEN)),
        }
    }

    /// Changes how long one call may take, and how long the desktop may take to answer.
    #[must_use]
    pub fn with_timeouts(mut self, call: Duration, answer: Duration) -> Self {
        match &mut self.route {
            Route::Systemd(manager) => manager.timeout = call,
            Route::Portal(portal) => {
                portal.call_timeout = call;
                portal.response_timeout = answer;
            }
        }
        self
    }

    /// What the Background portal said last, and every change of it, also when the user answers
    /// long after [`Autostart::set`] gave up. The daemon stores it and shows it in the settings.
    /// It stays [`StartAtLogin::Untold`] natively, where [`Autostart::state`] asks systemd.
    #[must_use]
    pub fn granted(&self) -> watch::Receiver<StartAtLogin> {
        self.heard.clone()
    }

    /// Whether the daemon starts at login.
    ///
    /// # Errors
    ///
    /// [`AutostartError::NotInstalled`], [`AutostartError::Masked`] or
    /// [`AutostartError::Systemd`].
    pub async fn state(&self) -> Result<StartAtLogin, AutostartError> {
        match &self.route {
            Route::Portal(_) => Ok(*self.heard.borrow()),
            Route::Systemd(manager) => unit_state(manager).await,
        }
    }

    /// Turns starting at login on or off. Once it returned `Ok`, it is so. A question the desktop
    /// asks the user stays open when this is dropped.
    ///
    /// # Errors
    ///
    /// [`AutostartError`], when it is not as asked.
    pub async fn set(&self, on: bool) -> Result<(), AutostartError> {
        match &self.route {
            Route::Systemd(manager) => set_unit(manager, on).await,
            Route::Portal(portal) => self.ask_portal(portal, on).await,
        }
    }
}

/// The state of the unit's file, as systemd names it.
async fn unit_file(manager: &Service) -> Result<String, AutostartError> {
    let reply = manager
        .call("GetUnitFileState", &(UNIT,))
        .await
        .map_err(unit_error)?;
    let state: String = manager.read(&reply).map_err(AutostartError::Systemd)?;
    match state.as_str() {
        "masked" | "masked-runtime" => Err(AutostartError::Masked),
        "not-found" => Err(AutostartError::NotInstalled),
        _ => Ok(state),
    }
}

async fn unit_state(manager: &Service) -> Result<StartAtLogin, AutostartError> {
    // `enabled-runtime` is gone with the next start of the computer: not what "on" promises.
    Ok(match unit_file(manager).await?.as_str() {
        "enabled" => StartAtLogin::On,
        _ => StartAtLogin::Off,
    })
}

async fn set_unit(manager: &Service, on: bool) -> Result<(), AutostartError> {
    let before = unit_file(manager).await?;
    if on {
        if before == "enabled" {
            return Ok(());
        }
        // For good, not until the next start (`runtime`), and not over a link of the user's own
        // (`force`).
        manager
            .call("EnableUnitFiles", &(vec![UNIT], false, false))
            .await
            .map_err(unit_error)?;
    } else {
        // A unit can be enabled for good and until the next start; each is undone by itself.
        let mut state = before.clone();
        for (enabled, runtime) in [("enabled", false), ("enabled-runtime", true)] {
            if state == enabled {
                manager
                    .call("DisableUnitFiles", &(vec![UNIT], runtime))
                    .await
                    .map_err(unit_error)?;
                state = unit_file(manager).await?;
            }
        }
        if state == before {
            return if state == "enabled" {
                Err(AutostartError::OnForEveryone)
            } else {
                Ok(())
            };
        }
    }
    // As `systemctl enable` does, so a manager that outlives this session knows it too. The links
    // are what counts at the next login, so a refusal changes nothing.
    if let Err(reason) = manager.call("Reload", &()).await {
        tracing::debug!(%reason, "systemd did not reload its units");
    }
    match (unit_state(manager).await?, on) {
        (StartAtLogin::On, true) | (StartAtLogin::Off, false) => Ok(()),
        (_, true) => Err(AutostartError::NoEffect),
        (_, false) => Err(AutostartError::OnForEveryone),
    }
}

fn unit_error(error: Unavailable) -> AutostartError {
    let Unavailable::Refused { error: name, .. } = &error else {
        return AutostartError::Systemd(error);
    };
    match name.as_str() {
        "org.freedesktop.DBus.Error.FileNotFound" | "org.freedesktop.systemd1.NoSuchUnit" => {
            AutostartError::NotInstalled
        }
        "org.freedesktop.systemd1.UnitMasked" => AutostartError::Masked,
        _ => AutostartError::Systemd(error),
    }
}

impl Autostart {
    /// Asks the Background portal, in a task of its own that listens until the answer comes, the
    /// portal quits or nobody can be told any more.
    async fn ask_portal(&self, portal: &Portal, on: bool) -> Result<(), AutostartError> {
        let Ok(place) = Arc::clone(&self.open).try_acquire_owned() else {
            return Err(AutostartError::Unanswered);
        };
        let options = Options::from([
            ("reason", Variant::from(REASON)),
            ("autostart", Variant::from(on)),
            ("commandline", Variant::from(vec![PROGRAM])),
            ("dbus-activatable", Variant::from(false)),
        ]);
        let (accepted, has_it) = oneshot::channel();
        let (answered, answer) = oneshot::channel();
        let (asked, told) = (portal.clone(), Arc::clone(&self.told));
        tokio::spawn(async move {
            let _place = place;
            let request = asked.request_until_answered(
                BACKGROUND_INTERFACE,
                "RequestBackground",
                options,
                |options| ("", options),
                accepted,
            );
            tokio::select! {
                outcome = request => {
                    // Nobody may be waiting any more; `told` is what stays.
                    let _ = answered.send(judge(outcome, on, &told));
                }
                () = told.closed() => {}
            }
        });
        // An error here is a request that ended before the portal had it: `answer` says why.
        if tokio::time::timeout(portal.call_timeout, has_it)
            .await
            .is_err()
        {
            return Err(AutostartError::Portal(PortalFailure::NotAnswered));
        }
        match tokio::time::timeout(portal.response_timeout, answer).await {
            Ok(Ok(result)) => result,
            _ => Err(AutostartError::Unanswered),
        }
    }
}

/// What the portal's answer means, and what of it is remembered. A refusal is not: the portal then
/// leaves the entry as it was.
fn judge(
    outcome: Result<HashMap<String, OwnedVariant>, PortalOutcome>,
    on: bool,
    told: &watch::Sender<StartAtLogin>,
) -> Result<(), AutostartError> {
    let results = outcome.map_err(|outcome| match outcome {
        PortalOutcome::Cancelled if on => AutostartError::Denied,
        PortalOutcome::Cancelled => AutostartError::NotTurnedOff,
        PortalOutcome::TimedOut => AutostartError::Unanswered,
        PortalOutcome::Failed(failure) => AutostartError::Portal(failure),
    })?;
    let granted = results.get("autostart").and_then(as_bool);
    if let Some(granted) = granted {
        told.send_replace(if granted {
            StartAtLogin::On
        } else {
            StartAtLogin::Off
        });
    }
    match (on, granted) {
        (true, Some(true)) | (false, Some(false)) => Ok(()),
        (true, _) => Err(AutostartError::Denied),
        (false, _) => Err(AutostartError::NoEffect),
    }
}

fn as_bool(value: &OwnedVariant) -> Option<bool> {
    match &**value {
        Variant::Bool(value) => Some(*value),
        _ => None,
    }
}
