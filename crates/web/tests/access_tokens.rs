//! Port of `tests/functional/access_tokens.spec.ts`,
//! `hardening_auth_history.spec.ts` and the token cases of
//! `vine_route_params.spec.ts`, and of what the server does in the browser
//! specs `access_token_cleanup`, `access_token_edit_modal`,
//! `mcp_install_modal` and `date_formatting`.

use chrono::{DateTime, Duration, DurationRound, SubsecRound, Utc};
use http::StatusCode;
use mymcps_core::Timestamp;
use mymcps_core::models::{AccessToken, OauthClient, ScopeMode, User};
use mymcps_gateway::access_token::{self, NewAccessToken, NewOauthGrant};
use mymcps_web::install_config::{McpClient, McpInstallAuthMode, create_mcp_install_config};
use mymcps_web::testing::factories::{create_admin, create_mcp, create_member};
use mymcps_web::testing::screens::{
    all, attribute, element, find as locate, heading, inner_text, is_live, text,
};
use mymcps_web::testing::{TestApp, TestResponse};
use serde_json::json;

const CREATED: &str = "Access token created — copy it now, it will not be shown again";

async fn create_token(
    app: &TestApp,
    user: &User,
    name: &str,
    mcp_ids: &[i64],
    expires_at: Option<DateTime<Utc>>,
) -> AccessToken {
    access_token::create(
        &app.core.db,
        NewAccessToken {
            name,
            scope_mode: if mcp_ids.is_empty() {
                ScopeMode::All
            } else {
                ScopeMode::Selected
            },
            mcp_ids,
            expires_at: expires_at.map(Timestamp::from),
            created_by: user.id,
            team_id: mymcps_core::models::Team::ROOT_ID,
        },
    )
    .await
    .unwrap()
    .token
}

async fn create_revoked_token(app: &TestApp, user: &User, name: &str) -> AccessToken {
    let mut token = create_token(app, user, name, &[], None).await;
    token.revoked_at = Some(Timestamp::now());
    token.save(&*app.core.db).await.unwrap();
    token
}

async fn create_oauth_connection(app: &TestApp, user: &User, name: &str) -> AccessToken {
    create_oauth_grant_with(app, user, name, "mcp:tools")
        .await
        .token
}

async fn create_oauth_grant_with(
    app: &TestApp,
    user: &User,
    name: &str,
    scopes: &str,
) -> access_token::CreatedOauthTokens {
    let mut client = OauthClient {
        client_id: format!("mcp_client_{name}"),
        client_name: name.to_string(),
        redirect_uris: "[\"http://127.0.0.1/callback\"]".into(),
        token_endpoint_auth_method: "none".into(),
        grant_types: "[\"authorization_code\",\"refresh_token\"]".into(),
        response_types: "[\"code\"]".into(),
        scope: "mcp:tools".into(),
        ..Default::default()
    };
    client.insert(&*app.core.db).await.unwrap();
    access_token::create_oauth_grant(
        &*app.core.db,
        NewOauthGrant {
            name,
            client_id: client.id,
            client_supports_refresh: true,
            scopes,
            resource: "http://localhost:3333/mcp",
            created_by: user.id,
            team_id: mymcps_core::models::Team::ROOT_ID,
        },
    )
    .await
    .unwrap()
}

async fn find_by_name(app: &TestApp, name: &str) -> Option<AccessToken> {
    sqlx::query_as("select * from `access_tokens` where `name` = ?")
        .bind(name)
        .fetch_optional(&*app.core.db)
        .await
        .unwrap()
}

async fn find(app: &TestApp, id: i64) -> Option<AccessToken> {
    AccessToken::find(&*app.core.db, id).await.unwrap()
}

async fn mcp_ids(app: &TestApp, token: &AccessToken) -> Vec<i64> {
    sqlx::query_scalar(
        "select `mcp_id` from `access_token_mcps` where `access_token_id` = ? order by `mcp_id` asc",
    )
    .bind(token.id)
    .fetch_all(&*app.core.db)
    .await
    .unwrap()
}

fn flashed_text(response: &TestResponse, key: &str) -> Option<String> {
    response
        .flashed(key)
        .and_then(|value| value.as_str().map(str::to_string))
}

/// `prefix` followed by 32 random bytes in base64url.
fn is_secret(text: &str, prefix: &str) -> bool {
    text.strip_prefix(prefix).is_some_and(|random| {
        random.len() == 43
            && random
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    })
}

/// The page the browser lands on after a response, with what it flashed.
async fn follow(app: &TestApp, response: &TestResponse) -> TestResponse {
    let location = response
        .location()
        .or_else(|| response.header("x-location"))
        .expect("a response that sends the browser on");
    app.get(location).session(response.session()).send().await
}

/// The new token the page shows in its banner.
fn created_token(page: &str) -> String {
    let banner = element(page, "data-created", "");
    text(element(banner, "data-copy-value", "created-token"))
}

/// The tag of the input a screen names with `data-testid`.
fn input<'a>(page: &'a str, testid: &str) -> &'a str {
    let at = page
        .find(&format!(" data-testid=\"{testid}\""))
        .unwrap_or_else(|| panic!("no input {testid}"));
    let start = page[..at].rfind('<').unwrap();
    &page[start..at + page[at..].find('>').unwrap() + 1]
}

/// The markup of the row of the list that names this token.
fn table_row<'a>(page: &'a str, name: &str) -> &'a str {
    let table = element(page, "data-table", "tokens");
    let body = &table[table.find("<tbody>").expect("a table body")..];
    body.split("<tr")
        .skip(1)
        .find(|row| row.contains(&format!(">{name}</div>")))
        .unwrap_or_else(|| panic!("no row for {name}"))
}

/// The text of each cell of a row.
fn cells(row: &str) -> Vec<String> {
    row.split("<td")
        .skip(1)
        .map(|cell| text(&format!("<td{cell}")))
        .collect()
}

/// What the menu of a row offers, in its order.
fn actions(row: &str) -> Vec<&str> {
    attribute(row, "data-actions")
        .map_or(Vec::new(), |actions| actions.split_whitespace().collect())
}

/// The status badge of a row: its tone and its text.
fn status(row: &str) -> (String, String) {
    let (tone, badge) = all(row, "data-badge").pop().expect("a status badge");
    (tone, text(badge))
}

/// The names of the rows of the list, in its order.
fn row_names(page: &str) -> Vec<String> {
    all(page, "data-token")
        .into_iter()
        .map(|(_, cell)| text(cell))
        .collect()
}

/// The segments of a segmented control: the label of each, and the key
/// of the chosen one.
fn segments(page: &str, name: &str) -> (Vec<String>, String) {
    let control = element(page, "data-segmented", name);
    let segments = all(control, "data-segment");
    let chosen = segments
        .iter()
        .find(|(_, segment)| segment.contains("data-chosen=\"true\""))
        .map(|(key, _)| key.clone())
        .expect("a chosen segment");
    (
        segments.iter().map(|(_, segment)| text(segment)).collect(),
        chosen,
    )
}

/// The snippet the install panel shows: which one, and its code.
fn snippet(page: &str) -> (String, String) {
    let panel = element(page, "data-section", "install");
    let (id, block) = all(panel, "data-snippet").pop().expect("a snippet");
    (id, inner_text(element(block, "data-code", "")))
}

/// Whether the snippet of the install panel can be copied.
fn copyable(page: &str) -> bool {
    locate(
        element(page, "data-section", "install"),
        "data-action",
        "copy-snippet",
    )
    .is_some()
}

// ------------------------------------------------------------ access tokens

