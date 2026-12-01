//! A fake Gmail API for tests, behind the `test-util` feature.
//!
//! ```
//! # tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
//! use mymcps_builtin::BuiltinEnv;
//! use mymcps_core::TestCore;
//! use mymcps_gmail::testing::{FakeGmail, gmail_context};
//! use serde_json::Map;
//!
//! let gmail = FakeGmail::new();
//! let core = TestCore::new().await;
//! let env = BuiltinEnv::new(core.core.clone()).with_fetcher(gmail.fetcher());
//!
//! let definition = mymcps_gmail::definition();
//! let mymcps_builtin::BuiltinMcpDefinition::Oauth { provider, .. } = &definition else { unreachable!() };
//! let profile = provider.tool("get_profile").unwrap().run(Map::new(), gmail_context(env)).await.unwrap();
//!
//! assert_eq!(profile["email_address"], "ada@example.com");
//! assert_eq!(gmail.requests()[0].url.path(), "/gmail/v1/users/me/profile");
//! # });
//! ```

use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE, URL_SAFE_NO_PAD};
use http::{HeaderMap, Method, StatusCode};
use mymcps_builtin::{BuiltinEnv, BuiltinToolContext};
use mymcps_net::{CannedResponse, Fetcher, SentRequest};
use serde_json::{Value, json};
use url::Url;

use crate::{COMPOSE_SCOPE, MODIFY_SCOPE, READ_SCOPE, SEND_SCOPE};

pub const ACCESS_TOKEN: &str = "google-access-token";
pub const ALL_SCOPES: [&str; 4] = [READ_SCOPE, COMPOSE_SCOPE, MODIFY_SCOPE, SEND_SCOPE];

const ORIGIN: &str = "https://gmail.googleapis.com";
const ACCOUNT_PATH: &str = "/gmail/v1/users/me/";

/// A request the fake received.
#[derive(Debug, Clone)]
pub struct GmailTestRequest {
    pub method: Method,
    pub url: Url,
    pub headers: HeaderMap,
    pub json: Option<Value>,
}

impl GmailTestRequest {
    fn of(request: &SentRequest) -> Self {
        let body = request.text();
        Self {
            method: request.method.clone(),
            url: request.url.clone(),
            headers: request.headers.clone(),
            json: (!body.is_empty()).then(|| serde_json::from_str(&body).unwrap_or(Value::Null)),
        }
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    }

    /// The path below the account, such as `messages/18c`.
    pub fn path(&self) -> &str {
        self.url
            .path()
            .strip_prefix(ACCOUNT_PATH)
            .unwrap_or_default()
    }

    /// Every value of a query parameter, in order.
    pub fn query(&self, name: &str) -> Vec<String> {
        self.url
            .query_pairs()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .collect()
    }

    /// The mail handed over in `raw`, in the message or in the draft sent.
    pub fn mail(&self) -> SentMail {
        let json = self.json.as_ref().unwrap_or(&Value::Null);
        let raw = json["raw"]
            .as_str()
            .or_else(|| json["message"]["raw"].as_str())
            .unwrap_or_default();
        let bytes = URL_SAFE_NO_PAD.decode(raw).unwrap_or_default();
        SentMail(String::from_utf8(bytes).unwrap_or_default())
    }
}

/// A mail as it would travel.
#[derive(Debug, Clone)]
pub struct SentMail(pub String);

impl SentMail {
    /// The headers of the mail, unfolded.
    pub fn headers(&self) -> Vec<(String, String)> {
        let head = self.0.split("\r\n\r\n").next().unwrap_or_default();
        head.replace("\r\n ", " ")
            .split("\r\n")
            .filter_map(|line| line.split_once(": "))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers()
            .into_iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value)
    }

    /// The decoded text of each part of this type.
    pub fn texts(&self, content_type: &str) -> Vec<String> {
        let opening = format!(
            "Content-Type: {content_type}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
        );
        self.0
            .split(&opening)
            .skip(1)
            .map(|after| {
                let encoded = after.split("\r\n--").next().unwrap_or_default();
                let bytes = STANDARD
                    .decode(encoded.replace("\r\n", ""))
                    .unwrap_or_default();
                String::from_utf8(bytes).unwrap_or_default()
            })
            .collect()
    }
}

/// A JSON answer of Google.
pub fn google_json(body: &Value, status: u16) -> CannedResponse {
    CannedResponse::json(StatusCode::from_u16(status).unwrap_or(StatusCode::OK), body)
}

