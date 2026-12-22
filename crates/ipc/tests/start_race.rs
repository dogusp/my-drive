//! The call that starts the daemon reaches it the moment it owns its name. zbus takes calls in a
//! task of its own, which on a busy machine may not have begun by then, and drops what comes
//! before it: here that task is held back, and the call must still be answered.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "integration tests and their helpers: a panic is how a test fails"
)]

use std::{
    io,
    net::SocketAddr,
    os::fd::{AsFd as _, OwnedFd},
    path::Path,
    pin::Pin,
    process::{Command, ExitStatus, Stdio},
    task::{Context, Poll, ready},
    time::Duration,
};

use my_drive_ipc::{BUS_NAME, DaemonInterface, INTERFACE, OBJECT_PATH, serve};
use my_drive_test_bus::{TestBus, wait_for_owner};
use tokio::{net::UnixStream, task::JoinHandle};
use zbus::{
    connection::Builder,
    runtime::{
        Interest, IoSource,
        traits::{PollIo, Runtime, TaskHandle},
    },
};

/// How late the task that takes the calls begins.
const LATE: Duration = Duration::from_millis(400);

/// Tokio, but the object server's task begins [`LATE`].
struct LateObjectServer;

/// A copy of the connection's socket, watched by Tokio.
struct Registered(UnixStream);

struct Handle<T>(Option<JoinHandle<T>>);

impl<T> Drop for Handle<T> {
    fn drop(&mut self) {
        if let Some(task) = &self.0 {
            task.abort();
        }
    }
}

impl<T: Send + 'static> Future for Handle<T> {
    type Output = io::Result<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let task = self.0.as_mut().expect("a detached handle is gone");
        Pin::new(task).poll(cx).map_err(io::Error::other)
    }
}

impl<T: Send + 'static> TaskHandle<T> for Handle<T> {
    fn detach(mut self) {
        self.0 = None;
    }
}

impl PollIo for Registered {
    fn poll_io<T>(
        &self,
        cx: &mut Context<'_>,
        interest: Interest,
        mut operation: impl FnMut() -> io::Result<T>,
    ) -> Poll<io::Result<T>> {
        loop {
            let ready_for = match interest {
                Interest::Readable => {
                    ready!(self.0.poll_read_ready(cx))?;
                    tokio::io::Interest::READABLE
                }
                Interest::Writable => {
                    ready!(self.0.poll_write_ready(cx))?;
                    tokio::io::Interest::WRITABLE
                }
                other => unreachable!("a readiness zbus 6.6 does not have: {other:?}"),
            };
            match self.0.try_io(ready_for, &mut operation) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => return Poll::Ready(result),
            }
        }
    }
}

impl Runtime for LateObjectServer {
    type RegisteredIoSource = Registered;
    type Sleep = tokio::time::Sleep;
    type Task<T>
        = Handle<T>
    where
        T: Send + 'static;

    fn register_io_source(&self, source: IoSource) -> io::Result<Registered> {
        let copy = std::os::unix::net::UnixStream::from(source.as_fd().try_clone_to_owned()?);
        copy.set_nonblocking(true)?;
        UnixStream::from_std(copy).map(Registered)
    }

    fn sleep(&self, duration: Duration) -> tokio::time::Sleep {
        tokio::time::sleep(duration)
    }

    fn spawn<T>(&self, name: &str, future: impl Future<Output = T> + Send + 'static) -> Handle<T>
    where
        T: Send + 'static,
    {
        let late = name == "obj_server_task";
        Handle(Some(tokio::spawn(async move {
            if late {
                tokio::time::sleep(LATE).await;
            }
            future.await
        })))
    }

    fn connect_tcp(&self, _: SocketAddr) -> impl Future<Output = io::Result<IoSource>> + Send {
        std::future::ready(Err(io::ErrorKind::Unsupported.into()))
    }

    async fn connect_unix(&self, path: &Path) -> io::Result<IoSource> {
        let stream = UnixStream::connect(path).await?.into_std()?;
        Ok(OwnedFd::from(stream).into())
    }

    fn spawn_process(
        &self,
        _: Command,
        _: Stdio,
        _: Stdio,
        _: Stdio,
    ) -> io::Result<Pin<Box<dyn Future<Output = io::Result<ExitStatus>> + Send + 'static>>> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[tokio::test]
async fn a_call_made_as_soon_as_the_name_is_owned_is_answered() {
    let bus = TestBus::builder().start_or_fail();
    let daemon = Builder::address(bus.address())
        .runtime(LateObjectServer)
        .build()
        .await
        .unwrap();
    let client = bus.connect().await.unwrap();

    let call = async {
        wait_for_owner(&client, BUS_NAME, Duration::from_secs(10))
            .await
            .unwrap();
        let get = client.call_method(
            Some(BUS_NAME),
            OBJECT_PATH,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(INTERFACE, "Version"),
        );
        tokio::time::timeout(Duration::from_secs(5), get)
            .await
            .expect("the first call got no answer")
            .unwrap();
    };
    let (registration, ()) =
        tokio::join!(serve(&daemon, DaemonInterface::for_tests("1.0.0")), call);
    registration.unwrap().release().await.unwrap();
}
