//! A small OneDrive that keeps its state: folders, files with versions, upload sessions, a
//! recycle bin. It does what Graph's pages say a write does, and it can lose any answer, before
//! or after the work was done, which `wiremock` cannot: a real connection is closed on the client.
//!
//! It panics (and the test fails) on requests that break Graph's rules or ours: a token sent to a
//! session's address (but SharePoint's own to SharePoint's), a part of the wrong length, a
//! permanent delete.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use my_drive_onedrive::{Graph, OAuthClient, QuickXorHash, RefreshToken, Session, TestEndpoints};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

use crate::common::{Account, TOKEN_PATH, token_fixture};

pub const DRIVE: &str = "0a1b2c3d4e5f6a7b";
/// A work drive: its id is not a personal one, and its sessions may be committed.
pub const WORK_DRIVE: &str = "b!fakeWorkDriveId-0123456789";
pub const ROOT: &str = "R!1";
/// The host the second address of [`FakeDrive::start_sharepoint`] stands for.
pub const SHAREPOINT_HOST: &str = "contoso-my.sharepoint.com";
const UNIT: usize = 320 * 1024;

/// What happens to one request instead of an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// None.
    Fine,
    /// The connection breaks before the server did anything.
    LostBefore,
    /// The server did it, and the connection breaks before the answer.
    LostAfter,
    /// The server did it, and a gateway answers with this status.
    FailedAfter(u16),
    /// The server answers with this status and did nothing.
    Refuse(u16),
    /// `504`, and the server makes the file only this many requests later.
    Late(usize),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub parent: String,
    pub name: String,
    /// `None` for a folder.
    pub content: Option<Vec<u8>>,
    pub modified: String,
    pub etag: u32,
    pub ctag: u32,
}

#[derive(Debug)]
struct Upload {
    /// The item it replaces, or where the new one goes.
    target: Result<String, (String, String)>,
    if_match: Option<String>,
    modified: Option<String>,
    /// `deferCommit`: the file waits for an empty `POST`.
    defers: bool,
    received: Vec<u8>,
    total: Option<usize>,
}

/// A change somebody else makes just before the request with this number is handled.
#[derive(Clone, Debug)]
pub enum Elsewhere {
    Write(String, Vec<u8>),
    Create(String, String, Vec<u8>),
    Rename(String, String),
}

#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub if_match: Option<String>,
    pub body: Vec<u8>,
}

#[derive(Debug, Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each one is a way a server may behave"
)]
pub struct State {
    pub items: BTreeMap<String, Item>,
    pub recycled: Vec<(String, Item)>,
    /// Every content that was replaced, in order: the version history.
    pub replaced: Vec<Vec<u8>>,
    /// Every content the drive ever showed.
    pub shown: Vec<Vec<u8>>,
    uploads: BTreeMap<String, Upload>,
    pub faults: VecDeque<Fault>,
    pub elsewhere: BTreeMap<usize, Elsewhere>,
    /// Requests after which the client's process dies.
    pub crashes: Vec<usize>,
    pub seen: Vec<Seen>,
    next_id: u32,
    /// The drive's id.
    pub drive: String,
    /// A session whose file is made once this many requests have come.
    late: Option<(usize, String)>,
    /// The number of the request before which the change elsewhere was made.
    pub changed_at: Option<usize>,
    /// Whether the last part checks `If-Match` too, which Graph does not document.
    pub checks_at_the_end: bool,
    /// A name the server mistakes, and what it makes of it.
    pub mistaken: Option<(String, String)>,
    /// The server changes what it stores.
    pub alters: bool,
    /// Session addresses do not open without a token.
    pub closed_sessions: bool,
    /// Answers leave out the parent and the hash.
    pub terse: bool,
    /// No answer has a hash, as Graph allows itself ("if available").
    pub hashless: bool,
    /// Only the answers of uploads are terse.
    pub terse_uploads: bool,
    /// Parts of files, and renames, hang until this is off again.
    pub holds_parts: bool,
    /// The most bytes a session takes of one part (it then asks for the rest).
    pub takes: Option<usize>,
    /// Where sessions are said to be, instead of here.
    pub session_host: Option<String>,
    /// What follows a session's address, `?tempauth=…` before 1 April 2027.
    pub session_query: String,
    /// `SharePoint` takes `tempauth` for what it was: a session opens by itself.
    pub honours_tempauth: bool,
    /// The `Authorization` of every request to `SharePoint`.
    pub authorized: Vec<Option<String>>,
    /// The tokens `SharePoint` takes: every one it gave, unless a test takes some away.
    pub good_tokens: Vec<String>,
    /// The scope and the refresh token of every request for tokens, of a drive with `SharePoint`.
    pub tokens_asked: Vec<(String, String)>,
    /// How the next requests for a `SharePoint` token are refused, and all for Graph.
    pub sharepoint_refusals: VecDeque<Answer>,
    pub graph_refusal: Option<Answer>,
    /// The refresh tokens the session handed over.
    pub rotated: Vec<String>,
}

