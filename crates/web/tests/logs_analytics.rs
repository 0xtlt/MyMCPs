//! Port of `tests/functional/logs_analytics.spec.ts`, of the Logs page case
//! of `hardening_gateway_mcp.spec.ts`, and of what the server does in
//! `tests/browser/analytics_custom_range.spec.ts` and `date_formatting.spec.ts`.
//!
//! The specs asserted the props handed to the React pages. These assert the
//! same facts on the first paint of the PrismSDK screens (`crate::live`):
//! the text a person reads and the `data-*` marks the screens put on it.

mod support;

use chrono::{DateTime, Duration, DurationRound, TimeZone, Utc};
use chrono_tz::Europe::Paris;
use http::StatusCode;
use mymcps_core::Timestamp;
use mymcps_core::models::{CallErrorCategory, CallOutcome, InstanceSetting, McpLogLevel};
use mymcps_web::routes::analytics::{Range, Unit, Zone, buckets, range_config, resolve_time_zone};
use mymcps_web::testing::factories::{create_admin, create_mcp, create_member};
use mymcps_web::testing::{TestApp, screens};
use serde_json::{Value, json};
use support::*;

fn instant(iso: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(iso)
        .unwrap_or_else(|_| panic!("{iso} is not an instant"))
        .with_timezone(&Utc)
}

/// An instant as the address of a custom range carries it.
fn address_instant(time: DateTime<Utc>) -> String {
    time.format("%Y-%m-%dT%H:%MZ").to_string()
}

async fn turn_logging_off(app: &TestApp) {
    let mut settings = InstanceSetting::current(&*app.core.db).await.unwrap();
    settings.mcp_log_level = McpLogLevel::Off;
    settings.save(&*app.core.db).await.unwrap();
}

/// The value of a field of the custom range form (`data-testid="custom-…"`).
fn input_value(page: &str, name: &str) -> String {
    let mark = format!(" data-testid=\"custom-{name}\"");
    let at = page
        .find(&mark)
        .unwrap_or_else(|| panic!("no field {name}"));
    let start = page[..at].rfind('<').unwrap();
    let tag = &page[start..at + page[at..].find('>').unwrap()];
    screens::inner_text(screens::attribute(tag, "value").unwrap_or(""))
}

/// The periods of the timeline, as (label, calls, errors): the chart's
/// `data-timeline`, which the screen writes for whoever reads it without
/// the chart.
fn timeline_of(page: &str) -> Vec<(String, String, String)> {
    let timeline = screens::attribute(page, "data-timeline").expect("a timeline");
    screens::inner_text(timeline)
        .split(';')
        .map(|period| {
            let parts: Vec<&str> = period.split('|').collect();
            (
                parts[0].to_string(),
                parts[1].to_string(),
                parts[2].to_string(),
            )
        })
        .collect()
}

/// The figure of the KPI card under this label. A figure that is not known
/// ("—") is marked empty, and only that one.
fn metric(page: &str, label: &str) -> String {
    let card = screens::element(page, "data-kpi", label);
    let (state, value) = screens::all(card, "data-kpi-value")
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("no figure for {label}"));
    let value = screens::text(value);
    assert_eq!(state == "empty", value == "—", "{label}: {state}");
    value
}

/// The calls the list shows, as the text of the cells of each row.
fn log_rows(page: &str) -> Vec<Vec<String>> {
    table_rows(page, "data-table=\"logs\"")
}

/// The text of the element carrying `name="value"`.
fn text_at(page: &str, name: &str, value: &str) -> String {
    screens::text(screens::element(page, name, value))
}

/// The banners of some markup, as (title, what it says).
fn banners(markup: &str) -> Vec<(String, String)> {
    screens::all(markup, "data-banner")
        .into_iter()
        .map(|(_, banner)| {
            let title = screens::text(screens::element(banner, "data-banner-title", ""));
            let all = screens::text(banner);
            let body = all.strip_prefix(&title).unwrap_or(&all).trim().to_string();
            (title, body)
        })
        .collect()
}

/// The chip of the period and the one it names: `data-range` and its text.
fn range_chip(page: &str) -> (String, String) {
    let (range, chip) = screens::all(page, "data-range")
        .into_iter()
        .next()
        .expect("a range chip");
    (range, screens::text(chip))
}

/// The address of the applied custom range (`data-custom-range`) and how
/// the page names it.
fn custom_range(page: &str) -> Option<(String, String)> {
    screens::all(page, "data-custom-range")
        .into_iter()
        .next()
        .map(|(address, label)| (address.replace("&amp;", "&"), screens::text(label)))
}

/// The call as JSON, as "Copy as JSON" copies it.
fn call_json(page: &str) -> Value {
    let json = screens::attribute(page, "data-call-json").expect("a call to copy");
    serde_json::from_str(&screens::inner_text(json)).unwrap()
}

/// A date of a custom range as the page writes it: `29/03/2026`.
fn day_first_date(date: &str) -> String {
    let parts: Vec<&str> = date.split('-').collect();
    format!("{}/{}/{}", parts[2], parts[1], parts[0])
}

#[tokio::test]
async fn restricts_logs_and_analytics_to_admins() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let member = create_member(&app).await;

    let anonymous = app.get("/logs").send().await;
    assert_eq!(anonymous.status, StatusCode::FOUND);
    assert_eq!(anonymous.redirect_path().as_deref(), Some("/login"));

    for path in ["/logs", "/analytics"] {
        let refused = app.get(path).login_as(&member).send().await;
        assert_eq!(refused.status, StatusCode::FOUND, "{path}");
        assert_eq!(refused.redirect_path().as_deref(), Some("/"), "{path}");
        assert_eq!(
            refused.flashed("error"),
            Some(json!("Admin access required"))
        );
    }

    for (path, title) in [("/logs", "Logs"), ("/analytics", "Analytics")] {
        let response = app.get(path).login_as(&admin).send().await;
        assert_eq!(response.status, StatusCode::OK, "{path}");
        let page = response.text();
        assert!(screens::is_live(&page), "{path}");
        screens::element(&page, "data-screen", &title.to_lowercase());
        assert_eq!(screens::heading(&page, 1), title);
    }
}

