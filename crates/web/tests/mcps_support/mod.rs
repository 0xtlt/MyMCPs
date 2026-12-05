//! What the tests of the MCPs page share: an upstream whose requests are
//! answered by a closure (as the TypeScript tests replaced `fetch`), name
//! resolution without the network, and a few helpers to read what a
//! response and the database hold. After `crates/upstream/tests/support`.
#![allow(dead_code)]

use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use http::{HeaderMap, StatusCode};
use mymcps_core::models::Mcp;
use mymcps_net::{AddressGuard, CannedResponse, Fetcher, Resolver, SentRequest};
use mymcps_web::testing::{TestApp, TestRequest, TestResponse};
use serde_json::{Value, json};
use url::Url;

pub const CALLBACK: &str = "http://localhost:3333/mcps/oauth/callback";

/// Every name resolves to a public address: the mocked providers have no DNS
/// records, and no test may depend on the network.
struct EveryNameIsPublic;

#[async_trait::async_trait]
impl Resolver for EveryNameIsPublic {
    async fn lookup(&self, _hostname: &str) -> io::Result<Vec<IpAddr>> {
        Ok(vec!["203.0.113.10".parse().unwrap()])
    }
}

pub fn public_names() -> AddressGuard {
    AddressGuard::new(Arc::new(EveryNameIsPublic))
}

/// One request the gateway sent.
#[derive(Debug, Clone)]
pub struct Call {
    pub method: String,
    pub url: String,
    pub body: String,
    pub headers: HeaderMap,
}

impl Call {
    fn of(request: &SentRequest) -> Self {
        Self {
            method: request.method.to_string(),
            url: request.url.to_string(),
            body: request.text(),
            headers: request.headers.clone(),
        }
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
    }

    pub fn parsed(&self) -> Url {
        Url::parse(&self.url).unwrap()
    }

    pub fn origin(&self) -> String {
        self.parsed().origin().ascii_serialization()
    }

    pub fn hostname(&self) -> String {
        self.parsed().host_str().unwrap().to_owned()
    }

    pub fn path(&self) -> String {
        self.parsed().path().to_owned()
    }

    /// The body as JSON, `null` when it is not.
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    /// A parameter of a form body.
    pub fn form(&self, name: &str) -> Option<String> {
        url::form_urlencoded::parse(self.body.as_bytes())
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    }

    /// Every parameter of a form body, in the order sent.
    pub fn form_pairs(&self) -> Vec<(String, String)> {
        url::form_urlencoded::parse(self.body.as_bytes())
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect()
    }
}

/// Every request sent so far, in order.
#[derive(Debug, Clone, Default)]
pub struct Calls(Arc<Mutex<Vec<Call>>>);

impl Calls {
    pub fn all(&self) -> Vec<Call> {
        self.0.lock().unwrap().clone()
    }

    pub fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn with_path(&self, path: &str) -> Vec<Call> {
        self.all()
            .into_iter()
            .filter(|call| call.path() == path)
            .collect()
    }

    /// `METHOD url` of every request.
    pub fn lines(&self) -> Vec<String> {
        self.all()
            .iter()
            .map(|call| format!("{} {}", call.method, call.url))
            .collect()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }
}

/// A fetcher that never reaches the network: `answer` is the response to
/// every request, which is recorded first.
pub fn mock_fetch(
    answer: impl Fn(&Call) -> CannedResponse + Send + Sync + 'static,
) -> (Fetcher, Calls) {
    let calls = Calls::default();
    let fetcher = Fetcher::offline().answering({
        let calls = calls.clone();
        move |request| {
            let call = Call::of(request);
            calls.0.lock().unwrap().push(call.clone());
            Some(answer(&call))
        }
    });
    (fetcher, calls)
}

pub fn json_response(body: Value) -> CannedResponse {
    CannedResponse::json(StatusCode::OK, &body)
}

pub fn json_status(status: u16, body: Value) -> CannedResponse {
    CannedResponse::json(StatusCode::from_u16(status).unwrap(), &body)
}

pub fn status(status: u16) -> CannedResponse {
    CannedResponse::new(StatusCode::from_u16(status).unwrap())
}

pub fn not_found() -> CannedResponse {
    status(404).body("not found")
}

/// What an MCP server without a stream of its own answers: the handshake,
/// then `tools` for `tools/list`.
pub fn mcp_answer(call: &Call, tools: &Value) -> CannedResponse {
    if call.method != "POST" {
        return status(405);
    }
    let message = call.json();
    let answer = |result: Value| {
        json_response(json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }))
    };
    match message["method"].as_str() {
        Some("initialize") => answer(json!({
            "protocolVersion": message["params"]["protocolVersion"],
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "test", "version": "1.0.0" },
        })),
        Some("tools/list") => answer(json!({ "tools": tools })),
        _ => status(202),
    }
}

