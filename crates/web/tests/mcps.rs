//! The MCPs page: the registry with its search, filters and pages, the
//! actions of a row, and creating, editing and deleting an HTTP or npm MCP.
//!
//! The Node app had no functional spec of its own for this page: these cases
//! port what `vine_route_params.spec.ts` and `public_url_config.spec.ts`
//! check of it, what the browser specs check that the server decides
//! (`mcp_template_gallery`, `mcp_environment`, `mcp_edit_modal_ux`,
//! `mcp_oauth_pasted_callback`, `hardening_upstream_credentials`,
//! `public_url_config`), and cover the parts of the page that are new.

mod mcps_support;

use http::StatusCode;
use mcps_support::*;
use mymcps_core::models::{
    InstanceSetting, Mcp, McpAuthType, McpOauthSupport, McpStatus, McpTransport,
    ProviderCredential, User,
};
use mymcps_core::secrets::{EnvironmentInput, merge_environment};
use mymcps_node::{NodeRunner, NodeRuntime};
use mymcps_upstream::Upstream;
use mymcps_web::AppState;
use mymcps_web::state::builtins;
use mymcps_web::testing::factories::{create_admin, create_mcp, create_member, create_team};
use mymcps_web::testing::screens::{element, is_live, text, toasts};
use mymcps_web::testing::{TestApp, TestResponse};
use serde_json::json;

/// What an MCP form posts for an HTTP MCP, with `fields` over it.
fn http_form<'a>(fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut form = vec![
        ("name", "Docs"),
        ("description", ""),
        ("transport", "http"),
        ("httpUrl", "https://docs.example/mcp"),
        ("authType", "auto"),
        ("enabled", "on"),
    ];
    for (name, value) in fields {
        form.retain(|(existing, _)| existing != name);
        form.push((name, value));
    }
    form
}

fn environment_of(app: &TestApp, entries: &[(&str, &str)]) -> Option<String> {
    let entries: Vec<EnvironmentInput> = entries
        .iter()
        .map(|(name, value)| EnvironmentInput {
            name: name.to_string(),
            value: Some(value.to_string()),
        })
        .collect();
    merge_environment(&app.core.encryption, None, &entries)
}

async fn page(app: &TestApp, user: &mymcps_core::models::User, path: &str) -> TestResponse {
    let response = app.get(path).login_as(user).send().await;
    assert_eq!(response.status, StatusCode::OK, "{path}");
    response
}

// --- the registry ---

#[tokio::test]
async fn sends_a_visitor_to_sign_in() {
    let app = TestApp::new().await;
    create_admin(&app).await;

    assert_redirect(&app.get("/mcps").send().await, "/login");
    assert_redirect(&app.get("/mcps/new").send().await, "/login");
    assert_redirect(&app.get("/mcps/1/edit").send().await, "/login");
    assert_redirect(
        &app.post("/mcps").csrf().form(&http_form(&[])).send().await,
        "/login",
    );
    assert_redirect(&app.post("/mcps/1/toggle").csrf().send().await, "/login");
    assert_eq!(count_mcps(&app).await, 0);
}

#[tokio::test]
async fn invites_to_add_the_first_mcp() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let page = page(&app, &admin, "/mcps").await.text();

    // A live screen: PrismSDK draws it, and keeps it current.
    assert!(is_live(&page));
    assert!(page.contains("<title>MCPs · MyMCPs</title>"));
    let shown = text(&page);
    assert!(shown.contains(
        "Register upstream MCP servers. Agents reach them through MyMCPs with an access token."
    ));
    assert!(shown.contains("No MCPs yet Create an MCP to start routing agent traffic. Add MCP"));
    // Nothing to search or to filter yet.
    assert!(!page.contains("data-testid=\"mcp-search\""));
    assert!(!page.contains("<table"));
    // The gallery is the page of `/mcps/new`: the header and the card open it.
    assert_eq!(page.matches("href=\"/mcps/new\"").count(), 2);
}

#[tokio::test]
async fn lists_the_mcps_by_name_with_what_each_one_is() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let notion = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Notion".into();
        mcp.slug = "notion".into();
        mcp.http_url = Some("https://mcp.notion.com/mcp".into());
    })
    .await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Shopify Dev".into();
        mcp.slug = "shopify-dev".into();
        mcp.transport = McpTransport::Npm;
        mcp.npm_package = Some("@shopify/dev-mcp".into());
        mcp.npm_version = Some("latest".into());
    })
    .await;
    let broken = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Broken".into();
        mcp.slug = "broken".into();
        mcp.auth_type = McpAuthType::Bearer;
        mcp.http_url = Some("https://broken.example/mcp".into());
        mcp.status = McpStatus::Error;
        mcp.last_error = Some("connect ECONNREFUSED <b>".into());
        mcp.enabled = false;
    })
    .await;

    let page = page(&app, &admin, "/mcps").await.text();
    let rows = registry_rows(&page);

    assert_eq!(
        rows.iter()
            .map(|(slug, _)| slug.as_str())
            .collect::<Vec<_>>(),
        ["broken", "notion", "shopify-dev"]
    );
    assert_eq!(
        text(element(&page, "data-testid", "mcp-count")),
        "3 MCPs · 2 enabled"
    );
    assert_eq!(text(element(&page, "data-testid", "mcp-range")), "1–3 of 3");
    assert!(text(&page).contains("25 per page"));

    // Status, name and slug, endpoint, sign-in, tools (none listed since the
    // server started), the switch, and what opens the edit dialog.
    assert_eq!(
        rows[1].1,
        "Ready Notion notion https://mcp.notion.com/mcp Auto — Edit"
    );
    let notion_row = page.split("data-mcp=\"notion\"").nth(1).unwrap();
    let notion_row = &notion_row[..notion_row.find("</tr>").unwrap()];
    // The switch is named for assistive technology only: no text of its
    // own in the row (the text above ends at the tools, then Edit).
    let switch = element(notion_row, "role", "switch");
    assert!(switch.contains("aria-label=\"Notion enabled\" aria-checked=\"true\""));
    assert!(switch.contains("data-switch=\"on\""));
    assert_eq!(text(switch), "");
    assert!(notion_row.contains(&format!("href=\"/mcps/{}/edit\"", notion.id)));
    // The other actions are in a menu the client opens (Test connection,
    // Update MCP, Tool approvals, Connect, Disable, Delete): the handlers
    // they call are tested with the actions of a row.
    // An icon button, not a "⋯" glyph that a narrow cell would clip.
    let more = element(notion_row, "data-action", "more");
    assert!(more.contains("role=\"button\" aria-label=\"More actions for Notion\""));
    assert!(more.contains("<svg"));
    assert_eq!(text(more), "");

    // An npm MCP names its package.
    assert_eq!(
        rows[2].1,
        "Ready Shopify Dev shopify-dev @shopify/dev-mcp Auto — Edit"
    );

    // An MCP in error says why, and a disabled one reads "Disabled" and can be
    // enabled.
    assert_eq!(
        rows[0].1,
        "Disabled Broken broken https://broken.example/mcp connect ECONNREFUSED <b> Bearer — Edit"
    );
    assert!(page.contains(">connect ECONNREFUSED &lt;b&gt;<"));
    assert!(page.contains("role=\"switch\" aria-label=\"Broken enabled\" aria-checked=\"false\""));
    assert!(page.contains(&format!("href=\"/mcps/{}/edit\"", broken.id)));
}

#[tokio::test]
async fn a_member_reads_the_registry_and_changes_nothing_of_it() {
    let (app, calls) = app_with_mcp_servers().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;
    let shared = create_mcp(&app, admin.id, |mcp| mcp.name = "Shared".into()).await;

    // The same registry, without the controls that change it.
    let page = page(&app, &member, "/mcps").await.text();
    let rows = registry_rows(&page);
    assert_eq!(rows.len(), 1);
    assert!(rows[0].1.starts_with("Ready Shared"), "{}", rows[0].1);
    assert!(rows[0].1.ends_with(" On"), "{}", rows[0].1);
    for control in [
        "Add MCP",
        "/mcps/new",
        &format!("/mcps/{}/edit", shared.id),
        "role=\"switch\"",
        "More actions",
    ] {
        assert!(!page.contains(control), "{control}");
    }
    // The page of an administrator has them.
    let managed = self::page(&app, &admin, "/mcps").await.text();
    assert!(managed.contains("Add MCP"));
    assert!(managed.contains("aria-label=\"Shared enabled\""));
    assert!(managed.contains("More actions for Shared"));

    // The address of an MCP opens the registry, and no form.
    let shown = app
        .get(&format!("/mcps/{}", shared.id))
        .login_as(&member)
        .send()
        .await;
    assert_redirect(&shown, "/mcps");
    let registry = app
        .get("/mcps")
        .session(shown.session())
        .login_as(&member)
        .send()
        .await;
    assert_eq!(registry.status, StatusCode::OK);
    assert!(is_live(&registry.text()));

    // Every route that changes the registry, or shows the form of an MCP,
    // sends a member home.
    let id = shared.id;
    let form = http_form(&[("name", "From a member")]);
    let attempts: Vec<(&str, String, bool)> = vec![
        ("post", "/mcps".into(), true),
        ("get", "/mcps/new".into(), false),
        ("get", format!("/mcps/{id}/edit"), false),
        ("put", format!("/mcps/{id}"), true),
        ("delete", format!("/mcps/{id}"), false),
        ("post", format!("/mcps/{id}/toggle"), false),
        ("post", format!("/mcps/{id}/probe"), false),
        ("post", format!("/mcps/{id}/update"), false),
        ("get", format!("/mcps/{id}/oauth/start"), false),
        ("get", "/mcps/oauth/callback?code=c&state=s".into(), false),
        ("get", format!("/mcps/{id}/tools"), false),
        ("put", format!("/mcps/{id}/tools"), false),
    ];
    for (method, path, with_form) in attempts {
        let request = match method {
            "get" => app.get(&path),
            "post" => app.post(&path),
            "put" => app.put(&path),
            _ => app.delete(&path),
        };
        let request = if with_form {
            request.form(&form)
        } else {
            request
        };
        let response = request.login_as(&member).csrf().send().await;
        assert_redirect(&response, "/");
        assert_eq!(
            response.flashed("error"),
            Some(json!("Admin access required")),
            "{method} {path}"
        );
    }
    assert!(mcp_by_slug(&app, "from-a-member").await.is_none());
    let kept = find_mcp(&app, shared.id).await;
    assert!(kept.enabled);
    assert_eq!(kept.name, "Shared");
    assert!(calls.is_empty(), "nothing was sent upstream");
}

