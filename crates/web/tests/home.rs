//! The home page. The Node app's was three links; this one is the "01 Home"
//! screen of the redesign, so these tests are new: what each kind of person
//! is shown, and where each figure comes from. The page is a live screen:
//! these read its first paint, which PrismSDK draws on the server.

mod support;

use std::collections::HashMap;

use chrono::{Duration, Utc};
use http::StatusCode;
use mymcps_core::Timestamp;
use mymcps_core::models::{
    CallErrorCategory, CallOutcome, InstanceSetting, McpLogLevel, McpStatus, McpTransport,
    Membership, Team, TokenSource, User,
};
use mymcps_web::routes::analytics::Zone;
use mymcps_web::routes::home::{HomeQuery, load};
use mymcps_web::testing::TestApp;
use mymcps_web::testing::factories::{create_admin, create_invite, create_mcp, create_member};
use mymcps_web::testing::screens::{all, attribute, element, find, is_live, text};
use serde_json::{Map, json};
use support::*;

async fn change_settings(app: &TestApp, change: impl FnOnce(&mut InstanceSetting)) {
    let mut settings = InstanceSetting::current(&*app.core.db).await.unwrap();
    change(&mut settings);
    settings.save(&*app.core.db).await.unwrap();
}

/// An instance with something of everything the page reports on.
async fn populate(app: &TestApp, admin: &User) {
    let now = Timestamp::now();
    // Calls of the period before the chart outlive the default retention only here.
    change_settings(app, |settings| settings.mcp_log_retention_days = 60).await;

    let notion = create_mcp(app, admin.id, |mcp| {
        mcp.name = "Notion".into();
        mcp.slug = "notion".into();
    })
    .await;
    create_mcp(app, admin.id, |mcp| {
        mcp.name = "Strava".into();
        mcp.slug = "strava".into();
        mcp.transport = McpTransport::Builtin;
        mcp.builtin_key = Some("strava".into());
        mcp.status = McpStatus::Draft;
        mcp.oauth_required = true;
    })
    .await;
    create_mcp(app, admin.id, |mcp| {
        mcp.name = "Sentry".into();
        mcp.slug = "sentry".into();
        mcp.status = McpStatus::Error;
        mcp.last_error = Some("OAuth token rejected (HTTP 401)".into());
    })
    .await;
    create_mcp(app, admin.id, |mcp| {
        mcp.name = "Retired".into();
        mcp.slug = "retired".into();
        mcp.enabled = false;
    })
    .await;

    let claude = create_stored_access_token(app, admin.id, |token| {
        token.name = "Claude Code".into();
        token.source = TokenSource::Oauth;
        token.expires_at = Some(now + Duration::hours(1));
        token.oauth_refresh_expires_at = Some(now + Duration::days(30));
        token.last_used_at = Some(now - Duration::minutes(6));
    })
    .await;
    create_stored_access_token(app, admin.id, |token| {
        token.name = "n8n workflows".into();
        token.expires_at = Some(now + Duration::days(3));
        token.last_used_at = Some(now - Duration::days(2));
    })
    .await;
    create_stored_access_token(app, admin.id, |token| {
        token.name = "CI runner".into();
        token.expires_at = Some(now - Duration::days(7));
    })
    .await;
    create_stored_access_token(app, admin.id, |token| {
        token.name = "Old laptop".into();
        token.revoked_at = Some(now - Duration::days(1));
    })
    .await;

    // The latest call is the last one made.
    for (duration_ms, failed) in [
        (100, false),
        (200, true),
        (300, false),
        (400, true),
        (500, false),
    ] {
        create_mcp_call_log(app, &claude, Some(&notion), |log| {
            log.requested_tool_name = "notion__search".into();
            log.tool_name = Some("search".into());
            log.duration_ms = duration_ms;
            if failed {
                log.outcome = CallOutcome::Error;
                log.error_category = Some(CallErrorCategory::ToolError);
            }
        })
        .await;
    }
    for _ in 0..4 {
        create_mcp_call_log(app, &claude, Some(&notion), |log| {
            log.created_at = now - Duration::days(20);
        })
        .await;
    }

    create_member(app).await;
    create_invite(app, admin.id, |_| {}).await;
    create_invite(app, admin.id, |invite| {
        invite.expires_at = now - Duration::days(1);
    })
    .await;
}

