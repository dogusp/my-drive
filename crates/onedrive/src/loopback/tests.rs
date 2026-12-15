//! The loopback listener, attacked: its parser on its own, then the real sockets.

use super::*;
use crate::cancel::cancel_pair;
use proptest::prelude::*;
use std::net::IpAddr;

const STATE: &str = "s7aTe-value_0123456789abcdefghijklmnopqrstu";
const PORT: u16 = 41234;

fn state() -> State {
    State::new(STATE.to_owned())
}

fn request(target: &str, host: &str) -> Vec<u8> {
    format!("GET {target} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: test\r\nAccept: text/html")
        .into_bytes()
}

fn verdict(target: &str) -> Verdict {
    parse_request(&request(target, "localhost:41234"), &state(), PORT)
}

fn ignored(verdict: &Verdict) -> Option<&'static str> {
    match verdict {
        Verdict::Ignore { reason, .. } => Some(reason),
        Verdict::Accept(_) => None,
    }
}

#[test]
fn the_matching_redirect_gives_its_code() {
    let Verdict::Accept(Redirect::Code(code)) = verdict(&format!(
        "/?code=M.C5_abc%2Fdef&state={STATE}&session_state=x"
    )) else {
        panic!("not accepted");
    };
    assert_eq!(code.expose_secret(), "M.C5_abc/def");
}

#[test]
fn every_host_form_of_this_listener_is_accepted() {
    for host in [
        "localhost:41234",
        "LOCALHOST:41234",
        "127.0.0.1:41234",
        "[::1]:41234",
    ] {
        let head = request(&format!("/?code=c&state={STATE}"), host);
        assert!(
            ignored(&parse_request(&head, &state(), PORT)).is_none(),
            "{host}"
        );
    }
}

#[test]
fn an_error_with_the_right_state_ends_the_attempt_with_microsofts_details() {
    let Verdict::Accept(Redirect::Error(details)) = verdict(&format!(
        "/?error=access_denied&error_description=AADSTS65004%3A+User+declined+to+consent.&state={STATE}"
    )) else {
        panic!("not accepted");
    };
    assert_eq!(details.code, "access_denied");
    assert_eq!(details.message, "AADSTS65004: User declined to consent.");
    assert_eq!(details.error_codes, vec![65004]);
    assert_eq!(details.http_status, None);
}

/// Requests that differ from the matching one in their target or `Host`.
fn wrong_targets_and_hosts() -> Vec<(Vec<u8>, &'static str)> {
    vec![
        (request("/?code=c", "localhost:41234"), "no state"),
        (
            request("/?code=c&state=wrong", "localhost:41234"),
            "wrong state",
        ),
        (
            request(&format!("/?code=c&state={STATE}x"), "localhost:41234"),
            "longer state",
        ),
        (
            request("/?error=access_denied&state=wrong", "localhost:41234"),
            "error reply with a wrong state",
        ),
        (
            request("/?error=access_denied", "localhost:41234"),
            "error reply without state",
        ),
        (
            request(
                &format!("/callback?code=c&state={STATE}"),
                "localhost:41234",
            ),
            "wrong path",
        ),
        (
            request(&format!("//?code=c&state={STATE}"), "localhost:41234"),
            "double slash",
        ),
        (
            request(&format!("/favicon.ico?state={STATE}"), "localhost:41234"),
            "favicon",
        ),
        (
            request(
                &format!("http://localhost:41234/?code=c&state={STATE}"),
                "localhost:41234",
            ),
            "absolute form",
        ),
        (
            request(&format!("/?code=c&state={STATE}#frag"), "localhost:41234"),
            "fragment",
        ),
        (
            request(&format!("/?code=c&code=d&state={STATE}"), "localhost:41234"),
            "two codes",
        ),
        (
            request(
                &format!("/?code=c&state={STATE}&state={STATE}"),
                "localhost:41234",
            ),
            "two states",
        ),
        (
            request(
                &format!("/?code=c&error=x&state={STATE}"),
                "localhost:41234",
            ),
            "code and error",
        ),
        (
            request(&format!("/?code=&state={STATE}"), "localhost:41234"),
            "empty code",
        ),
        (
            request(&format!("/?state={STATE}"), "localhost:41234"),
            "neither",
        ),
        (
            request(&format!("/?code=c&state={STATE}"), "localhost:41235"),
            "other port",
        ),
        (
            request(&format!("/?code=c&state={STATE}"), "evil.example:41234"),
            "other host",
        ),
        (
            request(&format!("/?code=c&state={STATE}"), "localhost"),
            "no port",
        ),
        (
            request(&format!("/?code=c&state={STATE}"), "localhost:041234"),
            "padded port",
        ),
    ]
}

