//! `/logs`: the tool calls made through the gateway, one a row, filtered
//! by period, outcome, MCP and access token as the address says, with the
//! details of one call beside the list. The list keeps current while the
//! page is open. (`logs_controller.ts`, prototypes `07-logs.html` and
//! `08-logs-details.html`)

use std::time::Duration;

use mymcps_core::models::{CallOutcome, McpCallLog};
use prism::prelude::*;
use prism::{Div, Params, RequestKind};
use serde_json::{Map, Value, json};

use crate::live::bridge::Viewer;
use crate::live::chrome::{
    Look, MOBILE_WIDTH, Tone, app_screen, badge, banner, card, card_header, cell_text, chip,
    code_block, color, empty_state, icon_button, key_value, link_pill, live_switch, page_button,
    page_header, pill, second, show_flashes, table_heading, value_text,
};
use crate::live::viewer;
use crate::routes::logs::{
    DEFAULT_PAGE_SIZE, LogFilters, LogRange, Logs, LogsRequest, PAGE_SIZES, load,
};
use crate::views::charts::number;

/// How often the list reads the log again while its live refresh is on.
const REFRESH: Duration = Duration::from_secs(30);

pub struct LogsScreen {
    viewer: Option<Viewer>,
    request: LogsRequest,
    /// The zone the address named, kept in the addresses the page writes.
    asked_zone: Option<String>,
    logs: Option<Logs>,
    error: Option<String>,
    live: bool,
}

/// What a member who does not administer the team is told.
const ADMIN_REQUIRED: &str = "Admin access required";

fn read(viewer: &Viewer, request: &LogsRequest) -> Result<Logs, String> {
    if viewer.user().is_none() {
        return Err("Sign in to see this page".into());
    }
    let team = viewer.admin_team_now().ok_or(ADMIN_REQUIRED)?;
    viewer
        .block_on(load(&viewer.state, team.team.id, request))
        .map_err(|error| error.to_string())
}

pub fn build(cx: &mut App, params: &Params) -> Entity<LogsScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let mut input = Map::new();
    for (name, value) in params.query_pairs() {
        input.insert(name.clone(), Value::String(value.clone()));
    }
    let asked_zone = input
        .get("timeZone")
        .and_then(Value::as_str)
        .filter(|zone| !zone.is_empty())
        .map(str::to_string);
    let browser_zone = viewer.as_ref().and_then(Viewer::browser_zone);
    // The address of a page load passed its validator; one the app opened
    // may not have, and is read as the plain list.
    let request = LogsRequest::read(&input, browser_zone.as_deref()).unwrap_or_else(|_| {
        let mut request = LogsRequest::default();
        if let Some(zone) = &browser_zone {
            request.filters.time_zone = zone.clone();
        }
        request
    });
    let (logs, error) = match viewer.as_ref().map(|viewer| read(viewer, &request)) {
        Some(Ok(logs)) => (Some(logs), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, Some("Sign in to see this page".into())),
    };
    show_flashes(cx);
    let live = cx
        .request()
        .is_some_and(|request| request.kind == RequestKind::Socket);
    cx.new_entity(move |cx| {
        if live {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.sleep(REFRESH).await;
                    let Some(on) =
                        cx.update_entity(&this, |screen: &mut LogsScreen, _| screen.live)
                    else {
                        return;
                    };
                    if on {
                        cx.update_entity(&this, |screen, cx| screen.reload(cx));
                    }
                }
            })
            .cancel_on_release();
        }
        LogsScreen {
            viewer,
            request,
            asked_zone,
            logs,
            error,
            live: true,
        }
    })
}

/// The query of the list with these filters. What has its default value
/// is left out.
fn query(
    filters: &LogFilters,
    asked_zone: Option<&str>,
    page: i64,
    log_id: Option<i64>,
) -> Vec<(&'static str, String)> {
    let mut pairs = Vec::new();
    if filters.range != LogRange::Hours24 {
        pairs.push(("range", filters.range.as_str().to_string()));
    }
    for (name, value) in [
        ("outcome", &filters.outcome),
        ("mcp", &filters.mcp),
        ("token", &filters.token),
    ] {
        if !value.is_empty() {
            pairs.push((name, value.clone()));
        }
    }
    if filters.page_size != DEFAULT_PAGE_SIZE {
        pairs.push(("pageSize", filters.page_size.to_string()));
    }
    if let Some(zone) = asked_zone.filter(|zone| *zone != "UTC") {
        pairs.push(("timeZone", zone.to_string()));
    }
    if page > 1 {
        pairs.push(("page", page.to_string()));
    }
    if let Some(id) = log_id {
        pairs.push(("logId", id.to_string()));
    }
    pairs
}