#[tokio::test]
async fn filters_logs_and_returns_the_selected_detail() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |token| {
        token.name = "Agent token".into();
        token.token_prefix = "mcp_agent".into();
    })
    .await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Search MCP".into();
        mcp.slug = "search".into();
    })
    .await;
    create_mcp_call_log(&app, &token, Some(&mcp), |log| {
        log.requested_tool_name = "search__ok".into();
    })
    .await;
    let failed = create_mcp_call_log(&app, &token, Some(&mcp), |log| {
        log.outcome = CallOutcome::Error;
        log.requested_tool_name = "search__fail".into();
        log.tool_name = Some("fail".into());
        log.error_category = Some(CallErrorCategory::ToolError);
        log.error_summary = Some("Upstream tool returned an error".into());
        log.caller_ip = Some("192.0.2.12".into());
        log.arguments_captured = true;
        log.arguments = Some(json!({ "query": "private value" }).to_string());
        log.response_captured = true;
        log.response =
            Some(json!({ "content": [{ "type": "text", "text": "private result" }] }).to_string());
    })
    .await;
    let filters = "/logs?range=all&outcome=error&mcp=search&token=mcp_agent";

    // One call passes the filters, on a page of 25.
    let list = app.get(filters).login_as(&admin).send().await;
    assert_eq!(list.status, StatusCode::OK);
    let list = list.text();
    let rows = log_rows(&list);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0][1..],
        ["Search MCP", "fail", "Agent token", "Error", "25 ms"]
    );
    assert!(screens::find(&list, "data-log", &failed.id.to_string()).is_some());
    assert!(!list.contains("search__ok"));
    assert!(screens::find(&list, "data-section", "call-details").is_none());

    let response = app
        .get(&format!("{filters}&logId={}", failed.id))
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();

    // The filters, as the chips show them.
    assert_eq!(range_chip(&page), ("all".into(), "All retained".into()));
    for (name, value, chip) in [
        ("data-outcome", "error", "Outcome: Error"),
        ("data-mcp", "search", "MCP: Search MCP"),
        ("data-token", "mcp_agent", "Access token: Agent token"),
    ] {
        assert_eq!(text_at(&page, name, value), chip, "{name}");
    }
    assert_eq!(text_at(&page, "data-testid", "logs-range"), "1–1 of 1");
    assert_eq!(text_at(&page, "data-page-size", "25"), "25 per page");
    // The list keeps the call it opened, marked as the current one.
    let row = screens::element(&page, "data-log", &failed.id.to_string());
    assert!(row.contains("data-current=\"true\""));
    assert!(row.contains("role=\"button\""));
    assert_eq!(log_rows(&page).len(), 1);

    // Its details are open beside the list, with what was captured.
    let panel = screens::element(&page, "data-section", "call-details");
    assert_eq!(
        screens::attribute(panel, "data-call"),
        Some(failed.id.to_string().as_str())
    );
    let details = screens::text(panel);
    for shown in [
        "search__fail",
        "Agent token (mcp_agent…)",
        "192.0.2.12",
        "Tool error",
        "Upstream tool returned an error",
        "\"query\": \"private value\"",
        "\"text\": \"private result\"",
    ] {
        assert!(details.contains(shown), "{shown}");
    }
    assert!(panel.contains(&format!("href=\"/mcps/{}/edit\"", mcp.id)));
    // The call as JSON, for the copy button.
    let copied = call_json(panel);
    assert_eq!(copied["id"], json!(failed.id));
    assert_eq!(copied["callerIp"], json!("192.0.2.12"));
    assert_eq!(copied["errorCategory"], json!("tool_error"));
    assert_eq!(copied["arguments"], json!({ "query": "private value" }));
    assert_eq!(
        copied["response"],
        json!({ "content": [{ "type": "text", "text": "private result" }] })
    );
}

#[tokio::test]
async fn validates_and_normalizes_log_query_parameters_with_vine() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    // One call, so that the list has its footer.
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    create_mcp_call_log(&app, &token, None, |_| {}).await;

    let blank_filters = app
        .get("/logs?outcome=&mcp=&token=")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(blank_filters.status, StatusCode::OK);
    let page = blank_filters.text();
    assert_eq!(range_chip(&page).0, "24h");
    for all in ["outcome", "mcp", "token"] {
        assert!(
            screens::find(&page, &format!("data-{all}"), "all").is_some(),
            "{all}"
        );
    }
    // Nothing is filtered on: there is nothing to clear.
    assert!(screens::find(&page, "data-action", "clear-filters").is_none());
    assert_eq!(text_at(&page, "data-page-size", "25"), "25 per page");
    assert!(
        screens::attribute(&page, "data-timezone-label")
            .unwrap()
            .starts_with("UTC (")
    );

    let selected_page_size = app
        .get("/logs?pageSize=10&timeZone=Europe/Paris")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(selected_page_size.status, StatusCode::OK);
    let page = selected_page_size.text();
    assert!(
        screens::attribute(&page, "data-timezone-label")
            .unwrap()
            .starts_with("Europe/Paris (UTC+0")
    );
    assert_eq!(text_at(&page, "data-page-size", "10"), "10 per page");

    for (query, field) in [("range=invalid", "range"), ("pageSize=30", "pageSize")] {
        let invalid = app
            .get(&format!("/logs?{query}"))
            .login_as(&admin)
            .send()
            .await;
        assert_eq!(invalid.status, StatusCode::FOUND, "{query}");
        let errors = invalid.flashed("errors").unwrap();
        assert!(errors.get(field).is_some(), "{query}: {errors}");
    }
}