/// The texts of some markup, one per text element, in order.
fn texts(markup: &str) -> Vec<String> {
    all(markup, "data-kind")
        .into_iter()
        .filter(|(kind, _)| kind == "text")
        .map(|(_, element)| text(element))
        .collect()
}

/// The value and the footer of the KPI card with this label. A value that
/// is not known ("—") is marked empty, and only that one.
fn kpi(page: &str, label: &str) -> (String, String) {
    let card = element(page, "data-kpi", label);
    let (kind, value) = &all(card, "data-kpi-value")[0];
    let value = text(value);
    assert_eq!(kind == "empty", value == "—", "{label}: {kind}");
    (value, texts(card)[2].clone())
}

/// The figure of the context bar under this label.
fn stat(page: &str, label: &str) -> String {
    texts(element(page, "data-stat", label))[1].clone()
}

/// The value of the attribute `name` of the choice pressed among those that
/// carry it: the period, the client.
fn chosen(page: &str, name: &str) -> String {
    let pressed: Vec<String> = all(page, name)
        .into_iter()
        .filter(|(_, element)| {
            let tag = &element[..element.find('>').unwrap()];
            tag.contains("aria-pressed=\"true\"")
        })
        .map(|(value, _)| value)
        .collect();
    assert_eq!(pressed.len(), 1, "{name}: {pressed:?}");
    pressed[0].clone()
}

/// The links of a section: where each goes, and its text.
fn links(markup: &str) -> Vec<(String, String)> {
    all(markup, "href")
        .into_iter()
        .filter(|(_, element)| element.starts_with("<a"))
        .map(|(href, element)| (href.replace("&amp;", "&"), text(element)))
        .collect()
}

/// The rows of the card of this section: title, subtitle and badge.
fn rows_of(page: &str, section: &str) -> Vec<(String, String, String)> {
    let Some(card) = find(page, "data-section", section) else {
        return Vec::new();
    };
    all(card, "href")
        .into_iter()
        .filter(|(_, element)| element.starts_with("<a"))
        .map(|(_, row)| texts(row))
        .filter(|texts| texts.len() >= 2)
        .map(|texts| {
            (
                texts[0].clone(),
                texts[1].clone(),
                texts.get(2).cloned().unwrap_or_default(),
            )
        })
        .collect()
}

/// The title of the page and the sentence under it.
fn header(page: &str) -> (String, String) {
    let heading = page
        .split("aria-level=\"1\">")
        .nth(1)
        .and_then(|rest| rest.split('<').next())
        .expect("a heading");
    let after = &page[page.find(&format!("aria-level=\"1\">{heading}<")).unwrap()..];
    (text(heading), texts(after)[0].clone())
}

