//! What the core's integration tests run against: a private bus with a real GNOME Keyring and a
//! fake password dialog (`my_drive_test_bus`), a fake Microsoft (`wiremock` on a loopback port,
//! standing for both the sign-in and the Graph endpoints), and a fake browser that comes back to
//! the sign-in's loopback listener the way a real one does. Nothing here reaches the user's
//! session bus, keyrings or Microsoft.
//!
//! Every id, name and address is a placeholder (`example.com`, `contoso.example`,
//! `11111111-…`); the one real constant is the tenant of all personal accounts, which Microsoft
//! documents and no organisation owns.

#![allow(
    dead_code,
    unreachable_pub,
    reason = "each test file uses part of this module"
)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "test helpers: a panic is how a test fails"
)]

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use my_drive_core::{Core, Environment, Microsoft, OpenBrowser, Timing};
use my_drive_ipc::{
    BoxFuture, Event,
    types::{SignInError, SignInStep, SignOutStep},
};
use my_drive_onedrive::{
    ClientId, Error as ProviderError, OAuthClient, PERSONAL_ACCOUNTS_TENANT, TestEndpoints,
};
use my_drive_secrets::SecretStore;
use my_drive_test_bus::{
    TestBus,
    keyring::{KeyringState, TestKeyring},
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
    sync::mpsc,
};
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate, matchers::any};
use zbus::names::OwnedUniqueName;

/// The work or school tenant of the fake accounts.
pub const WORK_TENANT: &str = "11111111-2222-3333-4444-555555555555";
const WORK_USER: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";
const OTHER_WORK_USER: &str = "ffffffff-bbbb-cccc-dddd-eeeeeeeeeeee";
const PERSONAL_OID: &str = "00000000-0000-0000-0a1b-2c3d4e5f6a7b";
const OTHER_PERSONAL_OID: &str = "00000000-0000-0000-0c3d-4e5f6a7b8c9d";
const WORK_DRIVE: &str = "b!AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdEfGhIjKlMnOpQrStUvWx";
const NEW_WORK_DRIVE: &str = "b!ZyXwVuTsRqPoNmLkJiHgFeDcBa9876543210-_ZyXwVuTsRqPoNmLkJiHgFeDc";

/// A user's own client id of the tests (a placeholder GUID).
pub const OWN_CLIENT_ID: &str = "12345678-90ab-cdef-1234-567890abcdef";

/// The fake accounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    /// A personal account, `person@example.com`.
    Personal,
    /// A work account, `user@contoso.example`.
    Work,
    /// Another user of the same organisation, `other@contoso.example`.
    OtherWork,
    /// The work account's user with a new OneDrive (its old one was deleted and made again).
    WorkNewDrive,
    /// Another personal account, `someone@example.com`.
    OtherPersonal,
}

impl Account {
    pub fn email(self) -> &'static str {
        match self {
            Self::Personal => "person@example.com",
            Self::OtherPersonal => "someone@example.com",
            Self::Work | Self::WorkNewDrive => "user@contoso.example",
            Self::OtherWork => "other@contoso.example",
        }
    }

    fn tenant_and_user(self) -> (&'static str, &'static str) {
        match self {
            Self::Personal => (PERSONAL_ACCOUNTS_TENANT_TEXT, PERSONAL_OID),
            Self::OtherPersonal => (PERSONAL_ACCOUNTS_TENANT_TEXT, OTHER_PERSONAL_OID),
            Self::Work | Self::WorkNewDrive => (WORK_TENANT, WORK_USER),
            Self::OtherWork => (WORK_TENANT, OTHER_WORK_USER),
        }
    }

    fn me(self) -> Value {
        match self {
            Self::Personal => json!({
                "id": "A1B2C3D4E5F6A7B",
                "displayName": "Test Person",
                "mail": null,
                "userPrincipalName": "person@example.com",
            }),
            Self::OtherPersonal => json!({
                "id": "C3D4E5F6A7B8C9D",
                "displayName": "Someone Else",
                "mail": null,
                "userPrincipalName": "someone@example.com",
            }),
            Self::Work | Self::WorkNewDrive => json!({
                "id": WORK_USER,
                "displayName": "Test User",
                "mail": "user@contoso.example",
                "userPrincipalName": "user@contoso.example",
            }),
            Self::OtherWork => json!({
                "id": OTHER_WORK_USER,
                "displayName": "Other User",
                "mail": "other@contoso.example",
                "userPrincipalName": "other@contoso.example",
            }),
        }
    }

    fn drive(self) -> Value {
        match self {
            Self::Personal => json!({ "id": "A1B2C3D4E5F6A7B", "driveType": "personal" }),
            Self::OtherPersonal => json!({ "id": "C3D4E5F6A7B8C9D", "driveType": "personal" }),
            Self::Work => json!({ "id": WORK_DRIVE, "driveType": "business" }),
            Self::WorkNewDrive => json!({ "id": NEW_WORK_DRIVE, "driveType": "business" }),
            Self::OtherWork => json!({
                "id": "b!OtherOtherOtherOtherOtherOtherOtherOtherOtherOtherOtherOtherOt",
                "driveType": "business",
            }),
        }
    }
}