#[tokio::test]
async fn builds_the_mcp_filter_of_the_logs_page_from_the_mcps_that_exist() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Search MCP".into();
        mcp.slug = "search".into();
    })
    .await;
    create_mcp_call_log(&app, &token, None, |log| {
        log.mcp_slug = Some("made-up-by-a-caller".into());
        log.requested_tool_name = "made-up-by-a-caller__tool".into();
        log.tool_name = Some("tool".into());
        log.outcome = CallOutcome::Error;
        log.error_category = Some(CallErrorCategory::DisallowedMcp);
        log.duration_ms = 1;
    })
    .await;

    let response = app.get("/logs?range=all").login_as(&admin).send().await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();
    assert_eq!(text_at(&page, "data-testid", "logs-range"), "1–1 of 1");
    // All MCPs, then the one registered.
    let chip = screens::element(&page, "data-mcp", "all");
    assert_eq!(screens::text(chip), "MCP");
    assert_eq!(screens::attribute(chip, "data-choices"), Some("search"));
    // The slug a caller made up is in the list of calls, not among the filters.
    assert!(!chip.contains("made-up-by-a-caller"));
    assert_eq!(log_rows(&page)[0][1], "made-up-by-a-caller");
}

#[tokio::test]
async fn calculates_analytics_metrics_buckets_and_breakdowns() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |token| {
        token.name = "Analytics token".into();
    })
    .await;
    let mcp = create_mcp(&app, admin.id, |mcp| {
        mcp.name = "Analytics MCP".into();
        mcp.slug = "analytics-mcp".into();
    })
    .await;
    create_mcp_call_log(&app, &token, Some(&mcp), |log| log.duration_ms = 100).await;
    create_mcp_call_log(&app, &token, Some(&mcp), |log| {
        log.outcome = CallOutcome::Error;
        log.error_category = Some(CallErrorCategory::ToolError);
        log.duration_ms = 300;
    })
    .await;

    let response = app
        .get("/analytics?range=7d&timeZone=Europe/Paris")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();

    assert_eq!(range_chip(&page), ("7d".into(), "Last 7 days".into()));
    assert_eq!(
        screens::attribute(&page, "data-timezone"),
        Some("Europe/Paris")
    );
    assert!(
        screens::text(&page)
            .contains("Successful and failed tool-call attempts in Europe/Paris (UTC+0")
    );
    assert_eq!(metric(&page, "Tool calls"), "2");
    assert_eq!(metric(&page, "Success rate"), "50.0%");
    assert_eq!(metric(&page, "Error rate"), "50.0%");
    assert_eq!(metric(&page, "Avg. duration"), "200 ms");
    assert_eq!(
        table_rows(&page, "data-table=\"top-mcps\""),
        [["Analytics MCP", "2", "1", "200 ms"]]
    );
    assert_eq!(
        table_rows(&page, "data-table=\"top-tools\""),
        [["echo", "2", "1", "200 ms"]]
    );
    assert_eq!(
        table_rows(&page, "data-table=\"top-tokens\""),
        [["Analytics token", "2", "1", "200 ms"]]
    );
    // The three rankings scroll sideways on a narrow screen.
    for ranking in ["top-mcps", "top-tools", "top-tokens"] {
        let table = page.find(&format!(" data-table=\"{ranking}\"")).unwrap();
        let scroll = page[..table].rfind("data-kind=\"scroll\"").unwrap();
        assert!(page[scroll..table].len() < 200, "{ranking}");
    }

    // The last of the seven days is today in Paris, and holds both calls.
    let today = Utc::now().with_timezone(&Paris);
    let timeline = timeline_of(&page);
    assert_eq!(timeline.len(), 7);
    assert_eq!(
        timeline[6],
        (
            today.format("%-d %b").to_string(),
            "2".to_string(),
            "1".to_string()
        )
    );
    assert!(
        timeline[..6]
            .iter()
            .all(|(_, calls, errors)| calls == "0" && errors == "0")
    );
    let (_, zone) = resolve_time_zone(Some("Europe/Paris"));
    let config = range_config(Range::Days7, zone, None, None, Utc::now());
    let midnight = Paris
        .from_local_datetime(&today.date_naive().and_hms_opt(0, 0, 0).unwrap())
        .unwrap();
    assert_eq!(
        buckets(&config).last().unwrap().start.utc(),
        midnight.with_timezone(&Utc)
    );
}

#[tokio::test]
async fn filters_analytics_by_an_exact_custom_time_range() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |token| {
        token.name = "Custom range token".into();
    })
    .await;
    let custom_start = Utc::now().duration_trunc(Duration::hours(1)).unwrap() - Duration::hours(6)
        + Duration::minutes(30);
    let custom_end = custom_start + Duration::hours(4);
    for (created_at, duration_ms, outcome) in [
        (
            custom_start - Duration::minutes(1),
            50,
            CallOutcome::Success,
        ),
        (custom_start, 100, CallOutcome::Success),
        (custom_end - Duration::minutes(1), 300, CallOutcome::Error),
        (custom_end, 500, CallOutcome::Success),
    ] {
        create_mcp_call_log(&app, &token, None, |log| {
            log.duration_ms = duration_ms;
            log.outcome = outcome;
            log.created_at = Timestamp::from(created_at);
        })
        .await;
    }

    let start = address_instant(custom_start);
    let end = address_instant(custom_end);
    let address = format!(
        "/analytics?range=custom&start={}&end={}&timeZone=Europe%2FParis",
        start.replace(':', "%3A"),
        end.replace(':', "%3A")
    );
    let response = app.get(&address).login_as(&admin).send().await;
    assert_eq!(response.status, StatusCode::OK);
    let page = response.text();

    assert_eq!(range_chip(&page), ("custom".into(), "Custom range".into()));
    assert_eq!(metric(&page, "Tool calls"), "2");
    assert_eq!(metric(&page, "Success rate"), "50.0%");
    assert_eq!(metric(&page, "Error rate"), "50.0%");
    assert_eq!(metric(&page, "Avg. duration"), "200 ms");

    // Four hours, by the hour, from the start to the minute.
    let timeline = timeline_of(&page);
    let local = |time: DateTime<Utc>| time.with_timezone(&Paris);
    assert_eq!(
        timeline
            .iter()
            .map(|(_, calls, _)| calls.as_str())
            .collect::<Vec<_>>(),
        ["1", "0", "0", "1"]
    );
    assert_eq!(
        timeline[0].0,
        local(custom_start).format("%H:%M").to_string()
    );
    assert_eq!(
        timeline[3].0,
        local(custom_end - Duration::hours(1))
            .format("%H:%M")
            .to_string()
    );
    // The range itself: its address, and its bounds on the clock of its zone.
    assert_eq!(
        custom_range(&page),
        Some((
            address,
            format!(
                "{} – {}",
                local(custom_start).format("%d/%m/%Y %H:%M"),
                local(custom_end).format("%d/%m/%Y %H:%M")
            )
        ))
    );
}