#[tokio::test]
async fn shows_how_many_tools_an_mcp_listed() {
    let (app, _calls) = app_answering(|call| {
        mcp_answer(
            call,
            &json!([
                { "name": "search", "inputSchema": { "type": "object" } },
                { "name": "fetch", "inputSchema": { "type": "object" } },
            ]),
        )
    })
    .await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Docs".into();
        mcp.http_url = Some("https://docs.example/mcp".into());
    })
    .await;

    let before = page(&app, &admin, "/mcps").await.text();
    assert!(registry_rows(&before)[0].1.contains(" Auto — "));

    let probed = app
        .post(&format!("/mcps/{}/probe", mcp.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(probed.flashed("success"), Some(json!("Connection OK")));

    let after = page(&app, &admin, "/mcps").await.text();
    assert!(registry_rows(&after)[0].1.contains(" Auto 2 "));
}

#[tokio::test]
async fn searches_and_filters_the_registry() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Notion".into();
        mcp.slug = "notion".into();
        mcp.description = Some("Pages and databases".into());
        mcp.http_url = Some("https://mcp.notion.com/mcp".into());
    })
    .await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Everything".into();
        mcp.slug = "everything".into();
        mcp.transport = McpTransport::Npm;
        mcp.npm_package = Some("@modelcontextprotocol/server-everything".into());
        mcp.status = McpStatus::Error;
        mcp.enabled = false;
    })
    .await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Context7".into();
        mcp.slug = "context7".into();
        mcp.auth_type = McpAuthType::Bearer;
        mcp.http_url = Some("https://mcp.context7.com/mcp".into());
        mcp.status = McpStatus::Draft;
    })
    .await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Strava".into();
        mcp.slug = "strava".into();
        mcp.transport = McpTransport::Builtin;
        mcp.builtin_key = Some("strava".into());
    })
    .await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "iCloud Mail".into();
        mcp.slug = "icloud-mail".into();
        mcp.transport = McpTransport::Builtin;
        mcp.builtin_key = Some("icloud-mail".into());
    })
    .await;

    let names = |page: &str| registry_names(page);
    let listed = async |path: &str| page(&app, &admin, path).await.text();

    let all = listed("/mcps").await;
    assert_eq!(
        names(&all),
        ["Context7", "Everything", "Notion", "Strava", "iCloud Mail"]
    );
    assert_eq!(
        text(element(&all, "data-testid", "mcp-count")),
        "5 MCPs · 4 enabled"
    );
    // Every filter says the choice in effect.
    assert_eq!(pressed(&all, "data-status"), "all");
    assert_eq!(pressed(&all, "data-transport"), "all");
    assert_eq!(pressed(&all, "data-auth"), "all");
    // Each filter is a chip that opens a menu of its choices.
    assert!(element(&all, "data-status", "all").contains("role=\"button\" aria-label=\"Status\""));

    // The search looks at the name, the slug, the description and the endpoint.
    assert_eq!(names(&listed("/mcps?q=NOTION").await), ["Notion"]);
    assert_eq!(names(&listed("/mcps?q=databases").await), ["Notion"]);
    assert_eq!(
        names(&listed("/mcps?q=server-everything").await),
        ["Everything"]
    );
    assert_eq!(names(&listed("/mcps?q=context7.com").await), ["Context7"]);
    assert_eq!(names(&listed("/mcps?q=imap").await), ["iCloud Mail"]);

    let errors = listed("/mcps?status=error").await;
    assert_eq!(names(&errors), ["Everything"]);
    assert_eq!(
        text(element(&errors, "data-testid", "mcp-count")),
        "1 MCP · 0 enabled"
    );
    assert_eq!(pressed(&errors, "data-status"), "error");
    assert_eq!(pressed(&errors, "data-transport"), "all");

    assert_eq!(
        names(&listed("/mcps?transport=builtin").await),
        ["Strava", "iCloud Mail"]
    );
    assert_eq!(names(&listed("/mcps?transport=npm").await), ["Everything"]);
    // A built-in MCP is listed under the way its provider signs in.
    assert_eq!(names(&listed("/mcps?auth=oauth").await), ["Strava"]);
    assert_eq!(names(&listed("/mcps?auth=password").await), ["iCloud Mail"]);
    assert_eq!(names(&listed("/mcps?auth=bearer").await), ["Context7"]);
    assert_eq!(
        names(&listed("/mcps?auth=auto").await),
        ["Everything", "Notion"]
    );
    let combined = listed("/mcps?q=o&status=ready&transport=http&auth=auto").await;
    assert_eq!(names(&combined), ["Notion"]);
    assert_eq!(pressed(&combined, "data-status"), "ready");
    assert_eq!(pressed(&combined, "data-transport"), "http");
    assert_eq!(pressed(&combined, "data-auth"), "auto");
    assert!(combined.contains("data-testid=\"mcp-search\" value=\"o\""));

    // Nothing matches: the card says so, and the filters can be cleared.
    let nothing = listed("/mcps?q=zzz&status=draft").await;
    assert!(
        text(&nothing)
            .contains("No MCPs match Try another search or clear the filters. Clear filters")
    );
    assert!(nothing.contains("value=\"zzz\""));
    assert!(!nothing.contains("<table"));

    // A filter the page does not know is ignored, not refused.
    let unknown = listed("/mcps?status=broken&transport=npm&page=abc").await;
    assert_eq!(names(&unknown), ["Everything"]);
    assert_eq!(pressed(&unknown, "data-status"), "all");
}

#[tokio::test]
async fn shows_25_mcps_a_page() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    for number in 1..=27 {
        create_mcp(&app, admin.id, |mcp| {
            mcp.name = format!("MCP {number:02}");
            mcp.slug = format!("mcp-{number:02}");
            mcp.enabled = number != 27;
        })
        .await;
    }
    let listed = async |path: &str| page(&app, &admin, path).await.text();

    let range = |page: &str| text(element(page, "data-testid", "mcp-range"));
    let disabled = |page: &str, button: &str| {
        page.contains(&format!(
            "role=\"button\" aria-label=\"{button}\" aria-disabled=\"true\""
        ))
    };

    let first = listed("/mcps").await;
    assert_eq!(registry_rows(&first).len(), 25);
    assert_eq!(
        text(element(&first, "data-testid", "mcp-count")),
        "27 MCPs · 26 enabled"
    );
    assert_eq!(range(&first), "1–25 of 27");
    assert!(disabled(&first, "Previous") && !disabled(&first, "Next"));
    assert!(first.contains("MCP 25") && !first.contains("MCP 26"));

    let second = listed("/mcps?page=2").await;
    assert_eq!(registry_rows(&second).len(), 2);
    assert_eq!(range(&second), "26–27 of 27");
    assert!(!disabled(&second, "Previous") && disabled(&second, "Next"));
    // What a row opens keeps the page it is on.
    assert!(second.contains("/edit?page=2\""));

    // A page past the last one is the last one.
    let beyond = listed("/mcps?page=9").await;
    assert_eq!(range(&beyond), "26–27 of 27");

    // Pages keep the filter.
    let filtered = listed("/mcps?transport=http&page=2").await;
    assert_eq!(range(&filtered), "26–27 of 27");
    assert_eq!(pressed(&filtered, "data-transport"), "http");
    assert!(filtered.contains("/edit?transport=http&amp;page=2\""));
}

// --- the actions of a row ---

#[tokio::test]
async fn switches_an_mcp_on_and_off_from_its_row() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| mcp.name = "Docs".into()).await;
    let toggle = async |fields: &[(&str, &str)]| {
        app.post(&format!("/mcps/{}/toggle", mcp.id))
            .login_as(&admin)
            .csrf()
            .form(fields)
            .send()
            .await
    };

    let off = toggle(&[("enabled", "false")]).await;
    assert_redirect(&off, "/mcps");
    assert_eq!(off.flashed("success"), Some(json!("MCP disabled")));
    assert!(!find_mcp(&app, mcp.id).await.enabled);
    // The edit dialog does not open for it.
    assert_eq!(off.flashed("editingMcpId"), None);

    // A page that still shows the switch on asks for the same state again.
    let again = toggle(&[("enabled", "false")]).await;
    assert_eq!(again.flashed("success"), Some(json!("MCP disabled")));
    assert!(!find_mcp(&app, mcp.id).await.enabled);

    let on = toggle(&[("enabled", "true")]).await;
    assert_eq!(on.flashed("success"), Some(json!("MCP enabled")));
    assert!(find_mcp(&app, mcp.id).await.enabled);

    // Without a state, the MCP is switched over.
    toggle(&[]).await;
    assert!(!find_mcp(&app, mcp.id).await.enabled);

    // The list is given back as it was.
    let back = app
        .post(&format!("/mcps/{}/toggle", mcp.id))
        .login_as(&admin)
        .csrf()
        .header("host", "localhost:3333")
        .header("referer", "http://localhost:3333/mcps?status=ready&page=2")
        .form(&[("enabled", "true")])
        .send()
        .await;
    assert_eq!(back.location(), Some("/mcps?status=ready&page=2"));
    // Nothing else of the MCP changed.
    let saved = find_mcp(&app, mcp.id).await;
    assert_eq!(saved.status, McpStatus::Ready);
    assert_eq!(saved.http_url.as_deref(), Some("http://127.0.0.1:9999/mcp"));

    let missing = app
        .post("/mcps/999/toggle")
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_redirect(&missing, "/mcps");
    assert_eq!(missing.flashed("error"), Some(json!("MCP not found")));
}

#[tokio::test]
async fn an_id_that_is_not_a_number_is_answered_like_a_missing_record() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    for (method, path) in [
        ("delete", "/mcps/abc"),
        ("post", "/mcps/1.5/probe"),
        ("put", "/mcps/-3"),
        ("post", "/mcps/12abc/update"),
        ("post", "/mcps/0/toggle"),
        ("get", "/mcps/abc"),
        ("get", "/mcps/abc/edit"),
        ("get", "/mcps/abc/oauth/start"),
    ] {
        let request = match method {
            "delete" => app.delete(path),
            "put" => app.put(path).form(&http_form(&[])),
            "post" => app.post(path),
            _ => app.get(path),
        };
        let response = request.login_as(&admin).csrf().send().await;
        assert_redirect(&response, "/mcps");
        assert_eq!(
            response.flashed("error"),
            Some(json!("MCP not found")),
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn a_record_is_still_found_by_its_id() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |_| {}).await;

    let response = app
        .delete(&format!("/mcps/{}", mcp.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;

    assert_redirect(&response, "/mcps");
    assert_eq!(response.flashed("success"), Some(json!("MCP deleted")));
    assert!(Mcp::find(&*app.core.db, mcp.id).await.unwrap().is_none());
}

#[tokio::test]
async fn tests_a_connection_and_says_what_it_found() {
    let (app, calls) = app_answering(|call| {
        if call.hostname() == "down.example" {
            return status(503).body("upstream <unavailable>");
        }
        mcp_answer(call, &json!([]))
    })
    .await;
    let admin = create_admin(&app).await;
    let ready = create_mcp(&app, admin.id, |mcp| {
        mcp.http_url = Some("https://up.example/mcp".into());
        mcp.status = McpStatus::Draft;
    })
    .await;
    let down = create_mcp(&app, admin.id, |mcp| {
        mcp.http_url = Some("https://down.example/mcp".into());
    })
    .await;
    let probe = async |id: i64, fields: &[(&str, &str)]| {
        app.post(&format!("/mcps/{id}/probe"))
            .login_as(&admin)
            .csrf()
            .form(fields)
            .send()
            .await
    };

    // From the edit dialog, which opens again on the result.
    let ok = probe(ready.id, &[]).await;
    assert_redirect(&ok, "/mcps");
    assert_eq!(ok.flashed("success"), Some(json!("Connection OK")));
    assert_eq!(ok.flashed("editingMcpId"), Some(json!(ready.id)));
    assert_eq!(find_mcp(&app, ready.id).await.status, McpStatus::Ready);
    assert!(
        calls
            .all()
            .iter()
            .all(|call| call.hostname() == "up.example")
    );

    let failed = probe(down.id, &[]).await;
    assert_redirect(&failed, "/mcps");
    let saved = find_mcp(&app, down.id).await;
    assert_eq!(saved.status, McpStatus::Error);
    assert_eq!(failed.flashed("error"), Some(json!(saved.last_error)));
    assert_eq!(failed.flashed("success"), None);
    assert_eq!(failed.flashed("editingMcpId"), Some(json!(down.id)));

    // From a row of the list, the result is read in the list.
    let from_list = probe(ready.id, &[("from", "list")]).await;
    assert_redirect(&from_list, "/mcps");
    assert_eq!(from_list.flashed("success"), Some(json!("Connection OK")));
    assert_eq!(from_list.flashed("editingMcpId"), None);

    // The page script is told where to go instead of being redirected.
    let scripted = from_script(app.post(&format!("/mcps/{}/probe", ready.id)))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(scripted.status, StatusCode::NO_CONTENT);
    assert_eq!(scripted.header("x-location"), Some("/mcps"));
    assert_eq!(scripted.flashed("editingMcpId"), Some(json!(ready.id)));
}

// --- the pages whose address means a dialog is open ---

#[tokio::test]
async fn answers_the_address_of_an_mcp_by_opening_its_dialog() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| mcp.name = "Docs".into()).await;

    // `GET /mcps/{id}` answers as the Node app did.
    let shown = app
        .get(&format!("/mcps/{}", mcp.id))
        .login_as(&admin)
        .send()
        .await;
    assert_redirect(&shown, "/mcps");
    assert_eq!(shown.flashed("editingMcpId"), Some(json!(mcp.id)));
    assert_eq!(shown.flashed("error"), None);

    let missing = app.get("/mcps/999").login_as(&admin).send().await;
    assert_redirect(&missing, "/mcps");
    assert_eq!(missing.flashed("error"), Some(json!("MCP not found")));
    assert_eq!(missing.flashed("editingMcpId"), None);

    // The registry then sends the browser on to the form of that MCP.
    let opened = reopened(
        &app,
        app.get("/mcps").login_as(&admin).session(shown.session()),
    )
    .await
    .text();
    assert!(is_live(&opened));
    assert!(
        element(&opened, "data-section", "mcp-form")
            .contains(&format!("data-editing=\"{}\"", mcp.id))
    );
    assert!(text(&opened).contains("Edit Docs"));

    // Without it, the registry is the live screen, and no form.
    let closed = page(&app, &admin, "/mcps").await.text();
    assert!(is_live(&closed));
    assert!(!closed.contains("data-section=\"mcp-form\""));

    // A flashed id that is not one the server wrote opens nothing.
    for forged in [json!("7"), json!(1.5), json!({ "id": mcp.id }), json!(999)] {
        let mut session = serde_json::Map::new();
        session.insert("__flash__".into(), json!({ "editingMcpId": forged }));
        let page = app
            .get("/mcps")
            .login_as(&admin)
            .session(session)
            .send()
            .await;
        assert_eq!(page.status, StatusCode::OK, "{forged}");
        assert!(is_live(&page.text()), "{forged}");
    }
}

