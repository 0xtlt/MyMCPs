//! The live screens: `/`, `/login`, `/mcps`, `/credentials`, `/approvals`,
//! `/logs` and `/analytics`, which PrismSDK draws on the server and then
//! keeps current over a WebSocket. What every one of them
//! answers, around the content the tests of each page look at.

use base64::Engine;
use http::StatusCode;
mod support;

use mymcps_core::models::{ProviderCredential, Team, User};
use mymcps_web::auth::CurrentUser;
use mymcps_web::input::Input;
use mymcps_web::session::{SESSION_COOKIE, Session};
use mymcps_web::testing::factories::{create_admin, create_mcp, create_member};
use mymcps_web::testing::screens::{attribute, element, is_live, text};
use mymcps_web::testing::{TestApp, session_for};
use mymcps_web::views::shell::PageContext;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use support::{create_mcp_call_log, create_stored_access_token};

/// The nonce of the page's scripts and styles, as its policy gives it.
fn style_nonce(policy: &str) -> &str {
    policy
        .split(';')
        .map(str::trim)
        .find_map(|directive| directive.strip_prefix("style-src 'self' 'nonce-"))
        .and_then(|rest| rest.strip_suffix('\''))
        .unwrap_or_else(|| panic!("no style nonce in {policy}"))
}

#[tokio::test]
async fn draws_each_screen_on_the_server_with_its_client() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    create_mcp(&app, admin.id, |mcp| mcp.name = "Docs".into()).await;

    for (path, signed_in, screen) in [
        ("/login", false, "login"),
        ("/", true, "home"),
        ("/mcps", true, "mcps"),
        ("/credentials", true, "credentials"),
        ("/credentials/new", true, "credentials"),
        ("/approvals", true, "approvals"),
        ("/logs", true, "logs"),
        ("/analytics", true, "analytics"),
    ] {
        let request = app.get(path);
        let request = if signed_in {
            request.login_as(&admin)
        } else {
            request
        };
        let response = request.send().await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        let page = response.text();
        assert!(is_live(&page), "{path}");
        element(&page, "data-screen", screen);

        // The page is for this browser only, never framed, and runs only
        // the scripts and styles the server wrote: those carry the nonce
        // of its policy.
        assert_eq!(response.header("cache-control"), Some("no-store"), "{path}");
        assert_eq!(response.header("x-frame-options"), Some("DENY"), "{path}");
        let policy = response.header("content-security-policy").unwrap();
        assert!(policy.contains("frame-ancestors 'none'"), "{policy}");
        assert!(policy.contains("script-src 'self' 'nonce-"), "{policy}");
        let nonce = style_nonce(policy);
        let client = element(&page, "id", "prism-root");
        assert!(!client.is_empty());
        let script = &page[page.find("src=\"/_prism/client.").unwrap()..];
        assert_eq!(attribute(script, "nonce"), Some(nonce), "{path}");
        assert!(policy.contains(&format!("script-src 'self' 'nonce-{nonce}'")));
        // No stylesheet of the instance's own: Prism styles the screens.
        assert!(!page.contains("/assets/app."), "{path}");
        assert!(page.contains(
            "<meta name=\"robots\" content=\"noindex, nofollow, noarchive, nosnippet\">"
        ));
    }
}