#[tokio::test]
async fn keeps_custom_instants_exact_across_daylight_saving_transitions() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let (_, zone) = resolve_time_zone(Some("Europe/Paris"));
    let address = |start: &str, end: &str| {
        format!(
            "/analytics?range=custom&start={}&end={}&timeZone=Europe%2FParis",
            start.replace(':', "%3A").replace('+', "%2B"),
            end.replace(':', "%3A").replace('+', "%2B")
        )
    };
    let analytics = |start: &str, end: &str| {
        let path = address(start, end);
        let (app, admin) = (&app, &admin);
        async move { app.get(&path).login_as(admin).send().await }
    };

    for (start, end, local_start, local_end, dates, times) in [
        (
            "2026-03-29T00:30Z",
            "2026-03-29T01:30Z",
            "2026-03-29T01:30+01:00",
            "2026-03-29T03:30+02:00",
            ("2026-03-29", "2026-03-29"),
            ("01:30", "03:30"),
        ),
        (
            "2026-10-25T00:30Z",
            "2026-10-25T01:30Z",
            "2026-10-25T02:30+02:00",
            "2026-10-25T02:30+01:00",
            ("2026-10-25", "2026-10-25"),
            ("02:30", "02:30"),
        ),
    ] {
        let config = range_config(Range::Custom, zone, Some(start), Some(end), Utc::now());
        assert_eq!(config.range, Range::Custom);
        assert_eq!(config.start.to_iso(), local_start);
        assert_eq!(config.end.to_iso(), local_end);
        assert_eq!(buckets(&config).len(), 1);

        let response = analytics(start, end).await;
        assert_eq!(response.status, StatusCode::OK);
        let page = response.text();
        assert_eq!(range_chip(&page).0, "custom", "{start}");
        assert_eq!(
            screens::attribute(&page, "data-timezone"),
            Some("Europe/Paris")
        );
        // The same two instants, named on the clock of Paris.
        assert_eq!(
            custom_range(&page),
            Some((
                address(start, end),
                format!(
                    "{} {} – {} {}",
                    day_first_date(dates.0),
                    times.0,
                    day_first_date(dates.1),
                    times.1
                )
            )),
            "{start}"
        );
    }

    // A range the page cannot use is answered with the last 7 days.
    for (start, end) in [
        // No offset, in the hour the clocks skip.
        ("2026-03-29T02:30", "2026-03-29T03:30"),
        // Half a second past the boundary.
        ("2026-03-29T00:30:00.500Z", "2026-03-29T01:30:00.500Z"),
        ("not-a-date+01:00", "2026-03-29T03:30+02:00"),
        ("2026-03-29T03:30+02:00", "2026-03-29T01:30+01:00"),
        ("2025-01-01T00:00Z", "2026-01-02T00:00Z"),
        ("2026-03-29T00:30:00.0001Z", "2026-03-29T01:30Z"),
    ] {
        let response = analytics(start, end).await;
        assert_eq!(response.status, StatusCode::OK, "{start}");
        let page = response.text();
        assert_eq!(
            range_chip(&page),
            ("7d".into(), "Last 7 days".into()),
            "{start}"
        );
        assert_eq!(custom_range(&page), None, "{start}");
        let config = range_config(Range::Custom, zone, Some(start), Some(end), Utc::now());
        assert_eq!(
            (config.range, config.unit, config.count),
            (Range::Days7, Unit::Day, 7)
        );
    }
}

/// A clock, a zone, a range and the two bounds of a custom one, then the answer.
type RangeCase = (
    String,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    String,
);

/// What `analytics_controller.ts` answered, with Luxon, for some six hundred
/// clocks, zones and ranges: `rangeConfig` and its buckets were run in Node
/// with `Settings.now` fixed, and each answer written as
/// `zone range unit count start end firstBucket lastBucket sumOfBucketBounds`.
#[test]
fn cuts_periods_and_buckets_as_luxon_did() {
    let cases: Vec<RangeCase> =
        serde_json::from_str(include_str!("fixtures/analytics_ranges.json")).unwrap();
    assert!(cases.len() > 400);

    for (now, zone_input, range, start, end, expected) in cases {
        let (time_zone, zone) = resolve_time_zone(zone_input.as_deref());
        let config = range_config(
            Range::parse(&range).unwrap(),
            zone,
            start.as_deref(),
            end.as_deref(),
            instant(&now),
        );
        let buckets = buckets(&config);
        let edge = |bucket: &mymcps_web::routes::analytics::Bucket| {
            format!(
                "{}@{}-{}",
                bucket.label,
                bucket.start.seconds(),
                bucket.end.seconds()
            )
        };
        let sum: i64 = buckets
            .iter()
            .map(|bucket| bucket.start.seconds() + bucket.end.seconds())
            .sum();
        let answer = format!(
            "{time_zone} {} {} {} {} {} {} {} {sum}",
            config.range.as_str(),
            config.unit.as_str(),
            config.count,
            config.start.to_iso(),
            config.end.to_iso(),
            edge(&buckets[0]),
            edge(buckets.last().unwrap()),
        );
        assert_eq!(
            answer,
            day_first(&expected),
            "now {now}, zone {zone_input:?}, range {range}, from {start:?} to {end:?}"
        );
        assert_eq!(buckets.len(), config.count);
    }
}

