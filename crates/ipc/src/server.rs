//! The server side of the daemon's interface: the object the daemon serves and how it claims
//! its name on the bus.

use zbus::{
    Connection,
    fdo::{RequestNameFlags, RequestNameReply},
    interface,
    object_server::Interface,
};

use crate::{BUS_NAME, Error, OBJECT_PATH};

/// The object the daemon serves at [`OBJECT_PATH`], implementing [`crate::INTERFACE`].
///
/// Everything it answers comes from the state the daemon gives it; it decides nothing itself.
///
/// Every error a member of the interface returns is named under [`crate::ERROR_PREFIX`], never
/// `org.freedesktop.DBus.Error.*`, which clients read as the bus's answers (the crate's "Error
/// names"). The tests below call the interface every way it can fail and check that.
#[derive(Debug, Clone)]
pub struct DaemonInterface {
    version: String,
}

impl DaemonInterface {
    /// Creates the object. `version` is the daemon's own version, as in its `Cargo.toml`
    /// (`env!("CARGO_PKG_VERSION")` in the daemon).
    #[must_use]
    pub fn new(version: impl Into<String>) -> Self {
        Self {
            version: version.into(),
        }
    }
}

#[interface(name = "io.github.dogusp.MyDrive.Daemon1")]
impl DaemonInterface {
    /// The daemon's version, as in its `Cargo.toml`. It never changes while a daemon runs.
    #[zbus(property(emits_changed_signal = "const"))]
    fn version(&self) -> String {
        self.version.clone()
    }
}

/// The daemon's hold on the bus: its object is served and it owns [`BUS_NAME`].
///
/// Dropping it keeps both until the connection closes; [`Registration::release`] gives them up
/// before that, so a new daemon can start at once.
#[derive(Debug)]
#[must_use = "the name is held until the connection closes or `release` is called"]
pub struct Registration {
    connection: Connection,
}

impl Registration {
    /// Gives up [`BUS_NAME`] and stops serving the object, in that order, so no call reaches a
    /// half-removed daemon.
    ///
    /// # Errors
    ///
    /// [`Error::Release`] when the bus does not answer the request or the object cannot be
    /// removed; the bus releases the name anyway when the connection closes.
    /// [`Error::NotOwner`] when this connection no longer owned the name, so this release did
    /// not free it. The object is removed in both cases where the call got that far.
    pub async fn release(self) -> Result<(), Error> {
        let released = self
            .connection
            .release_name(BUS_NAME)
            .await
            .map_err(Error::Release)?;
        self.connection
            .object_server()
            .remove::<DaemonInterface, _>(OBJECT_PATH)
            .await
            .map_err(Error::Release)?;
        if released {
            Ok(())
        } else {
            Err(Error::NotOwner)
        }
    }
}

/// Serves `daemon` at [`OBJECT_PATH`] on `connection`, then claims [`BUS_NAME`].
///
/// The object is registered first, so a call that started the daemon through D-Bus activation,
/// which the bus delivers as soon as the name has an owner, always finds it. The name is asked
/// for without queueing and without allowing replacement: owning it is the lock that keeps one
/// daemon per session, and no other program can take it over.
///
/// # Errors
///
/// [`Error::AlreadyRunning`] when another connection owns the name (the object is removed again
/// before returning), [`Error::Register`] when the object cannot be registered or this
/// connection already serves one, [`Error::RequestName`] when the bus fails the request.
pub async fn serve(
    connection: &Connection,
    daemon: DaemonInterface,
) -> Result<Registration, Error> {
    let objects = connection.object_server();
    let refused = objects
        .at(OBJECT_PATH, daemon)
        .await
        .map_err(Error::Register)?;
    if refused.is_some() {
        return Err(Error::Register(zbus::Error::InterfaceExists(
            DaemonInterface::name(),
            // `OBJECT_PATH` is a valid object path: `at` above has just parsed it.
            zbus::ObjectPath::from_static_str_unchecked(OBJECT_PATH),
        )));
    }

    match connection
        .request_name_with_flags(BUS_NAME, RequestNameFlags::DO_NOT_QUEUE)
        .await
    {
        Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => Ok(Registration {
            connection: connection.clone(),
        }),
        // Without `DO_NOT_QUEUE` the bus would queue us; with it, a taken name is `NameTaken`.
        // Should a bus queue us anyway, leave the queue: waiting would make a second daemon.
        Ok(RequestNameReply::InQueue) => {
            let _ = connection.release_name(BUS_NAME).await;
            remove_object(connection).await;
            Err(Error::AlreadyRunning)
        }
        // zbus turns the bus's `Exists` reply into `Err(NameTaken)`, so `Ok(Exists)` cannot
        // happen; it is matched with it so that a zbus that returned it would still be right.
        Err(zbus::Error::NameTaken) | Ok(RequestNameReply::Exists) => {
            remove_object(connection).await;
            Err(Error::AlreadyRunning)
        }
        Err(error) => {
            remove_object(connection).await;
            Err(Error::RequestName(error))
        }
    }
}

