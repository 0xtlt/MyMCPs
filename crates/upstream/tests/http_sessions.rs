//! The sessions of HTTP MCPs from one tool call to the next, with a server
//! that remembers what was done in each: `list_items` is refused until
//! `read_guide` was called in the same session.

mod support;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use futures::future::{BoxFuture, join_all};
use mymcps_core::TestCore;
use mymcps_core::models::{AccessToken, Mcp, McpAuthType};
use mymcps_net::{AddressGuard, Fetcher};
use mymcps_upstream::{HttpSessionLimits, SessionOwner, Upstream, UpstreamError};
use serde_json::{Value, json};
use support::*;
use tokio::time::Instant;

const GUIDE_REQUIRED: &str = "guide_required";
const SECOND: Duration = Duration::from_secs(1);

/// How the server answers a method, for a test that needs a fault.
#[derive(Debug, Clone, Copy)]
enum Fault {
    /// An HTTP status, with a body that quotes the session id.
    Status(u16),
    /// A JSON-RPC error, with a message that quotes the session id.
    Rpc(i64),
    /// An HTTP status, with a body that quotes the session id and a header
    /// that names another session.
    Renamed(u16),
    Silent,
}

/// How long a server has to answer a ping.
const PING_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Memory {
    /// How long `long_task` takes.
    long_task: Duration,
    opened: usize,
    sessions: HashMap<String, Session>,
    /// By method, or by tool.
    faults: HashMap<&'static str, Fault>,
    /// The id of every session, instead of one that counts them.
    session_id: Option<&'static str>,
    /// A fault also quotes the credentials of the request.
    quotes_credentials: bool,
    /// The session of every tool call that arrived, with its tool.
    calls: Vec<(String, String)>,
}

struct Session {
    /// The credentials it was opened with. Any others are a leak.
    opened_with: Vec<Option<String>>,
    guide_read: bool,
    request_ids: HashSet<String>,
}

struct StatefulServer {
    http: LocalServer,
    memory: Arc<Mutex<Memory>>,
}

impl StatefulServer {
    async fn start() -> Self {
        let memory: Arc<Mutex<Memory>> = Arc::default();
        let http = local_server(answering(&memory)).await;
        Self { http, memory }
    }

    /// The server in memory, and the fetcher that reaches it.
    fn start_in_memory() -> (Self, Fetcher) {
        let memory: Arc<Mutex<Memory>> = Arc::default();
        let (http, fetcher) = memory_server(answering(&memory));
        (Self { http, memory }, fetcher)
    }

    fn long_task_takes(&self, duration: Duration) {
        self.memory.lock().unwrap().long_task = duration;
    }

    /// `name`: a method, or a tool.
    fn fail(&self, name: &'static str, fault: Fault) {
        self.memory.lock().unwrap().faults.insert(name, fault);
    }

    fn recover(&self) {
        self.memory.lock().unwrap().faults.clear();
    }

    fn end_sessions(&self) {
        self.memory.lock().unwrap().sessions.clear();
    }

    fn opened(&self) -> usize {
        self.memory.lock().unwrap().opened
    }

    fn calls(&self) -> Vec<(String, String)> {
        self.memory.lock().unwrap().calls.clone()
    }

    fn calls_of(&self, tool: &str) -> usize {
        self.calls().iter().filter(|(_, sent)| sent == tool).count()
    }

    fn methods(&self) -> Vec<String> {
        self.http
            .requests()
            .iter()
            .filter(|request| request.method == "POST")
            .map(|request| request.json()["method"].as_str().unwrap().to_owned())
            .collect()
    }
}

/// The server does one thing at a time: a long task holds up the others.
fn answering(
    memory: &Arc<Mutex<Memory>>,
) -> impl Fn(Received) -> BoxFuture<'static, axum::response::Response> + Clone + Send + Sync + 'static
{
    let memory = Arc::clone(memory);
    let turn: Arc<tokio::sync::Mutex<()>> = Arc::default();
    move |request| {
        let (memory, turn) = (Arc::clone(&memory), Arc::clone(&turn));
        Box::pin(async move {
            let answer = {
                let _turn = turn.lock().await;
                if request.body.contains("long_task") {
                    let duration = memory.lock().unwrap().long_task;
                    tokio::time::sleep(duration).await;
                }
                answer(&memory, &request)
            };
            match answer {
                Some(answer) => answer,
                None => std::future::pending().await,
            }
        })
    }
}