#[tokio::test]
async fn serves_the_client_of_the_screens() {
    let app = TestApp::new().await;
    create_admin(&app).await;
    let page = app.get("/login").send().await.text();
    let script = page
        .split("src=\"")
        .find(|rest| rest.starts_with("/_prism/client."))
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_else(|| panic!("no client in {page}"));
    let client = app.get(script).send().await;
    assert_eq!(client.status, StatusCode::OK);
    assert!(
        client
            .header("content-type")
            .is_some_and(|kind| kind.contains("javascript"))
    );

    // The socket is only for the pages of the instance: a page elsewhere
    // cannot open it in the name of the people signed in here.
    // The sample nonce of RFC 6455, encoded as a handshake sends it.
    let key = base64::engine::general_purpose::STANDARD.encode(b"the sample nonce");
    let foreign = app
        .get("/ws")
        .header("origin", "https://evil.example")
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", &key)
        .send()
        .await;
    assert_ne!(foreign.status, StatusCode::SWITCHING_PROTOCOLS);
    assert_ne!(foreign.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn keeps_the_guards_of_the_pages_it_replaced() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    // A visitor signs in first, and comes back where they were going.
    for path in [
        "/",
        "/mcps",
        "/credentials",
        "/credentials/new",
        "/approvals",
        "/logs",
        "/analytics",
    ] {
        let response = app.get(path).send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
        assert!(response.location().unwrap().starts_with("/login"), "{path}");
    }
    // The OAuth clients and what the calls did are for administrators;
    // the approvals, for every member, of their own calls.
    let member = create_member(&app).await;
    for path in ["/credentials", "/credentials/new", "/logs", "/analytics"] {
        let response = app.get(path).login_as(&member).send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
        assert_eq!(response.location(), Some("/"), "{path}");
        assert_eq!(
            response.flashed("error"),
            Some(serde_json::json!("Admin access required")),
            "{path}"
        );
    }
    let approvals = app.get("/approvals").login_as(&member).send().await;
    assert_eq!(approvals.status, StatusCode::OK);
    assert!(is_live(&approvals.text()));
    // Someone signed in has no business on the login page.
    let response = app.get("/login").login_as(&admin).send().await;
    assert_eq!(response.status, StatusCode::FOUND);
    assert_eq!(response.location(), Some("/"));
}

/// The style rule Prism wrote for the element whose opening tag holds byte
/// `at`: the declarations of its generated class (the one that is not
/// Prism's own `prism-*`; the first paint may put it in `data-ps`).
fn rule_of(page: &str, at: usize) -> String {
    let tag = &page[page[..at].rfind('<').unwrap()..];
    let tag = &tag[..tag.find('>').unwrap()];
    let class = attribute(tag, "data-ps")
        .into_iter()
        .chain(
            attribute(tag, "class")
                .into_iter()
                .flat_map(|c| c.split(' ')),
        )
        .find(|class| !class.is_empty() && !class.starts_with("prism-"))
        .unwrap_or_else(|| panic!("no generated class in {tag}"));
    let start = page
        .find(&format!("[data-ps=\"{class}\"]{{"))
        .or_else(|| page.find(&format!(".{class}{{")))
        .unwrap_or_else(|| panic!("no rule for {class}"));
    let body = &page[start..];
    body[..body.find('}').unwrap()].replace(' ', "")
}

#[tokio::test]
async fn keeps_the_navigation_of_the_sidebar_in_view() {
    // PR #204 drew the entries in a scroll area that kept no height of its
    // own: the sidebar showed the logo and the footer, and nothing between.
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    for path in ["/", "/mcps"] {
        let page = app.get(path).login_as(&admin).send().await.text();
        let sidebar = element(&page, "data-sidebar", "");
        let nav = element(sidebar, "data-nav-list", "");
        for entry in ["/", "/mcps", "/tokens", "/settings"] {
            assert!(
                nav.contains(&format!("href=\"{entry}\"")),
                "{path}: {entry}"
            );
        }
        assert!(nav.contains("aria-label=\"Main navigation\""));
        let current = element(nav, "aria-current", "page");
        assert!(current.contains(&format!("href=\"{path}\"")), "{path}");

        // The entries take the height the column leaves them, and scroll in it.
        let list = page.find(" data-nav-list=\"\"").unwrap();
        let scroll = page[..list].rfind("data-kind=\"scroll\"").unwrap();
        let rule = rule_of(&page, scroll);
        assert!(rule.contains("min-height:0"), "{path}: {rule}");
        assert!(rule.contains("flex:110"), "{path}: {rule}");
        // As wide as the sidebar of the other pages.
        let rule = rule_of(&page, page.find(" data-sidebar=\"\"").unwrap());
        assert!(rule.contains("width:248px"), "{path}: {rule}");
    }
}

#[tokio::test]
async fn lays_the_registry_out_in_fixed_columns_with_its_actions() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "A rather long name for an MCP".into();
        mcp.slug = "long".into();
    })
    .await;
    let page = app.get("/mcps").login_as(&admin).send().await.text();

    // The table keeps the widths of its columns whatever their content.
    let table = element(&page, "data-table", "mcps");
    assert!(table.contains("class=\"prism-table"));
    assert!(page.contains("[data-table] .prism-table{table-layout:fixed;"));

    let row = &table[table.find(" data-mcp=\"long\"").unwrap()..];
    let row = &row[..row.find("</tr>").unwrap()];
    // The switch shows no text: its name is for assistive technology.
    let switch = element(row, "role", "switch");
    assert!(switch.contains("aria-label=\"A rather long name for an MCP enabled\""));
    assert_eq!(mymcps_web::testing::screens::text(switch), "");
    assert!(!mymcps_web::testing::screens::text(row).contains(" enabled"));
    // Edit, then the icon button of the menu of other actions.
    assert!(row.contains(&format!("href=\"/mcps/{}/edit\"", mcp.id)));
    let more = element(row, "data-action", "more");
    assert!(more.contains("aria-label=\"More actions for A rather long name for an MCP\""));
    assert!(more.contains("<svg"));
}