#[tokio::test]
async fn creates_a_token_and_flashes_plaintext_only_once() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let response = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .form(&[("name", "Production agent"), ("scopeMode", "all")])
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.location(), Some("/tokens"));
    assert_eq!(flashed_text(&response, "success").as_deref(), Some(CREATED));

    let plaintext = flashed_text(&response, "createdPlaintext").unwrap();
    assert!(is_secret(&plaintext, "mcp_"), "{plaintext}");

    let token = find_by_name(&app, "Production agent").await.unwrap();
    assert_ne!(token.token_hash, plaintext);
    assert_eq!(token.token_hash, access_token::hash(&plaintext));
    assert!(!token.is_revoked());
    assert_eq!(token.created_by, admin.id);

    // The page that follows shows the token, in a banner and in the install
    // panel, and the browser is told to keep no copy of it.
    let shown = follow(&app, &response).await;
    assert_eq!(shown.status, StatusCode::OK);
    assert_eq!(shown.header("cache-control"), Some("no-store"));
    let page = shown.text();
    assert!(is_live(&page));
    assert_eq!(created_token(&page), plaintext);
    assert_eq!(
        attribute(element(&page, "data-created", ""), "role"),
        Some("status")
    );
    // The sentence is the banner's: it is not said again in a toast.
    assert_eq!(page.matches(CREATED).count(), 1);
    // The banner, the field of the install panel and the snippet it shows.
    assert_eq!(page.matches(&plaintext).count(), 3);

    // The page after that one has nothing of it left.
    let later = app.get("/tokens").session(shown.session()).send().await;
    assert_eq!(later.status, StatusCode::OK);
    let later = later.text();
    assert!(!later.contains(&plaintext));
    assert!(!later.contains(CREATED));
    assert!(locate(&later, "data-created", "").is_none());
    assert!(locate(&later, "data-section", "install").is_none());
}

#[tokio::test]
async fn answers_the_page_script_with_where_to_go_and_never_with_the_token() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let response = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .header("x-requested-with", "fetch")
        .form(&[("name", "Scripted agent"), ("scopeMode", "all")])
        .send()
        .await;

    assert_eq!(response.status, StatusCode::NO_CONTENT);
    assert_eq!(response.header("x-location"), Some("/tokens"));
    let plaintext = flashed_text(&response, "createdPlaintext").unwrap();
    assert!(!response.text().contains(&plaintext));
    for (_, value) in &response.headers {
        if let Ok(value) = value.to_str() {
            assert!(!value.contains(&plaintext));
        }
    }
    assert_eq!(
        created_token(&follow(&app, &response).await.text()),
        plaintext
    );
}

#[tokio::test]
async fn rejects_selected_mcp_ids_that_do_not_exist() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |_| {}).await;

    let response = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .form(&[
            ("name", "Selected agent"),
            ("scopeMode", "selected"),
            ("mcpIds[]", &mcp.id.to_string()),
            ("mcpIds[]", "999999"),
        ])
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.redirect_path().as_deref(), Some("/tokens"));
    assert_eq!(
        flashed_text(&response, "error").as_deref(),
        Some("One or more selected MCPs do not exist")
    );
    assert!(find_by_name(&app, "Selected agent").await.is_none());
}

#[tokio::test]
async fn creates_a_token_limited_to_the_selected_mcps() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let first = create_mcp(&app, admin.id, |_| {}).await;
    let second = create_mcp(&app, admin.id, |_| {}).await;
    create_mcp(&app, admin.id, |_| {}).await;

    let response = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .form(&[
            ("name", "Selected agent"),
            ("scopeMode", "selected"),
            ("mcpIds[]", &first.id.to_string()),
            ("mcpIds[]", &second.id.to_string()),
            ("expiresAt", "2035-09-06T11:13"),
        ])
        .send()
        .await;

    assert_eq!(flashed_text(&response, "success").as_deref(), Some(CREATED));
    let token = find_by_name(&app, "Selected agent").await.unwrap();
    assert_eq!(token.scope_mode, ScopeMode::Selected);
    assert_eq!(mcp_ids(&app, &token).await, vec![first.id, second.id]);
    // Without the page script the field has no zone: it is read as UTC.
    assert_eq!(
        token
            .expires_at
            .map(|expires_at| expires_at.to_iso())
            .as_deref(),
        Some("2035-09-06T11:13:00.000Z")
    );

    // The same MCP twice is one MCP too many.
    let repeated = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .form(&[
            ("name", "Repeating agent"),
            ("scopeMode", "selected"),
            ("mcpIds[]", &first.id.to_string()),
            ("mcpIds[]", &first.id.to_string()),
        ])
        .send()
        .await;
    assert_eq!(
        flashed_text(&repeated, "error").as_deref(),
        Some("One or more selected MCPs do not exist")
    );
}

#[tokio::test]
async fn sends_a_refused_token_form_back_with_its_errors() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    // To the screen: what is wrong with each field, for its form to show.
    let response = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .header("x-requested-with", "fetch")
        .form(&[("name", " "), ("scopeMode", "selected")])
        .send()
        .await;
    assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        response.json(),
        json!({
            "message": "The name field must be defined",
            "errors": {
                "name": "The name field must be defined",
                "mcpIds": "The mcpIds field must be defined",
            },
        })
    );
    assert!(find_by_name(&app, " ").await.is_none());

    // To a browser without the script: the first error, on the page it came from.
    let plain = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .header("host", "localhost:3333")
        .header("referer", "http://localhost:3333/tokens?status=active")
        .form(&[("name", "x"), ("scopeMode", "somewhere")])
        .send()
        .await;
    assert_eq!(plain.status, StatusCode::FOUND);
    assert_eq!(plain.location(), Some("/tokens?status=active"));
    assert_eq!(
        flashed_text(&plain, "error").as_deref(),
        Some("The selected scopeMode is invalid")
    );

    let unreadable_date = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .header("x-requested-with", "fetch")
        .form(&[
            ("name", "Dated agent"),
            ("scopeMode", "all"),
            ("expiresAt", "tomorrow"),
        ])
        .send()
        .await;
    assert_eq!(unreadable_date.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        unreadable_date.json()["errors"]["expiresAt"],
        "The expiresAt field must be a datetime value"
    );
    assert!(find_by_name(&app, "Dated agent").await.is_none());
}

#[tokio::test]
async fn updates_token_settings_without_rotating_its_secret() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let first_mcp = create_mcp(&app, admin.id, |mcp| mcp.name = "First MCP".into()).await;
    let second_mcp = create_mcp(&app, admin.id, |mcp| mcp.name = "Second MCP".into()).await;
    let created = create_token(&app, &admin, "Original token", &[], None).await;
    let expires_at = (Utc::now() + Duration::days(7))
        .duration_trunc(Duration::minutes(1))
        .unwrap();

    let response = app
        .put(&format!("/tokens/{}", created.id))
        .login_as(&admin)
        .csrf()
        .form(&[
            ("name", "Updated token"),
            ("scopeMode", "selected"),
            ("mcpIds[]", &first_mcp.id.to_string()),
            ("mcpIds[]", &second_mcp.id.to_string()),
            (
                "expiresAt",
                &expires_at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            ),
        ])
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.redirect_path().as_deref(), Some("/tokens"));
    assert_eq!(
        flashed_text(&response, "success").as_deref(),
        Some("Token updated")
    );

    let updated = find(&app, created.id).await.unwrap();
    assert_eq!(updated.name, "Updated token");
    assert_eq!(updated.scope_mode, ScopeMode::Selected);
    assert_eq!(
        updated
            .expires_at
            .map(|expires_at| expires_at.as_datetime()),
        Some(expires_at)
    );
    assert_eq!(
        mcp_ids(&app, &updated).await,
        vec![first_mcp.id, second_mcp.id]
    );
    assert_eq!(updated.token_hash, created.token_hash);
    assert_eq!(updated.token_prefix, created.token_prefix);
    assert_eq!(updated.created_by, admin.id);
    assert_eq!(updated.revoked_at, None);
}