pub struct FakeDrive {
    pub state: Arc<Mutex<State>>,
    pub graph: Graph,
    pub crashed: Arc<Notify>,
}

pub type Answer = (u16, Value);

fn error(status: u16, code: &str) -> Answer {
    (
        status,
        json!({ "error": { "code": code, "message": "a message" } }),
    )
}

impl State {
    fn new_id(&mut self) -> String {
        self.next_id += 1;
        format!("N!{}", self.next_id)
    }

    pub fn add(&mut self, id: &str, parent: &str, name: &str, content: Option<&[u8]>) {
        self.items.insert(
            id.to_owned(),
            Item {
                parent: parent.to_owned(),
                name: name.to_owned(),
                content: content.map(<[u8]>::to_vec),
                modified: "2026-01-01T00:00:00Z".to_owned(),
                etag: 1,
                ctag: 1,
            },
        );
        self.shown.extend(content.map(<[u8]>::to_vec));
    }

    pub fn find(&self, parent: &str, name: &str) -> Option<String> {
        let wanted = name.to_lowercase();
        self.items
            .iter()
            .find(|(_, item)| item.parent == parent && item.name.to_lowercase() == wanted)
            .map(|(id, _)| id.clone())
    }

    fn write(&mut self, id: &str, content: Vec<u8>) {
        let item = self.items.get_mut(id).unwrap();
        self.shown.push(content.clone());
        self.replaced.extend(item.content.replace(content));
        item.etag += 1;
        item.ctag += 1;
    }

    pub fn write_elsewhere(&mut self, id: &str, content: &[u8]) {
        self.write(id, content.to_vec());
    }

    pub fn etag(&self, id: &str) -> String {
        format!("\"{id},{}\"", self.items[id].etag)
    }

    pub fn ctag(&self, id: &str) -> String {
        format!("\"c:{id},{}\"", self.items[id].ctag)
    }

    fn matches(&self, id: &str, tag: Option<&str>) -> bool {
        tag.is_none_or(|tag| tag == self.etag(id) || tag == self.ctag(id))
    }

    fn describe(&self, id: &str) -> Value {
        let item = &self.items[id];
        let mut value = json!({
            "id": id, "name": item.name, "eTag": self.etag(id),
            "fileSystemInfo": { "lastModifiedDateTime": item.modified },
        });
        if id == ROOT {
            value["root"] = json!({});
        }
        if !self.terse {
            value["parentReference"] = json!({ "id": item.parent, "driveId": self.drive });
        }
        match &item.content {
            None => value["folder"] = json!({ "childCount": 0 }),
            Some(content) => {
                value["size"] = json!(content.len());
                value["cTag"] = json!(self.ctag(id));
                value["file"] = if self.terse || self.hashless {
                    json!({})
                } else {
                    json!({ "hashes": { "quickXorHash": QuickXorHash::of(content).to_string() } })
                };
            }
        }
        value
    }

