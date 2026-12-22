//! Sessions (refresh, rotation, `401`) and Graph (identity, quota, throttling) against the fake
//! Microsoft server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a panic is how a test fails"
)]

mod common;

use std::time::Duration;

use common::{Account, FakeMicrosoft, WORK_TENANT, fixture, json, tenant, token_fixture};
use my_drive_onedrive::{
    AccountKind, BUILTIN_CLIENT_ID, ClientId, DriveType, Error, Graph, OAuthClient, QuotaState,
    RefreshToken, Session, TestEndpoints,
};
use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, ResponseTemplate};

#[tokio::test]
async fn a_personal_identity_is_canonical() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    fake.on_identity(Account::Personal, "fake-access-token-1")
        .await;
    let identity = Graph::new(session).account_identity().await.unwrap();
    assert_eq!(identity.kind(), AccountKind::Personal);
    assert_eq!(identity.user_id(), "0a1b2c3d4e5f6a7b");
    assert_eq!(identity.tenant_id(), None);
    // `A1B2C3D4E5F6A7B` as Graph sent it: lowercase, padded to 16.
    assert_eq!(identity.drive_id(), "0a1b2c3d4e5f6a7b");
    assert_eq!(identity.drive_type(), DriveType::Personal);
    assert_eq!(identity.email(), "person@example.com");
    assert_eq!(identity.display_name(), Some("Test Person"));
    assert_eq!(identity.organisation(), None);
}

#[tokio::test]
async fn a_work_identity_has_its_tenant_and_organisation() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    fake.on_identity(Account::Work, "fake-access-token-1").await;
    let identity = Graph::new(session).account_identity().await.unwrap();
    assert_eq!(identity.kind(), AccountKind::WorkOrSchool);
    assert_eq!(identity.tenant_id(), Some(&tenant(WORK_TENANT)));
    assert_eq!(identity.user_id(), "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee");
    assert_eq!(
        identity.drive_id(),
        "b!AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdEfGhIjKlMnOpQrStUvWx"
    );
    assert_eq!(identity.organisation(), Some("Contoso Test"));
    assert_eq!(
        tenant(WORK_TENANT)
            .admin_consent_address(&fake.client_id())
            .unwrap(),
        format!(
            "https://login.microsoftonline.com/{WORK_TENANT}/adminconsent?client_id={}",
            fake.client_id()
        )
    );
}

#[tokio::test]
async fn signing_in_again_as_another_account_is_refused() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    fake.on_identity(Account::Work, "fake-access-token-1").await;
    let stored = Graph::new(session).account_identity().await.unwrap();

    let other = FakeMicrosoft::start().await;
    let (session, _) = other.signed_in_session(Account::Personal).await;
    other
        .on_identity(Account::Personal, "fake-access-token-1")
        .await;
    let signed_in = Graph::new(session).account_identity().await.unwrap();

    match stored.ensure_same_account(&signed_in) {
        Err(Error::DifferentAccount { signed_in_as }) => {
            assert_eq!(signed_in_as, "person@example.com");
        }
        other => panic!("{other:?}"),
    }
    assert!(stored.ensure_same_account(&stored.clone()).is_ok());
}

#[tokio::test]
async fn an_account_without_onedrive_is_no_drive() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    fake.on_graph(
        "me",
        "fake-access-token-1",
        json(200, &fixture("me-work.json")),
    )
    .await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(404, &fixture("graph-error-404-no-drive.json")),
    )
    .await;
    let graph = Graph::new(session);
    let result = graph.account_identity().await;
    let Err(Error::NoDrive { email, details }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(email.as_deref(), Some("user@contoso.example"));
    assert_eq!(details.code, "ResourceNotFound");
    assert!(matches!(
        graph.quota().await,
        Err(Error::NoDrive { email: None, .. })
    ));
}

#[tokio::test]
async fn the_organisation_name_is_optional() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    fake.on_graph(
        "me",
        "fake-access-token-1",
        json(200, &fixture("me-work.json")),
    )
    .await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(200, &fixture("drive-work.json")),
    )
    .await;
    fake.on_graph(
        "organization",
        "fake-access-token-1",
        json(403, &fixture("graph-error-403.json")),
    )
    .await;
    let identity = Graph::new(session).account_identity().await.unwrap();
    assert_eq!(identity.organisation(), None);
}

