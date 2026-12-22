//! The tray icon (`docs/DESIGN.md` §11.2): a `StatusNotifierItem` and its menu, for the desktops
//! that show them. Stock GNOME does not, and there [`Tray::availability`] says so and nothing is
//! lost: the window and the notifications do everything.
//!
//! The tray has a bus connection of its own. An item is taken out of a tray only by its connection
//! leaving the bus, so this is what lets the user turn the icon off while the daemon runs; and the
//! daemon's own connection serves nothing to whoever draws the tray.
//!
//! Any program of the user's session can press these buttons, as it can press the real ones; in
//! the Flatpak the bus lets no other sandboxed app call us. The menu therefore offers only what
//! loses nothing: open, pause, resume, quit.

mod icon;
mod interfaces;
mod menu;

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use tokio::sync::{mpsc, watch};
use zbus::Connection;

use self::{
    interfaces::{DbusMenu, StatusNotifierItem},
    menu::{Menu, ROOT},
};
use crate::{
    ActivationToken, Availability, Sentence, Unavailable,
    bus::{Background, Backoff, Service, after},
};

/// The longest one call may take, by default.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// Where trays look for the item of a name they are given.
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/StatusNotifierItem/Menu";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const MENU_INTERFACE: &str = "com.canonical.dbusmenu";

/// The shortest time between two changes the tray hears of.
const PACE: Duration = Duration::from_millis(250);
/// How long a token waits for the click it was sent ahead of.
const TOKEN_LIFE: Duration = Duration::from_secs(10);
/// How many commands wait for the daemon.
const QUEUE: usize = 16;

/// What the icon shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayIcon {
    /// A cloud.
    Idle,
    /// A cloud with an arrow up.
    Syncing,
    /// A cloud with a pause mark.
    Paused,
    /// A cloud with "!": an account needs the user.
    Attention,
}

impl TrayIcon {
    /// The icon's name in the icon theme; the files are in `crates/desktop/icons`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Idle => "io.github.dogusp.MyDrive-tray-idle-symbolic",
            Self::Syncing => "io.github.dogusp.MyDrive-tray-syncing-symbolic",
            Self::Paused => "io.github.dogusp.MyDrive-tray-paused-symbolic",
            Self::Attention => "io.github.dogusp.MyDrive-tray-attention-symbolic",
        }
    }
}

/// An account's folder in the menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayFolder {
    /// The account's key, given back in [`TrayCommand::OpenFolder`].
    pub account: String,
    /// The account's name.
    pub name: String,
}

/// What the tray shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayState {
    /// The icon.
    pub icon: TrayIcon,
    /// The state of all accounts in a few words: "Up to date", "Syncing · 3 files", "Paused",
    /// "Needs attention".
    pub summary: Sentence,
    /// Whether the menu offers to resume rather than to pause.
    pub paused: bool,
    /// The accounts that have a folder, in the sidebar's order. The menu shows the first 20.
    pub folders: Vec<TrayFolder>,
}

/// What the user chose in the tray.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayCommand {
    /// Open the window, or raise it.
    OpenWindow,
    /// Pause every account.
    Pause,
    /// Resume every account.
    Resume,
    /// Open the folder of the account with this key.
    OpenFolder(String),
    /// Quit my-drive.
    Quit,
}

/// A choice, with what lets a window take the focus when the desktop gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayEvent {
    /// The choice.
    pub command: TrayCommand,
    /// The activation token.
    pub token: Option<ActivationToken>,
}

/// The bus the tray connects to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayBus {
    /// The user's session bus.
    Session,
    /// The bus at this address.
    Address(String),
}

/// The tray icon, shown until this is dropped.
#[derive(Debug)]
pub struct Tray {
    state: watch::Sender<TrayState>,
    availability: watch::Receiver<Availability>,
    _task: Background,
}

impl Tray {
    /// Shows the icon wherever the desktop has a tray, now or later. A command that finds the
    /// receiver full is dropped.
    #[must_use]
    pub fn start(bus: TrayBus, state: TrayState) -> (Self, mpsc::Receiver<TrayEvent>) {
        Self::start_with(bus, state, CALL_TIMEOUT)
    }