    /// Creates an item, unless the name is taken.
    fn create(
        &mut self,
        parent: &str,
        name: &str,
        content: Option<Vec<u8>>,
    ) -> Result<String, Answer> {
        if !self.items.contains_key(parent) {
            return Err(error(404, "itemNotFound"));
        }
        if self.find(parent, name).is_some() {
            return Err(error(409, "nameAlreadyExists"));
        }
        let name = match &self.mistaken {
            Some((wrong, made)) if wrong == name => made.clone(),
            _ => name.to_owned(),
        };
        let content = content.map(|mut content| {
            if self.alters {
                content.extend_from_slice(b"<properties>");
            }
            content
        });
        let id = self.new_id();
        self.add(&id, parent, &name, content.as_deref());
        Ok(id)
    }

    fn elsewhere(&mut self) {
        let change = self.elsewhere.remove(&self.seen.len());
        if change.is_some() {
            self.changed_at = Some(self.seen.len());
        }
        match change {
            None => {}
            Some(Elsewhere::Write(id, content)) => {
                if self.items.contains_key(&id) {
                    self.write(&id, content);
                }
            }
            Some(Elsewhere::Create(parent, name, content)) => {
                if self.find(&parent, &name).is_none() {
                    let id = self.new_id();
                    self.add(&id, &parent, &name, Some(&content));
                }
            }
            Some(Elsewhere::Rename(id, name)) => {
                if let Some(item) = self.items.get_mut(&id) {
                    item.name = name;
                    item.etag += 1;
                }
            }
        }
    }

