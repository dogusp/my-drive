//! Reading the drive (children and delta, page by page) against the fake Microsoft server,
//! with the hand-written fixtures of `tests/fixtures/` (`delta-*`, `children-*`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a panic is how a test fails"
)]

mod common;

use common::{Account, FakeMicrosoft, fixture, json, token_fixture};
use my_drive_onedrive::{
    ChildrenFrom, DeltaAnswer, DeltaFrom, DeltaPage, DeltaPageLink, DriveId, Error, FileHash,
    Graph, GraphLink, ItemChange, ItemId, ItemKind, LinkRefusal, PAGE_BODY_CAP, QuickXorHash,
    RemoteKind, ResyncKind, Timestamp, UnusableReason,
};
use wiremock::matchers::{header, method, path, query_param, query_param_is_missing};
use wiremock::{Mock, ResponseTemplate};

/// The `$select` every first request carries: the contract with Graph, pinned here.
const SELECT: &str = "id,name,size,eTag,cTag,lastModifiedDateTime,fileSystemInfo,parentReference,file,folder,package,remoteItem,root,deleted";

const PERSONAL_DRIVE: &str = "0a1b2c3d4e5f6a7b";
const WORK_DRIVE: &str = "b!AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdEfGhIjKlMnOpQrStUvWx";
const TOKEN: &str = "fake-access-token-1";

/// A fixture whose links point at the fake server.
fn page(fake: &FakeMicrosoft, name: &str) -> ResponseTemplate {
    json(
        200,
        &fixture(name).replace("__GRAPH__", &format!("{}/v1.0/", fake.server.uri())),
    )
}

