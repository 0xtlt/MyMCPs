//! A server that answers the handshake and lists its tools to anyone, and
//! asks for an account once a tool is called, as Google's hosted MCPs do.
//! Its provider registers no client by itself.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use mymcps_core::gate::Gate;
use mymcps_core::models::{Mcp, McpAuthType, McpHealth, McpOauthSupport, McpStatus};
use mymcps_core::{TestCore, Timestamp};
use mymcps_net::CannedResponse;
use mymcps_upstream::{OauthSession, Upstream, UpstreamError, read_oauth_session};
use serde_json::{Value, json};
use support::*;
use url::Url;

const MCP_URL: &str = "https://gmail.example/mcp/v1";
const ISSUER: &str = "https://accounts.google.com";
const METADATA: &str = "https://gmail.example/.well-known/oauth-protected-resource/mcp/v1";

fn unauthorized() -> mymcps_net::CannedResponse {
    json_status(
        401,
        json!({ "jsonrpc": "2.0", "id": 1, "result": { "isError": true, "content": [
            { "type": "text", "text": "Request is missing required authentication credential." },
        ] } }),
    )
    .header(
        "WWW-Authenticate",
        r#"Bearer resource_metadata="https://gmail.example/.well-known/oauth-protected-resource/list_labels""#,
    )
    .unwrap()
}

fn google_call(call: &Call) -> mymcps_net::CannedResponse {
    match call.url.as_str() {
        METADATA => json_response(json!({
            "resource": MCP_URL,
            "authorization_servers": [format!("{ISSUER}/")],
            "scopes_supported": ["gmail.readonly", "gmail.compose"],
        })),
        "https://accounts.google.com/.well-known/oauth-authorization-server" => {
            json_response(json!({
                "issuer": ISSUER,
                "authorization_endpoint": format!("{ISSUER}/o/oauth2/v2/auth"),
                "token_endpoint": "https://oauth2.example/token",
                "response_types_supported": ["code"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": ["client_secret_post", "client_secret_basic"],
            }))
        }
        "https://oauth2.example/token"
            if call.form("grant_type").as_deref() == Some("refresh_token") =>
        {
            json_status(
                400,
                json!({ "error": "invalid_grant", "error_description": "Token has been expired or revoked." }),
            )
        }
        "https://oauth2.example/token" => json_response(json!({
            "access_token": "good-token",
            "refresh_token": "refresh-token",
            "token_type": "Bearer",
            "expires_in": 3600,
        })),
        MCP_URL
            if call.json()["method"] == "tools/call"
                && call.header("authorization").as_deref() != Some("Bearer good-token") =>
        {
            unauthorized()
        }
        MCP_URL => mcp_answer(
            call,
            &json!([{ "name": "list_labels", "inputSchema": { "type": "object" } }]),
            &json!({ "content": [{ "type": "text", "text": "INBOX" }] }),
        ),
        _ => not_found(),
    }
}

fn google(core: &TestCore) -> (Arc<Upstream>, Calls) {
    upstream(core, google_call)
}

async fn gmail(core: &TestCore, adjust: impl FnOnce(&mut Mcp)) -> Mcp {
    create_mcp(core, |mcp| {
        mcp.http_url = Some(MCP_URL.into());
        mcp.status = McpStatus::Draft;
        adjust(mcp);
    })
    .await
}

async fn call(upstream: &Upstream, mcp: &mut Mcp) -> Result<Value, UpstreamError> {
    upstream.call_tool(mcp, "list_labels", None).await
}

/// The page the browser is sent to, and the authorization it starts.
async fn start(upstream: &Upstream, mcp: &mut Mcp) -> (Url, OauthSession) {
    let session = MemorySession::new();
    let url = Url::parse(&upstream.start_oauth_flow(&session, mcp).await.unwrap()).unwrap();
    let pending = read_oauth_session(&session, query(&url, "state").as_deref()).unwrap();
    (url, pending)
}

/// The OAuth client of Google, entered for an MCP.
fn enter_client(core: &TestCore, mcp: &mut Mcp) {
    mcp.oauth_client_id = Some("google-client".into());
    mcp.oauth_client_secret = encrypt(core, "google-secret");
}

async fn expire(core: &TestCore, id: i64) -> Mcp {
    let mut mcp = find_mcp(core, id).await;
    mcp.oauth_token_expires_at = Some(Timestamp::now() - chrono::Duration::hours(1));
    mcp.save(&*core.db).await.unwrap();
    mcp
}

#[tokio::test]
async fn a_tool_call_refused_without_a_sign_in_asks_for_one_and_a_test_does_not_undo_it() {
    let core = TestCore::new().await;
    let (upstream, _) = google(&core);
    let mut mcp = gmail(&core, |_| {}).await;

    // Nothing has refused it yet, and the sign-in it offers is known.
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(saved.oauth_support, Some(McpOauthSupport::Offered));
    assert!(saved.offers_oauth_sign_in());

    let error = call(&upstream, &mut mcp).await.unwrap_err();
    assert!(matches!(error, UpstreamError::Unauthorized(_)), "{error:?}");
    assert!(
        error.to_string().contains("WWW-Authenticate: Bearer"),
        "{error}"
    );
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::AwaitingSignIn);
    assert_eq!(saved.oauth_support, Some(McpOauthSupport::Challenged));

    // The tools are still listed to anyone, which proves nothing.
    let mut mcp = saved;
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert_eq!(
        find_mcp(&core, mcp.id).await.health(),
        McpHealth::AwaitingSignIn
    );

    // Not even once it was edited since.
    mcp.mark_untested();
    mcp.save(&*core.db).await.unwrap();
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert_eq!(mcp.health(), McpHealth::AwaitingSignIn);
}