#[tokio::test]
async fn a_graph_user_other_than_the_id_tokens_is_refused() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    let other_user = fixture("me-work.json").replace(
        "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        "ffffffff-bbbb-cccc-dddd-eeeeeeeeeeee",
    );
    fake.on_graph("me", "fake-access-token-1", json(200, &other_user))
        .await;
    let result = Graph::new(session).account_identity().await;
    assert!(
        matches!(result, Err(Error::InvalidResponse { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_drive_type_that_does_not_match_the_account_is_refused() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    fake.on_graph(
        "me",
        "fake-access-token-1",
        json(200, &fixture("me-personal.json")),
    )
    .await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(200, &fixture("drive-work.json")),
    )
    .await;
    let result = Graph::new(session).account_identity().await;
    assert!(
        matches!(result, Err(Error::InvalidResponse { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn quota_is_raw() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(200, &fixture("drive-quota.json")),
    )
    .await;
    let quota = Graph::new(session).quota().await.unwrap();
    assert_eq!(quota.total, Some(5_368_709_120));
    assert_eq!(quota.used, Some(110_514_176));
    assert_eq!(quota.remaining, Some(5_258_194_944));
    assert_eq!(quota.deleted, Some(1_048_576));
    assert_eq!(quota.state.as_deref(), Some("normal"));
    assert_eq!(quota.state_kind(), Some(QuotaState::Normal));

    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(200, &fixture("drive-quota-no-total.json")),
    )
    .await;
    let quota = Graph::new(session).quota().await.unwrap();
    assert_eq!(quota.total, None);
    assert_eq!(quota.used, Some(2048));
    assert_eq!(quota.state, None);
}

#[tokio::test]
async fn a_401_refreshes_once_and_rotates_the_refresh_token() {
    let fake = FakeMicrosoft::start().await;
    let (session, rotations) = fake.signed_in_session(Account::Personal).await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(401, &fixture("graph-error-401.json")),
    )
    .await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-2",
        json(200, &fixture("drive-quota.json")),
    )
    .await;
    fake.on_refresh(
        json(
            200,
            &token_fixture("token-refreshed.json", &fake.client_id(), Account::Personal),
        ),
        1,
    )
    .await;
    let graph = Graph::new(session.clone());
    assert!(graph.quota().await.is_ok());
    assert_eq!(rotations.seen(), vec!["fake-refresh-token-2".to_owned()]);
    assert_eq!(
        session.access_token().await.unwrap().expose_secret(),
        "fake-access-token-2"
    );
    // The refresh sent the old refresh token, no secret.
    let refreshes: Vec<_> = fake
        .server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| String::from_utf8_lossy(&request.body).contains("refresh_token"))
        .collect();
    let fields = common::form_fields(&refreshes[0]);
    assert_eq!(fields["refresh_token"], "fake-refresh-token-1");
    assert!(!fields.contains_key("client_secret"));
}

#[tokio::test]
async fn a_second_401_is_sign_in_again() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    for token in ["fake-access-token-1", "fake-access-token-2"] {
        fake.on_graph(
            "me/drive",
            token,
            json(401, &fixture("graph-error-401.json")),
        )
        .await;
    }
    fake.on_refresh(
        json(
            200,
            &token_fixture("token-refreshed.json", &fake.client_id(), Account::Personal),
        ),
        1,
    )
    .await;
    let result = Graph::new(session.clone()).quota().await;
    let Err(Error::SignInAgain {
        details: Some(details),
    }) = result
    else {
        panic!("{result:?}");
    };
    assert_eq!(details.code, "InvalidAuthenticationToken");
    // Graph refused the token; the token endpoint did not end the sign-in.
    assert!(!session.is_stopped().await);
}