/// Whether the table `data-table="name"` scrolls sideways in its own view
/// (`scroll_x`) instead of squeezing its columns.
fn scrolls_sideways(page: &str, name: &str) -> bool {
    let table = page
        .find(&format!(" data-table=\"{name}\""))
        .unwrap_or_else(|| panic!("no table {name}"));
    let scroll = page[..table].rfind("data-kind=\"scroll\"").unwrap();
    // The scroll view wraps the table directly.
    page[scroll..table].matches('<').count() == 1
        && rule_of(page, scroll).contains("overflow-x:auto")
}

#[tokio::test]
async fn lays_out_the_gateway_and_observability_screens() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let page = |path: &'static str| {
        let (app, admin) = (&app, &admin);
        async move { app.get(path).login_as(admin).send().await.text() }
    };

    // Each screen is the current entry of the sidebar, under its title.
    for (path, title) in [
        ("/credentials", "Credentials"),
        ("/approvals", "Approvals"),
        ("/logs", "Logs"),
        ("/analytics", "Analytics"),
    ] {
        let html = page(path).await;
        let nav = element(&html, "data-nav-list", "");
        let current = element(nav, "aria-current", "page");
        assert!(current.contains(&format!("href=\"{path}\"")), "{path}");
        assert_eq!(mymcps_web::testing::screens::heading(&html, 1), title);
    }

    // Empty, each says so rather than drawing an empty table.
    let credentials = page("/credentials").await;
    assert!(text(&credentials).contains("No OAuth clients yet"));
    assert!(!credentials.contains("<table"));
    let approvals = page("/approvals").await;
    assert!(text(&approvals).contains("Nothing is waiting"));
    let logs = page("/logs").await;
    assert!(text(&logs).contains("No calls in this view"));
    let analytics = page("/analytics").await;
    assert!(text(&analytics).contains("No calls in this period"));

    // The live refresh of the logs and of the analytics is a switch that
    // shows no text: its name is for assistive technology.
    for html in [&logs, &analytics] {
        let switch = element(html, "role", "switch");
        assert!(switch.contains("aria-label=\"Refresh every 30 seconds\""));
        assert_eq!(text(switch), "");
        let live = element(html, "data-live", "on");
        assert_eq!(text(live), "Live · refreshes every 30 s");
    }

    // A new OAuth client is entered beside the list, its secret hidden.
    let new = page("/credentials/new").await;
    let form = element(&new, "data-section", "credential-form");
    assert_eq!(attribute(form, "data-editing"), Some("new"));
    for field in ["name", "clientId", "clientSecret"] {
        assert!(
            form.contains(&format!(" data-field=\"{field}\"")),
            "{field}"
        );
    }
    let secret = &form[form.find(" data-field=\"clientSecret\"").unwrap()..];
    let input = &secret[secret.find("<input").unwrap()..];
    assert_eq!(
        attribute(&input[..input.find('>').unwrap()], "type"),
        Some("password")
    );
    // One that does not exist sends back to the list.
    let missing = app
        .get("/credentials/987654/edit")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(missing.status, StatusCode::FOUND);
    assert_eq!(missing.location(), Some("/credentials"));
    assert_eq!(
        missing.flashed("error"),
        Some(serde_json::json!("OAuth client not found"))
    );
}

