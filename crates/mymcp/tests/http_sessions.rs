//! `mymcp call`, run twice as an agent runs it: two processes that share
//! nothing but the access token, through a real gateway, to an MCP server
//! whose `list_items` is refused until `read_guide` was called in the same
//! session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Response, StatusCode};
use mymcps_core::models::{
    ApprovalRequest, Mcp, McpAuthType, McpStatus, McpTransport, OauthClient, ScopeMode, Team,
    TeamRole, User,
};
use mymcps_core::{Core, TestCore};
use mymcps_gateway::access_token::{
    self, CreatedAccessToken, NewAccessToken, NewOauthGrant, OauthGrantRotation,
};
use mymcps_gateway::approvals::{ApprovalService, Decision};
use mymcps_gateway::oauth::{GATEWAY_OAUTH_SCOPE, gateway_resource_url};
use mymcps_gateway::{Gateway, McpGateway, McpRequest};
use mymcps_net::{AddressGuard, Fetcher};
use mymcps_upstream::Upstream;
use serde_json::{Value, json};
use tempfile::TempDir;

const GUIDE_REQUIRED: &str = "guide_required";

/// What the MCP server remembers: whether the guide was read, by session,
/// and every tool call it was sent.
#[derive(Default)]
struct Memory {
    sessions: HashMap<String, bool>,
    calls: Vec<String>,
    fail_calls_with: Option<StatusCode>,
    fail_pings_with: Option<StatusCode>,
}

impl Memory {
    fn answer(&mut self, method: &Method, headers: &HeaderMap, body: &[u8]) -> Response<Body> {
        let respond = |status: StatusCode, session: Option<&str>, body: String| {
            let mut response = Response::builder()
                .status(status)
                .header("content-type", "application/json");
            if let Some(session) = session {
                response = response.header("mcp-session-id", session);
            }
            response.body(Body::from(body)).unwrap()
        };
        if method != Method::POST {
            return respond(StatusCode::METHOD_NOT_ALLOWED, None, String::new());
        }
        let message: Value = serde_json::from_slice(body).unwrap();
        let result = |result: Value| {
            json!({ "jsonrpc": "2.0", "id": message["id"], "result": result }).to_string()
        };
        if message["method"] == "initialize" {
            let session = format!("session-secret-{}", self.sessions.len() + 1);
            self.sessions.insert(session.clone(), false);
            let answer = result(json!({
                "protocolVersion": message["params"]["protocolVersion"],
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "stateful", "version": "1.0.0" },
            }));
            return respond(StatusCode::OK, Some(&session), answer);
        }
        let session = headers["mcp-session-id"].to_str().unwrap();
        let guide_read = self.sessions.get_mut(session).unwrap();
        if message.get("id").is_none() {
            return respond(StatusCode::ACCEPTED, None, String::new());
        }
        if message["method"] == "ping" {
            if let Some(status) = self.fail_pings_with {
                return respond(status, None, format!("busy with {session}"));
            }
            return respond(StatusCode::OK, None, result(json!({})));
        }
        // The page a call is approved on shows the description of its tool.
        if message["method"] == "tools/list" {
            let tools = ["read_guide", "list_items", "delete_item"]
                .map(|name| json!({ "name": name, "inputSchema": { "type": "object" } }));
            return respond(StatusCode::OK, None, result(json!({ "tools": tools })));
        }
        let tool = message["params"]["name"].as_str().unwrap();
        self.calls.push(tool.to_owned());
        if let Some(status) = self.fail_calls_with {
            return respond(status, None, format!("unknown session {session}"));
        }
        let text = match tool {
            "read_guide" => {
                *guide_read = true;
                "the guide"
            }
            _ if *guide_read => "the items",
            _ => GUIDE_REQUIRED,
        };
        let is_error = text == GUIDE_REQUIRED;
        respond(
            StatusCode::OK,
            None,
            result(json!({
                "content": [{ "type": "text", "text": text }],
                "isError": is_error,
            })),
        )
    }
}

/// Serve on a port of 127.0.0.1 until the test ends. Returns the origin.
async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    origin
}

struct Instance {
    core: Arc<Core>,
    memory: Arc<Mutex<Memory>>,
    gateway: Arc<Gateway>,
    approvals: ApprovalService,
    origin: String,
    user_id: i64,
    mcp: Mcp,
    config_dir: TempDir,
    _test_core: TestCore,
}