fn credentials(request: &Received) -> Vec<Option<String>> {
    let mut sent = vec![Some(request.target.clone())];
    for name in ["authorization", "x-api-key"] {
        sent.push(request.header(name).map(str::to_owned));
    }
    sent
}

/// `None`: no answer at all.
fn answer(memory: &Mutex<Memory>, request: &Received) -> Option<axum::response::Response> {
    if request.method != "POST" {
        return Some(respond(405, &[], Body::empty()));
    }
    let mut memory = memory.lock().unwrap();
    let message = request.json();
    let method = message["method"].as_str().unwrap();
    let result = |result: Value| {
        json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }).to_string()
    };
    if method == "initialize" {
        memory.opened += 1;
        let id = memory.session_id.map_or_else(
            || format!("session-secret-{}", memory.opened),
            str::to_owned,
        );
        memory.sessions.insert(
            id.clone(),
            Session {
                opened_with: credentials(request),
                guide_read: false,
                request_ids: HashSet::from([message["id"].to_string()]),
            },
        );
        return Some(respond(
            200,
            &[
                ("Content-Type", "application/json"),
                ("Mcp-Session-Id", id.as_str()),
            ],
            result(json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "stateful", "version": "1.0.0" },
            })),
        ));
    }
    let id = request.header("mcp-session-id").unwrap().to_owned();
    if method == "tools/call" {
        let tool = message["params"]["name"].as_str().unwrap().to_owned();
        memory.calls.push((id.clone(), tool));
    }
    let mut said = format!("no luck in {id}");
    if memory.quotes_credentials {
        // Without the scheme, which would give it away by its shape.
        let sent = request.header("authorization").unwrap();
        let credential = sent.trim_start_matches("Bearer ");
        said = format!("{said} with {credential} {credential}-and-session");
    }
    let fault = memory.faults.get(method).or_else(|| {
        let tool = message["params"]["name"].as_str()?;
        memory.faults.get(tool)
    });
    match fault {
        Some(Fault::Status(status)) => return Some(respond(*status, &[], said)),
        Some(Fault::Renamed(status)) => {
            let headers = [("Mcp-Session-Id", "another-session")];
            return Some(respond(*status, &headers, said));
        }
        Some(Fault::Rpc(code)) => {
            return Some(respond_json(
                200,
                json!({
                    "jsonrpc": "2.0",
                    "id": message["id"],
                    "error": { "code": code, "message": said },
                }),
            ));
        }
        Some(Fault::Silent) => return None,
        None => {}
    }
    let Some(session) = memory.sessions.get_mut(&id) else {
        return Some(respond(404, &[], format!("unknown session {id}")));
    };
    assert_eq!(
        session.opened_with,
        credentials(request),
        "a session was used with other credentials"
    );
    if message.get("id").is_none() {
        return Some(respond(202, &[], Body::empty()));
    }
    assert!(
        session.request_ids.insert(message["id"].to_string()),
        "a request id was used twice in a session"
    );
    let text = match (method, message["params"]["name"].as_str()) {
        ("ping", _) => {
            return Some(respond(
                200,
                &[("Content-Type", "application/json")],
                result(json!({})),
            ));
        }
        (_, Some("read_guide")) => {
            session.guide_read = true;
            "the guide"
        }
        _ if session.guide_read => "the items",
        _ => GUIDE_REQUIRED,
    };
    Some(respond(
        200,
        &[("Content-Type", "application/json")],
        result(json!({ "content": [{ "type": "text", "text": text }] })),
    ))
}

fn upstream_keeping(core: &TestCore, limits: HttpSessionLimits, fetcher: Fetcher) -> Arc<Upstream> {
    Upstream::builder(core.core.clone(), Default::default())
        .fetcher(fetcher)
        .address_guard(AddressGuard::system())
        .http_session_limits(limits)
        .build()
}

fn owner(token_id: i64, user_id: i64) -> SessionOwner {
    SessionOwner::from(&AccessToken {
        id: token_id,
        created_by: user_id,
        team_id: 1,
        ..Default::default()
    })
}