impl LogsScreen {
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        let request = self.request.clone();
        cx.spawn(async move |this, cx| {
            let logs = cx.background(move || read(&viewer, &request)).await;
            cx.update_entity(&this, |screen, _| match logs {
                Ok(logs) => {
                    screen.logs = Some(logs);
                    screen.error = None;
                }
                Err(error) => {
                    screen.logs = None;
                    screen.error = Some(error);
                }
            });
        });
    }

    /// Another filter, page or call: the address follows, the list reads again.
    fn set_request(&mut self, request: LogsRequest, cx: &mut Context<Self>) {
        let pairs = query(
            &request.filters,
            self.asked_zone.as_deref(),
            request.page,
            request.log_id,
        );
        cx.replace_query(pairs.iter().map(|(name, value)| (*name, value.as_str())));
        self.request = request;
        self.reload(cx);
    }

    fn with_filters(&mut self, change: impl FnOnce(&mut LogFilters), cx: &mut Context<Self>) {
        let mut request = self.request.clone();
        change(&mut request.filters);
        request.page = 1;
        request.log_id = None;
        self.set_request(request, cx);
    }

    fn open_call(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        let request = LogsRequest {
            log_id: id,
            ..self.request.clone()
        };
        self.set_request(request, cx);
    }
}

fn outcome_badge(outcome: CallOutcome) -> Div {
    match outcome {
        CallOutcome::Success => badge("Success", Tone::Success),
        CallOutcome::Error => badge("Error", Tone::Critical),
    }
}

fn duration(log: &McpCallLog) -> String {
    format!("{} ms", number(log.duration_ms))
}

/// The tool that ran, or the name that was asked for when no tool did.
fn tool_name(log: &McpCallLog) -> &str {
    log.tool_name.as_deref().unwrap_or(&log.requested_tool_name)
}

fn mcp_name(log: &McpCallLog) -> Option<&str> {
    log.mcp_name.as_deref().or(log.mcp_slug.as_deref())
}

/// The choices of a filter whose values have names: the first one is "all",
/// and a value that is filtered on without being among them is added, so
/// that it can be seen and cleared.
fn named_choices(all: &str, options: &[(String, String)], value: &str) -> Vec<(String, String)> {
    let mut choices = vec![(String::new(), all.to_string())];
    for (option, label) in options {
        // A token renamed since its first call is listed once.
        if !choices.iter().any(|(seen, _)| seen == option) {
            choices.push((option.clone(), label.clone()));
        }
    }
    if !value.is_empty() && !choices.iter().any(|(seen, _)| seen == value) {
        choices.push((value.to_string(), value.to_string()));
    }
    choices
}

/// A filter chip and the menu of its values. The chip carries the value in
/// effect (`data-mcp="search"`, `all` for none) and the values its menu
/// offers (`data-choices`).
fn filter_chip(
    name: &'static str,
    title: &str,
    choices: Vec<(String, String)>,
    value: &str,
    set: fn(&mut LogFilters, String),
    cx: &mut Context<LogsScreen>,
) -> Div {
    let chosen = (!value.is_empty()).then(|| {
        choices
            .iter()
            .find(|(choice, _)| choice == value)
            .map_or(value.to_string(), |(_, label)| label.clone())
    });
    let mut menu = Menu::titled(title.to_string());
    for (choice, label) in &choices {
        let next = choice.clone();
        menu = menu.item(
            MenuItem::new(label.clone())
                .checked(choice == value)
                .on_select(cx.listener(move |this, _, cx| {
                    let next = next.clone();
                    this.with_filters(|filters| set(filters, next), cx)
                })),
        );
    }
    let listed: Vec<&str> = choices
        .iter()
        .map(|(choice, _)| choice.as_str())
        .filter(|choice| !choice.is_empty())
        .collect();
    chip(title, chosen.as_deref())
        .attr(
            format!("data-{name}"),
            if value.is_empty() { "all" } else { value },
        )
        .attr("data-choices", listed.join(","))
        .on_click_menu(menu)
}

