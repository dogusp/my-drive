//! A socket that accepts D-Bus connections and never answers: a bus that hangs.

use std::{
    io,
    os::{
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use crate::escape::address_value;

/// How often the accepting thread looks for new connections and for the request to stop.
const ACCEPT_INTERVAL: Duration = Duration::from_millis(10);

/// Numbers the listeners of this process, for unique socket names.
static NEXT: AtomicUsize = AtomicUsize::new(0);

/// A socket in the abstract namespace that accepts every connection and never writes to it, so
/// a D-Bus client hangs in its handshake. Any user can connect to it: abstract sockets have no
/// file permissions. Dropping it closes the socket and every accepted connection.
#[derive(Debug)]
pub struct SilentListener {
    address: String,
    accepted: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SilentListener {
    /// Starts listening.
    ///
    /// # Errors
    ///
    /// The error of binding the socket or starting its thread.
    pub fn start() -> io::Result<Self> {
        let name = format!(
            "my-drive-test-silent-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let listener = UnixListener::bind_addr(&SocketAddr::from_abstract_name(&name)?)?;
        listener.set_nonblocking(true)?;
        let accepted = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("silent-listener".to_owned())
            .spawn({
                let accepted = Arc::clone(&accepted);
                let stop = Arc::clone(&stop);
                move || accept(&listener, &accepted, &stop)
            })?;
        Ok(Self {
            address: format!("unix:abstract={}", address_value(&name)),
            accepted,
            stop,
            thread: Some(thread),
        })
    }

    /// The D-Bus address of the socket.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// How many connections were accepted so far.
    #[must_use]
    pub fn accepted(&self) -> usize {
        self.accepted.load(Ordering::Acquire)
    }

    /// Waits up to `timeout` until at least one connection was accepted; returns whether one
    /// was.
    #[must_use]
    pub fn wait_for_connection(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.accepted() == 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(ACCEPT_INTERVAL);
        }
        true
    }
}

impl Drop for SilentListener {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Accepts connections and keeps them open, unanswered, until told to stop.
fn accept(listener: &UnixListener, accepted: &AtomicUsize, stop: &AtomicBool) {
    let mut connections: Vec<UnixStream> = Vec::new();
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((connection, _)) => {
                connections.push(connection);
                accepted.fetch_add(1, Ordering::AcqRel);
            }
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_INTERVAL);
            }
            Err(_) => std::thread::sleep(ACCEPT_INTERVAL),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_client_hangs_in_its_handshake_and_the_connection_is_seen() {
        let silent = SilentListener::start().unwrap();
        assert!(
            silent
                .address()
                .starts_with("unix:abstract=my-drive-test-silent-")
        );
        let connect = zbus::connection::Builder::address(silent.address()).build();
        let result = tokio::time::timeout(Duration::from_millis(300), connect).await;
        assert!(result.is_err(), "the handshake finished");
        assert!(silent.wait_for_connection(Duration::from_secs(5)));
        assert_eq!(silent.accepted(), 1);
    }
}