    #[allow(clippy::too_many_lines, reason = "one arm per request Graph knows")]
    fn graph(&mut self, request: &Request, base: &str) -> Answer {
        let prefix = format!("/v1.0/drives/{}/", self.drive);
        let rest = request
            .path
            .strip_prefix(&prefix)
            .expect("a path of the drive");
        let method = request.method.as_str();
        let body: Value = serde_json::from_slice(&request.body).unwrap_or_default();
        let if_match = request.header("if-match");
        if rest == "root" {
            return (200, self.describe(ROOT));
        }
        let rest = rest.strip_prefix("items/").expect("an item");
        assert!(!rest.contains("permanentDelete"), "a permanent delete");
        if let Some((parent, below)) = rest.split_once(":/") {
            let (parent, below) = (decode(parent), below.to_owned());
            let (name, action) = below.split_once(":/").unwrap_or((&below, ""));
            let name = decode(name);
            return match (method, action) {
                ("GET", "") => match self.find(&parent, &name) {
                    Some(id) => (200, self.describe(&id)),
                    None => error(404, "itemNotFound"),
                },
                ("PUT", "content") => {
                    assert_eq!(request.query, "@microsoft.graph.conflictBehavior=fail");
                    match self.create(&parent, &name, Some(request.body.clone())) {
                        Ok(id) => (201, self.describe(&id)),
                        Err(answer) => answer,
                    }
                }
                ("POST", "createUploadSession") => {
                    assert_eq!(body["item"]["@microsoft.graph.conflictBehavior"], "fail");
                    if !self.items.contains_key(&parent) {
                        return error(404, "itemNotFound");
                    }
                    if self.find(&parent, &name).is_some() {
                        return error(409, "nameAlreadyExists");
                    }
                    self.open(Err((parent, name)), None, &body, base)
                }
                other => panic!("{other:?}"),
            };
        }
        let (id, action) = rest.split_once('/').unwrap_or((rest, ""));
        let id = decode(id);
        if !self.items.contains_key(&id) {
            return error(404, "itemNotFound");
        }
        match (method, action) {
            ("GET", "") => (200, self.describe(&id)),
            ("GET", "children") => {
                let children: Vec<Value> = (self.items.iter())
                    .filter(|(_, item)| item.parent == id)
                    .map(|(id, _)| self.describe(id))
                    .collect();
                (200, json!({ "value": children }))
            }
            ("POST", "children") => {
                assert_eq!(body["@microsoft.graph.conflictBehavior"], "fail");
                assert!(body["folder"].is_object());
                match self.create(&id, body["name"].as_str().unwrap(), None) {
                    Ok(id) => (201, self.describe(&id)),
                    Err(answer) => answer,
                }
            }
            // Everything below changes an item: never without the version it is about.
            (_, _) if if_match.is_none() => panic!("a blind {method} {action}"),
            // Graph does not document that this one looks at the condition.
            ("PUT", "content") if !self.checks_at_the_end => {
                self.write(&id, request.body.clone());
                (200, self.describe(&id))
            }
            (_, _) if !self.matches(&id, if_match.as_deref()) => error(412, "resourceModified"),
            ("PATCH", "") => {
                let item = &self.items[&id];
                let name = body["name"].as_str().unwrap_or(&item.name).to_owned();
                let parent = body["parentReference"]["id"]
                    .as_str()
                    .unwrap_or(&item.parent);
                let parent = parent.to_owned();
                if !self.items.contains_key(&parent) {
                    return error(404, "itemNotFound");
                }
                if self.find(&parent, &name).is_some_and(|other| other != id) {
                    return error(409, "nameAlreadyExists");
                }
                let item = self.items.get_mut(&id).unwrap();
                (item.name, item.parent) = (name, parent);
                if let Some(time) = body["fileSystemInfo"]["lastModifiedDateTime"].as_str() {
                    time.clone_into(&mut item.modified);
                }
                item.etag += 1;
                (200, self.describe(&id))
            }
            ("DELETE", "") => {
                let item = self.items.remove(&id).unwrap();
                self.recycled.push((id, item));
                (204, Value::Null)
            }
            ("PUT", "content") => {
                self.write(&id, request.body.clone());
                (200, self.describe(&id))
            }
            ("POST", "createUploadSession") => {
                assert_eq!(body["item"]["@microsoft.graph.conflictBehavior"], "replace");
                self.open(Ok(id), if_match, &body, base)
            }
            other => panic!("{other:?}"),
        }
    }

    fn open(
        &mut self,
        target: Result<String, (String, String)>,
        if_match: Option<String>,
        body: &Value,
        base: &str,
    ) -> Answer {
        let key = self.new_id().replace('!', "-SECRET-");
        let time = &body["item"]["fileSystemInfo"]["lastModifiedDateTime"];
        self.uploads.insert(
            key.clone(),
            Upload {
                target,
                if_match,
                modified: time.as_str().map(str::to_owned),
                defers: body["deferCommit"] == true,
                received: Vec::new(),
                total: None,
            },
        );
        let base = self.session_host.as_deref().unwrap_or(base);
        let answer = json!({
            "uploadUrl": format!("{base}/up/{key}{}", self.session_query),
            "expirationDateTime": "2026-12-29T09:21:55.523Z",
        });
        (200, answer)
    }

    pub fn expire_sessions(&mut self) {
        self.uploads.clear();
    }

    pub fn open_sessions(&self) -> usize {
        self.uploads.len()
    }

    /// The answer to a request for tokens of a drive with `SharePoint`.
    fn tokens(&mut self, request: &Request, graph: &str) -> Answer {
        let form: BTreeMap<String, String> = url::form_urlencoded::parse(&request.body)
            .into_owned()
            .collect();
        assert_eq!(form["grant_type"], "refresh_token");
        assert!(!form.contains_key("client_secret"));
        let number = self.tokens_asked.len() + 1;
        let scope = form["scope"].clone();
        let used = form["refresh_token"].clone();
        self.tokens_asked.push((scope.clone(), used));
        let mut answer: Value = serde_json::from_str(graph).unwrap();
        answer["refresh_token"] = json!(format!("fake-refresh-token-{number}"));
        if !scope.contains("sharepoint.com") {
            return self.graph_refusal.clone().unwrap_or((200, answer));
        }
        if let Some(refusal) = self.sharepoint_refusals.pop_front() {
            return refusal;
        }
        let token = format!("fake-sharepoint-token-{number}");
        self.good_tokens.push(token.clone());
        answer["access_token"] = json!(token);
        answer["scope"] = json!(format!("https://{SHAREPOINT_HOST}/MyFiles.Write"));
        (200, answer)
    }