    /// [`Tray::start`] with another limit for one call.
    #[must_use]
    pub fn start_with(
        bus: TrayBus,
        state: TrayState,
        call_timeout: Duration,
    ) -> (Self, mpsc::Receiver<TrayEvent>) {
        let (events, receiver) = mpsc::channel(QUEUE);
        let (availability, seen) = watch::channel(Availability::Starting);
        let mut menu = Menu::default();
        menu.set(&state);
        let shared = Arc::new(Shared {
            shown: Mutex::new(Shown {
                state: state.clone(),
                menu,
                token: None,
            }),
            events,
        });
        let (state, wanted) = watch::channel(state);
        let keeper = Keeper {
            bus,
            shared,
            wanted,
            availability,
            call_timeout,
        };
        let tray = Self {
            state,
            availability: seen,
            _task: Background::spawn(keeper.run()),
        };
        (tray, receiver)
    }

    /// Shows `state` from now on. It may be called as often as anything changes: the tray hears
    /// of it at most four times a second.
    pub fn update(&self, state: TrayState) {
        self.state.send_if_modified(|shown| {
            let changed = *shown != state;
            if changed {
                *shown = state;
            }
            changed
        });
    }

    /// Whether the desktop has a tray that took the icon.
    #[must_use]
    pub fn availability(&self) -> watch::Receiver<Availability> {
        self.availability.clone()
    }
}

/// What the interfaces answer from.
#[derive(Debug)]
struct Shared {
    shown: Mutex<Shown>,
    events: mpsc::Sender<TrayEvent>,
}

#[derive(Debug)]
struct Shown {
    state: TrayState,
    menu: Menu,
    /// The token of the click that comes next, and when it came.
    token: Option<(ActivationToken, Instant)>,
}

impl Shared {
    fn shown(&self) -> MutexGuard<'_, Shown> {
        // Nothing here panics while it holds the lock, and what it guards is whole at any time.
        self.shown.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, command: TrayCommand) {
        let token = self.shown().token.take();
        let token = token
            .filter(|(_, came)| came.elapsed() <= TOKEN_LIFE)
            .map(|(token, _)| token);
        if self.events.try_send(TrayEvent { command, token }).is_err() {
            tracing::warn!("nobody takes what was chosen in the tray");
        }
    }

    /// Does what the menu's item `id` says, when `event` is a click; whether the item exists.
    fn menu_event(&self, id: i32, event: &str) -> bool {
        let command = {
            let shown = self.shown();
            if shown.menu.properties(id, &[]).is_none() {
                return false;
            }
            shown.menu.command(id)
        };
        if event == "clicked"
            && let Some(command) = command
        {
            self.send(command);
        }
        true
    }
}

/// Keeps the icon in the tray and up to date.
struct Keeper {
    bus: TrayBus,
    shared: Arc<Shared>,
    wanted: watch::Receiver<TrayState>,
    availability: watch::Sender<Availability>,
    call_timeout: Duration,
}

impl Keeper {
    async fn run(mut self) {
        let mut waits = Backoff::default();
        loop {
            // A daemon that stops sees its own connection close; until then, the tray's is made
            // again.
            let reason = match self.connect().await {
                Ok(connection) => self.keep(&connection, &mut waits).await,
                Err(error) => {
                    tracing::info!(%error, "the tray could not connect to the bus");
                    Unavailable::BusClosed
                }
            };
            self.publish(Availability::Unavailable(reason));
            tokio::time::sleep(waits.next()).await;
        }
    }

    async fn connect(&self) -> zbus::Result<Connection> {
        let builder = match &self.bus {
            TrayBus::Session => zbus::connection::Builder::session(),
            TrayBus::Address(address) => zbus::connection::Builder::address(address.as_str()),
        };
        // Served from the first moment: a tray may ask as soon as it hears of us.
        let connecting = builder
            .serve_at(ITEM_PATH, StatusNotifierItem(Arc::clone(&self.shared)))
            .serve_at(MENU_PATH, DbusMenu(Arc::clone(&self.shared)))
            .build();
        tokio::time::timeout(self.call_timeout, connecting)
            .await
            .map_err(|_| zbus::Error::Failure("the bus did not answer in time".to_owned()))?
    }

