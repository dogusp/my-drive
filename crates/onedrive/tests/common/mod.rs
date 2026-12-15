//! The fake Microsoft server of the integration tests and a fake browser.
//!
//! The server is `wiremock` on a loopback port, standing for both `login.microsoftonline.com`
//! and `graph.microsoft.com`; its answers are the hand-written fixtures in `tests/fixtures/`.

#![allow(
    dead_code,
    unreachable_pub,
    reason = "each test file uses part of this module"
)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a panic is how a test fails"
)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use my_drive_onedrive::{
    AccountIdentity, AccountKind, BUILTIN_CLIENT_ID, BrowserSignIn, ClientId, DriveType,
    IdentityParts, OAuthClient, PERSONAL_ACCOUNTS_TENANT, RefreshToken, Session, TenantId,
    TestEndpoints,
};
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// The work or school tenant of the fixtures.
pub const WORK_TENANT: &str = "11111111-2222-3333-4444-555555555555";
/// The work or school user of the fixtures (`me-work.json`), also the ID token's `oid`.
pub const WORK_USER: &str = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee";

pub const TOKEN_PATH: &str = "/common/oauth2/v2.0/token";
pub const DEVICE_CODE_PATH: &str = "/common/oauth2/v2.0/devicecode";

/// The personal account's object id in its ID tokens.
pub const PERSONAL_OID: &str = "00000000-0000-0000-0a1b-2c3d4e5f6a7b";

/// Which account the fake ID tokens are for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Account {
    Personal,
    /// The personal account, with an ID token that leaves out `oid`.
    PersonalWithoutOid,
    Work,
    /// Another user of the work tenant.
    OtherWorkUser,
}

impl Account {
    /// The stored identity of this account, as the fixtures describe it.
    pub fn identity(self) -> AccountIdentity {
        let parts = match self {
            Self::Personal | Self::PersonalWithoutOid => IdentityParts {
                kind: AccountKind::Personal,
                user_id: "0a1b2c3d4e5f6a7b".to_owned(),
                tenant_id: None,
                drive_id: "0a1b2c3d4e5f6a7b".to_owned(),
                drive_type: DriveType::Personal,
                email: "person@example.com".to_owned(),
                display_name: Some("Test Person".to_owned()),
                organisation: None,
            },
            Self::Work | Self::OtherWorkUser => IdentityParts {
                kind: AccountKind::WorkOrSchool,
                user_id: if self == Self::Work {
                    WORK_USER
                } else {
                    OTHER_WORK_USER
                }
                .to_owned(),
                tenant_id: Some(tenant(WORK_TENANT)),
                drive_id: "b!AbCdEfGhIjKlMnOpQrStUvWxYz0123456789-_AbCdEfGhIjKlMnOpQrStUvWx"
                    .to_owned(),
                drive_type: DriveType::Business,
                email: "user@contoso.example".to_owned(),
                display_name: Some("Test User".to_owned()),
                organisation: Some("Contoso Test".to_owned()),
            },
        };
        AccountIdentity::new(parts).unwrap()
    }
}

/// Another user of the work tenant.
pub const OTHER_WORK_USER: &str = "ffffffff-bbbb-cccc-dddd-eeeeeeeeeeee";

pub fn fixture(name: &str) -> String {
    let file = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    std::fs::read_to_string(&file).unwrap_or_else(|error| panic!("{}: {error}", file.display()))
}

