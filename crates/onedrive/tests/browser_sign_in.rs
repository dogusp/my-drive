//! The browser sign-in end to end against the fake Microsoft server: the sign-in address, the
//! redirect, the code exchange with PKCE, and every way it can fail.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a panic is how a test fails"
)]

mod common;

use std::time::Duration;

use common::{
    Account, AuthorizeRequest, FakeMicrosoft, PkceMatches, TOKEN_PATH, fixture, form_fields, json,
    token_fixture,
};
use my_drive_onedrive::{
    BrowserSignInOptions, ClientId, Error, OAuthClient, SCOPES, TestEndpoints,
};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, Request, Respond, ResponseTemplate};

const OWN_CLIENT_ID: &str = "1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f";

#[tokio::test]
async fn the_sign_in_address_carries_pkce_and_a_fresh_state() {
    let fake = FakeMicrosoft::start().await;
    let first = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let second = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let a = AuthorizeRequest::from(&first);
    let b = AuthorizeRequest::from(&second);

    assert!(first.sign_in_url().as_str().starts_with(&format!(
        "{}/common/oauth2/v2.0/authorize?",
        fake.server.uri()
    )));
    assert_eq!(
        a.params["client_id"],
        "ad35f57e-d23f-4a68-a1fb-42d6b1c559c8"
    );
    assert_eq!(a.params["response_type"], "code");
    assert_eq!(a.params["response_mode"], "query");
    assert_eq!(a.params["scope"], SCOPES);
    assert_eq!(
        a.params["scope"],
        "openid profile offline_access User.Read Files.ReadWrite.All"
    );
    assert_eq!(a.params["code_challenge_method"], "S256");
    assert_eq!(a.params["code_challenge"].len(), 43);
    assert_eq!(a.params["prompt"], "select_account");
    assert!(!a.params.contains_key("client_secret"));
    assert_eq!(
        a.params["redirect_uri"],
        format!("http://localhost:{}", a.port)
    );
    assert_eq!(first.redirect_uri(), a.params["redirect_uri"]);
    assert_ne!(a.state(), b.state());
    assert_ne!(a.params["code_challenge"], b.params["code_challenge"]);
    assert_ne!(a.port, b.port);
    // Debug output leaves out the query (state and challenge).
    let shown = format!("{first:?}");
    assert!(!shown.contains(a.state()), "{shown}");
}

#[tokio::test]
async fn a_login_hint_replaces_the_account_picker_and_bad_hints_are_dropped() {
    let fake = FakeMicrosoft::start().await;
    let hinted = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions {
            login_hint: Some("user@contoso.example".to_owned()),
        })
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&hinted);
    assert_eq!(request.params["login_hint"], "user@contoso.example");
    assert!(!request.params.contains_key("prompt"));

    let bad = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions {
            login_hint: Some("user@contoso.example\r\nX-Evil: 1".to_owned()),
        })
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&bad);
    assert!(!request.params.contains_key("login_hint"));
    assert_eq!(request.params["prompt"], "select_account");
}

#[tokio::test]
async fn the_code_is_exchanged_with_the_matching_verifier() {
    for account in [Account::Personal, Account::Work] {
        let fake = FakeMicrosoft::start().await;
        let attempt = fake
            .oauth
            .start_browser_sign_in(&BrowserSignInOptions::default())
            .await
            .unwrap();
        let request = AuthorizeRequest::from(&attempt);
        let redirect_uri = request.params["redirect_uri"].clone();
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .and(PkceMatches {
                challenge: request.params["code_challenge"].clone(),
            })
            .respond_with(json(
                200,
                &token_fixture("token.json", &fake.client_id(), account),
            ))
            .expect(1)
            .mount(&fake.server)
            .await;

        let finish = tokio::spawn(attempt.finish());
        let reply = request.redirect_with_code("fake-code-123").await;
        assert!(reply.contains("You're signed in"), "{reply}");
        let tokens = finish.await.unwrap().unwrap();
        assert_eq!(tokens.access_token().expose_secret(), "fake-access-token-1");
        assert_eq!(
            tokens.refresh_token().expose_secret(),
            "fake-refresh-token-1"
        );
        assert_eq!(
            tokens.tenant_id().is_personal_accounts(),
            account == Account::Personal
        );

        let received = fake.server.received_requests().await.unwrap();
        let fields = form_fields(&received[0]);
        assert_eq!(fields["grant_type"], "authorization_code");
        assert_eq!(fields["code"], "fake-code-123");
        assert_eq!(fields["redirect_uri"], redirect_uri);
        assert_eq!(fields["client_id"], fake.client_id().to_string());
        assert_eq!(fields["scope"], SCOPES);
        assert!(!fields.contains_key("client_secret"));
        assert_eq!(
            received[0].headers["content-type"],
            "application/x-www-form-urlencoded"
        );
        // Nothing secret shows in the tokens' Debug output.
        let shown = format!("{tokens:?}");
        assert!(!shown.contains("fake-access") && !shown.contains("fake-refresh"));
    }
}

