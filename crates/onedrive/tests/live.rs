//! Live tests against Microsoft with the project's **test accounts** only (the `testing` skill).
//! Never run them with an account that holds real files.
//!
//! They are `#[ignore]`d, so `cargo test` and public CI skip them, and they do nothing unless
//! `MY_DRIVE_LIVE=1`. With it, `MY_DRIVE_LIVE_ACCOUNT` must name the test account, or every test
//! fails saying so. Once per account, sign in through the browser (interactive: the test prints
//! the address to open and waits up to 10 minutes for the sign-in):
//!
//! ```text
//! MY_DRIVE_LIVE=1 MY_DRIVE_LIVE_ACCOUNT=personal cargo test -p my-drive-onedrive --test live -- --ignored --exact live_browser_sign_in
//! ```
//!
//! then, for every change, the rest (one at a time: they share the stored refresh token, which
//! each refresh rotates):
//!
//! ```text
//! MY_DRIVE_LIVE=1 MY_DRIVE_LIVE_ACCOUNT=personal cargo test -p my-drive-onedrive --test live -- --ignored --skip live_browser_sign_in --test-threads=1
//! MY_DRIVE_LIVE=1 MY_DRIVE_LIVE_ACCOUNT=work     cargo test -p my-drive-onedrive --test live -- --ignored --skip live_browser_sign_in --test-threads=1
//! ```
//!
//! - `MY_DRIVE_LIVE_ACCOUNT`: `personal` or `work` (work or school), the test account to use.
//! - `MY_DRIVE_LIVE_CLIENT_ID`: optional, a client id other than the built-in one.
//!
//! The refresh token and the account's identity live in the Secret Service only, under the
//! attributes `application=my-drive-live-tests`, `account={personal|work}` and
//! `item={refresh-token|identity}`, read and written with `secret-tool` (libsecret).
//! `live_browser_sign_in` stores both; the other tests use them and store every rotated token.
//! Nothing is written to files, and no test changes anything in the account: they read the
//! profile, the drive and the quota.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    reason = "test helpers: a panic is how a test fails, and the notes are for the person running them"
)]

mod common;

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::mpsc;

use my_drive_onedrive::{
    AccountIdentity, AccountKind, BrowserSignInOptions, ClientId, Error, Graph, OAuthClient,
    RefreshToken, Session, VERIFICATION_ADDRESSES,
};

const SECRET_APPLICATION: &str = "my-drive-live-tests";

/// What a live test fails with: a sentence for the person running it.
type Live = Result<(), String>;

/// `Ok(None)` (and a note) unless live tests are switched on; an error naming the missing
/// setting when they are but no test account is named.
fn live_account() -> Result<Option<AccountKind>, String> {
    if std::env::var("MY_DRIVE_LIVE").as_deref() != Ok("1") {
        eprintln!("MY_DRIVE_LIVE is not 1: live test not run");
        return Ok(None);
    }
    match std::env::var("MY_DRIVE_LIVE_ACCOUNT").as_deref() {
        Ok("personal") => Ok(Some(AccountKind::Personal)),
        Ok("work") => Ok(Some(AccountKind::WorkOrSchool)),
        _ => Err("MY_DRIVE_LIVE=1 needs MY_DRIVE_LIVE_ACCOUNT=personal or MY_DRIVE_LIVE_ACCOUNT=work, the test account to use".to_owned()),
    }
}

fn account_attribute(kind: AccountKind) -> &'static str {
    match kind {
        AccountKind::Personal => "personal",
        AccountKind::WorkOrSchool => "work",
    }
}

fn client() -> OAuthClient {
    let id = match std::env::var("MY_DRIVE_LIVE_CLIENT_ID") {
        Ok(text) => ClientId::parse(text.trim()).expect("MY_DRIVE_LIVE_CLIENT_ID is not a GUID"),
        Err(_) => ClientId::builtin(),
    };
    OAuthClient::new(id).unwrap()
}

fn store_secret(kind: AccountKind, item: &str, value: &[u8]) {
    let mut child = Command::new("secret-tool")
        .args([
            "store",
            "--label",
            &format!(
                "my-drive live tests: {} account, {item}",
                account_attribute(kind)
            ),
            "application",
            SECRET_APPLICATION,
            "account",
            account_attribute(kind),
            "item",
            item,
        ])
        .stdin(Stdio::piped())
        .spawn()
        .expect("secret-tool (libsecret) is needed for the live tests");
    child.stdin.take().unwrap().write_all(value).unwrap();
    assert!(child.wait().unwrap().success(), "secret-tool store failed");
}

fn stored_secret(kind: AccountKind, item: &str) -> Result<String, String> {
    let output = Command::new("secret-tool")
        .args([
            "lookup",
            "application",
            SECRET_APPLICATION,
            "account",
            account_attribute(kind),
            "item",
            item,
        ])
        .output()
        .map_err(|error| {
            format!("secret-tool (libsecret) is needed for the live tests: {error}")
        })?;
    if !output.status.success() || output.stdout.is_empty() {
        return Err(format!(
            "no stored {item} for the {} test account: run live_browser_sign_in first",
            account_attribute(kind)
        ));
    }
    String::from_utf8(output.stdout).map_err(|_| format!("the stored {item} is not text"))
}

fn store_refresh_token(kind: AccountKind, token: &RefreshToken) {
    store_secret(kind, "refresh-token", token.expose_secret().as_bytes());
}