/// Luxon labelled a day month first ("Oct 2"); the page labels it day first
/// ("2 Oct"), as it writes every other date.
fn day_first(answer: &str) -> String {
    let words: Vec<&str> = answer.split(' ').collect();
    if words[2] != "day" {
        return answer.to_string();
    }
    let label = |month: &str, rest: &str| {
        let (day, bounds) = rest.split_once('@').unwrap();
        format!("{day} {month}@{bounds}")
    };
    [
        words[..6].join(" "),
        label(words[6], words[7]),
        label(words[8], words[9]),
        words[10..].join(" "),
    ]
    .join(" ")
}

#[tokio::test]
async fn shows_times_in_the_zone_of_the_page() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |token| {
        token.name = "Date log token".into();
    })
    .await;
    create_mcp_call_log(&app, &token, None, |log| {
        log.requested_tool_name = "date__format".into();
        log.created_at = Timestamp::from(instant("2035-09-06T23:30:00Z"));
    })
    .await;
    let time = |page: &str| text_at(page, "data-at", "2035-09-06T23:30:00.000Z");
    let label = |page: &str| {
        screens::attribute(page, "data-timezone-label")
            .unwrap()
            .to_string()
    };

    let paris = app
        .get("/logs?range=all&timeZone=Europe%2FParis")
        .login_as(&admin)
        .send()
        .await
        .text();
    // Day first, to the second, on the clock of the zone that was asked for.
    assert_eq!(time(&paris), "07/09/2035, 01:30:00");
    assert!(label(&paris).starts_with("Europe/Paris (UTC+0"));
    assert!(screens::text(&paris).contains("Times shown in Europe/Paris (UTC+0"));

    let utc = app
        .get("/logs?range=all")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(time(&utc), "06/09/2035, 23:30:00");
    assert_eq!(label(&utc), "UTC (UTC+00:00)");

    // Without a zone in the address, the browser's own offset applies.
    let browser = app
        .get("/logs?range=all")
        .login_as(&admin)
        .cookie("prism_tz", "7200")
        .send()
        .await
        .text();
    assert_eq!(time(&browser), "07/09/2035, 01:30:00");
    assert_eq!(label(&browser), "+02:00 (UTC+02:00)");

    // A zone nobody knows is UTC.
    let unknown = app
        .get("/logs?range=all&timeZone=Mars%2FOlympus")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(label(&unknown), "UTC (UTC+00:00)");
    assert_eq!(time(&unknown), "06/09/2035, 23:30:00");
    assert_eq!(Zone::parse("Mars/Olympus"), None);
}

#[tokio::test]
async fn pages_through_the_calls() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    let now = Utc::now();
    for index in 0..30 {
        create_mcp_call_log(&app, &token, None, |log| {
            log.requested_tool_name = format!("test__tool_{index:02}");
            log.tool_name = None;
            log.created_at = Timestamp::from(now - Duration::minutes(index));
        })
        .await;
    }
    let button = |page: &str, label: &str| screens::element(page, "aria-label", label).to_string();

    let first = app.get("/logs").login_as(&admin).send().await.text();
    assert_eq!(text_at(&first, "data-testid", "logs-range"), "1–25 of 30");
    let rows = log_rows(&first);
    assert_eq!(rows.len(), 25);
    // The most recent first; a call without a tool shows the name that was asked for.
    assert_eq!(rows[0][2], "test__tool_00");
    assert_eq!(rows[24][2], "test__tool_24");
    assert!(button(&first, "Previous page").contains("aria-disabled=\"true\""));
    assert!(!button(&first, "Next page").contains("aria-disabled"));

    let second = app
        .get("/logs?pageSize=10&page=2&timeZone=Europe%2FParis")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(text_at(&second, "data-testid", "logs-range"), "11–20 of 30");
    let rows = log_rows(&second);
    assert_eq!(rows.len(), 10);
    assert_eq!(rows[0][2], "test__tool_10");
    assert!(!button(&second, "Previous page").contains("aria-disabled"));
    assert!(!button(&second, "Next page").contains("aria-disabled"));
    // A row opens the details of its call.
    let row = screens::all(&second, "data-log").remove(0).1;
    assert!(row.contains("role=\"button\"") && row.contains("aria-label=\"Call details, "));
    // Every page size the old page offered.
    let size = screens::element(&second, "data-page-size", "10");
    assert_eq!(
        screens::attribute(size, "data-choices"),
        Some("10,25,50,100")
    );
    assert_eq!(screens::text(size), "10 per page");

    // Past the last page there is nothing to list.
    let beyond = app.get("/logs?page=9").login_as(&admin).send().await.text();
    assert!(screens::text(&beyond).contains("No calls in this view"));
    let huge = app
        .get("/logs?page=99999999999999999999999")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(huge.status, StatusCode::OK);
    assert!(screens::text(&huge.text()).contains("No calls in this view"));
}

#[tokio::test]
async fn leaves_out_the_calls_before_the_period() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    let now = Utc::now();
    for (name, age) in [
        ("an_hour_old", Duration::hours(1)),
        ("two_days_old", Duration::days(2)),
        ("ten_days_old", Duration::days(10)),
    ] {
        create_mcp_call_log(&app, &token, None, |log| {
            log.tool_name = Some(name.into());
            log.created_at = Timestamp::from(now - age);
        })
        .await;
    }
    let tools = |page: String| -> Vec<String> {
        log_rows(&page)
            .into_iter()
            .map(|cells| cells[2].clone())
            .collect()
    };

    let day = app.get("/logs").login_as(&admin).send().await.text();
    assert_eq!(tools(day), ["an_hour_old"]);
    let week = app
        .get("/logs?range=7d")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(tools(week), ["an_hour_old", "two_days_old"]);
    for range in ["30d", "all"] {
        let page = app
            .get(&format!("/logs?range={range}"))
            .login_as(&admin)
            .send()
            .await
            .text();
        assert_eq!(
            tools(page),
            ["an_hour_old", "two_days_old", "ten_days_old"],
            "{range}"
        );
    }
}