/// The metadata of a complete OAuth provider at `issuer`.
pub fn authorization_server(issuer: &str) -> Value {
    json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/authorize"),
        "token_endpoint": format!("{issuer}/token"),
        "registration_endpoint": format!("{issuer}/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "token_endpoint_auth_methods_supported": ["none"],
        "code_challenge_methods_supported": ["S256"],
    })
}

pub fn registered_client(client_id: &str) -> Value {
    json!({
        "client_id": client_id,
        "redirect_uris": [CALLBACK],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    })
}

/// The app around an upstream whose requests are answered by `answer`, with
/// every discovered name resolving to a public address.
pub async fn app_answering(
    answer: impl Fn(&Call) -> CannedResponse + Send + Sync + 'static,
) -> (TestApp, Calls) {
    let (fetcher, calls) = mock_fetch(answer);
    let app =
        TestApp::with_upstream(|upstream| upstream.fetcher(fetcher).address_guard(public_names()))
            .await;
    (app, calls)
}

/// The app around an upstream that answers every MCP request like a server
/// without tools, and knows no other endpoint.
pub async fn app_with_mcp_servers() -> (TestApp, Calls) {
    app_answering(|call| mcp_answer(call, &json!([]))).await
}

/// Send the request as the page's script sends an async form.
pub fn from_script(request: TestRequest<'_>) -> TestRequest<'_> {
    request
        .header("x-requested-with", "fetch")
        .header("accept", "text/html")
}

pub fn assert_redirect(response: &TestResponse, path: &str) {
    assert_eq!(response.status, StatusCode::FOUND, "{}", response.text());
    assert_eq!(response.redirect_path().as_deref(), Some(path));
}

/// The row as the database holds it now.
pub async fn find_mcp(app: &TestApp, id: i64) -> Mcp {
    Mcp::find(&*app.core.db, id).await.unwrap().unwrap()
}

pub async fn mcp_by_slug(app: &TestApp, slug: &str) -> Option<Mcp> {
    sqlx::query_as("select * from `mcps` where `slug` = ?")
        .bind(slug)
        .fetch_optional(&*app.core.db)
        .await
        .unwrap()
}

pub async fn count_mcps(app: &TestApp) -> i64 {
    sqlx::query_scalar("select count(*) from `mcps`")
        .fetch_one(&*app.core.db)
        .await
        .unwrap()
}

pub fn decrypt(app: &TestApp, column: &Option<String>) -> Option<String> {
    app.core.decrypt_secret(column.as_deref())
}

pub fn encrypt(app: &TestApp, value: &str) -> Option<String> {
    app.core.encrypt_secret(Some(value))
}

/// The saved environment of an npm MCP, decrypted, in the order saved.
pub fn environment(app: &TestApp, mcp: &Mcp) -> Vec<(String, String)> {
    mcp.npm_environment(&app.core.encryption).unwrap()
}

/// A parameter of the query of a URL.
pub fn query(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

/// The text between two markers of a page, to look at one part of it.
pub fn between<'a>(page: &'a str, start: &str, end: &str) -> &'a str {
    let from = page
        .find(start)
        .unwrap_or_else(|| panic!("{start} is not in the page"));
    let rest = &page[from..];
    let to = rest[start.len()..]
        .find(end)
        .map_or(rest.len(), |position| position + start.len());
    &rest[..to]
}

/// `/mcps` after a handler flashed an MCP to edit, followed as the browser
/// follows it: the live registry sends it on to the edit dialog of that MCP,
/// a page the server draws, with the messages of the save.
pub async fn reopened<'a>(app: &'a TestApp, registry: TestRequest<'a>) -> TestResponse {
    let sent = registry.send().await;
    assert_eq!(sent.status, StatusCode::FOUND, "{}", sent.text());
    let location = sent.location().expect("a redirect").to_string();
    assert!(
        location.starts_with("/mcps/") && location.contains("/edit"),
        "{location}"
    );
    let page = app.get(&location).session(sent.session()).send().await;
    assert_eq!(page.status, StatusCode::OK, "{location}");
    page
}

/// The rows of the live registry, each the text of its cells, by the slug
/// of its MCP.
pub fn registry_rows(page: &str) -> Vec<(String, String)> {
    use mymcps_web::testing::screens::{all, text};
    let Some(body) = page.split("<tbody>").nth(1) else {
        return Vec::new();
    };
    let body = &body[..body.find("</tbody>").unwrap_or(body.len())];
    body.split("<tr ")
        .skip(1)
        .map(|row| {
            let slug = all(row, "data-mcp")
                .first()
                .map(|(slug, _)| slug.clone())
                .unwrap_or_default();
            (slug, text(&format!("<tr {row}")))
        })
        .collect()
}

