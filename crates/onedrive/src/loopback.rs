//! The loopback redirect listener of the browser sign-in (ARCHITECTURE §5, RFC 8252 §7.3).
//!
//! It binds `127.0.0.1` on a random port, and `::1` on the same port, because the redirect is
//! `http://localhost:{port}` and a browser may resolve `localhost` to either; never `0.0.0.0` or
//! `::`. It accepts exactly one request: a `GET` of the exact path `/`, with a `Host` naming this
//! listener, whose `state` equals this attempt's, carrying either a `code` or an `error`.
//! Anything else (another path or method, a wrong or missing `state`, an error reply without the
//! right `state`, garbage, a request too large or too slow) is answered with a static page and
//! ignored without ending the attempt. Each connection has 10 seconds to send its request, at
//! most 32 are served at a time (a new one closes the oldest still sending its request, never
//! the one that brought the redirect), and the whole wait ends after 10 minutes or when the
//! caller cancels. The redirect counts the moment its request is read; its reply page is
//! written afterwards.
//!
//! Every page is static: no script, no image, no style sheet or font from elsewhere; a
//! `Content-Security-Policy` allows only the page's own inline style. Microsoft's error text is
//! HTML-escaped before it is shown.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use tokio::time::Instant;
use zeroize::Zeroizing;

use crate::cancel::CancelWaiter;
use crate::error::{Error, ProviderDetails, cap_text, leading_aadsts_code};
use crate::secret::{AuthorizationCode, State};

/// The most bytes a request's head (request line and headers) may have.
pub(crate) const MAX_HEAD: usize = 8 * 1024;

/// The most bytes read and thrown away after a reply, before closing.
const LINGER_BYTES: usize = 64 * 1024;
/// How long a reply lingers at most before closing.
const LINGER_TIME: Duration = Duration::from_millis(500);

/// How long the browser has to finish the sign-in (DESIGN §7.3: "Took too long (10 minutes)").
pub(crate) const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Limits of the listener; [`Limits::DEFAULT`] in production, shorter in tests.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// How long a connection has to send its whole request head.
    pub(crate) header_timeout: Duration,
    /// How long writing the reply page may take.
    pub(crate) write_timeout: Duration,
    /// Connections served at the same time; a new one closes the oldest still reading.
    pub(crate) max_connections: usize,
}

impl Limits {
    pub(crate) const DEFAULT: Self = Self {
        header_timeout: Duration::from_secs(10),
        write_timeout: Duration::from_secs(5),
        max_connections: 32,
    };
}

/// What the browser brought back.
#[derive(Debug)]
pub(crate) enum Redirect {
    /// An authorisation code, to be exchanged with this attempt's PKCE verifier.
    Code(AuthorizationCode),
    /// Microsoft's error, with this attempt's `state`.
    Error(ProviderDetails),
}