struct Fixture {
    core: TestCore,
    server: StatefulServer,
    upstream: Arc<Upstream>,
    mcp: Mcp,
    owner: SessionOwner,
}

impl Fixture {
    async fn new() -> Self {
        Self::keeping(HttpSessionLimits::default()).await
    }

    async fn keeping(limits: HttpSessionLimits) -> Self {
        Self::with(StatefulServer::start().await, Fetcher::shared(), limits).await
    }

    /// With a clock that jumps to the next deadline once nothing is left to
    /// do before it. Only for calls that do not reach the database, which
    /// works in a thread of its own the clock would not wait for.
    async fn in_virtual_time() -> Self {
        let (server, fetcher) = StatefulServer::start_in_memory();
        let fixture = Self::with(server, fetcher, HttpSessionLimits::default()).await;
        tokio::time::pause();
        fixture
    }

    async fn with(server: StatefulServer, fetcher: Fetcher, limits: HttpSessionLimits) -> Self {
        let core = TestCore::new().await;
        let bearer = encrypt(&core, "first-credential");
        let mcp = create_mcp(&core, |mcp| {
            mcp.http_url = Some(server.http.url("/mcp"));
            mcp.auth_type = McpAuthType::Bearer;
            mcp.auth_bearer = bearer;
            mcp.tool_timeout_seconds = Some(1);
        })
        .await;
        Self {
            upstream: upstream_keeping(&core, limits, fetcher),
            core,
            server,
            mcp,
            owner: owner(1, 1),
        }
    }

    async fn call_as(&self, owner: &SessionOwner, tool: &str) -> Result<String, UpstreamError> {
        let mut mcp = self.mcp.clone();
        self.upstream
            .call_tool_as(owner, &mut mcp, tool, None)
            .await
            .map(|result| result["content"][0]["text"].as_str().unwrap().to_owned())
    }

    async fn call(&self, tool: &str) -> Result<String, UpstreamError> {
        self.call_as(&self.owner, tool).await
    }

    async fn read_guide(&self) {
        assert_eq!(self.call("read_guide").await.unwrap(), "the guide");
    }

    async fn items(&self) -> String {
        self.call("list_items").await.unwrap()
    }
}

#[tokio::test]
async fn the_next_call_goes_on_with_the_session() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    assert_eq!(fixture.items().await, "the items");
    assert_eq!(fixture.items().await, "the items");

    assert_eq!(fixture.server.opened(), 1);
    assert_eq!(
        fixture.server.methods(),
        [
            "initialize",
            "notifications/initialized",
            "tools/call",
            "ping",
            "tools/call",
            "ping",
            "tools/call",
        ]
    );
    let requests = fixture.server.http.requests();
    let last = requests.last().unwrap();
    assert!(last.header("mcp-protocol-version").is_some());
}

#[tokio::test]
async fn a_call_for_nobody_shares_no_session() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    let result = fixture
        .upstream
        .call_tool(&mut fixture.mcp.clone(), "list_items", None)
        .await
        .unwrap();
    assert_eq!(result["content"][0]["text"], GUIDE_REQUIRED);
    // Nor does it take the place of the one that is kept.
    assert_eq!(fixture.items().await, "the items");
}

#[tokio::test]
async fn another_grant_person_team_or_mcp_has_a_session_of_its_own() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;

    let token = AccessToken {
        id: 1,
        created_by: 1,
        team_id: 1,
        ..Default::default()
    };
    for other in [
        AccessToken {
            id: 2,
            ..token.clone()
        },
        AccessToken {
            created_by: 2,
            ..token.clone()
        },
        AccessToken {
            team_id: 2,
            ..token.clone()
        },
        AccessToken {
            created_at: token.created_at + chrono::Duration::days(1),
            ..token.clone()
        },
    ] {
        assert_eq!(
            fixture
                .call_as(&SessionOwner::from(&other), "list_items")
                .await
                .unwrap(),
            GUIDE_REQUIRED
        );
    }

    let mut same_server = fixture.mcp.clone();
    same_server.id += 1;
    let result = fixture
        .upstream
        .call_tool_as(&fixture.owner, &mut same_server, "list_items", None)
        .await
        .unwrap();
    assert_eq!(result["content"][0]["text"], GUIDE_REQUIRED);

    assert_eq!(fixture.items().await, "the items");
}