#[tokio::test]
async fn clears_selected_mcps_and_reactivates_an_expired_token() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |_| {}).await;
    let created = create_token(
        &app,
        &admin,
        "Expired token",
        &[mcp.id],
        Some(Utc::now() - Duration::days(1)),
    )
    .await;
    assert!(!created.is_usable());

    // As a browser sends it: a POST that stands for a PUT.
    let response = app
        .post(&format!("/tokens/{}?_method=PUT", created.id))
        .login_as(&admin)
        .csrf()
        .form(&[
            ("name", "Reactivated token"),
            ("scopeMode", "all"),
            ("expiresAt", ""),
        ])
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.location(), Some("/tokens"));
    assert_eq!(
        flashed_text(&response, "success").as_deref(),
        Some("Token updated")
    );

    let updated = find(&app, created.id).await.unwrap();
    assert_eq!(updated.scope_mode, ScopeMode::All);
    assert_eq!(updated.expires_at, None);
    assert!(mcp_ids(&app, &updated).await.is_empty());
    assert!(updated.is_usable());
}

#[tokio::test]
async fn rejects_invalid_mcp_ids_without_changing_token_settings() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |_| {}).await;
    let created = create_token(&app, &admin, "Unchanged token", &[], None).await;

    let response = app
        .put(&format!("/tokens/{}", created.id))
        .login_as(&admin)
        .csrf()
        .form(&[
            ("name", "Rejected update"),
            ("scopeMode", "selected"),
            ("mcpIds[]", &mcp.id.to_string()),
            ("mcpIds[]", "999999"),
        ])
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(
        flashed_text(&response, "error").as_deref(),
        Some("One or more selected MCPs do not exist")
    );

    let unchanged = find(&app, created.id).await.unwrap();
    assert_eq!(unchanged.name, "Unchanged token");
    assert_eq!(unchanged.scope_mode, ScopeMode::All);
}

#[tokio::test]
async fn rejects_updates_to_missing_and_revoked_tokens() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let created = create_revoked_token(&app, &admin, "Revoked token").await;
    let connection = create_oauth_connection(&app, &admin, "Claude Desktop").await;
    let update = |path: String| {
        app.put(&path)
            .login_as(&admin)
            .csrf()
            .form(&[("name", "Rejected update"), ("scopeMode", "all")])
            .send()
    };

    let revoked_response = update(format!("/tokens/{}", created.id)).await;
    assert_eq!(revoked_response.status, StatusCode::FOUND);
    assert_eq!(
        flashed_text(&revoked_response, "error").as_deref(),
        Some("Revoked tokens cannot be edited")
    );

    let missing_response = update("/tokens/999999".into()).await;
    assert_eq!(missing_response.status, StatusCode::FOUND);
    assert_eq!(
        flashed_text(&missing_response, "error").as_deref(),
        Some("Token not found")
    );
    assert_eq!(find(&app, created.id).await.unwrap().name, "Revoked token");

    let oauth_response = update(format!("/tokens/{}", connection.id)).await;
    assert_eq!(oauth_response.status, StatusCode::FOUND);
    assert_eq!(
        flashed_text(&oauth_response, "error").as_deref(),
        Some("OAuth connections cannot be edited — revoke the connection instead")
    );
    assert_eq!(
        find(&app, connection.id).await.unwrap().name,
        "Claude Desktop"
    );

    // The edit dialog says the same, to the script and to a plain request.
    for (id, message) in [
        (created.id, "Revoked tokens cannot be edited"),
        (999999, "Token not found"),
        (
            connection.id,
            "OAuth connections cannot be edited — revoke the connection instead",
        ),
    ] {
        let scripted = app
            .get(&format!("/tokens/{id}/edit"))
            .login_as(&admin)
            .header("x-requested-with", "fetch")
            .send()
            .await;
        assert_eq!(scripted.status, StatusCode::NO_CONTENT);
        assert_eq!(scripted.header("x-location"), Some("/tokens"));
        assert_eq!(flashed_text(&scripted, "error").as_deref(), Some(message));

        let plain = app
            .get(&format!("/tokens/{id}/edit"))
            .login_as(&admin)
            .send()
            .await;
        assert_eq!(plain.status, StatusCode::FOUND);
        assert_eq!(plain.location(), Some("/tokens"));
        assert_eq!(flashed_text(&plain, "error").as_deref(), Some(message));
    }
}

#[tokio::test]
async fn validates_the_token_route_parameter_with_vine() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let response = app
        .put("/tokens/not-a-token-id")
        .login_as(&admin)
        .csrf()
        .form(&[("name", "Invalid token id"), ("scopeMode", "all")])
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(
        response.flashed("errors"),
        Some(json!({ "id": "The id field must be a number" }))
    );
    assert_eq!(
        flashed_text(&response, "error").as_deref(),
        Some("The id field must be a number")
    );
}