#[tokio::test]
async fn opens_the_edit_dialog_at_its_own_address() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Docs".into();
        mcp.slug = "docs".into();
        mcp.description = Some("Search the docs".into());
        mcp.http_url = Some("https://docs.example/mcp".into());
    })
    .await;
    create_mcp(&app, admin.id, |mcp| mcp.name = "Other".into()).await;
    let path = format!("/mcps/{}/edit", mcp.id);

    // A screen of its own, drawn on the server, that keeps the list behind it.
    let full = page(&app, &admin, &format!("{path}?transport=http"))
        .await
        .text();
    assert!(is_live(&full));
    assert!(!text(&full).contains("Other"));
    let header = text(element(&full, "data-page-header", ""));
    assert!(header.contains("Edit Docs"), "{header}");
    assert!(header.ends_with("docs"), "{header}");
    assert!(element(&full, "data-action", "cancel").contains("href=\"/mcps?transport=http\""));
    assert_eq!(value_of(&full, "Name"), "Docs");
    assert_eq!(value_of(&full, "Description"), "Search the docs");
    assert_eq!(chosen(&full, "transport"), "http");
    assert_eq!(value_of(&full, "HTTP URL"), "https://docs.example/mcp");
    assert_eq!(chosen(&full, "authType"), "auto");
    assert!(switched_on(&full, "enabled"));
    assert!(section_text(&full, "mcp-actions").ends_with("Ready"));
    // What the screen does besides saving it.
    assert!(action(&full, "probe").is_some());
    assert!(action(&full, "delete").is_some());
    assert_eq!(text(action(&full, "save").unwrap()), "Save changes");
    assert!(full.contains(&format!("href=\"/mcps/{}/tools\"", mcp.id)));
    // Nothing went wrong, nothing to connect: no banner.
    assert_eq!(banners(&full), Vec::<(String, String)>::new());

    // An MCP that is gone, or of another team, sends the browser back to
    // the registry, which says so.
    let gone = app.get("/mcps/999/edit").login_as(&admin).send().await;
    assert_redirect(&gone, "/mcps");
    assert_eq!(gone.flashed("error"), Some(json!("MCP not found")));
    let gone = app
        .get("/mcps/999/edit?transport=http")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(gone.location(), Some("/mcps?transport=http"));
}

#[tokio::test]
async fn opens_on_the_last_error_and_says_it_once() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Broken".into();
        mcp.status = McpStatus::Error;
        mcp.last_error = Some("HTTP 503 from upstream".into());
    })
    .await;

    let mut session = serde_json::Map::new();
    session.insert(
        "__flash__".into(),
        json!({ "editingMcpId": mcp.id, "error": "HTTP 503 from upstream" }),
    );
    let page = reopened(&app, app.get("/mcps").login_as(&admin).session(session))
        .await
        .text();

    assert_eq!(
        banners(&page),
        vec![(
            "critical".to_string(),
            "Last connection error HTTP 503 from upstream".to_string()
        )]
    );
    assert!(element(&page, "data-section", "last-error").contains("role=\"alert\""));
    assert!(section_text(&page, "mcp-actions").ends_with("Error"));
    // The banner says it: no toast repeats it.
    assert!(!toasts(&page).contains("HTTP 503 from upstream"));

    // Another message is still shown.
    let mut session = serde_json::Map::new();
    session.insert(
        "__flash__".into(),
        json!({ "editingMcpId": mcp.id, "error": "Update failed" }),
    );
    let page = reopened(&app, app.get("/mcps").login_as(&admin).session(session))
        .await
        .text();
    assert!(toasts(&page).contains("Update failed"));
}

// --- the gallery of templates (tests/browser/mcp_template_gallery.spec.ts) ---

/// The templates the gallery shows, by their id.
fn template_cards(page: &str) -> Vec<String> {
    mymcps_web::testing::screens::all(page, "data-template")
        .into_iter()
        .map(|(id, _)| id)
        .collect()
}

#[tokio::test]
async fn offers_the_templates_of_the_gallery() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let page = page(&app, &admin, "/mcps/new").await.text();
    assert!(is_live(&page));
    let gallery = element(&page, "data-section", "add-mcp");
    assert!(text(gallery).contains("Start from a trusted template or configure your own server"));
    // The gallery opens on its first tab: Popular.
    assert_eq!(
        template_cards(&page),
        [
            "notion",
            "shopify-dev",
            "github",
            "linear",
            "atlassian-rovo",
            "postman",
            "sentry",
            "microsoft-learn",
            "strava",
            "icloud-mail",
            "google-ads",
            "gmail",
        ]
    );
    assert_eq!(
        text(element(&page, "data-testid", "template-count")),
        "12 templates"
    );
    for (id, name) in [
        ("notion", "Notion"),
        ("shopify-dev", "Shopify Dev"),
        ("atlassian-rovo", "Atlassian Rovo"),
        ("github", "GitHub"),
        ("postman", "Postman"),
        ("microsoft-learn", "Microsoft Learn"),
        ("google-ads", "Google Ads"),
        ("gmail", "Gmail"),
    ] {
        let card = element(&page, "data-template", id);
        assert!(text(card).starts_with(name), "{name}");
    }

    // Every category is a tab, Marketing included.
    let tabs = element(&page, "data-section", "template-tabs");
    for (value, label) in [
        ("popular", "Popular"),
        ("all", "All"),
        ("productivity", "Productivity"),
        ("development", "Development"),
        ("commerce", "Commerce"),
        ("marketing", "Marketing"),
        ("infrastructure", "Infrastructure"),
        ("health", "Health & fitness"),
    ] {
        let tab = element(tabs, "data-tab", value);
        assert!(
            tab.contains(&format!("aria-selected=\"{}\"", value == "popular")),
            "{value}"
        );
        assert_eq!(text(tab), label);
    }

    // A card says what the template is, and says so when it is popular.
    let shopify = text(element(&page, "data-template", "shopify-dev"));
    assert!(shopify.starts_with("Shopify Dev Commerce"), "{shopify}");
    assert!(shopify.ends_with("Set up Shopify Dev Popular"), "{shopify}");
    assert!(!shopify.contains("Built-in"));
    // A built-in MCP says so in its header.
    for (id, header) in [
        ("strava", "Strava Health & fitness Built-in"),
        ("icloud-mail", "iCloud Mail Productivity Built-in"),
        ("google-ads", "Google Ads Marketing Built-in"),
        ("gmail", "Gmail Productivity Built-in"),
    ] {
        let card = text(element(&page, "data-template", id));
        assert!(card.starts_with(header), "{card}");
        assert!(card.ends_with("Popular"), "{card}");
    }
    // Every built-in MCP but Search Console is popular, on the first tab.
    assert_eq!(text(gallery).matches("Built-in").count(), 4);
    assert_eq!(text(gallery).matches("Popular").count(), 12 + 1);

    assert!(action(&page, "custom-mcp").is_some());
    // A template that does not exist is the gallery again.
    let unknown = page_of(&app, &admin, "/mcps/new?template=nope").await;
    assert!(unknown.contains("data-section=\"add-mcp\""));
    assert!(!unknown.contains("data-section=\"mcp-form\""));
}

async fn page_of(app: &TestApp, user: &mymcps_core::models::User, path: &str) -> String {
    page(app, user, path).await.text()
}

#[tokio::test]
async fn prefills_the_setup_form_of_a_template() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let shopify = page_of(&app, &admin, "/mcps/new?template=shopify-dev").await;
    assert!(shopify.contains("data-section=\"new-mcp\""));
    // The form replaces the gallery on the same screen.
    assert!(!shopify.contains("data-section=\"gallery\""));
    let header = text(element(&shopify, "data-page-header", ""));
    assert!(header.starts_with("Set up Shopify Dev"), "{header}");
    assert!(header.contains("Review the prefilled settings, then add this MCP"));
    assert!(element(&shopify, "data-section", "mcp-form").contains("data-editing=\"new\""));
    assert_eq!(value_of(&shopify, "Name"), "Shopify Dev");
    assert_eq!(value_of(&shopify, "npm package"), "@shopify/dev-mcp");
    assert_eq!(value_of(&shopify, "Version"), "latest");
    assert_eq!(chosen(&shopify, "transport"), "npm");
    // The fields of the other transport are not drawn.
    assert!(!has_field(&shopify, "httpUrl"));
    assert!(has_field(&shopify, "npmPackage"));
    assert!(element(&shopify, "data-action", "back-to-templates").contains("href=\"/mcps/new\""));
    assert_eq!(text(action(&shopify, "save").unwrap()), "Add MCP");

    let atlassian = page_of(&app, &admin, "/mcps/new?template=atlassian-rovo").await;
    assert_eq!(
        value_of(&atlassian, "HTTP URL"),
        "https://mcp.atlassian.com/v1/mcp/authv2"
    );
    assert!(!has_field(&atlassian, "npmPackage"));

    let mongodb = page_of(&app, &admin, "/mcps/new?template=mongodb").await;
    assert_eq!(value_of(&mongodb, "npm package"), "mongodb-mcp-server");
    assert_eq!(value_of(&mongodb, "Extra args"), "--readOnly");
    let row = element(&mongodb, "data-env-row", "0");
    assert_eq!(value_of(row, "Name"), "MDB_MCP_CONNECTION_STRING");
    // Its value is the admin's to enter.
    assert_eq!(value_of(row, "Value"), "");
    assert_eq!(input_type(row, "Value"), "password");

    let context7 = page_of(&app, &admin, "/mcps/new?template=context7").await;
    assert_eq!(chosen(&context7, "authType"), "bearer");
    assert!(has_field(&context7, "authBearer"));

    // A custom MCP starts from nothing: HTTP, Auto, enabled, the name to type.
    let custom = page_of(&app, &admin, "/mcps/new?template=custom&status=error").await;
    let header = text(element(&custom, "data-page-header", ""));
    assert!(header.starts_with("Set up a custom MCP"), "{header}");
    assert!(header.contains("Register an HTTP or npm upstream server"));
    assert_eq!(value_of(&custom, "Name"), "");
    assert_eq!(chosen(&custom, "transport"), "http");
    assert_eq!(chosen(&custom, "authType"), "auto");
    assert!(switched_on(&custom, "enabled"));
    assert!(!custom.contains("data-env-row"));
    assert_eq!(banners(&custom), Vec::<(String, String)>::new());
    // The list behind the form stays as it was.
    assert!(element(&custom, "data-action", "cancel").contains("href=\"/mcps?status=error\""));
    assert!(
        element(&custom, "data-action", "back-to-templates")
            .contains("href=\"/mcps/new?status=error\"")
    );
}

// --- creating, editing and deleting ---

#[tokio::test]
async fn creates_an_http_mcp_and_tests_it() {
    let (app, calls) = app_with_mcp_servers().await;
    let admin = create_admin(&app).await;

    let response = app
        .post("/mcps")
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[
            ("name", "  My Docs!  "),
            ("description", "Search the docs"),
            ("httpUrl", "HTTPS://Docs.Example/mcp?tenant=one"),
            ("authType", "bearer"),
            ("authBearer", "docs-token"),
        ]))
        .send()
        .await;

    assert_redirect(&response, "/mcps");
    assert_eq!(response.flashed("success"), Some(json!("MCP created")));
    assert_eq!(response.flashed("editingMcpId"), None);
    let mcp = mcp_by_slug(&app, "my-docs").await.unwrap();
    assert_eq!(mcp.name, "My Docs!");
    assert_eq!(mcp.description.as_deref(), Some("Search the docs"));
    assert_eq!(mcp.transport, McpTransport::Http);
    // The URL is saved in its canonical form.
    assert_eq!(
        mcp.http_url.as_deref(),
        Some("https://docs.example/mcp?tenant=one")
    );
    assert_eq!(mcp.auth_type, McpAuthType::Bearer);
    assert_ne!(mcp.auth_bearer.as_deref(), Some("docs-token"));
    assert_eq!(
        decrypt(&app, &mcp.auth_bearer).as_deref(),
        Some("docs-token")
    );
    assert!(mcp.enabled);
    assert_eq!(mcp.created_by, admin.id);
    assert_eq!(mcp.status, McpStatus::Ready);
    assert_eq!(mcp.last_error, None);
    assert_eq!(mcp.npm_package, None);
    assert_eq!(mcp.npm_env, None);
    // It was tested with the token it was given.
    assert!(!calls.is_empty());
    for call in calls.all() {
        assert_eq!(call.url, "https://docs.example/mcp?tenant=one");
        assert_eq!(
            call.header("authorization").as_deref(),
            Some("Bearer docs-token")
        );
    }

    // A second MCP of the same name gets a slug of its own.
    app.post("/mcps")
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[("name", "My docs"), ("enabled", "")]))
        .send()
        .await;
    let second = mcp_by_slug(&app, "my-docs-2").await.unwrap();
    assert!(!second.enabled);
    assert_eq!(second.auth_bearer, None);
    assert_eq!(count_mcps(&app).await, 2);
}