#[tokio::test]
async fn a_refused_refresh_signs_the_session_out_for_good() {
    let fake = FakeMicrosoft::start().await;
    fake.on_refresh(json(400, &fixture("error-refresh-expired.json")), 1)
        .await;
    let (session, rotations) = fake.stored_session(Account::Personal, "fake-stored-refresh-token");
    let graph = Graph::new(session.clone());
    let first = graph.quota().await;
    assert!(
        matches!(&first, Err(Error::SignInAgain { details: Some(details) }) if details.error_codes == vec![70008]),
        "{first:?}"
    );
    // No second request to Microsoft: the expectation of one refresh holds.
    assert!(matches!(
        session.access_token().await,
        Err(Error::SignInAgain { .. })
    ));
    assert!(matches!(
        session.refresh_now().await,
        Err(Error::SignInAgain { .. })
    ));
    assert_eq!(rotations.seen(), Vec::<String>::new());
}

#[tokio::test]
async fn a_refresh_without_a_new_refresh_token_keeps_the_old_one() {
    let fake = FakeMicrosoft::start().await;
    fake.on_refresh(json(200, &fixture("token-refreshed-no-rotation.json")), 2)
        .await;
    let (session, rotations) = fake.stored_session(Account::Personal, "fake-stored-refresh-token");
    assert_eq!(
        session.access_token().await.unwrap().expose_secret(),
        "fake-access-token-3"
    );
    session.refresh_now().await.unwrap();
    assert_eq!(rotations.seen(), Vec::<String>::new());
    let bodies: Vec<String> = fake
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert_eq!(bodies.len(), 2);
    assert!(
        bodies
            .iter()
            .all(|body| body.contains("refresh_token=fake-stored-refresh-token"))
    );
}

#[tokio::test]
async fn a_session_from_a_stored_token_learns_its_identity() {
    let fake = FakeMicrosoft::start().await;
    fake.on_refresh(
        json(
            200,
            &token_fixture("token-refreshed.json", &fake.client_id(), Account::Work),
        ),
        1,
    )
    .await;
    fake.on_identity(Account::Work, "fake-access-token-2").await;
    let (session, rotations) = fake.stored_session(Account::Work, "fake-stored-refresh-token");
    let identity = Graph::new(session).account_identity().await.unwrap();
    assert_eq!(identity.kind(), AccountKind::WorkOrSchool);
    assert!(
        Account::Work
            .identity()
            .ensure_same_account(&identity)
            .is_ok()
    );
    assert_eq!(rotations.seen(), vec!["fake-refresh-token-2".to_owned()]);
}

#[tokio::test]
async fn concurrent_401s_refresh_only_once() {
    let fake = FakeMicrosoft::start().await;
    let (session, rotations) = fake.signed_in_session(Account::Personal).await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(401, &fixture("graph-error-401.json")),
    )
    .await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-2",
        json(200, &fixture("drive-quota.json")),
    )
    .await;
    fake.on_refresh(
        json(
            200,
            &token_fixture("token-refreshed.json", &fake.client_id(), Account::Personal),
        ),
        1,
    )
    .await;
    let graph = Graph::new(session);
    let calls: Vec<_> = (0..8)
        .map(|_| {
            let graph = graph.clone();
            tokio::spawn(async move { graph.quota().await })
        })
        .collect();
    for call in calls {
        assert!(call.await.unwrap().is_ok());
    }
    assert_eq!(rotations.seen().len(), 1);
}

#[tokio::test]
async fn graph_throttling_waits_retry_after() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/drive"))
        .respond_with(json(429, &fixture("graph-error-429.json")).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&fake.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/drive"))
        .respond_with(json(503, &fixture("graph-error-503.json")))
        .up_to_n_times(1)
        .expect(1)
        .mount(&fake.server)
        .await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(200, &fixture("drive-quota.json")),
    )
    .await;
    let started = std::time::Instant::now();
    assert!(Graph::new(session).quota().await.is_ok());
    assert!(started.elapsed() >= Duration::from_millis(900));
}

#[tokio::test]
async fn graph_throttling_that_never_ends_is_throttled() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/drive"))
        .respond_with(json(429, &fixture("graph-error-429.json")).insert_header("Retry-After", "0"))
        .expect(4)
        .mount(&fake.server)
        .await;
    let started = std::time::Instant::now();
    let result = Graph::new(session).quota().await;
    // `Retry-After: 0` is not a reason to ask again at once: each retry waited at least the
    // back-off step and the shortest wait (5 ms in tests, a second in production).
    assert!(
        matches!(result, Err(Error::Throttled { retry_after: Some(d) }) if d >= Duration::from_millis(5)),
        "{result:?}"
    );
    assert!(started.elapsed() >= Duration::from_millis(15));
}