/// What became of one request.
#[derive(Debug)]
pub(crate) enum Verdict {
    /// Not this attempt's redirect: answered with `status` and ignored.
    Ignore { reason: &'static str, status: u16 },
    /// This attempt's redirect.
    Accept(Redirect),
}

impl Verdict {
    fn ignore(reason: &'static str, status: u16) -> Self {
        Self::Ignore { reason, status }
    }
}

/// The listening sockets of one attempt.
#[derive(Debug)]
pub(crate) struct LoopbackListener {
    v4: TcpListener,
    v6: Option<TcpListener>,
    port: u16,
}

/// How many random ports are tried when `::1` already has the port `127.0.0.1` got.
const BIND_ATTEMPTS: usize = 16;

impl LoopbackListener {
    /// Binds `127.0.0.1` on a port the system picks, then `::1` on the same port. If `::1` is
    /// taken there, another port is tried: a program on `::1` would otherwise receive the code
    /// of a browser that picked IPv6. Without IPv6 on the machine (`::1` cannot be bound at all),
    /// `127.0.0.1` alone is used; browsers cannot reach `::1` there either.
    pub(crate) async fn bind() -> Result<Self, Error> {
        let local = |source| Error::Local {
            context: "the sign-in listener could not be opened",
            source,
        };
        for _ in 0..BIND_ATTEMPTS {
            let v4 = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .await
                .map_err(local)?;
            let port = v4.local_addr().map_err(local)?.port();
            match TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))).await {
                Ok(v6) => {
                    return Ok(Self {
                        v4,
                        v6: Some(v6),
                        port,
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::AddrInUse => {}
                Err(error) => {
                    tracing::debug!(error = %error, "no IPv6 loopback; listening on 127.0.0.1 only");
                    return Ok(Self { v4, v6: None, port });
                }
            }
        }
        Err(local(io::Error::new(
            io::ErrorKind::AddrInUse,
            "no port is free on both 127.0.0.1 and ::1",
        )))
    }

    /// The port both sockets listen on.
    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    /// Whether `::1` is listened on too.
    #[cfg(test)]
    pub(crate) fn has_ipv6(&self) -> bool {
        self.v6.is_some()
    }

    /// The redirect URI for this listener: `http://localhost:{port}`, the registered
    /// [`REDIRECT_URI`](crate::REDIRECT_URI) with the port Microsoft allows to vary.
    pub(crate) fn redirect_uri(&self) -> String {
        format!("{}:{}", crate::REDIRECT_URI, self.port)
    }

    /// Serves requests until this attempt's redirect arrives, the deadline passes
    /// ([`Error::TimedOut`]) or the caller cancels ([`Error::Aborted`]). The redirect is
    /// returned as soon as its request is read and checked, before its reply page is written;
    /// that connection alone is left to finish its reply (bounded by the write timeout and
    /// the lingering close) and every other connection is closed. The sockets close when it
    /// returns.
    pub(crate) async fn wait(
        self,
        state: State,
        limits: Limits,
        deadline: Instant,
        cancel: &mut CancelWaiter,
    ) -> Result<Redirect, Error> {
        let state = Arc::new(state);
        let (accepted_tx, mut accepted_rx) = mpsc::channel::<(u64, Redirect)>(1);
        let mut connections = Connections::default();
        let timeout = tokio::time::sleep_until(deadline);
        tokio::pin!(timeout);
        loop {
            let accepted = tokio::select! {
                biased;
                Some((id, redirect)) = accepted_rx.recv() => {
                    connections.release(id);
                    return Ok(redirect);
                }
                () = cancel.cancelled() => return Err(Error::Aborted),
                () = &mut timeout => return Err(Error::TimedOut),
                accepted = self.v4.accept() => accepted,
                accepted = accept_if_open(self.v6.as_ref()) => accepted,
            };
            let stream = match accepted {
                Ok((stream, _peer)) => stream,
                Err(error) => {
                    // Running out of descriptors or an aborted handshake: not this attempt's
                    // end. A short pause keeps a persistent error from spinning.
                    tracing::debug!(error = %error, "the sign-in listener could not accept");
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    continue;
                }
            };
            connections.make_room(limits.max_connections);
            let phase = Arc::new(AtomicU8::new(READING));
            let id = connections.next_id();
            let handle = tokio::spawn(serve(
                stream,
                Arc::clone(&state),
                self.port,
                limits,
                Accepted {
                    id,
                    phase: Arc::clone(&phase),
                    sender: accepted_tx.clone(),
                },
            ));
            connections.push(id, handle.abort_handle(), phase);
        }
    }
}

/// A connection still reading its request head.
const READING: u8 = 0;
/// A connection answering a request that was not this attempt's redirect.
const REPLYING: u8 = 1;
/// The connection that brought this attempt's redirect.
const ACCEPTED: u8 = 2;

/// The connections being served. Dropping it closes every one still listed.
#[derive(Default)]
struct Connections {
    open: VecDeque<(u64, AbortHandle, Arc<AtomicU8>)>,
    last_id: u64,
}

impl Connections {
    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    fn push(&mut self, id: u64, handle: AbortHandle, phase: Arc<AtomicU8>) {
        self.open.push_back((id, handle, phase));
    }