#[tokio::test]
async fn shows_an_administrator_the_whole_dashboard() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    populate(&app, &admin).await;

    let response = app.get("/").login_as(&admin).send().await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();
    assert!(is_live(&page));
    assert!(page.contains("<title>Home · MyMCPs</title>"));

    // The context bar: the period and its figures.
    assert_eq!(chosen(&page, "data-range"), "7d");
    let bar = element(&page, "data-section", "context");
    assert_eq!(
        texts(bar)[..3],
        ["Last 24 hours", "Last 7 days", "Last 30 days"]
    );
    assert_eq!(stat(&page, "Tool calls"), "5");
    assert_eq!(stat(&page, "Success rate"), "60.0%");
    assert_eq!(stat(&page, "Avg. duration"), "300 ms");
    assert_eq!(stat(&page, "Tools exposed"), "—");

    // The greeting.
    assert_eq!(
        header(&page),
        (
            "Welcome back, Test.".into(),
            "3 MCPs behind one endpoint.".into()
        )
    );

    // The gateway endpoint, which a click copies.
    let card = element(&page, "data-section", "endpoint");
    assert_eq!(text(element(card, "data-badge", "success")), "Online");
    let url = element(card, "data-gateway-url", "http://localhost:3333/mcp");
    assert_eq!(text(url), "http://localhost:3333/mcp");
    assert_eq!(attribute(url, "role"), Some("button"));
    assert!(text(card).contains("Tool mode: Eager"));
    assert_eq!(chosen(card, "data-client"), "claude");
    assert_eq!(
        all(card, "data-client")
            .iter()
            .map(|(client, _)| client.as_str())
            .collect::<Vec<_>>(),
        ["codex", "claude", "cursor"]
    );
    assert_eq!(
        links(card),
        [(
            "/tokens?install=1&client=claude".into(),
            "Install in a client".into()
        )]
    );

    // What needs someone, each with where it is dealt with.
    let attention = element(&page, "data-section", "attention");
    let tones: Vec<&str> = all(attention, "data-badge")
        .into_iter()
        .map(|(tone, _)| {
            if tone == "warning" {
                "warning"
            } else {
                "critical"
            }
        })
        .collect();
    let strava: i64 = sqlx::query_scalar("select `id` from `mcps` where `slug` = 'strava'")
        .fetch_one(&*app.core.db)
        .await
        .unwrap();
    let sentry: i64 = sqlx::query_scalar("select `id` from `mcps` where `slug` = 'sentry'")
        .fetch_one(&*app.core.db)
        .await
        .unwrap();
    assert_eq!(
        links(attention),
        [
            (
                format!("/mcps/{strava}/edit"),
                "Strava needs authorization ›".to_string()
            ),
            (
                format!("/mcps/{sentry}/edit"),
                "Sentry is in error ›".to_string()
            ),
            ("/tokens".into(), "1 token expires this week ›".into()),
            (
                "/logs?range=7d&outcome=error".into(),
                "2 errors in the last 7 days ›".into()
            ),
        ]
    );
    assert_eq!(tones, ["warning", "critical", "warning", "critical"]);

    // The four figures.
    assert_eq!(
        kpi(&page, "MCPs"),
        ("4".into(), "+4 in the last 30 days".into())
    );
    assert_eq!(
        kpi(&page, "Tools exposed"),
        ("—".into(), "listed on first use".into())
    );
    assert_eq!(
        kpi(&page, "Active tokens"),
        ("2".into(), "2 used this week".into())
    );
    assert_eq!(
        kpi(&page, "Teammates"),
        ("2".into(), "1 pending invite".into())
    );

    // The activity of the last 14 days, against the 14 days before.
    let activity = element(&page, "data-section", "activity");
    assert!(
        text(activity).starts_with("Gateway activity Open logs Tool calls · last 14 days · UTC")
    );
    assert!(links(activity).contains(&("/logs".into(), "Open logs".into())));
    assert_eq!(attribute(activity, "data-activity-total"), Some("5"));
    assert!(text(activity).contains("5 calls · 2 errors · +25% vs previous 14 days"));
    // A bar a day, each read out with its day and its count.
    let today = Utc::now();
    let bars: Vec<String> = (0..14)
        .rev()
        .map(|days_ago| {
            (today - Duration::days(days_ago))
                .format("%-d %b")
                .to_string()
        })
        .collect();
    for (index, day) in bars.iter().enumerate() {
        let count = if index == 13 { 5 } else { 0 };
        assert!(
            activity.contains(&format!("aria-label=\"{day}: {count}\"")),
            "{day}: {count}"
        );
    }
    // The five latest calls, each opening its details in the Logs page.
    let recent = rows_of(&page, "activity");
    assert_eq!(recent.len(), 5);
    assert_eq!(
        recent[0],
        (
            "notion__search".into(),
            "Notion · Claude Code · just now".into(),
            "Success".into()
        )
    );
    assert_eq!(recent[1].2, "Error");
    assert_eq!(
        activity
            .matches("href=\"/logs?range=all&amp;logId=")
            .count(),
        5
    );

    // The MCPs that need someone first, then the others.
    assert_eq!(
        rows_of(&page, "mcps"),
        [
            (
                "Strava".to_string(),
                "Built-in · awaiting OAuth".to_string(),
                "Draft".to_string()
            ),
            (
                "Sentry".into(),
                "OAuth token rejected (HTTP 401)".into(),
                "Error".into()
            ),
            ("Notion".into(), "HTTP".into(), "Ready".into()),
            (
                "Retired".into(),
                "HTTP · disabled".into(),
                "Disabled".into()
            ),
        ]
    );
    // The tokens, the most recently used first.
    let tokens = rows_of(&page, "tokens");
    assert_eq!(
        tokens
            .iter()
            .map(|(name, _, badge)| (name.as_str(), badge.as_str()))
            .collect::<Vec<_>>(),
        [
            ("Claude Code", "Active"),
            ("n8n workflows", "Expiring"),
            ("Old laptop", "Revoked"),
            ("CI runner", "Expired"),
        ]
    );
    assert_eq!(tokens[0].1, "OAuth · used 6 min ago");
    assert_eq!(tokens[1].1, "Manual · expires in 3 days");
    assert!(tokens[2].1.starts_with("Manual · revoked "));
    assert!(tokens[3].1.starts_with("Manual · expired "));
    // Nothing says when an MCP was last tested.
    assert!(!page.contains("tested"));
}