    fn sharepoint(&mut self, request: &Request) -> Answer {
        let authorization = request.header("authorization");
        self.authorized.push(authorization.clone());
        let itself = self.honours_tempauth && request.query.contains("tempauth=");
        let opens = match authorization {
            // Graph's page: a token to an address that opens by itself may be a `401`.
            Some(token) => {
                !itself && (self.good_tokens.iter()).any(|good| token == format!("Bearer {good}"))
            }
            None => itself,
        };
        if opens {
            self.session(request)
        } else {
            error(401, "unauthenticated")
        }
    }

    fn session(&mut self, request: &Request) -> Answer {
        let key = request.path.strip_prefix("/up/").unwrap().to_owned();
        if self.closed_sessions {
            return error(401, "unauthenticated");
        }
        let most = self.takes;
        let Some(upload) = self.uploads.get_mut(&key) else {
            return error(404, "itemNotFound");
        };
        let wanting = |upload: &Upload| {
            let ranges = match upload.total {
                Some(total) if total == upload.received.len() => json!([]),
                _ => json!([format!("{}-", upload.received.len())]),
            };
            json!({ "expirationDateTime": "2026-12-30T09:21:55.523Z", "nextExpectedRanges": ranges })
        };
        match request.method.as_str() {
            "GET" => (200, wanting(upload)),
            "DELETE" => {
                self.uploads.remove(&key);
                (204, Value::Null)
            }
            "PUT" => {
                let range = request.header("content-range").unwrap();
                let (range, total) = range
                    .strip_prefix("bytes ")
                    .unwrap()
                    .split_once('/')
                    .unwrap();
                let (first, last) = range.split_once('-').unwrap();
                let numbers = [first, last, total].map(|text| text.parse::<usize>().unwrap());
                let [first, last, total] = numbers;
                assert_eq!(last + 1 - first, request.body.len(), "a part's length");
                assert!(last + 1 == total || request.body.len().is_multiple_of(UNIT));
                assert_eq!(*upload.total.get_or_insert(total), total);
                if first != upload.received.len() {
                    return error(416, "invalidRange");
                }
                let taken = most.unwrap_or(usize::MAX).min(request.body.len());
                upload.received.extend_from_slice(&request.body[..taken]);
                if upload.received.len() < total {
                    return (202, wanting(upload));
                }
                if upload.defers {
                    return (202, wanting(upload));
                }
                self.commit(&key)
            }
            "POST" => {
                assert!(upload.defers, "a commit nobody deferred");
                assert_eq!(request.header("content-length").as_deref(), Some("0"));
                if upload.total != Some(upload.received.len()) {
                    return error(400, "invalidRequest");
                }
                self.commit(&key)
            }
            other => panic!("{other}"),
        }
    }

