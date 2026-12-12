//! The live screens: `/`, `/login`, `/mcps`, `/tokens`, `/credentials`,
//! `/tailnets`, `/approvals`, `/logs`, `/analytics`, the settings, the team,
//! the users and the screens before sign-in, which PrismSDK draws on the
//! server and then keeps current over a WebSocket. What every one of them
//! answers, around the content the tests of each page look at, and what the
//! socket, which no guard of the routes stands in front of, shows and lets do.

use base64::Engine;
use http::StatusCode;
mod support;

use mymcps_core::models::{ProviderCredential, Tailnet, Team, TeamRole, User};
use mymcps_web::auth::CurrentUser;
use mymcps_web::input::Input;
use mymcps_web::session::{SESSION_COOKIE, Session};
use mymcps_web::testing::factories::{
    create_admin, create_invite, create_mcp, create_member, create_member_with, create_super_admin,
    create_team, join_team,
};
use mymcps_web::testing::screens::{attribute, element, is_live, text};
use mymcps_web::testing::{TestApp, session_for};
use mymcps_web::views::PageContext;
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
        ("/tokens", true, "tokens"),
        ("/tokens/new", true, "tokens"),
        ("/tokens/install", true, "tokens"),
        ("/credentials", true, "credentials"),
        ("/credentials/new", true, "credentials"),
        ("/tailnets", true, "tailnets"),
        ("/tailnets/new", true, "tailnets"),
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
        "/tokens",
        "/tokens/new",
        "/tokens/install",
        "/tokens/1/edit",
        "/credentials",
        "/credentials/new",
        "/tailnets",
        "/tailnets/new",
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
    for path in [
        "/credentials",
        "/credentials/new",
        "/tailnets",
        "/tailnets/new",
        "/logs",
        "/analytics",
    ] {
        let response = app.get(path).login_as(&member).send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
        assert_eq!(response.location(), Some("/"), "{path}");
        assert_eq!(
            response.flashed("error"),
            Some(serde_json::json!("Admin access required")),
            "{path}"
        );
    }
    // The approvals and the tokens are for every member, each of their own.
    for path in ["/approvals", "/tokens", "/tokens/new", "/tokens/install"] {
        let response = app.get(path).login_as(&member).send().await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        assert!(is_live(&response.text()), "{path}");
    }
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

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The socket of the screen of `path` for a browser signed in as `user`,
/// as the client opens it (`/ws?path=…`).
async fn open_socket(
    app: &TestApp,
    address: std::net::SocketAddr,
    user: &mymcps_core::models::User,
    path: &str,
) -> Socket {
    open_socket_sized(app, address, user, path, (1440, 900)).await
}

/// [`open_socket`] from a window of `width` × `height` CSS pixels.
async fn open_socket_sized(
    app: &TestApp,
    address: std::net::SocketAddr,
    user: &mymcps_core::models::User,
    path: &str,
    (width, height): (u32, u32),
) -> Socket {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let path: String = url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
    let mut request = format!("ws://{address}/ws?path={path}&tz=0&w={width}&h={height}&dpr=1")
        .into_client_request()
        .unwrap();
    let headers = request.headers_mut();
    headers.insert("origin", "http://localhost:3333".parse().unwrap());
    headers.insert("cookie", app.session_cookie(user).parse().unwrap());
    tokio_tungstenite::connect_async(request)
        .await
        .expect("the socket opens")
        .0
}

/// What the live session says until it falls quiet.
async fn read_until_quiet(socket: &mut Socket) -> String {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;

    let mut said = String::new();
    let quiet = std::time::Duration::from_millis(800);
    while let Ok(Some(Ok(message))) = tokio::time::timeout(quiet, socket.next()).await {
        match message {
            Message::Text(text) => said.push_str(&text),
            Message::Binary(bytes) => said.push_str(&String::from_utf8_lossy(&bytes)),
            Message::Close(_) => break,
            _ => {}
        }
    }
    said
}

/// What the live session says to `user` over the socket of the screen of
/// `path`, until it falls quiet.
async fn over_the_socket(
    app: &TestApp,
    address: std::net::SocketAddr,
    user: &mymcps_core::models::User,
    path: &str,
) -> String {
    let mut socket = open_socket(app, address, user, path).await;
    read_until_quiet(&mut socket).await
}

/// Sends an event of the client (`{"t":"click","id":…}`).
async fn send_event(socket: &mut Socket, event: serde_json::Value) {
    use futures::SinkExt;
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            event.to_string().into(),
        ))
        .await
        .expect("the event is sent");
}

/// The ids of the nodes the session drew, by what it said of them: the
/// node whose `data-*` attribute `name` is `value`, or whose label for
/// assistive technology is `label` and whose kind is `kind`.
fn node_with_attribute(said: &str, name: &str, value: &str) -> u64 {
    operations(said)
        .into_iter()
        .find(|op| {
            op["op"] == "attrs"
                && op["attrs"].as_array().is_some_and(|attrs| {
                    attrs.iter().any(|pair| pair[0] == name && pair[1] == value)
                })
        })
        .and_then(|op| op["id"].as_u64())
        .unwrap_or_else(|| panic!("no node with {name}={value}"))
}

fn node_labelled(said: &str, kind: &str, label: &str) -> u64 {
    let ops = operations(said);
    let of_kind: Vec<u64> = ops
        .iter()
        .filter(|op| op["op"] == "create" && op["kind"] == kind)
        .filter_map(|op| op["id"].as_u64())
        .collect();
    ops.iter()
        .filter(|op| op["op"] == "a11y" && op["a11y"]["label"] == label)
        .filter_map(|op| op["id"].as_u64())
        .find(|id| of_kind.contains(id))
        .unwrap_or_else(|| panic!("no {kind} labelled {label}"))
}

