//! Uploads to `SharePoint` addresses that need an access token of their own, against a fake
//! `SharePoint` next to the fake drive (`fake_drive`), which answers `401` to everything without the
//! right one, and to a token where none belongs.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    dead_code,
    unreachable_pub,
    missing_docs,
    reason = "test helpers: a panic is how a test fails, and not every helper is used here"
)]

mod common;
mod fake_drive;

use std::io;
use std::sync::Arc;

use common::{Account, token_fixture};
use fake_drive::{Answer, DRIVE, Elsewhere, FakeDrive, Fault, ROOT, SHAREPOINT_HOST, WORK_DRIVE};
use my_drive_onedrive::{
    BUILTIN_CLIENT_ID, Cancelled, Destination, DriveId, Error, FileContent, ItemAnswer, ItemId,
    ItemName, KnownVersion, QuickXorHash, SMALL_UPLOAD_MAX, Upload, UploadEnd, UploadProblem,
    UploadSession, UploadSource, UploadStart, UploadTo, UploadUrl, WriteRefusal, Written,
};
use serde_json::{Value, json};

const TEMPAUTH: &str = "?guid=1&tempauth=v1.SECRET";
const PART: usize = 32 * 320 * 1024;

fn content(bytes: &[u8]) -> FileContent {
    FileContent {
        size: bytes.len() as u64,
        hash: QuickXorHash::of(bytes),
    }
}

fn new_file(name: &str, content: FileContent) -> Upload {
    Upload {
        to: UploadTo::New(Destination {
            parent: ItemId::new(ROOT).unwrap(),
            name: ItemName::new(name).unwrap(),
        }),
        content,
        modified: None,
    }
}

/// A file too large for the single request. Nothing here gets as far as its end.
struct Zeros;

impl UploadSource for Zeros {
    fn read_exact_at(&self, buffer: &mut [u8], _: u64) -> io::Result<()> {
        buffer.fill(0);
        Ok(())
    }
}

fn large(name: &str) -> Upload {
    let mut upload = new_file(name, content(b""));
    upload.content.size = SMALL_UPLOAD_MAX + 1;
    upload
}

fn drive(fake: &FakeDrive) -> DriveId {
    DriveId::new(&fake.state().drive).unwrap()
}

async fn start(fake: &FakeDrive, upload: &Upload) -> UploadSession {
    match fake.graph.start_upload(&drive(fake), upload).await.unwrap() {
        UploadStart::Session(session) => *session,
        UploadStart::Ended(written) => panic!("{written:?}"),
    }
}

async fn go_on(
    fake: &FakeDrive,
    session: &mut UploadSession,
    bytes: &[u8],
) -> Result<UploadEnd, Error> {
    let source = Arc::new(bytes.to_vec());
    fake.graph.continue_upload(session, &source, &|_| {}).await
}

async fn put(fake: &FakeDrive, name: &str, bytes: &[u8]) -> Result<UploadEnd, Error> {
    let mut session = start(fake, &new_file(name, content(bytes))).await;
    go_on(fake, &mut session, bytes).await
}

async fn put_large(fake: &FakeDrive, name: &str) -> Result<UploadEnd, Error> {
    let mut session = start(fake, &large(name)).await;
    let source = Arc::new(Zeros);
    let end = fake.graph.continue_upload(&mut session, &source, &|_| {});
    end.await
}

/// The drive holds exactly `bytes` under `name`, and the upload said so.
fn assert_done(fake: &FakeDrive, end: Result<UploadEnd, Error>, name: &str, bytes: &[u8]) {
    let end = end.unwrap();
    assert!(
        matches!(end, UploadEnd::Written(Written::Done(_))),
        "{end:?}"
    );
    let state = fake.state();
    let id = state.find(ROOT, name).unwrap();
    // Not `assert_eq`: it would print all of both.
    let same = state.items[&id].content.as_deref() == Some(bytes);
    assert!(same, "{name} holds something else");
}