fn toolbar(screen: &LogsScreen, logs: &Logs, cx: &mut Context<LogsScreen>) -> Div {
    let filters = &logs.filters;
    // The period always has a value: its chip only names it.
    let mut ranges = Menu::titled("Time range");
    for range in LogRange::ALL {
        ranges = ranges.item(
            MenuItem::new(range.label())
                .checked(range == filters.range)
                .on_select(cx.listener(move |this, _, cx| {
                    this.with_filters(|filters| filters.range = range, cx)
                })),
        );
    }
    let filtered =
        !(filters.outcome.is_empty() && filters.mcp.is_empty() && filters.token.is_empty());
    div()
        .attr("data-section", "filters")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(8.)
        .min_w(0.)
        .child(
            chip(filters.range.label(), None)
                .attr("data-range", filters.range.as_str())
                .on_click_menu(ranges),
        )
        .child(filter_chip(
            "outcome",
            "Outcome",
            vec![
                (String::new(), "All outcomes".into()),
                ("success".into(), "Success".into()),
                ("error".into(), "Error".into()),
            ],
            &filters.outcome,
            |filters, value| filters.outcome = value,
            cx,
        ))
        .child(filter_chip(
            "mcp",
            "MCP",
            named_choices("All MCPs", &logs.mcp_options, &filters.mcp),
            &filters.mcp,
            |filters, value| filters.mcp = value,
            cx,
        ))
        .child(filter_chip(
            "token",
            "Access token",
            named_choices("All tokens", &logs.token_options, &filters.token),
            &filters.token,
            |filters, value| filters.token = value,
            cx,
        ))
        .when(filtered, |bar| {
            bar.child(
                pill("Clear filters", Look::Tertiary, Some("x"))
                    .attr("data-action", "clear-filters")
                    .on_click(cx.listener(|this, _, cx| {
                        this.with_filters(
                            |filters| {
                                filters.outcome.clear();
                                filters.mcp.clear();
                                filters.token.clear();
                            },
                            cx,
                        )
                    })),
            )
        })
        .child(div().ml_auto().child(live_switch(
            REFRESH.as_secs(),
            screen.live,
            cx.listener(|this, _, cx| {
                this.live = !this.live;
                if this.live {
                    this.reload(cx);
                }
                cx.notify();
            }),
        )))
}

/// One call of the list. `compact` (the details of a call open beside the
/// list) leaves out the token and the duration, which the details show.
fn row(
    log: &McpCallLog,
    logs: &Logs,
    compact: bool,
    cx: &mut Context<LogsScreen>,
) -> prism::TableRow {
    let id = log.id;
    let current = logs.selected.as_ref().is_some_and(|open| open.id == id);
    let row = prism::row()
        .key(id.to_string())
        .on_click(cx.listener(move |this, _, cx| {
            let open = this.request.log_id == Some(id);
            this.open_call(if open { None } else { Some(id) }, cx)
        }))
        .child(cell(
            div()
                .attr("data-log", id.to_string())
                .when(current, |time| time.attr("data-current", "true"))
                .flex_row()
                .items_center()
                .gap(8.)
                .w_full()
                .min_w(0.)
                .accessibility_role(prism::Role::Button)
                .accessibility_label(format!(
                    "Call details, {}",
                    second(log.created_at, logs.zone)
                ))
                .child(div().size(6.).rounded(999.).flex_shrink_0().bg(if current {
                    color::brand()
                } else {
                    prism::Color::TRANSPARENT
                }))
                .child(
                    cell_text(second(log.created_at, logs.zone))
                        .attr("data-at", log.created_at.to_iso())
                        .tabular_nums()
                        .text_color(if current {
                            color::text()
                        } else {
                            color::text_secondary()
                        })
                        .when(current, |time| time.medium()),
                ),
        ))
        .child(cell(
            cell_text(mcp_name(log).unwrap_or("—").to_string()).text_color(color::text()),
        ))
        .child(cell(
            cell_text(tool_name(log).to_string())
                .text_size(12.)
                .font_mono()
                .medium()
                .text_color(color::text()),
        ));
    if compact {
        return row.child(cell(div().flex_row().child(outcome_badge(log.outcome))));
    }
    row.child(cell(
        cell_text(log.access_token_name.clone()).text_color(color::text_secondary()),
    ))
    .child(cell(div().flex_row().child(outcome_badge(log.outcome))))
    .child(cell(
        cell_text(duration(log))
            .tabular_nums()
            .text_right()
            .text_color(color::text_secondary()),
    ))
}