/// Answers the first request of a listing (`$select`, `$top`, no token) at `graph_path`.
async fn on_start(fake: &FakeMicrosoft, graph_path: &str, answer: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/{graph_path}")))
        .and(query_param("$select", SELECT))
        .and(query_param("$top", "200"))
        .and(query_param_is_missing("token"))
        .and(query_param_is_missing("$skiptoken"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(answer)
        .mount(&fake.server)
        .await;
}

/// Answers a request at `graph_path` whose query has `key=value` (a link from a page).
async fn on_link(
    fake: &FakeMicrosoft,
    graph_path: &str,
    key: &str,
    value: &str,
    answer: ResponseTemplate,
) {
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/{graph_path}")))
        .and(query_param(key, value))
        .and(query_param("$select", SELECT))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(answer)
        .mount(&fake.server)
        .await;
}

fn drive(id: &str) -> DriveId {
    DriveId::new(id).unwrap()
}

fn id(text: &str) -> ItemId {
    ItemId::new(text).unwrap()
}

fn expect_page(answer: DeltaAnswer) -> DeltaPage {
    match answer {
        DeltaAnswer::Page(page) => page,
        DeltaAnswer::Resync(kind) => panic!("resync {kind:?}"),
        DeltaAnswer::LinkRefused(refusal) => panic!("the link was refused: {refusal:?}"),
    }
}

/// A link of `drive`'s delta on the fake server.
fn delta_link(fake: &FakeMicrosoft, drive: &str, token: &str) -> GraphLink {
    GraphLink::new(&format!(
        "{}/v1.0/drives/{drive}/root/delta?$select={SELECT}&token={token}",
        fake.server.uri()
    ))
    .unwrap()
}

/// Follows a delta sequence from `from` to its final link, as the state database will.
async fn whole_sequence(
    graph: &Graph,
    drive: &DriveId,
    from: Option<GraphLink>,
) -> (Vec<ItemChange>, GraphLink, usize) {
    let mut link = from;
    let mut items = Vec::new();
    for pages in 1..=100 {
        let from = link.as_ref().map_or(DeltaFrom::Start, DeltaFrom::Link);
        let page = expect_page(graph.delta_page(drive, from).await.unwrap());
        items.extend(page.items);
        match page.link {
            DeltaPageLink::Next(next) => link = Some(next),
            DeltaPageLink::Final(delta) => return (items, delta, pages),
        }
    }
    panic!("the sequence never ended");
}

fn present(items: &[ItemChange], wanted: &str) -> my_drive_onedrive::DriveItem {
    items
        .iter()
        .rev()
        .find_map(|item| match item {
            ItemChange::Present(item) if item.id.as_str() == wanted => Some(item.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{wanted} is not present"))
}

/// What the two pages of `delta-personal-page-*.json` hold.
fn check_personal_enumeration(items: &[ItemChange]) {
    assert_eq!(items.len(), 8);
    assert!(
        items
            .iter()
            .all(|item| matches!(item, ItemChange::Present(_)))
    );

    let root = present(items, "A1B2C3D4E5F6A7B!101");
    assert_eq!(root.kind, ItemKind::Root);
    assert_eq!(root.parent, None);
    assert_eq!(root.name.as_str(), "root");

    let documents = present(items, "A1B2C3D4E5F6A7B!102");
    assert_eq!(
        documents.kind,
        ItemKind::Folder {
            child_count: Some(3)
        }
    );
    let parent = documents.parent.unwrap();
    assert_eq!(parent.id, id("A1B2C3D4E5F6A7B!101"));
    // Delta never carries a path ("track items by id").
    assert_eq!(parent.path, None);

    let notes = present(items, "A1B2C3D4E5F6A7B!103");
    assert_eq!(
        notes.kind,
        ItemKind::File {
            hash: FileHash::Known(QuickXorHash::parse("pUSvEjZixhrgZktNQUV2OdJO1/E=").unwrap()),
            mime_type: Some("text/plain".to_owned()),
        }
    );
    assert_eq!(notes.size, Some(1210));
    assert_eq!(
        notes.modified,
        Timestamp::parse("2026-10-04T16:02:10Z"),
        "the file system time, not the service's"
    );
    assert_eq!(
        notes.last_modified,
        Timestamp::parse("2026-10-04T16:02:11.903Z")
    );
    assert!(notes.ctag.is_some());

    assert_eq!(
        present(items, "A1B2C3D4E5F6A7B!104").kind,
        ItemKind::Package {
            package_type: Some("oneNote".to_owned())
        }
    );
    let ItemKind::Shortcut(target) = present(items, "A1B2C3D4E5F6A7B!105").kind else {
        panic!("a shared folder added to the drive is a shortcut");
    };
    assert_eq!(target.kind, RemoteKind::Folder);
    assert_eq!(target.id, Some(id("F0E1D2C3B4A59687!2001")));
    assert!(
        target
            .drive_id
            .unwrap()
            .same_drive(&drive("f0e1d2c3b4a59687"))
    );

    let resume = present(items, "A1B2C3D4E5F6A7B!106");
    assert_eq!(resume.name.as_str(), "Résumé – 2026 ☃.docx");
    assert_eq!(
        present(items, "A1B2C3D4E5F6A7B!107").kind,
        ItemKind::File {
            hash: FileHash::Known(QuickXorHash::of(b"")),
            mime_type: Some("application/octet-stream".to_owned()),
        }
    );
}

#[tokio::test]
async fn a_personal_drive_is_enumerated_then_followed() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let personal = drive(PERSONAL_DRIVE);
    on_start(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        page(&fake, "delta-personal-page-1.json"),
    )
    .await;
    // Graph's next link names the drive its own way; it is followed as it is.
    on_link(
        &fake,
        "drives/A1B2C3D4E5F6A7B/root/delta",
        "token",
        "page-2",
        page(&fake, "delta-personal-page-2.json"),
    )
    .await;
    on_link(
        &fake,
        "drives/A1B2C3D4E5F6A7B/root/delta",
        "token",
        "delta-1",
        page(&fake, "delta-personal-changes.json"),
    )
    .await;

    let (items, delta, pages) = whole_sequence(&graph, &personal, None).await;
    assert_eq!(pages, 2);
    assert!(delta.as_str().ends_with("token=delta-1"));
    check_personal_enumeration(&items);

    // The changes since: a personal drive's deleted items keep their name and parent and
    // lose their size; an item listed twice keeps its last state.
    let changes = expect_page(
        graph
            .delta_page(&personal, DeltaFrom::Link(&delta))
            .await
            .unwrap(),
    );
    let DeltaPageLink::Final(next_delta) = &changes.link else {
        panic!("{:?}", changes.link);
    };
    assert!(next_delta.as_str().ends_with("token=delta-2"));
    let deleted: Vec<_> = changes
        .items
        .iter()
        .filter_map(|item| match item {
            ItemChange::Deleted(item) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(deleted.len(), 2);
    assert_eq!(deleted[0].id, id("A1B2C3D4E5F6A7B!103"));
    assert_eq!(deleted[0].name.as_ref().unwrap().as_str(), "Notes.txt");
    assert_eq!(
        deleted[0].parent.as_ref().unwrap().id,
        id("A1B2C3D4E5F6A7B!101")
    );
    assert!(matches!(deleted[0].kind, ItemKind::File { .. }));
    assert_eq!(
        present(&changes.items, "A1B2C3D4E5F6A7B!108").name.as_str(),
        "Old archive"
    );
    let moved = present(&changes.items, "A1B2C3D4E5F6A7B!106");
    assert_eq!(moved.parent.unwrap().id, id("A1B2C3D4E5F6A7B!108"));
    assert_eq!(
        moved.kind,
        ItemKind::File {
            hash: FileHash::Known(QuickXorHash::parse("LPsHFHGzZ3+zpYaTyYcrjEoW+bo=").unwrap()),
            mime_type: Some(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                    .to_owned()
            ),
        }
    );
    assert_eq!(
        changes
            .items
            .iter()
            .filter(|item| item.id() == &id("A1B2C3D4E5F6A7B!106"))
            .count(),
        2,
        "both entries are handed on, in Graph's order"
    );
}

#[tokio::test]
async fn a_work_drive_reports_deleted_items_without_names() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    let graph = Graph::new(session);
    let work = drive(WORK_DRIVE);
    on_start(
        &fake,
        &format!("drives/{WORK_DRIVE}/root/delta"),
        page(&fake, "delta-work-page-1.json"),
    )
    .await;
    on_link(
        &fake,
        &format!("drives/{WORK_DRIVE}/root/delta"),
        "token",
        "work-delta-1",
        page(&fake, "delta-work-changes.json"),
    )
    .await;

    let (items, delta, pages) = whole_sequence(&graph, &work, None).await;
    assert_eq!(pages, 1);
    assert_eq!(items.len(), 4);
    let root = present(&items, "01AAAAAAAAROOTAAAAAAAAAAAAAAAAAAAA");
    // A work drive's root names its drive in `parentReference`, and still has no parent.
    assert_eq!(root.kind, ItemKind::Root);
    assert_eq!(root.parent, None);
    let plan = present(&items, "01AAAAAAAAPLANAAAAAAAAAAAAAAAAAAAA");
    assert_eq!(plan.ctag, None, "work drives' delta leaves out cTag");
    assert_eq!(plan.last_modified, Timestamp::parse("2026-11-20T13:59:59Z"));
    let ItemKind::Shortcut(target) = present(&items, "01AAAAAAAASHORTCUTAAAAAAAAAAAAAAAA").kind
    else {
        panic!("a shortcut to a library is a shortcut");
    };
    assert_eq!(target.kind, RemoteKind::Folder);
    assert_ne!(target.drive_id, Some(work.clone()));

    let changes = expect_page(
        graph
            .delta_page(&work, DeltaFrom::Link(&delta))
            .await
            .unwrap(),
    );
    let deleted: Vec<_> = changes
        .items
        .iter()
        .filter_map(|item| match item {
            ItemChange::Deleted(item) => Some(item),
            _ => None,
        })
        .collect();
    assert_eq!(deleted.len(), 2);
    assert!(deleted.iter().all(|item| item.name.is_none()));
    assert_eq!(deleted[0].id, id("01AAAAAAAAPROJECTSAAAAAAAAAAAAAAAA"));
    assert!(matches!(deleted[0].kind, ItemKind::Folder { .. }));
    assert_eq!(
        deleted[1].parent.as_ref().unwrap().id,
        id("01AAAAAAAAPROJECTSAAAAAAAAAAAAAAAA")
    );
}

#[tokio::test]
async fn an_expired_delta_link_asks_for_a_resync_never_for_deletions() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let personal = drive(PERSONAL_DRIVE);
    for (token, answer, expected) in [
        (
            "apply",
            json(410, &fixture("delta-resync-apply.json")),
            ResyncKind::ApplyDifferences,
        ),
        (
            "upload",
            json(410, &fixture("delta-resync-upload.json")),
            ResyncKind::UploadDifferences,
        ),
        (
            "required",
            json(410, &fixture("delta-resync-required.json")),
            ResyncKind::Unspecified,
        ),
        ("bare", ResponseTemplate::new(410), ResyncKind::Unspecified),
    ] {
        on_link(
            &fake,
            &format!("drives/{PERSONAL_DRIVE}/root/delta"),
            "token",
            token,
            answer.insert_header(
                "Location",
                format!(
                    "{}/v1.0/drives/{PERSONAL_DRIVE}/root/delta?token=fresh",
                    fake.server.uri()
                ),
            ),
        )
        .await;
        let link = GraphLink::new(&format!(
            "{}/v1.0/drives/{PERSONAL_DRIVE}/root/delta?$select={SELECT}&token={token}",
            fake.server.uri()
        ))
        .unwrap();
        let answer = graph
            .delta_page(&personal, DeltaFrom::Link(&link))
            .await
            .unwrap();
        assert_eq!(answer, DeltaAnswer::Resync(expected), "{token}");
    }
}

#[tokio::test]
async fn throttled_pages_wait_and_are_asked_again() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/drives/{PERSONAL_DRIVE}/root/delta")))
        .respond_with(json(429, &fixture("graph-error-429.json")).insert_header("Retry-After", "0"))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&fake.server)
        .await;
    on_start(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        page(&fake, "delta-personal-page-1.json"),
    )
    .await;
    let page = expect_page(
        graph
            .delta_page(&drive(PERSONAL_DRIVE), DeltaFrom::Start)
            .await
            .unwrap(),
    );
    assert_eq!(page.items.len(), 5);
    assert_eq!(fake.server.received_requests().await.unwrap().len(), 3); // sign-in, 429, page
}

#[tokio::test]
async fn a_long_wait_is_the_callers_to_schedule() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    Mock::given(method("GET"))
        .and(path(format!("/v1.0/drives/{PERSONAL_DRIVE}/root/delta")))
        .respond_with(
            json(503, &fixture("graph-error-503.json")).insert_header("Retry-After", "3600"),
        )
        .mount(&fake.server)
        .await;
    let result = graph
        .delta_page(&drive(PERSONAL_DRIVE), DeltaFrom::Start)
        .await;
    assert!(
        matches!(result, Err(Error::Throttled { retry_after: Some(wait) }) if wait.as_secs() == 3600),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_rejected_token_is_refreshed_once() {
    let fake = FakeMicrosoft::start().await;
    let (session, rotations) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    fake.on_graph(
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        TOKEN,
        json(401, &fixture("graph-error-401.json")),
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
    fake.on_graph(
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        "fake-access-token-2",
        page(&fake, "delta-personal-page-1.json"),
    )
    .await;
    let page = expect_page(
        graph
            .delta_page(&drive(PERSONAL_DRIVE), DeltaFrom::Start)
            .await
            .unwrap(),
    );
    assert_eq!(page.items.len(), 5);
    assert_eq!(rotations.seen(), ["fake-refresh-token-2"]);
}

#[tokio::test]
async fn links_off_graph_are_refused_before_anything_is_sent() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let before = fake.server.received_requests().await.unwrap().len();
    let personal = drive(PERSONAL_DRIVE);
    for link in [
        "https://graph.microsoft.com/v1.0/drives/x/root/delta?token=1", // not this test's Graph
        "http://evil.example/v1.0/drives/x/root/delta",
        &format!("{}/beta/drives/x/root/delta", fake.server.uri()),
        &format!("{}/v1.0/drives/x/root/delta#x", fake.server.uri()),
    ] {
        let link = GraphLink::new(link).unwrap();
        let result = graph.delta_page(&personal, DeltaFrom::Link(&link)).await;
        assert!(
            matches!(result, Ok(DeltaAnswer::LinkRefused(LinkRefusal::Address))),
            "{result:?}"
        );
        let result = graph
            .children_page(&personal, ChildrenFrom::Link(&link))
            .await;
        assert!(
            matches!(result, Err(Error::InvalidResponse { .. })),
            "{result:?}"
        );
    }
    assert_eq!(fake.server.received_requests().await.unwrap().len(), before);

    // A page whose next link leaves Graph is refused whole.
    on_start(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        json(
            200,
            r#"{"value":[],"@odata.nextLink":"https://evil.example/v1.0/drives/x/root/delta?token=2"}"#,
        ),
    )
    .await;
    let result = graph.delta_page(&personal, DeltaFrom::Start).await;
    assert!(
        matches!(result, Err(Error::InvalidResponse { reason }) if reason.contains("Microsoft Graph")),
        "{result:?}"
    );
}

#[tokio::test]
async fn ids_are_escaped_into_one_path_segment() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    Mock::given(method("GET"))
        .respond_with(json(200, r#"{"value":[]}"#))
        .mount(&fake.server)
        .await;
    let hostile = drive("x/../../me?a#b:c%2F");
    let folder = id("..%2F..%2Fme");
    graph
        .children_page(&hostile, ChildrenFrom::Folder(&folder))
        .await
        .unwrap();
    graph
        .children_page(&hostile, ChildrenFrom::Root)
        .await
        .unwrap();
    let requests = fake.server.received_requests().await.unwrap();
    let paths: Vec<String> = requests
        .iter()
        .filter(|request| request.method == wiremock::http::Method::GET)
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        paths,
        [
            "/v1.0/drives/x%2F..%2F..%2Fme%3Fa%23b%3Ac%252F/items/..%252F..%252Fme/children",
            "/v1.0/drives/x%2F..%2F..%2Fme%3Fa%23b%3Ac%252F/root/children",
        ]
    );
}

#[tokio::test]
async fn children_are_listed_page_by_page() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let personal = drive(PERSONAL_DRIVE);
    let documents = id("A1B2C3D4E5F6A7B!102");
    on_start(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/items/A1B2C3D4E5F6A7B!102/children"),
        page(&fake, "children-personal-page-1.json"),
    )
    .await;
    on_link(
        &fake,
        "drives/A1B2C3D4E5F6A7B/items/A1B2C3D4E5F6A7B!102/children",
        "$skiptoken",
        "page-2",
        page(&fake, "children-personal-page-2.json"),
    )
    .await;
    let first = graph
        .children_page(&personal, ChildrenFrom::Folder(&documents))
        .await
        .unwrap();
    assert_eq!(first.items.len(), 2);
    assert_eq!(first.items[0].name.as_str(), "Archive");
    let parent = first.items[0].parent.as_ref().unwrap();
    assert_eq!(parent.id, documents);
    assert_eq!(parent.path.as_deref(), Some("/drive/root:/Documents"));
    let next = first.next.unwrap();
    let second = graph
        .children_page(&personal, ChildrenFrom::Link(&next))
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].name.as_str(), "Résumé – 2026 ☃.docx");
    assert_eq!(second.next, None);
}