/// Requests that are not well-formed `GET`s, and things that are not HTTP at all.
fn malformed_requests() -> Vec<(Vec<u8>, &'static str)> {
    vec![
        (
            format!("POST /?code=c&state={STATE} HTTP/1.1\r\nHost: localhost:41234").into_bytes(),
            "POST",
        ),
        (
            format!("get /?code=c&state={STATE} HTTP/1.1\r\nHost: localhost:41234").into_bytes(),
            "lowercase method",
        ),
        (
            format!("GET /?code=c&state={STATE} HTTP/2\r\nHost: localhost:41234").into_bytes(),
            "HTTP/2",
        ),
        (
            format!("GET  /?code=c&state={STATE} HTTP/1.1\r\nHost: localhost:41234").into_bytes(),
            "double space",
        ),
        (
            format!("GET /?code=c&state={STATE} HTTP/1.1").into_bytes(),
            "no Host",
        ),
        (
            format!(
                "GET /?code=c&state={STATE} HTTP/1.1\r\nHost: localhost:41234\r\nHost: localhost:41234"
            )
            .into_bytes(),
            "two Hosts",
        ),
        (
            format!("GET /?code=c&state={STATE} HTTP/1.1\r\nHost: localhost:41234\r\n folded")
                .into_bytes(),
            "folded header",
        ),
        (
            format!("GET /?code=c&state={STATE} HTTP/1.1\r\nHost: localhost:41234\r\nno colon")
                .into_bytes(),
            "header without colon",
        ),
        (
            format!("GET /?code=c&state={STATE} HTTP/1.1\r\nHo st: x\r\nHost: localhost:41234")
                .into_bytes(),
            "bad header name",
        ),
        (b"".to_vec(), "empty"),
        (b"\x16\x03\x01\x02\x00\x01\x00\x01\xfc\x03\x03".to_vec(), "TLS hello"),
        (b"SSH-2.0-OpenSSH_9.9".to_vec(), "SSH"),
    ]
}

#[test]
fn everything_else_is_ignored() {
    for (head, what) in wrong_targets_and_hosts()
        .into_iter()
        .chain(malformed_requests())
    {
        assert!(
            ignored(&parse_request(&head, &state(), PORT)).is_some(),
            "accepted: {what}"
        );
    }
}

#[test]
fn reply_pages_are_static_and_escape_microsofts_text() {
    let page = String::from_utf8(reply_page(&Redirect::Error(ProviderDetails {
        code: "<b>x</b>".to_owned(),
        message: "<script>alert('1')</script> & \"quoted\" <img src=https://example.com/a>"
            .to_owned(),
        ..ProviderDetails::default()
    })))
    .unwrap();
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n"));
    let (headers, body) = page.split_once("\r\n\r\n").unwrap();
    assert!(headers.contains("Content-Security-Policy: default-src 'none'; style-src 'sha256-"));
    assert!(headers.contains("Cache-Control: no-store"));
    assert!(headers.contains("Referrer-Policy: no-referrer"));
    assert!(headers.contains("X-Content-Type-Options: nosniff"));
    assert!(headers.contains(&format!("Content-Length: {}", body.len())));
    assert!(!body.contains("<script") && !body.contains("<img") && !body.contains("<b>"));
    assert!(
        body.contains("&lt;script&gt;alert(&#39;1&#39;)&lt;/script&gt; &amp; &quot;quoted&quot;")
    );
    // Every tag is one of the page's own: Microsoft's text added none.
    let allowed = [
        "!DOCTYPE", "html", "head", "meta", "title", "/title", "style", "/style", "/head", "body",
        "h1", "/h1", "p", "/p", "/body", "/html",
    ];
    for tag in body.split('<').skip(1) {
        let name = tag.split([' ', '>']).next().unwrap();
        assert!(allowed.contains(&name), "unexpected tag {name:?}");
    }
    assert!(body.contains("<title>my-drive</title>"));
    assert!(body.contains("Sign-in didn't finish"));
    let signed_in = String::from_utf8(reply_page(&Redirect::Code(AuthorizationCode::new(
        "secret-code".to_owned(),
    ))))
    .unwrap();
    assert!(signed_in.contains("You're signed in"));
    assert!(!signed_in.contains("secret-code"));
}