    fn commit(&mut self, key: &str) -> Answer {
        let upload = &self.uploads[key];
        let (content, modified) = (upload.received.clone(), upload.modified.clone());
        let id = match upload.target.clone() {
            Ok(id) => {
                let tag = upload.if_match.clone();
                if !self.items.contains_key(&id) {
                    return error(404, "itemNotFound");
                }
                if self.checks_at_the_end && !self.matches(&id, tag.as_deref()) {
                    return error(412, "resourceModified");
                }
                self.write(&id, content);
                id
            }
            Err((parent, name)) => match self.create(&parent, &name, Some(content)) {
                Ok(id) => id,
                Err(answer) => return answer,
            },
        };
        if let Some(modified) = modified {
            self.items.get_mut(&id).unwrap().modified = modified;
        }
        self.uploads.remove(key);
        let terse = self.terse;
        self.terse = terse || self.terse_uploads;
        let answer = self.describe(&id);
        self.terse = terse;
        (201, answer)
    }
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    }

    async fn read(stream: &mut TcpStream) -> Option<Self> {
        let mut head = Vec::new();
        let mut buffer = vec![0; 64 * 1024];
        let end = loop {
            let count = stream.read(&mut buffer).await.ok()?;
            if count == 0 {
                return None;
            }
            head.extend_from_slice(&buffer[..count]);
            if let Some(end) = head.windows(4).position(|four| four == b"\r\n\r\n") {
                break end;
            }
        };
        let mut body = head.split_off(end + 4);
        let head = String::from_utf8(head).unwrap();
        let mut lines = head.trim_end().split("\r\n");
        let mut first = lines.next().unwrap().split(' ');
        let method = first.next().unwrap().to_owned();
        let target = first.next().unwrap();
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let headers: Vec<(String, String)> = lines
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.to_ascii_lowercase(), value.trim().to_owned()))
            .collect();
        let mut request = Self {
            method,
            path: path.to_owned(),
            query: query.to_owned(),
            headers,
            body: Vec::new(),
        };
        let length = request
            .header("content-length")
            .map_or(0, |length| length.parse().unwrap());
        while body.len() < length {
            let count = stream.read(&mut buffer).await.ok()?;
            if count == 0 {
                return None;
            }
            body.extend_from_slice(&buffer[..count]);
        }
        request.body = body;
        Some(request)
    }
}

/// Undoes percent-encoding.
fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut decoded = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            decoded.push(u8::from_str_radix(&text[at + 1..at + 3], 16).unwrap());
            at += 3;
        } else {
            decoded.push(bytes[at]);
            at += 1;
        }
    }
    String::from_utf8(decoded).unwrap()
}

impl FakeDrive {
    pub async fn start() -> Self {
        Self::start_with(DRIVE).await
    }

    /// A work drive whose sessions are on `SharePoint`, with addresses that do not open by
    /// themselves.
    #[allow(dead_code, reason = "not every test program has SharePoint")]
    pub async fn start_sharepoint() -> Self {
        Self::start_as(WORK_DRIVE, Account::Work, true).await
    }

    pub async fn start_with(drive: &str) -> Self {
        Self::start_as(drive, Account::Personal, false).await
    }

    pub async fn start_as(drive: &str, account: Account, with_sharepoint: bool) -> Self {
        let mut state = State {
            drive: drive.to_owned(),
            checks_at_the_end: true,
            ..State::default()
        };
        state.add(ROOT, "", "root", None);
        let state = Arc::new(Mutex::new(state));
        let crashed = Arc::new(Notify::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let endpoints = TestEndpoints {
            login: format!("{base}/"),
            graph: format!("{base}/"),
        };
        let client = my_drive_onedrive::BUILTIN_CLIENT_ID;
        let sharepoint = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let oauth = if with_sharepoint {
            let address = format!("http://{}", sharepoint.local_addr().unwrap());
            state.lock().unwrap().session_host = Some(address.clone());
            let address = format!("{address}/");
            OAuthClient::for_tests_with_sharepoint(client, endpoints, &address, SHAREPOINT_HOST)
        } else {
            OAuthClient::for_tests(client, endpoints)
        }
        .unwrap();
        let tokens = token_fixture("token-refreshed.json", oauth.client_id(), account);
        for (listener, place) in [(listener, Place::Graph), (sharepoint, Place::SharePoint)] {
            let server = (Arc::clone(&state), Arc::clone(&crashed));
            let (base, tokens) = (base.clone(), tokens.clone());
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (state, crashed) = (Arc::clone(&server.0), Arc::clone(&server.1));
                    let (base, tokens) = (base.clone(), tokens.clone());
                    tokio::spawn(serve(stream, state, crashed, base, tokens, place));
                }
            });
        }
        let client_id = *oauth.client_id();
        let rotated = Arc::clone(&state);
        let on_rotate = move |token: &RefreshToken| {
            let token = token.expose_secret().to_owned();
            rotated.lock().unwrap().rotated.push(token);
        };
        let session = Session::from_refresh_token(
            oauth,
            &client_id,
            RefreshToken::new("fake-refresh-token".to_owned()),
            &account.identity(),
            on_rotate,
        )
        .unwrap();
        Self {
            state,
            graph: Graph::new(session),
            crashed,
        }
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("the fake drive panicked")
    }
}