#[tokio::test]
async fn an_id_that_is_not_a_number_is_answered_like_a_missing_record() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    for path in [
        "/tokens/abc/revoke",
        "/tokens/1.5/revoke",
        "/tokens/0/revoke",
    ] {
        let response = app.post(path).login_as(&admin).csrf().send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
        assert_eq!(
            flashed_text(&response, "error").as_deref(),
            Some("Token not found"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn revokes_a_token() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let created = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .form(&[("name", "Revocable agent"), ("scopeMode", "all")])
        .send()
        .await;
    let token = find_by_name(&app, "Revocable agent").await.unwrap();

    let response = app
        .post(&format!("/tokens/{}/revoke", token.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;

    assert_eq!(created.status, StatusCode::FOUND);
    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.redirect_path().as_deref(), Some("/tokens"));
    assert_eq!(
        flashed_text(&response, "success").as_deref(),
        Some("Token revoked")
    );
    assert!(find(&app, token.id).await.unwrap().is_revoked());

    let again = app
        .post(&format!("/tokens/{}/revoke", token.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(
        flashed_text(&again, "error").as_deref(),
        Some("Token already revoked")
    );
}

#[tokio::test]
async fn removes_the_permission_to_manage_mcps_and_keeps_the_connection() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let managing =
        create_oauth_grant_with(&app, &admin, "Managing agent", "mcp:tools mcps:manage").await;
    create_oauth_connection(&app, &admin, "Reading agent").await;
    let manual = create_token(&app, &admin, "Manual agent", &[], None).await;

    // Only the connection that holds the permission says so, and offers to remove it.
    let page = app.get("/tokens").login_as(&admin).send().await.text();
    let managing_row = table_row(&page, "Managing agent");
    // A line under the name: the Type column keeps a single badge.
    assert!(locate(managing_row, "data-manages-mcps", "").is_some());
    assert_eq!(cells(managing_row)[0], "Managing agent Manages MCPs");
    assert_eq!(cells(managing_row)[1], "OAuth");
    // Every action of a row is in its menu, so the column never outgrows the table.
    assert_eq!(actions(managing_row), ["remove-mcp-management", "revoke"]);
    assert_eq!(
        attribute(managing_row, "aria-label"),
        Some("Actions for Managing agent")
    );
    for name in ["Reading agent", "Manual agent"] {
        let row = table_row(&page, name);
        assert!(locate(row, "data-manages-mcps", "").is_none(), "{name}");
        assert!(!actions(row).contains(&"remove-mcp-management"), "{name}");
    }
    assert_eq!(page.matches("Manages MCPs").count(), 1);

    // A plain post, as a form without the script sends it.
    let forged = app
        .post(&format!(
            "/tokens/{}/remove-mcp-management",
            managing.token.id
        ))
        .login_as(&admin)
        .api()
        .send()
        .await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);

    let response = app
        .post(&format!(
            "/tokens/{}/remove-mcp-management",
            managing.token.id
        ))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.redirect_path().as_deref(), Some("/tokens"));
    assert_eq!(
        flashed_text(&response, "success").as_deref(),
        Some("MCP management removed")
    );

    // Only that scope went: the connection is still there and works.
    let kept = find(&app, managing.token.id).await.unwrap();
    assert_eq!(kept.oauth_scopes.as_deref(), Some("mcp:tools"));
    assert!(kept.is_active() && !kept.is_revoked());
    assert!(
        access_token::find_usable_by_plaintext(&app.core.db, &managing.plaintext)
            .await
            .unwrap()
            .is_some()
    );
    let page = app.get("/tokens").login_as(&admin).send().await.text();
    assert!(!page.contains("Manages MCPs"));
    assert!(!page.contains("remove-mcp-management"));
    assert_eq!(actions(table_row(&page, "Managing agent")), ["revoke"]);

    // Nothing is left to remove, and a manual token never had it.
    for id in [managing.token.id, manual.id] {
        let again = app
            .post(&format!("/tokens/{id}/remove-mcp-management"))
            .login_as(&admin)
            .csrf()
            .send()
            .await;
        assert_eq!(
            flashed_text(&again, "error").as_deref(),
            Some("This connection cannot manage MCPs")
        );
    }
    let missing = app
        .post("/tokens/9999/remove-mcp-management")
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(
        flashed_text(&missing, "error").as_deref(),
        Some("Token not found")
    );
}

#[tokio::test]
async fn lets_a_member_remove_the_permission_only_from_their_own_connection() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let own = create_oauth_grant_with(&app, &member, "Own agent", "mcp:tools mcps:manage").await;
    let theirs =
        create_oauth_grant_with(&app, &admin, "Admin agent", "mcp:tools mcps:manage").await;

    let refused = app
        .post(&format!(
            "/tokens/{}/remove-mcp-management",
            theirs.token.id
        ))
        .login_as(&member)
        .csrf()
        .send()
        .await;
    assert_eq!(
        flashed_text(&refused, "error").as_deref(),
        Some("Token not found")
    );
    assert_eq!(
        find(&app, theirs.token.id)
            .await
            .unwrap()
            .oauth_scopes
            .as_deref(),
        Some("mcp:tools mcps:manage")
    );

    let removed = app
        .post(&format!("/tokens/{}/remove-mcp-management", own.token.id))
        .login_as(&member)
        .csrf()
        .send()
        .await;
    assert_eq!(
        flashed_text(&removed, "success").as_deref(),
        Some("MCP management removed")
    );
    assert_eq!(
        find(&app, own.token.id)
            .await
            .unwrap()
            .oauth_scopes
            .as_deref(),
        Some("mcp:tools")
    );

    // An admin can do it to the connection of a member.
    let own_again =
        create_oauth_grant_with(&app, &member, "Own agent 2", "mcp:tools mcps:manage").await;
    let removed = app
        .post(&format!(
            "/tokens/{}/remove-mcp-management",
            own_again.token.id
        ))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(
        flashed_text(&removed, "success").as_deref(),
        Some("MCP management removed")
    );
}

#[tokio::test]
async fn refuses_changes_without_a_csrf_token_and_requests_without_a_session() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_token(&app, &admin, "Kept token", &[], None).await;

    let forged = app
        .post(&format!("/tokens/{}/revoke", token.id))
        .login_as(&admin)
        .api()
        .send()
        .await;
    assert_eq!(forged.status, StatusCode::FORBIDDEN);
    assert!(!find(&app, token.id).await.unwrap().is_revoked());

    for path in ["/tokens", "/tokens/new", "/tokens/install"] {
        let guest = app.get(path).send().await;
        assert_eq!(guest.status, StatusCode::FOUND, "{path}");
        assert_eq!(guest.location(), Some("/login"), "{path}");
    }
    let guest = app
        .post("/tokens")
        .csrf()
        .form(&[("name", "Guest token"), ("scopeMode", "all")])
        .send()
        .await;
    assert_eq!(guest.location(), Some("/login"));
    assert!(find_by_name(&app, "Guest token").await.is_none());

    // Tokens are not an administrator's matter only: a member has the
    // page too, with the tokens they made themselves and no one else's.
    let member = create_member(&app).await;
    create_token(&app, &member, "Member token", &[], None).await;
    let page = app.get("/tokens").login_as(&member).send().await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.text().contains("Member token"));
    assert!(!page.text().contains("Kept token"));
    let page = app.get("/tokens").login_as(&admin).send().await.text();
    assert!(page.contains("Member token") && page.contains("Kept token"));
}

#[tokio::test]
async fn marks_an_active_token_that_ends_within_a_week_as_expiring() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    create_token(
        &app,
        &admin,
        "Soon token",
        &[],
        Some(Utc::now() + Duration::days(3)),
    )
    .await;
    create_token(
        &app,
        &admin,
        "Later token",
        &[],
        Some(Utc::now() + Duration::days(30)),
    )
    .await;

    let page = app.get("/tokens").login_as(&admin).send().await.text();
    assert_eq!(
        status(table_row(&page, "Soon token")),
        ("warning".into(), "Expiring".into())
    );
    assert_eq!(
        status(table_row(&page, "Later token")),
        ("success".into(), "Active".into())
    );
}

// ---------------------------------------------------- access token cleanup

struct CleanupTokens {
    admin: User,
    active: AccessToken,
    expired: AccessToken,
    revoked: AccessToken,
}

async fn create_cleanup_tokens(app: &TestApp) -> CleanupTokens {
    let admin = create_admin(app).await;
    let active = create_token(app, &admin, "Active token", &[], None).await;
    let expired = create_token(
        app,
        &admin,
        "Expired token",
        &[],
        Some(Utc::now() - Duration::minutes(1)),
    )
    .await;
    let revoked = create_revoked_token(app, &admin, "Revoked token").await;
    CleanupTokens {
        admin,
        active,
        expired,
        revoked,
    }
}

#[tokio::test]
async fn marks_only_expired_and_revoked_tokens_as_deletable() {
    let app = TestApp::new().await;
    let tokens = create_cleanup_tokens(&app).await;

    let response = app.get("/tokens").login_as(&tokens.admin).send().await;

    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();
    // What can be deleted is deleted; what is active can only be revoked.
    for name in ["Revoked token", "Expired token"] {
        let row = actions(table_row(&page, name));
        assert!(
            row.contains(&"delete") && !row.contains(&"revoke"),
            "{name}"
        );
    }
    let active = actions(table_row(&page, "Active token"));
    assert!(active.contains(&"revoke") && !active.contains(&"delete"));

    // Newest first, each with its status.
    assert_eq!(
        row_names(&page),
        ["Revoked token", "Expired token", "Active token"]
    );
    assert_eq!(
        status(table_row(&page, "Revoked token")),
        ("neutral".into(), "Revoked".into())
    );
    assert_eq!(
        status(table_row(&page, "Expired token")),
        ("neutral".into(), "Expired".into())
    );
    assert_eq!(
        status(table_row(&page, "Active token")),
        ("success".into(), "Active".into())
    );

    // "Delete all" counts every token that can be deleted, and no other.
    let toolbar = element(&page, "data-toolbar", "");
    assert_eq!(
        text(element(toolbar, "data-deletable", "2")),
        "2 expired or revoked"
    );
    assert_eq!(
        attribute(element(toolbar, "data-action", "delete-all"), "aria-label"),
        Some("Delete all expired and revoked tokens")
    );
}