    /// Frees a slot when `max` connections are open: the oldest one still reading its head
    /// goes first (an idle or slow connection is what floods are made of), then the oldest
    /// one writing a reply to a request that was ignored. The connection that brought this
    /// attempt's redirect is never closed.
    fn make_room(&mut self, max: usize) {
        self.open.retain(|(_, handle, _)| !handle.is_finished());
        if self.open.len() < max {
            return;
        }
        let victim = [READING, REPLYING].into_iter().find_map(|wanted| {
            self.open
                .iter()
                .position(|(_, _, phase)| phase.load(Ordering::Acquire) == wanted)
        });
        if let Some(at) = victim
            && let Some((_, handle, _)) = self.open.remove(at)
        {
            handle.abort();
        }
    }

    /// Keeps connection `id` running after the wait ends (it writes the reply page).
    fn release(&mut self, id: u64) {
        self.open.retain(|(open_id, _, _)| *open_id != id);
    }
}

impl Drop for Connections {
    fn drop(&mut self) {
        for (_, handle, _) in &self.open {
            handle.abort();
        }
    }
}

/// How a connection reports this attempt's redirect to [`LoopbackListener::wait`].
struct Accepted {
    id: u64,
    phase: Arc<AtomicU8>,
    sender: mpsc::Sender<(u64, Redirect)>,
}

async fn accept_if_open(listener: Option<&TcpListener>) -> io::Result<(TcpStream, SocketAddr)> {
    match listener {
        Some(listener) => listener.accept().await,
        None => std::future::pending().await,
    }
}

/// What reading a request head gave.
enum Head {
    Complete(Zeroizing<Vec<u8>>),
    TooLarge,
    Closed,
}

/// Reads until the blank line that ends the head, at most [`MAX_HEAD`] bytes. The buffer never
/// grows, so the code it may hold is in one place and wiped when dropped.
async fn read_head(stream: &mut TcpStream) -> io::Result<Head> {
    let mut buffer = Zeroizing::new(vec![0u8; MAX_HEAD]);
    let mut filled = 0;
    loop {
        if filled == MAX_HEAD {
            return Ok(Head::TooLarge);
        }
        let read = stream.read(&mut buffer[filled..]).await?;
        if read == 0 {
            return Ok(Head::Closed);
        }
        let search_from = filled.saturating_sub(3);
        filled += read;
        if let Some(end) = find(&buffer[search_from..filled], b"\r\n\r\n") {
            buffer.truncate(search_from + end);
            return Ok(Head::Complete(buffer));
        }
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Serves one connection: reads its request, reports this attempt's redirect at once if that
/// is what it carried, then answers it.
async fn serve(
    mut stream: TcpStream,
    state: Arc<State>,
    port: u16,
    limits: Limits,
    accepted: Accepted,
) {
    let head = tokio::time::timeout(limits.header_timeout, read_head(&mut stream)).await;
    let page = match head {
        Ok(Ok(Head::Complete(head))) => match parse_request(&head, &state, port) {
            Verdict::Accept(redirect) => {
                let page = reply_page(&redirect);
                accepted.phase.store(ACCEPTED, Ordering::Release);
                // Only the first redirect counts; a second one (a reload) finds the channel
                // full or closed and is answered all the same.
                let _ = accepted.sender.try_send((accepted.id, redirect));
                page
            }
            Verdict::Ignore { reason, status } => {
                accepted.phase.store(REPLYING, Ordering::Release);
                tracing::debug!(reason, status, "ignored a request to the sign-in listener");
                ignored_page(status)
            }
        },
        Ok(Ok(Head::TooLarge)) => {
            accepted.phase.store(REPLYING, Ordering::Release);
            tracing::debug!("ignored a request to the sign-in listener: head too large");
            ignored_page(431)
        }
        // Closed, broken, or too slow: nothing to answer.
        Ok(Ok(Head::Closed) | Err(_)) | Err(_) => return,
    };
    drop(accepted);
    let write = async {
        stream.write_all(&page).await?;
        stream.shutdown().await
    };
    // The reply is a courtesy: the redirect counted already, even if the browser went away.
    if let Ok(Ok(())) = tokio::time::timeout(limits.write_timeout, write).await {
        // A lingering close: read what the client still sends (bounded in bytes and time), so
        // closing with unread data does not reset the connection and destroy the reply before
        // the client has read it.
        let linger = async {
            let mut sink = [0u8; 1024];
            let mut drained = 0;
            while drained < LINGER_BYTES {
                match stream.read(&mut sink).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => drained += read,
                }
            }
        };
        let _ = tokio::time::timeout(LINGER_TIME, linger).await;
    }
}

/// Decides what one request head (without its final blank line) is. Total for any input: never
/// panics, whatever the bytes.
pub(crate) fn parse_request(head: &[u8], state: &State, port: u16) -> Verdict {
    let mut lines = HeadLines { rest: head };
    let Some(request_line) = lines.next() else {
        return Verdict::ignore("empty request", 400);
    };
    let mut parts = request_line.split(|&byte| byte == b' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Verdict::ignore("malformed request line", 400);
    };
    if version != b"HTTP/1.1" && version != b"HTTP/1.0" {
        return Verdict::ignore("not HTTP/1.x", 400);
    }
    if method != b"GET" {
        return Verdict::ignore("not a GET", 405);
    }
    if !target.iter().all(|&byte| byte.is_ascii_graphic()) || target.contains(&b'#') {
        return Verdict::ignore("malformed target", 400);
    }
    let (path, query) = match target.iter().position(|&byte| byte == b'?') {
        Some(at) => (&target[..at], &target[at + 1..]),
        None => (target, &b""[..]),
    };
    if path != b"/" {
        return Verdict::ignore("wrong path", 404);
    }

    let mut host = None;
    for line in lines {
        if line
            .first()
            .is_some_and(|&byte| byte == b' ' || byte == b'\t')
        {
            return Verdict::ignore("folded header", 400);
        }
        let Some(colon) = line.iter().position(|&byte| byte == b':') else {
            return Verdict::ignore("malformed header", 400);
        };
        let name = &line[..colon];
        if name.is_empty() || !name.iter().all(|&byte| is_token_byte(byte)) {
            return Verdict::ignore("malformed header", 400);
        }
        if name.eq_ignore_ascii_case(b"host") {
            if host.is_some() {
                return Verdict::ignore("more than one Host", 400);
            }
            host = Some(line[colon + 1..].trim_ascii());
        }
    }
    let Some(host) = host else {
        return Verdict::ignore("no Host", 400);
    };
    if !host_is_this_listener(host, port) {
        return Verdict::ignore("Host is not this listener", 400);
    }

    let mut found = QueryFields::default();
    for (key, value) in form_urlencoded::parse(query) {
        let slot = match key.as_ref() {
            "state" => &mut found.state,
            "code" => &mut found.code,
            "error" => &mut found.error,
            "error_description" => &mut found.error_description,
            _ => continue,
        };
        if slot.is_some() {
            return Verdict::ignore("a parameter appears twice", 400);
        }
        *slot = Some(Zeroizing::new(value.into_owned()));
    }
    let Some(request_state) = found.state else {
        return Verdict::ignore("no state", 400);
    };
    if !state.matches(&request_state) {
        return Verdict::ignore("wrong state", 400);
    }
    match (found.code, found.error) {
        (Some(code), None) if !code.is_empty() => {
            Verdict::Accept(Redirect::Code(AuthorizationCode::new(code.to_string())))
        }
        (None, Some(error)) if !error.is_empty() => {
            let message = found
                .error_description
                .map(|text| text.to_string())
                .unwrap_or_default();
            Verdict::Accept(Redirect::Error(ProviderDetails {
                code: cap_text(error.to_string()),
                error_codes: leading_aadsts_code(&message).into_iter().collect(),
                message: cap_text(message),
                ..ProviderDetails::default()
            }))
        }
        _ => Verdict::ignore("neither a code nor an error", 400),
    }
}

#[derive(Default)]
struct QueryFields {
    state: Option<Zeroizing<String>>,
    code: Option<Zeroizing<String>>,
    error: Option<Zeroizing<String>>,
    error_description: Option<Zeroizing<String>>,
}

/// The CRLF-separated lines of a head.
struct HeadLines<'a> {
    rest: &'a [u8],
}

impl<'a> Iterator for HeadLines<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        if self.rest.is_empty() {
            return None;
        }
        if let Some(end) = find(self.rest, b"\r\n") {
            let line = &self.rest[..end];
            self.rest = &self.rest[end + 2..];
            Some(line)
        } else {
            let line = self.rest;
            self.rest = &[];
            Some(line)
        }
    }
}