/// How often a `SharePoint` token was asked for.
fn asked(fake: &FakeDrive) -> usize {
    let state = fake.state();
    let sharepoint = |(scope, _): &&(String, String)| scope.contains("sharepoint");
    state.tokens_asked.iter().filter(sharepoint).count()
}

fn no_session() -> UploadEnd {
    UploadEnd::Written(Written::Refused(WriteRefusal::NoSession))
}

fn refusal(status: u16, code: &str, number: u32) -> Answer {
    let body = json!({
        "error": code,
        "error_description": format!("AADSTS{number}: a message"),
        "error_codes": [number],
    });
    (status, body)
}

#[tokio::test]
async fn an_address_that_opens_by_itself_gets_no_token() {
    let fake = FakeDrive::start_sharepoint().await;
    {
        let mut state = fake.state();
        state.session_query = TEMPAUTH.to_owned();
        state.honours_tempauth = true;
        // Not even when the account could not have one.
        state
            .sharepoint_refusals
            .push_back(refusal(400, "invalid_grant", 65001));
    }
    let bytes = vec![7; PART + 5];
    assert_done(&fake, put(&fake, "a", &bytes).await, "a", &bytes);
    assert_eq!(asked(&fake), 0);
    assert_eq!(fake.state().authorized, [None, None]);
}

#[tokio::test]
async fn an_address_without_tempauth_gets_its_hosts_token() {
    let fake = FakeDrive::start_sharepoint().await;
    let bytes = vec![7; PART + 5];
    assert_done(&fake, put(&fake, "a", &bytes).await, "a", &bytes);
    assert_done(&fake, put(&fake, "b", b"small").await, "b", b"small");
    fake.graph.session().refresh_now().await.unwrap();
    let state = fake.state();
    // One token for both, on every part.
    assert_eq!(state.authorized.len(), 3);
    for sent in &state.authorized {
        assert_eq!(sent.as_deref(), Some("Bearer fake-sharepoint-token-2"));
    }
    // Got with the refresh token Graph's refresh gave, and its own is the next one used.
    let asked: Vec<(&str, &str)> = (state.tokens_asked.iter())
        .map(|(scope, token)| (scope.as_str(), token.as_str()))
        .collect();
    let scope = format!("openid profile offline_access https://{SHAREPOINT_HOST}/MyFiles.Write");
    assert_eq!(
        asked,
        [
            (my_drive_onedrive::SCOPES, "fake-refresh-token"),
            (scope.as_str(), "fake-refresh-token-1"),
            (my_drive_onedrive::SCOPES, "fake-refresh-token-2"),
        ]
    );
    assert_eq!(
        state.rotated,
        [
            "fake-refresh-token-1",
            "fake-refresh-token-2",
            "fake-refresh-token-3"
        ]
    );
    assert!(!my_drive_onedrive::SCOPES.contains("MyFiles"));
}

#[tokio::test]
async fn a_tempauth_that_opens_nothing_is_followed_by_a_token() {
    let fake = FakeDrive::start_sharepoint().await;
    fake.state().session_query = TEMPAUTH.to_owned();
    let bytes = vec![7; 2 * PART + 5];
    assert_done(&fake, put(&fake, "a", &bytes).await, "a", &bytes);
    let token = Some("Bearer fake-sharepoint-token-2".to_owned());
    // Refused once, and not tried without the token again.
    let expected = [None, token.clone(), token.clone(), token];
    assert_eq!(fake.state().authorized, expected);
}