#[tokio::test]
async fn shows_a_member_nothing_of_the_call_log() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    populate(&app, &admin).await;
    let member = create_member(&app).await;

    let response = app.get("/").login_as(&member).send().await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();

    // The home of a member: its header, not the greeting over the figures.
    assert_eq!(
        header(&page),
        (
            "Home".into(),
            "Signed in as Test User. Use the MCPs of this team with access tokens of your own."
                .into()
        )
    );
    for hidden in [
        "data-section=\"context\"",
        "Welcome back",
        "Gateway activity",
        "data-section=\"activity\"",
        "aria-label=\"Teammates\"",
        "data-kpi=\"Teammates\"",
        "errors in the last",
        "notion__search",
        "href=\"/logs",
        "href=\"/analytics",
    ] {
        assert!(!page.contains(hidden), "{hidden}");
    }

    // What a member also sees on the MCPs and Access tokens pages.
    let card = element(&page, "data-section", "endpoint");
    assert!(card.contains("data-gateway-url=\"http://localhost:3333/mcp\""));
    assert!(text(card).contains("Tool mode: Eager"));
    assert!(card.contains("href=\"/tokens?install=1&amp;client=claude\""));
    // The MCPs of the team, and nothing of the access tokens of the others:
    // a member is only told of the tokens they made.
    assert_eq!(
        text(element(&page, "data-section", "attention")),
        "Strava needs authorization › Sentry is in error ›"
    );
    assert_eq!(kpi(&page, "MCPs").0, "4");
    assert_eq!(rows_of(&page, "mcps").len(), 4);
    // The access tokens of the administrator are not a member's to see:
    // theirs are the ones they made, and they made none.
    assert_eq!(kpi(&page, "Active tokens").0, "0");
    assert!(rows_of(&page, "tokens").is_empty());
    // An MCP opens the registry for them, not the form that changes it.
    assert!(!page.contains("/edit\""));
}

#[tokio::test]
async fn invites_to_add_the_first_mcp() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;

    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(
        header(&page),
        (
            "Welcome back, Test.".into(),
            "Add your first MCP to get started.".into()
        )
    );
    let empty = element(&page, "data-section", "empty");
    assert_eq!(
        text(empty),
        "No MCPs yet Create an MCP to start routing agent traffic. Add MCP"
    );
    assert!(empty.contains("href=\"/mcps/new\""));
    for absent in ["endpoint", "kpis", "activity", "mcps"] {
        assert!(find(&page, "data-section", absent).is_none(), "{absent}");
    }

    // Adding one is for an administrator of the team: a member is told so.
    let page = app.get("/").login_as(&member).send().await.text();
    assert_eq!(header(&page).0, "Home");
    assert_eq!(
        text(element(&page, "data-section", "empty")),
        "No MCPs yet An admin of this team adds the MCPs its agents can reach."
    );
    assert!(!page.contains("href=\"/mcps/new\""));
    assert!(find(&page, "data-section", "endpoint").is_none());
    assert!(find(&page, "data-section", "kpis").is_none());
}