#[tokio::test]
async fn reopens_the_dialog_of_an_mcp_that_wants_oauth() {
    let (app, _calls) = app_answering(|call| {
        if call.hostname() == "mcp.example" {
            return json_status(401, json!({ "error": "invalid_token" }));
        }
        not_found()
    })
    .await;
    let admin = create_admin(&app).await;

    let response = app
        .post("/mcps")
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[
            ("name", "OAuth MCP"),
            ("httpUrl", "https://mcp.example/mcp"),
        ]))
        .send()
        .await;

    assert_redirect(&response, "/mcps");
    assert_eq!(response.flashed("success"), Some(json!("MCP created")));
    let mcp = mcp_by_slug(&app, "oauth-mcp").await.unwrap();
    assert_eq!(mcp.status, McpStatus::Draft);
    assert!(mcp.oauth_required);
    assert_eq!(
        mcp.last_error.as_deref(),
        Some("OAuth authorization required")
    );
    // Something is left to do: the dialog opens again.
    assert_eq!(response.flashed("editingMcpId"), Some(json!(mcp.id)));

    let page = reopened(
        &app,
        app.get("/mcps")
            .login_as(&admin)
            .session(response.session()),
    )
    .await
    .text();
    assert!(toasts(&page).contains("MCP created"));
    assert_eq!(
        banners(&page),
        vec![(
            "warning".to_string(),
            "Authorization required This MCP requires OAuth. Connect your account to finish setup. Connect"
                .to_string()
        )]
    );
    let connect = element(&page, "data-section", "authorization");
    assert!(connect.contains(&format!("href=\"/mcps/{}/oauth/start\"", mcp.id)));
    assert_eq!(text(element(connect, "data-action", "connect")), "Connect");
    assert!(section_text(&page, "mcp-actions").ends_with("Draft"));
    // The registry says it waits for it.
    let registry = page_of(&app, &admin, "/mcps").await;
    assert!(registry_rows(&registry)[0].1.contains("Draft"));
}

/// A server that lists its tools to anyone, and publishes the provider that
/// signs people in to it.
async fn app_with_an_open_listing() -> TestApp {
    app_answering(|call| {
        if call
            .path()
            .starts_with("/.well-known/oauth-protected-resource")
        {
            return json_status(
                200,
                json!({
                    "resource": "https://gmail.example/mcp",
                    "authorization_servers": ["https://auth.example"],
                }),
            );
        }
        match call.json()["method"].as_str() {
            Some("tools/call") => json_status(401, json!({ "error": "invalid_token" })),
            _ => mcp_answer(call, &json!([])),
        }
    })
    .await
    .0
}

#[tokio::test]
async fn connects_an_mcp_that_lists_its_tools_without_an_account() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;

    let response = app
        .post("/mcps")
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[
            ("name", "Gmail"),
            ("httpUrl", "https://gmail.example/mcp"),
        ]))
        .send()
        .await;
    let mut mcp = mcp_by_slug(&app, "gmail").await.unwrap();
    assert_eq!(mcp.status, McpStatus::Ready);
    assert!(!mcp.oauth_required);
    // The dialog opens on what it offers.
    assert_eq!(response.flashed("editingMcpId"), Some(json!(mcp.id)));
    let connect = format!("href=\"/mcps/{}/oauth/start\"", mcp.id);
    let shown = page(&app, &admin, &format!("/mcps/{}/edit", mcp.id))
        .await
        .text();
    assert_eq!(
        banners(&shown),
        vec![(
            "info".to_string(),
            "Account may be needed This server lists its tools without an account, but may refuse calls until you connect one. Connect"
                .to_string()
        )]
    );
    assert!(element(&shown, "data-section", "connect").contains(&connect));
    let tested = app
        .post(&format!("/mcps/{}/probe", mcp.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(
        tested.flashed("success"),
        Some(json!(
            "Connection OK. Connect an account if tools are refused."
        ))
    );

    // A call is refused: the MCP needs its sign-in, and a test says so.
    app.state
        .upstream
        .call_tool(&mut mcp, "list_labels", None)
        .await
        .unwrap_err();
    let tested = app
        .post(&format!("/mcps/{}/probe", mcp.id))
        .login_as(&admin)
        .csrf()
        .send()
        .await;
    assert_eq!(
        tested.flashed("error"),
        Some(json!("OAuth authorization required"))
    );
    let shown = page(&app, &admin, &format!("/mcps/{}/edit", mcp.id))
        .await
        .text();
    assert!(section_text(&shown, "authorization").starts_with("Authorization required"));
    assert!(element(&shown, "data-section", "authorization").contains(&connect));

    // Another address is another server.
    app.put(&format!("/mcps/{}", mcp.id))
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[
            ("name", "Gmail"),
            ("httpUrl", "https://plain.example/mcp"),
        ]))
        .send()
        .await;
    let moved = find_mcp(&app, mcp.id).await;
    assert_eq!(moved.oauth_support, None);
    assert_eq!(moved.status, McpStatus::Ready);
}

#[tokio::test]
async fn saves_the_oauth_client_entered_for_an_http_mcp() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Gmail".into();
        mcp.http_url = Some("https://gmail.example/mcp".into());
        mcp.oauth_support = Some(McpOauthSupport::Challenged);
        mcp.mark_awaiting_sign_in();
    })
    .await;
    let save = async |fields: &[(&str, &str)]| {
        let mut form = http_form(&[("name", "Gmail"), ("httpUrl", "https://gmail.example/mcp")]);
        form.extend_from_slice(fields);
        app.put(&format!("/mcps/{}", mcp.id))
            .login_as(&admin)
            .csrf()
            .form(&form)
            .send()
            .await;
        find_mcp(&app, mcp.id).await
    };
    let sign_in = async || {
        let mut signed_in = find_mcp(&app, mcp.id).await;
        signed_in.oauth_access_token = app.core.encrypt_secret(Some("token"));
        signed_in.oauth_redirect_uri = Some("https://old.example/cb".into());
        signed_in.save(&*app.core.db).await.unwrap();
    };

    let saved = save(&[
        ("oauthClientId", "client-1"),
        ("oauthClientSecret", "secret-1"),
        ("oauthScopes", "gmail.readonly gmail.compose"),
    ])
    .await;
    assert_eq!(saved.oauth_client_id.as_deref(), Some("client-1"));
    assert_eq!(
        decrypt(&app, &saved.oauth_client_secret).as_deref(),
        Some("secret-1")
    );
    assert_eq!(
        saved.oauth_requested_scopes.as_deref(),
        Some("gmail.readonly gmail.compose")
    );
    // What a call showed is not undone by entering the client.
    assert!(saved.oauth_required);

    // The form shows the client and never the secret.
    let shown = page(&app, &admin, &format!("/mcps/{}/edit", mcp.id))
        .await
        .text();
    assert_eq!(value_of(&shown, "Client ID"), "client-1");
    assert_eq!(value_of(&shown, "Scopes"), "gmail.readonly gmail.compose");
    assert!(
        text(element(&shown, "data-section", "oauth-client"))
            .contains("Redirect URI http://localhost:3333/mcps/oauth/callback")
    );
    assert_eq!(value_of(&shown, "Client secret"), "");
    assert!(!shown.contains("secret-1"));

    // Saved as it is, or from a form without the fields, everything stays.
    sign_in().await;
    for fields in [
        vec![
            ("oauthClientId", "client-1"),
            ("oauthClientSecret", ""),
            ("oauthScopes", "gmail.readonly gmail.compose"),
        ],
        vec![],
    ] {
        let kept = save(&fields).await;
        assert!(kept.oauth_access_token.is_some());
        assert_eq!(kept.oauth_client_secret, saved.oauth_client_secret);
        assert_eq!(kept.oauth_requested_scopes, saved.oauth_requested_scopes);
    }
    // The same client entered again is for the redirect URI there is now.
    let again = save(&[
        ("oauthClientId", "client-1"),
        ("oauthClientSecret", "secret-1"),
    ])
    .await;
    assert!(again.oauth_access_token.is_some());
    assert_eq!(again.oauth_redirect_uri, None);

    // Another client has neither the account nor the secret of the first.
    let other = save(&[("oauthClientId", "client-2"), ("oauthClientSecret", "")]).await;
    assert_eq!(other.oauth_client_id.as_deref(), Some("client-2"));
    assert_eq!(other.oauth_client_secret, None);
    assert_eq!(other.oauth_access_token, None);
    assert_ne!(other.oauth_generation, again.oauth_generation);
    assert_eq!(other.oauth_requested_scopes, saved.oauth_requested_scopes);

    // A secret without its client is refused, and so are scopes that are none.
    for (fields, message) in [
        (
            [("oauthClientId", ""), ("oauthClientSecret", "secret-3")],
            "Enter the Client ID this secret belongs to",
        ),
        (
            [("oauthClientId", "client-2"), ("oauthScopes", "a \"b\"")],
            "Enter scopes separated by spaces",
        ),
    ] {
        let mut form = http_form(&[("httpUrl", "https://gmail.example/mcp")]);
        form.extend_from_slice(&fields);
        let refused = from_script(app.put(&format!("/mcps/{}", mcp.id)))
            .login_as(&admin)
            .csrf()
            .form(&form)
            .send()
            .await;
        assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
        let said = refused.json();
        assert_eq!(said["message"], json!(message), "{said}");
        // What was typed as a secret is never sent back.
        assert!(!refused.text().contains("secret-3"));
    }

    // At another address, what the form still shows is not entered anew.
    let moved = app
        .put(&format!("/mcps/{}", mcp.id))
        .login_as(&admin)
        .csrf()
        .form(&{
            let mut form = http_form(&[("httpUrl", "https://plain.example/mcp")]);
            form.push(("oauthClientId", "client-2"));
            form
        })
        .send()
        .await;
    assert_redirect(&moved, "/mcps");
    assert_eq!(find_mcp(&app, mcp.id).await.oauth_client_id, None);
}

#[tokio::test]
async fn blanks_the_client_that_was_entered_and_keeps_the_one_that_was_registered() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    for (method, kept) in [(None, false), (Some("none"), true)] {
        let mcp = create_mcp(&app, admin.id, |mcp| {
            mcp.http_url = Some("https://gmail.example/mcp".into());
            mcp.oauth_client_id = Some("client".into());
            mcp.oauth_client_auth_method = method.map(str::to_string);
            mcp.oauth_access_token = app.core.encrypt_secret(Some("token"));
        })
        .await;
        let mut form = http_form(&[("httpUrl", "https://gmail.example/mcp")]);
        form.extend_from_slice(&[("oauthClientId", ""), ("oauthClientSecret", "")]);
        app.put(&format!("/mcps/{}", mcp.id))
            .login_as(&admin)
            .csrf()
            .form(&form)
            .send()
            .await;
        let saved = find_mcp(&app, mcp.id).await;
        assert_eq!(saved.oauth_client_id.is_some(), kept, "{method:?}");
        assert_eq!(saved.oauth_access_token.is_some(), kept, "{method:?}");
    }
}

/// The edit screen of an MCP.
async fn edit_dialog(app: &TestApp, admin: &User, id: i64) -> String {
    page(app, admin, &format!("/mcps/{id}/edit")).await.text()
}

#[tokio::test]
async fn never_sends_a_client_secret_back_when_another_field_is_refused() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.http_url = Some("https://gmail.example/mcp".into());
        mcp.oauth_support = Some(McpOauthSupport::Offered);
    })
    .await;
    let mut form = http_form(&[("httpUrl", "https://gmail.example/mcp")]);
    form.retain(|(name, _)| *name != "name");
    form.extend_from_slice(&[
        ("name", ""),
        ("oauthClientId", "typed-client"),
        ("oauthClientSecret", "typed-secret"),
    ]);
    let refused = from_script(app.put(&format!("/mcps/{}", mcp.id)))
        .login_as(&admin)
        .csrf()
        .form(&form)
        .send()
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused.json(),
        json!({
            "message": "The name field must be defined",
            "errors": { "name": "The name field must be defined" }
        })
    );
    // Nothing that was typed comes back: the screen keeps what it holds.
    assert!(!refused.text().contains("typed-secret"));
    assert!(!refused.text().contains("typed-client"));
    assert!(find_mcp(&app, mcp.id).await.oauth_client_id.is_none());
}

