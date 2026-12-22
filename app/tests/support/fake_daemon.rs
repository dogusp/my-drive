//! A stand-in for the daemon: it owns the daemon's bus name and serves its interface, but its
//! `Version` answers as the test says, which the real daemon never would: never, with any
//! text, with an error of its own carrying any message, or with an error named as the bus's.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::StreamExt as _;
use my_drive_ipc::{BUS_NAME, OBJECT_PATH};
use tokio::sync::watch;
use zbus::{Connection, MessageStream, fdo, interface, message::Type};

/// The interface of the signal [`FakeDaemon::calls`] sends itself.
const BARRIER: &str = "io.github.dogusp.MyDrive.Test.Barrier";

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
    /// Every method call that reached the fake's connection, whatever its interface or
    /// object: counted from the connection's own stream of incoming messages, set up before the
    /// fake takes the daemon's name.
    calls: Arc<AtomicUsize>,
    /// How many barriers the counter has passed.
    barriers: watch::Receiver<usize>,
    counter: tokio::task::JoinHandle<()>,
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.counter.abort();
    }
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
    /// Connects to the bus at `address`, serves the daemon's object, starts counting every
    /// method call the connection receives, and then takes the daemon's name.
    pub async fn start(address: &str, answer: Answer) -> zbus::Result<Self> {
        let answer = Arc::new(Mutex::new(answer));
        let calls = Arc::new(AtomicUsize::new(0));
        let connection = zbus::connection::Builder::address(address)
            .serve_at(
                OBJECT_PATH,
                Daemon {
                    answer: Arc::clone(&answer),
                },
            )
            .build()
            .await?;
        let mut incoming = MessageStream::from(&connection);
        let (passed, barriers) = watch::channel(0);
        let counter = tokio::spawn({
            let calls = Arc::clone(&calls);
            async move {
                while let Some(message) = incoming.next().await {
                    let Ok(message) = message else { continue };
                    let header = message.header();
                    if message.message_type() == Type::MethodCall {
                        calls.fetch_add(1, Ordering::SeqCst);
                    } else if header.interface().is_some_and(|name| name == BARRIER) {
                        passed.send_modify(|count| *count += 1);
                    }
                }
            }
        });
        connection.request_name(BUS_NAME).await?;
        Ok(Self {
            connection,
            answer,
            calls,
            barriers,
            counter,
        })
    }

    /// How many method calls reached the fake's connection, to any object or interface: a
    /// window that sends an unchecked owner nothing leaves this at 0.
    ///
    /// The object server answers a call independently of the counter, so a caller may have its
    /// answer before the call is counted. This first sends the fake a signal of its own through
    /// the bus and waits until the counter has read it: the bus keeps the order, so every call
    /// that reached the fake before this one was asked is counted.
    ///
    /// # Panics
    ///
    /// When the bus does not bring the signal back in time.
    pub async fn calls(&self) -> usize {
        let mut barriers = self.barriers.clone();
        let before = *barriers.borrow_and_update();
        let own = self.connection.unique_name().expect("the fake has a name");
        self.connection
            .emit_signal(Some(own.as_ref()), OBJECT_PATH, BARRIER, "Reached", &())
            .await
            .expect("cannot send the fake its own signal");
        tokio::time::timeout(
            Duration::from_secs(10),
            barriers.wait_for(|passed| *passed > before),
        )
        .await
        .expect("the bus did not bring the fake's own signal back")
        .expect("the counter stopped");
        self.calls.load(Ordering::SeqCst)
    }

    /// Changes how `Version` answers from now on.
    pub fn answer(&self, answer: Answer) {
        if let Ok(mut current) = self.answer.lock() {
            *current = answer;
        }
    }

    /// Closes the connection, which releases the name, and waits until it is closed.
    pub async fn stop(self) {
        let _ = self.connection.clone().close().await;
    }
}
