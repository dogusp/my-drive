//! `OneDrive`'s answers about one item, taken in as the daemon does it: `Graph::item` asks a fake
//! Microsoft server, and what it says is recorded. Graph writes the ids of personal drives in either
//! letter case, and what the two crates make of that has to agree.

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic is how a test fails"
)]

mod common;

use common::{apply, deleted, file, folder, id, last, root, store_in};
use my_drive_onedrive::{
    self as provider, AccountIdentity, AccountKind, BUILTIN_CLIENT_ID, DriveType, Graph,
    IdentityParts, ItemAnswer, OAuthClient, RefreshToken, Session, TestEndpoints,
};
use my_drive_state::{
    Answer, DeltaItem, Fate, ItemKind, Question, Relisting, RemoteEntry, UnusableItem,
    UnusableReason, fuzzing::check_tree,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const DRIVE: &str = "0a1b2c3d4e5f6a7b";
const ITEM: &str = "A1B2C3D4E5F6A7B!101";
const OLD: &str = "A1B2C3D4E5F6A7B!7";
const NEW: &str = "A1B2C3D4E5F6A7B!8";

fn json(status: u16, body: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_owned(), "application/json")
}

async fn on(server: &MockServer, verb: &str, at: String, answer: ResponseTemplate) {
    Mock::given(method(verb))
        .and(path(at))
        .respond_with(answer)
        .mount(server)
        .await;
}

/// What `Graph::item` makes of `body`, the server's answer for the item.
async fn ask(question: &Question, status: u16, body: &str) -> Result<ItemAnswer, provider::Error> {
    let server = MockServer::start().await;
    let token = r#"{"token_type":"Bearer","expires_in":3599,"access_token":"fake-access-token",
        "scope":"https://graph.microsoft.com/Files.ReadWrite.All https://graph.microsoft.com/User.Read"}"#;
    let login = "/common/oauth2/v2.0/token".to_owned();
    on(&server, "POST", login, json(200, token)).await;
    let drive = format!("/v1.0/drives/{DRIVE}");
    let root = r#"{"id":"A1B2C3D4E5F6A7B!100","name":"root","root":{},"folder":{}}"#;
    on(&server, "GET", format!("{drive}/root"), json(200, root)).await;
    let item = format!("{drive}/items/{}", question.id());
    on(&server, "GET", item, json(status, body)).await;
    let base = format!("{}/", server.uri());
    let endpoints = TestEndpoints {
        login: base.clone(),
        graph: base,
    };
    let identity = AccountIdentity::new(IdentityParts {
        kind: AccountKind::Personal,
        user_id: DRIVE.to_owned(),
        tenant_id: None,
        drive_id: DRIVE.to_owned(),
        drive_type: DriveType::Personal,
        email: "person@example.com".to_owned(),
        display_name: None,
        organisation: None,
    })
    .unwrap();
    let session = Session::from_refresh_token(
        OAuthClient::for_tests(BUILTIN_CLIENT_ID, endpoints).unwrap(),
        &BUILTIN_CLIENT_ID,
        RefreshToken::new("fake-refresh-token".to_owned()),
        &identity,
        |_: &RefreshToken| {},
    )
    .unwrap();
    Graph::new(session)
        .item(
            &provider::DriveId::new(DRIVE).unwrap(),
            &provider::ItemId::new(question.id().as_str()).unwrap(),
        )
        .await
}

/// The provider's answer in this crate's words, its id as Graph wrote it.
fn answer(answer: ItemAnswer) -> Answer {
    match answer {
        ItemAnswer::Present(item) => Answer::Item(DeltaItem::Present(RemoteEntry {
            id: id(item.id.as_str()),
            parent: item.parent.map(|parent| id(parent.id.as_str())),
            name: item.name.as_str().to_owned(),
            kind: match item.kind {
                provider::ItemKind::Folder { .. } => ItemKind::Folder,
                provider::ItemKind::File { .. } => ItemKind::File,
                _ => ItemKind::Unknown,
            },
            size: item.size,
            hash: None,
            etag: item.etag,
            ctag: item.ctag,
            modified_ms: item.modified.map(provider::Timestamp::unix_millis),
        })),
        ItemAnswer::Unusable(item) => Answer::Item(DeltaItem::Unusable(UnusableItem {
            id: id(item.id.as_str()),
            reason: UnusableReason::Name,
            name: item.name,
            parent: item.parent.map(|parent| id(parent.as_str())),
        })),
        ItemAnswer::Gone(_) => Answer::NotFound,
    }
}

#[tokio::test]
async fn an_answer_in_other_letters_closes_its_question() {
    let moved = r#"{"id":"a1b2c3d4e5f6a7b!101","name":"Report.pdf","size":3,"file":{},
        "parentReference":{"id":"a1b2c3d4e5f6a7b!8"}}"#;
    let missing = r#"{"error":{"code":"itemNotFound"}}"#;
    let in_the_bin = r#"{"id":"a1b2c3d4e5f6a7b!101","deleted":{}}"#;
    for (status, body) in [(200, moved), (404, missing), (200, in_the_bin)] {
        let dir = tempfile::tempdir().unwrap();
        let (mut store, drive) = store_in(dir.path());
        let items = vec![
            root(),
            folder(OLD, "root", "Old"),
            folder(NEW, "root", "New"),
            file(ITEM, OLD, "Report.pdf", 3),
        ];
        apply(&mut store, drive, &last(items, "d1"));
        let gone = deleted(&OLD.to_ascii_lowercase());
        apply(&mut store, drive, &last(vec![gone], "d2"));
        let questions = store
            .tree(drive)
            .settled(|tree| tree.questions(None, 10))
            .unwrap();
        let [question] = questions.as_slice() else {
            panic!("{questions:?}");
        };
        assert_eq!(question.id().as_str(), ITEM);
        let given = ask(question, status, body).await.unwrap();
        let answers = [(question.clone(), answer(given))];
        let answered = store.record_answers(drive, &answers).unwrap();
        assert_eq!((answered.refused, answered.outdated), (vec![], 0));
        assert_eq!(answered.relisting, Relisting::No);
        let fate = store
            .tree(drive)
            .settled(|tree| tree.fate(&id(ITEM)))
            .unwrap();
        match fate {
            Fate::Present(item) if body == moved => {
                // Written as it always was.
                assert_eq!(item.id.as_str(), ITEM);
                assert_eq!(item.parent.unwrap().as_str(), NEW);
            }
            Fate::Gone(_) if body != moved => {}
            other => panic!("{body}: {other:?}"),
        }
        check_tree(&store.tree(drive));
    }
}