#[tokio::test]
async fn reads_the_period_and_the_client_from_the_address() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    let mcp = create_mcp(&app, admin.id, |_| {}).await;
    let now = Timestamp::now();
    for (age, failed) in [
        (Duration::hours(1), true),
        (Duration::days(3), true),
        (Duration::days(10), false),
    ] {
        create_mcp_call_log(&app, &token, Some(&mcp), |log| {
            log.created_at = now - age;
            log.duration_ms = 40;
            if failed {
                log.outcome = CallOutcome::Error;
            }
        })
        .await;
    }
    let home = |query: &'static str| {
        let (app, admin) = (&app, &admin);
        async move {
            app.get(&format!("/{query}"))
                .login_as(admin)
                .send()
                .await
                .text()
        }
    };

    let day = home("?range=24h&client=cursor").await;
    assert_eq!(chosen(&day, "data-range"), "24h");
    assert_eq!(stat(&day, "Tool calls"), "1");
    assert_eq!(stat(&day, "Success rate"), "0.0%");
    assert!(day.contains("href=\"/logs?range=24h&amp;outcome=error\""));
    assert!(day.contains("1 error in the last 24 hours"));
    assert_eq!(chosen(&day, "data-client"), "cursor");
    assert!(day.contains("href=\"/tokens?install=1&amp;client=cursor\""));

    let week = home("").await;
    assert_eq!(stat(&week, "Tool calls"), "2");
    assert!(week.contains("2 errors in the last 7 days"));

    let month = home("?range=30d&client=codex").await;
    assert_eq!(stat(&month, "Tool calls"), "3");
    assert_eq!(stat(&month, "Success rate"), "33.3%");
    assert_eq!(stat(&month, "Avg. duration"), "40 ms");
    assert!(month.contains("2 errors in the last 30 days"));
    assert_eq!(chosen(&month, "data-client"), "codex");

    // The query string of a page that sent the person here is not this page's.
    let elsewhere = home("?range=all&outcome=error&client=vim&page=3").await;
    assert_eq!(chosen(&elsewhere, "data-range"), "7d");
    assert_eq!(chosen(&elsewhere, "data-client"), "claude");
    assert_eq!(stat(&elsewhere, "Tool calls"), "2");
}

#[tokio::test]
async fn shows_no_rate_without_calls_to_compute_it_from() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |_| {}).await;

    // No call in the period.
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(stat(&page, "Tool calls"), "0");
    assert_eq!(stat(&page, "Success rate"), "—");
    assert_eq!(stat(&page, "Avg. duration"), "—");
    assert!(!page.contains("errors in the last"));
    let activity = element(&page, "data-section", "activity");
    assert!(text(activity).contains(
        "No tool calls in the last 14 days Make a tool call through the MCP gateway to see it here."
    ));
    assert!(!activity.contains("data-activity-total") && !activity.contains("data-call"));

    // Logging off: what was recorded before is counted, and says nothing of now.
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    create_mcp_call_log(&app, &token, Some(&mcp), |_| {}).await;
    change_settings(&app, |settings| settings.mcp_log_level = McpLogLevel::Off).await;
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(stat(&page, "Tool calls"), "1");
    assert_eq!(stat(&page, "Success rate"), "—");
    assert_eq!(stat(&page, "Avg. duration"), "—");
    // One call, and nothing before it to compare with: no change.
    let activity = element(&page, "data-section", "activity");
    assert_eq!(attribute(activity, "data-activity-total"), Some("1"));
    assert!(text(activity).contains("1 call · 0 errors"));
    assert!(!text(activity).contains("vs previous"));

    // Logging off and nothing recorded: the card says why it is empty.
    sqlx::query("delete from `mcp_call_logs`")
        .execute(&*app.core.db)
        .await
        .unwrap();
    let page = app.get("/").login_as(&admin).send().await.text();
    let activity = element(&page, "data-section", "activity");
    assert!(
        text(activity)
            .contains("Call logging is off. Enable logging in Settings to capture new calls.")
    );
    assert!(links(activity).contains(&("/settings".into(), "Open settings".into())));
}