/// `PERSONAL_ACCOUNTS_TENANT` as text, checked against the constant by [`FakeMicrosoft::start`].
const PERSONAL_ACCOUNTS_TENANT_TEXT: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

/// How the token endpoint answers a refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshAnswer {
    /// A new access token and a rotated refresh token, for the same account.
    Rotate,
    /// `invalid_grant` (AADSTS70008): the sign-in expired.
    Expired,
    /// Tokens whose ID token names this other account.
    As(Account),
    /// `503 temporarily_unavailable`, which the client takes for throttling and retries.
    Unavailable,
    /// `500 server_error`, which the client does not retry by itself.
    ServerError,
    /// The organisation now requires its administrator's approval (AADSTS90094).
    AdminConsent,
    /// Conditional access blocks the sign-in (AADSTS53003).
    Policy,
    /// The app registration is not found in the directory (`unauthorized_client`,
    /// AADSTS700016), as after a user's own client id was deleted.
    UnknownClient,
    /// Tokens without `Files.ReadWrite.All`: consent was reduced.
    NarrowScope,
}

/// How Graph answers the quota.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaAnswer {
    /// `used` of `total` bytes.
    Figures { used: u64, total: u64 },
    /// `429` with `Retry-After` in seconds.
    Throttled(u64),
    /// This status.
    Status(u16),
}

/// How Graph answers one request for a drive's changes.
#[derive(Debug, Clone)]
pub enum DeltaReply {
    /// A page with these items; more follow under this token.
    Next(Vec<Value>, &'static str),
    /// The sequence's last page; the changes after it are under this token.
    Last(Vec<Value>, &'static str),
    /// `410 Gone` with this resync code.
    Resync(&'static str),
    /// This status, with a code of Graph's.
    Status(u16),
    /// `429` with `Retry-After` in seconds.
    Throttled(u64),
    /// `200` with something that is no page.
    Garbage,
    /// The answer after this long.
    After(Duration, Box<DeltaReply>),
}

/// The top folder of a drive, as Graph lists it.
pub fn root() -> Value {
    json!({ "id": "ROOT", "name": "root", "root": {}, "folder": { "childCount": 1 }, "size": 0 })
}

/// A folder.
pub fn folder(id: &str, parent: &str, name: &str) -> Value {
    json!({
        "id": id, "name": name, "folder": { "childCount": 0 }, "size": 0,
        "parentReference": { "id": parent },
    })
}

/// A file of `size` bytes.
pub fn file(id: &str, parent: &str, name: &str, size: u64) -> Value {
    json!({
        "id": id, "name": name, "size": size,
        "file": { "hashes": { "quickXorHash": "AAAAAAAAAAAAAAAAAAAAAAAAAAA=" } },
        "parentReference": { "id": parent },
    })
}

/// A deleted item.
pub fn deleted(id: &str, parent: &str) -> Value {
    json!({ "id": id, "deleted": {}, "folder": {}, "parentReference": { "id": parent } })
}

/// What the fake Microsoft does and saw.
#[derive(Debug)]
pub struct Script {
    /// The account the next browser sign-in signs in as.
    pub sign_in_as: Account,
    /// How refreshes are answered.
    pub refresh: RefreshAnswer,
    /// Client ids whose refreshes are refused as expired, whatever `refresh` says.
    pub refuse_refresh_for: Vec<String>,
    /// Client ids whose refreshes are answered as [`RefreshAnswer::UnknownClient`].
    pub unknown_clients: Vec<String>,
    /// When each refresh came.
    pub refresh_times: Vec<Instant>,
    /// The account Graph describes, whatever the token is for; `None`: the token's account.
    pub graph_as: Option<Account>,
    /// The sign-in's code is refused, and refused requests are answered with every secret they
    /// carried, hidden characters between them: the worst a message from outside could do.
    pub echo_secrets: bool,
    /// Graph refuses everything, with the access token in its message.
    pub echo_secrets_of_graph: bool,
    /// How long Graph takes to describe the account (`/me`).
    pub identity_delay: Duration,
    /// How the quota is answered.
    pub quota: QuotaAnswer,
    /// How requests for a drive's changes are answered, by the token they carry (empty for the
    /// whole drive). Without an entry: an empty drive, and no changes.
    pub delta: HashMap<&'static str, DeltaReply>,
    /// The requests for changes: the drive and the token.
    pub delta_requests: Vec<(String, String)>,
    /// When each of them came.
    pub delta_times: Vec<Instant>,
    /// How requests for one item are answered, by its id in upper case. Without an entry: it is not
    /// there.
    pub items: HashMap<String, ItemReply>,
    /// The ids asked for, once for each request.
    pub item_requests: Vec<String>,
    /// When each of them came.
    pub item_times: Vec<Instant>,
    /// The fake server's own address, which its links must carry.
    server: String,
    issued: u32,
    access: HashMap<String, Account>,
    refresh_tokens: HashMap<String, Account>,
    /// Token requests: grant type and client id.
    pub token_requests: Vec<(String, String)>,
    /// Quota requests.
    pub quota_requests: usize,
    /// Refresh tokens presented, in order.
    pub refreshes: Vec<String>,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            sign_in_as: Account::Personal,
            refresh: RefreshAnswer::Rotate,
            refuse_refresh_for: Vec::new(),
            unknown_clients: Vec::new(),
            refresh_times: Vec::new(),
            graph_as: None,
            echo_secrets: false,
            echo_secrets_of_graph: false,
            identity_delay: Duration::ZERO,
            quota: QuotaAnswer::Figures {
                used: 110_514_176,
                total: 5_368_709_120,
            },
            delta: HashMap::new(),
            delta_requests: Vec::new(),
            delta_times: Vec::new(),
            items: HashMap::new(),
            item_requests: Vec::new(),
            item_times: Vec::new(),
            server: String::new(),
            issued: 0,
            access: HashMap::new(),
            refresh_tokens: HashMap::new(),
            token_requests: Vec::new(),
            quota_requests: 0,
            refreshes: Vec::new(),
        }
    }
}

fn answer(status: u16, body: &Value) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json")
}