#[tokio::test]
async fn deletes_selected_expired_and_revoked_tokens_while_preserving_active_tokens() {
    let app = TestApp::new().await;
    let tokens = create_cleanup_tokens(&app).await;

    let response = app
        .delete("/tokens")
        .login_as(&tokens.admin)
        .csrf()
        .json(json!({ "ids": [tokens.expired.id, tokens.revoked.id] }))
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.redirect_path().as_deref(), Some("/tokens"));
    assert_eq!(
        flashed_text(&response, "success").as_deref(),
        Some("2 tokens deleted")
    );
    assert!(find(&app, tokens.expired.id).await.is_none());
    assert!(find(&app, tokens.revoked.id).await.is_none());
    assert!(find(&app, tokens.active.id).await.is_some());
}

#[tokio::test]
async fn rejects_the_entire_deletion_when_an_active_token_is_selected() {
    let app = TestApp::new().await;
    let tokens = create_cleanup_tokens(&app).await;

    let response = app
        .delete("/tokens")
        .login_as(&tokens.admin)
        .csrf()
        .json(json!({ "ids": [tokens.active.id, tokens.expired.id] }))
        .send()
        .await;

    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(
        flashed_text(&response, "error").as_deref(),
        Some("Active tokens must be revoked before they can be deleted")
    );
    assert!(find(&app, tokens.active.id).await.is_some());
    assert!(find(&app, tokens.expired.id).await.is_some());
}

#[tokio::test]
async fn deletes_what_the_forms_of_the_page_send() {
    let app = TestApp::new().await;
    let tokens = create_cleanup_tokens(&app).await;
    let connection = create_oauth_connection(&app, &tokens.admin, "Old laptop").await;
    let admin = &tokens.admin;
    let delete = |ids: Vec<i64>| {
        let ids: Vec<String> = ids.iter().map(i64::to_string).collect();
        let fields: Vec<(&str, &str)> = ids.iter().map(|id| ("ids[]", id.as_str())).collect();
        app.post("/tokens?_method=DELETE&status=inactive")
            .login_as(admin)
            .csrf()
            .form(&fields)
            .send()
    };

    // One row: back to the view the form was sent from.
    let single = delete(vec![tokens.expired.id]).await;
    assert_eq!(single.status, StatusCode::FOUND);
    assert_eq!(single.location(), Some("/tokens?status=inactive"));
    assert_eq!(
        flashed_text(&single, "success").as_deref(),
        Some("1 token deleted")
    );
    assert!(find(&app, tokens.expired.id).await.is_none());

    // A token that is gone refuses the whole deletion, and so does one checked twice in a row.
    let missing = delete(vec![tokens.revoked.id, tokens.expired.id]).await;
    assert_eq!(
        flashed_text(&missing, "error").as_deref(),
        Some("One or more tokens no longer exist")
    );
    assert!(find(&app, tokens.revoked.id).await.is_some());

    // A live OAuth connection is active, whatever its access token: it stays.
    let live = delete(vec![connection.id]).await;
    assert_eq!(
        flashed_text(&live, "error").as_deref(),
        Some("Active tokens must be revoked before they can be deleted")
    );

    // Once its refresh token has expired it can go, and an id sent twice counts once.
    sqlx::query("update `access_tokens` set `oauth_refresh_expires_at` = ?, `expires_at` = ? where `id` = ?")
        .bind(Timestamp::now() - Duration::days(1))
        .bind(Timestamp::now() - Duration::days(30))
        .bind(connection.id)
        .execute(&*app.core.db)
        .await
        .unwrap();
    let both = delete(vec![connection.id, tokens.revoked.id, connection.id]).await;
    assert_eq!(
        flashed_text(&both, "success").as_deref(),
        Some("2 tokens deleted")
    );
    assert!(find(&app, connection.id).await.is_none());
    assert!(find(&app, tokens.revoked.id).await.is_none());
    assert!(find(&app, tokens.active.id).await.is_some());

    // Nothing selected is a refused form.
    let nothing = delete(vec![]).await;
    assert_eq!(nothing.status, StatusCode::FOUND);
    assert_eq!(
        flashed_text(&nothing, "error").as_deref(),
        Some("The ids field must be defined")
    );
}

// ------------------------------------------------- the page and its dialogs

#[tokio::test]
async fn hides_inactive_bulk_selection_while_every_token_is_active() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    create_token(&app, &admin, "Active token", &[], None).await;

    let page = app.get("/tokens").login_as(&admin).send().await.text();

    assert!(page.contains("Active token"));
    assert!(!page.contains("data-checkbox"));
    assert!(!page.contains("data-deletable"));
    assert!(locate(&page, "data-action", "delete-all").is_none());
    assert!(!page.contains("Delete all"));
    assert_eq!(
        segments(&page, "status"),
        (
            vec![
                "All 1".to_string(),
                "Active 1".to_string(),
                "Expired & revoked 0".to_string()
            ],
            "all".to_string()
        )
    );

    // The view of what can be deleted is empty, and says so.
    let inactive = app
        .get("/tokens?status=inactive")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert!(inactive.contains("No expired or revoked tokens"));
    assert!(inactive.contains("Show all tokens"));
    assert!(locate(&inactive, "data-table", "tokens").is_none());
    assert_eq!(segments(&inactive, "status").1, "inactive");
}

#[tokio::test]
async fn offers_selection_and_confirmation_where_tokens_can_be_deleted() {
    let app = TestApp::new().await;
    let tokens = create_cleanup_tokens(&app).await;

    let all = app
        .get("/tokens")
        .login_as(&tokens.admin)
        .send()
        .await
        .text();
    // Rows are selected in the view of what can be deleted, not in the others.
    assert!(!all.contains("data-checkbox"));
    // Row actions are in the row menu, each behind the prompt it asks.
    assert_eq!(
        actions(table_row(&all, "Expired token")),
        ["edit", "delete"]
    );
    assert_eq!(actions(table_row(&all, "Revoked token")), ["delete"]);
    assert_eq!(actions(table_row(&all, "Active token")), ["edit", "revoke"]);

    let inactive = app
        .get("/tokens?status=inactive")
        .login_as(&tokens.admin)
        .send()
        .await
        .text();
    let table = element(&inactive, "data-table", "tokens");
    let select_all = element(table, "aria-label", "Select all");
    assert_eq!(attribute(select_all, "role"), Some("checkbox"));
    assert_eq!(attribute(select_all, "data-checkbox"), Some("off"));
    for token in [&tokens.expired, &tokens.revoked] {
        let row = table_row(&inactive, &token.name);
        let check = element(
            row,
            "aria-label",
            &format!("Select {} for deletion", token.name),
        );
        assert_eq!(attribute(check, "role"), Some("checkbox"));
        assert_eq!(attribute(check, "aria-checked"), Some("false"));
    }
    assert!(!inactive.contains("Active token"));
    assert_eq!(
        text(element(&inactive, "data-deletable", "2")),
        "2 expired or revoked"
    );
    // Nothing is selected yet: no bar for the selection.
    assert!(!inactive.contains("data-selected-count"));
    assert!(!inactive.contains("Delete selected"));
    assert!(locate(&inactive, "data-action", "delete-all").is_some());
    assert_eq!(
        segments(&inactive, "status"),
        (
            vec![
                "All 3".to_string(),
                "Active 1".to_string(),
                "Expired & revoked 2".to_string()
            ],
            "inactive".to_string()
        )
    );

    let active = app
        .get("/tokens?status=active")
        .login_as(&tokens.admin)
        .send()
        .await
        .text();
    assert_eq!(
        actions(table_row(&active, "Active token")),
        ["edit", "revoke"]
    );
    assert_eq!(row_names(&active), ["Active token"]);
    assert!(!active.contains("data-checkbox"));
}