/// What this person is in the Root Team, which the tests here work in.
async fn root_membership(app: &TestApp, user: &User) -> Membership {
    Team::membership(&*app.core.db, Team::ROOT_ID, user.id)
        .await
        .unwrap()
        .expect("a member of the Root Team")
}

#[tokio::test]
async fn counts_the_tools_of_the_mcps_that_listed_them() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let first = create_mcp(&app, admin.id, |_| {}).await;
    let second = create_mcp(&app, admin.id, |_| {}).await;
    let never_listed = create_mcp(&app, admin.id, |_| {}).await;
    let disabled = create_mcp(&app, admin.id, |mcp| mcp.enabled = false).await;
    let read = |counts: HashMap<i64, usize>, pending_approvals: i64| {
        let (app, admin) = (&app, &admin);
        async move {
            load(
                &app.state,
                admin,
                &root_membership(app, admin).await,
                HomeQuery::read(&Map::new()),
                Zone::Utc,
                pending_approvals,
                &counts,
            )
            .await
            .unwrap()
        }
    };

    // What the server answers until an MCP is asked for its tools, and the
    // page shows.
    assert!(app.state.known_tool_counts().is_empty());
    assert!(read(HashMap::new(), 0).await.tools.is_none());
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(
        kpi(&page, "Tools exposed"),
        ("—".into(), "listed on first use".into())
    );
    assert_eq!(stat(&page, "Tools exposed"), "—");
    assert!(!page.contains("wait for approval"));

    // The enabled MCPs that listed theirs, and nothing of the disabled one.
    let counts = HashMap::from([(first.id, 1_200), (second.id, 34), (disabled.id, 500)]);
    let home = read(counts, 2).await;
    let tools = home.tools.unwrap();
    assert_eq!((tools.tools, tools.mcps), (1_234, 2));
    assert_eq!(home.pending_approvals, 2);

    let tools = read(HashMap::from([(never_listed.id, 7)]), 1)
        .await
        .tools
        .unwrap();
    assert_eq!((tools.tools, tools.mcps), (7, 1));
}

#[tokio::test]
async fn sums_up_the_ready_mcps_when_there_are_many() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    for index in 0..5 {
        create_mcp(&app, admin.id, |mcp| {
            mcp.name = format!("Ready {index}");
            mcp.enabled = index != 4;
        })
        .await;
    }

    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(header(&page).1, "4 MCPs behind one endpoint.");
    assert_eq!(
        rows_of(&page, "mcps"),
        // Not all of them are enabled: the summary is not green, and has no badge.
        [(
            "5 MCPs".to_string(),
            "4 enabled · 1 disabled".to_string(),
            String::new()
        )]
    );
    assert!(find(&page, "data-section", "attention").is_none());
    // No token yet: the card says how to get one.
    let tokens = element(&page, "data-section", "tokens");
    assert!(text(tokens).contains("No access tokens yet"));
    assert!(tokens.contains("href=\"/tokens/new\""));

    let draft = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Draft".into();
        mcp.transport = McpTransport::Npm;
        mcp.status = McpStatus::Draft;
    })
    .await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Broken".into();
        mcp.status = McpStatus::Error;
    })
    .await;
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(
        rows_of(&page, "mcps"),
        [
            (
                "Broken".to_string(),
                "HTTP · connection failed".to_string(),
                "Error".to_string()
            ),
            (
                "Draft".into(),
                "npm · not tested yet".into(),
                "Draft".into()
            ),
            (
                "5 other MCPs".into(),
                "4 enabled · 1 disabled".into(),
                String::new()
            ),
        ]
    );
    assert!(
        element(&page, "data-section", "mcps")
            .contains(&format!("href=\"/mcps/{}/edit\"", draft.id))
    );
    // A draft is not an error: only the broken one asks for attention.
    assert_eq!(
        text(element(&page, "data-section", "attention")),
        "Broken is in error ›"
    );

    // One enabled MCP, and none.
    sqlx::query("update `mcps` set `enabled` = 0 where `name` != 'Ready 0'")
        .execute(&*app.core.db)
        .await
        .unwrap();
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(header(&page).1, "1 MCP behind one endpoint.");
    sqlx::query("update `mcps` set `enabled` = 0")
        .execute(&*app.core.db)
        .await
        .unwrap();
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(header(&page).1, "No MCP is enabled right now.");
}