/// An ID token as Microsoft's token endpoint returns it, for `client_id` and `account`. Its
/// signature is a placeholder: the client does not check it (oauth.rs says why).
pub fn id_token(client_id: &ClientId, account: Account) -> String {
    let (tid, oid) = match account {
        Account::Personal => (PERSONAL_ACCOUNTS_TENANT.to_string(), Some(PERSONAL_OID)),
        Account::PersonalWithoutOid => (PERSONAL_ACCOUNTS_TENANT.to_string(), None),
        Account::Work => (WORK_TENANT.to_owned(), Some(WORK_USER)),
        Account::OtherWorkUser => (WORK_TENANT.to_owned(), Some(OTHER_WORK_USER)),
    };
    let mut claims = serde_json::json!({
        "aud": client_id.to_string(),
        "iss": format!("https://login.microsoftonline.com/{tid}/v2.0"),
        "iat": 1_797_000_000,
        "nbf": 1_797_000_000,
        "exp": 1_797_003_600,
        "tid": tid,
        "sub": "fake-subject",
        "ver": "2.0",
    });
    if let Some(oid) = oid {
        claims["oid"] = oid.into();
    }
    format!(
        "{}.{}.ZmFrZS1zaWduYXR1cmU",
        URL_SAFE_NO_PAD.encode(br#"{"typ":"JWT","alg":"RS256","kid":"fake-key"}"#),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    )
}

/// A token fixture with its ID token filled in.
pub fn token_fixture(name: &str, client_id: &ClientId, account: Account) -> String {
    fixture(name).replace("__ID_TOKEN__", &id_token(client_id, account))
}

pub fn json(status: u16, body: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body.to_owned(), "application/json")
}

/// The fake server and a client pointed at it.
pub struct FakeMicrosoft {
    pub server: MockServer,
    pub oauth: OAuthClient,
}

impl FakeMicrosoft {
    pub async fn start() -> Self {
        Self::start_with(BUILTIN_CLIENT_ID).await
    }

    pub async fn start_with(client_id: ClientId) -> Self {
        let server = MockServer::start().await;
        let base = format!("{}/", server.uri());
        let oauth = OAuthClient::for_tests(
            client_id,
            TestEndpoints {
                login: base.clone(),
                graph: base,
            },
        )
        .unwrap();
        Self { server, oauth }
    }

    pub fn client_id(&self) -> ClientId {
        *self.oauth.client_id()
    }

    /// The token endpoint answers a refresh with `answer`, `times` times at most.
    pub async fn on_refresh(&self, answer: ResponseTemplate, times: u64) {
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .and(body_string_contains("grant_type=refresh_token"))
            .respond_with(answer)
            .up_to_n_times(times)
            .expect(times)
            .mount(&self.server)
            .await;
    }

    /// Graph answers `GET /v1.0/{graph_path}` with `answer` when the bearer token is `token`.
    pub async fn on_graph(&self, graph_path: &str, token: &str, answer: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(format!("/v1.0/{graph_path}")))
            .and(header("authorization", format!("Bearer {token}").as_str()))
            .respond_with(answer)
            .mount(&self.server)
            .await;
    }

    /// The identity calls of an account, for access token `token`.
    pub async fn on_identity(&self, account: Account, token: &str) {
        match account {
            Account::Personal | Account::PersonalWithoutOid => {
                self.on_graph("me", token, json(200, &fixture("me-personal.json")))
                    .await;
                self.on_graph(
                    "me/drive",
                    token,
                    json(200, &fixture("drive-personal.json")),
                )
                .await;
            }
            Account::Work | Account::OtherWorkUser => {
                self.on_graph("me", token, json(200, &fixture("me-work.json")))
                    .await;
                self.on_graph("me/drive", token, json(200, &fixture("drive-work.json")))
                    .await;
                self.on_graph(
                    "organization",
                    token,
                    json(200, &fixture("organization.json")),
                )
                .await;
            }
        }
    }

    /// A session as if signed in already, with access token `fake-access-token-1`.
    pub async fn signed_in_session(&self, account: Account) -> (Session, Rotations) {
        let answer = token_fixture("token.json", &self.client_id(), account);
        self.signed_in_session_with(&answer).await
    }

    /// A session signed in with the token endpoint's answer `answer`.
    pub async fn signed_in_session_with(&self, answer: &str) -> (Session, Rotations) {
        let attempt = self
            .oauth
            .start_browser_sign_in(&my_drive_onedrive::BrowserSignInOptions::default())
            .await
            .unwrap();
        let request = AuthorizeRequest::from(&attempt);
        Mock::given(method("POST"))
            .and(path(TOKEN_PATH))
            .and(body_string_contains("grant_type=authorization_code"))
            .respond_with(json(200, answer))
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
        let finish = tokio::spawn(attempt.finish());
        let reply = request.redirect_with_code("fake-code").await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        let tokens = finish.await.unwrap().unwrap();
        let rotations = Rotations::default();
        assert_eq!(tokens.client_id(), self.oauth.client_id());
        let session = Session::new(tokens, rotations.callback());
        (session, rotations)
    }

    /// A session from a stored refresh token of `account`, as the daemon starts it.
    pub fn stored_session(&self, account: Account, refresh_token: &str) -> (Session, Rotations) {
        let rotations = Rotations::default();
        let session = Session::from_refresh_token(
            self.oauth.clone(),
            self.oauth.client_id(),
            RefreshToken::new(refresh_token.to_owned()),
            &account.identity(),
            rotations.callback(),
        )
        .unwrap();
        (session, rotations)
    }
}