#[tokio::test]
async fn scrolls_the_wide_tables_sideways() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| mcp.name = "Docs".into()).await;
    let mut credential = mymcps_core::models::ProviderCredential {
        team_id: mcp.team_id,
        provider: "google".into(),
        name: "Agency".into(),
        client_id: "1234-agency.apps.googleusercontent.com".into(),
        client_secret: app.core.encrypt_secret(Some("secret")).unwrap_or_default(),
        created_by: admin.id,
        ..Default::default()
    };
    credential.insert(&*app.core.db).await.unwrap();
    let mut log = mymcps_core::models::McpCallLog {
        team_id: mcp.team_id,
        requested_tool_name: "docs__search".into(),
        tool_name: Some("search".into()),
        mcp_slug: Some(mcp.slug.clone()),
        mcp_name: Some(mcp.name.clone()),
        access_token_name: "Agent".into(),
        access_token_prefix: "mcp_agent".into(),
        duration_ms: 12,
        created_at: mymcps_core::Timestamp::now(),
        ..Default::default()
    };
    log.insert(&*app.core.db).await.unwrap();

    let credentials = app.get("/credentials").login_as(&admin).send().await.text();
    assert!(scrolls_sideways(&credentials, "credentials"));
    let logs = app.get("/logs").login_as(&admin).send().await.text();
    assert!(scrolls_sideways(&logs, "logs"));
    let analytics = app.get("/analytics").login_as(&admin).send().await.text();
    for ranking in ["top-mcps", "top-tools", "top-tokens"] {
        assert!(scrolls_sideways(&analytics, ranking), "{ranking}");
    }
}

/// What `/ws` sends a browser signed in as `user` that opens `path`, as
/// text: the instance served on a real port, a socket opened with the
/// session cookie (and no `Origin`, as a client outside a browser sends it),
/// every frame read until it goes quiet.
async fn socket_frames(app: &TestApp, user: &User, path: &str) -> String {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tower::ServiceExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = mymcps_web::app::service(app.state.clone()).map_request(
        move |mut request: axum::extract::Request| {
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(address));
            request
        },
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, tower::make::Shared::new(service))
            .await
            .unwrap();
    });

    let sealed = Session::seal_values(&app.core, session_for(user)).unwrap();
    let cookie = format!(
        "{SESSION_COOKIE}={}",
        utf8_percent_encode(&sealed, NON_ALPHANUMERIC)
    );
    let path = utf8_percent_encode(path, NON_ALPHANUMERIC);
    let mut request = format!("ws://{address}/ws?path={path}")
        .into_client_request()
        .unwrap();
    let headers = request.headers_mut();
    headers.insert("cookie", cookie.parse().unwrap());
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("the socket opens");

    let mut frames = String::new();
    while let Ok(Some(Ok(message))) =
        tokio::time::timeout(std::time::Duration::from_millis(1500), socket.next()).await
    {
        match message {
            Message::Text(text) => frames.push_str(text.as_str()),
            Message::Binary(bytes) => frames.push_str(&String::from_utf8_lossy(&bytes)),
            Message::Close(_) => break,
            _ => {}
        }
        frames.push('\n');
    }
    let _ = socket.close(None).await;
    server.abort();
    frames
}

const LEAKY_CLIENT: &str = "Leaky Agency Client";
const LEAKY_TOOL: &str = "leaky__private_tool";
const LEAKY_MCP: &str = "Leaky Search MCP";

/// An OAuth client and a logged call of the team, which only its
/// administrators may see.
async fn seed_admin_only_data(app: &TestApp, admin: &User) -> ProviderCredential {
    let saved = app
        .post("/credentials")
        .login_as(admin)
        .csrf()
        .form(&[
            ("provider", "google"),
            ("name", LEAKY_CLIENT),
            ("clientId", "1234567890-leaky.apps.googleusercontent.com"),
            ("clientSecret", "leaky-client-secret"),
        ])
        .send()
        .await;
    assert_eq!(saved.status, StatusCode::FOUND);
    let token = create_stored_access_token(app, admin.id, |_| {}).await;
    let mcp = create_mcp(app, admin.id, |mcp| {
        mcp.name = LEAKY_MCP.into();
        mcp.slug = "leaky".into();
    })
    .await;
    create_mcp_call_log(app, &token, Some(&mcp), |log| {
        log.requested_tool_name = LEAKY_TOOL.into();
        log.tool_name = Some(LEAKY_TOOL.into());
    })
    .await;
    credentials_of_team(app).await.pop().unwrap()
}