#[tokio::test]
async fn a_change_of_how_the_mcp_is_reached_drops_the_session() {
    type Change = fn(&TestCore, &mut Mcp);
    let changes: [(&str, Change); 5] = [
        ("credential", |core, mcp| {
            mcp.auth_bearer = encrypt(core, "second-credential");
        }),
        ("URL", |_, mcp| {
            mcp.http_url = mcp.http_url.as_ref().map(|url| format!("{url}?v=2"));
        }),
        ("kind of authentication", |core, mcp| {
            mcp.auth_type = McpAuthType::Header;
            mcp.auth_header_name = Some("X-Api-Key".into());
            mcp.auth_header_value = encrypt(core, "first-credential");
        }),
        ("sign-in made again", |_, mcp| mcp.renew_oauth_generation()),
        ("team", |_, mcp| mcp.team_id += 1),
    ];
    for (name, change) in changes {
        let mut fixture = Fixture::new().await;
        fixture.read_guide().await;
        assert_eq!(fixture.items().await, "the items", "{name}");
        let before = fixture.mcp.clone();

        change(&fixture.core, &mut fixture.mcp);
        assert_eq!(fixture.items().await, GUIDE_REQUIRED, "{name}");
        // Coming back to what it was does not bring the session back.
        fixture.mcp = before;
        assert_eq!(fixture.items().await, GUIDE_REQUIRED, "{name}");
        assert_eq!(fixture.server.opened(), 3, "{name}");
    }
}

/// Ciphertext differs every time a secret is saved, the secret does not.
#[tokio::test]
async fn saving_the_same_configuration_keeps_the_session() {
    let mut fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.mcp.auth_bearer = encrypt(&fixture.core, "first-credential");
    fixture.mcp.name = "Another name".into();
    fixture.mcp.tool_timeout_seconds = Some(30);
    assert_eq!(fixture.items().await, "the items");
}

#[tokio::test]
async fn a_renewed_oauth_access_token_drops_the_session() {
    let mut fixture = Fixture::new().await;
    let later = mymcps_core::Timestamp::now() + chrono::Duration::hours(1);
    fixture.mcp.auth_type = McpAuthType::Auto;
    fixture.mcp.oauth_access_token = encrypt(&fixture.core, "oauth-first");
    fixture.mcp.oauth_token_expires_at = Some(later);
    fixture.mcp.save(&*fixture.core.db).await.unwrap();
    fixture.read_guide().await;
    assert_eq!(fixture.items().await, "the items");

    // Another call renewed it: this one still holds the row from before.
    let mut renewed = fixture.mcp.clone();
    renewed.oauth_access_token = encrypt(&fixture.core, "oauth-second");
    renewed.save(&*fixture.core.db).await.unwrap();
    fixture.mcp = renewed;
    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
}

#[tokio::test]
async fn an_idle_session_expires() {
    let fixture = Fixture::keeping(HttpSessionLimits {
        idle: Duration::from_secs(2),
        ..Default::default()
    })
    .await;
    fixture.read_guide().await;
    // Each use starts the wait again.
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(fixture.items().await, "the items");
    }
    tokio::time::sleep(Duration::from_millis(2200)).await;
    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
}

#[tokio::test]
async fn a_session_in_use_expires_at_the_end_of_its_lifetime() {
    let fixture = Fixture::keeping(HttpSessionLimits {
        lifetime: Duration::from_millis(500),
        ..Default::default()
    })
    .await;
    fixture.read_guide().await;
    let mut answers = Vec::new();
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(150)).await;
        answers.push(fixture.items().await);
    }
    assert_eq!(answers.last().unwrap(), GUIDE_REQUIRED);
}

#[tokio::test]
async fn the_session_unused_the_longest_makes_room() {
    let fixture = Fixture::keeping(HttpSessionLimits {
        capacity: 2,
        ..Default::default()
    })
    .await;
    let (first, second, third) = (owner(1, 1), owner(2, 1), owner(3, 1));
    for owner in [&first, &second] {
        fixture.call_as(owner, "read_guide").await.unwrap();
    }
    fixture.call_as(&first, "list_items").await.unwrap();
    fixture.call_as(&third, "read_guide").await.unwrap();

    for (owner, answer) in [(&first, "the items"), (&third, "the items")] {
        assert_eq!(fixture.call_as(owner, "list_items").await.unwrap(), answer);
    }
    assert_eq!(
        fixture.call_as(&second, "list_items").await.unwrap(),
        GUIDE_REQUIRED
    );
}