fn id_token(client_id: &str, account: Account) -> String {
    let (tid, oid) = account.tenant_and_user();
    let claims = json!({
        "aud": client_id,
        "iss": format!("https://login.microsoftonline.com/{tid}/v2.0"),
        "iat": 1_797_000_000,
        "nbf": 1_797_000_000,
        "exp": 1_797_003_600,
        "tid": tid,
        "oid": oid,
        "sub": "fake-subject",
        "ver": "2.0",
    });
    format!(
        "{}.{}.ZmFrZS1zaWduYXR1cmU",
        URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"RS256","kid":"fake-key"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

fn expired() -> ResponseTemplate {
    answer(
        400,
        &json!({
            "error": "invalid_grant",
            "error_description": "AADSTS70008: The provided authorization code or refresh token has expired due to inactivity.",
            "error_codes": [70008],
        }),
    )
}

fn unknown_client() -> ResponseTemplate {
    answer(
        400,
        &json!({
            "error": "unauthorized_client",
            "error_description": "AADSTS700016: Application with the identifier was not found in the directory.",
            "error_codes": [700_016],
        }),
    )
}

/// A refusal whose message repeats the secrets of the request `form`, with hidden characters.
fn refusal_with_secrets(form: &HashMap<String, String>) -> ResponseTemplate {
    let secrets: Vec<&str> = ["code_verifier", "refresh_token"]
        .iter()
        .filter_map(|name| form.get(*name).map(String::as_str))
        .collect();
    let message = format!(
        "AADSTS70008: \u{202e}refused\u{2066} \u{200b}{}\u{feff} here",
        secrets.join(" and ")
    );
    answer(
        400,
        &json!({ "error": "invalid_grant", "error_description": message, "error_codes": [70008] }),
    )
}

/// The responder behind every path of the fake server.
struct Responder(Arc<Mutex<Script>>);

impl Respond for Responder {
    fn respond(&self, request: &Request) -> ResponseTemplate {
        let mut script = self.0.lock().unwrap();
        if request.url.path() == "/common/oauth2/v2.0/token" {
            script.token(request)
        } else {
            script.graph(request)
        }
    }
}

impl Script {
    /// The token endpoint.
    fn token(&mut self, request: &Request) -> ResponseTemplate {
        let form: HashMap<String, String> =
            form_urlencoded::parse(&request.body).into_owned().collect();
        let grant = form.get("grant_type").cloned().unwrap_or_default();
        let client = form.get("client_id").cloned().unwrap_or_default();
        self.token_requests.push((grant.clone(), client.clone()));
        if self.echo_secrets {
            return refusal_with_secrets(&form);
        }
        let account = match grant.as_str() {
            "authorization_code" => self.sign_in_as,
            "refresh_token" => {
                let presented = form.get("refresh_token").cloned().unwrap_or_default();
                self.refreshes.push(presented.clone());
                self.refresh_times.push(Instant::now());
                if self.refuse_refresh_for.contains(&client) {
                    return expired();
                }
                if self.unknown_clients.contains(&client) {
                    return unknown_client();
                }
                let Some(account) = self.refresh_tokens.get(&presented).copied() else {
                    return expired();
                };
                match self.refresh {
                    RefreshAnswer::Rotate => account,
                    RefreshAnswer::Expired => return expired(),
                    RefreshAnswer::As(other) => other,
                    RefreshAnswer::Unavailable => {
                        return answer(
                            503,
                            &json!({ "error": "temporarily_unavailable", "error_description": "AADSTS90033: try again." }),
                        );
                    }
                    RefreshAnswer::ServerError => {
                        return answer(
                            500,
                            &json!({ "error": "server_error", "error_description": "AADSTS50000: There was an error issuing a token." }),
                        );
                    }
                    RefreshAnswer::AdminConsent => {
                        return answer(
                            400,
                            &json!({
                                "error": "invalid_grant",
                                "error_description": "AADSTS90094: Admin consent is required for the permissions requested by this application.",
                                "error_codes": [90094],
                            }),
                        );
                    }
                    RefreshAnswer::Policy => {
                        return answer(
                            400,
                            &json!({
                                "error": "invalid_grant",
                                "error_description": "AADSTS53003: Access has been blocked by Conditional Access policies.",
                                "error_codes": [53003],
                            }),
                        );
                    }
                    RefreshAnswer::UnknownClient => return unknown_client(),
                    RefreshAnswer::NarrowScope => {
                        self.issued += 1;
                        let access = format!("fake-access-token-{}", self.issued);
                        let refresh = format!("fake-refresh-token-{}", self.issued);
                        self.access.insert(access.clone(), account);
                        self.refresh_tokens.insert(refresh.clone(), account);
                        return answer(
                            200,
                            &json!({
                                "token_type": "Bearer",
                                "scope": "https://graph.microsoft.com/User.Read profile openid",
                                "expires_in": 3599,
                                "access_token": access,
                                "refresh_token": refresh,
                                "id_token": id_token(&client, account),
                            }),
                        );
                    }
                }
            }
            _ => return answer(400, &json!({ "error": "unsupported_grant_type" })),
        };
        self.issued += 1;
        let access = format!("fake-access-token-{}", self.issued);
        let refresh = format!("fake-refresh-token-{}", self.issued);
        self.access.insert(access.clone(), account);
        self.refresh_tokens.insert(refresh.clone(), account);
        answer(
            200,
            &json!({
                "token_type": "Bearer",
                "scope": "https://graph.microsoft.com/Files.ReadWrite.All https://graph.microsoft.com/User.Read profile openid",
                "expires_in": 3599,
                "ext_expires_in": 3599,
                "access_token": access,
                "refresh_token": refresh,
                "id_token": id_token(&client, account),
            }),
        )
    }

    /// Microsoft Graph.
    fn graph(&mut self, request: &Request) -> ResponseTemplate {
        let bearer = request
            .headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap_or_default();
        let Some(mut account) = self.access.get(bearer).copied() else {
            return answer(
                401,
                &json!({ "error": { "code": "InvalidAuthenticationToken", "message": "Access token is empty." } }),
            );
        };
        if self.echo_secrets_of_graph {
            let message = format!("The token {bearer} is not wanted here");
            return answer(
                403,
                &json!({ "error": { "code": "accessDenied", "message": message } }),
            );
        }
        if let Some(graph_as) = self.graph_as {
            account = graph_as;
        }
        let select = request
            .url
            .query_pairs()
            .find(|(key, _)| key == "$select")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        match request.url.path() {
            "/v1.0/me" => answer(200, &account.me()).set_delay(self.identity_delay),
            "/v1.0/me/drive" if select == "quota" => self.quota(),
            "/v1.0/me/drive" => answer(200, &account.drive()),
            "/v1.0/organization" => answer(
                200,
                &json!({ "value": [ { "id": WORK_TENANT, "displayName": "Contoso Test" } ] }),
            ),
            path => match path
                .strip_prefix("/v1.0/drives/")
                .and_then(|path| path.strip_suffix("/root/delta"))
            {
                Some(drive) => {
                    let drive = drive.to_owned();
                    self.delta(&drive, &request.url)
                }
                None if path.ends_with("/root") => answer(200, &root()),
                None => match path.split_once("/items/") {
                    Some((_, id)) => self.item(id),
                    None => not_there(),
                },
            },
        }
    }

    /// `/drives/{id}/items/{id}`.
    fn item(&mut self, id: &str) -> ResponseTemplate {
        self.item_requests.push(id.to_owned());
        self.item_times.push(Instant::now());
        match self.items.get(&id.to_uppercase()) {
            None => not_there(),
            Some(reply) => reply.answer(),
        }
    }

    /// `/drives/{id}/root/delta`.
    fn delta(&mut self, drive: &str, url: &url::Url) -> ResponseTemplate {
        let token = url
            .query_pairs()
            .find(|(key, _)| key == "token")
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default();
        let url = &url::Url::parse(&format!("{}{}", self.server, url.path())).unwrap();
        self.delta_requests.push((drive.to_owned(), token.clone()));
        self.delta_times.push(Instant::now());
        let reply = match self.delta.get(token.as_str()) {
            Some(reply) => reply.clone(),
            None if token.is_empty() => DeltaReply::Last(vec![root()], "no-changes"),
            None => {
                return page(url, &[], "@odata.deltaLink", &token);
            }
        };
        reply.answer(url)
    }

    /// `/me/drive?$select=quota`.
    fn quota(&mut self) -> ResponseTemplate {
        self.quota_requests += 1;
        match self.quota {
            QuotaAnswer::Figures { used, total } => answer(
                200,
                &json!({ "quota": {
                    "deleted": 0,
                    "remaining": total.saturating_sub(used),
                    "state": "normal",
                    "total": total,
                    "used": used,
                } }),
            ),
            QuotaAnswer::Throttled(seconds) => answer(
                429,
                &json!({ "error": { "code": "activityLimitReached", "message": "The request has been throttled" } }),
            )
            .insert_header("Retry-After", seconds.to_string().as_str()),
            QuotaAnswer::Status(status) => answer(
                status,
                &json!({ "error": { "code": "generalException", "message": "the test says so" } }),
            ),
        }
    }
}

fn not_there() -> ResponseTemplate {
    answer(
        404,
        &json!({ "error": { "code": "itemNotFound", "message": "no such path" } }),
    )
}

/// How the fake Graph answers a request for one item.
#[derive(Debug, Clone)]
pub enum ItemReply {
    /// The item.
    Is(Value),
    /// This status, with the code `generalException`.
    Status(u16),
    /// Too many requests; again after these seconds.
    Throttled(u64),
    /// The other answer, after this long.
    After(Duration, Box<ItemReply>),
}

impl ItemReply {
    fn answer(&self) -> ResponseTemplate {
        match self {
            Self::Is(item) => answer(200, item),
            Self::Status(status) => answer(
                *status,
                &json!({ "error": { "code": "generalException", "message": "the test says so" } }),
            ),
            Self::Throttled(seconds) => answer(
                429,
                &json!({ "error": { "code": "activityLimitReached", "message": "the test says so" } }),
            )
            .insert_header("Retry-After", seconds.to_string().as_str()),
            Self::After(delay, reply) => reply.answer().set_delay(*delay),
        }
    }
}

/// A page of changes whose link carries `token`.
fn page(url: &url::Url, items: &[Value], link: &str, token: &str) -> ResponseTemplate {
    let mut next = url.clone();
    next.query_pairs_mut().clear().append_pair("token", token);
    answer(200, &json!({ "value": items, link: next.as_str() }))
}

impl DeltaReply {
    fn answer(&self, url: &url::Url) -> ResponseTemplate {
        let error = |status: u16, code: &str| {
            answer(
                status,
                &json!({ "error": { "code": code, "message": "the test says so" } }),
            )
        };
        match self {
            Self::Next(items, token) => page(url, items, "@odata.nextLink", token),
            Self::Last(items, token) => page(url, items, "@odata.deltaLink", token),
            Self::Resync(code) => answer(
                410,
                &json!({ "error": {
                    "code": "resyncRequired",
                    "message": "Resync required.",
                    "innerError": { "code": code },
                } }),
            ),
            Self::Status(404) => error(404, "itemNotFound"),
            Self::Status(status) => error(*status, "generalException"),
            Self::Throttled(seconds) => error(429, "activityLimitReached")
                .insert_header("Retry-After", seconds.to_string().as_str()),
            Self::Garbage => answer(200, &json!({ "value": "nothing" })),
            Self::After(delay, reply) => reply.answer(url).set_delay(*delay),
        }
    }
}

/// The fake Microsoft.
#[derive(Clone)]
pub struct FakeMicrosoft {
    server: Arc<MockServer>,
    script: Arc<Mutex<Script>>,
}

impl FakeMicrosoft {
    pub async fn start() -> Self {
        assert_eq!(
            PERSONAL_ACCOUNTS_TENANT.to_string(),
            PERSONAL_ACCOUNTS_TENANT_TEXT
        );
        let server = MockServer::start().await;
        let script = Arc::new(Mutex::new(Script {
            server: server.uri(),
            ..Script::default()
        }));
        Mock::given(any())
            .respond_with(Responder(Arc::clone(&script)))
            .mount(&server)
            .await;
        Self {
            server: Arc::new(server),
            script,
        }
    }

    /// Changes what it does.
    pub fn script<T>(&self, change: impl FnOnce(&mut Script) -> T) -> T {
        change(&mut self.script.lock().unwrap())
    }
}

impl Microsoft for FakeMicrosoft {
    fn client(&self, client_id: ClientId) -> Result<OAuthClient, ProviderError> {
        let base = format!("{}/", self.server.uri());
        OAuthClient::for_tests(
            client_id,
            TestEndpoints {
                login: base.clone(),
                graph: base,
            },
        )
    }
}

/// How the fake browser behaves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserBehaviour {
    /// Opens, and the user signs in: it comes back with a code.
    SignIn,
    /// Opens, and Microsoft sends it back with this error and description.
    Error(String, String),
    /// No browser could be opened.
    Fail,
    /// Opens, and the user never finishes.
    Hang,
}

/// The fake browser.
#[derive(Debug, Clone)]
pub struct FakeBrowser {
    behaviour: Arc<Mutex<BrowserBehaviour>>,
    opened: Arc<Mutex<Vec<String>>>,
}

impl FakeBrowser {
    pub fn new(behaviour: BrowserBehaviour) -> Self {
        Self {
            behaviour: Arc::new(Mutex::new(behaviour)),
            opened: Arc::default(),
        }
    }

    pub fn set(&self, behaviour: BrowserBehaviour) {
        *self.behaviour.lock().unwrap() = behaviour;
    }

    /// The addresses it was asked to open.
    pub fn opened(&self) -> Vec<String> {
        self.opened.lock().unwrap().clone()
    }
}

/// Comes back to the sign-in's listener with `pairs` (and the sign-in's `state`), as the browser
/// does when Microsoft redirects it; returns the listener's answer.
pub async fn redirect(address: &str, pairs: &[(&str, &str)]) -> String {
    let url = url::Url::parse(address).unwrap();
    let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
    let redirect = url::Url::parse(&params["redirect_uri"]).unwrap();
    let port = redirect.port().unwrap();
    let query = {
        let mut query = form_urlencoded::Serializer::new(String::new());
        for (key, value) in pairs {
            query.append_pair(key, value);
        }
        query.append_pair("state", &params["state"]);
        query.finish()
    };
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let request = format!(
        "GET /?{query} HTTP/1.1\r\nHost: localhost:{port}\r\nUser-Agent: Mozilla/5.0 (fake browser)\r\nAccept: text/html\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply).await.unwrap();
    String::from_utf8(reply).unwrap()
}

impl OpenBrowser for FakeBrowser {
    fn open<'a>(&'a self, address: &'a str) -> BoxFuture<'a, bool> {
        self.opened.lock().unwrap().push(address.to_owned());
        let behaviour = self.behaviour.lock().unwrap().clone();
        let address = address.to_owned();
        Box::pin(async move {
            match behaviour {
                BrowserBehaviour::Fail => false,
                BrowserBehaviour::Hang => true,
                BrowserBehaviour::SignIn => {
                    tokio::spawn(async move {
                        redirect(
                            &address,
                            &[("code", "fake-code"), ("session_state", "fake")],
                        )
                        .await
                    });
                    true
                }
                BrowserBehaviour::Error(error, description) => {
                    tokio::spawn(async move {
                        redirect(
                            &address,
                            &[
                                ("error", error.as_str()),
                                ("error_description", description.as_str()),
                            ],
                        )
                        .await
                    });
                    true
                }
            }
        })
    }
}

/// Fast waits for the tests: failures are retried after 50 ms, up to 400 ms.
pub fn fast_timing() -> Timing {
    Timing {
        retry_min: Duration::from_millis(50),
        retry_max: Duration::from_millis(400),
        throttled: Duration::from_millis(200),
        rest_gap: Duration::from_millis(300),
        tree_signal_gap: Duration::from_millis(50),
        ..Timing::default()
    }
}

/// A bus, a keyring on it, Microsoft, a browser and a state folder: what a core runs on.
pub struct World {
    pub bus: TestBus,
    pub keyring: Option<TestKeyring>,
    pub microsoft: FakeMicrosoft,
    pub browser: FakeBrowser,
    pub state: tempfile::TempDir,
    pub timing: Timing,
}

impl World {
    /// A world whose keyring is in `state`; `None`: no Secret Service at all.
    pub async fn new(state: Option<KeyringState>) -> Self {
        let bus = TestBus::builder().start_or_fail();
        let keyring = match state {
            Some(state) => Some(TestKeyring::start_or_fail(&bus, state).await),
            None => None,
        };
        Self {
            bus,
            keyring,
            microsoft: FakeMicrosoft::start().await,
            browser: FakeBrowser::new(BrowserBehaviour::SignIn),
            state: tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap(),
            timing: fast_timing(),
        }
    }

    /// The state folder the core uses.
    pub fn state_folder(&self) -> PathBuf {
        self.state.path().join("my-drive")
    }

    /// The account file.
    pub fn account_file(&self) -> PathBuf {
        self.state_folder().join("accounts.json")
    }

    /// The account file, parsed.
    pub fn account_file_json(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.account_file()).unwrap()).unwrap()
    }

    /// The accounts whose sign-ins the file queues for deletion.
    pub fn queued(&self) -> Vec<String> {
        self.account_file_json()["pending_key_deletions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["account"].as_str().unwrap().to_owned())
            .collect()
    }

    /// A store on the private bus, for the tests to look into the keyring.
    pub async fn store(&self) -> SecretStore {
        SecretStore::new(self.bus.connect().await.unwrap())
    }

    pub fn keyring(&self) -> &TestKeyring {
        self.keyring.as_ref().unwrap()
    }

    /// What a core of this world runs in.
    pub async fn env(&self) -> Environment {
        Environment {
            store: self.store().await,
            browser: Arc::new(self.browser.clone()),
            microsoft: Arc::new(self.microsoft.clone()),
            state_folder: self.state_folder(),
            timing: self.timing,
        }
    }

    /// Starts a core.
    pub async fn core(&self) -> Daemon {
        let (core, events) = Core::new(self.env().await);
        core.start().await.unwrap();
        Daemon {
            core,
            events: Events {
                receiver: events,
                seen: Vec::new(),
            },
        }
    }
}

/// A running core and its events.
pub struct Daemon {
    pub core: Core,
    pub events: Events,
}

impl Daemon {
    /// Stops the core, as the daemon does when it stops.
    pub async fn stop(self) {
        self.core.shutdown().await;
    }
}

/// The core's events, kept as they come.
pub struct Events {
    receiver: mpsc::UnboundedReceiver<Event>,
    seen: Vec<Event>,
}

/// How long any wait of the tests may take.
pub const WAIT: Duration = Duration::from_secs(20);

impl Events {
    /// Waits for an event that `pick` accepts, keeping the others; at most [`WAIT`].
    pub async fn wait_for<T>(&mut self, mut pick: impl FnMut(&Event) -> Option<T>) -> T {
        if let Some(found) = self.seen.iter().find_map(&mut pick) {
            return found;
        }
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let event = tokio::time::timeout_at(deadline, self.receiver.recv())
                .await
                .unwrap_or_else(|_| panic!("no awaited event came; saw {:#?}", self.seen))
                .expect("the core stopped sending events");
            let found = pick(&event);
            self.seen.push(event);
            if let Some(found) = found {
                return found;
            }
        }
    }

    /// The steps of sign-in `id` until it ended, and how it ended.
    pub async fn sign_in(&mut self, id: &str) -> (Vec<SignInStep>, Result<String, SignInError>) {
        let end = self
            .wait_for(|event| match event {
                Event::SignInProgress {
                    id: seen,
                    step: SignInStep::Succeeded { account },
                    ..
                } if seen == id => Some(Ok(account.clone())),
                Event::SignInProgress {
                    id: seen,
                    step: SignInStep::Failed(error),
                    ..
                } if seen == id => Some(Err(error.clone())),
                _ => None,
            })
            .await;
        let steps = self
            .seen
            .iter()
            .filter_map(|event| match event {
                Event::SignInProgress { id: seen, step, .. } if seen == id => Some(step.clone()),
                _ => None,
            })
            .collect();
        (steps, end)
    }

    /// The steps of sign-out `id` until it ended.
    pub async fn sign_out(&mut self, id: &str) -> Vec<SignOutStep> {
        self.wait_for(|event| match event {
            Event::SignOutProgress {
                id: seen,
                step: SignOutStep::Finished { .. },
                ..
            } if seen == id => Some(()),
            _ => None,
        })
        .await;
        self.seen
            .iter()
            .filter_map(|event| match event {
                Event::SignOutProgress { id: seen, step, .. } if seen == id => Some(step.clone()),
                _ => None,
            })
            .collect()
    }

    /// Who each progress event went to.
    pub fn progress_recipients(&self) -> Vec<OwnedUniqueName> {
        self.seen
            .iter()
            .filter_map(|event| match event {
                Event::SignInProgress { to, .. } | Event::SignOutProgress { to, .. } => {
                    Some(to.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// Every event seen so far.
    pub fn seen(&self) -> &[Event] {
        &self.seen
    }
}

/// A bus name of a caller.
pub fn caller(n: u32) -> OwnedUniqueName {
    OwnedUniqueName::try_from(format!(":1.{n}")).unwrap()
}

/// Waits until `check` holds, at most [`WAIT`].
pub async fn eventually<F: Future<Output = bool>>(mut check: impl FnMut() -> F) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::time::Instant::now() < deadline {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the condition did not hold within {WAIT:?}");
}

/// The text of every sign-in in the keyring, by account id.
pub async fn stored_sign_ins(keyring: &TestKeyring) -> HashMap<String, (String, String)> {
    let (unlocked, locked) = keyring
        .search(&HashMap::from([("application", "my-drive")]))
        .await
        .unwrap();
    assert!(locked.is_empty(), "the test keyring is unlocked");
    let mut found = HashMap::new();
    for item in unlocked {
        // An item deleted between the search and these reads is gone: skip it.
        let (Ok(attributes), Ok(label), Ok(secret)) = (
            keyring.attributes(&item).await,
            keyring.label(&item).await,
            keyring.secret(&item).await,
        ) else {
            continue;
        };
        found.insert(
            attributes["account"].clone(),
            (label, String::from_utf8(secret).unwrap()),
        );
    }
    found
}

/// Whether `text` appears anywhere under `folder`, in any file.
///
/// The daemon's core may be writing meanwhile: a file that is listed and then renamed (the
/// temporary file of an atomic write) could be missed under both names, so the folder is read
/// again until nothing moved during a whole pass.
pub fn appears_under(folder: &Path, text: &str) -> bool {
    for _ in 0..100 {
        match scan(folder, text.as_bytes()) {
            Ok(found) => return found,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => panic!("cannot read {}: {error}", folder.display()),
        }
    }
    panic!("{} kept changing while it was read", folder.display());
}

/// One pass of [`appears_under`]: `NotFound` when a listed file was gone before it was read.
fn scan(folder: &Path, text: &[u8]) -> std::io::Result<bool> {
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        let found = if entry.file_type()?.is_dir() {
            scan(&entry.path(), text)?
        } else {
            std::fs::read(entry.path())?
                .windows(text.len())
                .any(|window| window == text)
        };
        if found {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A link in place of the state folder until this is dropped: every write of the account file is
/// refused, as the daemon follows none. The open databases go on. Both changes are one step for
/// the daemon, which makes a state folder that is not there.
pub struct Unwritable {
    folder: PathBuf,
    /// Where the state folder is meanwhile.
    pub moved: PathBuf,
}

impl Unwritable {
    pub fn new(world: &World) -> Self {
        let folder = world.state_folder();
        let moved = folder.with_file_name("moved");
        std::os::unix::fs::symlink(&moved, &moved).unwrap();
        exchange(&folder, &moved);
        Self { folder, moved }
    }
}

impl Drop for Unwritable {
    fn drop(&mut self) {
        exchange(&self.folder, &self.moved);
        std::fs::remove_file(&self.moved).unwrap();
    }
}

/// What the two names stand for changes places, in one step.
fn exchange(one: &Path, other: &Path) {
    use rustix::fs::{CWD, RenameFlags, renameat_with};
    renameat_with(CWD, one, CWD, other, RenameFlags::EXCHANGE).unwrap();
}