#[tokio::test]
async fn a_refused_token_is_replaced_once() {
    let fake = FakeDrive::start_sharepoint().await;
    let bytes = vec![7; 2 * PART + 5];
    // The session, the first part, and the second one meets a token that ended.
    fake.state().faults = [Fault::Fine, Fault::Fine, Fault::Refuse(401)].into();
    assert_done(&fake, put(&fake, "a", &bytes).await, "a", &bytes);
    assert_eq!(asked(&fake), 2);

    // A host that takes no token at all.
    fake.state().faults = [Fault::Fine, Fault::Refuse(401), Fault::Refuse(401)].into();
    let end = put(&fake, "b", b"small").await.unwrap();
    assert_eq!(end, no_session());
    assert_eq!(asked(&fake), 3);
    assert_eq!(fake.state().open_sessions(), 1);
    let source = Arc::new(b"small".to_vec());
    let upload = new_file("b", content(b"small"));
    let small = fake
        .graph
        .upload_small(&drive(&fake), &upload, &source)
        .await;
    assert!(matches!(small, Ok(Written::Done(_))), "{small:?}");
}

/// The request that makes the file waits for no token after the look at the drive.
#[tokio::test]
async fn a_new_token_comes_with_a_new_look() {
    let fake = FakeDrive::start_sharepoint().await;
    fake.state().add("F!1", ROOT, "a", Some(b"one"));
    let known = {
        let state = fake.state();
        let (etag, ctag) = (state.etag("F!1"), state.ctag("F!1"));
        KnownVersion::new(Some(&etag), Some(&ctag), Some(content(b"one"))).unwrap()
    };
    let upload = Upload {
        to: UploadTo::Replace {
            item: ItemId::new("F!1").unwrap(),
            known,
        },
        content: content(b"mine"),
        modified: None,
    };
    let mut session = start(&fake, &upload).await;
    {
        let mut state = fake.state();
        state.seen.clear();
        // The look, the last part; somebody else writes while the token is replaced.
        state.faults = [Fault::Fine, Fault::Refuse(401)].into();
        let theirs = Elsewhere::Write("F!1".to_owned(), b"theirs".to_vec());
        state.elsewhere = [(2, theirs)].into();
    }
    let end = go_on(&fake, &mut session, b"mine").await.unwrap();
    assert!(
        matches!(
            end,
            UploadEnd::Written(Written::Refused(WriteRefusal::Changed { .. }))
        ),
        "{end:?}"
    );
    let state = fake.state();
    let methods: Vec<&str> = state.seen.iter().map(|seen| seen.method.as_str()).collect();
    assert_eq!(methods, ["GET", "PUT", "GET", "DELETE"]);
    assert_eq!(state.items["F!1"].content.as_deref(), Some(&b"theirs"[..]));
}

/// Every refusal has its own error, and none of them touches the rest of the account.
#[tokio::test]
async fn a_refused_permission_is_an_error_of_its_own_and_the_account_goes_on() {
    use UploadProblem::{AdminApproval, Blocked, ConsentMissing, NotRegistered};
    let less = json!({
        "token_type": "Bearer",
        "scope": format!("https://{SHAREPOINT_HOST}/MyFiles.Read"),
        "expires_in": 3599,
        "access_token": "fake-sharepoint-token",
        "refresh_token": "fake-refresh-token-less",
    });
    for (answer, problem, code) in [
        (
            refusal(400, "invalid_grant", 65001),
            ConsentMissing,
            "upload_consent_missing",
        ),
        ((200, less), ConsentMissing, "upload_consent_missing"),
        // About SharePoint alone, as Graph's refresh goes through.
        (
            refusal(400, "interaction_required", 50076),
            ConsentMissing,
            "upload_consent_missing",
        ),
        (
            refusal(400, "invalid_grant", 90094),
            AdminApproval,
            "upload_admin_approval_required",
        ),
        (
            refusal(400, "invalid_resource", 650_057),
            NotRegistered,
            "upload_permission_not_registered",
        ),
        (
            refusal(400, "invalid_grant", 53003),
            Blocked,
            "upload_blocked_by_policy",
        ),
    ] {
        let fake = FakeDrive::start_sharepoint().await;
        fake.state().sharepoint_refusals.push_back(answer);
        let error = put_large(&fake, "large").await.unwrap_err();
        assert!(
            matches!(&error, Error::UploadPermission { problem: is, .. } if *is == problem),
            "{error:?}"
        );
        assert_eq!(error.code(), code);
        assert!(error.details_text().is_some());
        // Nothing went to SharePoint, and it is not asked for again with every upload.
        assert_eq!(put(&fake, "a", b"small").await.unwrap(), no_session());
        assert_eq!(fake.state().authorized, []);
        assert_eq!(asked(&fake), 1);
        if problem == ConsentMissing && error.details().is_none() {
            // The answer granted too little, and its refresh token is the account's next one.
            let last = fake.state().rotated.last().cloned();
            assert_eq!(last.as_deref(), Some("fake-refresh-token-less"));
        }
        let session = fake.graph.session().clone();
        assert!(!session.is_stopped().await);
        let root = ItemId::new(ROOT).unwrap();
        let root = fake.graph.item(&drive(&fake), &root).await.unwrap();
        assert!(matches!(root, ItemAnswer::Present(_)));
        let source = Arc::new(b"small".to_vec());
        let upload = new_file("a", content(b"small"));
        let small = fake
            .graph
            .upload_small(&drive(&fake), &upload, &source)
            .await;
        assert!(matches!(small, Ok(Written::Done(_))), "{small:?}");
        // Somebody gave the permission, and the user checks the account.
        session.refresh_now().await.unwrap();
        assert_done(&fake, put(&fake, "b", b"more").await, "b", b"more");
    }
}