#[tokio::test]
async fn keeps_nothing_when_no_session_may_be_kept() {
    let fixture = Fixture::keeping(HttpSessionLimits {
        capacity: 0,
        ..Default::default()
    })
    .await;
    fixture.read_guide().await;
    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
}

#[tokio::test]
async fn a_session_the_server_ended_is_replaced_before_the_call_is_sent() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.server.end_sessions();

    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
    fixture.read_guide().await;
    assert_eq!(fixture.items().await, "the items");
    assert_eq!(fixture.server.opened(), 2);
    let tools: Vec<String> = fixture
        .server
        .calls()
        .into_iter()
        .map(|(_, tool)| tool)
        .collect();
    assert_eq!(
        tools,
        ["read_guide", "list_items", "read_guide", "list_items"]
    );
}

#[tokio::test]
async fn a_server_too_busy_to_confirm_the_session_keeps_it_and_is_sent_no_call() {
    for (fault, reason) in [
        (Fault::Status(429), "HTTP 429"),
        (Fault::Status(500), "HTTP 500"),
        (Fault::Status(503), "HTTP 503"),
        (Fault::Rpc(-32000), "JSON-RPC error -32000"),
        (Fault::Rpc(-32603), "JSON-RPC error -32603"),
    ] {
        let fixture = Fixture::new().await;
        keeps_the_session_and_sends_no_call(&fixture, fault, reason).await;
    }
}

#[tokio::test]
async fn a_server_that_never_answers_a_ping_is_waited_for_within_a_limit() {
    let fixture = Fixture::in_virtual_time().await;
    let started = Instant::now();
    keeps_the_session_and_sends_no_call(&fixture, Fault::Silent, "no answer within 30 seconds")
        .await;
    // Two calls were made while it was silent.
    let waited = started.elapsed();
    assert!(waited >= 2 * PING_TIMEOUT, "{waited:?}");
    assert!(waited < 2 * PING_TIMEOUT + SECOND, "{waited:?}");
}

async fn keeps_the_session_and_sends_no_call(fixture: &Fixture, fault: Fault, reason: &str) {
    fixture.read_guide().await;
    fixture.server.fail("ping", fault);
    for _ in 0..2 {
        let error = fixture.call("delete_item").await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "The remote MCP server could not confirm the session of the earlier calls ({reason}). This call was not sent, and the session is kept: call again in a moment."
            )
        );
        assert!(error.is_session_unconfirmed());
        assert!(
            !format!("{error:?}").contains("session-secret"),
            "{error:?}"
        );
        if !matches!(fault, Fault::Silent) {
            let logged = error.log_message();
            assert!(logged.ends_with("no luck in [REDACTED]"), "{logged}");
        }
    }
    assert_eq!(fixture.server.calls_of("delete_item"), 0, "{fault:?}");

    fixture.server.recover();
    assert_eq!(fixture.items().await, "the items", "{fault:?}");
    assert_eq!(fixture.server.opened(), 1, "{fault:?}");
}

/// Call `list_items` one second after `long_task`, which holds up the ping
/// before it. Returns the answer, and how long it took.
async fn call_during_a_long_task(
    fixture: &mut Fixture,
    long_task: Duration,
) -> (Result<String, UpstreamError>, Duration) {
    fixture.mcp.tool_timeout_seconds = Some(60);
    fixture.server.long_task_takes(long_task);
    fixture.read_guide().await;
    let (long, meanwhile) = tokio::join!(fixture.call("long_task"), async {
        tokio::time::sleep(SECOND).await;
        let started = Instant::now();
        let answer = fixture.call("list_items").await;
        (answer, started.elapsed())
    });
    assert_eq!(long.unwrap(), "the items");
    assert_eq!(fixture.server.calls_of("long_task"), 1);
    meanwhile
}