fn footer(screen: &LogsScreen, logs: &Logs, cx: &mut Context<LogsScreen>) -> Div {
    let size = logs.filters.page_size;
    let first = (logs.page - 1).saturating_mul(size) + 1;
    let last = logs.page.saturating_mul(size).min(logs.total);
    let page = logs.page;
    let mut sizes = Menu::titled("Calls per page");
    for choice in PAGE_SIZES {
        sizes = sizes.item(
            MenuItem::new(format!("{choice} per page"))
                .checked(choice == size)
                .on_select(cx.listener(move |this, _, cx| {
                    this.with_filters(|filters| filters.page_size = choice, cx)
                })),
        );
    }
    let go = |page: i64, cx: &mut Context<LogsScreen>| {
        let request = LogsRequest {
            page,
            log_id: None,
            ..screen.request.clone()
        };
        cx.listener(move |this, _, cx| this.set_request(request.clone(), cx))
    };
    let previous = (page > 1).then(|| go(page - 1, cx));
    let next = (page < logs.total_pages).then(|| go(page + 1, cx));
    div()
        .attr("data-section", "pagination")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(12.)
        .pl(20.)
        .pr(12.)
        .py(10.)
        .border_top(1., color::border_secondary())
        .child(
            text(format!("Times shown in {}.", logs.time_zone_label))
                .attr("data-timezone-label", logs.time_zone_label.clone())
                .flex_1()
                .min_w(0.)
                .text_size(12.)
                .line_height(16.)
                .truncate()
                .text_color(color::text_secondary()),
        )
        .child(
            div()
                .attr("data-page-size", size.to_string())
                .attr(
                    "data-choices",
                    PAGE_SIZES.map(|choice| choice.to_string()).join(","),
                )
                .flex_row()
                .items_center()
                .gap(4.)
                .h(28.)
                .px(8.)
                .rounded(8.)
                .cursor(prism::Cursor::Pointer)
                .hover(|s| s.bg(color::fill_secondary()))
                .accessibility_role(prism::Role::Button)
                .accessibility_label(format!("{size} per page"))
                .child(
                    text(format!("{size} per page"))
                        .text_size(12.)
                        .line_height(16.)
                        .nowrap()
                        .text_color(color::text_secondary())
                        .accessibility_hidden(),
                )
                .child(
                    crate::live::chrome::icon("chevron-down", 14.)
                        .text_color(color::icon_secondary()),
                )
                .on_click_menu(sizes),
        )
        .child(
            text(format!(
                "{}–{} of {}",
                number(first),
                number(last),
                number(logs.total)
            ))
            .attr("data-testid", "logs-range")
            .text_size(12.)
            .line_height(16.)
            .nowrap()
            .text_color(color::text_secondary()),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .child(page_button("Previous page", "chevron-left", previous))
                .child(page_button("Next page", "chevron-right", next)),
        )
}

/// What was captured of the arguments or of the response of a call, as the
/// panel shows it: `None` when nothing was to be captured, an empty text
/// when there was nothing to capture.
fn captured_text(captured: bool, value: Option<&str>) -> Option<String> {
    if !captured {
        return None;
    }
    let Some(value) = value else {
        return Some(String::new());
    };
    Some(match serde_json::from_str::<Value>(value) {
        Ok(parsed) => serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| value.to_string()),
        Err(_) => value.to_string(),
    })
}

/// The same, as a value of the JSON of the call.
fn captured_value(value: Option<&str>) -> Value {
    match value {
        Some(value) => serde_json::from_str(value).unwrap_or_else(|_| Value::from(value)),
        None => Value::Null,
    }
}