#[tokio::test]
async fn the_dialog_shows_an_oauth_client_where_one_can_be_used() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let dialog = async |adjust: &dyn Fn(&mut Mcp)| {
        let mcp = create_mcp(&app, admin.id, |mcp| {
            mcp.http_url = Some("https://gmail.example/mcp".into());
            adjust(mcp);
        })
        .await;
        edit_dialog(&app, &admin, mcp.id).await
    };
    // The button that opens the section, while it is closed.
    let collapsed = |page: &str| {
        action(page, "custom-oauth-client").is_some_and(|button| {
            button.contains("aria-expanded=\"false\"") && text(button) == "Custom OAuth client"
        }) && !has_field(page, "oauthClientId")
    };

    // Nothing points to OAuth, or the provider takes one client only.
    let plain = dialog(&|_| {}).await;
    assert!(!plain.contains("data-section=\"oauth-client\""));
    let figma = dialog(&|mcp| {
        mcp.http_url = Some("https://mcp.figma.com/mcp".into());
        mcp.oauth_support = Some(McpOauthSupport::Offered);
    })
    .await;
    assert!(!figma.contains("data-section=\"oauth-client\""));
    // Not needed by most providers.
    let offered = dialog(&|mcp| mcp.oauth_support = Some(McpOauthSupport::Offered)).await;
    assert!(collapsed(&offered));
    // Scopes that were granted are not asked for by the person.
    let granted = dialog(&|mcp| {
        mcp.oauth_support = Some(McpOauthSupport::Offered);
        mcp.oauth_scopes = Some("granted".into());
    })
    .await;
    assert!(collapsed(&granted) && !granted.contains("value=\"granted\""));
    let scoped = dialog(&|mcp| mcp.oauth_requested_scopes = Some("asked".into())).await;
    assert!(!collapsed(&scoped));
    assert_eq!(value_of(&scoped, "Scopes"), "asked");
    let section = text(element(&scoped, "data-section", "oauth-client"));
    assert!(
        section.contains("Only for providers without automatic registration or that restrict it, such as Google or Meta Ads. Create an OAuth client there with this redirect URI."),
        "{section}"
    );
    let initial_secret = field_text(&scoped, "oauthClientSecret");
    assert!(
        initial_secret.starts_with("Client Secret Optional"),
        "{initial_secret}"
    );
    assert!(
        initial_secret.contains("Leave blank for public PKCE providers."),
        "{initial_secret}"
    );
    assert!(section.contains(
        "Separate with spaces. Blank requests every listed scope. Applies at the next sign-in."
    ));

    // A saved secret is that of the saved client: kept while the form names
    // that client and that server, and never shown.
    let saved = dialog(&|mcp| {
        mcp.oauth_client_id = Some("client-1".into());
        mcp.oauth_client_secret = app.core.encrypt_secret(Some("secret-1"));
        mcp.oauth_access_token = app.core.encrypt_secret(Some("token"));
    })
    .await;
    assert!(!collapsed(&saved));
    assert!(
        text(element(&saved, "data-section", "oauth-client"))
            .starts_with("Custom OAuth client (Optional)")
    );
    assert_eq!(value_of(&saved, "Client ID"), "client-1");
    let secret = field_text(&saved, "oauthClientSecret");
    assert!(
        secret.starts_with("Client Secret (leave blank to keep) Optional"),
        "{secret}"
    );
    assert!(!secret.contains("Enter the new one"));
    assert!(
        field_text(&saved, "oauthClientId")
            .contains("Changing the Client ID or Client Secret disconnects the account.")
    );
    assert_eq!(input_type(&saved, "Client secret"), "password");
    assert_eq!(value_of(&saved, "Client secret"), "");
    assert!(
        element(&saved, "data-field", "oauthClientSecret")
            .contains("aria-label=\"Show client secret\"")
    );
    assert!(!saved.contains("secret-1"));
}

#[tokio::test]
async fn the_dialog_offers_connect_next_to_the_last_connection_error() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    for (url, pasted) in [
        ("https://gmail.example/mcp", false),
        ("https://mcp.figma.com/mcp", true),
    ] {
        let mcp = create_mcp(&app, admin.id, |mcp| {
            mcp.http_url = Some(url.into());
            mcp.oauth_support = Some(McpOauthSupport::Offered);
            mcp.status = McpStatus::Error;
            mcp.last_error = Some("connect ECONNREFUSED".into());
        })
        .await;
        let dialog = edit_dialog(&app, &admin, mcp.id).await;
        let banner = element(&dialog, "data-section", "last-error");
        assert!(text(banner).starts_with("Last connection error"));
        assert_eq!(text(element(banner, "data-action", "connect")), "Connect");
        // In this tab, or in another one whose address is pasted back.
        let start = format!("href=\"/mcps/{}/oauth/start\"", mcp.id);
        assert_eq!(
            dialog.matches(&start).count(),
            usize::from(!pasted),
            "{url}"
        );
        assert_eq!(
            dialog.contains("data-section=\"oauth-paste\""),
            pasted,
            "{url}"
        );
    }
}

#[tokio::test]
async fn reopens_the_dialog_once_an_oauth_client_was_entered() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Gmail".into();
        mcp.http_url = Some("https://gmail.example/mcp".into());
        mcp.oauth_support = Some(McpOauthSupport::Offered);
    })
    .await;
    for (fields, reopens) in [
        (vec![], false),
        (
            vec![("oauthClientId", "client"), ("oauthClientSecret", "secret")],
            true,
        ),
        (
            vec![("oauthClientId", "client"), ("oauthClientSecret", "")],
            false,
        ),
        (
            vec![("oauthClientId", "client"), ("oauthClientSecret", "other")],
            true,
        ),
        (vec![("oauthClientId", "")], true),
    ] {
        let mut form = http_form(&[("name", "Gmail"), ("httpUrl", "https://gmail.example/mcp")]);
        form.extend_from_slice(&fields);
        let response = app
            .put(&format!("/mcps/{}", mcp.id))
            .login_as(&admin)
            .csrf()
            .form(&form)
            .send()
            .await;
        assert_eq!(
            response.flashed("editingMcpId"),
            reopens.then(|| json!(mcp.id)),
            "{fields:?}"
        );
    }
}

/// A saved OAuth client of a team, with the secret "saved-secret".
async fn save_credential(app: &TestApp, admin: &User, team_id: i64) -> ProviderCredential {
    let mut credential = ProviderCredential {
        team_id,
        provider: "google".into(),
        name: "Workspace".into(),
        client_id: "saved-client".into(),
        client_secret: encrypt(app, "saved-secret").unwrap(),
        created_by: admin.id,
        ..Default::default()
    };
    credential.insert(&*app.core.db).await.unwrap();
    credential
}

/// An MCP that offers a sign-in, not linked to a saved OAuth client.
async fn gmail_mcp(app: &TestApp, admin: &User) -> Mcp {
    create_mcp(app, admin.id, |mcp| {
        mcp.name = "Gmail".into();
        mcp.http_url = Some("https://gmail.example/mcp".into());
        mcp.oauth_support = Some(McpOauthSupport::Offered);
        mcp.oauth_redirect_uri = Some("https://old.example/cb".into());
    })
    .await
}

async fn save_gmail(app: &TestApp, admin: &User, id: i64, fields: &[(&str, &str)]) -> TestResponse {
    let mut form = http_form(&[("name", "Gmail"), ("httpUrl", "https://gmail.example/mcp")]);
    for (name, value) in fields {
        form.retain(|(existing, _)| existing != name);
        form.push((name, value));
    }
    from_script(app.put(&format!("/mcps/{id}")))
        .login_as(admin)
        .csrf()
        .form(&form)
        .send()
        .await
}

async fn sign_in_gmail(app: &TestApp, id: i64) {
    let mut mcp = find_mcp(app, id).await;
    mcp.oauth_access_token = encrypt(app, "token");
    mcp.save(&*app.core.db).await.unwrap();
}

#[tokio::test]
async fn an_http_mcp_uses_a_saved_oauth_client() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = gmail_mcp(&app, &admin).await;
    // Nothing to select yet.
    let dialog = edit_dialog(&app, &admin, mcp.id).await;
    assert!(!has_field(&dialog, "httpCredentialId"));

    let credential = save_credential(&app, &admin, mcp.team_id).await;
    let id = credential.id.to_string();
    // Offered once the section is opened, which it is not yet.
    let dialog = edit_dialog(&app, &admin, mcp.id).await;
    assert!(action(&dialog, "custom-oauth-client").is_some());
    assert!(!has_field(&dialog, "httpCredentialId"));

    let chosen = [("httpCredentialId", id.as_str()), ("oauthScopes", "read")];
    let response = save_gmail(&app, &admin, mcp.id, &chosen).await;
    assert_eq!(response.flashed("editingMcpId"), Some(json!(mcp.id)));
    let saved = find_mcp(&app, mcp.id).await;
    assert_eq!(saved.provider_credential_id, Some(credential.id));
    assert_eq!(saved.oauth_client_id.as_deref(), Some("saved-client"));
    assert_eq!(
        decrypt(&app, &saved.oauth_client_secret).as_deref(),
        Some("saved-secret")
    );
    assert_eq!(saved.oauth_redirect_uri, None);
    assert_eq!(saved.oauth_requested_scopes.as_deref(), Some("read"));
    // It was never refused for want of an account.
    assert_eq!(saved.status, McpStatus::Ready);
    assert!(!saved.oauth_required);

    let dialog = edit_dialog(&app, &admin, mcp.id).await;
    assert!(action(&dialog, "custom-oauth-client").is_none());
    assert!(field_text(&dialog, "httpCredentialId").starts_with("OAuth client Workspace (Google)"));
    assert!(dialog.contains("aria-label=\"OAuth client: Workspace (Google)\""));
    // The fields of a client entered by hand are not drawn.
    assert!(!has_field(&dialog, "oauthClientId"));
    assert!(!has_field(&dialog, "oauthClientSecret"));
    assert!(has_field(&dialog, "oauthScopes"));
    assert!(dialog.contains(&format!("href=\"/mcps/{}/oauth/start\"", mcp.id)));
    // The client is not the one of the manual fields.
    assert!(!dialog.contains("saved-secret") && !dialog.contains("saved-client"));
    assert!(!dialog.contains("leave blank to keep"));

    // Saved as it is, or without the field, it stays connected.
    sign_in_gmail(&app, mcp.id).await;
    for fields in [&chosen[..], &[]] {
        let response = save_gmail(&app, &admin, mcp.id, fields).await;
        assert_eq!(response.flashed("editingMcpId"), None);
        let kept = find_mcp(&app, mcp.id).await;
        assert_eq!(kept.provider_credential_id, Some(credential.id));
        assert!(kept.oauth_access_token.is_some());
    }

    // It is only for a sign-in with OAuth.
    save_gmail(
        &app,
        &admin,
        mcp.id,
        &[
            ("authType", "bearer"),
            ("authBearer", "token"),
            ("httpCredentialId", &id),
        ],
    )
    .await;
    let bearer = find_mcp(&app, mcp.id).await;
    assert_eq!(bearer.auth_type, McpAuthType::Bearer);
    assert_eq!(bearer.provider_credential_id, None);
    assert_eq!(bearer.oauth_client_secret, None);
}

#[tokio::test]
async fn a_saved_oauth_client_is_not_kept_for_another_server() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = gmail_mcp(&app, &admin).await;
    let id = save_credential(&app, &admin, mcp.team_id)
        .await
        .id
        .to_string();
    // Neither left out nor sent back by the form, with or without a client ID.
    let moves: [&[(&str, &str)]; 3] = [
        &[],
        &[("httpCredentialId", &id)],
        &[
            ("httpCredentialId", &id),
            ("oauthClientId", ""),
            ("oauthClientSecret", ""),
        ],
    ];
    for resent in moves {
        save_gmail(&app, &admin, mcp.id, &[("httpCredentialId", &id)]).await;
        sign_in_gmail(&app, mcp.id).await;
        let mut fields = vec![("httpUrl", "https://plain.example/mcp")];
        fields.extend_from_slice(resent);
        save_gmail(&app, &admin, mcp.id, &fields).await;
        let moved = find_mcp(&app, mcp.id).await;
        assert_eq!(moved.http_url.as_deref(), Some("https://plain.example/mcp"));
        assert_eq!(moved.provider_credential_id, None, "{resent:?}");
        assert_eq!(moved.oauth_client_id, None);
        assert_eq!(moved.oauth_client_secret, None);
        assert_eq!(moved.oauth_access_token, None);
        // Back to where it was.
        save_gmail(&app, &admin, mcp.id, &[]).await;
    }
}