/// Over a real connection, in real time.
#[tokio::test]
async fn a_call_waits_for_a_server_that_is_busy_for_a_few_seconds() {
    let mut fixture = Fixture::new().await;
    let (answer, waited) = call_during_a_long_task(&mut fixture, Duration::from_millis(6500)).await;
    assert_eq!(answer.unwrap(), "the items");
    assert!(waited > 5 * SECOND, "{waited:?}");
    assert_eq!(fixture.server.calls_of("list_items"), 1);
    assert_eq!(fixture.server.opened(), 1);
}

#[tokio::test]
async fn a_ping_answered_just_in_time_lets_the_call_go_on_with_the_session() {
    let mut fixture = Fixture::in_virtual_time().await;
    let (answer, waited) = call_during_a_long_task(&mut fixture, PING_TIMEOUT).await;
    assert_eq!(answer.unwrap(), "the items");
    assert!(waited >= PING_TIMEOUT - SECOND, "{waited:?}");
    assert_eq!(fixture.server.calls_of("list_items"), 1);
    assert_eq!(fixture.server.opened(), 1);
}

#[tokio::test]
async fn a_server_busy_for_too_long_keeps_the_session_of_both_calls() {
    let mut fixture = Fixture::in_virtual_time().await;
    let (answer, waited) = call_during_a_long_task(&mut fixture, PING_TIMEOUT + 5 * SECOND).await;
    assert!(answer.unwrap_err().is_session_unconfirmed());
    assert!(waited < PING_TIMEOUT + SECOND, "{waited:?}");
    assert_eq!(fixture.server.calls_of("list_items"), 0);

    assert_eq!(fixture.items().await, "the items");
    assert_eq!(fixture.server.opened(), 1);
}

#[tokio::test]
async fn new_credentials_end_a_session_that_is_not_confirmed() {
    let mut fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.server.fail("ping", Fault::Status(502));
    assert!(
        fixture
            .call("list_items")
            .await
            .unwrap_err()
            .is_session_unconfirmed()
    );
    fixture.mcp.auth_bearer = encrypt(&fixture.core, "second-credential");
    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
    assert_eq!(fixture.server.opened(), 2);
}

/// Otherwise a server that never confirms it again would refuse every call
/// for as long as the agent tries.
#[tokio::test]
async fn a_session_that_is_never_confirmed_expires() {
    let fixture = Fixture::keeping(HttpSessionLimits {
        idle: Duration::from_secs(2),
        ..Default::default()
    })
    .await;
    fixture.read_guide().await;
    fixture.server.fail("ping", Fault::Status(503));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        fixture
            .call("list_items")
            .await
            .unwrap_err()
            .is_session_unconfirmed()
    );
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
}

/// 404 is what the protocol answers for a session that is over, 400 what many
/// servers do. An access that is refused does not go on with it either.
#[tokio::test]
async fn a_ping_that_is_refused_replaces_the_session() {
    for fault in [
        Fault::Status(404),
        Fault::Status(400),
        Fault::Status(401),
        Fault::Status(403),
        Fault::Rpc(-32001),
        Fault::Rpc(-32600),
    ] {
        let fixture = Fixture::new().await;
        fixture.read_guide().await;
        fixture.server.fail("ping", fault);
        assert_eq!(fixture.items().await, GUIDE_REQUIRED, "{fault:?}");
        assert_eq!(fixture.server.opened(), 2, "{fault:?}");
        assert_eq!(fixture.server.calls_of("list_items"), 1, "{fault:?}");
    }
}

#[tokio::test]
async fn an_access_that_is_refused_is_reported_as_such() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.server.fail("ping", Fault::Status(401));
    fixture
        .server
        .fail("notifications/initialized", Fault::Status(401));
    let error = fixture.call("list_items").await.unwrap_err();
    assert!(error.is_unauthorized(), "{error}");
    assert_eq!(fixture.server.calls_of("list_items"), 0);
}

#[tokio::test]
async fn a_server_that_does_not_know_ping_keeps_its_session() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.server.fail("ping", Fault::Rpc(-32601));
    assert_eq!(fixture.items().await, "the items");
}

