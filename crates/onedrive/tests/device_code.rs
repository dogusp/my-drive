//! The device code sign-in against the fake Microsoft server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a panic is how a test fails"
)]

mod common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{
    Account, DEVICE_CODE_PATH, FakeMicrosoft, TOKEN_PATH, fixture, form_fields, json, token_fixture,
};
use my_drive_onedrive::{BUILTIN_CLIENT_ID, Error, OAuthClient, SCOPES, TestEndpoints};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, Request, Respond, ResponseTemplate};

const DEVICE_GRANT: &str = "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code";

async fn device_code(fake: &FakeMicrosoft, answer: ResponseTemplate) {
    Mock::given(method("POST"))
        .and(path(DEVICE_CODE_PATH))
        .respond_with(answer)
        .expect(1)
        .mount(&fake.server)
        .await;
}

async fn poll_answers(fake: &FakeMicrosoft, answers: Vec<ResponseTemplate>) {
    // wiremock picks the first mock that still matches: each answers once, in order.
    for answer in answers {
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .and(body_string_contains(DEVICE_GRANT))
            .respond_with(answer)
            .up_to_n_times(1)
            .expect(1)
            .mount(&fake.server)
            .await;
    }
}

/// Answers polls in order and notes when each one arrived.
struct TimedAnswers {
    answers: Vec<ResponseTemplate>,
    arrived: Arc<Mutex<Vec<Instant>>>,
}

impl Respond for TimedAnswers {
    fn respond(&self, _request: &Request) -> ResponseTemplate {
        let mut arrived = self.arrived.lock().unwrap();
        arrived.push(Instant::now());
        let at = (arrived.len() - 1).min(self.answers.len() - 1);
        self.answers[at].clone()
    }
}

#[tokio::test]
async fn polling_waits_slows_down_and_gets_the_tokens() {
    let fake = FakeMicrosoft::start().await;
    device_code(&fake, json(200, &fixture("devicecode.json"))).await;
    let arrived = Arc::new(Mutex::new(Vec::new()));
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .and(body_string_contains(DEVICE_GRANT))
        .respond_with(TimedAnswers {
            answers: vec![
                json(400, &fixture("error-authorization-pending.json")),
                json(400, &fixture("error-slow-down.json")),
                json(400, &fixture("error-authorization-pending.json")),
                json(
                    200,
                    &token_fixture("token.json", &fake.client_id(), Account::Work),
                ),
            ],
            arrived: Arc::clone(&arrived),
        })
        .expect(4)
        .mount(&fake.server)
        .await;

    let attempt = fake.oauth.start_device_sign_in().await.unwrap();
    assert_eq!(attempt.user_code(), "FAKE1234");
    assert_eq!(
        attempt.verification_uri(),
        "https://microsoft.com/devicelogin"
    );
    assert!(attempt.expires_in() <= Duration::from_secs(900));
    assert!(attempt.expires_in() > Duration::from_secs(890));
    let shown = format!("{attempt:?}");
    assert!(!shown.contains("fake-device-code"), "{shown}");

    let tokens = attempt.finish().await.unwrap();
    assert_eq!(tokens.access_token().expose_secret(), "fake-access-token-1");
    assert!(!tokens.tenant_id().is_personal_accounts());

    // The fixture's `interval` is 5 seconds; a test second is 10 ms. The polls came 5 seconds
    // apart, then 10 after `slow_down`, and stayed at 10.
    let arrived = arrived.lock().unwrap().clone();
    assert_eq!(arrived.len(), 4);
    let gaps: Vec<Duration> = arrived.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(gaps[0] >= Duration::from_millis(50), "{gaps:?}");
    assert!(gaps[1] >= Duration::from_millis(100), "{gaps:?}");
    assert!(gaps[2] >= Duration::from_millis(100), "{gaps:?}");
    assert!(gaps[1] > gaps[0], "{gaps:?}");

    let received = fake.server.received_requests().await.unwrap();
    let start = form_fields(&received[0]);
    assert_eq!(start["scope"], SCOPES);
    assert_eq!(start["client_id"], fake.client_id().to_string());
    let poll = form_fields(&received[1]);
    assert!(poll["device_code"].starts_with("fake-device-code-"));
    assert!(!poll.contains_key("client_secret"));
}