#[tokio::test]
async fn a_saved_oauth_client_changed_while_an_mcp_is_linked_leaves_no_stale_copy() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = gmail_mcp(&app, &admin).await;
    let mut credential = save_credential(&app, &admin, mcp.team_id).await;
    // Assigned with the client as it was, saved after it changed.
    let mut linked = find_mcp(&app, mcp.id).await;
    credential.copy_to(&mut linked, &app.core.encryption);
    credential.client_secret = encrypt(&app, "new-secret").unwrap();
    let change = credential
        .save_to_mcps(&app.core.db, &app.core.encryption)
        .await
        .unwrap();
    assert_eq!((change.signed_out, change.updated), (0, 0));
    assert!(
        ProviderCredential::save_mcp(&app.core.db, &app.core.encryption, &mut linked)
            .await
            .unwrap()
    );
    let saved = find_mcp(&app, mcp.id).await;
    assert_eq!(saved.provider_credential_id, Some(credential.id));
    assert_eq!(
        decrypt(&app, &saved.oauth_client_secret).as_deref(),
        Some("new-secret")
    );

    // Deleted meanwhile, it is not linked at all.
    let mut other = gmail_mcp(&app, &admin).await;
    let mut gone = ProviderCredential {
        client_id: "gone-client".into(),
        name: "Gone".into(),
        provider: credential.provider.clone(),
        team_id: credential.team_id,
        client_secret: credential.client_secret.clone(),
        created_by: admin.id,
        ..Default::default()
    };
    gone.insert(&*app.core.db).await.unwrap();
    gone.copy_to(&mut other, &app.core.encryption);
    assert!(gone.delete_unused(&*app.core.db).await.unwrap());
    assert!(
        !ProviderCredential::save_mcp(&app.core.db, &app.core.encryption, &mut other)
            .await
            .unwrap()
    );
    let unlinked = find_mcp(&app, other.id).await;
    assert_eq!(unlinked.oauth_client_id, None);
}

#[tokio::test]
async fn refuses_a_saved_oauth_client_of_another_team() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = gmail_mcp(&app, &admin).await;
    save_credential(&app, &admin, mcp.team_id).await;
    let other_team = create_team(&app, "Other").await;
    let other = save_credential(&app, &admin, other_team.id).await;
    for (id, message) in [
        (
            other.id.to_string(),
            Some("Choose an OAuth client saved for this team, or enter one"),
        ),
        (
            "999".into(),
            Some("Choose an OAuth client saved for this team, or enter one"),
        ),
        ("new".into(), None),
        ("-1".into(), None),
        ("9223372036854775808".into(), None),
        ("99999999999999999999999".into(), None),
    ] {
        let response = save_gmail(&app, &admin, mcp.id, &[("httpCredentialId", &id)]).await;
        assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
        // The field says it, where the form shows the client it chose.
        let said = response.json();
        let refusal = said["errors"]["httpCredentialId"]
            .as_str()
            .unwrap_or_else(|| panic!("{id}: {said}"));
        if let Some(message) = message {
            assert_eq!(refusal, message);
        }
        let saved = find_mcp(&app, mcp.id).await;
        assert_eq!(saved.provider_credential_id, None);
        assert_eq!(saved.oauth_client_id, None);
    }
}

#[tokio::test]
async fn entering_a_client_again_drops_the_saved_one() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = gmail_mcp(&app, &admin).await;
    let credential = save_credential(&app, &admin, mcp.team_id).await;
    let id = credential.id.to_string();
    for (client_id, secret) in [
        ("", ""),
        ("saved-client", ""),
        ("manual-client", "manual-secret"),
    ] {
        save_gmail(&app, &admin, mcp.id, &[("httpCredentialId", &id)]).await;
        sign_in_gmail(&app, mcp.id).await;
        save_gmail(
            &app,
            &admin,
            mcp.id,
            &[
                ("httpCredentialId", ""),
                ("oauthClientId", client_id),
                ("oauthClientSecret", secret),
            ],
        )
        .await;
        let manual = find_mcp(&app, mcp.id).await;
        assert_eq!(manual.provider_credential_id, None);
        assert_eq!(manual.oauth_client_id.as_deref().unwrap_or(""), client_id);
        assert_eq!(
            decrypt(&app, &manual.oauth_client_secret)
                .as_deref()
                .unwrap_or(""),
            secret
        );
        assert_eq!(manual.oauth_access_token, None);
    }
}

#[tokio::test]
async fn a_change_of_a_saved_oauth_client_reaches_its_http_mcps() {
    let app = app_with_an_open_listing().await;
    let admin = create_admin(&app).await;
    let mcp = gmail_mcp(&app, &admin).await;
    let mut credential = save_credential(&app, &admin, mcp.team_id).await;
    let id = credential.id.to_string();
    save_gmail(&app, &admin, mcp.id, &[("httpCredentialId", &id)]).await;
    assert!(!credential.delete_unused(&*app.core.db).await.unwrap());

    // Never signed in: it goes on answering without an account.
    credential.client_id = "renamed-client".into();
    let change = credential
        .save_to_mcps(&app.core.db, &app.core.encryption)
        .await
        .unwrap();
    assert_eq!((change.signed_out, change.updated), (0, 0));
    let renamed = find_mcp(&app, mcp.id).await;
    assert_eq!(renamed.oauth_client_id.as_deref(), Some("renamed-client"));
    assert_eq!(renamed.status, McpStatus::Ready);
    assert!(!renamed.oauth_required);

    // A new secret keeps the sign-in, a new client ends it.
    sign_in_gmail(&app, mcp.id).await;
    credential.client_secret = encrypt(&app, "new-secret").unwrap();
    let change = credential
        .save_to_mcps(&app.core.db, &app.core.encryption)
        .await
        .unwrap();
    assert_eq!((change.signed_out, change.updated), (0, 1));
    let updated = find_mcp(&app, mcp.id).await;
    assert_eq!(
        decrypt(&app, &updated.oauth_client_secret).as_deref(),
        Some("new-secret")
    );
    assert!(updated.oauth_access_token.is_some());

    let mut signed_in = find_mcp(&app, mcp.id).await;
    signed_in.oauth_redirect_uri = Some("https://old.example/cb".into());
    signed_in.save(&*app.core.db).await.unwrap();
    credential.client_id = "third-client".into();
    let change = credential
        .save_to_mcps(&app.core.db, &app.core.encryption)
        .await
        .unwrap();
    assert_eq!((change.signed_out, change.updated), (1, 0));
    let ended = find_mcp(&app, mcp.id).await;
    assert_eq!(ended.provider_credential_id, Some(credential.id));
    assert_eq!(ended.oauth_client_id.as_deref(), Some("third-client"));
    assert_eq!(ended.oauth_access_token, None);
    assert_eq!(ended.oauth_redirect_uri, None);
    assert!(ended.oauth_required);

    save_gmail(&app, &admin, mcp.id, &[("httpCredentialId", "")]).await;
    assert!(credential.delete_unused(&*app.core.db).await.unwrap());
}

#[tokio::test]
async fn sends_a_refused_form_back_with_what_is_wrong() {
    let (app, calls) = app_with_mcp_servers().await;
    let admin = create_admin(&app).await;
    let wrong = [
        ("name", ""),
        ("description", "Kept"),
        ("httpUrl", "ftp://docs.example/mcp"),
        ("authType", "header"),
        ("authHeaderName", "X Api Key"),
        ("authHeaderValue", "typed-header-value"),
        ("template", "notion"),
    ];

    // A plain post goes back with the first error.
    let plain = app
        .post("/mcps")
        .login_as(&admin)
        .csrf()
        .header("host", "localhost:3333")
        .header("referer", "http://localhost:3333/mcps/new?template=notion")
        .form(&http_form(&wrong))
        .send()
        .await;
    assert_eq!(plain.status, StatusCode::FOUND);
    assert_eq!(plain.location(), Some("/mcps/new?template=notion"));
    assert_eq!(
        plain.flashed("error"),
        Some(json!("The name field must be defined"))
    );
    // Nothing of the form is kept in the session.
    assert!(!format!("{:?}", plain.session()).contains("typed-header-value"));

    // The screen gets every field that is wrong, and keeps what was typed:
    // nothing of it comes back, a secret least of all.
    let scripted = from_script(app.post("/mcps"))
        .login_as(&admin)
        .csrf()
        .form(&http_form(&wrong))
        .send()
        .await;
    assert_eq!(scripted.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        scripted.json(),
        json!({
            "message": "The name field must be defined",
            "errors": {
                "name": "The name field must be defined",
                "httpUrl": "MCP URL must use HTTP or HTTPS",
                "authHeaderName": "The authHeaderName field format is invalid",
            }
        })
    );
    assert!(!scripted.text().contains("typed-header-value"));
    assert!(!format!("{:?}", scripted.session()).contains("typed-header-value"));

    assert_eq!(count_mcps(&app).await, 0);
    assert!(calls.is_empty());

    // A refusal no field shows is said too: the screen puts it above the form.
    let transport = from_script(app.post("/mcps"))
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[("transport", "ftp"), ("authType", "oauth")]))
        .send()
        .await;
    assert_eq!(transport.status, StatusCode::UNPROCESSABLE_ENTITY);
    let said = transport.json();
    assert_eq!(
        said["errors"]["transport"],
        json!("The selected transport is invalid")
    );
    assert_eq!(
        said["errors"]["authType"],
        json!("The selected authType is invalid")
    );
}

#[tokio::test]
async fn updates_an_mcp_and_tests_it_again() {
    let (app, calls) = app_with_mcp_servers().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Docs".into();
        mcp.slug = "docs".into();
        mcp.http_url = Some("https://docs.example/mcp".into());
        mcp.status = McpStatus::Error;
        mcp.last_error = Some("old failure".into());
    })
    .await;
    let other = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Guides".into();
        mcp.slug = "guides".into();
    })
    .await;

    let response = app
        .put(&format!("/mcps/{}", mcp.id))
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[
            ("name", "Guides"),
            ("description", "Now with guides"),
            ("httpUrl", "https://docs.example/v2/mcp"),
            ("enabled", ""),
        ]))
        .send()
        .await;

    assert_redirect(&response, "/mcps");
    assert_eq!(response.flashed("success"), Some(json!("MCP updated")));
    assert_eq!(response.flashed("editingMcpId"), None);
    let saved = find_mcp(&app, mcp.id).await;
    assert_eq!(saved.name, "Guides");
    // The slug of another MCP is taken, its own would not be.
    assert_eq!(saved.slug, "guides-2");
    assert_eq!(saved.description.as_deref(), Some("Now with guides"));
    assert_eq!(
        saved.http_url.as_deref(),
        Some("https://docs.example/v2/mcp")
    );
    assert!(!saved.enabled);
    assert_eq!(saved.status, McpStatus::Ready);
    assert_eq!(saved.last_error, None);
    // At its new address, where a sign-in it may offer is looked for too.
    assert!(calls.all().iter().all(|call| {
        call.url == "https://docs.example/v2/mcp"
            || call
                .url
                .starts_with("https://docs.example/.well-known/oauth-protected-resource")
    }));
    assert_eq!(find_mcp(&app, other.id).await.slug, "guides");

    // Saving it again keeps the slug it has.
    app.put(&format!("/mcps/{}", mcp.id))
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[
            ("name", "Guides"),
            ("httpUrl", "https://docs.example/v2/mcp"),
        ]))
        .send()
        .await;
    assert_eq!(find_mcp(&app, mcp.id).await.slug, "guides-2");

    // A refused edit changes nothing, and says what is wrong: the screen
    // keeps what was typed.
    let refused = from_script(app.put(&format!("/mcps/{}", mcp.id)))
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[
            ("name", "Typed name"),
            ("httpUrl", "not a url"),
        ]))
        .send()
        .await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused.json(),
        json!({
            "message": "The httpUrl field must be a valid URL",
            "errors": { "httpUrl": "The httpUrl field must be a valid URL" }
        })
    );
    assert_eq!(find_mcp(&app, mcp.id).await.name, "Guides");

    let missing = app
        .put("/mcps/999")
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[]))
        .send()
        .await;
    assert_redirect(&missing, "/mcps");
    assert_eq!(missing.flashed("error"), Some(json!("MCP not found")));
}

