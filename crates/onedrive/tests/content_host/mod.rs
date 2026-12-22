//! A fake Graph and content host for the downloads: a small HTTP/1.1 server of its own, because
//! it has to do what no HTTP library lets a server do (stop in the middle of a body, announce a
//! wrong length, stall). It checks on every request that the access token goes to Graph alone.

#![allow(
    unreachable_pub,
    missing_docs,
    clippy::cast_possible_truncation,
    reason = "test helpers, and test files are small"
)]

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::future::pending;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use my_drive_onedrive::{
    BUILTIN_CLIENT_ID, DownloadError, Downloaded, DriveId, FileHash, FileVersion, Graph, ItemId,
    OAuthClient, Partial, QuickXorHash, RemoteFile, Session, TestEndpoints,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use wiremock::MockServer;

use crate::common::{Account, FakeMicrosoft, fixture};

const DRIVE: &str = "0a1b2c3d4e5f6a7b";
const ITEM: &str = "A1B2C3D4E5F6A7B!101";
pub const SECRET: &str = "SECRETADDRESS";

/// What the fake host does with one request.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// The content or the range asked for, as it should.
    Serve,
    /// As `Serve`, breaking off after this many bytes of the body.
    Cut(usize),
    /// As `Serve`, silent for ever after this many bytes.
    Stall(usize),
    /// The whole content whatever was asked for, breaking off after this many bytes.
    IgnoreRange(usize),
    /// Without a `Content-Length`; the connection's end is the body's, after this many bytes.
    NoLength(usize),
    /// Without a `Content-Length`, with bytes after the content.
    Longer,
    /// A range that begins this many bytes later than asked for.
    ShiftedRange(u64),
    /// As `ShiftedRange`, without a `Content-Length` to give it away.
    ShiftedRangeNoLength(u64),
    /// As `Serve`, a byte at a time with this many milliseconds between them.
    Trickle(u64),
    /// As `Serve`, called a range although nobody asked for one.
    Unasked,
    /// A range answer without a `Content-Range`.
    NoContentRange,
    /// No answer at all.
    Hang,
    /// A status, with extra header lines.
    Status(u16, &'static str),
    /// The other content takes this one's place, on Graph too, before `Serve`.
    Change,
    /// As `Serve`, one byte of the body flipped.
    Corrupt,
    /// As `Serve`, compressed by its headers.
    Encoded,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HashGiven {
    Right,
    Missing,
    Malformed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tag {
    Strong,
    Weak,
    None,
}

/// An answer of Graph's: status, extra header lines, body.
#[derive(Clone)]
pub struct Canned(pub u16, pub String, pub String);

pub fn canned(status: u16, body: &str) -> Canned {
    Canned(status, String::new(), body.to_owned())
}

pub struct World {
    pub content: Vec<u8>,
    pub next: Option<Vec<u8>>,
    /// The version number: in the tags of Graph and the host.
    pub version: u32,
    pub acts: VecDeque<Act>,
    pub hash: HashGiven,
    pub tag: Tag,
    /// Whether Graph gives the content itself, as from April 2027.
    pub direct: bool,
    /// The size and hash Graph describes, when they are not the content's.
    pub described: Option<(usize, QuickXorHash)>,
    /// The content's type, when the host says one.
    pub mime: Option<&'static str>,
    pub name: &'static str,
    /// When the file last changed, by the item, and Graph's `Date` with it: both far from this
    /// machine's clock, which has no say.
    pub modified: Option<&'static str>,
    pub date: Option<&'static str>,
    /// How long Graph takes to answer for the item.
    pub item_delay: Duration,
    /// Answers Graph gives instead of its own: for the item, and for its content.
    pub item: Option<Canned>,
    pub answers: VecDeque<Canned>,
    /// The heads, in lower case, of the requests answered with content.
    pub seen: Vec<String>,
    /// The heads of the requests for `/content`.
    pub contents: Vec<String>,
    pub items: usize,
}

impl World {
    /// The size and hash Graph gives.
    fn description(&self) -> (usize, QuickXorHash) {
        self.described
            .unwrap_or_else(|| (self.content.len(), QuickXorHash::of(&self.content)))
    }

    pub fn version(&self) -> FileVersion {
        let (size, hash) = self.description();
        FileVersion {
            size: Some(size as u64),
            hash: match self.hash {
                HashGiven::Right => FileHash::Known(hash),
                HashGiven::Missing => FileHash::Missing,
                HashGiven::Malformed => FileHash::Malformed,
            },
            etag: Some(format!("\"e{}\"", self.version)),
            ctag: Some(format!("\"c{}\"", self.version)),
        }
    }

    pub fn item_json(&self) -> String {
        let (size, hash) = self.description();
        let hashes = match self.hash {
            HashGiven::Right => format!(r#"{{"quickXorHash":"{hash}"}}"#),
            HashGiven::Missing => "{}".to_owned(),
            HashGiven::Malformed => r#"{"quickXorHash":"nonsense"}"#.to_owned(),
        };
        let modified = self.modified.map_or_else(String::new, |time| {
            format!(r#""lastModifiedDateTime":"{time}","#)
        });
        format!(
            r#"{{"id":"{ITEM}","name":"{}",{modified}"size":{size},"eTag":"\"e{v}\"","cTag":"\"c{v}\"","parentReference":{{"id":"p"}},"file":{{"hashes":{hashes}}}}}"#,
            self.name,
            v = self.version,
        )
    }
}

pub struct Setup {
    pub world: Arc<Mutex<World>>,
    pub session: Session,
    pub graph: Graph,
    pub fake: FakeMicrosoft,
}

impl Setup {
    /// One server is Graph and the content's host, another the sign-in.
    pub async fn new(content: &[u8]) -> Self {
        let world = Arc::new(Mutex::new(World {
            content: content.to_vec(),
            next: None,
            version: 1,
            acts: VecDeque::new(),
            hash: HashGiven::Right,
            tag: Tag::Strong,
            direct: false,
            described: None,
            mime: None,
            name: "x.bin",
            modified: Some("2001-02-03T04:05:06Z"),
            date: Some("Sat, 03 Feb 2001 05:05:06 GMT"),
            item_delay: Duration::ZERO,
            item: None,
            answers: VecDeque::new(),
            seen: Vec::new(),
            contents: Vec::new(),
            items: 0,
        }));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let host = listener.local_addr().unwrap();
        let shared = Arc::clone(&world);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, host, Arc::clone(&shared)));
            }
        });
        let server = MockServer::start().await;
        let endpoints = TestEndpoints {
            login: format!("{}/", server.uri()),
            graph: format!("http://{host}/"),
        };
        let oauth = OAuthClient::for_tests(BUILTIN_CLIENT_ID, endpoints).unwrap();
        let fake = FakeMicrosoft { server, oauth };
        let (session, _) = fake.signed_in_session(Account::Personal).await;
        Self {
            world,
            graph: Graph::new(session.clone()),
            session,
            fake,
        }
    }

    /// The world, to change or to look at.
    pub fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    pub fn acts(&self, acts: impl IntoIterator<Item = Act>) {
        self.world.lock().unwrap().acts = acts.into_iter().collect();
    }

    pub fn version(&self) -> FileVersion {
        self.world.lock().unwrap().version()
    }

    /// Requests: for `/content`, for the item, and those answered with content.
    pub fn counts(&self) -> (usize, usize, usize) {
        let world = self.world.lock().unwrap();
        (world.contents.len(), world.items, world.seen.len())
    }

    pub async fn get(
        &self,
        version: &FileVersion,
        partial: &mut Partial,
        file: &mut Vec<u8>,
    ) -> Result<Downloaded, DownloadError> {
        self.graph
            .download(
                remote(&drive(), &item(), version),
                partial,
                file,
                |_| {},
                pending(),
            )
            .await
    }

    /// A download from nothing, and what it wrote.
    pub async fn fresh(&self) -> (Result<Downloaded, DownloadError>, Vec<u8>) {
        let mut file = Vec::new();
        let version = self.version();
        let result = self.get(&version, &mut Partial::new(), &mut file).await;
        (result, file)
    }
}