/// What a `mymcp` process printed, and whether it succeeded.
#[derive(Debug, PartialEq)]
struct Ran {
    success: bool,
    output: String,
}

fn ran(success: bool, output: &str) -> Ran {
    Ran {
        success,
        output: output.to_owned(),
    }
}

impl Instance {
    async fn start() -> Self {
        let test_core = TestCore::new().await;
        let core = test_core.core.clone();

        let memory: Arc<Mutex<Memory>> = Arc::default();
        let remembered = Arc::clone(&memory);
        let server = serve(Router::new().fallback(
            move |method: Method, headers: HeaderMap, body: Bytes| async move {
                remembered.lock().unwrap().answer(&method, &headers, &body)
            },
        ))
        .await;

        let upstream = Upstream::builder(core.clone(), Default::default())
            .fetcher(Fetcher::shared())
            .address_guard(AddressGuard::system())
            .build();
        let approvals = ApprovalService::new(upstream.clone());
        let gateway = Arc::new(Gateway::new(core.clone()));
        let mcp_gateway = Arc::new(McpGateway::new(gateway.clone(), upstream));
        let origin = serve(Router::new().fallback(
            move |method: Method, headers: HeaderMap, body: Bytes| async move {
                let response = mcp_gateway
                    .handle(McpRequest {
                        method: &method,
                        headers: &headers,
                        body: serde_json::from_slice(&body).unwrap_or_else(|_| json!({})),
                        caller_ip: None,
                    })
                    .await
                    .unwrap();
                let (parts, body) = response.into_parts();
                Response::from_parts(parts, Body::from_stream(body))
            },
        ))
        .await;

        let user_id = create_user(&core, "first@example.com").await;
        let mut mcp = Mcp {
            name: "Items".into(),
            slug: "items".into(),
            transport: McpTransport::Http,
            http_url: Some(format!("{server}/mcp")),
            auth_type: McpAuthType::Bearer,
            auth_bearer: core.encrypt_secret(Some("first-credential")),
            status: McpStatus::Ready,
            enabled: true,
            created_by: user_id,
            team_id: Team::ROOT_ID,
            ..Default::default()
        };
        mcp.insert(&*core.db).await.unwrap();

        Self {
            core,
            memory,
            gateway,
            approvals,
            origin,
            user_id,
            mcp,
            config_dir: TempDir::new().unwrap(),
            _test_core: test_core,
        }
    }

    async fn token(&self, user_id: i64) -> CreatedAccessToken {
        access_token::create(
            &self.core.db,
            NewAccessToken {
                name: "CLI",
                scope_mode: ScopeMode::All,
                mcp_ids: &[],
                expires_at: None,
                created_by: user_id,
                team_id: Team::ROOT_ID,
            },
        )
        .await
        .unwrap()
    }

    /// Run `mymcp call items <tool>` in a process of its own.
    async fn call(&self, token: &str, tool: &str) -> Ran {
        let output = tokio::process::Command::new(env!("CARGO_BIN_EXE_mymcp"))
            .args(["call", "items", tool])
            .env("MYMCP_CONFIG_DIR", self.config_dir.path())
            .env("MYMCP_URL", &self.origin)
            .env("MYMCP_TOKEN", token)
            .env("MYMCP_NO_UPDATE_CHECK", "1")
            .env_remove("MYMCP_PROFILE")
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .unwrap();
        let mut text = String::from_utf8(output.stdout).unwrap();
        text.push_str(&String::from_utf8(output.stderr).unwrap());
        Ran {
            success: output.status.success(),
            output: text.trim().to_owned(),
        }
    }

    /// Approve the one call that waits.
    async fn approve(&self) {
        let db = &*self.core.db;
        let waiting: ApprovalRequest =
            sqlx::query_as("select * from `approval_requests` where `status` = 'pending'")
                .fetch_one(db)
                .await
                .unwrap();
        let user = User::find(db, self.user_id).await.unwrap().unwrap();
        let decided = self
            .approvals
            .decide(&waiting, Decision::Approve, &user)
            .await;
        assert!(decided.unwrap());
    }

    fn calls(&self) -> Vec<String> {
        self.memory.lock().unwrap().calls.clone()
    }
}