#[test]
fn the_error_on_the_page_is_cut_to_1000_characters() {
    let page = String::from_utf8(reply_page(&Redirect::Error(ProviderDetails {
        code: "server_error".to_owned(),
        message: "é".repeat(1500),
        ..ProviderDetails::default()
    })))
    .unwrap();
    let shown = page.matches('é').count();
    assert_eq!(shown, 1000 - "server_error: ".len());
}

#[test]
fn the_csp_hash_is_the_styles() {
    let expected = STANDARD.encode(Sha256::digest(STYLE.as_bytes()));
    assert!(CONTENT_SECURITY_POLICY.contains(&format!("'sha256-{expected}'")));
}

proptest! {
    #[test]
    fn the_parser_never_panics(head in proptest::collection::vec(any::<u8>(), 0..1024)) {
        let _ = parse_request(&head, &state(), PORT);
    }

    #[test]
    fn the_parser_never_panics_on_near_requests(
        target in "[ -~]{0,200}",
        host in "[ -~]{0,40}",
    ) {
        let _ = parse_request(&request(&target, &host), &state(), PORT);
    }

    #[test]
    fn any_code_round_trips_and_only_the_exact_state_matches(
        code in "\\PC{1,200}",
        other_state in "[A-Za-z0-9_-]{0,60}",
    ) {
        let encoded: String = form_urlencoded::Serializer::new(String::new())
            .append_pair("code", &code)
            .append_pair("state", STATE)
            .finish();
        match verdict(&format!("/?{encoded}")) {
            Verdict::Accept(Redirect::Code(parsed)) => prop_assert_eq!(parsed.expose_secret(), code.as_str()),
            other => prop_assert!(false, "{:?}", other),
        }
        let wrong: String = form_urlencoded::Serializer::new(String::new())
            .append_pair("code", &code)
            .append_pair("state", &other_state)
            .finish();
        let accepted = ignored(&verdict(&format!("/?{wrong}"))).is_none();
        prop_assert_eq!(accepted, other_state == STATE);
    }

    #[test]
    fn escaped_text_has_no_markup(text in "\\PC{0,200}") {
        let escaped = escape_html(&text);
        prop_assert!(!escaped.contains(['<', '>', '"', '\'']));
        for (at, _) in escaped.match_indices('&') {
            let rest = &escaped[at..];
            prop_assert!(["&amp;", "&lt;", "&gt;", "&quot;", "&#39;"].iter().any(|e| rest.starts_with(e)));
        }
    }
}

// The real sockets.

const FAST: Limits = Limits {
    header_timeout: Duration::from_millis(300),
    write_timeout: Duration::from_secs(2),
    max_connections: 4,
};

struct Running {
    port: u16,
    has_ipv6: bool,
    cancel: crate::CancelHandle,
    result: tokio::task::JoinHandle<Result<Redirect, Error>>,
}

async fn start(limits: Limits, timeout: Duration) -> Running {
    let listener = LoopbackListener::bind().await.unwrap();
    let port = listener.port();
    let has_ipv6 = listener.has_ipv6();
    assert_eq!(listener.redirect_uri(), format!("http://localhost:{port}"));
    let (cancel, mut waiter) = cancel_pair();
    let result = tokio::spawn(async move {
        listener
            .wait(state(), limits, Instant::now() + timeout, &mut waiter)
            .await
    });
    Running {
        port,
        has_ipv6,
        cancel,
        result,
    }
}