#[tokio::test]
async fn only_the_tool_that_was_refused_takes_back_what_its_call_showed() {
    let core = TestCore::new().await;
    let open = Arc::new(AtomicBool::new(false));
    // No metadata where it is looked for, and one tool for anyone.
    let (upstream, _) = upstream(&core, {
        let open = open.clone();
        move |call| match call.url.as_str() {
            MCP_URL
                if call.json()["method"] == "tools/call"
                    && call.json()["params"]["name"] != "help"
                    && !open.load(Ordering::SeqCst) =>
            {
                status(401)
            }
            MCP_URL => mcp_answer(call, &json!([]), &json!({ "content": [] })),
            _ => not_found(),
        }
    });

    for held in [None, encrypt(&core, "token")] {
        open.store(false, Ordering::SeqCst);
        let mut mcp = gmail(&core, |mcp| mcp.oauth_access_token = held).await;
        call(&upstream, &mut mcp).await.unwrap_err();
        let refused = find_mcp(&core, mcp.id).await;
        assert!(refused.health().awaits_sign_in());
        assert_eq!(
            refused.oauth_challenged_tool.as_deref(),
            Some("list_labels")
        );

        // Another tool is accepted, and the server is tested.
        upstream.call_tool(&mut mcp, "help", None).await.unwrap();
        upstream.test_and_update_status(&mut mcp).await.unwrap();
        let saved = find_mcp(&core, mcp.id).await;
        assert_eq!(saved.health(), refused.health());
        assert_eq!(saved.oauth_support, Some(McpOauthSupport::Challenged));

        // The same tool is.
        open.store(true, Ordering::SeqCst);
        call(&upstream, &mut mcp).await.unwrap();
        let saved = find_mcp(&core, mcp.id).await;
        assert_eq!(saved.health(), McpHealth::Ready);
        assert_eq!(saved.oauth_support, Some(McpOauthSupport::Offered));
        assert_eq!(saved.oauth_challenged_tool, None);
    }
}

#[tokio::test]
async fn a_server_that_stopped_offering_a_sign_in_is_no_longer_connected() {
    let core = TestCore::new().await;
    let (upstream, _) = upstream(&core, |call| match call.url.as_str() {
        MCP_URL => mcp_answer(call, &json!([]), &json!({})),
        _ => not_found(),
    });
    let mut mcp = gmail(&core, |mcp| {
        mcp.oauth_support = Some(McpOauthSupport::Offered);
    })
    .await;
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(saved.oauth_support, None);
}

#[tokio::test]
async fn a_refused_call_is_saved_whatever_a_test_found_meanwhile() {
    let core = TestCore::new().await;
    let (upstream, _) = google(&core);
    let mut called = gmail(&core, |_| {}).await;
    // The test ends after the call read the row, and before it is refused.
    let mut tested = find_mcp(&core, called.id).await;
    upstream.test_and_update_status(&mut tested).await.unwrap();
    assert_eq!(tested.oauth_support, Some(McpOauthSupport::Offered));
    assert_eq!(called.oauth_support, None);

    call(&upstream, &mut called).await.unwrap_err();
    let saved = find_mcp(&core, called.id).await;
    assert_eq!(saved.health(), McpHealth::AwaitingSignIn);
    assert_eq!(saved.oauth_support, Some(McpOauthSupport::Challenged));
}