async fn create_user(core: &Core, email: &str) -> i64 {
    let mut user = User {
        full_name: Some("Test User".into()),
        email: email.into(),
        password: "not-a-password-hash".into(),
        session_version: 1,
        ..Default::default()
    };
    user.insert(&*core.db).await.unwrap();
    Team::attach(&*core.db, Team::ROOT_ID, user.id, TeamRole::Admin)
        .await
        .unwrap();
    user.id
}

#[tokio::test]
async fn two_processes_go_on_with_the_same_upstream_session() {
    let instance = Instance::start().await;
    let token = instance.token(instance.user_id).await.plaintext;
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(false, GUIDE_REQUIRED)
    );
    assert_eq!(
        instance.call(&token, "read_guide").await,
        ran(true, "the guide")
    );
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(true, "the items")
    );
    assert_eq!(instance.memory.lock().unwrap().sessions.len(), 1);
}

#[tokio::test]
async fn another_access_token_does_not_reach_the_session() {
    let instance = Instance::start().await;
    let token = instance.token(instance.user_id).await.plaintext;
    instance.call(&token, "read_guide").await;

    let same_person = instance.token(instance.user_id).await.plaintext;
    let other = create_user(&instance.core, "second@example.com").await;
    let other_person = instance.token(other).await.plaintext;
    for other in [same_person, other_person] {
        assert_eq!(
            instance.call(&other, "list_items").await,
            ran(false, GUIDE_REQUIRED)
        );
    }
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(true, "the items")
    );
}

#[tokio::test]
async fn an_oauth_grant_keeps_its_session_when_its_tokens_are_refreshed() {
    let instance = Instance::start().await;
    let db = &instance.core.db;
    let resource = gateway_resource_url(&instance.core.config).unwrap();
    let mut client = OauthClient {
        client_id: "cli".into(),
        client_name: "CLI".into(),
        redirect_uris: json!(["http://127.0.0.1/callback"]).to_string(),
        token_endpoint_auth_method: "none".into(),
        grant_types: json!(["authorization_code", "refresh_token"]).to_string(),
        response_types: json!(["code"]).to_string(),
        scope: GATEWAY_OAUTH_SCOPE.into(),
        ..Default::default()
    };
    client.insert(&**db).await.unwrap();
    let grant = access_token::create_oauth_grant(
        &**db,
        NewOauthGrant {
            name: "CLI",
            client_id: client.id,
            client_supports_refresh: true,
            scopes: GATEWAY_OAUTH_SCOPE,
            resource: &resource,
            created_by: instance.user_id,
            team_id: Team::ROOT_ID,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        instance.call(&grant.plaintext, "read_guide").await,
        ran(true, "the guide")
    );

    let refreshed = access_token::rotate_oauth_grant(
        db,
        grant.refresh_token.as_deref().unwrap(),
        client.id,
        &resource,
        &[],
    )
    .await
    .unwrap();
    let OauthGrantRotation::Rotated(refreshed) = refreshed else {
        panic!("the grant was not refreshed: {refreshed:?}");
    };
    assert_eq!(
        instance.call(&refreshed.plaintext, "list_items").await,
        ran(true, "the items")
    );
    assert!(!instance.call(&grant.plaintext, "list_items").await.success);
    assert_eq!(instance.calls(), ["read_guide", "list_items"]);
}

#[tokio::test]
async fn a_live_session_lifts_no_check_of_a_call() {
    let mut instance = Instance::start().await;
    let db = instance.core.db.clone();
    let mut token = instance.token(instance.user_id).await;
    instance.call(&token.plaintext, "read_guide").await;
    instance.call(&token.plaintext, "list_items").await;
    let reached = instance.calls();

    // A person has to approve the tool from now on.
    instance.mcp.tool_approvals = Some(json!({ "list_items": "ask" }).to_string());
    instance.mcp.save(&*db).await.unwrap();
    let held = instance.call(&token.plaintext, "list_items").await;
    assert!(!held.success);
    assert!(held.output.contains("Approval required"), "{held:?}");

    // The MCP is turned off, then on again.
    instance.mcp.tool_approvals = None;
    instance.mcp.enabled = false;
    instance.mcp.save(&*db).await.unwrap();
    let refused = instance.call(&token.plaintext, "list_items").await;
    assert_eq!(refused, ran(false, "MCP not allowed for this token"));
    instance.mcp.enabled = true;
    instance.mcp.save(&*db).await.unwrap();

    access_token::revoke(&db, &mut token.token).await.unwrap();
    assert!(!instance.call(&token.plaintext, "list_items").await.success);

    assert_eq!(instance.calls(), reached);
}

/// What is approved is a call: its tool and its arguments. What the session
/// makes of them is not, and can change until the call runs.
#[tokio::test]
async fn an_approved_call_runs_once_in_the_session_as_it_is_by_then() {
    let mut instance = Instance::start().await;
    let token = instance.token(instance.user_id).await.plaintext;
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(false, GUIDE_REQUIRED)
    );
    instance.mcp.tool_approvals = Some(json!({ "list_items": "ask" }).to_string());
    instance.mcp.save(&*instance.core.db).await.unwrap();
    let held = |ran: Ran| !ran.success && ran.output.contains("/approvals/");

    assert!(held(instance.call(&token, "list_items").await));
    instance.call(&token, "read_guide").await;
    assert!(held(instance.call(&token, "list_items").await));
    instance.approve().await;
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(true, "the items")
    );
    assert!(held(instance.call(&token, "list_items").await));
    assert_eq!(instance.calls(), ["list_items", "read_guide", "list_items"]);

    // An approval is used up by the call it let through, even one that is
    // then not sent to a server that is too busy.
    instance.approve().await;
    instance.memory.lock().unwrap().fail_pings_with = Some(StatusCode::SERVICE_UNAVAILABLE);
    let unconfirmed = instance.call(&token, "list_items").await;
    assert!(unconfirmed.output.contains("This call was not sent"));
    instance.memory.lock().unwrap().fail_pings_with = None;
    assert!(held(instance.call(&token, "list_items").await));
    assert_eq!(instance.calls().len(), 3);
}