#[tokio::test]
async fn keeps_every_column_and_row_action_in_a_table_that_scrolls_sideways() {
    let app = TestApp::new().await;
    let tokens = create_cleanup_tokens(&app).await;

    let page = app
        .get("/tokens")
        .login_as(&tokens.admin)
        .send()
        .await
        .text();

    // One table for every width: on a narrow screen it scrolls sideways
    // instead of dropping columns or actions.
    let scroller = page
        .split("class=\"prism-scroll prism-scroll-x\"")
        .nth(1)
        .expect("a sideways scroll");
    assert!(
        scroller
            .trim_start_matches('>')
            .contains("data-table=\"tokens\"")
    );
    let table = element(&page, "data-table", "tokens");
    let headers: Vec<String> = table
        .split("<th ")
        .skip(1)
        .map(|header| text(&format!("<th {}", header.split("</th>").next().unwrap())))
        .collect();
    assert_eq!(
        headers,
        [
            "Name",
            "Type",
            "Identifier",
            "Scope",
            "Expires",
            "Last used",
            "Status",
            "Actions"
        ]
    );

    for (name, menu) in [
        ("Expired token", vec!["edit", "delete"]),
        ("Revoked token", vec!["delete"]),
        ("Active token", vec!["edit", "revoke"]),
    ] {
        let row = table_row(&page, name);
        assert_eq!(actions(row), menu, "{name}");
        assert_eq!(
            attribute(element(row, "data-action", "more"), "aria-label"),
            Some(format!("Actions for {name}").as_str())
        );
    }
    let active = cells(table_row(&page, "Active token"));
    assert_eq!(active[1], "Manual");
    assert_eq!(active[2], format!("{}…", tokens.active.token_prefix));
    assert_eq!(active[3], "All MCPs");
    assert_eq!(active[4], "No expiry");
    assert_eq!(active[5], "Never");
}

#[tokio::test]
async fn edits_active_and_expired_tokens_while_keeping_revoked_tokens_immutable() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| mcp.name = "Search MCP".into()).await;
    let disabled = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Paused MCP".into();
        mcp.enabled = false;
    })
    .await;
    let expires_at = (Utc::now() + Duration::days(1)).trunc_subsecs(0);
    let editable = create_token(&app, &admin, "Editable token", &[mcp.id], Some(expires_at)).await;
    let expired = create_token(
        &app,
        &admin,
        "Expired token",
        &[],
        Some(Utc::now() - Duration::days(1)),
    )
    .await;
    create_revoked_token(&app, &admin, "Revoked token").await;

    let page = app.get("/tokens").login_as(&admin).send().await.text();
    assert_eq!(
        actions(table_row(&page, "Editable token")),
        ["edit", "revoke"]
    );
    assert_eq!(
        actions(table_row(&page, "Expired token")),
        ["edit", "delete"]
    );
    assert!(!actions(table_row(&page, "Revoked token")).contains(&"edit"));
    // No form until "Edit" opens one.
    assert!(locate(&page, "data-section", "token-form").is_none());

    // The address of "Edit": the list with the form of this token above it.
    let opened = app
        .get(&format!("/tokens/{}/edit", editable.id))
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(opened.status, StatusCode::OK);
    let opened = opened.text();
    assert!(is_live(&opened));
    assert_eq!(heading(&opened, 1), "Access tokens");
    let form = element(&opened, "data-section", "token-form");
    assert_eq!(
        attribute(form, "data-editing"),
        Some(editable.id.to_string().as_str())
    );
    assert_eq!(heading(form, 2), "Edit Editable token");
    assert!(text(form).contains(&format!("{}…", editable.token_prefix)));
    assert_eq!(
        attribute(input(form, "token-name"), "value"),
        Some("Editable token")
    );
    assert_eq!(
        attribute(element(form, "data-option", "selected"), "data-chosen"),
        Some("true")
    );
    assert_eq!(
        attribute(element(form, "data-option", "all"), "data-chosen"),
        Some("false")
    );
    // Its MCPs, the chosen one checked, a disabled one said so.
    let choice = element(form, "data-choice", &mcp.id.to_string());
    assert!(text(choice).contains("Search MCP"));
    assert_eq!(attribute(choice, "data-checkbox"), Some("on"));
    let paused = element(form, "data-choice", &disabled.id.to_string());
    assert_eq!(attribute(paused, "data-checkbox"), Some("off"));
    assert!(text(paused).contains(&format!("{} Disabled", disabled.slug)));
    // Its expiry, to the second.
    let expires = element(form, "data-field", "expiresAt");
    assert!(expires.contains("type=\"datetime-local\""));
    assert!(expires.contains(&format!("=\"{}\"", expires_at.timestamp())));
    // Nothing of a secret: the token is never shown again.
    assert_eq!(text(element(form, "data-action", "save")), "Save changes");

    // Saving, as the screen sends it.
    let saved = app
        .post(&format!("/tokens/{}?_method=PUT", editable.id))
        .login_as(&admin)
        .csrf()
        .header("x-requested-with", "fetch")
        .form(&[
            ("name", "Browser edited token"),
            ("scopeMode", "selected"),
            ("mcpIds[]", &mcp.id.to_string()),
            (
                "expiresAt",
                &expires_at.format("%Y-%m-%dT%H:%M:%S.000Z").to_string(),
            ),
        ])
        .send()
        .await;
    assert_eq!(saved.status, StatusCode::NO_CONTENT);
    assert_eq!(saved.header("x-location"), Some("/tokens"));
    assert_eq!(
        flashed_text(&saved, "success").as_deref(),
        Some("Token updated")
    );
    let after = follow(&app, &saved).await.text();
    assert_eq!(cells(table_row(&after, "Browser edited token"))[3], "1 MCP");

    // A refused change says what is wrong, field by field, and changes nothing.
    let refused = app
        .post(&format!(
            "/tokens/{}?_method=PUT&status=inactive",
            expired.id
        ))
        .login_as(&admin)
        .csrf()
        .header("x-requested-with", "fetch")
        .form(&[("name", ""), ("scopeMode", "all")])
        .send()
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused.json()["errors"],
        json!({ "name": "The name field must be defined" })
    );
    assert_eq!(find(&app, expired.id).await.unwrap().name, "Expired token");
}

#[tokio::test]
async fn opens_the_panel_its_address_names() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let get = |path: &'static str| {
        let request = app.get(path).login_as(&admin);
        async move { request.send().await.text() }
    };

    let list = get("/tokens").await;
    assert!(locate(&list, "data-section", "token-form").is_none());
    assert!(locate(&list, "data-section", "install").is_none());
    assert_eq!(
        attribute(element(&list, "data-action", "create-token"), "href"),
        Some("/tokens/new")
    );
    assert_eq!(
        attribute(element(&list, "data-action", "install"), "href"),
        Some("/tokens/install")
    );

    let create = get("/tokens/new").await;
    let form = element(&create, "data-section", "token-form");
    assert_eq!(attribute(form, "data-editing"), Some("new"));
    assert_eq!(heading(form, 2), "Create token");
    assert_eq!(
        attribute(element(form, "data-option", "all"), "data-chosen"),
        Some("true")
    );
    assert_eq!(text(element(form, "data-action", "save")), "Create token");
    assert!(locate(&create, "data-section", "install").is_none());
    // The MCPs to check are there once "Selected MCPs" is chosen.
    assert!(locate(form, "data-mcp-choices", "").is_none());

    let install = get("/tokens/install?status=active").await;
    assert!(locate(&install, "data-section", "install").is_some());
    assert!(locate(&install, "data-section", "token-form").is_none());
    // Its button is the panel itself.
    assert!(locate(&install, "data-action", "install").is_none());

    // Without a token yet, the list is an invitation.
    assert!(list.contains("No tokens yet"));
    assert!(list.contains("Create a token so agents can call the gateway."));
    assert!(locate(&list, "data-toolbar", "").is_none());
    assert!(locate(&list, "data-table", "tokens").is_none());
}

