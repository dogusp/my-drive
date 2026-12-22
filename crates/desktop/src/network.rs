//! Whether there is a network, and whether it is metered (ARCHITECTURE §8): `NetworkManager` on
//! the system bus, or the `NetworkMonitor` portal in the Flatpak.
//!
//! It is a hint, never a permission: without it (a system that uses another network service) the
//! state is [`NetworkState::Unavailable`], and my-drive simply tries its transfers. What a signal
//! says is not read: a signal only means that the state is asked for again, a moment later, so a
//! burst of them costs one question.

use std::{collections::HashMap, sync::Arc, time::Duration};

use tokio::sync::{Notify, watch};
use zbus::{Connection, MatchRule, OwnedVariant, message::Type, names::OwnedUniqueName};

use crate::{
    Surroundings, Unavailable,
    bus::{Background, Backoff, Owners, Service, after, subscribe},
    portal::{PORTAL_NAME, PORTAL_PATH},
};

/// The longest one call may take, by default.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(20);

/// How long signals are gathered before the state is asked for again.
const SETTLE: Duration = Duration::from_millis(250);

/// How far the network reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connectivity {
    /// The service does not know; try.
    Unknown,
    /// No network.
    None,
    /// A network without the internet, or with only a part of it.
    Limited,
    /// Behind a page that wants something first, as in hotels.
    CaptivePortal,
    /// The internet.
    Full,
}

/// Whether the user pays for the network by the amount, or has little of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metered {
    /// The service does not know; treated as [`Metered::No`] by the settings (DESIGN §9.3).
    Unknown,
    /// It is not, for all the service knows.
    No,
    /// It is, or the service guesses so (a phone's hotspot).
    Yes,
}

/// The network at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Network {
    /// How far it reaches.
    pub connectivity: Connectivity,
    /// Whether it is metered.
    pub metered: Metered,
}

/// What is known of the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetworkState {
    /// Not asked yet.
    Starting,
    /// What the service said last.
    Known(Network),
    /// Nobody can say, and why.
    Unavailable(Unavailable),
}

/// Follows the network until it is dropped.
#[derive(Debug)]
pub struct NetworkMonitor {
    state: watch::Receiver<NetworkState>,
    _task: Background,
}

impl NetworkMonitor {
    /// Starts following. `connection` is the system bus natively, and the session bus in the
    /// Flatpak.
    #[must_use]
    pub fn start(connection: Connection, surroundings: Surroundings) -> Self {
        Self::start_with(connection, surroundings, CALL_TIMEOUT)
    }

    /// [`NetworkMonitor::start`] with another limit for one call.
    #[must_use]
    pub fn start_with(
        connection: Connection,
        surroundings: Surroundings,
        call_timeout: Duration,
    ) -> Self {
        let (sender, state) = watch::channel(NetworkState::Starting);
        let source = Source::new(connection, surroundings, call_timeout);
        Self {
            state,
            _task: Background::spawn(async move { source.follow(&sender).await }),
        }
    }

    /// The state, and every change of it.
    #[must_use]
    pub fn state(&self) -> watch::Receiver<NetworkState> {
        self.state.clone()
    }
}

struct Source {
    service: Service,
    kind: Surroundings,
}

impl Source {
    fn new(connection: Connection, kind: Surroundings, timeout: Duration) -> Self {
        let (name, path, interface) = match kind {
            Surroundings::Native => (
                "org.freedesktop.NetworkManager",
                "/org/freedesktop/NetworkManager",
                "org.freedesktop.NetworkManager",
            ),
            Surroundings::Flatpak => (
                PORTAL_NAME,
                PORTAL_PATH,
                "org.freedesktop.portal.NetworkMonitor",
            ),
        };
        Self {
            service: Service {
                connection,
                name,
                path,
                interface,
                timeout,
            },
            kind,
        }
    }

    async fn follow(&self, state: &watch::Sender<NetworkState>) {
        let publish = |new: NetworkState| {
            state.send_if_modified(|old| {
                let changed = *old != new;
                if changed {
                    tracing::debug!(state = ?new, "network");
                    *old = new;
                }
                changed
            });
        };
        let mut waits = Backoff::default();
        let (mut owners, changed, _signals) = loop {
            match self.connect().await {
                Ok(connected) => break connected,
                Err(Unavailable::BusClosed) => {
                    return publish(NetworkState::Unavailable(Unavailable::BusClosed));
                }
                Err(reason) => publish(NetworkState::Unavailable(reason)),
            }
            tokio::time::sleep(waits.next()).await;
        };
        waits.reset();
        loop {
            let retry = match self.read(&mut owners).await {
                Ok(network) => {
                    waits.reset();
                    publish(NetworkState::Known(network));
                    None
                }
                Err(reason) => {
                    // NetworkManager is waited for; the portal is started again. One that is there
                    // and lacks what is asked may still be starting.
                    let waiting = self.kind == Surroundings::Native && owners.current().is_none();
                    publish(NetworkState::Unavailable(reason));
                    (!waiting).then(|| waits.next())
                }
            };
            tokio::select! {
                () = changed.notified() => tokio::time::sleep(SETTLE).await,
                () = owners.changed() => {}
                () = after(retry) => {}
                () = self.service.connection.closed() => {
                    return publish(NetworkState::Unavailable(Unavailable::BusClosed));
                }
            }
        }
    }