#[tokio::test]
async fn says_when_no_call_matches_and_when_logging_is_off() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let empty = app.get("/logs").login_as(&admin).send().await.text();
    let state = screens::text(screens::element(&empty, "data-empty-state", ""));
    assert!(state.contains(
        "No calls in this view Change the filters or make a tool call through the MCP gateway."
    ));
    assert!(!empty.contains("<table"));
    assert!(!empty.contains("Call logging is off"));
    // Nothing is filtered on: the empty state has no filter to clear.
    assert!(!empty.contains("Clear filters"));

    // A filter on a value that is in no menu stays on its chip, and can be cleared.
    let filtered = app
        .get("/logs?range=7d&outcome=error&mcp=gone")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert!(screens::text(&filtered).contains("No calls in this view"));
    assert_eq!(
        text_at(&filtered, "data-outcome", "error"),
        "Outcome: Error"
    );
    let chip = screens::element(&filtered, "data-mcp", "gone");
    assert_eq!(screens::text(chip), "MCP: gone");
    assert_eq!(screens::attribute(chip, "data-choices"), Some("gone"));
    assert_eq!(
        text_at(&filtered, "data-action", "clear-filters"),
        "Clear filters"
    );

    turn_logging_off(&app).await;
    let logs = app.get("/logs").login_as(&admin).send().await.text();
    assert_eq!(
        banners(screens::element(&logs, "data-section", "logging-off")),
        [(
            "Call logging is off".to_string(),
            "Existing records remain available until retention removes them. Enable logging in Settings to capture new calls.".to_string()
        )]
    );
    let analytics = app.get("/analytics").login_as(&admin).send().await.text();
    assert_eq!(
        banners(screens::element(&analytics, "data-section", "logging-off")),
        [(
            "Call logging is off".to_string(),
            "Analytics includes retained records only. Enable logging in Settings to collect new data.".to_string()
        )]
    );
}

#[tokio::test]
async fn opens_the_details_of_a_call_from_its_address() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    let call = create_mcp_call_log(&app, &token, None, |log| {
        log.arguments_captured = true;
        log.response_captured = true;
    })
    .await;
    let get = |path: String| {
        let (app, admin) = (&app, &admin);
        async move { app.get(&path).login_as(admin).send().await }
    };

    // The list, then the details of a call beside it: the same page, kept
    // current over the socket rather than fetched in parts.
    let list = get("/logs?range=7d".into()).await;
    assert_eq!(list.status, StatusCode::OK);
    assert_eq!(list.header("cache-control"), Some("no-store"));
    let content = list.text();
    assert!(screens::is_live(&content));
    assert!(screens::find(&content, "data-log", &call.id.to_string()).is_some());
    assert!(screens::find(&content, "data-section", "call-details").is_none());

    let details = get(format!("/logs?range=7d&logId={}", call.id)).await;
    assert_eq!(details.status, StatusCode::OK);
    assert_eq!(details.header("cache-control"), Some("no-store"));
    let page = details.text();
    let panel = screens::element(&page, "data-section", "call-details");
    assert_eq!(screens::heading(panel, 2), "Call details");
    let badge = screens::all(panel, "data-badge").remove(0);
    assert_eq!(
        (badge.0.as_str(), screens::text(badge.1).as_str()),
        ("success", "Success")
    );
    // Capture was on, and the call had neither arguments nor an answer.
    let text = screens::text(panel);
    assert!(text.contains("No arguments supplied"));
    assert!(text.contains("No MCP response received"));
    assert!(!text.contains("Arguments were not captured"));
    // The MCP of the call is not registered: there is nothing to open.
    assert!(!text.contains("Open MCP"));
    assert!(text.contains("Copy as JSON"));
    // Closing the details keeps the list where it was.
    assert!(screens::find(panel, "data-action", "close-details").is_some());
    let row = screens::element(&page, "data-log", &call.id.to_string());
    assert!(row.contains("data-current=\"true\""));

    // A call the retention removed meanwhile.
    let gone = get("/logs?logId=987654".into()).await;
    assert_eq!(gone.status, StatusCode::OK);
    let gone = gone.text();
    let panel = screens::element(&gone, "data-section", "call-details");
    assert_eq!(screens::attribute(panel, "data-call"), Some("gone"));
    assert!(screens::text(panel).contains("This call is no longer in the log"));
    assert!(!gone.contains("data-current=\"true\""));
}

#[tokio::test]
async fn tells_what_was_not_captured_of_a_call() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    let metadata_only = create_mcp_call_log(&app, &token, None, |log| {
        log.outcome = CallOutcome::Error;
        log.error_category = Some(CallErrorCategory::UpstreamException);
    })
    .await;
    let unreadable = create_mcp_call_log(&app, &token, None, |log| {
        log.arguments_captured = true;
        log.arguments = Some("not json <b>".into());
    })
    .await;

    let page = app
        .get(&format!("/logs?logId={}", metadata_only.id))
        .login_as(&admin)
        .send()
        .await
        .text();
    let panel = screens::element(&page, "data-section", "call-details");
    assert_eq!(
        banners(panel),
        [
            ("Upstream exception", "No error summary available."),
            (
                "Arguments were not captured",
                "The metadata logging level was active for this call."
            ),
            (
                "Response was not captured",
                "Response capture was not active for this call."
            ),
        ]
        .map(|(title, body)| (title.to_string(), body.to_string()))
    );
    for (label, value) in [
        ("MCP", "Unknown"),
        ("Caller IP", "Unknown"),
        ("Duration", "25 ms"),
    ] {
        assert_eq!(screens::key_value(panel, label), value, "{label}");
    }

    // What is not JSON is shown as it was stored, and never as markup.
    let page = app
        .get(&format!("/logs?logId={}", unreadable.id))
        .login_as(&admin)
        .send()
        .await
        .text();
    assert!(!page.contains("not json <b>"));
    let block = screens::element(&page, "data-code-block", "Arguments");
    assert_eq!(
        screens::inner_text(screens::element(block, "data-code", "")),
        "not json <b>"
    );
    assert_eq!(call_json(&page)["arguments"], json!("not json <b>"));
}

