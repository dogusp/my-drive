//! A stand-in for the daemon: it owns the daemon's bus name and serves its interface, but its
//! `Version` answers as the test says, which the real daemon never would: never, with any
//! text, with an error of its own carrying any message, or with an error named as the bus's.

use std::sync::{Arc, Mutex};

use my_drive_ipc::{BUS_NAME, OBJECT_PATH};
use zbus::{Connection, fdo, interface};

/// How `Version` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Never: the read hangs until the caller gives up.
    Never,
    /// With this text.
    Text(String),
    /// With an error of the daemon's own carrying this message:
    /// `org.freedesktop.DBus.Error.NotSupported`, an answer a service's object server gives,
    /// which the client counts as the daemon's.
    Error(String),
    /// With an `org.freedesktop.DBus.Error.AccessDenied` error carrying this message: a name
    /// the client counts as the bus refusing the call.
    Refused(String),
}

/// The fake daemon. Dropping it closes its connection, and the bus releases the name.
#[derive(Debug)]
pub struct FakeDaemon {
    connection: Connection,
    answer: Arc<Mutex<Answer>>,
}

struct Daemon {
    answer: Arc<Mutex<Answer>>,
}

#[interface(name = "io.github.dogusp.MyDrive.Daemon1")]
impl Daemon {
    #[zbus(property(emits_changed_signal = "const"))]
    async fn version(&self) -> fdo::Result<String> {
        let answer = self
            .answer
            .lock()
            .map_or(Answer::Never, |answer| answer.clone());
        match answer {
            Answer::Never => std::future::pending().await,
            Answer::Text(text) => Ok(text),
            Answer::Error(message) => Err(fdo::Error::NotSupported(message)),
            Answer::Refused(message) => Err(fdo::Error::AccessDenied(message)),
        }
    }
}

impl FakeDaemon {
    /// Connects to the bus at `address`, serves the daemon's object and takes its name.
    pub async fn start(address: &str, answer: Answer) -> zbus::Result<Self> {
        let answer = Arc::new(Mutex::new(answer));
        let connection = zbus::connection::Builder::address(address)
            .serve_at(
                OBJECT_PATH,
                Daemon {
                    answer: Arc::clone(&answer),
                },
            )
            .name(BUS_NAME)
            .build()
            .await?;
        Ok(Self { connection, answer })
    }

    /// Changes how `Version` answers from now on.
    pub fn answer(&self, answer: Answer) {
        if let Ok(mut current) = self.answer.lock() {
            *current = answer;
        }
    }

    /// Closes the connection, which releases the name, and waits until it is closed.
    pub async fn stop(self) {
        let _ = self.connection.close().await;
    }
}
