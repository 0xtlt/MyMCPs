//! The live screens: `/`, `/login` and `/mcps`, which PrismSDK draws on the
//! server and then keeps current over a WebSocket. What every one of them
//! answers, around the content the tests of each page look at.

use base64::Engine;
use http::StatusCode;
use mymcps_web::testing::TestApp;
use mymcps_web::testing::factories::{create_admin, create_mcp};
use mymcps_web::testing::screens::{attribute, element, is_live};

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
    for path in ["/", "/mcps"] {
        let response = app.get(path).send().await;
        assert_eq!(response.status, StatusCode::FOUND, "{path}");
        assert!(response.location().unwrap().starts_with("/login"), "{path}");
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