async fn send(address: IpAddr, port: u16, raw: &[u8]) -> String {
    let mut stream = TcpStream::connect((address, port)).await.unwrap();
    // The listener may close before reading everything (a head too large): keep reading.
    let _ = stream.write_all(raw).await;
    let mut reply = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut reply)).await;
    String::from_utf8_lossy(&reply).into_owned()
}

fn get(target: &str, port: u16) -> Vec<u8> {
    format!("GET {target} HTTP/1.1\r\nHost: localhost:{port}\r\n\r\n").into_bytes()
}

fn local4() -> IpAddr {
    IpAddr::from(Ipv4Addr::LOCALHOST)
}

async fn finished(running: Running) -> Result<Redirect, Error> {
    tokio::time::timeout(Duration::from_secs(10), running.result)
        .await
        .expect("the listener did not finish")
        .unwrap()
}

async fn still_waiting(running: &Running) {
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!running.result.is_finished(), "the attempt ended early");
}

#[tokio::test]
async fn listens_on_loopback_only() {
    let listener = LoopbackListener::bind().await.unwrap();
    assert!(listener.v4.local_addr().unwrap().ip().is_loopback());
    if let Some(v6) = &listener.v6 {
        assert_eq!(
            v6.local_addr().unwrap().ip(),
            IpAddr::from(Ipv6Addr::LOCALHOST)
        );
        assert_eq!(v6.local_addr().unwrap().port(), listener.port());
    }
}