    /// Offers the icon to every tray that appears, until the connection or its watch is lost.
    async fn keep(&mut self, connection: &Connection, waits: &mut Backoff) -> Unavailable {
        let watcher = Service {
            connection: connection.clone(),
            name: "org.kde.StatusNotifierWatcher",
            path: "/StatusNotifierWatcher",
            interface: "org.kde.StatusNotifierWatcher",
            timeout: self.call_timeout,
        };
        let Some(name) = connection.unique_name().map(ToString::to_string) else {
            return Unavailable::BusClosed;
        };
        let mut owners = match watcher.owners().await {
            Ok(owners) => owners,
            Err(reason) => return reason,
        };
        waits.reset();
        let mut offers = Backoff::default();
        let mut offer = true;
        let mut retry = None;
        let mut heard = tokio::time::Instant::now();
        loop {
            if std::mem::take(&mut offer) {
                // The watcher is not started: a desktop with a tray runs it.
                let result = match owners.seen() {
                    None => Err(watcher.missing()),
                    Some(owner) => watcher
                        .call_owner(&owner, "RegisterStatusNotifierItem", &(name.as_str(),))
                        .await
                        .map(drop),
                };
                retry = match &result {
                    Ok(()) => {
                        offers.reset();
                        None
                    }
                    Err(_) if owners.current().is_none() => None,
                    // Also one that is there and lacks the method: it may still be starting.
                    Err(_) => Some(offers.next()),
                };
                self.publish(match result {
                    Ok(()) => Availability::Available,
                    Err(reason) => {
                        tracing::info!(%reason, "no tray shows the icon");
                        Availability::Unavailable(reason)
                    }
                });
            }
            tokio::select! {
                () = owners.changed() => offer = true,
                () = after(retry) => offer = true,
                changed = self.wanted.changed() => {
                    if changed.is_err() {
                        // The tray is being dropped, and this task with it.
                        std::future::pending::<()>().await;
                    }
                    tokio::time::sleep_until(heard + PACE).await;
                    heard = tokio::time::Instant::now();
                    if let Err(error) = self.show(connection).await {
                        tracing::debug!(%error, "the tray could not be told of a change");
                    }
                }
                () = connection.closed() => return Unavailable::BusClosed,
            }
        }
    }

    /// Takes on the state the daemon wants, and tells the tray what changed.
    async fn show(&mut self, connection: &Connection) -> zbus::Result<()> {
        let state = self.wanted.borrow_and_update().clone();
        let (icon, summary, menu) = {
            let mut shown = self.shared.shown();
            let menu = shown.menu.set(&state).then_some(shown.menu.revision);
            let changed = (
                shown.state.icon != state.icon,
                shown.state.summary != state.summary,
                menu,
            );
            shown.state = state;
            changed
        };
        let item = |signal: &'static str| {
            connection.emit_signal(None::<&str>, ITEM_PATH, ITEM_INTERFACE, signal, &())
        };
        if icon {
            item("NewIcon").await?;
            item("NewAttentionIcon").await?;
            let status = self.shared.shown().state.status();
            connection
                .emit_signal(
                    None::<&str>,
                    ITEM_PATH,
                    ITEM_INTERFACE,
                    "NewStatus",
                    &(status,),
                )
                .await?;
        }
        if icon || summary {
            item("NewToolTip").await?;
        }
        if let Some(revision) = menu {
            connection
                .emit_signal(
                    None::<&str>,
                    MENU_PATH,
                    MENU_INTERFACE,
                    "LayoutUpdated",
                    &(revision, ROOT),
                )
                .await?;
        }
        Ok(())
    }

    fn publish(&self, new: Availability) {
        self.availability.send_if_modified(|old| {
            let changed = *old != new;
            if changed {
                *old = new;
            }
            changed
        });
    }
}

impl TrayState {
    /// The standard's word for how much the icon wants to be seen. Never `Passive`, which trays
    /// hide: the user decides that with the setting and in the tray itself.
    fn status(&self) -> &'static str {
        match self.icon {
            TrayIcon::Attention => "NeedsAttention",
            TrayIcon::Idle | TrayIcon::Syncing | TrayIcon::Paused => "Active",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_token_is_good_for_one_click_and_a_short_time() {
        let (events, mut sent) = mpsc::channel(QUEUE);
        let state = TrayState {
            icon: TrayIcon::Idle,
            summary: "Up to date".into(),
            paused: false,
            folders: Vec::new(),
        };
        let shared = Shared {
            shown: Mutex::new(Shown {
                state,
                menu: Menu::default(),
                token: None,
            }),
            events,
        };
        let token = ActivationToken::new("token");
        let mut click = |age: Duration| {
            let came = Instant::now().checked_sub(age).unwrap();
            shared.shown().token = token.clone().map(|token| (token, came));
            shared.send(TrayCommand::OpenWindow);
            sent.try_recv().unwrap().token
        };
        assert_eq!(click(TOKEN_LIFE / 2), token);
        assert_eq!(click(TOKEN_LIFE + Duration::from_secs(1)), None);
        assert!(shared.shown().token.is_none());
    }
}