/// A refusal as Google APIs word it. `reason` goes in both places Google puts
/// one: `errors` for the old reasons, `details` for the new ones.
pub fn google_failure(status: u16, code: &str, reason: &str, message: &str) -> CannedResponse {
    google_json(
        &json!({
            "error": {
                "code": status,
                "message": message,
                "status": code,
                "errors": [{ "message": message, "domain": "global", "reason": reason }],
                "details": [{ "@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": reason, "domain": "googleapis.com" }],
            },
        }),
        status,
    )
}

/// Answers shaped like the real Gmail API's.
pub mod fixtures {
    use serde_json::{Value, json};

    use super::{Engine, URL_SAFE};

    /// A part that holds `text`, padded as Gmail pads it.
    pub fn text_part(mime_type: &str, text: &str) -> Value {
        json!({
            "partId": "0",
            "mimeType": mime_type,
            "filename": "",
            "headers": [{ "name": "Content-Type", "value": format!("{mime_type}; charset=\"UTF-8\"") }],
            "body": { "size": text.len(), "data": URL_SAFE.encode(text) },
        })
    }

    pub fn file_part(filename: &str, mime_type: &str, size: usize) -> Value {
        json!({
            "partId": "1",
            "mimeType": mime_type,
            "filename": filename,
            "headers": [{ "name": "Content-Disposition", "value": format!("attachment; filename=\"{filename}\"") }],
            "body": { "attachmentId": "ANGjdJ8", "size": size },
        })
    }

    /// A message whose content is `parts`.
    pub fn message_of(id: &str, parts: Vec<Value>) -> Value {
        json!({
            "id": id,
            "threadId": "18thread",
            "labelIds": ["INBOX", "UNREAD"],
            "snippet": "Tom &amp; I can&#39;t wait",
            "historyId": "1234",
            "internalDate": "1764583200000",
            "sizeEstimate": 4321,
            "payload": {
                "partId": "",
                "mimeType": "multipart/mixed",
                "filename": "",
                "headers": [
                    { "name": "From", "value": "Bob <bob@example.com>" },
                    { "name": "To", "value": "ada@example.com" },
                    { "name": "Subject", "value": "Déjeuner" },
                    { "name": "Message-Id", "value": "<m2@mail.example.com>" },
                    { "name": "In-Reply-To", "value": "<m1@mail.example.com>" },
                    { "name": "References", "value": "<m0@mail.example.com>\r\n <m1@mail.example.com>" },
                ],
                "body": { "size": 0 },
                "parts": parts,
            },
        })
    }

    pub fn message(id: &str) -> Value {
        message_of(
            id,
            vec![
                json!({
                    "mimeType": "multipart/alternative",
                    "filename": "",
                    "body": { "size": 0 },
                    "parts": [
                        text_part("text/plain", "On déjeune ?\r\n\r\n\r\n\r\nBob"),
                        text_part("text/html", "<p>On déjeune ?</p><p>Bob</p>"),
                    ],
                }),
                file_part("menu.pdf", "application/pdf", 2048),
            ],
        )
    }

    pub fn draft(id: &str) -> Value {
        json!({ "id": id, "message": message("18draft") })
    }

    pub fn labels() -> Value {
        json!({ "labels": [
            { "id": "INBOX", "name": "INBOX", "type": "system", "messageListVisibility": "hide", "labelListVisibility": "labelShow" },
            { "id": "Label_12", "name": "Clients/Acme", "type": "user" },
        ] })
    }

    pub fn profile() -> Value {
        json!({ "emailAddress": "ada@example.com", "messagesTotal": 1200, "threadsTotal": 800, "historyId": "1234" })
    }
}

