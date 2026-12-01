//! A server that answers the handshake and lists its tools to anyone, and
//! asks for an account once a tool is called, as Google's hosted MCPs do.
//! Its provider registers no client by itself.

mod support;

use std::sync::Arc;

use mymcps_core::models::{Mcp, McpAuthType, McpHealth, McpOauthSupport, McpStatus};
use mymcps_core::{TestCore, Timestamp};
use mymcps_upstream::{Upstream, UpstreamError, read_oauth_session};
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
async fn the_test_of_a_server_that_stopped_asking_for_a_sign_in_finds_it_ready() {
    let core = TestCore::new().await;
    let (upstream, _) = upstream(&core, |call| match call.url.as_str() {
        MCP_URL => mcp_answer(call, &json!([]), &json!({})),
        _ => not_found(),
    });
    let mut mcp = gmail(&core, |mcp| {
        mcp.oauth_support = Some(McpOauthSupport::Challenged);
        mcp.mark_awaiting_sign_in();
    })
    .await;
    upstream.test_and_update_status(&mut mcp).await.unwrap();
    let saved = find_mcp(&core, mcp.id).await;
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(saved.oauth_support, None);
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
    assert_eq!(saved.health(), McpHealth::Ready);
    assert_eq!(saved.oauth_support, None);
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
    let (upstream, calls) = google(&core);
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
        error.contains("Create an OAuth client") && error.contains(CALLBACK),
        "{error}"
    );

    mcp.oauth_client_id = Some("google-client".into());
    mcp.oauth_client_secret = encrypt(&core, "google-secret");
    mcp.oauth_scopes = Some("gmail.readonly".into());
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
    let token_request = &calls.to("https://oauth2.example/token")[0];
    assert!(
        token_request.form("client_secret").as_deref() == Some("google-secret")
            || token_request.header("authorization").is_some()
    );
    let mut mcp = saved;
    assert_eq!(
        call(&upstream, &mut mcp).await.unwrap()["content"][0]["text"],
        "INBOX"
    );
}
