//! One item by its id against the fake Microsoft server: "gone" is said on proof alone.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a panic is how a test fails"
)]

mod common;

use common::{Account, FakeMicrosoft, fixture, json, token_fixture};
use my_drive_onedrive::{
    DriveId, Error, FileHash, GoneProof, Graph, ItemAnswer, ItemId, ItemKind, UnusableReason,
};
use wiremock::matchers::{header, method, path, query_param};
use wiremock::{Mock, ResponseTemplate};

const DRIVE: &str = "0a1b2c3d4e5f6a7b";
const ITEM: &str = "A1B2C3D4E5F6A7B!101";
const TOKEN: &str = "fake-access-token-1";
/// The same `$select` as delta's: the contract with Graph, pinned here.
const SELECT: &str = "id,name,size,eTag,cTag,lastModifiedDateTime,fileSystemInfo,parentReference,file,folder,package,remoteItem,root,deleted";

async fn on(fake: &FakeMicrosoft, rest: &str, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/drives/{DRIVE}/{rest}")))
        .and(query_param("$select", SELECT))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(answer)
        .mount(&fake.server)
        .await;
}

/// What the item's answer `item` and the root's answer `root` lead to.
async fn ask(
    item: ResponseTemplate,
    root: Option<ResponseTemplate>,
) -> (Result<ItemAnswer, Error>, usize) {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    on(&fake, "items/A1B2C3D4E5F6A7B!101", item).await;
    if let Some(root) = root {
        on(&fake, "root", root).await;
    }
    let answer = Graph::new(session)
        .item(&DriveId::new(DRIVE).unwrap(), &ItemId::new(ITEM).unwrap())
        .await;
    let roots = fake
        .server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.url.path().ends_with("/root"))
        .count();
    (answer, roots)
}

fn root() -> ResponseTemplate {
    json(200, &fixture("item-root-personal.json"))
}

fn not_found() -> ResponseTemplate {
    json(404, &fixture("graph-error-404-item.json"))
}

#[tokio::test]
async fn a_present_item_is_read_as_delta_reads_it() {
    let (answer, roots) = ask(json(200, &fixture("item-file-personal.json")), None).await;
    let ItemAnswer::Present(item) = answer.unwrap() else {
        panic!("not present");
    };
    assert_eq!(roots, 0);
    assert_eq!(item.id.as_str(), ITEM);
    assert_eq!(item.name.as_str(), "Report.pdf");
    assert_eq!(item.size, Some(1_048_576));
    assert!(matches!(
        item.kind,
        ItemKind::File {
            hash: FileHash::Known(_),
            ..
        }
    ));
}

#[tokio::test]
async fn shortcuts_and_unusable_items_are_there() {
    let (answer, _) = ask(
        json(
            200,
            r#"{"id":"A1B2C3D4E5F6A7B!101","name":"Shared","parentReference":{"id":"p"},"remoteItem":{"id":"X!1","folder":{}}}"#,
        ),
        None,
    )
    .await;
    assert!(
        matches!(answer, Ok(ItemAnswer::Present(item)) if matches!(item.kind, ItemKind::Shortcut(_)))
    );
    // Another drive's item says nothing of ours, a deletion included.
    for body in [
        r#"{"id":"A1B2C3D4E5F6A7B!101","name":"x","parentReference":{"id":"p","driveId":"ffffffffffffffff"}}"#,
        r#"{"id":"A1B2C3D4E5F6A7B!101","deleted":{},"parentReference":{"id":"p","driveId":"ffffffffffffffff"}}"#,
    ] {
        let (answer, _) = ask(json(200, body), None).await;
        assert!(
            matches!(&answer, Ok(ItemAnswer::Unusable(item)) if item.reason == UnusableReason::OtherDrive),
            "{answer:?}"
        );
    }
}

#[tokio::test]
async fn not_found_is_gone_only_while_the_drive_is_there() {
    let (answer, roots) = ask(not_found(), Some(root())).await;
    assert_eq!(answer.unwrap(), ItemAnswer::Gone(GoneProof::NotFound));
    assert_eq!(roots, 1);

    let status = |answer: Result<ItemAnswer, Error>| match answer {
        Err(error @ Error::Provider { .. }) => error.details().unwrap().http_status,
        other => panic!("{other:?}"),
    };
    // The drive is not there either, or cannot be read.
    let (answer, _) = ask(not_found(), Some(not_found())).await;
    assert_eq!(status(answer), Some(404));
    let forbidden = json(403, &fixture("graph-error-403.json"));
    let (answer, _) = ask(not_found(), Some(forbidden)).await;
    assert_eq!(status(answer), Some(403));
    // An answer for the root that is not this drive's root.
    for body in [
        "{}",
        r#"{"id":"r","name":"x","parentReference":{"id":"p"},"folder":{}}"#,
        r#"{"id":"r","name":"root","root":{},"parentReference":{"driveId":"ffffffffffffffff"}}"#,
        r#"{"id":"r","name":"root","root":{},"deleted":{}}"#,
    ] {
        let (answer, _) = ask(not_found(), Some(json(200, body))).await;
        assert!(
            matches!(answer, Err(Error::InvalidResponse { .. })),
            "{body}: {answer:?}"
        );
    }
    // The root cannot be both missing and there.
    let same = fixture("item-root-personal.json").replace("!100", "!101");
    let (answer, _) = ask(not_found(), Some(json(200, &same))).await;
    assert_eq!(status(answer), Some(404));
}