#[tokio::test]
async fn server_errors_are_retried_then_reported() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/drive"))
        .respond_with(ResponseTemplate::new(502))
        .expect(4)
        .mount(&fake.server)
        .await;
    let result = Graph::new(session).quota().await;
    let Err(Error::Provider { details }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(details.http_status, Some(502));
}

#[tokio::test]
async fn admin_consent_on_refresh_names_the_known_organisation() {
    let fake = FakeMicrosoft::start().await;
    fake.on_refresh(json(400, &fixture("error-admin-consent-required.json")), 1)
        .await;
    let (session, _) = fake.stored_session(Account::Work, "fake-stored-refresh-token");
    let error = session.refresh_now().await.unwrap_err();
    // The tenant comes from the session's account, a structured source.
    let Error::AdminConsentRequired {
        tenant_id: Some(tenant_id),
        organisation: None,
        ..
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(*tenant_id, tenant(WORK_TENANT));
    let Error::AdminConsentRequired { organisation, .. } =
        error.with_known_account(&Account::Work.identity())
    else {
        panic!("not admin consent");
    };
    assert_eq!(organisation.as_deref(), Some("Contoso Test"));
}

#[tokio::test]
async fn withdrawn_consent_at_refresh_is_sign_in_again() {
    let fake = FakeMicrosoft::start().await;
    fake.on_refresh(json(400, &fixture("error-consent-required.json")), 1)
        .await;
    let (session, _) = fake.stored_session(Account::Work, "fake-stored-refresh-token");
    let error = session.refresh_now().await.unwrap_err();
    assert!(
        matches!(&error, Error::SignInAgain { details: Some(details) } if details.error_codes == vec![65001]),
        "{error:?}"
    );
    // Remembered: the expectation of one refresh holds.
    assert!(matches!(
        session.refresh_now().await,
        Err(Error::SignInAgain { .. })
    ));
}

#[tokio::test]
async fn a_personal_account_never_needs_an_organisations_approval() {
    let fake = FakeMicrosoft::start().await;
    fake.on_refresh(json(400, &fixture("error-admin-consent-required.json")), 1)
        .await;
    let (session, _) = fake.stored_session(Account::Personal, "fake-stored-refresh-token");
    let error = session.refresh_now().await.unwrap_err();
    // An `invalid_grant` at refresh is the user's own to fix, by signing in again.
    let Error::SignInAgain {
        details: Some(details),
    } = &error
    else {
        panic!("{error:?}");
    };
    assert_eq!(details.error_codes, vec![90094]);
    // An error raised elsewhere is corrected by the known account too.
    let admin = Error::AdminConsentRequired {
        tenant_id: None,
        organisation: None,
        details: details.clone(),
    };
    assert!(matches!(
        admin.with_known_account(&Account::Personal.identity()),
        Error::Provider { .. }
    ));
}

#[tokio::test]
async fn terminal_refresh_errors_are_remembered() {
    for (name, account, code) in [
        (
            "error-admin-consent-required.json",
            Account::Work,
            "admin_consent_required",
        ),
        (
            "error-conditional-access.json",
            Account::Work,
            "blocked_by_policy",
        ),
        (
            "error-public-client-not-allowed.json",
            Account::Personal,
            "provider_error",
        ),
        ("error-app-not-found.json", Account::Work, "provider_error"),
        (
            "token-missing-files-scope.json",
            Account::Personal,
            "permissions_not_granted",
        ),
    ] {
        let fake = FakeMicrosoft::start().await;
        let status = if name.starts_with("token") { 200 } else { 400 };
        let body = token_fixture(name, &fake.client_id(), account);
        // `on_refresh` expects exactly one request: the second call does not ask again.
        fake.on_refresh(json(status, &body), 1).await;
        let (session, rotations) = fake.stored_session(account, "fake-stored-refresh-token");
        let first = session.refresh_now().await.unwrap_err();
        assert_eq!(first.code(), code, "{name}: {first:?}");
        assert!(session.is_stopped().await, "{name}");
        let second = session.access_token().await.unwrap_err();
        assert_eq!(second.code(), code, "{name}: {second:?}");
        assert_eq!(second.details(), first.details(), "{name}");
        let third = Graph::new(session).quota().await.unwrap_err();
        assert_eq!(third.code(), code, "{name}: {third:?}");
        assert_eq!(rotations.seen(), Vec::<String>::new(), "{name}");
    }
}

#[tokio::test]
async fn offline_and_throttled_refreshes_are_tried_again() {
    let fake = FakeMicrosoft::start().await;
    Mock::given(method("POST"))
        .and(path(common::TOKEN_PATH))
        .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "3600"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&fake.server)
        .await;
    fake.on_refresh(
        json(
            200,
            &token_fixture("token-refreshed.json", &fake.client_id(), Account::Personal),
        ),
        1,
    )
    .await;
    let (session, _) = fake.stored_session(Account::Personal, "fake-stored-refresh-token");
    let first = session.refresh_now().await.unwrap_err();
    assert!(
        matches!(first, Error::Throttled { retry_after: Some(d) } if d == Duration::from_secs(3600)),
        "{first:?}"
    );
    assert!(!session.is_stopped().await);
    session.refresh_now().await.unwrap();

    // Nothing listens on this port: every attempt is offline, and each one is tried.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let oauth = OAuthClient::for_tests(
        BUILTIN_CLIENT_ID,
        TestEndpoints {
            login: format!("http://127.0.0.1:{port}/"),
            graph: format!("http://127.0.0.1:{port}/"),
        },
    )
    .unwrap();
    let session = Session::from_refresh_token(
        oauth.clone(),
        oauth.client_id(),
        RefreshToken::new("fake-stored-refresh-token".to_owned()),
        &Account::Personal.identity(),
        |_| {},
    )
    .unwrap();
    for _ in 0..2 {
        let error = session.refresh_now().await.unwrap_err();
        assert!(matches!(error, Error::Offline { .. }), "{error:?}");
        assert!(!session.is_stopped().await);
    }
}