/// An address from before a restart whose `tempauth` has aged, and no permission: as ever, a large
/// file starts again with a new session. The error would keep it on the old address.
#[tokio::test]
async fn an_aged_tempauth_without_the_permission_is_no_error() {
    let fake = FakeDrive::start_sharepoint().await;
    {
        let mut state = fake.state();
        state.session_query = TEMPAUTH.to_owned();
        let refused = refusal(400, "invalid_grant", 65001);
        state.sharepoint_refusals.push_back(refused);
    }
    assert_eq!(put_large(&fake, "large").await.unwrap(), no_session());
    assert_eq!(asked(&fake), 1);
    assert_eq!(fake.state().authorized, [None]);
}

#[tokio::test]
async fn a_sign_in_that_ended_ends_the_session() {
    let fake = FakeDrive::start_sharepoint().await;
    let expired = refusal(400, "invalid_grant", 700_082);
    let mut session = start(&fake, &large("a")).await;
    {
        let mut state = fake.state();
        state.sharepoint_refusals.push_back(expired.clone());
        state.graph_refusal = Some(expired);
    }
    let source = Arc::new(Zeros);
    let end = fake
        .graph
        .continue_upload(&mut session, &source, &|_| {})
        .await;
    assert!(matches!(end, Err(Error::SignInAgain { .. })), "{end:?}");
    assert!(fake.graph.session().is_stopped().await);
    // Nobody is asked any more.
    let before = fake.state().tokens_asked.len();
    let end = fake
        .graph
        .continue_upload(&mut session, &source, &|_| {})
        .await;
    assert!(matches!(end, Err(Error::SignInAgain { .. })), "{end:?}");
    assert_eq!(fake.state().tokens_asked.len(), before);
}

#[tokio::test]
async fn a_token_for_another_account_is_not_used() {
    let fake = FakeDrive::start_sharepoint().await;
    let mut session = start(&fake, &new_file("a", content(b"small"))).await;
    let theirs = token_fixture(
        "token-refreshed.json",
        &BUILTIN_CLIENT_ID,
        Account::OtherWorkUser,
    );
    let mut theirs: Value = serde_json::from_str(&theirs).unwrap();
    theirs["scope"] = json!(format!("https://{SHAREPOINT_HOST}/MyFiles.Write"));
    fake.state().sharepoint_refusals.push_back((200, theirs));
    let end = go_on(&fake, &mut session, b"small").await;
    assert!(matches!(end, Err(Error::AccountMismatch)), "{end:?}");
    assert!(fake.graph.session().is_stopped().await);
    let state = fake.state();
    assert_eq!(state.rotated, ["fake-refresh-token-1"]);
    assert_eq!(state.authorized, []);
}