/// The call as the log holds it, for "Copy as JSON".
pub fn call_json(log: &McpCallLog) -> String {
    let call = json!({
        "id": log.id,
        "createdAt": log.created_at.to_iso(),
        "outcome": log.outcome.as_str(),
        "requestedToolName": log.requested_tool_name,
        "toolName": log.tool_name,
        "mcpName": log.mcp_name,
        "mcpSlug": log.mcp_slug,
        "accessTokenName": log.access_token_name,
        "accessTokenPrefix": log.access_token_prefix,
        "callerIp": log.caller_ip,
        "durationMs": log.duration_ms,
        "errorCategory": log.error_category.map(|category| category.as_str()),
        "errorSummary": log.error_summary,
        "arguments": captured_value(log.arguments.as_deref()),
        "response": captured_value(log.response.as_deref()),
    });
    serde_json::to_string_pretty(&call).unwrap_or_default()
}

/// The panel beside the list with the details of one call. `None` is a
/// call that is no longer in the log: the retention removed it while its
/// row was on screen.
fn details(log: Option<&McpCallLog>, logs: &Logs, cx: &mut Context<LogsScreen>) -> Div {
    let close = icon_button("x", "Close")
        .attr("data-action", "close-details")
        .on_click(cx.listener(|this, _, cx| this.open_call(None, cx)));
    let panel = card().attr("data-section", "call-details");
    let Some(log) = log else {
        return panel
            .attr("data-call", "gone")
            .child(card_header("Call details", None).child(close))
            .child(div().p(20.).child(banner(
                Tone::Info,
                "This call is no longer in the log",
                Some("Records are removed once the retention period has passed.".into()),
            )));
    };
    let zone = logs.zone;
    let arguments = captured_text(log.arguments_captured, log.arguments.as_deref());
    let response = captured_text(log.response_captured, log.response.as_deref());
    let mut body = div().flex_col().gap(16.).p(20.).min_w(0.);
    if let Some(category) = log.error_category {
        body = body.child(banner(
            Tone::Critical,
            crate::views::label(category.as_str()),
            Some(
                log.error_summary
                    .clone()
                    .unwrap_or_else(|| "No error summary available.".into()),
            ),
        ));
    }
    let code = |value: String| {
        text(value)
            .text_size(12.)
            .line_height(20.)
            .font_mono()
            .text_color(color::text_secondary())
    };
    body = body.child(
        div()
            .attr("data-section", "call-facts")
            .grid()
            .grid_cols([prism::repeat(2, prism::minmax(0., prism::fr(1.)))])
            .gap(16.)
            .child(key_value(
                "Requested tool",
                code(log.requested_tool_name.clone()).text_color(color::text()),
            ))
            .child(key_value(
                "MCP",
                value_text(mcp_name(log).unwrap_or("Unknown").to_string()),
            ))
            .child(key_value(
                "Access token",
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap(6.)
                    .child(value_text(log.access_token_name.clone()))
                    .child(code(format!("({}…)", log.access_token_prefix))),
            ))
            .child(key_value(
                "Caller IP",
                value_text(log.caller_ip.clone().unwrap_or_else(|| "Unknown".into())),
            ))
            .child(key_value(
                "Started",
                value_text(second(log.created_at, zone)).attr("data-at", log.created_at.to_iso()),
            ))
            .child(key_value("Duration", value_text(duration(log)))),
    );
    body = body.child(match arguments.as_deref() {
        None => banner(
            Tone::Info,
            "Arguments were not captured",
            Some("The metadata logging level was active for this call.".into()),
        ),
        Some("") => banner(
            Tone::Info,
            "No arguments supplied",
            Some("Argument capture was active, but this call did not include arguments.".into()),
        ),
        Some(code) => code_block("Arguments", code, "Copy arguments"),
    });
    body = body.child(match response.as_deref() {
        None => banner(
            Tone::Info,
            "Response was not captured",
            Some("Response capture was not active for this call.".into()),
        ),
        Some("") => banner(
            Tone::Info,
            "No MCP response received",
            Some(
                "Response capture was active, but the upstream MCP did not return a result.".into(),
            ),
        ),
        Some(code) => code_block("Response", code, "Copy response"),
    });
    let json = call_json(log);
    let footer = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap(8.)
        .px(20.)
        .py(14.)
        .border_top(1., color::border_secondary())
        // A deleted MCP leaves its calls in the log, without their link to it.
        .when_some(log.mcp_id, |footer, mcp_id| {
            footer.child(link_pill(
                "Open MCP",
                &format!("/mcps/{mcp_id}/edit"),
                Look::Secondary,
                None,
            ))
        })
        .child(
            pill("Copy as JSON", Look::Secondary, Some("copy"))
                .attr("data-call-json", json.clone())
                .copy_on_click(json),
        );
    panel
        .attr("data-call", log.id.to_string())
        .child(
            card_header("Call details", Some(second(log.created_at, zone)))
                .child(outcome_badge(log.outcome))
                .child(close),
        )
        .child(body)
        .child(footer)
}