#[tokio::test]
async fn a_call_to_a_busy_server_is_not_sent_and_the_session_goes_on() {
    let instance = Instance::start().await;
    let token = instance.token(instance.user_id).await.plaintext;
    instance.call(&token, "read_guide").await;

    instance.memory.lock().unwrap().fail_pings_with = Some(StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(
            false,
            "The remote MCP server could not confirm the session of the earlier calls (HTTP 429). This call was not sent, and the session is kept: call again in a moment."
        )
    );
    assert_eq!(instance.calls(), ["read_guide"]);
    instance.gateway.call_log.flush().await;
    let summary: String = sqlx::query_scalar(
        "select `error_summary` from `mcp_call_logs` where `error_summary` is not null",
    )
    .fetch_one(&*instance.core.db)
    .await
    .unwrap();
    assert!(summary.ends_with("busy with [REDACTED]"), "{summary}");

    instance.memory.lock().unwrap().fail_pings_with = None;
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(true, "the items")
    );
}

#[tokio::test]
async fn new_credentials_of_the_mcp_start_a_new_session() {
    let mut instance = Instance::start().await;
    let token = instance.token(instance.user_id).await.plaintext;
    instance.call(&token, "read_guide").await;

    instance.mcp.auth_bearer = instance.core.encrypt_secret(Some("second-credential"));
    instance.mcp.save(&*instance.core.db).await.unwrap();
    assert_eq!(
        instance.call(&token, "list_items").await,
        ran(false, GUIDE_REQUIRED)
    );
}

#[tokio::test]
async fn a_call_whose_session_ended_is_reported_and_not_sent_again() {
    let instance = Instance::start().await;
    let token = instance.token(instance.user_id).await.plaintext;
    instance.call(&token, "read_guide").await;
    instance.memory.lock().unwrap().fail_calls_with = Some(StatusCode::NOT_FOUND);

    let failed = instance.call(&token, "delete_item").await;
    assert!(!failed.success);
    assert!(
        failed.output.contains("This call was not sent again."),
        "{failed:?}"
    );
    assert_eq!(instance.calls(), ["read_guide", "delete_item"]);

    instance.gateway.call_log.flush().await;
    let summaries: Vec<Option<String>> =
        sqlx::query_scalar("select `error_summary` from `mcp_call_logs` order by `id`")
            .fetch_all(&*instance.core.db)
            .await
            .unwrap();
    assert_eq!(summaries.len(), 2);
    assert!(
        summaries
            .iter()
            .flatten()
            .all(|summary| !summary.contains("session-secret")),
        "{summaries:?}"
    );
}