/// Removes the object [`serve`] registered, when serving failed. A failure here is not
/// reported: the caller already gets the error that matters, and a daemon that cannot claim the
/// name exits right after.
async fn remove_object(connection: &Connection) {
    let _ = connection
        .object_server()
        .remove::<DaemonInterface, _>(OBJECT_PATH)
        .await;
}

#[cfg(test)]
mod tests {
    use super::DaemonInterface;
    use crate::{
        ERROR_PREFIX, INTERFACE, OBJECT_PATH,
        error::{SERVICE_ANSWERS, error_name},
    };
    use zbus::{Guid, Variant, connection::Builder, object_server::Interface};

    #[test]
    fn the_object_implements_the_published_interface() {
        assert_eq!(DaemonInterface::name().as_str(), crate::INTERFACE);
    }

    #[test]
    fn the_object_reports_the_version_it_was_given() {
        assert_eq!(DaemonInterface::new("1.2.3-test").version(), "1.2.3-test");
    }

    /// The standard interface of property reads and writes.
    const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

    /// The `name` attributes of the `<kind …>` elements of introspection XML.
    fn members<'a>(xml: &'a str, kind: &str) -> Vec<&'a str> {
        let opening = format!("<{kind} name=\"");
        xml.match_indices(&opening)
            .filter_map(|(start, _)| {
                let rest = &xml[start + opening.len()..];
                rest.find('"').map(|end| &rest[..end])
            })
            .collect()
    }

    #[test]
    fn the_interface_has_exactly_the_members_whose_errors_are_tested() {
        // A new method, property or signal changes this list: it comes with its error cases in
        // `every_error_the_interface_returns_is_named_as_the_daemons_or_its_object_servers`,
        // and its own errors named under `ERROR_PREFIX`.
        let mut xml = String::new();
        DaemonInterface::new("1").introspect_to_writer(&mut xml, 0);
        assert_eq!(members(&xml, "method"), Vec::<&str>::new(), "{xml}");
        assert_eq!(members(&xml, "signal"), Vec::<&str>::new(), "{xml}");
        assert_eq!(members(&xml, "property"), ["Version"], "{xml}");
    }

    #[tokio::test]
    async fn every_error_the_interface_returns_is_named_as_the_daemons_or_its_object_servers() {
        let (server_socket, client_socket) = std::os::unix::net::UnixStream::pair().unwrap();
        let server = Builder::unix_stream(server_socket)
            .p2p()
            .server(Guid::generate())
            .serve_at(OBJECT_PATH, DaemonInterface::new("1"))
            .build();
        let client = Builder::unix_stream(client_socket).p2p().build();
        let (server, client) = tokio::join!(server, client);
        let (_server, client) = (server.unwrap(), client.unwrap());

        let calls: Vec<(&str, zbus::Result<zbus::message::Message>)> = vec![
            (
                "an unknown property",
                client
                    .call_method(
                        None::<()>,
                        OBJECT_PATH,
                        Some(PROPERTIES),
                        "Get",
                        &(INTERFACE, "Nope"),
                    )
                    .await,
            ),
            (
                "setting the read-only version",
                client
                    .call_method(
                        None::<()>,
                        OBJECT_PATH,
                        Some(PROPERTIES),
                        "Set",
                        &(INTERFACE, "Version", Variant::from("2")),
                    )
                    .await,
            ),
            (
                "a property read with wrong arguments",
                client
                    .call_method(None::<()>, OBJECT_PATH, Some(PROPERTIES), "Get", &(7_u32,))
                    .await,
            ),
            (
                "an unknown method",
                client
                    .call_method(None::<()>, OBJECT_PATH, Some(INTERFACE), "Nope", &())
                    .await,
            ),
            (
                "an unknown interface",
                client
                    .call_method(
                        None::<()>,
                        OBJECT_PATH,
                        Some("org.example.Nope"),
                        "Ping",
                        &(),
                    )
                    .await,
            ),
            (
                "an unknown object",
                client
                    .call_method(None::<()>, "/nope", Some(INTERFACE), "Ping", &())
                    .await,
            ),
        ];
        for (case, result) in calls {
            let Err(error) = result else {
                panic!("{case}: succeeded");
            };
            let name = error_name(&error).unwrap_or_else(|| panic!("{case}: {error:?}"));
            assert!(
                name.starts_with(ERROR_PREFIX) || SERVICE_ANSWERS.contains(&name.as_str()),
                "{case}: {name}"
            );
        }
    }
}