async fn credentials_of_team(app: &TestApp) -> Vec<ProviderCredential> {
    ProviderCredential::of_team(&*app.core.db, 1, None)
        .await
        .unwrap()
}

#[tokio::test]
async fn shows_the_admin_screens_over_the_socket_to_administrators_only() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    seed_admin_only_data(&app, &admin).await;

    // An administrator reads them over the socket: what the member must
    // not see is there to be seen.
    let credentials = socket_frames(&app, &admin, "/credentials").await;
    assert!(credentials.contains(LEAKY_CLIENT), "{credentials}");
    let logs = socket_frames(&app, &admin, "/logs?range=all").await;
    assert!(logs.contains(LEAKY_TOOL), "{logs}");
    let analytics = socket_frames(&app, &admin, "/analytics").await;
    assert!(analytics.contains(LEAKY_MCP), "{analytics}");

    // The socket is open to every member, and the screen comes from its
    // address: a member who opens it on these screens is refused there,
    // and loads nothing.
    for path in [
        "/credentials",
        "/credentials/new",
        "/credentials/1/edit",
        "/logs?range=all",
        "/analytics",
    ] {
        let frames = socket_frames(&app, &member, path).await;
        assert!(frames.contains("Admin access required"), "{path}: {frames}");
        for secret in [LEAKY_CLIENT, LEAKY_TOOL, LEAKY_MCP, "leaky-client-secret"] {
            assert!(!frames.contains(secret), "{path} shows {secret}");
        }
        // No form to add or change an OAuth client.
        assert!(!frames.contains("Client secret"), "{path}: {frames}");
    }
}

/// The page context of a request of `user`, in the first team they joined.
async fn context_of(app: &TestApp, user: &User) -> PageContext {
    let teams = Team::memberships(&*app.core.db, user.id).await.unwrap();
    PageContext {
        user: Some(user.clone()),
        team: teams.first().cloned(),
        teams,
        super_admin: false,
        registration_open: false,
        path: "/credentials".into(),
        csrf: String::new(),
        nonce: String::new(),
        flash_success: None,
        flash_error: None,
        pending_approvals: 0,
        app_url: None,
        app_url_configured: false,
        sidebar_collapsed: false,
        is_fetch: true,
    }
}

#[tokio::test]
async fn refuses_a_member_the_handlers_the_credentials_screen_calls() {
    use axum::extract::{Path, State};
    use axum::response::IntoResponse;
    use mymcps_web::routes::credentials::{destroy, store, update};

    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let credential = seed_admin_only_data(&app, &admin).await;
    let context = context_of(&app, &member).await;
    let mut headers = http::HeaderMap::new();
    headers.insert("x-requested-with", "fetch".parse().unwrap());
    let input = |name: &str| {
        let mut input = serde_json::Map::new();
        input.insert("provider".into(), "google".into());
        input.insert("name".into(), name.into());
        input.insert(
            "clientId".into(),
            "999-evil.apps.googleusercontent.com".into(),
        );
        input.insert("clientSecret".into(), "evil-secret".into());
        Input(input)
    };

    // The screen calls these handlers itself, past the layer of the admin
    // routes: they refuse a member on their own.
    let created = store(
        State(app.state.clone()),
        context.clone(),
        Session::default(),
        CurrentUser(member.clone()),
        headers.clone(),
        input("Evil"),
    )
    .await
    .into_response();
    assert_eq!(created.status(), StatusCode::FORBIDDEN);
    let updated = update(
        State(app.state.clone()),
        context.clone(),
        Session::default(),
        headers.clone(),
        Path(credential.id.to_string()),
        input("Renamed"),
    )
    .await
    .into_response();
    assert_eq!(updated.status(), StatusCode::FORBIDDEN);
    let deleted = destroy(
        State(app.state.clone()),
        context,
        Session::default(),
        headers,
        Path(credential.id.to_string()),
    )
    .await
    .into_response();
    assert_eq!(deleted.status(), StatusCode::FORBIDDEN);

    let after = credentials_of_team(&app).await;
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].id, credential.id);
    assert_eq!(after[0].name, LEAKY_CLIENT);
    assert_eq!(after[0].client_id, credential.client_id);
}