#[tokio::test]
async fn wrong_requests_are_answered_and_ignored_until_the_right_one() {
    let running = start(FAST, Duration::from_secs(30)).await;
    let port = running.port;

    let reply = send(local4(), port, &get("/?code=c&state=wrong", port)).await;
    assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");
    let reply = send(
        local4(),
        port,
        &get(&format!("/other?code=c&state={STATE}"), port),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 404"), "{reply}");
    let reply = send(
        local4(),
        port,
        format!("POST /?code=c&state={STATE} HTTP/1.1\r\nHost: localhost:{port}\r\nContent-Length: 0\r\n\r\n").as_bytes(),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 405"), "{reply}");
    let reply = send(
        local4(),
        port,
        &get("/?error=access_denied&state=wrong", port),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");
    let reply = send(local4(), port, b"\x00\xff garbage \r\n\r\n").await;
    assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");
    // Closing without sending anything (a browser's speculative connection).
    drop(TcpStream::connect((local4(), port)).await.unwrap());
    still_waiting(&running).await;

    let reply = send(
        local4(),
        port,
        &get(&format!("/?code=the-code&state={STATE}"), port),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(reply.contains("You're signed in"));
    let Ok(Redirect::Code(code)) = finished(running).await else {
        panic!("no code");
    };
    assert_eq!(code.expose_secret(), "the-code");
    // The sockets are closed once the redirect arrived.
    assert!(TcpStream::connect((local4(), port)).await.is_err());
}

#[tokio::test]
async fn an_error_reply_with_the_right_state_ends_the_attempt() {
    let running = start(FAST, Duration::from_secs(30)).await;
    let port = running.port;
    let reply = send(
        local4(),
        port,
        &get(
            &format!("/?error=access_denied&error_description=%3Cb%3Eno%3C%2Fb%3E&state={STATE}"),
            port,
        ),
    )
    .await;
    assert!(
        reply.contains("Microsoft said: access_denied: &lt;b&gt;no&lt;/b&gt;"),
        "{reply}"
    );
    let Ok(Redirect::Error(details)) = finished(running).await else {
        panic!("no error");
    };
    assert_eq!(details.code, "access_denied");
}

#[tokio::test]
async fn ipv6_loopback_reaches_the_same_attempt() {
    let running = start(FAST, Duration::from_secs(30)).await;
    if !running.has_ipv6 {
        // A machine without IPv6: the listener rightly used 127.0.0.1 alone.
        running.cancel.cancel();
        return;
    }
    let port = running.port;
    let raw = format!("GET /?code=v6&state={STATE} HTTP/1.1\r\nHost: [::1]:{port}\r\n\r\n");
    let reply = send(IpAddr::from(Ipv6Addr::LOCALHOST), port, raw.as_bytes()).await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(matches!(finished(running).await, Ok(Redirect::Code(_))));
}

#[tokio::test]
async fn a_head_too_large_is_refused() {
    let running = start(FAST, Duration::from_secs(30)).await;
    let port = running.port;
    let mut raw = format!("GET /?state={STATE}&code=").into_bytes();
    raw.extend(std::iter::repeat_n(b'a', MAX_HEAD + 10));
    let reply = send(local4(), port, &raw).await;
    assert!(reply.starts_with("HTTP/1.1 431"), "{reply}");
    still_waiting(&running).await;
    running.cancel.cancel();
    assert!(matches!(finished(running).await, Err(Error::Aborted)));
}

#[tokio::test]
async fn slow_clients_are_dropped_and_do_not_block_the_redirect() {
    let running = start(FAST, Duration::from_secs(30)).await;
    let port = running.port;
    // A client that sends half a request and stops.
    let mut slow = TcpStream::connect((local4(), port)).await.unwrap();
    slow.write_all(b"GET /?state=").await.unwrap();
    // A client that trickles one byte at a time, slower than the header timeout allows.
    let trickle = tokio::spawn(async move {
        let mut stream = TcpStream::connect((local4(), port)).await.unwrap();
        for byte in b"GET / HTTP/1.1\r\n" {
            if stream.write_all(&[*byte]).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    // The slow client is closed after the header timeout without an answer.
    let mut reply = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(5), slow.read_to_end(&mut reply)).await;
    assert!(matches!(read, Ok(Ok(0))), "{read:?}");
    let reply = send(
        local4(),
        port,
        &get(&format!("/?code=c&state={STATE}"), port),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(matches!(finished(running).await, Ok(Redirect::Code(_))));
    trickle.abort();
}

#[tokio::test]
async fn many_idle_connections_cannot_lock_the_browser_out() {
    let running = start(
        Limits {
            header_timeout: Duration::from_secs(60),
            ..FAST
        },
        Duration::from_secs(30),
    )
    .await;
    let port = running.port;
    let mut idle = Vec::new();
    for _ in 0..100 {
        idle.push(TcpStream::connect((local4(), port)).await.unwrap());
    }
    let reply = send(
        local4(),
        port,
        &get(&format!("/?code=c&state={STATE}"), port),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(matches!(finished(running).await, Ok(Redirect::Code(_))));
    drop(idle);
}

/// Regression test of the security review's proof (`review_poc_accepted_redirect_lost_to_eviction`):
/// the connection that brought the redirect used to be the oldest one, so a flood of new
/// connections closed it before its reply was written and the redirect was lost.
#[tokio::test]
async fn an_accepted_redirect_survives_a_flood_of_connections() {
    let running = start(FAST, Duration::from_secs(3)).await;
    let port = running.port;
    // The browser sends the right redirect and does not read its reply yet.
    let mut browser = TcpStream::connect((local4(), port)).await.unwrap();
    browser
        .write_all(&get(&format!("/?code=c&state={STATE}"), port))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Another local program opens as many connections as are served at a time, and more.
    // Once the redirect counted the listener is closed, so later ones are refused.
    let mut flood = Vec::new();
    for _ in 0..FAST.max_connections * 3 {
        if let Ok(stream) = TcpStream::connect((local4(), port)).await {
            flood.push(stream);
        }
    }
    assert!(matches!(finished(running).await, Ok(Redirect::Code(_))));
    // The browser still gets its page, after the wait ended.
    let mut reply = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), browser.read_to_end(&mut reply))
        .await
        .unwrap()
        .unwrap();
    let reply = String::from_utf8_lossy(&reply);
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(reply.contains("You're signed in"));
    // Every other connection was closed when the wait ended.
    for mut stream in flood {
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_secs(5), stream.read(&mut byte))
            .await
            .unwrap();
        assert!(matches!(read, Ok(0) | Err(_)), "{read:?}");
    }
}

#[tokio::test]
async fn eviction_takes_readers_first_and_never_the_redirect() {
    let mut connections = Connections::default();
    let mut phases = Vec::new();
    for phase in [ACCEPTED, REPLYING, READING, REPLYING, READING] {
        let id = connections.next_id();
        let phase = Arc::new(AtomicU8::new(phase));
        let task = tokio::spawn(std::future::pending::<()>());
        connections.push(id, task.abort_handle(), Arc::clone(&phase));
        phases.push((id, task));
    }
    let open = |connections: &Connections| -> Vec<u64> {
        connections.open.iter().map(|(id, _, _)| *id).collect()
    };
    connections.make_room(5);
    assert_eq!(open(&connections), vec![1, 2, 4, 5]);
    connections.make_room(4);
    assert_eq!(open(&connections), vec![1, 2, 4]);
    connections.make_room(3);
    assert_eq!(open(&connections), vec![1, 4]);
    connections.make_room(2);
    assert_eq!(open(&connections), vec![1]);
    // The connection that brought the redirect is never closed to make room.
    connections.make_room(1);
    assert_eq!(open(&connections), vec![1]);
    connections.release(1);
    assert!(connections.open.is_empty());
    for (_, task) in phases {
        task.abort();
    }
}

#[tokio::test]
async fn the_redirect_counts_before_its_reply_is_written() {
    // The write timeout is long and the browser never reads: the wait still ends at once.
    let running = start(
        Limits {
            write_timeout: Duration::from_secs(60),
            ..FAST
        },
        Duration::from_secs(30),
    )
    .await;
    let port = running.port;
    let mut browser = TcpStream::connect((local4(), port)).await.unwrap();
    browser
        .write_all(&get(&format!("/?code=c&state={STATE}"), port))
        .await
        .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(2), running.result)
        .await
        .expect("the redirect waited for its reply")
        .unwrap();
    assert!(matches!(result, Ok(Redirect::Code(_))));
}

#[tokio::test]
async fn ignored_requests_cannot_crowd_out_the_redirect() {
    // Connections that sent a wrong request and never read their reply stay in the replying
    // phase for the whole write timeout; the browser still gets through.
    let running = start(
        Limits {
            write_timeout: Duration::from_secs(60),
            ..FAST
        },
        Duration::from_secs(30),
    )
    .await;
    let port = running.port;
    let mut wrong = Vec::new();
    for _ in 0..FAST.max_connections * 2 {
        let mut stream = TcpStream::connect((local4(), port)).await.unwrap();
        stream.write_all(&get("/elsewhere", port)).await.unwrap();
        wrong.push(stream);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let reply = send(
        local4(),
        port,
        &get(&format!("/?code=c&state={STATE}"), port),
    )
    .await;
    assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert!(matches!(finished(running).await, Ok(Redirect::Code(_))));
    drop(wrong);
}

#[tokio::test]
async fn the_wait_times_out() {
    let running = start(FAST, Duration::from_millis(200)).await;
    assert!(matches!(finished(running).await, Err(Error::TimedOut)));
}

#[tokio::test]
async fn cancelling_closes_the_listener() {
    let running = start(FAST, Duration::from_secs(30)).await;
    let port = running.port;
    running.cancel.cancel();
    assert!(matches!(finished(running).await, Err(Error::Aborted)));
    assert!(TcpStream::connect((local4(), port)).await.is_err());
}

#[test]
fn the_production_limits_follow_the_design() {
    assert_eq!(SIGN_IN_TIMEOUT, Duration::from_secs(600));
    assert_eq!(Limits::DEFAULT.header_timeout, Duration::from_secs(10));
    assert_eq!(Limits::DEFAULT.max_connections, 32);
}
