//! A stand-in for `xdg-desktop-portal`'s Settings interface, `org.freedesktop.portal.Settings`
//! on `org.freedesktop.portal.Desktop`: `ReadAll` answers from a table the test fills, and
//! [`FakePortal::change`] sends `SettingChanged` as the portal does when the user changes a
//! setting.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use zbus::{Connection, OwnedVariant, Variant, interface, object_server::SignalEmitter};

/// The portal's object path.
pub const PATH: &str = "/org/freedesktop/portal/desktop";

/// The portal's bus name.
pub const NAME: &str = "org.freedesktop.portal.Desktop";

type Table = HashMap<String, HashMap<String, OwnedVariant>>;

/// What the fake portal knows, shared with its interface.
#[derive(Debug, Default)]
struct State {
    table: Table,
    /// Sent as `SettingChanged` while `ReadAll` is being answered, before its reply: what a
    /// client that subscribes only after reading would miss.
    during_read: Vec<(String, String, u32)>,
    read_alls: usize,
}

struct Settings {
    state: Arc<Mutex<State>>,
}

#[interface(name = "org.freedesktop.portal.Settings")]
impl Settings {
    async fn read_all(
        &self,
        namespaces: Vec<String>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Table {
        let (answer, during) = {
            let Ok(mut state) = self.state.lock() else {
                return Table::new();
            };
            state.read_alls += 1;
            let answer = state
                .table
                .iter()
                .filter(|(namespace, _)| namespaces.iter().any(|wanted| wanted == *namespace))
                .map(|(namespace, keys)| {
                    let keys = keys
                        .iter()
                        .filter_map(|(key, value)| Some((key.clone(), value.try_clone().ok()?)))
                        .collect();
                    (namespace.clone(), keys)
                })
                .collect();
            (answer, std::mem::take(&mut state.during_read))
        };
        for (namespace, key, value) in during {
            let _ = Self::setting_changed(&emitter, &namespace, &key, Variant::from(value)).await;
        }
        answer
    }

    #[zbus(property, name = "version")]
    #[allow(
        clippy::unused_self,
        reason = "a D-Bus property is a method of its interface"
    )]
    fn version(&self) -> u32 {
        2
    }

    #[zbus(signal)]
    async fn setting_changed(
        emitter: &SignalEmitter<'_>,
        namespace: &str,
        key: &str,
        value: Variant<'_>,
    ) -> zbus::Result<()>;
}

/// The fake portal. Dropping it closes its connection, and the bus releases the name.
#[derive(Debug, Clone)]
pub struct FakePortal {
    connection: Connection,
    state: Arc<Mutex<State>>,
}

impl FakePortal {
    /// Serves the portal on `connection` and takes its name there.
    pub async fn serve(connection: Connection) -> zbus::Result<Self> {
        let state = Arc::new(Mutex::new(State::default()));
        connection
            .object_server()
            .at(
                PATH,
                Settings {
                    state: Arc::clone(&state),
                },
            )
            .await?;
        connection.request_name(NAME).await?;
        Ok(Self { connection, state })
    }

    /// Connects to the bus at `address` and serves the portal there.
    pub async fn start(address: &str) -> zbus::Result<Self> {
        let connection = zbus::connection::Builder::address(address).build().await?;
        Self::serve(connection).await
    }

    /// Sets a value `ReadAll` answers with, without telling anyone.
    pub fn set(&self, namespace: &str, key: &str, value: u32) {
        if let Ok(mut state) = self.state.lock() {
            state
                .table
                .entry(namespace.to_owned())
                .or_default()
                .insert(key.to_owned(), OwnedVariant::from(value));
        }
    }

    /// Makes the next `ReadAll` send `SettingChanged` for this value before it answers, without
    /// putting the value in its answer.
    pub fn change_during_next_read(&self, namespace: &str, key: &str, value: u32) {
        if let Ok(mut state) = self.state.lock() {
            state
                .during_read
                .push((namespace.to_owned(), key.to_owned(), value));
        }
    }

    /// How many times `ReadAll` was called.
    pub fn read_alls(&self) -> usize {
        self.state.lock().map_or(0, |state| state.read_alls)
    }

    /// Changes a setting as the user would: the table and a `SettingChanged` signal.
    pub async fn change(&self, namespace: &str, key: &str, value: u32) -> zbus::Result<()> {
        self.set(namespace, key, value);
        let emitter = SignalEmitter::new(&self.connection, PATH)?;
        Settings::setting_changed(&emitter, namespace, key, Variant::from(value)).await
    }
}