#[tokio::test]
async fn a_users_own_client_id_goes_through_the_same_code() {
    let own = ClientId::parse(OWN_CLIENT_ID).unwrap();
    let fake = FakeMicrosoft::start_with(own).await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    assert_eq!(request.params["client_id"], OWN_CLIENT_ID);
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .and(body_string_contains(format!("client_id={OWN_CLIENT_ID}")))
        .respond_with(json(
            200,
            &token_fixture("token.json", &own, Account::Personal),
        ))
        .expect(1)
        .mount(&fake.server)
        .await;
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("c").await;
    assert!(finish.await.unwrap().is_ok());
}

#[tokio::test]
async fn an_id_token_for_another_app_is_refused() {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    let other_app = ClientId::parse(OWN_CLIENT_ID).unwrap();
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(json(
            200,
            &token_fixture("token.json", &other_app, Account::Work),
        ))
        .mount(&fake.server)
        .await;
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("c").await;
    assert!(matches!(
        finish.await.unwrap(),
        Err(Error::InvalidResponse { .. })
    ));
}

#[tokio::test]
async fn a_sign_in_without_the_files_permission_is_refused() {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(json(
            200,
            &token_fixture(
                "token-missing-files-scope.json",
                &fake.client_id(),
                Account::Work,
            ),
        ))
        .mount(&fake.server)
        .await;
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("c").await;
    match finish.await.unwrap() {
        Err(Error::PermissionsNotGranted { missing }) => {
            assert_eq!(missing, vec!["Files.ReadWrite.All"]);
        }
        other => panic!("{other:?}"),
    }
}

/// The browser comes back with Microsoft's error; returns what `finish` gave.
async fn browser_error(error: &str, description: &str) -> (Result<(), Error>, String) {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    let finish = tokio::spawn(attempt.finish());
    let page = request.redirect_with_error(error, description).await;
    let result = finish.await.unwrap().map(|_| ());
    // No token request is made after an error.
    assert!(fake.server.received_requests().await.unwrap().is_empty());
    (result, page)
}

#[tokio::test]
async fn cancelling_on_microsofts_page_is_cancelled_by_user() {
    let (result, page) = browser_error(
        "access_denied",
        "AADSTS65004: User declined to consent to access the app.",
    )
    .await;
    let Err(Error::CancelledByUser {
        details: Some(details),
    }) = result
    else {
        panic!("{result:?}");
    };
    assert_eq!(details.error_codes, vec![65004]);
    assert!(page.contains("Sign-in didn't finish"));
    assert!(page.contains("Microsoft said: access_denied: AADSTS65004"));
}

#[tokio::test]
async fn an_organisation_that_must_approve_is_admin_consent_required() {
    let (result, _) = browser_error(
        "access_denied",
        "AADSTS90094: The grant requires admin permission.",
    )
    .await;
    let Err(Error::AdminConsentRequired {
        tenant_id,
        organisation,
        details,
    }) = result
    else {
        panic!("{result:?}");
    };
    // The redirect has no structured tenant or organisation: neither is guessed from the text.
    assert_eq!(tenant_id, None);
    assert_eq!(organisation, None);
    assert_eq!(details.error_codes, vec![90094]);
}

#[tokio::test]
async fn conditional_access_is_blocked_by_policy() {
    let (result, page) = browser_error(
        "access_denied",
        "AADSTS53003: Access has been blocked by Conditional Access policies. <script>x</script>",
    )
    .await;
    assert!(
        matches!(result, Err(Error::BlockedByPolicy { .. })),
        "{result:?}"
    );
    assert!(page.contains("&lt;script&gt;x&lt;/script&gt;"));
    assert!(!page.contains("<script>"));
}

#[tokio::test]
async fn any_other_browser_error_keeps_microsofts_code_and_message() {
    let (result, _) = browser_error(
        "invalid_request",
        "AADSTS50011: The redirect URI specified in the request does not match.",
    )
    .await;
    let Err(Error::Provider { details }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(details.code, "invalid_request");
    assert_eq!(details.error_codes, vec![50011]);
    assert!(details.message.contains("redirect URI"));
    assert!(details.to_text().contains("AADSTS50011"));
}

/// The token endpoint quotes every field it was sent in its error.
struct Quoting;

impl Respond for Quoting {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let fields = form_fields(request);
        let quoted: Vec<&str> = fields.values().map(String::as_str).collect();
        json(
            400,
            &serde_json::json!({
                "error": "invalid_grant",
                "error_description": format!("AADSTS70000: Not valid: {}", quoted.join(" ")),
                "trace_id": quoted.join(" "),
            })
            .to_string(),
        )
    }
}

#[tokio::test]
async fn the_code_and_the_verifier_never_come_back_in_an_error() {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(Quoting)
        .expect(1)
        .mount(&fake.server)
        .await;
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("fake/code+123").await;
    let error = finish.await.unwrap().unwrap_err();

    let received = fake.server.received_requests().await.unwrap();
    let sent = form_fields(&received[0]);
    let shown = format!("{error:?} {error} {}", error.details_text().unwrap());
    for secret in ["code", "code_verifier"] {
        assert!(!shown.contains(&sent[secret]), "{secret}: {shown}");
    }
    // The rest of Microsoft's words stay.
    assert!(shown.contains("AADSTS70000: Not valid: "), "{shown}");
    assert!(shown.contains(&sent["client_id"]), "{shown}");
}