#[tokio::test]
async fn shows_an_empty_period_and_follows_the_viewers_time_zone() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;

    let response = app.get("/analytics").login_as(&admin).send().await;
    let page = response.text();
    // Seven days of UTC, until the browser names its offset.
    assert_eq!(range_chip(&page), ("7d".into(), "Last 7 days".into()));
    assert_eq!(screens::attribute(&page, "data-timezone"), Some("UTC"));
    assert_eq!(metric(&page, "Tool calls"), "0");
    // Without a call, a rate is unknown, not zero.
    assert_eq!(metric(&page, "Success rate"), "—");
    assert_eq!(metric(&page, "Error rate"), "—");
    assert_eq!(metric(&page, "Avg. duration"), "—");
    let empty = screens::element(&page, "data-section", "empty");
    assert_eq!(
        screens::text(empty),
        "No calls in this period Choose another time range or make a tool call through the MCP gateway."
    );
    assert!(screens::find(&page, "data-section", "timeline").is_none());
    assert!(!page.contains("Top MCPs"));
    // Live is a switch that shows no text: its name is for assistive technology.
    let switch = screens::element(&page, "role", "switch");
    assert!(switch.contains("aria-label=\"Refresh every 30 seconds\""));
    assert!(switch.contains("aria-checked=\"true\""));
    assert_eq!(screens::text(switch), "");
    assert!(page.contains("aria-label=\"View logs\" href=\"/logs\""));

    // The offset the browser keeps in its cookie names the zone of the page.
    let browser = app
        .get("/analytics")
        .login_as(&admin)
        .cookie("prism_tz", "19800")
        .send()
        .await
        .text();
    assert_eq!(
        screens::attribute(&browser, "data-timezone"),
        Some("+05:30")
    );

    let day = app
        .get("/analytics?range=24h&timeZone=UTC")
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(range_chip(&day), ("24h".into(), "Last 24 hours".into()));

    for query in [
        "range=1y",
        "range[]=7d",
        &format!("timeZone={}", "x".repeat(101)),
    ] {
        let invalid = app
            .get(&format!("/analytics?{query}"))
            .login_as(&admin)
            .send()
            .await;
        assert_eq!(invalid.status, StatusCode::FOUND, "{query}");
        assert!(invalid.flashed("errors").is_some(), "{query}");
    }
}

#[tokio::test]
async fn draws_the_timeline_on_the_server() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let token = create_stored_access_token(&app, admin.id, |_| {}).await;
    let now = Utc::now();
    for hours in 0..3 {
        create_mcp_call_log(&app, &token, None, |log| {
            log.created_at = Timestamp::from(now - Duration::hours(hours));
        })
        .await;
    }

    let response = app
        .get("/analytics?range=24h&timeZone=UTC")
        .login_as(&admin)
        .send()
        .await;
    let page = response.text();
    let card = screens::element(&page, "data-section", "timeline");
    assert_eq!(screens::heading(card, 2), "Calls and errors over time");
    assert!(
        screens::text(card).contains("Successful and failed tool-call attempts in UTC (UTC+00:00)")
    );
    // The chart is drawn in the first paint, and named for assistive
    // technology with every value it plots.
    let name = screens::all(card, "aria-label")
        .into_iter()
        .map(|(name, _)| name)
        .find(|name| name.starts_with("Calls and errors over the selected time range"))
        .expect("the chart");
    assert_eq!(
        name,
        "Calls and errors over the selected time range. Calls: 0 – 1. Errors: 0 – 0"
    );
    // The last three hours hold one call each.
    let timeline = timeline_of(&page);
    assert_eq!(timeline.len(), 24);
    assert_eq!(timeline[23].0, now.format("%H:00").to_string());
    assert_eq!(
        timeline[20..]
            .iter()
            .map(|(_, calls, _)| calls.as_str())
            .collect::<Vec<_>>(),
        ["0", "1", "1", "1"]
    );
    // The policy forbids inline styles and scripts: the page's own carry its nonce.
    assert!(!page.contains(" style="));
    assert_eq!(page.matches("<script").count(), 1);
    assert_eq!(
        page.matches("<style").count(),
        page.matches("<style id=\"prism-").count()
    );
    for tag in page.split("<style").skip(1) {
        assert!(tag[..tag.find('>').unwrap()].contains(" nonce=\""));
    }
}