/// The names of the MCPs of the live registry, in its order.
pub fn registry_names(page: &str) -> Vec<String> {
    use mymcps_web::testing::screens::{all, text};
    all(page, "data-mcp")
        .into_iter()
        .map(|(_, element)| {
            let name = text(element);
            // Its name, then its slug.
            name.rsplit_once(' ')
                .map_or(name.clone(), |(name, _)| name.to_string())
        })
        .collect()
}

/// The value chosen in a filter of the registry: the one chip that carries
/// the attribute `name` says it (`all` when nothing is filtered).
pub fn pressed(page: &str, name: &str) -> String {
    let chips = mymcps_web::testing::screens::all(page, name);
    assert_eq!(
        chips.len(),
        1,
        "{name}: {:?}",
        chips.iter().map(|(value, _)| value).collect::<Vec<_>>()
    );
    chips[0].0.clone()
}

// --- what the live screens of an MCP draw ---------------------------------------

/// The opening tag of an element, to read its own attributes.
fn opening(element: &str) -> &str {
    &element[..element.find('>').map_or(element.len(), |end| end + 1)]
}

/// What the text box named `label` for screen readers holds.
pub fn value_of(page: &str, label: &str) -> String {
    use mymcps_web::testing::screens::{attribute, input, text};
    text(attribute(input(page, label), "value").unwrap_or_default())
}

/// The kind of text box named `label`: `text`, `password`, `url`.
pub fn input_type(page: &str, label: &str) -> String {
    use mymcps_web::testing::screens::{attribute, input};
    attribute(input(page, label), "type")
        .unwrap_or_default()
        .to_string()
}

/// The choices of a set of option cards (`data-fieldset`), in order.
pub fn choices(page: &str, group: &str) -> Vec<String> {
    use mymcps_web::testing::screens::{all, element};
    all(element(page, "data-fieldset", group), "data-choice")
        .into_iter()
        .map(|(choice, _)| choice)
        .collect()
}

/// The option card chosen in a set of them (`data-fieldset`).
pub fn chosen(page: &str, group: &str) -> String {
    use mymcps_web::testing::screens::{all, element};
    let chosen: Vec<String> = all(element(page, "data-fieldset", group), "data-choice")
        .into_iter()
        .filter(|(_, card)| opening(card).contains("data-chosen=\"true\""))
        .map(|(choice, _)| choice)
        .collect();
    assert_eq!(chosen.len(), 1, "{group}: {chosen:?}");
    chosen[0].clone()
}

/// Whether the switch of the row `name` (`data-switch-row`) is on.
pub fn switched_on(page: &str, name: &str) -> bool {
    use mymcps_web::testing::screens::element;
    let row = element(page, "data-switch-row", name);
    assert!(row.contains("data-switch="), "{name}: no switch");
    row.contains("data-switch=\"on\"")
}

/// The banners of a page, by their tone, with what they say.
pub fn banners(page: &str) -> Vec<(String, String)> {
    use mymcps_web::testing::screens::{all, text};
    all(page, "data-banner")
        .into_iter()
        .map(|(tone, banner)| (tone, text(banner)))
        .collect()
}

/// Whether a field of a form (`data-field`) is drawn.
pub fn has_field(page: &str, name: &str) -> bool {
    mymcps_web::testing::screens::find(page, "data-field", name).is_some()
}

/// The text of a field of a form (`data-field`): its label, its error, its help.
pub fn field_text(page: &str, name: &str) -> String {
    use mymcps_web::testing::screens::{element, text};
    text(element(page, "data-field", name))
}

/// The error a field of a form (`data-field`) shows.
pub fn error_of(page: &str, name: &str) -> Option<String> {
    use mymcps_web::testing::screens::{all, element, text};
    all(element(page, "data-field", name), "data-field-error")
        .first()
        .map(|(_, error)| text(error))
}

/// The button or link of a screen that does `action` (`data-action`).
pub fn action<'a>(page: &'a str, action: &str) -> Option<&'a str> {
    mymcps_web::testing::screens::find(page, "data-action", action)
}

/// The text of the part of a screen `name` (`data-section`).
pub fn section_text(page: &str, name: &str) -> String {
    use mymcps_web::testing::screens::{element, text};
    text(element(page, "data-section", name))
}

/// Whether the button `action` (`data-action`) can be used.
pub fn enabled(page: &str, name: &str) -> bool {
    let button = action(page, name).unwrap_or_else(|| panic!("{name} is not in the page"));
    !opening(button).contains("aria-disabled=\"true\"")
}