#[tokio::test]
async fn a_token_that_cannot_be_had_for_now_leaves_the_session() {
    let fake = FakeDrive::start_sharepoint().await;
    let busy = refusal(400, "temporarily_unavailable", 90033);
    fake.state().sharepoint_refusals.push_back(busy);
    let mut session = start(&fake, &new_file("a", content(b"small"))).await;
    let end = go_on(&fake, &mut session, b"small").await;
    assert!(matches!(end, Err(Error::Provider { .. })), "{end:?}");
    let end = go_on(&fake, &mut session, b"small").await;
    assert_done(&fake, end, "a", b"small");
}

#[tokio::test]
async fn a_token_does_not_follow_a_redirect() {
    let fake = FakeDrive::start_sharepoint().await;
    fake.state().faults = [Fault::Fine, Fault::Refuse(307)].into();
    let end = put(&fake, "a", b"small").await;
    assert!(
        !matches!(end, Ok(UploadEnd::Written(Written::Done(_)))),
        "{end:?}"
    );
    let state = fake.state();
    assert!(state.seen.iter().all(|seen| seen.path != "/elsewhere"));
}

#[tokio::test]
async fn personal_drives_and_accounts_never_get_a_token() {
    for (drive, account) in [
        (DRIVE, Account::Work),
        (WORK_DRIVE, Account::Personal),
        (DRIVE, Account::Personal),
    ] {
        for query in ["", TEMPAUTH] {
            let fake = FakeDrive::start_as(drive, account, true).await;
            fake.state().session_query = query.to_owned();
            assert_eq!(put(&fake, "a", b"small").await.unwrap(), no_session());
            assert_eq!(asked(&fake), 0);
            assert!(fake.state().authorized.iter().all(Option::is_none));
        }
    }
}

#[tokio::test]
async fn uploads_at_the_same_time_share_a_token() {
    let fake = FakeDrive::start_sharepoint().await;
    let (one, two, three) = tokio::join!(
        put(&fake, "a", b"one"),
        put(&fake, "b", b"two"),
        put(&fake, "c", b"three")
    );
    assert_done(&fake, one, "a", b"one");
    assert_done(&fake, two, "b", b"two");
    assert_done(&fake, three, "c", b"three");
    assert_eq!(asked(&fake), 1);
}

/// After a restart: the address and the record from the state database, and a new session.
#[tokio::test]
async fn a_stored_session_goes_on_and_ends_with_a_token() {
    let fake = FakeDrive::start_sharepoint().await;
    let bytes = vec![7; PART + 5];
    let mut first = start(&fake, &new_file("a", content(&bytes))).await;
    fake.state().faults = [Fault::Fine, Fault::Refuse(423)].into();
    let end = go_on(&fake, &mut first, &bytes).await.unwrap();
    assert_eq!(end, UploadEnd::Later(WriteRefusal::Locked));
    let again = || {
        let url = UploadUrl::new(first.url().expose_secret().to_owned()).unwrap();
        UploadSession::stored(url, first.record().clone())
    };
    let end = go_on(&fake, &mut again(), &bytes).await;
    assert_done(&fake, end, "a", &bytes);

    let second = start(&fake, &new_file("b", content(&bytes))).await;
    assert_eq!(fake.state().open_sessions(), 1);
    let ended = fake.graph.cancel_upload(&second).await.unwrap();
    assert_eq!(ended, Cancelled::Ended);
    assert_eq!(fake.state().open_sessions(), 0);
    // Without the permission it is left to expire.
    fake.graph.session().refresh_now().await.unwrap();
    let third = start(&fake, &new_file("c", content(&bytes))).await;
    fake.state().good_tokens.clear();
    let refused = refusal(400, "invalid_grant", 90094);
    fake.state().sharepoint_refusals.push_back(refused);
    let ended = fake.graph.cancel_upload(&third).await.unwrap();
    assert_eq!(ended, Cancelled::LeftToExpire);
}