/// A drive that is away for the first request alone: the item was never missing.
#[tokio::test]
async fn a_drive_away_for_a_moment_is_no_deletion() {
    let present = || json(200, &fixture("item-file-personal.json"));
    let forbidden = || json(403, &fixture("graph-error-403.json"));
    for (second, there) in [(present(), true), (forbidden(), false)] {
        let fake = FakeMicrosoft::start().await;
        let (session, _) = fake.signed_in_session(Account::Personal).await;
        Mock::given(path(format!("/v1.0/drives/{DRIVE}/items/{ITEM}")))
            .respond_with(not_found())
            .up_to_n_times(1)
            .mount(&fake.server)
            .await;
        on(&fake, &format!("items/{ITEM}"), second).await;
        on(&fake, "root", root()).await;
        let answer = Graph::new(session)
            .item(&DriveId::new(DRIVE).unwrap(), &ItemId::new(ITEM).unwrap())
            .await;
        if there {
            assert!(matches!(answer, Ok(ItemAnswer::Present(_))), "{answer:?}");
        } else {
            assert!(matches!(answer, Err(Error::Provider { .. })), "{answer:?}");
        }
        let requests = fake.server.received_requests().await.unwrap();
        let asked: Vec<_> = requests
            .iter()
            .filter(|request| request.url.path().starts_with("/v1.0/drives/"))
            .map(|request| request.url.path().ends_with("/root"))
            .collect();
        assert_eq!(asked, [false, true, false]);
    }
}

#[tokio::test]
async fn the_deleted_facet_is_gone_and_only_a_real_one() {
    let deleted = |facet: &str| {
        json(
            200,
            &format!(
                r#"{{"id":"a1b2c3d4e5f6a7b!101","name":"x","file":{{}},"parentReference":{{"id":"p"}},"deleted":{facet}}}"#
            ),
        )
    };
    let (answer, _) = ask(deleted(r#"{"state":"deleted"}"#), None).await;
    assert_eq!(answer.unwrap(), ItemAnswer::Gone(GoneProof::Deleted));
    for facet in ["false", "null", "0", "\"deleted\""] {
        let (answer, _) = ask(deleted(facet), None).await;
        assert!(matches!(answer, Ok(ItemAnswer::Present(_))), "{facet}");
    }
}

#[tokio::test]
async fn nothing_less_is_gone() {
    let answers = [
        ResponseTemplate::new(404),
        json(404, "{}"),
        json(
            404,
            r#"{"error":{"code":"ResourceNotFound","message":"x"}}"#,
        ),
        json(
            404,
            r#"{"error":{"code":"itemNotFound","innerError":{"code":"accessRestricted"}}}"#,
        ),
        ResponseTemplate::new(404).set_body_raw("<html>itemNotFound</html>", "text/html"),
        // Too large to read: it counts as empty.
        json(
            404,
            &format!(
                r#"{{"error":{{"code":"itemNotFound","message":"{}"}}}}"#,
                "x".repeat(70_000)
            ),
        ),
        json(400, r#"{"error":{"code":"invalidRequest"}}"#),
        json(403, &fixture("graph-error-403.json")),
        json(410, r#"{"error":{"code":"itemNotFound"}}"#),
        json(500, r#"{"error":{"code":"itemNotFound"}}"#),
        json(200, ""),
        json(200, "{}"),
        json(200, "null"),
        // Another item.
        json(200, r#"{"id":"A1B2C3D4E5F6A7B!999","deleted":{}}"#),
        ResponseTemplate::new(302).insert_header("location", "https://example.com/"),
        json(429, &fixture("graph-error-429.json")).insert_header("retry-after", "3600"),
        json(503, &fixture("graph-error-503.json")).insert_header("retry-after", "3600"),
    ];
    for (index, answer) in answers.into_iter().enumerate() {
        let (answer, roots) = ask(answer, Some(root())).await;
        assert!(answer.is_err(), "{index}: {answer:?}");
        assert_eq!(roots, 0, "{index}: the drive was asked for");
    }
}

#[tokio::test]
async fn a_rejected_token_is_refreshed_once_and_is_never_gone() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/drives/{DRIVE}/items/{ITEM}")))
        .respond_with(json(401, &fixture("graph-error-401.json")))
        .mount(&fake.server)
        .await;
    let refreshed = token_fixture("token-refreshed.json", &fake.client_id(), Account::Personal);
    fake.on_refresh(json(200, &refreshed), 1).await;
    let answer = Graph::new(session)
        .item(&DriveId::new(DRIVE).unwrap(), &ItemId::new(ITEM).unwrap())
        .await;
    assert!(
        matches!(answer, Err(Error::SignInAgain { .. })),
        "{answer:?}"
    );
}