#[tokio::test]
async fn applies_and_preserves_a_custom_date_and_time_range() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let submit = |query: String, script: bool| {
        let (app, admin) = (&app, &admin);
        async move {
            let request = app.get(&format!("/analytics?{query}")).login_as(admin);
            if script {
                request.header("x-requested-with", "fetch").send().await
            } else {
                request.send().await
            }
        }
    };

    // "Custom range" opens the form on the period the page shows.
    let page = submit("range=custom&timeZone=UTC".into(), false).await;
    assert_eq!(page.status, StatusCode::OK);
    let page = page.text();
    assert_eq!(range_chip(&page).0, "7d");
    let form = screens::element(&page, "data-section", "custom-range");
    assert_eq!(screens::heading(form, 2), "Custom analytics range");
    assert!(screens::text(form).contains("Choose exact times in UTC (UTC+00:00)"));
    for field in ["startDate", "endDate", "startTime", "endTime"] {
        assert_eq!(
            form.matches(&format!(" data-testid=\"custom-{field}\""))
                .count(),
            1,
            "{field}"
        );
    }
    assert_eq!(text_at(form, "data-action", "apply-range"), "Apply range");
    assert!(screens::find(form, "data-error", "custom-range").is_none());

    // Applied as it is, it becomes the same period as two instants in UTC.
    let fields = |page: &str| {
        let mut query = vec!["range=custom".to_string(), "timeZone=UTC".to_string()];
        for name in ["startDate", "endDate", "startTime", "endTime"] {
            query.push(format!(
                "{name}={}",
                input_value(page, name).replace(':', "%3A")
            ));
        }
        query.join("&")
    };
    let applied = submit(fields(&page), false).await;
    assert_eq!(applied.status, StatusCode::FOUND);
    let location = applied.location().unwrap().to_string();
    let today = Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    assert_eq!(
        location,
        format!(
            "/analytics?range=custom&start={}&end={}&timeZone=UTC",
            address_instant(today - Duration::days(6)).replace(':', "%3A"),
            address_instant(today + Duration::days(1)).replace(':', "%3A"),
        )
    );
    // The page script is told where to go instead of being redirected.
    let scripted = submit(fields(&page), true).await;
    assert_eq!(scripted.status, StatusCode::NO_CONTENT);
    assert_eq!(scripted.header("x-location"), Some(location.as_str()));

    // A link someone shared keeps its instants and its zone, whatever the
    // offset of the browser that opens it.
    let shared_address = "/analytics?range=custom&start=2026-10-24T00%3A30Z&end=2026-10-24T01%3A30Z&timeZone=Europe%2FParis";
    let shared = app
        .get(shared_address)
        .login_as(&admin)
        .cookie("prism_tz", "19800")
        .send()
        .await
        .text();
    assert_eq!(range_chip(&shared).0, "custom");
    assert_eq!(
        screens::attribute(&shared, "data-timezone"),
        Some("Europe/Paris")
    );
    assert_eq!(
        custom_range(&shared),
        Some((
            shared_address.to_string(),
            "24/10/2026 02:30 – 24/10/2026 03:30".to_string()
        ))
    );
    assert!(screens::find(&shared, "data-section", "custom-range").is_none());

    // 02:30 happens twice in Paris on 25 October 2026: typed as a start it is
    // the first one, typed as an end the second one.
    let folded = "range=custom&timeZone=Europe%2FParis&start=2026-10-24T00%3A30Z&end=2026-10-24T01%3A30Z\
        &startDate=2026-10-25&startTime=02%3A30&endDate=2026-10-25&endTime=02%3A30";
    let applied = submit(folded.into(), false).await;
    assert_eq!(
        applied.location(),
        Some(
            "/analytics?range=custom&start=2026-10-25T00%3A30Z&end=2026-10-25T01%3A30Z&timeZone=Europe%2FParis"
        )
    );
    // Opened again on that range and applied without a change, it stays the same.
    let reapplied = "range=custom&timeZone=Europe%2FParis&start=2026-10-25T00%3A30Z&end=2026-10-25T01%3A30Z\
        &startDate=2026-10-25&startTime=02%3A30&endDate=2026-10-25&endTime=02%3A30";
    assert_eq!(
        submit(reapplied.into(), false).await.location(),
        applied.location()
    );
}

#[tokio::test]
async fn refuses_a_custom_range_it_cannot_use() {
    let app = TestApp::new().await;
    let admin = create_admin(&app).await;
    let dialog_fields = |start_date: &str, start_time: &str, end_date: &str, end_time: &str| {
        format!(
            "/analytics?range=custom&timeZone=Europe%2FParis&startDate={start_date}&startTime={}&endDate={end_date}&endTime={}",
            start_time.replace(':', "%3A"),
            end_time.replace(':', "%3A")
        )
    };

    for (path, message) in [
        (
            dialog_fields("2026-10-01", "00:00", "2026-10-08", ""),
            "Choose both a start and an end time.",
        ),
        (
            dialog_fields("", "00:00", "2026-10-08", "00:00"),
            "Choose both a start and an end time.",
        ),
        // 02:30 does not exist in Paris on 29 March 2026.
        (
            dialog_fields("2026-03-29", "02:30", "2026-03-29", "04:00"),
            "Enter valid dates and times.",
        ),
        (
            dialog_fields("2026-10-01", "noon", "2026-10-08", "00:00"),
            "Enter valid dates and times.",
        ),
        (
            dialog_fields("2026-10-08", "00:00", "2026-10-01", "00:00"),
            "End time must be after start time.",
        ),
        (
            dialog_fields("2025-01-01", "00:00", "2026-01-02", "00:00"),
            "Custom ranges can span up to 365 days.",
        ),
    ] {
        // With or without script: the page, with the form open on what is
        // wrong under its fields.
        for script in [true, false] {
            let request = app.get(&path).login_as(&admin);
            let request = if script {
                request.header("x-requested-with", "fetch")
            } else {
                request
            };
            let response = request.send().await;
            assert_eq!(
                response.status,
                StatusCode::UNPROCESSABLE_ENTITY,
                "{message}"
            );
            let page = response.text();
            assert!(screens::is_live(&page), "{message}");
            let form = screens::element(&page, "data-section", "custom-range");
            assert_eq!(text_at(form, "data-error", "custom-range"), message);
            // The period shown is still the last 7 days.
            assert_eq!(range_chip(&page).0, "7d", "{message}");
        }
    }

    // What was typed is still in the fields.
    let typed = app
        .get(&dialog_fields("2026-10-08", "09:15", "2026-10-01", "10:45"))
        .login_as(&admin)
        .send()
        .await
        .text();
    assert_eq!(input_value(&typed, "startDate"), "2026-10-08");
    assert_eq!(input_value(&typed, "startTime"), "09:15");
    assert_eq!(input_value(&typed, "endDate"), "2026-10-01");
    assert_eq!(input_value(&typed, "endTime"), "10:45");

    // "Custom" alone: the last 7 days, and the form to choose from.
    let asked = app
        .get("/analytics?range=custom&timeZone=Europe%2FParis")
        .login_as(&admin)
        .send()
        .await;
    assert_eq!(asked.status, StatusCode::OK);
    let page = asked.text();
    let form = screens::element(&page, "data-section", "custom-range");
    assert!(screens::find(form, "data-error", "custom-range").is_none());
    assert_eq!(range_chip(&page), ("7d".into(), "Last 7 days".into()));
    assert_eq!(
        screens::attribute(&page, "data-timezone"),
        Some("Europe/Paris")
    );
    assert!(screens::text(form).contains("Choose exact times in Europe/Paris (UTC+0"));
}