#[tokio::test]
async fn saves_how_long_a_tool_call_of_an_mcp_waits() {
    let (app, _) = app_with_mcp_servers().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Docs".into();
        mcp.slug = "docs".into();
        mcp.http_url = Some("https://docs.example/mcp".into());
    })
    .await;
    let save = |seconds: &'static str| {
        from_script(app.put(&format!("/mcps/{}", mcp.id)))
            .login_as(&admin)
            .csrf()
            .form(&http_form(&[("toolTimeoutSeconds", seconds)]))
            .send()
    };

    // A new form waits the default, and says how long that is and what the limits are.
    let dialog = page(&app, &admin, &format!("/mcps/{}/edit", mcp.id))
        .await
        .text();
    let timeout = mymcps_web::testing::screens::input(&dialog, "Tool call timeout");
    assert!(timeout.contains("placeholder=\"60\""), "{timeout}");
    assert!(timeout.contains("inputmode=\"numeric\""), "{timeout}");
    assert_eq!(value_of(&dialog, "Tool call timeout"), "");
    assert_eq!(
        field_text(&dialog, "toolTimeoutSeconds"),
        "Tool call timeout Optional seconds How long a tool call waits for its answer. Blank waits 60 seconds. At most 300 for a remote server."
    );
    let npm = create_mcp(&app, admin.id, |mcp| mcp.transport = McpTransport::Npm).await;
    let npm = page(&app, &admin, &format!("/mcps/{}/edit", npm.id))
        .await
        .text();
    assert!(
        field_text(&npm, "toolTimeoutSeconds")
            .ends_with("At most 120: the package runs on this server for the whole call.")
    );

    assert_eq!(save("240").await.status, StatusCode::NO_CONTENT);
    assert_eq!(find_mcp(&app, mcp.id).await.tool_timeout_seconds, Some(240));
    let dialog = page(&app, &admin, &format!("/mcps/{}/edit", mcp.id))
        .await
        .text();
    assert_eq!(value_of(&dialog, "Tool call timeout"), "240");

    // Above what a remote MCP may wait: refused, and nothing changes.
    let refused = save("301").await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        refused.json()["errors"]["toolTimeoutSeconds"],
        json!("A remote MCP waits at most 300 seconds for a tool call")
    );
    assert_eq!(find_mcp(&app, mcp.id).await.tool_timeout_seconds, Some(240));

    // Left blank, it waits the default again.
    assert_eq!(save("").await.status, StatusCode::NO_CONTENT);
    assert_eq!(find_mcp(&app, mcp.id).await.tool_timeout_seconds, None);
}

// --- the environment of an npm MCP (tests/browser/mcp_environment.spec.ts) ---

/// The app around an upstream whose Node.js is never found: saving probes the
/// MCP, and these tests are about what happens before Node.js starts.
async fn app_without_node() -> TestApp {
    TestApp::with_state(
        |_| {},
        |core| {
            let runtime = NodeRuntime::new(&core.config).binary(|| {
                Err(mymcps_node::NodeError::Other(
                    "Node.js is not started in this test".into(),
                ))
            });
            let upstream = Upstream::builder(core.clone(), builtins())
                .node(NodeRunner::with_runtime(core.clone(), runtime))
                .build();
            AppState::with_upstream(core, upstream)
        },
    )
    .await
}

fn npm_form<'a>(fields: &[(&'a str, &'a str)]) -> Vec<(&'a str, &'a str)> {
    let mut form = vec![
        ("name", "Browser environment MCP"),
        ("description", ""),
        ("transport", "npm"),
        ("httpUrl", ""),
        ("npmPackage", "@example/environment-mcp"),
        ("npmVersion", ""),
        ("npmArgs", ""),
        ("authType", "auto"),
        ("enabled", "on"),
    ];
    for (name, value) in fields {
        form.retain(|(existing, _)| existing != name);
        form.push((name, value));
    }
    form
}

#[tokio::test]
async fn saves_the_environment_rows_of_the_form() {
    let app = app_without_node().await;
    let admin = create_admin(&app).await;

    // The form of a package starts with no variable, and a button to add one.
    let custom = page_of(&app, &admin, "/mcps/new?template=mongodb").await;
    let variables = text(element(&custom, "data-fieldset", "npmEnv"));
    assert!(variables.starts_with(
        "Environment variables Values are encrypted and only provided to this MCP process."
    ));
    assert!(variables.ends_with("Add variable"));
    assert!(action(&custom, "add-variable").is_some());
    let row = element(&custom, "data-env-row", "0");
    assert!(mymcps_web::testing::screens::input(row, "Name").contains("placeholder=\"API_KEY\""));
    assert_eq!(input_type(row, "Value"), "password");
    assert!(row.contains("aria-label=\"Remove MDB_MCP_CONNECTION_STRING\""));

    // Rows keep their order whatever index the script gave them, also past
    // the ones the body parser reads as a list.
    let response = app
        .post("/mcps")
        .login_as(&admin)
        .csrf()
        .form(&npm_form(&[
            ("npmArgs", "--verbose  --port 8080"),
            ("npmEnv[31][name]", "REGION"),
            ("npmEnv[31][value]", "eu-west-3"),
            ("npmEnv[2][name]", "API_KEY"),
            ("npmEnv[2][value]", "secret-one"),
        ]))
        .send()
        .await;

    assert_redirect(&response, "/mcps");
    assert_eq!(response.flashed("success"), Some(json!("MCP created")));
    let mcp = mcp_by_slug(&app, "browser-environment-mcp").await.unwrap();
    assert_eq!(mcp.transport, McpTransport::Npm);
    assert_eq!(mcp.npm_package.as_deref(), Some("@example/environment-mcp"));
    assert_eq!(mcp.npm_version, None);
    assert_eq!(mcp.npm_args_list(), ["--verbose", "--port", "8080"]);
    assert_eq!(mcp.http_url, None);
    let saved = mcp.npm_env.clone().unwrap();
    assert!(!saved.contains("secret-one") && !saved.contains("eu-west-3"));
    assert_eq!(
        environment(&app, &mcp),
        [
            ("API_KEY".to_string(), "secret-one".to_string()),
            ("REGION".to_string(), "eu-west-3".to_string()),
        ]
    );
    // Node.js could not start: the MCP is saved, in error.
    assert_eq!(mcp.status, McpStatus::Error);

    // The registry and the edit dialog name the variables and never show a value.
    let edit = page_of(&app, &admin, &format!("/mcps/{}/edit", mcp.id)).await;
    assert!(!edit.contains("secret-one") && !edit.contains("eu-west-3"));
    assert!(!edit.contains(&saved));
    let first = element(&edit, "data-env-row", "0");
    assert_eq!(value_of(first, "Name"), "API_KEY");
    assert_eq!(value_of(first, "Value"), "");
    assert!(first.contains("aria-label=\"Remove API_KEY\""));
    assert_eq!(
        value_of(element(&edit, "data-env-row", "1"), "Name"),
        "REGION"
    );
    assert_eq!(value_of(&edit, "Extra args"), "--verbose --port 8080");
}

#[tokio::test]
async fn refuses_environment_rows_the_form_cannot_save() {
    let app = app_without_node().await;
    let admin = create_admin(&app).await;
    let refused = async |fields: &[(&str, &str)]| {
        let response = from_script(app.post("/mcps"))
            .login_as(&admin)
            .csrf()
            .form(&npm_form(fields))
            .send()
            .await;
        assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
        // What was typed is never sent back: the screen keeps it.
        for (_, value) in fields.iter().filter(|(name, _)| name.ends_with("[value]")) {
            assert!(value.is_empty() || !response.text().contains(value));
        }
        response.json()["errors"].clone()
    };

    // A new variable needs a value, and its row says so.
    let blank = refused(&[("npmEnv[0][name]", "NEW_SECRET"), ("npmEnv[0][value]", "")]).await;
    assert_eq!(
        blank["npmEnv.0.value"],
        json!("A value is required for a new environment variable")
    );

    let duplicate = refused(&[
        ("npmEnv[0][name]", "DUPLICATE"),
        ("npmEnv[0][value]", "one"),
        ("npmEnv[1][name]", "DUPLICATE"),
        ("npmEnv[1][value]", "two"),
    ])
    .await;
    assert_eq!(
        duplicate["npmEnv.1.name"],
        json!("Environment variable names must be unique")
    );

    let reserved = refused(&[
        ("npmEnv[0][name]", "HOME"),
        ("npmEnv[0][value]", "elsewhere"),
    ])
    .await;
    assert_eq!(
        reserved["npmEnv.0.name"],
        json!("\"HOME\" is set by MyMCPs for the sandbox and cannot be changed")
    );

    // A refusal about the whole list has no row: the screen says it above the form.
    let value = "x".repeat(8192);
    let mut oversized: Vec<(String, String)> = Vec::new();
    for index in 0..9 {
        oversized.push((format!("npmEnv[{index}][name]"), format!("VALUE_{index}")));
        oversized.push((format!("npmEnv[{index}][value]"), value.clone()));
    }
    let oversized: Vec<(&str, &str)> = oversized
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let too_large = refused(&oversized).await;
    assert_eq!(
        too_large["npmEnv"],
        json!("Environment variables must not exceed 64 KiB in total")
    );

    assert_eq!(count_mcps(&app).await, 0);
}

// --- saved credentials in the edit dialog (tests/browser/hardening_upstream_credentials.spec.ts) ---

#[tokio::test]
async fn offers_to_keep_a_saved_bearer_token_only_for_the_same_origin() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = encrypt(&app, "saved-bearer");
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Bearer MCP".into();
        mcp.auth_type = McpAuthType::Bearer;
        mcp.http_url = Some("https://old.example/mcp".into());
        mcp.auth_bearer = token.clone();
    })
    .await;

    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", mcp.id)).await;

    // The saved token is never in the page, as text or as ciphertext.
    assert!(!page.contains("saved-bearer"));
    assert!(!page.contains(token.as_deref().unwrap()));
    let label = "Bearer token (leave blank to keep)";
    assert_eq!(input_type(&page, label), "password");
    assert_eq!(value_of(&page, label), "");
    // The label offers to keep it while the URL has the origin it was saved for.
    assert_eq!(
        field_text(&page, "authBearer"),
        "Bearer token (leave blank to keep) Optional"
    );

    // An MCP without a saved token has nothing to keep.
    let plain = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "No token".into();
        mcp.auth_type = McpAuthType::Bearer;
    })
    .await;
    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", plain.id)).await;
    assert_eq!(field_text(&page, "authBearer"), "Bearer token");

    // What the form says follows what is typed: once the URL has another
    // origin, the saved token stays behind; another path of the same server
    // still receives it.
    let saved = mymcps_web::mcp_view::McpView::of(&app.state.upstream, &mcp, None);
    let mut values = mymcps_web::mcp_view::FormValues::from_mcp(&saved);
    assert!(mymcps_web::mcp_view::keeps_saved_credentials(
        &saved, &values
    ));
    values.http_url = "https://attacker.example/mcp".into();
    assert!(!mymcps_web::mcp_view::keeps_saved_credentials(
        &saved, &values
    ));
    values.http_url = "https://old.example/v2/mcp".into();
    assert!(mymcps_web::mcp_view::keeps_saved_credentials(
        &saved, &values
    ));
    // An address still being typed is not a decision yet.
    values.http_url = "https://".into();
    assert!(mymcps_web::mcp_view::keeps_saved_credentials(
        &saved, &values
    ));
    values.http_url = "https://old.example/mcp".into();
    values.tailnet_id = "1".into();
    assert!(!mymcps_web::mcp_view::keeps_saved_credentials(
        &saved, &values
    ));
}

#[tokio::test]
async fn offers_to_keep_a_saved_header_value_the_same_way() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let value = encrypt(&app, "saved-header-value");
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Header MCP".into();
        mcp.auth_type = McpAuthType::Header;
        mcp.auth_header_name = Some("X-Api-Key".into());
        mcp.auth_header_value = value.clone();
        mcp.http_url = Some("https://old.example:8443/mcp".into());
    })
    .await;

    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", mcp.id)).await;

    assert!(!page.contains("saved-header-value"));
    assert!(!page.contains(value.as_deref().unwrap()));
    assert_eq!(value_of(&page, "Header name"), "X-Api-Key");
    assert_eq!(
        field_text(&page, "authHeaderValue"),
        "Header value (leave blank to keep) Optional"
    );
    assert_eq!(value_of(&page, "Header value (leave blank to keep)"), "");
    // Only the fields of the chosen authentication are drawn.
    assert_eq!(chosen(&page, "authType"), "header");
    assert!(!has_field(&page, "authBearer"));

    // Another port is another origin.
    let saved = mymcps_web::mcp_view::McpView::of(&app.state.upstream, &mcp, None);
    let mut values = mymcps_web::mcp_view::FormValues::from_mcp(&saved);
    values.http_url = "https://old.example/mcp".into();
    assert!(!mymcps_web::mcp_view::keeps_saved_credentials(
        &saved, &values
    ));
}