/// Regression test of the security review's proof (`review_poc_long_retry_after_freezes_later_calls`):
/// a `Retry-After` of years used to be stored in the account's throttle, and every later call
/// slept until then.
#[tokio::test]
async fn a_long_retry_after_does_not_freeze_later_calls() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    Mock::given(method("GET"))
        .and(path("/v1.0/me/drive"))
        .respond_with(
            json(429, &fixture("graph-error-429.json"))
                .insert_header("Retry-After", "Fri, 31 Dec 9999 23:59:59 GMT"),
        )
        .up_to_n_times(1)
        .mount(&fake.server)
        .await;
    fake.on_graph(
        "me/drive",
        "fake-access-token-1",
        json(200, &fixture("drive-quota.json")),
    )
    .await;
    let graph = Graph::new(session);
    let started = std::time::Instant::now();
    let first = graph.quota().await;
    // Returned at once, capped at a day, for the caller to schedule.
    assert!(
        matches!(first, Err(Error::Throttled { retry_after: Some(d) }) if d == Duration::from_secs(86_400)),
        "{first:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    // The next call waits at most what this crate waits by itself (2 s in tests), then works.
    let second = tokio::time::timeout(Duration::from_secs(5), graph.quota())
        .await
        .expect("the second call was frozen");
    assert!(second.is_ok(), "{second:?}");
}