/// The refresh tokens a session handed to its rotation callback.
#[derive(Clone, Default)]
pub struct Rotations(Arc<Mutex<Vec<String>>>);

impl Rotations {
    pub fn callback(&self) -> impl Fn(&RefreshToken) + Send + Sync + 'static {
        let seen = Arc::clone(&self.0);
        move |token: &RefreshToken| {
            seen.lock().unwrap().push(token.expose_secret().to_owned());
        }
    }

    pub fn seen(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// What the fake browser reads from a sign-in address.
#[derive(Debug)]
pub struct AuthorizeRequest {
    pub params: HashMap<String, String>,
    pub port: u16,
}

impl AuthorizeRequest {
    pub fn from(attempt: &BrowserSignIn) -> Self {
        let url = url::Url::parse(attempt.sign_in_url().as_str()).unwrap();
        let params: HashMap<String, String> = url.query_pairs().into_owned().collect();
        let redirect = url::Url::parse(&params["redirect_uri"]).unwrap();
        assert_eq!(redirect.host_str(), Some("localhost"));
        let port = redirect.port().unwrap();
        Self { params, port }
    }

    pub fn state(&self) -> &str {
        &self.params["state"]
    }

    /// The browser comes back with `query` (already encoded), to 127.0.0.1.
    pub async fn redirect(&self, query: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).await.unwrap();
        let request = format!(
            "GET /?{query} HTTP/1.1\r\nHost: localhost:{}\r\nUser-Agent: Mozilla/5.0 (fake browser)\r\nAccept: text/html\r\nConnection: keep-alive\r\n\r\n",
            self.port
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).await.unwrap();
        String::from_utf8(reply).unwrap()
    }

    pub async fn redirect_with_code(&self, code: &str) -> String {
        let query = form(&[
            ("code", code),
            ("state", self.state()),
            ("session_state", "fake"),
        ]);
        self.redirect(&query).await
    }

    pub async fn redirect_with_error(&self, error: &str, description: &str) -> String {
        let query = form(&[
            ("error", error),
            ("error_description", description),
            ("state", self.state()),
        ]);
        self.redirect(&query).await
    }
}

pub fn form(pairs: &[(&str, &str)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

/// The form fields of a request body.
pub fn form_fields(request: &Request) -> HashMap<String, String> {
    form_urlencoded::parse(&request.body).into_owned().collect()
}

/// Matches a token request whose `code_verifier` hashes to `challenge` (RFC 7636 `S256`): the
/// fake server checks PKCE the way Microsoft does.
pub struct PkceMatches {
    pub challenge: String,
}

impl wiremock::Match for PkceMatches {
    fn matches(&self, request: &Request) -> bool {
        form_fields(request)
            .get("code_verifier")
            .is_some_and(|verifier| {
                URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes())) == self.challenge
            })
    }
}

pub fn tenant(text: &str) -> TenantId {
    TenantId::parse(text).unwrap()
}