/// The twelve snippets of the install panel: each one's choices, the
/// address that opens the panel on it, and the name the panel gives it.
fn snippets() -> Vec<(McpClient, McpInstallAuthMode, bool, String, String)> {
    let mut all = Vec::new();
    for client in McpClient::ALL {
        for auth in [McpInstallAuthMode::Oauth, McpInstallAuthMode::Token] {
            for lazy in [false, true] {
                let path = format!(
                    "/tokens/install?client={}&auth={}{}",
                    client.key(),
                    auth.key(),
                    if lazy { "&lazy=on" } else { "" }
                );
                let id = format!(
                    "{}-{}{}",
                    client.key(),
                    auth.key(),
                    if lazy { "-lazy" } else { "" }
                );
                all.push((client, auth, lazy, path, id));
            }
        }
    }
    all
}

#[tokio::test]
async fn builds_copyable_configurations_for_codex_claude_and_cursor() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    // Every snippet is what the Node app wrote for the same choices.
    for (client, auth, lazy, path, id) in snippets() {
        let page = app.get(&path).login_as(&admin).send().await.text();
        let expected = create_mcp_install_config(
            client,
            "http://localhost:3333/mcp",
            "<YOUR_ACCESS_TOKEN>",
            lazy,
            auth,
        );
        assert_eq!(snippet(&page), (id.clone(), expected.code), "{id}");
        let block = element(&page, "data-snippet", &id);
        assert!(text(block).starts_with(expected.title), "{id}");
        assert_eq!(segments(&page, "client").1, client.key(), "{id}");
        assert_eq!(segments(&page, "auth").1, auth.key(), "{id}");
        // A label-free switch: its name is for assistive technology only.
        let setting = element(&page, "data-setting", "lazy");
        let switch = element(setting, "role", "switch");
        assert_eq!(text(switch), "", "{id}");
        assert_eq!(
            attribute(switch, "aria-checked"),
            Some(if lazy { "true" } else { "false" }),
            "{id}"
        );
        // An OAuth snippet can be copied at once; a token one once a token is there.
        assert_eq!(copyable(&page), auth == McpInstallAuthMode::Oauth, "{id}");
        assert_eq!(
            page.contains("Paste an access token to enable copying."),
            auth == McpInstallAuthMode::Token,
            "{id}"
        );
    }

    let claude = app
        .get("/tokens/install?client=claude")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(
        snippet(&claude).1,
        "claude mcp add --transport http --scope user mymcps 'http://localhost:3333/mcp'\nclaude mcp get mymcps"
    );
    let codex = app
        .get("/tokens/install?client=codex&auth=token&lazy=on")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert!(snippet(&codex).1.contains(
        "http_headers = { Authorization = \"Bearer <YOUR_ACCESS_TOKEN>\", \"X-MyMCPs-Tool-Mode\" = \"lazy\" }"
    ));
    // The token field: hidden while typed, filled by nothing but the person.
    let token = input(&codex, "install-token");
    assert!(token.contains("type=\"password\""));
    assert_eq!(
        attribute(token, "placeholder"),
        Some("Paste your MyMCPs access token")
    );
    assert_eq!(attribute(token, "value").unwrap_or_default(), "");
    assert!(locate(&codex, "aria-label", "Show access token").is_some());
    let cursor = app
        .get("/tokens/install?client=cursor&auth=token&lazy=on")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert!(
        snippet(&cursor)
            .1
            .contains("\"X-MyMCPs-Tool-Mode\": \"lazy\"")
    );

    // Each client has its file name and its two steps.
    for (client, title, restart, verify) in [
        (
            "codex",
            "~/.codex/config.toml",
            "Save the file, then restart Codex or restart the IDE extension.",
            "Open /mcp in Codex and confirm that mymcps is connected.",
        ),
        (
            "claude",
            "Terminal",
            "Restart Claude Code after the command completes.",
            "Run /mcp in Claude Code and confirm that mymcps is connected.",
        ),
        (
            "cursor",
            "~/.cursor/mcp.json",
            "Save the file, then restart Cursor.",
            "Open Cursor MCP settings and confirm that mymcps is enabled.",
        ),
    ] {
        let page = app
            .get(&format!("/tokens/install?client={client}"))
            .login_as(&admin)
            .send()
            .await
            .text();
        let block = element(&page, "data-snippet", &format!("{client}-oauth"));
        assert!(text(block).starts_with(title), "{client}");
        assert_eq!(
            text(element(&page, "data-steps", "")),
            format!("1 {restart} 2 {verify}"),
            "{client}"
        );
    }
}

#[tokio::test]
async fn opens_in_oauth_mode_without_requiring_a_token() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let page = app
        .get("/tokens/install")
        .login_as(&admin)
        .send()
        .await
        .text();

    assert_eq!(
        segments(&page, "auth"),
        (
            vec![
                "OAuth (recommended)".to_string(),
                "Access token".to_string()
            ],
            "oauth".to_string()
        )
    );
    assert!(page.contains("No token to copy"));
    assert!(!page.contains("data-testid=\"install-token\""));
    // What is shown asks for no token and sends no header.
    let (id, code) = snippet(&page);
    assert_eq!(id, "claude-oauth");
    assert!(!code.contains("Authorization"));
    assert!(!code.contains("<YOUR_ACCESS_TOKEN>"));
    assert!(!code.contains("--header"));
    assert!(!code.contains("\"headers\""));
    // An OAuth snippet can be copied at once.
    assert!(copyable(&page));
    assert!(!page.contains("Paste an access token to enable copying."));

    // Claude is the client the panel opens on.
    assert_eq!(
        segments(&page, "client"),
        (
            vec![
                "Codex".to_string(),
                "Claude".to_string(),
                "Cursor".to_string()
            ],
            "claude".to_string()
        )
    );

    // A token snippet waits for a token before it can be copied.
    let token = app
        .get("/tokens/install?auth=token")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(snippet(&token).0, "claude-token");
    assert!(!copyable(&token));
    assert!(token.contains("Paste an access token to enable copying."));
    assert!(token.contains("Your token will be stored in plaintext"));
}

#[tokio::test]
async fn opens_with_the_newly_created_access_token_pre_filled_and_visible() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let created = app
        .post("/tokens")
        .login_as(&admin)
        .csrf()
        .header("x-requested-with", "fetch")
        .form(&[("name", "Fresh install token"), ("scopeMode", "all")])
        .send()
        .await;
    let plaintext = flashed_text(&created, "createdPlaintext").unwrap();
    let page = follow(&app, &created).await.text();

    assert!(locate(&page, "data-section", "install").is_some());
    assert_eq!(segments(&page, "auth").1, "token");
    let token = input(&page, "install-token");
    assert!(token.contains("type=\"text\""));
    assert_eq!(attribute(token, "value"), Some(plaintext.as_str()));
    assert!(locate(&page, "aria-label", "Hide access token").is_some());

    // The token is in the snippet, and it can be copied.
    let expected = create_mcp_install_config(
        McpClient::Claude,
        "http://localhost:3333/mcp",
        &plaintext,
        false,
        McpInstallAuthMode::Token,
    );
    assert_eq!(snippet(&page), ("claude-token".to_string(), expected.code));
    assert!(copyable(&page));
    assert!(!page.contains("Paste an access token to enable copying."));
    // The new token is the first row of the list.
    assert_eq!(row_names(&page)[0], "Fresh install token");
    // Never in an address: what the panel's choices write in the URL.
    assert!(!page.contains(&format!("={plaintext}")));
}