/// `tchar` of RFC 9110 §5.6.2.
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

/// Whether `Host` names this listener: `localhost`, `127.0.0.1` or `[::1]` with its port.
fn host_is_this_listener(host: &[u8], port: u16) -> bool {
    let Some(colon) = host.iter().rposition(|&byte| byte == b':') else {
        return false;
    };
    let (name, port_text) = (&host[..colon], &host[colon + 1..]);
    let port_matches = !port_text.is_empty()
        && port_text.len() <= 5
        && port_text.iter().all(u8::is_ascii_digit)
        && std::str::from_utf8(port_text)
            .ok()
            .and_then(|text| text.parse::<u16>().ok())
            == Some(port);
    port_matches
        && (name.eq_ignore_ascii_case(b"localhost") || name == b"127.0.0.1" || name == b"[::1]")
}

/// The page's only style (DESIGN §7.3, "The browser's reply page"): the system's sans-serif
/// font, a centred column 480 px wide, the `text`, `muted` and `surface` colours of DESIGN §3.1 in
/// light and dark. Its hash is the only thing the page's CSP allows, which is stricter than
/// allowing every inline style and loads nothing either way.
const STYLE: &str = "body{font-family:sans-serif;max-width:480px;margin:4em auto;padding:0 1em;line-height:1.5;color:#1B1C1F;background:#FFFFFF}.muted{color:#5B606A}@media(prefers-color-scheme:dark){body{color:#ECEDEF;background:#202328}.muted{color:#A3A8B1}}";