/// Which of the two addresses a request came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Graph,
    SharePoint,
}

async fn serve(
    mut stream: TcpStream,
    state: Arc<Mutex<State>>,
    crashed: Arc<Notify>,
    base: String,
    tokens: String,
    place: Place,
) {
    let Some(request) = Request::read(&mut stream).await else {
        return;
    };
    if request.path == TOKEN_PATH {
        assert!(place == Place::Graph, "a refresh token to SharePoint");
        let answer = {
            let mut state = state.lock().unwrap();
            state.tokens(&request, &tokens)
        };
        respond(&mut stream, answer.0, &answer.1.to_string()).await;
        return;
    }
    while request.method == "PATCH" || request.method == "PUT" && request.path.starts_with("/up/") {
        if !state.lock().unwrap().holds_parts {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let (answer, crash) = {
        let mut state = state.lock().unwrap();
        state.elsewhere();
        let requests = state.seen.len();
        if let Some((_, key)) = state.late.take_if(|(due, _)| *due <= requests) {
            state.commit(&key);
        }
        state.seen.push(Seen {
            method: request.method.clone(),
            path: request.path.clone(),
            if_match: request.header("if-match"),
            body: request.body.clone(),
        });
        let fault = state.faults.pop_front().unwrap_or(Fault::Fine);
        if let Fault::Late(after) = fault {
            let key = request
                .path
                .strip_prefix("/up/")
                .expect("a part")
                .to_owned();
            let due = state.seen.len() + after;
            state.late = Some((due, key.clone()));
            let upload = state.uploads.get_mut(&key).unwrap();
            upload.received.extend_from_slice(&request.body);
            upload.total = Some(upload.received.len());
        }
        let mut handle = || {
            if place == Place::SharePoint {
                state.sharepoint(&request)
            } else if request.path.starts_with("/up/") {
                assert_eq!(
                    request.header("authorization"),
                    None,
                    "a token to a session"
                );
                state.session(&request)
            } else {
                state.graph(&request, &base)
            }
        };
        let answer = match fault {
            Fault::Fine => Some(handle()),
            Fault::LostBefore => None,
            Fault::LostAfter => {
                handle();
                None
            }
            Fault::FailedAfter(status) => {
                handle();
                Some(error(status, "generalException"))
            }
            Fault::Refuse(status) => Some(error(status, "aRefusal")),
            Fault::Late(_) => Some(error(504, "generalException")),
        };
        let number = state.seen.len();
        (answer, state.crashes.contains(&number))
    };
    if crash {
        crashed.notify_one();
        // The client is gone before it reads an answer.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    if let Some((status, body)) = answer {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        respond(&mut stream, status, &body).await;
    }
}

async fn respond(stream: &mut TcpStream, status: u16, body: &str) {
    let retry = if status == 429 || status == 503 {
        "Retry-After: 0\r\n"
    } else if status == 307 {
        // Nothing here answers to it: whoever follows makes the fake panic.
        "Location: /elsewhere\r\n"
    } else {
        ""
    };
    let answer = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{retry}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    // The client may have gone.
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
}