#[tokio::test]
async fn shows_no_gateway_url_and_no_oauth_while_app_url_is_not_set() {
    for app_url in [None, Some("http://mcp.example.com")] {
        let app = TestApp::with_config(|config| config.app_url = app_url.map(str::to_string)).await;
        let admin = create_admin(&app).await;

        let page = app
            .get("/tokens/install")
            .login_as(&admin)
            .send()
            .await
            .text();

        let field = element(&page, "data-copy-field", "gateway-url");
        assert_eq!(text(field), "Configure APP_URL to reveal the gateway URL.");
        let copy = element(field, "aria-label", "Copy gateway URL");
        assert_eq!(attribute(copy, "aria-disabled"), Some("true"));
        assert_eq!(
            attribute(copy, "title"),
            Some("Set APP_URL to enable public links")
        );
        assert!(locate(&page, "data-copy-value", "gateway-url").is_none());

        // The install panel is left with tokens, and nothing in it can be copied.
        assert!(locate(&page, "data-segmented", "auth").is_none());
        assert!(!page.contains("OAuth (recommended)"));
        assert!(page.contains("OAuth is unavailable"));
        assert!(page.contains(
            "Set APP_URL to this instance&#39;s public HTTPS origin to enable OAuth installation."
        ));
        assert!(!copyable(&page));
        assert_eq!(
            page.matches("Configure APP_URL before copying this configuration.")
                .count(),
            1
        );
        assert!(!page.contains("Paste an access token to enable copying."));
        for (client, _, lazy, path, _) in snippets() {
            let page = app.get(&path).login_as(&admin).send().await.text();
            let expected = create_mcp_install_config(
                client,
                "<YOUR_GATEWAY_URL>",
                "<YOUR_ACCESS_TOKEN>",
                lazy,
                McpInstallAuthMode::Token,
            );
            let id = format!("{}-token{}", client.key(), if lazy { "-lazy" } else { "" });
            assert_eq!(snippet(&page), (id.clone(), expected.code), "{path}");
            assert!(!copyable(&page), "{path}");
        }
    }
}

#[tokio::test]
async fn renders_dates_day_first_to_the_minute() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let displayed_at = DateTime::parse_from_rfc3339("2035-09-06T11:13:52Z")
        .unwrap()
        .with_timezone(&Utc);
    let mut token = create_token(&app, &admin, "Day-first token", &[], Some(displayed_at)).await;
    token.last_used_at = Some(Timestamp::from(displayed_at));
    token.save(&*app.core.db).await.unwrap();
    let connection = create_oauth_connection(&app, &admin, "Day-first connection").await;

    let page = app.get("/tokens").login_as(&admin).send().await.text();

    // To the minute, day first, in the zone of the instance (UTC here).
    let row = cells(table_row(&page, "Day-first token"));
    assert_eq!(row[4], "06/09/2035, 11:13");
    assert_eq!(row[5], "06/09/2035, 11:13");

    // A connection shows when its refresh token expires, not its access token.
    let refresh_expires_at = find(&app, connection.id)
        .await
        .unwrap()
        .oauth_refresh_expires_at
        .unwrap();
    let connection_row = table_row(&page, "Day-first connection");
    let row = cells(connection_row);
    assert_eq!(
        row[4],
        refresh_expires_at
            .as_datetime()
            .format("%d/%m/%Y, %H:%M")
            .to_string()
    );
    assert_eq!(row[1], "OAuth");
    assert_eq!(row[5], "Never");
    // A connection is revoked, never edited.
    assert_eq!(actions(connection_row), ["revoke"]);
    let manual = cells(table_row(&page, "Day-first token"));
    assert_eq!(manual[1], "Manual");
    assert_eq!(manual[2], format!("{}…", token.token_prefix));
}

#[tokio::test]
async fn pages_through_the_tokens_of_a_view() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    for index in 0..27 {
        create_token(&app, &admin, &format!("Agent {index:02}"), &[], None).await;
    }
    for index in 0..3 {
        create_revoked_token(&app, &admin, &format!("Retired {index}")).await;
    }
    let get = |path: &'static str| {
        let request = app.get(path).login_as(&admin);
        async move { request.send().await.text() }
    };
    let range = |page: &str| text(element(page, "data-range", ""));
    let page_button = |page: &str, label: &str| {
        attribute(element(page, "aria-label", label), "aria-disabled") != Some("true")
    };

    let first = get("/tokens").await;
    assert_eq!(
        segments(&first, "status").0,
        ["All 30", "Active 27", "Expired & revoked 3"]
    );
    assert_eq!(row_names(&first).len(), 25);
    assert!(text(element(&first, "data-pagination", "")).starts_with("25 per page"));
    assert_eq!(range(&first), "1–25 of 30");
    assert!(!page_button(&first, "Previous page"));
    assert!(page_button(&first, "Next page"));
    // The newest are first.
    assert!(first.contains("Retired 2"));
    assert!(!first.contains("Agent 00"));

    let second = get("/tokens?page=2").await;
    assert_eq!(range(&second), "26–30 of 30");
    assert!(page_button(&second, "Previous page"));
    assert!(!page_button(&second, "Next page"));
    assert!(second.contains("Agent 00"));

    let active = get("/tokens?status=active&page=2").await;
    assert_eq!(range(&active), "26–27 of 27");
    assert_eq!(segments(&active, "status").1, "active");

    // A page past the end is the last one, and a view that is not one is the whole list.
    let beyond = get("/tokens?status=inactive&page=9").await;
    assert_eq!(range(&beyond), "1–3 of 3");
    let unknown = get("/tokens?status=everything&page=first").await;
    assert_eq!(range(&unknown), "1–25 of 30");
    assert_eq!(segments(&unknown, "status").1, "all");
}

// ------------------------------------------------- hardening: browser history

#[tokio::test]
async fn asks_the_browser_to_keep_no_copy_of_the_tokens_page() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_token(&app, &admin, "Listed token", &[], None).await;

    // With or without a token to show: a copy kept for the back button or on
    // disk would outlive the one time the token is shown, and the session.
    for path in [
        "/tokens".to_string(),
        "/tokens/new".to_string(),
        "/tokens/install".to_string(),
        format!("/tokens/{}/edit", token.id),
    ] {
        let response = app.get(&path).login_as(&admin).send().await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        assert_eq!(response.header("cache-control"), Some("no-store"), "{path}");
    }
}

#[tokio::test]
async fn shows_nothing_of_the_tokens_page_once_signed_out() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    create_token(&app, &admin, "Listed token", &[], None).await;
    let before = app.get("/tokens").login_as(&admin).send().await;
    assert!(before.text().contains("Listed token"));

    let logout = app
        .post("/logout")
        .session(before.session())
        .csrf()
        .send()
        .await;
    assert_eq!(logout.status, StatusCode::FOUND);
    assert_eq!(logout.redirect_path().as_deref(), Some("/login"));

    // The browser kept no copy, so going back asks the server again: with
    // the session as it was left, and with the one it had before.
    for session in [logout.session(), before.session()] {
        let response = app.get("/tokens").session(session).send().await;
        assert_eq!(response.status, StatusCode::FOUND);
        assert_eq!(response.location(), Some("/login"));
        assert!(!response.text().contains("Listed token"));
    }
}