#[tokio::test]
async fn cuts_the_activity_in_the_days_of_the_viewer() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let mcp = create_mcp(&app, admin.id, |_| {}).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    create_mcp_call_log(&app, &token, Some(&mcp), |_| {}).await;
    // Fourteen hours ahead of UTC: another day for most of the day.
    let kiritimati = Utc::now().with_timezone(&chrono_tz::Pacific::Kiritimati);
    let today_in = |page: &str, day: String| {
        let activity = element(page, "data-section", "activity").to_string();
        activity.contains(&format!("aria-label=\"{day}: 1\""))
    };

    // Drawn in UTC, without anything that names another zone.
    let page = app.get("/").login_as(&admin).send().await.text();
    assert!(text(&page).contains("Tool calls · last 14 days · UTC"));
    assert!(today_in(&page, Utc::now().format("%-d %b").to_string()));

    // The zone the address names.
    let page = app
        .get("/?timeZone=Pacific%2FKiritimati")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert!(text(&page).contains("Tool calls · last 14 days · Pacific/Kiritimati"));
    assert!(today_in(&page, kiritimati.format("%-d %b").to_string()));

    // The zone the session remembers, from the pages of the server.
    let mut remembered = Map::new();
    remembered.insert("timeZone".into(), json!("Pacific/Kiritimati"));
    let page = app
        .get("/")
        .login_as(&admin)
        .session(remembered)
        .send()
        .await
        .text();
    assert!(text(&page).contains("· Pacific/Kiritimati"));

    // The offset Prism's client keeps of the browser, without a name.
    let page = app
        .get("/")
        .login_as(&admin)
        .cookie("prism_tz", "50400")
        .send()
        .await
        .text();
    assert!(text(&page).contains("Tool calls · last 14 days · +14:00"));
    assert!(today_in(&page, kiritimati.format("%-d %b").to_string()));

    // A zone nobody knows is UTC.
    let page = app
        .get("/?timeZone=Mars%2FOlympus")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert!(text(&page).contains("Tool calls · last 14 days · UTC"));
}

#[tokio::test]
async fn says_when_the_gateway_has_no_public_address() {
    let app = TestApp::with_config(|config| config.app_url = None).await;
    let admin = create_admin(&app).await;
    create_mcp(&app, admin.id, |_| {}).await;

    let page = app.get("/").login_as(&admin).send().await.text();
    let card = element(&page, "data-section", "endpoint");
    assert_eq!(
        text(element(card, "data-badge", "warning")),
        "APP_URL not set"
    );
    assert!(text(card).contains("Configure APP_URL to reveal the gateway URL."));
    assert!(!card.contains("data-gateway-url") && !text(card).contains("Online"));
    // The install dialog still explains how to connect with a token.
    assert!(card.contains("href=\"/tokens?install=1&amp;client=claude\""));
    // The shell says it too, once.
    assert_eq!(
        text(&page)
            .matches("Set APP_URL to enable public links")
            .count(),
        1
    );
}

#[tokio::test]
async fn greets_by_the_first_name_when_there_is_one() {
    let app = TestApp::new().await;
    let mut admin = create_admin(&app).await;
    create_mcp(&app, admin.id, |_| {}).await;

    admin.full_name = Some("  Ada   Lovelace ".into());
    admin.save(&*app.core.db).await.unwrap();
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(header(&page).0, "Welcome back, Ada.");

    admin.full_name = None;
    admin.save(&*app.core.db).await.unwrap();
    let page = app.get("/").login_as(&admin).send().await.text();
    assert_eq!(header(&page).0, "Welcome back.");

    // A name is text, whatever it holds.
    admin.full_name = Some("<b>Bobby</b> Tables".into());
    admin.save(&*app.core.db).await.unwrap();
    let page = app.get("/").login_as(&admin).send().await.text();
    assert!(page.contains("aria-level=\"1\">Welcome back, &lt;b&gt;Bobby&lt;/b&gt;.</div>"));
}