impl Render for LogsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Logs").child(text("Sign in to see this page"));
        };
        let mut content = div().flex_col().gap(24.);
        let Some(logs) = self.logs.clone() else {
            let error = self.error.clone().unwrap_or_default();
            return app_screen(
                &viewer,
                "/logs",
                "Logs",
                content.child(banner(Tone::Critical, error, None)),
                cx,
            );
        };
        if logs.logging_off {
            content = content.child(
                banner(
                    Tone::Warning,
                    "Call logging is off",
                    Some("Existing records remain available until retention removes them. Enable logging in Settings to capture new calls.".into()),
                )
                .attr("data-section", "logging-off"),
            );
        }
        content = content.child(
            page_header(
                "Logs",
                "Inspect individual tool calls, failures, arguments, and timing.",
            )
            .child(link_pill(
                "View analytics",
                "/analytics",
                Look::Secondary,
                None,
            )),
        );
        content = content.child(toolbar(self, &logs, cx));

        let filters = &logs.filters;
        let filtered =
            !(filters.outcome.is_empty() && filters.mcp.is_empty() && filters.token.is_empty());
        let list = if logs.logs.is_empty() {
            card().attr("data-section", "logs").child(
                empty_state(
                    "search",
                    "No calls in this view",
                    "Change the filters or make a tool call through the MCP gateway.",
                )
                .when(filtered, |empty| {
                    empty.child(
                        pill("Clear filters", Look::Secondary, None)
                            .attr("data-action", "clear-filters")
                            .on_click(cx.listener(|this, _, cx| {
                                this.with_filters(
                                    |filters| {
                                        filters.outcome.clear();
                                        filters.mcp.clear();
                                        filters.token.clear();
                                    },
                                    cx,
                                )
                            })),
                    )
                }),
            )
        } else {
            let compact = self.request.log_id.is_some();
            let mut table = table()
                .w_full()
                .min_w(if compact { 600. } else { 880. })
                .cell_padding(10., 8.)
                .separators()
                .separator_color(color::border_secondary())
                .column(table_heading("Time").width(184.))
                .column(table_heading("MCP").width(140.))
                .column(table_heading("Tool").min_width(180.));
            if compact {
                table = table.column(table_heading("Outcome").width(104.));
            } else {
                table = table
                    .column(table_heading("Token").width(148.))
                    .column(table_heading("Outcome").width(104.))
                    .column(table_heading("Duration").width(96.).align_end());
            }
            for log in &logs.logs {
                table = table.row(row(log, &logs, compact, cx));
            }
            card()
                .attr("data-section", "logs")
                .child(scroll_x().child(div().attr("data-table", "logs").w_full().child(table)))
                .child(footer(self, &logs, cx))
        };
        content = content.child(match self.request.log_id {
            // The list and the details of a call side by side. A narrow
            // window has room for one column: the details come first.
            Some(_) => div()
                .grid()
                .cols(1)
                .at_width(MOBILE_WIDTH, |s| {
                    s.grid_cols([
                        prism::minmax(0., prism::fr(1.)),
                        prism::GridTrack::from(440.),
                    ])
                })
                .items_start()
                .gap(16.)
                .child(list)
                .child(
                    details(logs.selected.as_ref(), &logs, cx)
                        .order(-1)
                        .at_width(MOBILE_WIDTH, |s| s.order(0)),
                ),
            None => list,
        });
        app_screen(&viewer, "/logs", "Logs", content, cx)
    }
}