/// Whatever a call failed with, it reached the server once. The next one goes
/// on with the session, unless it is over or the access was refused.
#[tokio::test]
async fn a_call_that_failed_is_never_sent_again() {
    for (fault, message, next) in [
        (
            Fault::Status(404),
            "The remote MCP server ended the session of the earlier calls (HTTP 404). This call was not sent again. Repeat what the session needs, then call again.",
            GUIDE_REQUIRED,
        ),
        (
            Fault::Status(500),
            "Streamable HTTP error: Error POSTing to endpoint: no luck in [REDACTED]",
            "the items",
        ),
        (
            Fault::Status(429),
            "Streamable HTTP error: Error POSTing to endpoint: no luck in [REDACTED]",
            "the items",
        ),
        (
            // What the arguments of a call can be answered with as well.
            Fault::Status(400),
            "Streamable HTTP error: Error POSTing to endpoint: no luck in [REDACTED]",
            "the items",
        ),
        (
            Fault::Status(403),
            "Streamable HTTP error: Error POSTing to endpoint: no luck in [REDACTED]",
            GUIDE_REQUIRED,
        ),
        (
            Fault::Renamed(500),
            "Streamable HTTP error: Error POSTing to endpoint: no luck in [REDACTED]",
            GUIDE_REQUIRED,
        ),
        (
            Fault::Rpc(-32000),
            "MCP error -32000: no luck in [REDACTED]",
            "the items",
        ),
        (
            Fault::Status(401),
            "MCP server returned HTTP 401. Response: no luck in [REDACTED]",
            GUIDE_REQUIRED,
        ),
        (
            Fault::Silent,
            "The remote MCP server did not answer within 1 second, the tool call timeout of this MCP.",
            "the items",
        ),
    ] {
        let fixture = Fixture::new().await;
        fixture.read_guide().await;
        fixture.server.fail("tools/call", fault);

        let error = fixture.call("delete_item").await.unwrap_err();
        assert_eq!(error.to_string(), message);
        assert!(!format!("{error:?}").contains("session-secret"));
        assert_eq!(
            error.is_session_ended(),
            matches!(fault, Fault::Status(404))
        );
        fixture.server.recover();
        assert_eq!(fixture.items().await, next, "{fault:?}");
        assert_eq!(fixture.server.calls_of("delete_item"), 1, "{fault:?}");
    }
}

/// A call that failed says nothing of the session: the server may have ended
/// it all the same.
#[tokio::test]
async fn the_session_of_a_call_that_failed_is_confirmed_before_the_next() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.server.fail("tools/call", Fault::Status(503));
    fixture.call("delete_item").await.unwrap_err();
    fixture.server.recover();
    fixture.server.end_sessions();
    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
    assert_eq!(fixture.server.calls_of("delete_item"), 1);
}

/// Session ids that are in the credentials, or overlap them, and a server
/// that quotes both. None of these values is one of a real server.
#[tokio::test]
async fn a_session_id_never_hides_a_part_of_a_quoted_credential() {
    let secret = ["fak", "k7", "tail"].as_slice();
    for (id, parts) in [
        ("k7", secret),
        ("tail-and-session", &["fak", "k7", "tail", "-and-session"]),
        ("Bearer", secret),
        ("e", secret),
    ] {
        for fault in [
            Fault::Status(500),
            Fault::Status(401),
            Fault::Status(403),
            Fault::Rpc(-32000),
        ] {
            let mut fixture = Fixture::new().await;
            fixture.mcp.auth_bearer = encrypt(&fixture.core, "fake-k7-tail");
            {
                let mut memory = fixture.server.memory.lock().unwrap();
                memory.session_id = Some(id);
                memory.quotes_credentials = true;
            }
            fixture.read_guide().await;
            fixture.server.fail("tools/call", fault);
            let error = fixture.call("delete_item").await.unwrap_err();
            for shown in [error.to_string(), error.log_message(), format!("{error:?}")] {
                for part in parts {
                    assert!(!shown.contains(part), "{id} {fault:?}: {part} in {shown}");
                }
                assert!(shown.contains("[REDACTED]"), "{id} {fault:?}: {shown}");
            }

            // And so is what a ping is refused with.
            fixture.server.recover();
            if matches!(fault, Fault::Status(401 | 403)) {
                continue;
            }
            fixture.server.fail("ping", fault);
            let error = fixture.call("delete_item").await.unwrap_err();
            for shown in [error.log_message(), format!("{error:?}")] {
                for part in parts {
                    assert!(!shown.contains(part), "{id} {fault:?}: {part} in {shown}");
                }
            }
        }
    }
}