/// A session from the stored token and identity; rotated tokens are stored again right away.
fn stored_session(
    kind: AccountKind,
) -> Result<(Session, AccountIdentity, mpsc::Receiver<RefreshToken>), String> {
    let identity: AccountIdentity = serde_json::from_str(&stored_secret(kind, "identity")?)
        .map_err(|error| format!("the stored identity is not valid: {error}"))?;
    let token = RefreshToken::new(stored_secret(kind, "refresh-token")?);
    let (sender, receiver) = mpsc::channel();
    let oauth = client();
    let client_id = *oauth.client_id();
    let session = Session::from_refresh_token(oauth, &client_id, token, &identity, move |token| {
        store_refresh_token(kind, token);
        let _ = sender.send(token.clone());
    })
    .map_err(|error| format!("the stored sign-in cannot be used: {error}"))?;
    Ok((session, identity, receiver))
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1, a test account and a person at the browser"]
async fn live_browser_sign_in() -> Live {
    let Some(kind) = live_account()? else {
        return Ok(());
    };
    let oauth = client();
    let attempt = oauth
        .start_browser_sign_in(&BrowserSignInOptions::default())
        .await
        .unwrap();
    assert_eq!(attempt.sign_in_url().host(), "login.microsoftonline.com");
    eprintln!(
        "Open this address and sign in with the {} test account:\n{}",
        account_attribute(kind),
        attempt.sign_in_url().as_str()
    );
    let tokens = attempt.finish().await.unwrap();
    assert_eq!(tokens.client_id(), oauth.client_id());
    store_refresh_token(kind, tokens.refresh_token());
    let session = Session::new(tokens, move |token| store_refresh_token(kind, token));
    let graph = Graph::new(session);
    let identity = graph.account_identity().await.unwrap();
    assert_eq!(identity.kind(), kind);
    store_secret(
        kind,
        "identity",
        serde_json::to_string(&identity).unwrap().as_bytes(),
    );
    let quota = graph.quota().await.unwrap();
    eprintln!(
        "signed in: kind {:?}, drive type {:?}, quota state {:?}",
        identity.kind(),
        identity.drive_type(),
        quota.state
    );
    Ok(())
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in"]
async fn live_refresh_rotates_and_the_identity_stays_the_same() -> Live {
    let Some(kind) = live_account()? else {
        return Ok(());
    };
    let (session, stored, rotated) = stored_session(kind)?;
    let graph = Graph::new(session.clone());
    let first = graph.account_identity().await.unwrap();
    assert_eq!(first.kind(), kind);
    // What the daemon does on every start, before any sync.
    stored.ensure_same_account(&first).unwrap();
    session.refresh_now().await.unwrap();
    let second = graph.account_identity().await.unwrap();
    assert!(first.same_account(&second));
    assert!(first.ensure_same_account(&second).is_ok());
    // Microsoft rotates refresh tokens on every refresh; each one was stored.
    assert!(rotated.try_iter().count() >= 1);
    // The stored identity survives a round trip through its stored form.
    let round_trip: AccountIdentity =
        serde_json::from_str(&serde_json::to_string(&first).unwrap()).unwrap();
    assert!(round_trip.same_account(&second));
    Ok(())
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1 and a stored test account sign-in"]
async fn live_quota_has_microsofts_shape() -> Live {
    let Some(kind) = live_account()? else {
        return Ok(());
    };
    let (session, _, _) = stored_session(kind)?;
    let quota = Graph::new(session).quota().await.unwrap();
    assert!(quota.used.is_some(), "{quota:?}");
    if let (Some(total), Some(remaining)) = (quota.total, quota.remaining) {
        assert!(remaining <= total, "{quota:?}");
    }
    assert!(
        quota.state.is_none() || quota.state_kind().is_some(),
        "{quota:?}"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1"]
async fn live_a_made_up_refresh_token_is_sign_in_again() -> Live {
    let Some(kind) = live_account()? else {
        return Ok(());
    };
    let identity: AccountIdentity = serde_json::from_str(&stored_secret(kind, "identity")?)
        .map_err(|error| format!("the stored identity is not valid: {error}"))?;
    let oauth = client();
    let client_id = *oauth.client_id();
    let session = Session::from_refresh_token(
        oauth,
        &client_id,
        RefreshToken::new("not-a-refresh-token".to_owned()),
        &identity,
        |_| panic!("nothing to rotate"),
    )
    .unwrap();
    let result = session.refresh_now().await;
    assert!(
        matches!(result, Err(Error::SignInAgain { .. })),
        "{result:?}"
    );
    // Remembered: asking again does not reach Microsoft, and says the same.
    assert!(matches!(
        session.refresh_now().await,
        Err(Error::SignInAgain { .. })
    ));
    Ok(())
}

#[tokio::test]
#[ignore = "live: needs MY_DRIVE_LIVE=1"]
async fn live_device_code_points_at_microsoft() -> Live {
    if live_account()?.is_none() {
        return Ok(());
    }
    let attempt = client().start_device_sign_in().await.unwrap();
    let address = url::Url::parse(attempt.verification_uri()).unwrap();
    // Exactly one of the known addresses (the client refuses anything else; this checks that
    // Microsoft's real answer is on the list).
    assert!(
        VERIFICATION_ADDRESSES.iter().any(|&(host, path)| {
            address.host_str() == Some(host)
                && address.path() == path
                && address.query().is_none()
                && address.fragment().is_none()
        }),
        "{address}"
    );
    assert_ne!(attempt.user_code(), "");
    attempt.cancel_handle().cancel();
    assert!(matches!(attempt.finish().await, Err(Error::Aborted)));
    Ok(())
}