/// What Google answers when a test has nothing to say about a request.
fn default_answer(request: &GmailTestRequest) -> CannedResponse {
    let segments: Vec<&str> = request.path().split('/').collect();
    let ok = |body: Value| google_json(&body, 200);
    match (request.method.as_str(), segments.as_slice()) {
        ("GET", ["profile"]) => ok(fixtures::profile()),
        ("GET", ["labels"]) => ok(fixtures::labels()),
        ("POST", ["labels"]) => {
            let mut label = request.json.clone().unwrap_or_default();
            label["id"] = json!("Label_13");
            label["type"] = json!("user");
            ok(label)
        }
        ("GET", ["messages"]) => ok(json!({
            "messages": [{ "id": "18a", "threadId": "18thread" }, { "id": "18b", "threadId": "18thread" }],
            "nextPageToken": "0987",
            "resultSizeEstimate": 40,
        })),
        ("POST", ["messages", "send"]) => {
            ok(json!({ "id": "18sent", "threadId": "18thread", "labelIds": ["SENT"] }))
        }
        ("GET", ["messages", id]) => ok(fixtures::message(id)),
        ("POST", ["messages", id, "modify" | "trash" | "untrash"]) => {
            ok(json!({ "id": id, "threadId": "18thread", "labelIds": ["STARRED"] }))
        }
        ("GET", ["threads"]) => ok(json!({
            "threads": [{ "id": "18thread", "snippet": "Tom &amp; I", "historyId": "1234" }],
            "resultSizeEstimate": 1,
        })),
        ("GET", ["threads", id]) => ok(
            json!({ "id": id, "historyId": "1234", "messages": [fixtures::message("18a"), fixtures::message("18b")] }),
        ),
        ("POST", ["threads", id, "modify"]) => {
            ok(json!({ "id": id, "messages": [{ "id": "18a", "threadId": id }] }))
        }
        ("GET", ["drafts"]) => ok(
            json!({ "drafts": [{ "id": "r-12", "message": { "id": "18draft", "threadId": "18thread" } }] }),
        ),
        ("POST", ["drafts", "send"]) => {
            ok(json!({ "id": "18sent", "threadId": "18thread", "labelIds": ["SENT"] }))
        }
        ("POST", ["drafts"]) => ok(
            json!({ "id": "r-13", "message": { "id": "18new", "threadId": "18thread", "labelIds": ["DRAFT"] } }),
        ),
        ("GET", ["drafts", id]) => ok(fixtures::draft(id)),
        ("PUT", ["drafts", id]) => ok(
            json!({ "id": id, "message": { "id": "18edited", "threadId": "18thread", "labelIds": ["DRAFT"] } }),
        ),
        ("DELETE", ["drafts" | "labels", _]) => CannedResponse::new(StatusCode::NO_CONTENT),
        _ => google_failure(
            404,
            "NOT_FOUND",
            "notFound",
            "Requested entity was not found.",
        ),
    }
}

type Requests = Arc<Mutex<Vec<GmailTestRequest>>>;

/// A fake Gmail API. It answers the requests of the fetcher it hands out,
/// remembers them, and lets any other request fail as one the network could
/// not carry.
#[derive(Clone)]
pub struct FakeGmail {
    requests: Requests,
    fetcher: Fetcher,
}

impl Default for FakeGmail {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeGmail {
    /// A Gmail that gives its default answers.
    pub fn new() -> Self {
        Self::responding(|_| None)
    }

    /// `respond` handles the cases a test cares about and returns `None` to
    /// fall back to the default answers.
    pub fn responding(
        respond: impl Fn(&GmailTestRequest) -> Option<CannedResponse> + Send + Sync + 'static,
    ) -> Self {
        let requests = Requests::default();
        let fetcher = Fetcher::offline().answering({
            let requests = requests.clone();
            move |sent| {
                if sent.url.origin().ascii_serialization() != ORIGIN {
                    return None;
                }
                let request = GmailTestRequest::of(sent);
                requests
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(request.clone());
                Some(respond(&request).unwrap_or_else(|| default_answer(&request)))
            }
        });
        Self { requests, fetcher }
    }

    /// What reaches this Google instead of the network: give it to `BuiltinEnv::with_fetcher`.
    pub fn fetcher(&self) -> Fetcher {
        self.fetcher.clone()
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<GmailTestRequest> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// What a tool of a connected Gmail MCP runs with, signed in with every permission.
pub fn gmail_context(env: BuiltinEnv) -> Arc<BuiltinToolContext> {
    gmail_context_with(env, &ALL_SCOPES)
}

/// [`gmail_context`], signed in with these permissions only.
pub fn gmail_context_with(env: BuiltinEnv, scopes: &[&str]) -> Arc<BuiltinToolContext> {
    Arc::new(BuiltinToolContext {
        env,
        mcp_id: 1,
        access_token: ACCESS_TOKEN.to_owned(),
        granted_scopes: Some(scopes.iter().map(|scope| (*scope).to_owned()).collect()),
        settings: Default::default(),
    })
}