#[tokio::test]
async fn a_verification_address_off_microsofts_hosts_is_refused() {
    let fake = FakeMicrosoft::start().await;
    device_code(&fake, json(200, &fixture("devicecode-phishing.json"))).await;
    let result = fake.oauth.start_device_sign_in().await;
    assert!(
        matches!(result, Err(Error::InvalidResponse { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn declining_is_cancelled_by_user() {
    let fake = FakeMicrosoft::start().await;
    device_code(&fake, json(200, &fixture("devicecode.json"))).await;
    poll_answers(
        &fake,
        vec![json(400, &fixture("error-authorization-declined.json"))],
    )
    .await;
    let result = fake
        .oauth
        .start_device_sign_in()
        .await
        .unwrap()
        .finish()
        .await;
    assert!(
        matches!(result, Err(Error::CancelledByUser { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn the_device_code_never_comes_back_in_an_error() {
    let fake = FakeMicrosoft::start().await;
    let start = fixture("devicecode.json");
    let parsed: serde_json::Value = serde_json::from_str(&start).unwrap();
    let secret = parsed["device_code"].as_str().unwrap();
    device_code(&fake, json(200, &start)).await;
    let answer = serde_json::json!({
        "error": "invalid_grant",
        "error_description": format!("AADSTS70000: '{secret}' is not valid."),
    });
    poll_answers(&fake, vec![json(400, &answer.to_string())]).await;
    let attempt = fake.oauth.start_device_sign_in().await.unwrap();
    let error = attempt.finish().await.unwrap_err();
    let shown = format!("{error:?} {}", error.details_text().unwrap());
    assert!(!shown.contains(secret), "{shown}");
    assert!(shown.contains("'[removed]' is not valid."), "{shown}");
}

#[tokio::test]
async fn an_expired_code_is_timed_out() {
    let fake = FakeMicrosoft::start().await;
    device_code(&fake, json(200, &fixture("devicecode.json"))).await;
    poll_answers(&fake, vec![json(400, &fixture("error-expired-token.json"))]).await;
    let result = fake
        .oauth
        .start_device_sign_in()
        .await
        .unwrap()
        .finish()
        .await;
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
}

#[tokio::test]
async fn the_codes_own_lifetime_ends_the_polling() {
    let fake = FakeMicrosoft::start().await;
    let short = fixture("devicecode.json").replace("\"expires_in\": 900", "\"expires_in\": 0");
    device_code(&fake, json(200, &short)).await;
    let result = fake
        .oauth
        .start_device_sign_in()
        .await
        .unwrap()
        .finish()
        .await;
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
}

#[tokio::test]
async fn public_client_flows_not_allowed_keeps_microsofts_details() {
    let fake = FakeMicrosoft::start().await;
    device_code(
        &fake,
        json(400, &fixture("error-public-client-not-allowed.json")),
    )
    .await;
    let result = fake.oauth.start_device_sign_in().await;
    let Err(Error::Provider { details }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(details.code, "invalid_client");
    assert_eq!(details.error_codes, vec![7_000_218]);
}

#[tokio::test]
async fn cancelling_stops_the_polling() {
    let fake = FakeMicrosoft::start().await;
    device_code(&fake, json(200, &fixture("devicecode.json"))).await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(json(400, &fixture("error-authorization-pending.json")))
        .mount(&fake.server)
        .await;
    let attempt = fake.oauth.start_device_sign_in().await.unwrap();
    let cancel = attempt.cancel_handle();
    let finish = tokio::spawn(attempt.finish());
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(5), finish)
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(result, Err(Error::Aborted)), "{result:?}");
}

#[tokio::test]
async fn a_device_code_refused_by_policy_is_blocked_by_policy() {
    let fake = FakeMicrosoft::start().await;
    device_code(&fake, json(400, &fixture("error-conditional-access.json"))).await;
    let result = fake.oauth.start_device_sign_in().await;
    assert!(
        matches!(result, Err(Error::BlockedByPolicy { .. })),
        "{result:?}"
    );
}

/// A token endpoint that comes and goes: a hand-written HTTP/1.1 server on a fixed port that
/// answers the device code request, then stops listening (connections are refused) and, when
/// `comes_back`, listens again and answers the poll with the tokens.
async fn vanishing_server(device_code: String, tokens: Option<String>) -> (u16, Arc<Mutex<u32>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let answered = Arc::new(Mutex::new(0));
    let counter = Arc::clone(&answered);
    tokio::spawn(async move {
        answer_one(&listener, &device_code).await;
        *counter.lock().unwrap() += 1;
        drop(listener);
        // Several polls (50 ms apart) find nothing listening.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let Some(tokens) = tokens else {
            return;
        };
        let listener = TcpListener::bind(("127.0.0.1", port)).await.unwrap();
        answer_one(&listener, &tokens).await;
        *counter.lock().unwrap() += 1;
    });
    (port, answered)
}

async fn answer_one(listener: &TcpListener, body: &str) {
    let (mut stream, _) = listener.accept().await.unwrap();
    read_request(&mut stream).await;
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(reply.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
}

/// Reads one request: the head, then `Content-Length` bytes of body.
async fn read_request(stream: &mut TcpStream) {
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = stream.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0, "the client closed before sending its request");
        request.extend_from_slice(&buffer[..read]);
        let text = String::from_utf8_lossy(&request);
        if let Some(end) = text.find("\r\n\r\n") {
            let length: usize = text[..end]
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("content-length")
                        .then(|| value.trim().parse().ok())?
                })
                .unwrap_or(0);
            if request.len() >= end + 4 + length {
                return;
            }
        }
    }
}

fn client_for(port: u16) -> OAuthClient {
    OAuthClient::for_tests(
        BUILTIN_CLIENT_ID,
        TestEndpoints {
            login: format!("http://127.0.0.1:{port}/"),
            graph: format!("http://127.0.0.1:{port}/"),
        },
    )
    .unwrap()
}

#[tokio::test]
async fn polls_that_cannot_connect_are_skipped() {
    let tokens = token_fixture("token.json", &BUILTIN_CLIENT_ID, Account::Personal);
    let (port, answered) = vanishing_server(fixture("devicecode.json"), Some(tokens)).await;
    let attempt = client_for(port).start_device_sign_in().await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(10), attempt.finish())
        .await
        .expect("the polling did not end");
    let tokens = result.unwrap();
    assert_eq!(tokens.access_token().expose_secret(), "fake-access-token-1");
    assert_eq!(*answered.lock().unwrap(), 2);
}

#[tokio::test]
async fn polls_that_never_connect_end_when_the_code_expires() {
    let short = fixture("devicecode.json").replace("\"expires_in\": 900", "\"expires_in\": 1");
    let (port, _) = vanishing_server(short, None).await;
    let attempt = client_for(port).start_device_sign_in().await.unwrap();
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(10), attempt.finish())
        .await
        .expect("the polling did not end");
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
    assert!(started.elapsed() >= Duration::from_millis(900));
}