/// The operations of every frame the session sent.
fn operations(said: &str) -> Vec<serde_json::Value> {
    serde_json::Deserializer::from_str(said)
        .into_iter::<serde_json::Value>()
        .filter_map(Result::ok)
        .flat_map(|frame| frame["p"].as_array().cloned().unwrap_or_default())
        .collect()
}

/// Whether the session popped a menu up over the page.
fn pops_a_menu_up(said: &str) -> bool {
    operations(said).iter().any(|op| op["op"] == "popup")
}

/// A phone's drawer is a modal dialog, above everything else: a menu would
/// open beneath it, out of reach. The team switcher of the drawer unfolds
/// the teams in the drawer itself, and a choice works from there.
#[tokio::test]
async fn the_drawer_of_a_phone_lists_the_teams_in_itself() {
    let app = TestApp::new().await;
    let member = create_member(&app).await;
    let research = create_team(&app, "Research").await;
    join_team(&app, research.id, &member, TeamRole::Member).await;
    let address = app.listen().await;

    // A wide window: the sidebar's switcher pops its menu up, as it did.
    let mut socket = open_socket(&app, address, &member, "/").await;
    let said = read_until_quiet(&mut socket).await;
    let switcher = node_with_attribute(&said, "data-team-switcher", "1");
    send_event(
        &mut socket,
        serde_json::json!({"t": "click", "id": switcher}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    assert!(pops_a_menu_up(&said), "{said}");
    assert!(!said.contains("\"data-team-option\""));

    // A phone: the menu button opens the drawer, its teams folded.
    let mut socket = open_socket_sized(&app, address, &member, "/", (390, 844)).await;
    let said = read_until_quiet(&mut socket).await;
    let menu_button = node_with_attribute(&said, "data-action", "open-navigation");
    send_event(
        &mut socket,
        serde_json::json!({"t": "click", "id": menu_button}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    let switcher = node_with_attribute(&said, "data-team-switcher", "1");
    node_with_attribute(&said, "data-drawer-teams", "closed");
    assert!(!said.contains("\"data-team-option\""));

    // Its switcher unfolds the teams and the way to a new one in the
    // drawer, and pops no menu up.
    send_event(
        &mut socket,
        serde_json::json!({"t": "click", "id": switcher}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    assert!(!pops_a_menu_up(&said), "{said}");
    node_with_attribute(&said, "data-drawer-teams", "open");
    node_with_attribute(&said, "data-team-option", "1");
    let other = node_with_attribute(&said, "data-team-option", &research.id.to_string());
    node_with_attribute(&said, "data-action", "create-team");
    assert!(said.contains("/teams/new"), "{said}");

    // Another team: the member works in it from then on.
    send_event(&mut socket, serde_json::json!({"t": "click", "id": other})).await;
    let said = read_until_quiet(&mut socket).await;
    assert!(said.contains("\"call\":\"set_cookie\""), "{said}");
    let stored = User::find(&*app.core.db, member.id).await.unwrap().unwrap();
    assert_eq!(stored.current_team_id, Some(research.id));
}

/// `/ws` is behind no guard of the routes, and a client names the screen
/// it wants: each screen checks who looks at it, and shows nothing it
/// reserves to someone it does not admit; it sends them to the page of
/// the path instead, whose guard answers.
#[tokio::test]
async fn the_socket_shows_no_reserved_screen_to_someone_the_page_would_refuse() {
    let app = TestApp::new().await;
    let admin = create_super_admin(&app).await;
    let member = create_member_with(&app, "member@example.com").await;
    create_invite(&app, admin.id, |invite| {
        invite.email = "invited@example.com".into()
    })
    .await;
    let address = app.listen().await;

    // Whoever may look at them gets them: what the screens below withhold
    // would be said.
    let users = over_the_socket(&app, address, &admin, "/users").await;
    assert!(
        users.contains("accounts can sign in to this instance"),
        "{users}"
    );
    assert!(users.contains("member@example.com"));
    let team = over_the_socket(&app, address, &admin, "/team").await;
    assert!(team.contains("invited@example.com") && team.contains("save-team"));
    let settings = over_the_socket(&app, address, &admin, "/settings").await;
    assert!(settings.contains("registrationEnabled"));

    // A member of the Root Team: no account of the instance, no dialog of
    // one, and the page of the path to go to.
    for path in [
        "/users".to_string(),
        format!("/users/{}/delete", admin.id),
        format!("/users/{}/super-admin", admin.id),
    ] {
        let said = over_the_socket(&app, address, &member, &path).await;
        assert!(!said.contains("accounts can sign in"), "{path}");
        assert!(!said.contains(&admin.email), "{path}");
        assert!(!said.contains("Your password"), "{path}");
        assert!(
            said.contains(&format!("\"call\":\"open_url\",\"url\":\"{path}\"")),
            "{path}: {said}"
        );
    }
    // Their team, without what only its administrators see or do.
    let team = over_the_socket(&app, address, &member, "/team").await;
    assert!(team.contains("Root Team"), "{team}");
    for reserved in [
        "invited@example.com",
        "save-team",
        "create-invite",
        "member-menu",
        "invite-menu",
        "delete-team",
    ] {
        assert!(!team.contains(reserved), "{reserved}");
    }
    // Their settings, without the instance's.
    let settings = over_the_socket(&app, address, &member, "/settings").await;
    assert!(settings.contains("member@example.com"), "{settings}");
    for reserved in ["registrationEnabled", "My instance", "export-backup"] {
        assert!(!settings.contains(reserved), "{reserved}");
    }
}

/// What a screen let someone do when it was drawn is checked again when
/// they do it: a role taken from them since the socket opened acts no more.
#[tokio::test]
async fn an_action_over_the_socket_is_checked_against_the_role_of_now() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let address = app.listen().await;
    let rename = async |name: &str| {
        let mut socket = open_socket(&app, address, &admin, "/team").await;
        let said = read_until_quiet(&mut socket).await;
        let field = node_labelled(&said, "text_input", "Name");
        let save = node_with_attribute(&said, "data-action", "save-team");
        (socket, field, save, name.to_string())
    };
    let send = async |(mut socket, field, save, name): (Socket, u64, u64, String)| {
        send_event(
            &mut socket,
            serde_json::json!({"t": "input", "id": field, "v": name}),
        )
        .await;
        send_event(&mut socket, serde_json::json!({"t": "click", "id": save})).await;
        read_until_quiet(&mut socket).await
    };
    let team_name = async || -> String {
        sqlx::query_scalar("select `name` from `teams` where `id` = 1")
            .fetch_one(&*app.core.db)
            .await
            .unwrap()
    };
    let set_role = async |role: &str| {
        sqlx::query("update `team_user` set `role` = ? where `user_id` = ?")
            .bind(role)
            .bind(admin.id)
            .execute(&*app.core.db)
            .await
            .unwrap();
    };

    // The form is drawn for an administrator, who then loses the role.
    let drawn = rename("Taken over").await;
    set_role("member").await;
    let said = send(drawn).await;
    assert_eq!(team_name().await, "Root Team");
    // The session takes the reason, as the guard of the route gives it,
    // before the browser is sent on.
    assert!(said.contains("\"call\":\"set_cookie\""), "{said}");

    // An administrator still is one: the same steps rename the team.
    set_role("admin").await;
    send(rename("Renamed").await).await;
    assert_eq!(team_name().await, "Renamed");
}

/// What every live page answers: drawn by Prism with its client, for this
/// browser only, never framed, running only what the server wrote.
fn assert_live_page(response: &mymcps_web::testing::TestResponse, path: &str, screen: &str) {
    assert_eq!(response.status, StatusCode::OK, "{path}");
    let page = response.text();
    assert!(is_live(&page), "{path}");
    element(&page, "data-screen", screen);
    assert_eq!(response.header("cache-control"), Some("no-store"), "{path}");
    assert_eq!(response.header("x-frame-options"), Some("DENY"), "{path}");
    let policy = response.header("content-security-policy").unwrap();
    assert!(
        policy.contains("frame-ancestors 'none'"),
        "{path}: {policy}"
    );
    let nonce = style_nonce(policy);
    let script = &page[page.find("src=\"/_prism/client.").unwrap()..];
    assert_eq!(attribute(script, "nonce"), Some(nonce), "{path}");
    // No form posts anywhere: every change goes over the socket.
    assert!(!page.contains("<form "), "{path}");
    assert!(!page.contains("name=\"_csrf\""), "{path}");
}

#[tokio::test]
async fn draws_the_screens_of_the_account_the_team_and_the_sign_in() {
    let fresh = TestApp::new().await;
    assert_live_page(
        &fresh.get("/onboarding").send().await,
        "/onboarding",
        "onboarding",
    );

    let app = TestApp::new().await;
    let admin = create_super_admin(&app).await;
    let member = create_member_with(&app, "member@example.com").await;
    let invite = create_invite(&app, admin.id, |invite| {
        invite.email = "invited@example.com".into()
    })
    .await;
    for (path, screen) in [
        ("/settings".to_string(), "settings"),
        ("/settings/two-factor".to_string(), "settings/two-factor"),
        ("/team".to_string(), "team"),
        ("/teams/new".to_string(), "teams/new"),
        ("/users".to_string(), "users"),
        (format!("/users/{}/delete", member.id), "users"),
    ] {
        let response = app.get(&path).login_as(&admin).send().await;
        assert_live_page(&response, &path, screen);
    }
    let path = format!("/invite/{}", invite.token);
    assert_live_page(&app.get(&path).send().await, &path, "invite");

    // The guards of the pages they replaced still answer first.
    for path in [
        "/settings",
        "/team",
        "/teams/new",
        "/users",
        "/settings/two-factor",
    ] {
        let response = app.get(path).send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
        assert!(response.location().unwrap().starts_with("/login"), "{path}");
    }
    for path in ["/users".to_string(), format!("/users/{}/delete", admin.id)] {
        let response = app.get(&path).login_as(&member).send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
        assert_eq!(response.location(), Some("/"), "{path}");
    }
    for path in ["/onboarding", "/login/two-factor"] {
        let response = app.get(path).send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
    }
    // Registration is closed: the sign-up page is the sign-in page.
    let response = app.get("/signup").send().await;
    assert_eq!(response.location(), Some("/login"));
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
        ("/tokens", "Access tokens"),
        ("/tailnets", "Tailnets"),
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
    create_stored_access_token(&app, admin.id, |_| {}).await;
    let tokens = app.get("/tokens").login_as(&admin).send().await.text();
    assert!(scrolls_sideways(&tokens, "tokens"));
    Tailnet::create_for_tests(&*app.core.db, Team::ROOT_ID, admin.id, "pro").await;
    let tailnets = app.get("/tailnets").login_as(&admin).send().await.text();
    assert!(scrolls_sideways(&tailnets, "tailnets"));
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

const LEAKY_TAILNET: &str = "leaky-tailnet";

/// Gives `user` another role in the Root Team, as an owner does from the
/// team page, while the sessions they opened go on.
async fn set_role(app: &TestApp, user: &User, role: TeamRole) {
    sqlx::query("update `team_user` set `role` = ? where `team_id` = ? and `user_id` = ?")
        .bind(role)
        .bind(Team::ROOT_ID)
        .bind(user.id)
        .execute(&*app.core.db)
        .await
        .unwrap();
}

/// Changes what the database says of an account, as another request would.
async fn run_sql(app: &TestApp, sql: &'static str, user_id: i64) {
    sqlx::query(sql)
        .bind(user_id)
        .execute(&*app.core.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn shows_the_tailnets_over_the_socket_to_administrators_only() {
    // Tailscale on, so that the form opens for those who may use it. No
    // daemon starts: the tailnet of the test never joins.
    let dir = tempfile::tempdir().unwrap();
    let tailnets = mymcps_tailnet::Tailnets::new(mymcps_tailnet::TailnetsConfig {
        binary: dir.path().join("tailscaled"),
        data_dir: dir.path().join("data"),
    });
    let app = TestApp::with_upstream(|upstream| upstream.tailnets(Some(tailnets))).await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    Tailnet::create_for_tests(&*app.core.db, Team::ROOT_ID, admin.id, LEAKY_TAILNET).await;

    let tailnets = socket_frames(&app, &admin, "/tailnets").await;
    assert!(tailnets.contains(LEAKY_TAILNET), "{tailnets}");
    let form = socket_frames(&app, &admin, "/tailnets/new").await;
    assert!(form.contains("tailnet-name"), "{form}");

    // A member who opens the socket on it is refused there, and loads
    // nothing: neither the list nor the form.
    for path in ["/tailnets", "/tailnets/new"] {
        let frames = socket_frames(&app, &member, path).await;
        assert!(frames.contains("Admin access required"), "{path}: {frames}");
        assert!(!frames.contains(LEAKY_TAILNET), "{path}: {frames}");
        assert!(!frames.contains("tailnet-auth-key"), "{path}: {frames}");
        assert!(!frames.contains("tailnet-name"), "{path}: {frames}");
    }

    // An administrator made a member keeps their session, not the screen:
    // the role is read again from the database, not from the session.
    let demoted = create_admin(&app).await;
    let before = socket_frames(&app, &demoted, "/tailnets").await;
    assert!(before.contains(LEAKY_TAILNET), "{before}");
    set_role(&app, &demoted, TeamRole::Member).await;
    for path in ["/tailnets", "/tailnets/new"] {
        let frames = socket_frames(&app, &demoted, path).await;
        assert!(frames.contains("Admin access required"), "{path}: {frames}");
        assert!(!frames.contains(LEAKY_TAILNET), "{path}: {frames}");
        assert!(!frames.contains("tailnet-name"), "{path}: {frames}");
    }
}

#[tokio::test]
async fn shows_each_member_their_own_tokens_over_the_socket() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let theirs = create_stored_access_token(&app, admin.id, |token| {
        token.name = "Admin agent".into();
        token.token_prefix = "mcp_adminonly".into();
    })
    .await;
    create_stored_access_token(&app, member.id, |token| {
        token.name = "Member agent".into();
        token.token_prefix = "mcp_memberown".into();
    })
    .await;

    // An administrator sees the tokens of the team.
    let all = socket_frames(&app, &admin, "/tokens").await;
    assert!(
        all.contains("Admin agent") && all.contains("Member agent"),
        "{all}"
    );

    // A member sees theirs, and nothing of anyone else's.
    let mine = socket_frames(&app, &member, "/tokens").await;
    assert!(mine.contains("Member agent"), "{mine}");
    assert!(!mine.contains("Admin agent"), "{mine}");
    assert!(!mine.contains(&theirs.token_prefix), "{mine}");
    // Nor can they open the form of a token that is not theirs.
    let edit = socket_frames(&app, &member, &format!("/tokens/{}/edit", theirs.id)).await;
    assert!(!edit.contains("Admin agent"), "{edit}");
    assert!(!edit.contains("token-form"), "{edit}");

    // An administrator made a member sees only their own from then on.
    set_role(&app, &admin, TeamRole::Member).await;
    let demoted = socket_frames(&app, &admin, "/tokens").await;
    assert!(demoted.contains("Admin agent"), "{demoted}");
    assert!(!demoted.contains("Member agent"), "{demoted}");

    // Someone no longer in the team sees none.
    sqlx::query("delete from `team_user` where `team_id` = ? and `user_id` = ?")
        .bind(Team::ROOT_ID)
        .bind(member.id)
        .execute(&*app.core.db)
        .await
        .unwrap();
    let removed = socket_frames(&app, &member, "/tokens").await;
    assert!(!removed.contains("Member agent"), "{removed}");
    assert!(!removed.contains("Admin agent"), "{removed}");
}

#[tokio::test]
async fn refuses_a_member_the_handlers_the_tailnets_screen_calls() {
    use axum::extract::{OriginalUri, Path, State};
    use axum::response::IntoResponse;
    use mymcps_web::routes::tailnets::{destroy, sign_in_again, store};

    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let tailnet =
        Tailnet::create_for_tests(&*app.core.db, Team::ROOT_ID, admin.id, LEAKY_TAILNET).await;
    let mut context = context_of(&app, &member).await;
    context.path = "/tailnets".into();
    let mut headers = http::HeaderMap::new();
    headers.insert("x-requested-with", "fetch".parse().unwrap());
    let uri = || OriginalUri("/tailnets".parse().unwrap());
    let mut input = serde_json::Map::new();
    input.insert("name".into(), "evil".into());
    input.insert("method".into(), "key".into());
    input.insert("authKey".into(), "tskey-auth-evil".into());

    // The screen calls these handlers itself, past the layer of the admin
    // routes: they refuse a member on their own.
    let created = store(
        State(app.state.clone()),
        context.clone(),
        Session::default(),
        CurrentUser(member.clone()),
        uri(),
        headers.clone(),
        Input(input),
    )
    .await
    .into_response();
    assert_eq!(created.status(), StatusCode::FORBIDDEN);
    let deleted = destroy(
        State(app.state.clone()),
        context.clone(),
        Session::default(),
        uri(),
        headers.clone(),
        Path(tailnet.id.to_string()),
    )
    .await
    .into_response();
    assert_eq!(deleted.status(), StatusCode::FORBIDDEN);
    let signed_in = sign_in_again(
        State(app.state.clone()),
        context,
        Session::default(),
        uri(),
        headers,
        Path(tailnet.id.to_string()),
    )
    .await
    .into_response();
    assert_eq!(signed_in.status(), StatusCode::FORBIDDEN);

    let after = Tailnet::of_team(&*app.core.db, Team::ROOT_ID)
        .await
        .unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].name, LEAKY_TAILNET);
}

/// Ends every session of an account, as a sign-out elsewhere or a new
/// password does.
const END_SESSIONS: &str =
    "update `users` set `session_version` = `session_version` + 1 where `id` = ?";

/// Whether the session sends the browser to the page of `path`.
fn opens(said: &str, path: &str) -> bool {
    said.contains(&format!("\"call\":\"open_url\",\"url\":\"{path}\""))
}

/// Whether the session sends the browser to a page, whose guards answer.
/// A screen refused while the socket moves to it names the page it leaves:
/// the router has not moved yet.
fn reloads(said: &str) -> bool {
    said.contains("\"call\":\"open_url\"")
}

/// The socket reads the account at its handshake only once: an action, or
/// a screen opened later, reads it again. A socket older than a sign-out
/// elsewhere or a new password neither acts nor shows anything of the
/// account; the page of the path answers.
#[tokio::test]
async fn a_socket_older_than_a_sign_out_or_a_new_password_acts_and_shows_no_more() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let address = app.listen().await;
    let team_name = async || -> String {
        sqlx::query_scalar("select `name` from `teams` where `id` = 1")
            .fetch_one(&*app.core.db)
            .await
            .unwrap()
    };

    let mut socket = open_socket(&app, address, &admin, "/team").await;
    let said = read_until_quiet(&mut socket).await;
    let field = node_labelled(&said, "text_input", "Name");
    let save = node_with_attribute(&said, "data-action", "save-team");

    run_sql(&app, END_SESSIONS, admin.id).await;
    send_event(
        &mut socket,
        serde_json::json!({"t": "input", "id": field, "v": "Taken over"}),
    )
    .await;
    send_event(&mut socket, serde_json::json!({"t": "click", "id": save})).await;
    let said = read_until_quiet(&mut socket).await;
    assert_eq!(team_name().await, "Root Team");
    assert!(opens(&said, "/team"), "{said}");

    // A screen the same socket opens since then shows nothing of it.
    send_event(
        &mut socket,
        serde_json::json!({"t": "link", "path": "/settings"}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    assert!(!said.contains(&admin.email), "{said}");
    assert!(reloads(&said), "{said}");
}

/// A super administrator demoted, or a member removed from their team,
/// after the socket opened: the screens it opens since then show nothing
/// they no longer may see, and what only those who run the instance may do
/// does not run.
#[tokio::test]
async fn a_demoted_super_admin_or_a_removed_member_sees_and_does_nothing_over_an_open_socket() {
    let app = TestApp::new().await;
    let admin = create_super_admin(&app).await;
    let member = create_member_with(&app, "member@example.com").await;
    let address = app.listen().await;

    let registration = async || {
        mymcps_core::models::InstanceSetting::registration_enabled(&*app.core.db)
            .await
            .unwrap()
    };
    let before = registration().await;

    // The settings of the instance, drawn while the role held.
    let mut socket = open_socket(&app, address, &admin, "/settings").await;
    let said = read_until_quiet(&mut socket).await;
    assert!(said.contains("export-backup"), "{said}");
    let switch = node_with_attribute(&said, "data-setting", "registrationEnabled");
    let save = node_with_attribute(&said, "data-action", "save-instance");

    run_sql(
        &app,
        "update `users` set `is_super_admin` = 0 where `id` = ?",
        admin.id,
    )
    .await;
    send_event(&mut socket, serde_json::json!({"t": "click", "id": switch})).await;
    send_event(&mut socket, serde_json::json!({"t": "click", "id": save})).await;
    read_until_quiet(&mut socket).await;
    assert_eq!(registration().await, before, "the instance is unchanged");

    // The accounts of the instance are no longer shown to them...
    send_event(
        &mut socket,
        serde_json::json!({"t": "link", "path": "/users"}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    assert!(!said.contains("member@example.com"), "{said}");
    assert!(!said.contains("accounts can sign in"), "{said}");
    assert!(reloads(&said), "{said}");
    // ...nor the settings of the instance, nor its backup.
    send_event(&mut socket, serde_json::json!({"t": "link", "path": "/"})).await;
    read_until_quiet(&mut socket).await;
    send_event(
        &mut socket,
        serde_json::json!({"t": "link", "path": "/settings"}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    for reserved in ["registrationEnabled", "My instance", "export-backup"] {
        assert!(!said.contains(reserved), "{reserved}: {said}");
    }

    // A member removed from the team they work in sees nothing of it.
    let mut socket = open_socket(&app, address, &member, "/settings").await;
    let said = read_until_quiet(&mut socket).await;
    assert!(said.contains("member@example.com"), "{said}");
    run_sql(
        &app,
        "delete from `team_user` where `user_id` = ?",
        member.id,
    )
    .await;
    send_event(
        &mut socket,
        serde_json::json!({"t": "link", "path": "/team"}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    assert!(!said.contains("Root Team"), "{said}");
    assert!(!said.contains(&admin.email), "{said}");
    assert!(reloads(&said), "{said}");
}

/// A consent screen drawn for someone in a team gives no client a code
/// once they have left that team: the answer is read with the account of
/// now, and the page of the request answers instead.
#[tokio::test]
async fn an_oauth_consent_over_the_socket_is_given_by_the_account_of_now() {
    use sha2::{Digest, Sha256};

    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let address = app.listen().await;
    let registered = app
        .post("/register")
        .api()
        .json(serde_json::json!({
            "client_name": "Socket client",
            "redirect_uris": ["http://127.0.0.1/callback"],
            "token_endpoint_auth_method": "none",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "scope": "mcp:tools",
        }))
        .send()
        .await;
    assert_eq!(registered.status, StatusCode::CREATED);
    let client_id = registered.json()["client_id"].as_str().unwrap().to_string();
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(
        b"oauth-code-verifier-for-mymcps-tests-1234567890",
    ));
    let mut url = url::Url::parse("http://localhost/authorize").unwrap();
    url.query_pairs_mut().extend_pairs([
        ("client_id", client_id.as_str()),
        ("redirect_uri", "http://127.0.0.1:49152/callback"),
        ("response_type", "code"),
        ("code_challenge", challenge.as_str()),
        ("code_challenge_method", "S256"),
        ("scope", "mcp:tools"),
        ("resource", "http://localhost:3333/mcp"),
        ("state", "state-from-client"),
    ]);
    let path = format!("/authorize?{}", url.query().unwrap());
    let drawn = async || {
        let mut socket = open_socket(&app, address, &admin, &path).await;
        let said = read_until_quiet(&mut socket).await;
        let approve = node_with_attribute(&said, "data-action", "approve");
        (socket, approve)
    };
    let approve = async |(mut socket, approve): (Socket, u64)| {
        send_event(
            &mut socket,
            serde_json::json!({"t": "click", "id": approve}),
        )
        .await;
        read_until_quiet(&mut socket).await
    };
    const CALLBACK: &str = "http://127.0.0.1:49152/callback?code=";

    // Still in the team: the client gets its code.
    let said = approve(drawn().await).await;
    assert!(said.contains(CALLBACK), "{said}");

    // Drawn, then removed from the team: no code.
    let screen = drawn().await;
    run_sql(
        &app,
        "delete from `team_user` where `user_id` = ?",
        admin.id,
    )
    .await;
    let said = approve(screen).await;
    assert!(!said.contains(CALLBACK), "{said}");
    assert!(
        said.contains("\"call\":\"open_url\",\"url\":\"/authorize?"),
        "{said}"
    );
}

// ------------------------------------------------------- the MCP screens

const VAULT_MCP: &str = "Secret Vault MCP";
const VAULT_DESCRIPTION: &str = "Holds the secret vault of the team";
const VAULT_TOOL: &str = "open_the_vault";
const VAULT_BEARER: &str = "vault-bearer-secret";

/// An MCP that only the administrators of its team may see or change: a
/// bearer token, a saved choice for one of its tools, and no server that
/// answers.
async fn vault_mcp(app: &TestApp, admin: &User) -> i64 {
    create_mcp(app, admin.id, |mcp| {
        mcp.name = VAULT_MCP.into();
        mcp.slug = "vault".into();
        mcp.description = Some(VAULT_DESCRIPTION.into());
        mcp.http_url = Some("http://127.0.0.1:9/mcp".into());
        mcp.auth_type = mymcps_core::models::McpAuthType::Bearer;
        mcp.auth_bearer = app.core.encrypt_secret(Some(VAULT_BEARER));
        mcp.tool_approvals = Some(serde_json::json!({ VAULT_TOOL: "ask" }).to_string());
    })
    .await
    .id
}

/// The name of an MCP, and what is saved of its tools, as the database has them.
async fn saved_mcp(app: &TestApp, id: i64) -> (String, Option<String>) {
    sqlx::query_as("select `name`, `tool_approvals` from `mcps` where `id` = ?")
        .bind(id)
        .fetch_one(&*app.core.db)
        .await
        .unwrap()
}

/// Whether the session drew a node whose `data-*` attribute `name` is `value`.
fn has_attribute(said: &str, name: &str, value: &str) -> bool {
    operations(said).iter().any(|op| {
        op["op"] == "attrs"
            && op["attrs"]
                .as_array()
                .is_some_and(|attrs| attrs.iter().any(|pair| pair[0] == name && pair[1] == value))
    })
}

/// The screens that add an MCP, change it and choose which of its tools
/// ask show a member of the team nothing of it, and nothing to do: the
/// socket is open to them, and each screen refuses them on its own.
#[tokio::test]
async fn the_screens_of_an_mcp_show_a_member_nothing_of_it() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let id = vault_mcp(&app, &admin).await;
    let address = app.listen().await;
    let edit = format!("/mcps/{id}/edit");
    let tools = format!("/mcps/{id}/tools");

    // An administrator reads them over the socket, and never the token.
    let said = over_the_socket(&app, address, &admin, &edit).await;
    assert!(
        said.contains(VAULT_MCP) && said.contains(VAULT_DESCRIPTION),
        "{said}"
    );
    assert!(has_attribute(&said, "data-action", "save"), "{said}");
    assert!(!said.contains(VAULT_BEARER));
    let said = over_the_socket(&app, address, &admin, &tools).await;
    assert!(said.contains(VAULT_TOOL), "{said}");
    assert!(has_attribute(&said, "data-action", "save-tools"), "{said}");
    let said = over_the_socket(&app, address, &admin, "/mcps/new").await;
    assert!(has_attribute(&said, "data-action", "custom-mcp"), "{said}");
    let said = over_the_socket(&app, address, &admin, "/mcps/new?template=custom").await;
    assert!(has_attribute(&said, "data-action", "save"), "{said}");

    for path in [
        "/mcps/new",
        "/mcps/new?template=custom",
        "/mcps/new?template=gmail",
        &edit,
        &tools,
    ] {
        let said = over_the_socket(&app, address, &member, path).await;
        assert!(said.contains("Admin access required"), "{path}: {said}");
        for secret in [VAULT_MCP, VAULT_DESCRIPTION, VAULT_TOOL, VAULT_BEARER] {
            assert!(!said.contains(secret), "{path} shows {secret}");
        }
        for action in [
            "save",
            "save-tools",
            "custom-mcp",
            "set-up",
            "probe",
            "delete",
            "connect",
        ] {
            assert!(
                !has_attribute(&said, "data-action", action),
                "{path} offers {action}"
            );
        }
        assert!(!said.contains("data-template"), "{path}: {said}");
    }
}

/// What the MCP screens let someone do when they were drawn is checked
/// again when they do it: an administrator demoted, signed out elsewhere
/// or removed from the team since the socket opened saves nothing, and the
/// screens it opens since then show nothing of the MCP.
#[tokio::test]
async fn the_screens_of_an_mcp_change_nothing_for_an_account_that_lost_its_rights() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let id = vault_mcp(&app, &admin).await;
    let address = app.listen().await;
    let edit = format!("/mcps/{id}/edit");
    let tools = format!("/mcps/{id}/tools");
    let saved_choices = Some(serde_json::json!({ VAULT_TOOL: "ask" }).to_string());
    let set_role = async |role: &str| {
        sqlx::query("update `team_user` set `role` = ? where `user_id` = ?")
            .bind(role)
            .bind(admin.id)
            .execute(&*app.core.db)
            .await
            .unwrap();
    };
    // The edit screen, drawn for `user`, with a new name typed.
    let rename = async |user: &User, name: &str| {
        let mut socket = open_socket(&app, address, user, &edit).await;
        let said = read_until_quiet(&mut socket).await;
        let field = node_labelled(&said, "text_input", "Name");
        let save = node_with_attribute(&said, "data-action", "save");
        send_event(
            &mut socket,
            serde_json::json!({"t": "input", "id": field, "v": name}),
        )
        .await;
        (socket, save)
    };
    let click = async |socket: &mut Socket, id: u64| {
        send_event(socket, serde_json::json!({"t": "click", "id": id})).await;
        read_until_quiet(socket).await
    };
    // The tools screen, drawn for the administrator, with its one tool
    // switched to run on its own.
    let switch_tool = async || {
        let mut socket = open_socket(&app, address, &admin, &tools).await;
        let said = read_until_quiet(&mut socket).await;
        let switch = node_with_attribute(&said, "data-mode", "ask");
        let save = node_with_attribute(&said, "data-action", "save-tools");
        click(&mut socket, switch).await;
        (socket, save)
    };

    // Demoted once the screens were drawn: the MCP is unchanged.
    let (mut renaming, save_name) = rename(&admin, "Taken over").await;
    let (mut switching, save_tools) = switch_tool().await;
    set_role("member").await;
    click(&mut renaming, save_name).await;
    click(&mut switching, save_tools).await;
    assert_eq!(
        saved_mcp(&app, id).await,
        (VAULT_MCP.to_string(), saved_choices.clone())
    );

    // An administrator still is one: the same steps save.
    set_role("admin").await;
    let (mut renaming, save_name) = rename(&admin, "Vault renamed").await;
    click(&mut renaming, save_name).await;
    let (mut switching, save_tools) = switch_tool().await;
    click(&mut switching, save_tools).await;
    assert_eq!(
        saved_mcp(&app, id).await,
        ("Vault renamed".to_string(), None)
    );

    // Signed out elsewhere: nothing saved, and the page of the path answers.
    let (mut socket, save) = rename(&admin, "Signed out").await;
    run_sql(&app, END_SESSIONS, admin.id).await;
    let said = click(&mut socket, save).await;
    assert_eq!(saved_mcp(&app, id).await.0, "Vault renamed");
    assert!(opens(&said, &edit), "{said}");
    // The screens the same socket opens since then show nothing of the MCP.
    for path in [tools.as_str(), "/mcps/new", edit.as_str()] {
        send_event(&mut socket, serde_json::json!({"t": "link", "path": path})).await;
        let said = read_until_quiet(&mut socket).await;
        for secret in ["Vault renamed", VAULT_DESCRIPTION, VAULT_TOOL] {
            assert!(!said.contains(secret), "{path} shows {secret}: {said}");
        }
        assert!(!has_attribute(&said, "data-action", "custom-mcp"), "{path}");
        assert!(reloads(&said), "{path}: {said}");
    }

    // Removed from the team: nothing saved, and nothing more shown.
    let admin = User::find(&*app.core.db, admin.id).await.unwrap().unwrap();
    let (mut socket, save) = rename(&admin, "Removed").await;
    run_sql(
        &app,
        "delete from `team_user` where `user_id` = ?",
        admin.id,
    )
    .await;
    click(&mut socket, save).await;
    assert_eq!(saved_mcp(&app, id).await.0, "Vault renamed");
    send_event(
        &mut socket,
        serde_json::json!({"t": "link", "path": tools.as_str()}),
    )
    .await;
    let said = read_until_quiet(&mut socket).await;
    assert!(!said.contains(VAULT_TOOL), "{said}");
    assert!(!said.contains("Vault renamed"), "{said}");
    assert!(reloads(&said), "{said}");
}

// ----------------------------------------------------- the backup import

/// The socket of the screen of `path` for a browser signed in as nobody.
async fn open_guest_socket(address: std::net::SocketAddr, path: &str) -> Socket {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    let path: String = url::form_urlencoded::byte_serialize(path.as_bytes()).collect();
    let mut request = format!("ws://{address}/ws?path={path}&tz=0&w=1440&h=900&dpr=1")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .insert("origin", "http://localhost:3333".parse().unwrap());
    tokio_tungstenite::connect_async(request)
        .await
        .expect("the socket opens")
        .0
}

/// The import of a backup sets up an instance that has no account yet.
/// Once it has one, the screen shows nobody its form, signed in or not,
/// whatever their role, and a form drawn before imports nothing.
#[tokio::test]
async fn imports_a_backup_over_the_socket_only_into_an_instance_without_accounts() {
    const IMPORT: &str = "/onboarding/import";
    let app = TestApp::new().await;
    let address = app.listen().await;

    // Drawn for a visitor while the instance has no account.
    let mut socket = open_guest_socket(address, IMPORT).await;
    let said = read_until_quiet(&mut socket).await;
    let password = node_labelled(&said, "text_input", "Backup password");
    let import = node_with_attribute(&said, "data-action", "import-backup");
    assert!(
        has_attribute(&said, "data-action", "choose-backup"),
        "{said}"
    );
    // A second one, whose file picker is opened once the instance is set up.
    let mut picker = open_guest_socket(address, IMPORT).await;
    let said = read_until_quiet(&mut picker).await;
    let choose = node_with_attribute(&said, "data-action", "choose-backup");

    // Someone sets the instance up meanwhile: the form drawn before takes
    // nothing, and the page of the path answers.
    let super_admin = create_super_admin(&app).await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    send_event(
        &mut socket,
        serde_json::json!({"t": "input", "id": password, "v": "a password"}),
    )
    .await;
    send_event(&mut socket, serde_json::json!({"t": "click", "id": import})).await;
    let said = read_until_quiet(&mut socket).await;
    // The session takes the answer, as the guard of the route gives it,
    // before the browser is sent on to the page of the path.
    assert!(
        said.contains("\"call\":\"set_cookie\"") || opens(&said, IMPORT),
        "{said}"
    );
    assert!(!said.contains("Choose a backup file"), "{said}");

    // The picker drawn before asks the browser for no file: the setup is
    // read again, and the browser is sent on to the page of the path.
    send_event(&mut picker, serde_json::json!({"t": "click", "id": choose})).await;
    let said = read_until_quiet(&mut picker).await;
    assert!(!said.contains("\"call\":\"pick_files\""), "{said}");
    assert!(opens(&said, IMPORT), "{said}");

    // Nobody is shown the form now.
    for user in [Some(&super_admin), Some(&admin), Some(&member), None] {
        let said = match user {
            Some(user) => over_the_socket(&app, address, user, IMPORT).await,
            None => read_until_quiet(&mut open_guest_socket(address, IMPORT).await).await,
        };
        for action in ["import-backup", "choose-backup"] {
            assert!(
                !has_attribute(&said, "data-action", action),
                "{action}: {said}"
            );
        }
        assert!(!said.contains("Backup password"), "{said}");
        assert!(opens(&said, IMPORT), "{said}");
    }
    let accounts: i64 = sqlx::query_scalar("select count(*) from `users`")
        .fetch_one(&*app.core.db)
        .await
        .unwrap();
    assert_eq!(accounts, 3);
}

/// The id of the alert the session last showed (`{"t":"alert","a":{…}}`).
fn alert_shown(said: &str) -> u64 {
    serde_json::Deserializer::from_str(said)
        .into_iter::<serde_json::Value>()
        .filter_map(Result::ok)
        .filter(|frame| frame["t"] == "alert")
        .filter_map(|frame| frame["a"]["id"].as_u64())
        .last()
        .unwrap_or_else(|| panic!("no alert in {said}"))
}

/// The tokens of a socket older than a sign-out elsewhere or a new
/// password: the screens it opens since then show none, and it neither
/// creates nor deletes any. The account is read again, not only the team.
#[tokio::test]
async fn a_socket_older_than_a_sign_out_shows_and_changes_no_tokens() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let address = app.listen().await;
    create_stored_access_token(&app, admin.id, |token| {
        token.name = "Revoked agent".into();
        token.revoked_at = Some(mymcps_core::Timestamp::now());
    })
    .await;
    let count = async || -> i64 {
        sqlx::query_scalar("select count(*) from `access_tokens`")
            .fetch_one(&*app.core.db)
            .await
            .unwrap()
    };

    let mut list = open_socket(&app, address, &admin, "/tokens").await;
    let said = read_until_quiet(&mut list).await;
    assert!(said.contains("Revoked agent"), "{said}");
    let delete_all = node_with_attribute(&said, "data-action", "delete-all");
    let mut form = open_socket(&app, address, &admin, "/tokens/new").await;
    let said = read_until_quiet(&mut form).await;
    let name = node_labelled(&said, "text_input", "Name");
    let save = node_with_attribute(&said, "data-action", "save");

    run_sql(&app, END_SESSIONS, admin.id).await;

    // Deleting refuses: the confirmation is answered, the token stays.
    send_event(
        &mut list,
        serde_json::json!({"t": "click", "id": delete_all}),
    )
    .await;
    let said = read_until_quiet(&mut list).await;
    let alert = alert_shown(&said);
    send_event(
        &mut list,
        serde_json::json!({"t": "alert", "id": alert, "index": 0}),
    )
    .await;
    read_until_quiet(&mut list).await;
    assert_eq!(count().await, 1);

    // Saving refuses: no token is created.
    send_event(
        &mut form,
        serde_json::json!({"t": "input", "id": name, "v": "Taken over"}),
    )
    .await;
    send_event(&mut form, serde_json::json!({"t": "click", "id": save})).await;
    read_until_quiet(&mut form).await;
    assert_eq!(count().await, 1);

    // A screen the same socket opens since then shows none of them.
    send_event(
        &mut form,
        serde_json::json!({"t": "link", "path": "/tokens"}),
    )
    .await;
    let said = read_until_quiet(&mut form).await;
    assert!(!said.contains("Revoked agent"), "{said}");
    assert!(!said.contains("Taken over"), "{said}");
}