#[tokio::test]
async fn an_error_the_server_answers_with_keeps_the_session() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.server.fail("tools/call", Fault::Rpc(-32602));
    let error = fixture.call("nope").await.unwrap_err();
    assert_eq!(error.to_string(), "MCP error -32602: no luck in [REDACTED]");
    fixture.server.recover();
    assert_eq!(fixture.items().await, "the items");
}

#[tokio::test]
async fn calls_made_at_the_same_time_share_one_session() {
    let fixture = Fixture::new().await;
    // Several find no session, and each opens one.
    let calls = (0..12).map(|_| fixture.call("read_guide"));
    for answer in join_all(calls).await {
        assert_eq!(answer.unwrap(), "the guide");
    }
    let used: HashSet<String> = fixture
        .server
        .calls()
        .into_iter()
        .map(|(session, _)| session)
        .collect();
    assert_eq!(used.len(), 1, "{used:?}");

    // They go on with it side by side: the server refuses an id used twice.
    for answer in join_all((0..12).map(|_| fixture.call("list_items"))).await {
        assert_eq!(answer.unwrap(), "the items");
    }
}

#[tokio::test]
async fn calls_that_fail_do_not_end_the_session_of_those_made_at_the_same_time() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.server.fail("delete_item", Fault::Status(500));
    let calls = (0..12).map(|index| {
        fixture.call(if index % 2 == 0 {
            "list_items"
        } else {
            "delete_item"
        })
    });
    for (index, answer) in join_all(calls).await.into_iter().enumerate() {
        if index % 2 == 0 {
            assert_eq!(answer.unwrap(), "the items");
        } else {
            answer.unwrap_err();
        }
    }
    assert_eq!(fixture.items().await, "the items");
    assert_eq!(fixture.server.calls_of("delete_item"), 6);
    assert_eq!(fixture.server.opened(), 1);
}

#[tokio::test]
async fn owners_that_call_at_the_same_time_never_share() {
    let fixture = Fixture::new().await;
    let owners: Vec<SessionOwner> = (1..=8).map(|id| owner(id, id)).collect();
    for answer in join_all(
        owners
            .iter()
            .step_by(2)
            .map(|owner| fixture.call_as(owner, "read_guide")),
    )
    .await
    {
        answer.unwrap();
    }
    let answers = join_all(
        owners
            .iter()
            .map(|owner| fixture.call_as(owner, "list_items")),
    )
    .await;
    for (index, answer) in answers.into_iter().enumerate() {
        let expected = if index % 2 == 0 {
            "the items"
        } else {
            GUIDE_REQUIRED
        };
        assert_eq!(answer.unwrap(), expected, "owner {index}");
    }
}

#[tokio::test]
async fn a_deleted_mcp_leaves_no_session() {
    let fixture = Fixture::new().await;
    fixture.read_guide().await;
    fixture.upstream.forget_mcp(fixture.mcp.id + 1);
    assert_eq!(fixture.items().await, "the items");
    fixture.upstream.forget_mcp(fixture.mcp.id);
    assert_eq!(fixture.items().await, GUIDE_REQUIRED);
}

#[tokio::test]
async fn a_server_without_sessions_is_called_as_before() {
    let core = TestCore::new().await;
    let (upstream, calls) = upstream(&core, |call| {
        mcp_answer(call, &json!([]), &json!({ "content": [] }))
    });
    let mut mcp = create_mcp(&core, |mcp| {
        mcp.http_url = Some("https://mcp.example/mcp".into());
    })
    .await;
    for _ in 0..2 {
        calls.clear();
        upstream
            .call_tool_as(&owner(1, 1), &mut mcp, "search", None)
            .await
            .unwrap();
        let sent: Vec<Value> = calls
            .posts()
            .iter()
            .map(|call| call.json()["method"].clone())
            .collect();
        assert_eq!(
            sent,
            ["initialize", "notifications/initialized", "tools/call"]
        );
        assert!(
            calls
                .all()
                .iter()
                .all(|call| call.header("mcp-session-id").is_none())
        );
    }
}