pub fn drive() -> DriveId {
    DriveId::new(DRIVE).unwrap()
}

pub fn item() -> ItemId {
    ItemId::new(ITEM).unwrap()
}

pub fn remote<'a>(
    drive: &'a DriveId,
    item: &'a ItemId,
    version: &'a FileVersion,
) -> RemoteFile<'a> {
    RemoteFile {
        drive,
        item,
        version,
        held: None,
    }
}

/// How a connection goes on.
#[derive(Clone, Copy, PartialEq)]
enum End {
    Close,
    Silence,
    /// The body goes out a byte at a time, this many milliseconds apart.
    Trickle(u64),
}

/// Reads one request, answers it, and closes.
async fn serve(mut stream: TcpStream, host: SocketAddr, world: Arc<Mutex<World>>) {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte).await {
            Ok(1) => head.push(byte[0]),
            _ => return,
        }
    }
    let head = String::from_utf8(head).unwrap();
    let (reply, end) = answer(&head, host, &mut world.lock().unwrap());
    if head.contains(&format!("/items/{ITEM}?")) {
        let delay = world.lock().unwrap().item_delay;
        tokio::time::sleep(delay).await;
    }
    if let End::Trickle(pause) = end {
        let body = reply.windows(4).position(|end| end == b"\r\n\r\n").unwrap() + 4;
        let _ = stream.write_all(&reply[..body]).await;
        for byte in &reply[body..] {
            if stream.write_all(&[*byte]).await.is_err() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(pause)).await;
        }
        return;
    }
    let _ = stream.write_all(&reply).await;
    if end == End::Silence {
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

fn answer(head: &str, host: SocketAddr, world: &mut World) -> (Vec<u8>, End) {
    let path = head.split(' ').nth(1).unwrap();
    let lower = head.to_ascii_lowercase();
    assert!(
        lower.contains("user-agent: nonisv|my-drive|my-drive/"),
        "{head}"
    );
    // The token goes to Graph, and nowhere else.
    let to_graph = path.starts_with("/v1.0/");
    assert_eq!(to_graph, lower.contains("fake-access-token"), "{head}");
    assert_eq!(to_graph, lower.contains("authorization:"), "{head}");
    let item = format!("/v1.0/drives/{DRIVE}/items/{ITEM}");
    let Canned(status, headers, body) = if path == format!("{item}/content") {
        world.contents.push(lower.clone());
        assert!(
            world.direct || !lower.contains("\r\nrange:"),
            "a range where Graph redirects"
        );
        match world.answers.pop_front() {
            Some(answer) => answer,
            None if world.direct => return content(&lower, world),
            None => Canned(
                302,
                format!(
                    "location: http://{host}/{SECRET}?n={}\r\n",
                    world.contents.len()
                ),
                String::new(),
            ),
        }
    } else if path.starts_with(&item) {
        world.items += 1;
        let mut answer = match &world.item {
            Some(answer) => answer.clone(),
            None => canned(200, &world.item_json()),
        };
        if let Some(date) = world.date {
            write!(answer.1, "date: {date}\r\n").unwrap();
        }
        answer
    } else if path.starts_with(&format!("/v1.0/drives/{DRIVE}/root")) {
        canned(200, &fixture("item-root-personal.json"))
    } else {
        assert!(path.starts_with(&format!("/{SECRET}")), "{head}");
        return content(&lower, world);
    };
    let length = body.len();
    let reply = format!(
        "HTTP/1.1 {status} X\r\n{headers}content-length: {length}\r\nconnection: close\r\n\r\n{body}"
    );
    (reply.into_bytes(), End::Close)
}

/// The content, as the next act says.
fn content(head: &str, world: &mut World) -> (Vec<u8>, End) {
    world.seen.push(head.to_owned());
    let act = world.acts.pop_front().unwrap_or(Act::Serve);
    if act == Act::Change
        && let Some(next) = world.next.take()
    {
        world.content = next;
        world.version += 1;
    }
    match &act {
        Act::Hang => return (Vec::new(), End::Silence),
        Act::Status(status, headers) => {
            return (
                format!(
                    "HTTP/1.1 {status} X\r\n{headers}content-length: 0\r\nconnection: close\r\n\r\n"
                )
                .into_bytes(),
                End::Close,
            );
        }
        _ => {}
    }
    let total = world.content.len();
    let from: Option<usize> = head
        .lines()
        .find_map(|line| line.strip_prefix("range: bytes="))
        .map(|range| range.trim_end_matches('-').parse().unwrap())
        .filter(|_| !matches!(act, Act::IgnoreRange(_)));
    if from.is_some_and(|from| from >= total) {
        return (
            format!("HTTP/1.1 416 X\r\ncontent-range: bytes */{total}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").into_bytes(),
            End::Close,
        );
    }
    let mut start = from.unwrap_or(0);
    if let (Act::ShiftedRange(by) | Act::ShiftedRangeNoLength(by), Some(_)) = (&act, from) {
        start = (start + *by as usize).min(total - 1);
    }
    let mut body = world.content[start..].to_vec();
    let mut headers = String::from("connection: close\r\n");
    match world.tag {
        Tag::Strong => write!(headers, "etag: \"host-{}\"\r\n", world.version).unwrap(),
        Tag::Weak => write!(headers, "etag: W/\"host-{}\"\r\n", world.version).unwrap(),
        Tag::None => {}
    }
    if from.is_some() && act != Act::NoContentRange {
        write!(
            headers,
            "content-range: bytes {start}-{}/{total}\r\n",
            total - 1
        )
        .unwrap();
    }
    if let Some(mime) = world.mime {
        write!(headers, "content-type: {mime}\r\n").unwrap();
    }
    if !matches!(
        act,
        Act::NoLength(_) | Act::Longer | Act::ShiftedRangeNoLength(_)
    ) {
        write!(headers, "content-length: {}\r\n", body.len()).unwrap();
    }
    let mut end = End::Close;
    match act {
        Act::Cut(at) | Act::IgnoreRange(at) | Act::NoLength(at) => body.truncate(at),
        Act::Stall(at) => {
            body.truncate(at);
            end = End::Silence;
        }
        Act::Longer => body.extend_from_slice(b"and more"),
        Act::Corrupt => {
            if let Some(first) = body.first_mut() {
                *first ^= 1;
            }
        }
        Act::Encoded => headers.push_str("content-encoding: gzip\r\n"),
        _ => {}
    }
    if let Act::Trickle(pause) = act {
        end = End::Trickle(pause);
    }
    let ranged = from.is_some() || act == Act::Unasked;
    let status = if ranged { 206 } else { 200 };
    let mut reply = format!("HTTP/1.1 {status} X\r\n{headers}\r\n").into_bytes();
    reply.extend_from_slice(&body);
    (reply, end)
}