#[tokio::test]
async fn one_accounts_throttled_refresh_does_not_hold_up_another_or_a_new_sign_in() {
    let fake = FakeMicrosoft::start().await;
    Mock::given(method("POST"))
        .and(path(common::TOKEN_PATH))
        .and(body_string_contains("refresh_token=fake-refresh-a"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "2"))
        .mount(&fake.server)
        .await;
    Mock::given(method("POST"))
        .and(path(common::TOKEN_PATH))
        .and(body_string_contains("refresh_token=fake-refresh-b"))
        .respond_with(json(
            200,
            &token_fixture("token-refreshed.json", &fake.client_id(), Account::Work),
        ))
        .mount(&fake.server)
        .await;
    let (a, _) = fake.stored_session(Account::Personal, "fake-refresh-a");
    let (b, _) = fake.stored_session(Account::Work, "fake-refresh-b");
    let throttled = tokio::spawn(async move { a.refresh_now().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = std::time::Instant::now();
    b.refresh_now().await.unwrap();
    let (_signed_in, _) = fake.signed_in_session(Account::Personal).await;
    assert!(started.elapsed() < Duration::from_secs(1));
    // The throttled account is still waiting for its own `Retry-After`.
    assert!(!throttled.is_finished());
    throttled.abort();
}

#[tokio::test]
async fn the_organisations_name_never_fails_the_identity() {
    let answers = [
        json(429, &fixture("graph-error-429.json")).insert_header("Retry-After", "3600"),
        json(200, "not json at all"),
        json(200, r#"{"value":"not a list"}"#),
        ResponseTemplate::new(500),
        json(404, &fixture("graph-error-404-no-drive.json")),
    ];
    for answer in answers {
        let fake = FakeMicrosoft::start().await;
        let (session, _) = fake.signed_in_session(Account::Work).await;
        fake.on_graph(
            "me",
            "fake-access-token-1",
            json(200, &fixture("me-work.json")),
        )
        .await;
        fake.on_graph(
            "me/drive",
            "fake-access-token-1",
            json(200, &fixture("drive-work.json")),
        )
        .await;
        fake.on_graph("organization", "fake-access-token-1", answer)
            .await;
        let identity = Graph::new(session).account_identity().await.unwrap();
        assert_eq!(identity.organisation(), None);
        assert!(Account::Work.identity().same_account(&identity));
    }
}

#[tokio::test]
async fn a_work_drive_denied_or_unlicensed_is_no_drive() {
    for (status, name, account, no_drive) in [
        (403, "graph-error-403.json", Account::Work, true),
        (400, "graph-error-400-no-licence.json", Account::Work, true),
        (403, "graph-error-403.json", Account::Personal, false),
        (
            400,
            "graph-error-400-no-licence.json",
            Account::Personal,
            false,
        ),
    ] {
        let fake = FakeMicrosoft::start().await;
        let (session, _) = fake.signed_in_session(account).await;
        let me = if account == Account::Work {
            "me-work.json"
        } else {
            "me-personal.json"
        };
        fake.on_graph("me", "fake-access-token-1", json(200, &fixture(me)))
            .await;
        fake.on_graph(
            "me/drive",
            "fake-access-token-1",
            json(status, &fixture(name)),
        )
        .await;
        let graph = Graph::new(session);
        let identity = graph.account_identity().await.unwrap_err();
        let quota = graph.quota().await.unwrap_err();
        for error in [identity, quota] {
            assert_eq!(
                matches!(error, Error::NoDrive { .. }),
                no_drive,
                "{status} {account:?}: {error:?}"
            );
            if !no_drive {
                assert!(matches!(error, Error::Provider { .. }), "{error:?}");
            }
        }
    }
}

#[tokio::test]
async fn a_refresh_that_signs_in_as_another_account_is_refused() {
    for (stored, signed_in) in [
        (Account::Work, Account::OtherWorkUser),
        (Account::Personal, Account::Work),
        (Account::Work, Account::Personal),
    ] {
        let fake = FakeMicrosoft::start().await;
        fake.on_refresh(
            json(
                200,
                &token_fixture("token-refreshed.json", &fake.client_id(), signed_in),
            ),
            1,
        )
        .await;
        let (session, rotations) = fake.stored_session(stored, "fake-stored-refresh-token");
        let error = session.access_token().await.unwrap_err();
        assert!(matches!(error, Error::AccountMismatch), "{error:?}");
        assert_eq!(error.code(), "account_mismatch");
        // The other account's rotated refresh token is never handed over for storing.
        assert_eq!(rotations.seen(), Vec::<String>::new());
        // Remembered, without asking Microsoft again.
        assert!(matches!(
            session.refresh_now().await,
            Err(Error::AccountMismatch)
        ));
    }
    // A sign-in's session checks later refreshes against its own ID token.
    let fake = FakeMicrosoft::start().await;
    let (session, rotations) = fake.signed_in_session(Account::Work).await;
    fake.on_refresh(
        json(
            200,
            &token_fixture(
                "token-refreshed.json",
                &fake.client_id(),
                Account::OtherWorkUser,
            ),
        ),
        1,
    )
    .await;
    assert!(matches!(
        session.refresh_now().await,
        Err(Error::AccountMismatch)
    ));
    assert_eq!(rotations.seen(), Vec::<String>::new());
}

#[tokio::test]
async fn a_refresh_without_an_id_token_keeps_the_stored_account() {
    let fake = FakeMicrosoft::start().await;
    fake.on_refresh(json(200, &fixture("token-refreshed-no-rotation.json")), 1)
        .await;
    fake.on_identity(Account::Work, "fake-access-token-3").await;
    let (session, _) = fake.stored_session(Account::Work, "fake-stored-refresh-token");
    let identity = Graph::new(session).account_identity().await.unwrap();
    assert!(
        Account::Work
            .identity()
            .ensure_same_account(&identity)
            .is_ok()
    );
}

#[tokio::test]
async fn a_personal_id_token_without_an_object_id_signs_in() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::PersonalWithoutOid).await;
    fake.on_identity(Account::Personal, "fake-access-token-1")
        .await;
    let identity = Graph::new(session).account_identity().await.unwrap();
    assert_eq!(identity.kind(), AccountKind::Personal);
    assert!(
        Account::Personal
            .identity()
            .ensure_same_account(&identity)
            .is_ok()
    );
}

#[tokio::test]
async fn the_access_token_is_renewed_before_it_expires() {
    let fake = FakeMicrosoft::start().await;
    // A two-second token is renewed halfway, after one second.
    let answer = token_fixture("token.json", &fake.client_id(), Account::Personal)
        .replace("\"expires_in\": 3599", "\"expires_in\": 2");
    let (session, rotations) = fake.signed_in_session_with(&answer).await;
    fake.on_refresh(
        json(
            200,
            &token_fixture("token-refreshed.json", &fake.client_id(), Account::Personal),
        ),
        1,
    )
    .await;
    assert_eq!(
        session.access_token().await.unwrap().expose_secret(),
        "fake-access-token-1"
    );
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(
        session.access_token().await.unwrap().expose_secret(),
        "fake-access-token-2"
    );
    assert_eq!(rotations.seen(), vec!["fake-refresh-token-2".to_owned()]);
}

#[tokio::test]
async fn a_call_dropped_during_a_refresh_leaves_the_session_usable() {
    let fake = FakeMicrosoft::start().await;
    Mock::given(method("POST"))
        .and(path(common::TOKEN_PATH))
        .and(body_string_contains("grant_type=refresh_token"))
        .respond_with(
            json(
                200,
                &token_fixture("token-refreshed.json", &fake.client_id(), Account::Personal),
            )
            .set_delay(Duration::from_millis(300)),
        )
        .mount(&fake.server)
        .await;
    let (session, rotations) = fake.stored_session(Account::Personal, "fake-stored-refresh-token");
    // The caller gives up while the refresh is on its way: the future is dropped.
    let dropped = tokio::time::timeout(Duration::from_millis(50), session.access_token()).await;
    assert!(dropped.is_err());
    // The session is not locked, not stopped, and still has its refresh token.
    let token = tokio::time::timeout(Duration::from_secs(5), session.access_token())
        .await
        .expect("the session stayed locked")
        .unwrap();
    assert_eq!(token.expose_secret(), "fake-access-token-2");
    assert_eq!(rotations.seen(), vec!["fake-refresh-token-2".to_owned()]);
    let bodies: Vec<String> = fake
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .collect();
    assert!(
        bodies
            .iter()
            .all(|body| body.contains("refresh_token=fake-stored-refresh-token"))
    );
}

#[tokio::test]
async fn a_stored_token_is_never_sent_with_another_client_id() {
    let fake = FakeMicrosoft::start().await;
    let other = ClientId::parse("1a2b3c4d-1a2b-1a2b-1a2b-1a2b3c4d5e6f").unwrap();
    let result = Session::from_refresh_token(
        fake.oauth.clone(),
        &other,
        RefreshToken::new("fake-stored-refresh-token".to_owned()),
        &Account::Personal.identity(),
        |_| {},
    );
    assert!(
        matches!(result, Err(Error::SignInAgain { details: None })),
        "{result:?}"
    );
    assert!(fake.server.received_requests().await.unwrap().is_empty());
}