#[tokio::test]
async fn a_work_drives_root_children() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Work).await;
    let graph = Graph::new(session);
    on_start(
        &fake,
        &format!("drives/{WORK_DRIVE}/root/children"),
        page(&fake, "children-work-root.json"),
    )
    .await;
    let page = graph
        .children_page(&drive(WORK_DRIVE), ChildrenFrom::Root)
        .await
        .unwrap();
    assert_eq!(page.next, None);
    assert_eq!(page.items.len(), 2);
    assert_eq!(
        page.items[0].ctag.as_deref(),
        Some("\"c:{11111111-AAAA-4AAA-8AAA-000000000002},0\"")
    );
    assert!(matches!(page.items[1].kind, ItemKind::Shortcut(_)));
}

#[tokio::test]
async fn pages_that_could_cost_a_file_are_refused_whole() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let personal = drive(PERSONAL_DRIVE);
    let delta_link = format!(
        r#""@odata.deltaLink":"{}/v1.0/drives/{PERSONAL_DRIVE}/root/delta?token=d""#,
        fake.server.uri()
    );
    for (token, body) in [
        (
            "bad-id",
            format!(r#"{{"value":[{{"id":"X 1","deleted":{{}}}}],{delta_link}}}"#),
        ),
        (
            "root-deleted",
            format!(r#"{{"value":[{{"id":"X!0","root":{{}},"deleted":{{}}}}],{delta_link}}}"#),
        ),
        (
            "two-roots",
            format!(
                r#"{{"value":[{{"id":"X!0","name":"root","root":{{}}}},{{"id":"X!9","name":"root","root":{{}}}}],{delta_link}}}"#
            ),
        ),
        ("no-link", r#"{"value":[]}"#.to_owned()),
        ("no-value", format!("{{{delta_link}}}")),
        ("not-json", "<html>".to_owned()),
        (
            "too-large",
            format!(
                r#"{{"value":[],"padding":"{}",{delta_link}}}"#,
                "x".repeat(PAGE_BODY_CAP)
            ),
        ),
    ] {
        on_link(
            &fake,
            &format!("drives/{PERSONAL_DRIVE}/root/delta"),
            "token",
            token,
            json(200, &body),
        )
        .await;
        let link = GraphLink::new(&format!(
            "{}/v1.0/drives/{PERSONAL_DRIVE}/root/delta?$select={SELECT}&token={token}",
            fake.server.uri()
        ))
        .unwrap();
        let result = graph.delta_page(&personal, DeltaFrom::Link(&link)).await;
        assert!(
            matches!(result, Err(Error::InvalidResponse { .. })),
            "{token}: {result:?}"
        );
    }
}

#[tokio::test]
async fn other_errors_are_graphs_with_their_details() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    fake.on_graph(
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        TOKEN,
        json(404, &fixture("graph-error-404-no-drive.json")),
    )
    .await;
    fake.on_graph(
        &format!("drives/{PERSONAL_DRIVE}/root/children"),
        TOKEN,
        json(403, &fixture("graph-error-403.json")),
    )
    .await;
    let personal = drive(PERSONAL_DRIVE);
    let Err(Error::Provider { details }) = graph.delta_page(&personal, DeltaFrom::Start).await
    else {
        panic!("a missing drive is Graph's error, never an empty drive");
    };
    assert_eq!(details.http_status, Some(404));
    let Err(Error::Provider { details }) = graph.children_page(&personal, ChildrenFrom::Root).await
    else {
        panic!();
    };
    assert_eq!(details.http_status, Some(403));
}

/// One item with a name or a parent no tree can hold does not stop the page: the others are
/// handed on, and it is too, with its id and what is wrong.
#[tokio::test]
async fn an_unusable_item_does_not_stop_the_others() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let items = r#"[
        {"id":"X!0","name":"root","root":{}},
        {"id":"X!1","name":"a/b","folder":{},"parentReference":{"id":"X!0"}},
        {"id":"X!2","name":"below","file":{},"parentReference":{"id":"X!1"}},
        {"id":"X!3","name":"lost","file":{}},
        {"id":"X!4","name":"good","file":{},"parentReference":{"id":"X!0"}},
        {"id":"X!5","deleted":{},"parentReference":{"id":"not an id"}},
        {"id":"X!6","name":"theirs","file":{},"parentReference":{"driveId":"ffffffffffffffff","id":"X!0"}}
    ]"#;
    let link = delta_link(&fake, PERSONAL_DRIVE, "d");
    on_start(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        json(
            200,
            &format!(
                r#"{{"value":{items},"@odata.deltaLink":"{}"}}"#,
                link.as_str()
            ),
        ),
    )
    .await;
    on_start(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/root/children"),
        json(200, &format!(r#"{{"value":{items}}}"#)),
    )
    .await;
    let personal = drive(PERSONAL_DRIVE);
    let page = expect_page(graph.delta_page(&personal, DeltaFrom::Start).await.unwrap());
    assert_eq!(page.items.len(), 7, "nothing is dropped");
    let unusable: Vec<_> = page
        .items
        .iter()
        .filter_map(|item| match item {
            ItemChange::Unusable(item) => Some((item.id.as_str(), item.reason)),
            _ => None,
        })
        .collect();
    let expected = [
        ("X!1", UnusableReason::Name),
        ("X!3", UnusableReason::NoParent),
        ("X!6", UnusableReason::OtherDrive),
    ];
    assert_eq!(unusable, expected);
    // The child of an unusable folder is an ordinary item; the state database holds it back.
    assert_eq!(present(&page.items, "X!2").parent.unwrap().id, id("X!1"));
    assert!(
        matches!(&page.items[5], ItemChange::Deleted(item) if item.parent.is_none()),
        "{:?}",
        page.items[5]
    );

    let children = graph
        .children_page(&personal, ChildrenFrom::Root)
        .await
        .unwrap();
    assert_eq!(children.items.len(), 3);
    let unusable: Vec<_> = children
        .unusable
        .iter()
        .map(|item| (item.id.as_str(), item.reason))
        .collect();
    assert_eq!(unusable, expected);
}

/// `400` and `404` say something about the link, not about the drive, unless the request was the
/// start of an enumeration.
#[tokio::test]
async fn a_link_graph_refuses_is_told_from_a_drive_that_is_gone() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let personal = drive(PERSONAL_DRIVE);
    let graph_path = format!("drives/{PERSONAL_DRIVE}/root/delta");
    let not_found = r#"{"error":{"code":"itemNotFound","message":"Item does not exist"}}"#;
    for (token, status) in [("not-found", 404), ("bad-request", 400)] {
        on_link(&fake, &graph_path, "token", token, json(status, not_found)).await;
        let link = delta_link(&fake, PERSONAL_DRIVE, token);
        match graph.delta_page(&personal, DeltaFrom::Link(&link)).await {
            Ok(DeltaAnswer::LinkRefused(LinkRefusal::Answered(details))) => {
                assert_eq!(details.http_status, Some(status));
                assert_eq!(details.code, "itemNotFound");
            }
            other => panic!("{other:?}"),
        }
    }
    // A resync code under the same status is still a resync.
    on_link(
        &fake,
        &graph_path,
        "token",
        "resync",
        json(400, r#"{"error":{"code":"resyncRequired"}}"#),
    )
    .await;
    let link = delta_link(&fake, PERSONAL_DRIVE, "resync");
    assert_eq!(
        graph
            .delta_page(&personal, DeltaFrom::Link(&link))
            .await
            .unwrap(),
        DeltaAnswer::Resync(ResyncKind::Unspecified)
    );
    // Any other refusal of a link is Graph's error, which asking again may change.
    on_link(
        &fake,
        &graph_path,
        "token",
        "denied",
        json(403, &fixture("graph-error-403.json")),
    )
    .await;
    let link = delta_link(&fake, PERSONAL_DRIVE, "denied");
    assert!(matches!(
        graph.delta_page(&personal, DeltaFrom::Link(&link)).await,
        Err(Error::Provider { .. })
    ));
    // From the start there is no link to blame, and nothing further back to start from: a resync
    // asked for there is an error too, or the caller would ask for the same again for ever.
    for (status, not_found) in [
        (400, not_found),
        (404, not_found),
        (410, r#"{"error":{"code":"itemNotFound"}}"#),
        (410, r#"{"error":{"code":"resyncRequired"}}"#),
        (400, r#"{"error":{"code":"resyncRequired"}}"#),
    ] {
        let fake = FakeMicrosoft::start().await;
        let (session, _) = fake.signed_in_session(Account::Personal).await;
        on_start(&fake, &graph_path, json(status, not_found)).await;
        let result = Graph::new(session)
            .delta_page(&personal, DeltaFrom::Start)
            .await;
        assert!(
            matches!(&result, Err(Error::Provider { details }) if details.http_status == Some(status)),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn a_page_that_names_itself_as_the_next_is_not_followed() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let personal = drive(PERSONAL_DRIVE);
    let link = delta_link(&fake, PERSONAL_DRIVE, "again");
    let body = format!(r#"{{"value":[],"@odata.nextLink":"{}"}}"#, link.as_str());
    on_link(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        "token",
        "again",
        json(200, &body),
    )
    .await;
    assert_eq!(
        graph
            .delta_page(&personal, DeltaFrom::Link(&link))
            .await
            .unwrap(),
        DeltaAnswer::LinkRefused(LinkRefusal::Loop)
    );
    assert!(matches!(
        graph
            .children_page(&personal, ChildrenFrom::Link(&link))
            .await,
        Err(Error::InvalidResponse { .. })
    ));
}

/// The status of an error counts whatever its body holds, even one too large to read.
#[tokio::test]
async fn an_oversized_error_body_does_not_hide_its_status() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let personal = drive(PERSONAL_DRIVE);
    let graph_path = format!("drives/{PERSONAL_DRIVE}/root/delta");
    let huge = |bytes: usize| {
        format!(
            r#"{{"error":{{"code":"fromTheBody","message":"{}"}}}}"#,
            "x".repeat(bytes)
        )
    };
    on_link(
        &fake,
        &graph_path,
        "token",
        "gone",
        json(410, &huge(PAGE_BODY_CAP)),
    )
    .await;
    let link = delta_link(&fake, PERSONAL_DRIVE, "gone");
    assert_eq!(
        graph
            .delta_page(&personal, DeltaFrom::Link(&link))
            .await
            .unwrap(),
        DeltaAnswer::Resync(ResyncKind::Unspecified)
    );
    // Over the 64 KiB an error is read to, nothing of the body is used.
    on_start(&fake, &graph_path, json(403, &huge(64 * 1024))).await;
    let result = graph.delta_page(&personal, DeltaFrom::Start).await;
    let Err(Error::Provider { details }) = result else {
        panic!("{result:?}");
    };
    assert_eq!(details.http_status, Some(403));
    assert_eq!(details.code, "http_403");
    assert_eq!(details.message, "");
}

/// A redirect is Graph's answer, not an address to go to: the access token stays with Graph.
#[tokio::test]
async fn a_redirect_to_another_host_is_not_followed() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let elsewhere = wiremock::MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(json(200, r#"{"value":[]}"#))
        .mount(&elsewhere)
        .await;
    let redirect = ResponseTemplate::new(302)
        .insert_header("Location", format!("{}/v1.0/x", elsewhere.uri()).as_str());
    for graph_path in ["root/delta", "root/children"] {
        on_start(
            &fake,
            &format!("drives/{PERSONAL_DRIVE}/{graph_path}"),
            redirect.clone(),
        )
        .await;
    }
    let personal = drive(PERSONAL_DRIVE);
    let result = graph.delta_page(&personal, DeltaFrom::Start).await;
    assert!(
        matches!(&result, Err(Error::Provider { details }) if details.http_status == Some(302)),
        "{result:?}"
    );
    let result = graph.children_page(&personal, ChildrenFrom::Root).await;
    assert!(matches!(result, Err(Error::Provider { .. })), "{result:?}");
    assert!(elsewhere.received_requests().await.unwrap().is_empty());
}

/// Nothing changed: an empty last page is an answer like any other. And what our requests do
/// not carry: no compressed answer is asked for (its size once unpacked would need a cap of its
/// own, ARCHITECTURE §5), and no optional behaviour.
#[tokio::test]
async fn an_empty_last_page_ends_the_sequence() {
    let fake = FakeMicrosoft::start().await;
    let (session, _) = fake.signed_in_session(Account::Personal).await;
    let graph = Graph::new(session);
    let next = delta_link(&fake, PERSONAL_DRIVE, "after");
    on_link(
        &fake,
        &format!("drives/{PERSONAL_DRIVE}/root/delta"),
        "token",
        "now",
        json(
            200,
            &format!(r#"{{"value":[],"@odata.deltaLink":"{}"}}"#, next.as_str()),
        ),
    )
    .await;
    let link = delta_link(&fake, PERSONAL_DRIVE, "now");
    let personal = drive(PERSONAL_DRIVE);
    let page = expect_page(
        graph
            .delta_page(&personal, DeltaFrom::Link(&link))
            .await
            .unwrap(),
    );
    assert_eq!(page.items, []);
    assert_eq!(page.link, DeltaPageLink::Final(next));
    expect_page(
        graph
            .delta_page_with_added_folders(&personal, DeltaFrom::Link(&link))
            .await
            .unwrap(),
    );
    let requests = fake.server.received_requests().await.unwrap();
    let mut asked = requests
        .iter()
        .filter(|request| request.method == wiremock::http::Method::GET);
    let plain = asked.next().unwrap();
    assert!(!plain.headers.contains_key("accept-encoding"));
    assert!(!plain.headers.contains_key("prefer"));
    let with_folders = asked.next().unwrap();
    assert_eq!(
        with_folders.headers.get("prefer").unwrap(),
        "Include-Feature=AddToOneDrive"
    );
}