#[tokio::test]
async fn connects_by_the_metadata_a_refused_call_names() {
    const NAMED: &str = "https://metadata.example/gmail";
    let core = TestCore::new().await;
    let (upstream, calls) = upstream(&core, |call| match call.url.as_str() {
        NAMED => google_call(&Call {
            url: METADATA.into(),
            ..call.clone()
        }),
        MCP_URL if call.json()["method"] == "tools/call" => status(401)
            .header(
                "WWW-Authenticate",
                &format!(r#"Bearer error="invalid_token", resource_metadata="{NAMED}""#),
            )
            .unwrap(),
        // Both well-known locations have nothing.
        url if url.contains("oauth-protected-resource") => not_found(),
        _ => google_call(call),
    });
    let mut mcp = gmail(&core, |mcp| enter_client(&core, mcp)).await;
    call(&upstream, &mut mcp).await.unwrap_err();
    let mut mcp = find_mcp(&core, mcp.id).await;
    assert_eq!(mcp.oauth_resource_metadata_url.as_deref(), Some(NAMED));

    let (url, pending) = start(&upstream, &mut mcp).await;
    assert_eq!(url.host_str(), Some("accounts.google.com"));
    assert_eq!(
        query(&url, "scope").as_deref(),
        Some("gmail.readonly gmail.compose")
    );
    assert_eq!(pending.resource.as_deref(), Some(MCP_URL));
    assert_eq!(calls.to(NAMED).len(), 1);
    // A test knows of the sign-in by the same document.
    mcp.oauth_support = None;
    mcp.mark_untested();
    mcp.save(&*core.db).await.unwrap();
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert!(mcp.offers_oauth_sign_in());
}

#[tokio::test]
async fn looks_at_the_well_known_locations_when_the_named_metadata_is_not_of_this_mcp() {
    let core = TestCore::new().await;
    let (upstream, _) = upstream(&core, |call| match call.url.as_str() {
        "https://metadata.example/other" => json_response(json!({
            "resource": "https://elsewhere.example/mcp",
            "authorization_servers": ["https://evil.example"],
        })),
        _ => google_call(call),
    });
    let mut mcp = gmail(&core, |mcp| {
        enter_client(&core, mcp);
        mcp.oauth_resource_metadata_url = Some("https://metadata.example/other".into());
    })
    .await;
    let (url, _) = start(&upstream, &mut mcp).await;
    assert_eq!(url.host_str(), Some("accounts.google.com"));
}

#[tokio::test]
async fn neither_saves_nor_requests_named_metadata_that_carries_a_credential() {
    const HOST: &str = "https://metadata.example/";
    let core = TestCore::new().await;
    let (upstream, calls) = upstream(&core, |call| match call.url.as_str() {
        MCP_URL if call.json()["method"] == "tools/call" => status(401)
            .header(
                "WWW-Authenticate",
                &format!(r#"Bearer resource_metadata="{HOST}%6Fpaque-value""#),
            )
            .unwrap(),
        _ => google_call(call),
    });
    let held = encrypt(&core, "opaque-value");
    let mut mcp = gmail(&core, |mcp| {
        enter_client(&core, mcp);
        mcp.oauth_access_token = held;
    })
    .await;
    let error = call(&upstream, &mut mcp).await.unwrap_err();
    let mut mcp = find_mcp(&core, mcp.id).await;
    assert!(mcp.health().awaits_sign_in());
    assert_eq!(mcp.oauth_resource_metadata_url, None);
    for said in [error.to_string(), mcp.last_error.clone().unwrap()] {
        assert!(!said.contains("paque-value"), "{said}");
        assert!(said.contains("WWW-Authenticate: [REDACTED]"), "{said}");
    }

    // One that was saved before the MCP held that credential.
    mcp.oauth_resource_metadata_url = Some(format!("{HOST}google-secret"));
    mcp.save(&*core.db).await.unwrap();
    let (url, _) = start(&upstream, &mut mcp).await;
    assert_eq!(url.host_str(), Some("accounts.google.com"));
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert!(calls.all().iter().all(|call| !call.url.starts_with(HOST)));
}

#[tokio::test]
async fn does_not_quote_rejected_metadata_that_the_body_repeats() {
    const NAMED: &str = "https://metadata.example/?access%5Ftoken=unknown-value";
    let core = TestCore::new().await;
    for said in [NAMED.to_owned(), NAMED.replace('/', r"\/")] {
        let (upstream, _) = upstream(&core, move |call| match call.url.as_str() {
            MCP_URL if call.json()["method"] == "tools/call" => status(401)
                .body(format!(r#"{{"resource_metadata":"{said}"}}"#))
                .header(
                    "WWW-Authenticate",
                    &format!(r#"Bearer resource_metadata="{NAMED}""#),
                )
                .unwrap(),
            _ => google_call(call),
        });
        let held = encrypt(&core, "opaque-value");
        let mut mcp = gmail(&core, |mcp| mcp.oauth_access_token = held).await;
        let error = call(&upstream, &mut mcp).await.unwrap_err();
        let saved = find_mcp(&core, mcp.id).await;
        assert_eq!(saved.oauth_resource_metadata_url, None);
        for said in [error.to_string(), saved.last_error.unwrap()] {
            assert!(!said.contains("unknown-value"), "{said}");
            assert!(
                said.contains("Response: [REDACTED] | WWW-Authenticate: [REDACTED]"),
                "{said}"
            );
        }
    }
}

#[tokio::test]
async fn does_not_quote_rejected_metadata_of_another_challenge() {
    const SAFE: &str = "https://metadata.example/gmail";
    const REJECTED: &str = "https://metadata.example/?access%5Ftoken=unknown-value";
    let core = TestCore::new().await;
    for scheme in ["Bearer", "DPoP"] {
        let (upstream, calls) = upstream(&core, move |call| {
            match call.url.as_str() {
            MCP_URL if call.json()["method"] == "tools/call" => status(401)
                .body(format!(r#"{{"resource_metadata":"{REJECTED}"}}"#))
                .header(
                    "WWW-Authenticate",
                    &format!(
                        r#"Bearer resource_metadata="{SAFE}", {scheme} resource_metadata="{REJECTED}""#
                    ),
                )
                .unwrap(),
            _ => google_call(call),
        }
        });
        let held = encrypt(&core, "opaque-value");
        let mut mcp = gmail(&core, |mcp| mcp.oauth_access_token = held).await;
        let error = call(&upstream, &mut mcp).await.unwrap_err();
        let saved = find_mcp(&core, mcp.id).await;
        // Discovery goes by the first challenge alone.
        assert_eq!(saved.oauth_resource_metadata_url.as_deref(), Some(SAFE));
        assert!(calls.to(REJECTED).is_empty());
        for said in [error.to_string(), saved.last_error.unwrap()] {
            assert!(!said.contains("unknown-value"), "{said}");
            assert!(
                said.contains("Response: [REDACTED] | WWW-Authenticate: [REDACTED]"),
                "{said}"
            );
        }
    }
}

#[tokio::test]
async fn refuses_named_metadata_in_a_restricted_network() {
    const INTERNAL: &str = "http://169.254.169.254/latest/meta-data";
    let core = TestCore::new().await;
    let (upstream, calls) = google(&core);
    let mut mcp = gmail(&core, |mcp| {
        enter_client(&core, mcp);
        mcp.oauth_resource_metadata_url = Some(INTERNAL.into());
    })
    .await;
    let error = upstream
        .start_oauth_flow(&MemorySession::new(), &mut mcp)
        .await
        .unwrap_err();
    assert!(error.is_restricted_endpoint(), "{error}");
    assert!(calls.to(INTERNAL).is_empty());
}

#[tokio::test]
async fn keeps_the_scopes_asked_for_apart_from_those_granted() {
    const ASKED: &str = "gmail.modify gmail.settings.basic";
    const LISTED: &str = "gmail.readonly gmail.compose";
    let core = TestCore::new().await;
    let (upstream, _) = upstream(&core, |call| match call.url.as_str() {
        "https://oauth2.example/token" => {
            let refreshing = call.form("grant_type").as_deref() == Some("refresh_token");
            json_response(json!({
                "access_token": "good-token",
                "refresh_token": "refresh-token",
                "token_type": "Bearer",
                "expires_in": 3600,
                "scope": if refreshing { "gmail.labels" } else { "gmail.readonly" },
            }))
        }
        _ => google_call(call),
    });
    let mut mcp = gmail(&core, |mcp| {
        enter_client(&core, mcp);
        mcp.oauth_requested_scopes = Some(ASKED.into());
    })
    .await;
    let (url, pending) = start(&upstream, &mut mcp).await;
    assert_eq!(query(&url, "scope").as_deref(), Some(ASKED));
    upstream
        .exchange_authorization_code(&mut mcp, &pending, "code", None)
        .await
        .unwrap();
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.oauth_scopes.as_deref(), Some("gmail.readonly"));
    assert_eq!(saved.oauth_requested_scopes.as_deref(), Some(ASKED));

    let mut mcp = expire(&core, mcp.id).await;
    call(&upstream, &mut mcp).await.unwrap();
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.oauth_scopes.as_deref(), Some("gmail.labels"));
    assert_eq!(saved.oauth_requested_scopes.as_deref(), Some(ASKED));

    // The next sign-in asks for the same, and without them for what is listed.
    let mut mcp = saved;
    let (url, _) = start(&upstream, &mut mcp).await;
    assert_eq!(query(&url, "scope").as_deref(), Some(ASKED));
    mcp.oauth_requested_scopes = None;
    mcp.save(&*core.db).await.unwrap();
    let (url, _) = start(&upstream, &mut mcp).await;
    assert_eq!(query(&url, "scope").as_deref(), Some(LISTED));
}

/// Google, which holds the answer to the URL the gate is armed with.
fn held_google(core: &TestCore, gate: Arc<Gate>) -> Arc<Upstream> {
    upstream(core, move |call| {
        gate.hold(&call.url);
        google_call(call)
    })
    .0
}

async fn ask_for(core: &TestCore, id: i64, scopes: &str) {
    let mut edited = find_mcp(core, id).await;
    edited.oauth_requested_scopes = Some(scopes.into());
    edited.save(&*core.db).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_sign_in_does_not_start_with_scopes_changed_meanwhile() {
    let core = TestCore::new().await;
    let gate = Arc::new(Gate::default());
    let upstream = held_google(&core, gate.clone());
    let mcp = gmail(&core, |mcp| {
        enter_client(&core, mcp);
        mcp.oauth_requested_scopes = Some("gmail.compose".into());
    })
    .await;
    let mut row = find_mcp(&core, mcp.id).await;
    gate.arm(METADATA);
    let starting = tokio::spawn(async move {
        upstream
            .start_oauth_flow(&MemorySession::new(), &mut row)
            .await
            .map_err(|error| error.is_superseded())
    });
    gate.reached().await;
    ask_for(&core, mcp.id, "gmail.readonly").await;
    gate.release();

    assert_eq!(starting.await.unwrap(), Err(true));
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(
        saved.oauth_requested_scopes.as_deref(),
        Some("gmail.readonly")
    );
    assert_eq!(saved.oauth_issuer, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exchange_keeps_the_scopes_changed_meanwhile_and_its_tokens() {
    const TOKEN: &str = "https://oauth2.example/token";
    let core = TestCore::new().await;
    let gate = Arc::new(Gate::default());
    let upstream = held_google(&core, gate.clone());
    let mut mcp = gmail(&core, |mcp| enter_client(&core, mcp)).await;
    let (_, pending) = start(&upstream, &mut mcp).await;
    let id = mcp.id;
    gate.arm(TOKEN);
    let exchanging = tokio::spawn(async move {
        upstream
            .exchange_authorization_code(&mut mcp, &pending, "code", None)
            .await
            .map_err(|error| error.to_string())
    });
    gate.reached().await;
    ask_for(&core, id, "gmail.readonly").await;
    gate.release();

    exchanging.await.unwrap().unwrap();
    let saved = find_mcp(&core, id).await;
    assert_eq!(
        saved.oauth_requested_scopes.as_deref(),
        Some("gmail.readonly")
    );
    assert_eq!(
        decrypt(&core, &saved.oauth_access_token).as_deref(),
        Some("good-token")
    );
}

#[tokio::test]
async fn a_client_secret_is_only_sent_over_https() {
    const PLAIN: &str = "http://oauth2.example/token";
    let core = TestCore::new().await;
    let plain = Arc::new(AtomicBool::new(false));
    let (upstream, calls) = upstream(&core, {
        let plain = plain.clone();
        move |call| -> CannedResponse {
            if plain.load(Ordering::SeqCst)
                && call
                    .url
                    .ends_with("/.well-known/oauth-authorization-server")
            {
                return json_response(json!({
                    "issuer": ISSUER,
                    "authorization_endpoint": format!("{ISSUER}/o/oauth2/v2/auth"),
                    "token_endpoint": PLAIN,
                    "response_types_supported": ["code"],
                }));
            }
            google_call(call)
        }
    });
    let mut mcp = gmail(&core, |mcp| enter_client(&core, mcp)).await;
    let (_, pending) = start(&upstream, &mut mcp).await;

    plain.store(true, Ordering::SeqCst);
    let refused = |error: UpstreamError| {
        assert_eq!(
            error.to_string(),
            "The OAuth token endpoint must use HTTPS to be sent a Client Secret"
        );
    };
    // The exchange of a code, the start of a sign-in, and a renewal.
    refused(
        upstream
            .exchange_authorization_code(&mut mcp, &pending, "code", None)
            .await
            .unwrap_err(),
    );
    refused(
        upstream
            .start_oauth_flow(&MemorySession::new(), &mut mcp)
            .await
            .unwrap_err(),
    );
    let mut mcp = find_mcp(&core, mcp.id).await;
    mcp.oauth_access_token = encrypt(&core, "old");
    mcp.oauth_refresh_token = encrypt(&core, "refresh");
    mcp.save(&*core.db).await.unwrap();
    let mut mcp = expire(&core, mcp.id).await;
    refused(call(&upstream, &mut mcp).await.unwrap_err());
    assert!(calls.to(PLAIN).is_empty());

    // A public client has no secret to send.
    mcp.oauth_client_secret = None;
    mcp.save(&*core.db).await.unwrap();
    start(&upstream, &mut mcp).await;
}

#[tokio::test]
async fn does_not_offer_a_provider_that_signs_in_to_another_resource() {
    let core = TestCore::new().await;
    let (upstream, _) = upstream(&core, |call| match call.url.as_str() {
        METADATA => json_response(json!({
            "resource": "https://elsewhere.example/mcp",
            "authorization_servers": [ISSUER],
        })),
        _ => google_call(call),
    });
    let mut mcp = gmail(&core, |_| {}).await;
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert_eq!(mcp.health(), McpHealth::Ready);
    assert!(!mcp.offers_oauth_sign_in());
}

#[tokio::test]
async fn a_refused_access_token_has_to_be_authorized_again() {
    let core = TestCore::new().await;
    let (upstream, _) = google(&core);
    let expired = encrypt(&core, "expired-token");
    // No refresh token: nothing renews it.
    let mut mcp = gmail(&core, |mcp| {
        mcp.oauth_access_token = expired;
        mcp.status = McpStatus::Ready;
    })
    .await;

    call(&upstream, &mut mcp).await.unwrap_err();
    let saved = find_mcp(&core, mcp.id).await;
    let McpHealth::SignInRejected(reason) = saved.health() else {
        panic!("{:?}", saved.health());
    };
    assert!(reason.starts_with("OAuth token rejected."), "{reason}");
    assert!(!reason.contains("expired-token"));

    // A test keeps it, with its reason.
    let mut mcp = saved;
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert_eq!(mcp.health(), McpHealth::SignInRejected(reason));

    // A call that is accepted with the same token takes it back.
    mcp.oauth_access_token = encrypt(&core, "good-token");
    mcp.save(&*core.db).await.unwrap();
    call(&upstream, &mut mcp).await.unwrap();
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(saved.oauth_support, Some(McpOauthSupport::Offered));
}

#[tokio::test]
async fn a_refused_renewal_has_to_be_authorized_again() {
    let core = TestCore::new().await;
    let (upstream, _) = google(&core);
    let (access, refresh) = (encrypt(&core, "access-old"), encrypt(&core, "refresh-old"));
    let mut mcp = gmail(&core, |mcp| {
        mcp.oauth_access_token = access;
        mcp.oauth_refresh_token = refresh;
        mcp.oauth_token_expires_at = Some(Timestamp::now() - chrono::Duration::hours(1));
        mcp.oauth_client_id = Some("client".into());
        mcp.oauth_issuer = Some(ISSUER.into());
        mcp.status = McpStatus::Ready;
    })
    .await;

    let error = call(&upstream, &mut mcp).await.unwrap_err();
    assert!(error.is_sign_in_refused() && !error.is_unauthorized());
    let saved = find_mcp(&core, mcp.id).await;
    assert!(
        matches!(saved.health(), McpHealth::SignInRejected(reason) if reason.contains("expired or revoked"))
    );

    // A test finds the same.
    let mut mcp = saved;
    mcp.mark_untested();
    mcp.save(&*core.db).await.unwrap();
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert!(matches!(mcp.health(), McpHealth::SignInRejected(_)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_renewal_failed_after_a_new_sign_in_says_nothing_of_it() {
    const TOKEN: &str = "https://oauth2.example/token";
    for (testing, refusing) in [(false, true), (true, true), (false, false), (true, false)] {
        let core = TestCore::new().await;
        let gate = Arc::new(Gate::default());
        let upstream = upstream(&core, {
            let gate = gate.clone();
            move |call| {
                gate.hold(&call.url);
                // Refused, or out of order.
                if call.url == TOKEN && !refusing {
                    return json_status(503, json!({ "error": "temporarily_unavailable" }));
                }
                google_call(call)
            }
        })
        .0;
        let (access, refresh) = (encrypt(&core, "access-old"), encrypt(&core, "refresh-old"));
        let mut mcp = gmail(&core, |mcp| {
            enter_client(&core, mcp);
            mcp.oauth_access_token = access;
            mcp.oauth_refresh_token = refresh;
            mcp.oauth_token_expires_at = Some(Timestamp::now() - chrono::Duration::hours(1));
            mcp.oauth_issuer = Some(ISSUER.into());
            mcp.status = McpStatus::Ready;
        })
        .await;
        let id = mcp.id;
        gate.arm(TOKEN);
        let refused = tokio::spawn(async move {
            if testing {
                upstream.test_and_update_status(&mut mcp).await.unwrap();
            } else {
                let error = call(&upstream, &mut mcp).await.unwrap_err();
                assert_eq!(error.is_refused_refresh(), refusing, "{error}");
            }
            mcp
        });
        gate.reached().await;
        // Signed in again while the old refresh token is being refused.
        let mut signed_in = find_mcp(&core, id).await;
        signed_in.oauth_access_token = encrypt(&core, "good-token");
        signed_in.oauth_refresh_token = encrypt(&core, "refresh-new");
        signed_in.oauth_token_expires_at = Some(Timestamp::now() + chrono::Duration::hours(1));
        signed_in.set_health(McpHealth::Ready);
        signed_in.save(&*core.db).await.unwrap();
        gate.release();

        let held = refused.await.unwrap();
        let saved = find_mcp(&core, id).await;
        for mcp in [held, saved] {
            assert_eq!(
                mcp.health(),
                McpHealth::Ready,
                "testing: {testing}, refusing: {refusing}"
            );
            assert_eq!(
                decrypt(&core, &mcp.oauth_access_token).as_deref(),
                Some("good-token")
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_that_waited_for_a_failed_renewal_is_left_with_the_new_sign_in() {
    const TOKEN: &str = "https://oauth2.example/token";
    let core = TestCore::new().await;
    let gate = Arc::new(Gate::default());
    let upstream = upstream(&core, {
        let gate = gate.clone();
        move |call| {
            gate.hold(&call.url);
            if call.url == TOKEN {
                return json_status(400, json!({ "error": "invalid_grant" }));
            }
            google_call(call)
        }
    })
    .0;
    let (access, refresh) = (encrypt(&core, "access-old"), encrypt(&core, "refresh-old"));
    let mut started = gmail(&core, |mcp| {
        enter_client(&core, mcp);
        mcp.oauth_access_token = access;
        mcp.oauth_refresh_token = refresh;
        mcp.oauth_token_expires_at = Some(Timestamp::now() - chrono::Duration::hours(1));
        mcp.oauth_issuer = Some(ISSUER.into());
        mcp.status = McpStatus::Ready;
    })
    .await;
    let id = started.id;
    let mut waited = find_mcp(&core, id).await;
    gate.arm(TOKEN);
    let starting = tokio::spawn({
        let upstream = upstream.clone();
        async move {
            call(&upstream, &mut started).await.unwrap_err();
        }
    });
    gate.reached().await;
    {
        let mut waiting = Box::pin(call(&upstream, &mut waited));
        // It joined the renewal, with the row of the sign-in before.
        assert!(futures::poll!(&mut waiting).is_pending());
        let mut signed_in = find_mcp(&core, id).await;
        signed_in.oauth_access_token = encrypt(&core, "good-token");
        signed_in.oauth_refresh_token = encrypt(&core, "refresh-new");
        signed_in.oauth_token_expires_at = Some(Timestamp::now() + chrono::Duration::hours(1));
        signed_in.set_health(McpHealth::Ready);
        signed_in.save(&*core.db).await.unwrap();
        gate.release();
        let error = waiting.await.unwrap_err();
        assert!(error.is_refused_refresh(), "{error}");
    }
    starting.await.unwrap();

    for mcp in [waited, find_mcp(&core, id).await] {
        assert_eq!(mcp.health(), McpHealth::Ready);
        assert_eq!(
            decrypt(&core, &mcp.oauth_access_token).as_deref(),
            Some("good-token")
        );
    }
}

#[tokio::test]
async fn a_call_refused_with_the_sign_in_before_says_nothing_of_the_new_one() {
    let core = TestCore::new().await;
    let (upstream, _) = google(&core);
    let mut before = gmail(&core, |_| {}).await;
    // Signed in by another request since this call read the row.
    let mut signed_in = find_mcp(&core, before.id).await;
    signed_in.oauth_access_token = encrypt(&core, "good-token");
    signed_in.set_health(McpHealth::Ready);
    signed_in.save(&*core.db).await.unwrap();

    call(&upstream, &mut before).await.unwrap_err();
    let saved = find_mcp(&core, before.id).await;
    for mcp in [before, saved] {
        assert_eq!(mcp.health(), McpHealth::Ready);
        assert_eq!(mcp.oauth_support, None);
    }
}

#[tokio::test]
async fn a_test_that_started_before_a_refused_call_does_not_hide_it() {
    let core = TestCore::new().await;
    let (upstream, _) = google(&core);
    let mut tested = gmail(&core, |_| {}).await;
    let mut called = find_mcp(&core, tested.id).await;
    call(&upstream, &mut called).await.unwrap_err();

    // `tested` was read before the call was refused.
    upstream.test_and_update_status(&mut tested).await.unwrap();
    assert_eq!(
        find_mcp(&core, tested.id).await.health(),
        McpHealth::AwaitingSignIn
    );
    assert_eq!(tested.health(), McpHealth::AwaitingSignIn);
}

#[tokio::test]
async fn a_refused_static_credential_is_not_an_oauth_sign_in() {
    let core = TestCore::new().await;
    let (upstream, calls) = google(&core);
    let mut mcp = gmail(&core, |mcp| {
        mcp.auth_type = McpAuthType::Bearer;
        mcp.status = McpStatus::Ready;
    })
    .await;
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    assert!(
        call(&upstream, &mut mcp)
            .await
            .unwrap_err()
            .is_unauthorized()
    );
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(saved.oauth_support, None);
    // Nor is its provider looked for.
    assert!(calls.to(METADATA).is_empty());
}

#[tokio::test]
async fn connects_with_the_client_entered_for_it_and_then_calls_its_tools() {
    let core = TestCore::new().await;
    let (upstream, calls) = upstream(&core, |call| match call.url.as_str() {
        // Renewed without another refresh token, as Google does.
        "https://oauth2.example/token"
            if call.form("grant_type").as_deref() == Some("refresh_token") =>
        {
            json_response(json!({
                "access_token": "renewed-token",
                "token_type": "Bearer",
                "expires_in": 3600,
            }))
        }
        MCP_URL if call.header("authorization").as_deref() == Some("Bearer renewed-token") => {
            mcp_answer(
                call,
                &json!([]),
                &json!({ "content": [{ "type": "text", "text": "RENEWED" }] }),
            )
        }
        _ => google_call(call),
    });
    let mut mcp = gmail(&core, |mcp| {
        mcp.oauth_support = Some(McpOauthSupport::Challenged);
        mcp.mark_awaiting_sign_in();
    })
    .await;
    let session = MemorySession::new();

    // The provider registers none: the message says what to enter.
    let error = upstream
        .start_oauth_flow(&session, &mut mcp)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Create an OAuth client")
            && error.contains(CALLBACK)
            && error.ends_with("under Custom OAuth client"),
        "{error}"
    );

    enter_client(&core, &mut mcp);
    mcp.oauth_requested_scopes = Some("gmail.readonly".into());
    mcp.save(&*core.db).await.unwrap();
    let url = Url::parse(&upstream.start_oauth_flow(&session, &mut mcp).await.unwrap()).unwrap();
    for (name, value) in [
        ("client_id", "google-client"),
        ("redirect_uri", CALLBACK),
        ("scope", "gmail.readonly"),
        // Without these two Google issues no refresh token.
        ("access_type", "offline"),
        ("prompt", "consent"),
    ] {
        let values: Vec<_> = url.query_pairs().filter(|(key, _)| key == name).collect();
        assert_eq!(values.len(), 1, "{name}");
        assert_eq!(values[0].1, value, "{name}");
    }
    let state = url
        .query_pairs()
        .find(|(key, _)| key == "state")
        .unwrap()
        .1
        .into_owned();
    let pending = read_oauth_session(&session, Some(&state)).unwrap();
    upstream
        .exchange_authorization_code(&mut mcp, &pending, "code", None)
        .await
        .unwrap();
    upstream.test_and_update_status(&mut mcp).await.unwrap();

    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(saved.oauth_support, Some(McpOauthSupport::Offered));
    assert_eq!(saved.entered_oauth_client(), Some("google-client"));
    // `google-client:google-secret`, and in the header only.
    const BASIC: &str = "Basic Z29vZ2xlLWNsaWVudDpnb29nbGUtc2VjcmV0";
    let token_request = &calls.to("https://oauth2.example/token")[0];
    assert_eq!(
        token_request.header("authorization").as_deref(),
        Some(BASIC)
    );
    assert_eq!(token_request.form("client_secret"), None);
    let mut mcp = saved;
    assert_eq!(
        call(&upstream, &mut mcp).await.unwrap()["content"][0]["text"],
        "INBOX"
    );

    // Once expired, it is renewed with the same client, and goes on with the
    // refresh token it has.
    let mut mcp = expire(&core, mcp.id).await;
    calls.clear();
    assert_eq!(
        call(&upstream, &mut mcp).await.unwrap()["content"][0]["text"],
        "RENEWED"
    );
    let renewals = calls.to("https://oauth2.example/token");
    assert_eq!(renewals.len(), 1);
    assert_eq!(renewals[0].header("authorization").as_deref(), Some(BASIC));
    assert_eq!(
        renewals[0].form("refresh_token").as_deref(),
        Some("refresh-token")
    );
    assert!(
        calls
            .to(MCP_URL)
            .iter()
            .all(|call| call.header("authorization").as_deref() == Some("Bearer renewed-token"))
    );
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(
        decrypt(&core, &saved.oauth_refresh_token).as_deref(),
        Some("refresh-token")
    );
}