#[tokio::test]
async fn asks_for_environment_values_again_once_the_package_changes() {
    let app = app_without_node().await;
    let admin = create_admin(&app).await;
    let saved = environment_of(&app, &[("API_KEY", "saved-api-key")]);
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Package MCP".into();
        mcp.transport = McpTransport::Npm;
        mcp.npm_package = Some("@example/trusted-mcp".into());
        mcp.npm_version = Some("1.0.0".into());
        mcp.npm_env = saved.clone();
    })
    .await;

    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", mcp.id)).await;

    assert!(!page.contains("saved-api-key"));
    assert!(!page.contains(saved.as_deref().unwrap()));
    // A saved variable keeps its value when the field is left blank, while
    // the form runs the package it was entered for.
    assert_eq!(
        field_text(&page, "npmEnv.0.value"),
        "Value Optional Leave blank to keep the saved value"
    );
    assert_eq!(value_of(element(&page, "data-env-row", "0"), "Value"), "");
    let view = mymcps_web::mcp_view::McpView::of(&app.state.upstream, &mcp, None);
    let mut values = mymcps_web::mcp_view::FormValues::from_mcp(&view);
    assert!(mymcps_web::mcp_view::keeps_saved_credentials(
        &view, &values
    ));
    values.npm_package = "@example/other-mcp".into();
    assert!(!mymcps_web::mcp_view::keeps_saved_credentials(
        &view, &values
    ));

    // A form for another package that leaves the value blank is refused.
    let moved = from_script(app.put(&format!("/mcps/{}", mcp.id)))
        .login_as(&admin)
        .csrf()
        .form(&npm_form(&[
            ("name", "Package MCP"),
            ("npmPackage", "@example/other-mcp"),
            ("npmEnv[0][name]", "API_KEY"),
            ("npmEnv[0][value]", ""),
        ]))
        .send()
        .await;
    assert_eq!(moved.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        moved.json()["errors"]["npmEnv.0.value"],
        json!("Enter this value again: saved values are not passed on to a different package")
    );
    assert!(!moved.text().contains("saved-api-key"));
    assert_eq!(
        find_mcp(&app, mcp.id).await.npm_package.as_deref(),
        Some("@example/trusted-mcp")
    );
}

// --- the edit dialog of an npm MCP (tests/browser/mcp_edit_modal_ux.spec.ts) ---

#[tokio::test]
async fn shows_the_version_that_is_installed_and_offers_the_update() {
    let app = app_without_node().await;
    let admin = create_admin(&app).await;
    let latest = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Shopify Dev".into();
        mcp.transport = McpTransport::Npm;
        mcp.npm_package = Some("@shopify/dev-mcp".into());
        mcp.npm_version = Some("latest".into());
    })
    .await;
    let pinned = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Pinned".into();
        mcp.transport = McpTransport::Npm;
        mcp.npm_package = Some("@shopify/dev-mcp".into());
        mcp.npm_version = Some("1.0.0".into());
    })
    .await;

    // What an install of `latest` leaves for the MCP that tracks it.
    let packages = app.state.upstream.node().packages_root_for(latest.id);
    let entry = "node_modules/@shopify/dev-mcp/dist/index.js";
    std::fs::create_dir_all(packages.join("install").join(entry).parent().unwrap()).unwrap();
    std::fs::write(packages.join("install").join(entry), "").unwrap();
    std::fs::write(
        packages.join("current.json"),
        json!({
            "install": "install",
            "package": "@shopify/dev-mcp",
            "requested": "latest",
            "version": "1.14.4",
            "entry": entry,
        })
        .to_string(),
    )
    .unwrap();

    let registry = page_of(&app, &admin, "/mcps").await;
    let rows = registry_rows(&registry);
    let row = |slug: &str| &rows.iter().find(|(row, _)| row == slug).unwrap().1;
    assert!(row(&latest.slug).contains("@shopify/dev-mcp installed 1.14.4"));
    // Nothing is installed for the pinned one yet.
    assert!(!row(&pinned.slug).contains("installed"));

    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", latest.id)).await;
    // The installed version is said under the version asked for.
    assert_eq!(value_of(&page, "Version"), "latest");
    assert_eq!(
        field_text(&page, "npmVersion"),
        "Version Optional Installed: 1.14.4"
    );
    let update = action(&page, "update").unwrap();
    assert_eq!(text(update), "Update MCP");

    // A pinned version is not updated: its form does not offer it.
    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", pinned.id)).await;
    assert!(action(&page, "update").is_none());
    assert!(!text(&page).contains("Installed:"));
}

// --- OAuth through a pasted callback (tests/browser/mcp_oauth_pasted_callback.spec.ts) ---

#[tokio::test]
async fn takes_a_pasted_callback_for_providers_that_redirect_to_a_loopback_address() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let figma = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Figma".into();
        mcp.oauth_required = true;
        mcp.http_url = Some("https://mcp.figma.com/mcp".into());
        mcp.status = McpStatus::Draft;
    })
    .await;
    let notion = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Notion".into();
        mcp.oauth_required = true;
        mcp.http_url = Some("https://mcp.notion.com/mcp".into());
        mcp.status = McpStatus::Draft;
    })
    .await;

    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", figma.id)).await;
    assert!(section_text(&page, "authorization").contains("This MCP requires OAuth. Connect opens the provider in a new tab; paste the address it ends on below."));
    // Connect opens another tab, so that this screen stays to receive the
    // address: it is a button, not a link that would leave it.
    let connect = action(&page, "connect").unwrap();
    assert_eq!(text(connect), "Connect");
    assert!(!page.contains("/oauth/start"));
    let paste = element(&page, "data-section", "oauth-paste");
    assert!(text(paste).starts_with("Callback address"));
    assert!(
        mymcps_web::testing::screens::input(paste, "Callback address").contains("type=\"url\"")
    );
    assert_eq!(
        text(element(paste, "data-action", "finish-connecting")),
        "Finish connecting"
    );
    assert!(text(paste).ends_with("Copy it from the address bar and paste it here."));
    // What an address that is not the answer would say is not said yet.
    assert!(!text(paste).contains("Paste the full localhost address"));

    // No authorization was started in this session, so reaching the callback
    // with the pasted response is reported as an invalid callback.
    let callback = app
        .get("/mcps/oauth/callback?code=pasted-code&state=pasted-state")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(callback.status, StatusCode::FOUND);
    assert_eq!(callback.location(), Some("/mcps"));
    assert_eq!(
        callback.flashed("error"),
        Some(json!("Invalid OAuth callback"))
    );

    // Providers that accept the instance's callback keep the direct redirect.
    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", notion.id)).await;
    assert!(
        element(&page, "data-section", "authorization")
            .contains(&format!("href=\"/mcps/{}/oauth/start\"", notion.id))
    );
    assert!(
        section_text(&page, "authorization")
            .contains("This MCP requires OAuth. Connect your account to finish setup.")
    );
    assert!(!text(&page).contains("Callback address"));
    assert!(!page.contains("data-section=\"oauth-paste\""));
}

#[tokio::test]
async fn authorizes_a_connected_loopback_provider_again_from_its_dialog() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = encrypt(&app, "figma-access-token");
    let figma = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Figma".into();
        mcp.http_url = Some("https://mcp.figma.com/mcp".into());
        mcp.oauth_access_token = token.clone();
    })
    .await;

    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", figma.id)).await;

    assert!(!page.contains("figma-access-token") && !page.contains(token.as_deref().unwrap()));
    // Re-authorize opens the provider in another tab, then brings up what
    // takes the address: until then, nothing waits for it.
    let actions = element(&page, "data-section", "mcp-actions");
    assert_eq!(
        text(element(actions, "data-action", "connect")),
        "Re-authorize"
    );
    assert!(!page.contains("/oauth/start"));
    assert!(!page.contains("data-section=\"oauth-paste\""));
    assert!(!page.contains("data-section=\"authorization\""));
}

// --- without a public address (tests/*/public_url_config.spec.ts) ---

#[tokio::test]
async fn disables_oauth_actions_without_a_public_address() {
    let (fetcher, calls) = mock_fetch(|_| not_found());
    let app = TestApp::with_state(
        |config| config.app_url = None,
        |core| {
            let upstream = Upstream::builder(core.clone(), builtins())
                .fetcher(fetcher)
                .address_guard(public_names())
                .build();
            AppState::with_upstream(core, upstream)
        },
    )
    .await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "OAuth MCP".into();
        mcp.oauth_required = true;
        mcp.http_url = Some("https://mcp.example/mcp".into());
        mcp.status = McpStatus::Draft;
    })
    .await;

    let page = page_of(&app, &admin, &format!("/mcps/{}/edit", mcp.id)).await;
    assert!(page.contains("Set APP_URL to enable public links"));
    let connect = action(&page, "connect").unwrap();
    assert_eq!(text(connect), "Connect");
    assert!(!enabled(&page, "connect"));
    assert!(connect.contains("title=\"Set APP_URL to connect with OAuth\""));
    assert!(!page.contains("/oauth/start"));

    // A direct OAuth start is rejected before making an upstream request.
    let response = app
        .get(&format!("/mcps/{}/oauth/start", mcp.id))
        .login_as(&admin)
        .send()
        .await;
    assert_redirect(&response, "/mcps");
    assert_eq!(
        response.flashed("error"),
        Some(json!(
            "APP_URL is not configured. Set it to the public HTTPS origin and redeploy."
        ))
    );
    assert_eq!(response.flashed("editingMcpId"), Some(json!(mcp.id)));
    assert!(calls.is_empty());
    assert_eq!(find_mcp(&app, mcp.id).await.oauth_client_id, None);
}

async fn turn_npm_mcps_off(app: &TestApp) {
    let mut settings = InstanceSetting::current(&*app.core.db).await.unwrap();
    settings.is_npm_enabled = false;
    settings.save(&*app.core.db).await.unwrap();
}

#[tokio::test]
async fn adds_no_npm_mcp_while_they_are_turned_off() {
    let app = app_without_node().await;
    let admin = create_admin(&app).await;
    turn_npm_mcps_off(&app).await;

    // The gallery offers no template that runs a package, and the form no npm transport.
    let gallery = page_of(&app, &admin, "/mcps/new").await;
    assert!(!template_cards(&gallery).contains(&"shopify-dev".to_string()));
    assert!(template_cards(&gallery).contains(&"atlassian-rovo".to_string()));
    let shopify = page_of(&app, &admin, "/mcps/new?template=shopify-dev").await;
    assert!(shopify.contains("data-section=\"add-mcp\""));
    assert!(!shopify.contains("data-section=\"mcp-form\""));
    let custom = page_of(&app, &admin, "/mcps/new?template=custom").await;
    assert_eq!(choices(&custom, "transport"), ["http"]);
    assert!(
        text(element(&custom, "data-fieldset", "transport"))
            .contains("npm MCPs are turned off on this instance by a super admin.")
    );

    // A form that asks for one anyway is refused, and nothing is saved.
    let response = app
        .post("/mcps")
        .login_as(&admin)
        .csrf()
        .form(&npm_form(&[]))
        .send()
        .await;
    assert_redirect(&response, "/mcps");
    assert_eq!(
        response.flashed("error"),
        Some(json!(
            "npm MCPs are turned off on this instance. Choose HTTP, or ask a super admin to turn them on."
        ))
    );
    assert_eq!(count_mcps(&app).await, 0);

    // Nor does an HTTP MCP become one.
    let http = create_mcp(&app, admin.id, |mcp| mcp.name = "Docs".into()).await;
    let response = app
        .put(&format!("/mcps/{}", http.id))
        .login_as(&admin)
        .csrf()
        .form(&npm_form(&[("name", "Docs")]))
        .send()
        .await;
    assert_redirect(&response, "/mcps");
    assert_eq!(find_mcp(&app, http.id).await.transport, McpTransport::Http);

    // An HTTP MCP is still added.
    let response = app
        .post("/mcps")
        .login_as(&admin)
        .csrf()
        .form(&http_form(&[("name", "Wiki")]))
        .send()
        .await;
    assert_eq!(response.flashed("success"), Some(json!("MCP created")));
}

#[tokio::test]
async fn says_that_the_npm_mcps_of_a_team_do_not_run_while_they_are_turned_off() {
    let app = app_without_node().await;
    let admin = create_admin(&app).await;
    let npm = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Package".into();
        mcp.transport = McpTransport::Npm;
    })
    .await;
    let banner = "npm MCPs are turned off on this instance";
    assert!(!page_of(&app, &admin, "/mcps").await.contains(banner));

    turn_npm_mcps_off(&app).await;
    let list = page_of(&app, &admin, "/mcps").await;
    assert_eq!(
        text(element(&list, "data-section", "npm-off"))
            .split_once(" The")
            .unwrap()
            .0,
        banner
    );
    assert!(list.contains("The npm MCP of this team does not run, and agents do not see it"));
    // The MCP keeps its transport in its form, to be changed or turned into an HTTP one.
    let edit = page_of(&app, &admin, &format!("/mcps/{}/edit", npm.id)).await;
    assert_eq!(choices(&edit, "transport"), ["http", "npm"]);
    assert_eq!(chosen(&edit, "transport"), "npm");
}