/// A redirect with a code, then the token endpoint answers `answer`.
async fn exchange_answer(answer: ResponseTemplate) -> Result<(), Error> {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(answer)
        .mount(&fake.server)
        .await;
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("c").await;
    finish.await.unwrap().map(|_| ())
}

#[tokio::test]
async fn token_endpoint_errors_are_typed() {
    // 65001 alone does not mean an administrator must act (the user may consent).
    let consent = exchange_answer(json(400, &fixture("error-consent-required.json"))).await;
    assert!(
        matches!(&consent, Err(Error::Provider { details }) if details.error_codes == vec![65001]),
        "{consent:?}"
    );
    let admin = exchange_answer(json(400, &fixture("error-admin-consent-required.json"))).await;
    assert!(
        matches!(
            admin,
            Err(Error::AdminConsentRequired {
                tenant_id: None,
                organisation: None,
                ..
            })
        ),
        "{admin:?}"
    );
    let policy = exchange_answer(json(400, &fixture("error-conditional-access.json"))).await;
    assert!(
        matches!(policy, Err(Error::BlockedByPolicy { .. })),
        "{policy:?}"
    );
    let redeemed = exchange_answer(json(400, &fixture("error-code-redeemed.json"))).await;
    let Err(Error::Provider { details }) = redeemed else {
        panic!("{redeemed:?}");
    };
    assert_eq!(details.code, "invalid_grant");
    assert_eq!(details.error_codes, vec![54005]);
    assert_eq!(details.http_status, Some(400));
    assert_eq!(
        details.trace_id.as_deref(),
        Some("00000000-0000-0000-0000-00000000aaaa")
    );
    let html = exchange_answer(
        ResponseTemplate::new(502).set_body_raw("<html>Bad gateway</html>", "text/html"),
    )
    .await;
    let Err(Error::Provider { details }) = html else {
        panic!("{html:?}");
    };
    assert_eq!(details.code, "http_502");
    let garbage = exchange_answer(json(200, "{\"not\":\"tokens\"}")).await;
    assert!(matches!(garbage, Err(Error::InvalidResponse { .. })));
}

#[tokio::test]
async fn throttling_on_the_token_endpoint_waits_retry_after_then_succeeds() {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&fake.server)
        .await;
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(json(
            200,
            &token_fixture("token.json", &fake.client_id(), Account::Personal),
        ))
        .expect(1)
        .mount(&fake.server)
        .await;
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("c").await;
    let started = std::time::Instant::now();
    assert!(finish.await.unwrap().is_ok());
    assert!(started.elapsed() >= Duration::from_millis(900));
}

#[tokio::test]
async fn a_long_retry_after_is_throttled_for_the_caller() {
    let result =
        exchange_answer(ResponseTemplate::new(503).insert_header("Retry-After", "3600")).await;
    let Err(Error::Throttled { retry_after }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(retry_after, Some(Duration::from_secs(3600)));
}

#[tokio::test]
async fn an_unreachable_token_endpoint_is_offline() {
    // A port nothing listens on (wiremock keeps its servers in a pool, so a dropped one still
    // answers).
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://127.0.0.1:{}/", closed.local_addr().unwrap().port());
    drop(closed);
    let oauth = OAuthClient::for_tests(
        my_drive_onedrive::BUILTIN_CLIENT_ID,
        TestEndpoints {
            login: base.clone(),
            graph: base,
        },
    )
    .unwrap();
    let attempt = oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("c").await;
    let result = finish.await.unwrap();
    assert!(matches!(result, Err(Error::Offline { .. })), "{result:?}");
}

#[tokio::test]
async fn cancelling_stops_the_attempt_and_closes_the_listener() {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    let cancel = attempt.cancel_handle();
    let finish = tokio::spawn(attempt.finish());
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancel.cancel();
    assert!(matches!(finish.await.unwrap(), Err(Error::Aborted)));
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", request.port))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn cancelling_during_the_exchange_drops_the_tokens() {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    Mock::given(method("POST"))
        .and(path(TOKEN_PATH))
        .respond_with(
            json(
                200,
                &token_fixture("token.json", &fake.client_id(), Account::Personal),
            )
            .set_delay(Duration::from_secs(5)),
        )
        .mount(&fake.server)
        .await;
    let cancel = attempt.cancel_handle();
    let finish = tokio::spawn(attempt.finish());
    request.redirect_with_code("c").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    cancel.cancel();
    let result = tokio::time::timeout(Duration::from_secs(2), finish)
        .await
        .expect("cancelling did not stop the exchange")
        .unwrap();
    assert!(matches!(result, Err(Error::Aborted)));
}

#[tokio::test]
async fn a_dropped_attempt_closes_the_listener() {
    let fake = FakeMicrosoft::start().await;
    let attempt = fake
        .oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    let request = AuthorizeRequest::from(&attempt);
    drop(attempt);
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", request.port))
            .await
            .is_err()
    );
}