    async fn connect(&self) -> Result<(Owners, Arc<Notify>, Background), Unavailable> {
        let owners = self.service.owners().await?;
        let changed = Arc::new(Notify::new());
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(self.service.name)
            .path(self.service.path);
        let rule = match self.kind {
            Surroundings::Native => rule
                .interface("org.freedesktop.DBus.Properties")
                .member("PropertiesChanged")
                .add_arg(self.service.interface),
            Surroundings::Flatpak => rule.interface(self.service.interface).member("changed"),
        };
        let rule = rule.build().map_err(|_| self.service.bad_answer())?;
        let from_owner = owners.sender_check();
        let wake = Arc::clone(&changed);
        let signals = subscribe(
            &self.service.connection,
            rule,
            self.service.timeout,
            move |message| {
                if from_owner(&message) {
                    wake.notify_one();
                }
            },
        )
        .await
        .map_err(|_| {
            if self.service.connection.is_closed() {
                Unavailable::BusClosed
            } else {
                Unavailable::NotAnswering {
                    service: self.service.name,
                }
            }
        })?;
        Ok((owners, changed, signals))
    }

    async fn read(&self, owners: &mut Owners) -> Result<Network, Unavailable> {
        let owner = match (owners.seen(), self.kind) {
            (Some(owner), _) => owner,
            (None, Surroundings::Native) => return Err(self.service.missing()),
            (None, Surroundings::Flatpak) => {
                let owner = self.service.start(owners).await?;
                owners.seen();
                owner
            }
        };
        match self.kind {
            Surroundings::Native => self.read_network_manager(&owner).await,
            Surroundings::Flatpak => {
                let reply = self.service.call_owner(&owner, "GetStatus", &()).await?;
                let status: HashMap<String, OwnedVariant> = self.service.read(&reply)?;
                from_portal(&status).ok_or_else(|| self.service.bad_answer())
            }
        }
    }

    async fn read_network_manager(&self, owner: &OwnedUniqueName) -> Result<Network, Unavailable> {
        let connectivity: u32 = self.service.property(owner, "Connectivity").await?;
        let metered: u32 = self.service.property(owner, "Metered").await?;
        Ok(from_network_manager(connectivity, metered))
    }
}

/// `NMConnectivityState` and `NMMetered`; a value they do not have is as good as unknown.
fn from_network_manager(connectivity: u32, metered: u32) -> Network {
    Network {
        connectivity: match connectivity {
            1 => Connectivity::None,
            2 => Connectivity::CaptivePortal,
            3 => Connectivity::Limited,
            4 => Connectivity::Full,
            _ => Connectivity::Unknown,
        },
        metered: match metered {
            1 | 3 => Metered::Yes,
            2 | 4 => Metered::No,
            _ => Metered::Unknown,
        },
    }
}

/// The portal's `GetStatus`; `None` when a value is missing or has another type.
fn from_portal(status: &HashMap<String, OwnedVariant>) -> Option<Network> {
    let flag = |name: &str| {
        status
            .get(name)
            .and_then(|value| bool::try_from(&**value).ok())
    };
    let level = status
        .get("connectivity")
        .and_then(|value| u32::try_from(&**value).ok())?;
    let connectivity = match (flag("available")?, level) {
        (false, _) => Connectivity::None,
        (true, 1 | 2) => Connectivity::Limited,
        (true, 3) => Connectivity::CaptivePortal,
        (true, 4) => Connectivity::Full,
        (true, _) => Connectivity::Unknown,
    };
    Some(Network {
        connectivity,
        metered: if flag("metered")? {
            Metered::Yes
        } else {
            Metered::No
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use zbus::Variant;

    fn status(entries: Vec<(&str, Variant<'static>)>) -> HashMap<String, OwnedVariant> {
        entries
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.try_into_owned().unwrap()))
            .collect()
    }

    #[test]
    fn a_guess_of_networkmanager_counts() {
        assert_eq!(from_network_manager(4, 3).metered, Metered::Yes);
        assert_eq!(from_network_manager(4, 4).metered, Metered::No);
        assert_eq!(from_network_manager(4, 0).metered, Metered::Unknown);
    }

    #[test]
    fn the_portals_answer_is_read_or_refused_whole() {
        let good = status(vec![
            ("available", true.into()),
            ("metered", true.into()),
            ("connectivity", 4_u32.into()),
        ]);
        assert_eq!(
            from_portal(&good),
            Some(Network {
                connectivity: Connectivity::Full,
                metered: Metered::Yes
            })
        );
        let wrong_type = status(vec![
            ("available", "yes".into()),
            ("metered", true.into()),
            ("connectivity", 4_u32.into()),
        ]);
        assert_eq!(from_portal(&wrong_type), None);
        assert_eq!(from_portal(&status(vec![("available", true.into())])), None);
    }

    proptest! {
        #[test]
        fn numbers_no_standard_has_are_unknown(connectivity in 5_u32.., metered in 5_u32..) {
            let network = from_network_manager(connectivity, metered);
            prop_assert_eq!(network.connectivity, Connectivity::Unknown);
            prop_assert_eq!(network.metered, Metered::Unknown);
        }
    }
}