static CONTENT_SECURITY_POLICY: LazyLock<String> = LazyLock::new(|| {
    let hash = STANDARD.encode(Sha256::digest(STYLE.as_bytes()));
    format!(
        "default-src 'none'; style-src 'sha256-{hash}'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )
});

/// The most characters of Microsoft's error shown on the reply page (DESIGN §7.3).
const PAGE_ERROR_CHARS: usize = 1000;

/// The page for this attempt's redirect (DESIGN §7.3). It says nothing about the account: the
/// window does, once the daemon has checked it.
fn reply_page(redirect: &Redirect) -> Vec<u8> {
    match redirect {
        Redirect::Code(_) => page(
            200,
            "You're signed in",
            "<p>You can close this tab and go back to my-drive.</p>",
        ),
        Redirect::Error(details) => {
            let said = if details.message.is_empty() {
                details.code.clone()
            } else {
                format!("{}: {}", details.code, details.message)
            };
            let said: String = said.chars().take(PAGE_ERROR_CHARS).collect();
            let mut body =
                String::from("<p>Go back to my-drive to see what happened and try again.</p>");
            let _ = write!(
                body,
                "<p class=\"muted\">Microsoft said: {}</p>",
                escape_html(&said)
            );
            page(200, "Sign-in didn't finish", &body)
        }
    }
}

/// The page for anything that is not this attempt's redirect.
fn ignored_page(status: u16) -> Vec<u8> {
    page(
        status,
        "Nothing to see here",
        "<p>This address only receives my-drive's sign-in.</p>",
    )
}

fn page(status: u16, heading: &str, body: &str) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        405 => "Method Not Allowed",
        431 => "Request Header Fields Too Large",
        _ => "Bad Request",
    };
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width\"><meta name=\"color-scheme\" content=\"light dark\"><meta name=\"referrer\" content=\"no-referrer\"><title>my-drive</title><style>{STYLE}</style></head><body><h1>{heading}</h1>{body}</body></html>\n"
    );
    let mut response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nContent-Security-Policy: {}\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nCache-Control: no-store\r\nConnection: close\r\n",
        html.len(),
        *CONTENT_SECURITY_POLICY
    );
    if status == 405 {
        response.push_str("Allow: GET\r\n");
    }
    response.push_str("\r\n");
    response.push_str(&html);
    response.into_bytes()
}

/// Escapes text for HTML element content and attribute values.
pub(crate) fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(c),
        }
    }
    escaped
}

#[cfg(test)]
mod tests;
