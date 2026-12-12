//! `/`: the gateway endpoint, what needs attention, the MCPs and the access
//! tokens, and for an administrator the activity of the gateway. The data
//! is [`crate::routes::home::load`]'s, read again every few seconds while
//! the page is open: a call made through the gateway shows up on its own.

use std::time::Duration;

use mymcps_core::Timestamp;
use mymcps_core::models::{
    AccessToken, CallOutcome, Mcp, McpCallLog, McpHealth, McpStatus, McpTransport, TokenSource,
};
use prism::prelude::*;
use prism::ui;
use prism::{Div, Menu, MenuItem, Params, RequestKind};
use serde_json::{Map, Value};

use crate::live::bridge::Viewer;
use crate::live::chrome::{
    Look, MOBILE_WIDTH, Tone, app_screen, badge, card, card_header, chip, color, empty_state, icon,
    link_pill, link_to, mcp_status_badge, page_header, plain_badge, show_flashes, tile,
    token_state_badge,
};
use crate::live::viewer;
use crate::routes::analytics::resolve_time_zone;
use crate::routes::home::{
    ACTIVITY_DAYS, Client, Home, HomeQuery, TIME_ZONE_KEY, TokenState, connection_expires_at, load,
    token_state,
};
use crate::routes::logs::LogRange;
use crate::views::charts::number;

/// How often an open home page reads the instance again.
const REFRESH: Duration = Duration::from_secs(15);

/// Rows of the MCPs and Access tokens cards.
const SIDE_ROWS: usize = 5;

pub struct HomeScreen {
    viewer: Option<Viewer>,
    query: HomeQuery,
    home: Option<Home>,
    error: Option<String>,
}

/// Reads what the page shows, on the calling thread.
fn read(viewer: &Viewer, query: &HomeQuery) -> Result<Home, String> {
    // The account of now, never the handshake's: a socket may outlive a
    // sign-out, a new password or a removal from the team.
    let viewer = &viewer.current().ok_or("Sign in to see this page")?;
    let (Some(user), Some(team)) = (viewer.user(), viewer.team()) else {
        return Err("Sign in to see this page".into());
    };
    let state = &viewer.state;
    let remembered = viewer
        .session
        .get(TIME_ZONE_KEY)
        .and_then(Value::as_str)
        .map(str::to_string);
    let (time_zone, zone) = resolve_time_zone(
        query
            .time_zone
            .clone()
            .or(remembered)
            .or_else(|| browser_offset(viewer.cookie_header.as_deref()))
            .as_deref(),
    );
    let mut query = query.clone();
    query.time_zone = Some(time_zone);
    viewer.block_on(async {
        // The figures of an administrator come from the call log, read
        // within its retention, as `GET /` reads it.
        if team.role.is_admin() {
            state.gateway.call_log.prune_expired(false).await;
        }
        let scope = mymcps_gateway::approvals::ApprovalScope {
            team_id: team.team.id,
            user_id: user.id,
            admin: team.role.is_admin(),
        };
        let pending = state
            .pending_approvals(scope)
            .await
            .unwrap_or(viewer.page.pending_approvals);
        load(
            state,
            user,
            team,
            query,
            zone,
            pending,
            &state.known_tool_counts(),
        )
        .await
        .map_err(|error| error.to_string())
    })
}

/// The UTC offset of the browser, which Prism's client keeps in the
/// `prism_tz` cookie (seconds east of UTC), as a zone: `+02:00`. The days of
/// the activity chart are the viewer's even before they name their zone.
pub fn browser_offset(cookie_header: Option<&str>) -> Option<String> {
    let seconds: i32 = cookie_header?
        .split(';')
        .find_map(|pair| pair.trim().strip_prefix("prism_tz="))?
        .parse()
        .ok()
        .filter(|seconds: &i32| seconds.abs() <= 14 * 3_600)?;
    let minutes = seconds.abs() / 60;
    Some(format!(
        "{}{:02}:{:02}",
        if seconds < 0 { '-' } else { '+' },
        minutes / 60,
        minutes % 60
    ))
}

pub fn build(cx: &mut App, params: &Params) -> Entity<HomeScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let mut input = Map::new();
    for (name, value) in params.query_pairs() {
        input.insert(name.clone(), Value::String(value.clone()));
    }
    let query = HomeQuery::read(&input);
    let (home, error) = match viewer.as_ref().map(|viewer| read(viewer, &query)) {
        Some(Ok(home)) => (Some(home), None),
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
                    let Some((viewer, query)) = cx
                        .update_entity(&this, |screen: &mut HomeScreen, _| {
                            Some((screen.viewer.clone()?, screen.query.clone()))
                        })
                        .flatten()
                    else {
                        return;
                    };
                    let home = cx.background(move || read(&viewer, &query)).await;
                    if cx
                        .update_entity(&this, |screen, _| {
                            if let Ok(home) = home {
                                screen.home = Some(home);
                            }
                        })
                        .is_none()
                    {
                        return;
                    }
                }
            })
            .cancel_on_release();
        }
        HomeScreen {
            viewer,
            query,
            home,
            error,
        }
    })
}

impl HomeScreen {
    /// Another period or client: the address follows, the page reads again.
    fn choose(&mut self, query: HomeQuery, cx: &mut Context<Self>) {
        cx.replace_query([
            ("range", query.range.as_str()),
            ("client", query.client.id()),
        ]);
        self.query = query;
        if let Some(viewer) = self.viewer.clone() {
            let query = self.query.clone();
            cx.spawn(async move |this, cx| {
                let home = cx.background(move || read(&viewer, &query)).await;
                cx.update_entity(&this, |screen, _| match home {
                    Ok(home) => screen.home = Some(home),
                    Err(error) => screen.error = Some(error),
                });
            });
        }
    }
}

fn counted(count: i64, one: &str, several: &str) -> String {
    format!(
        "{} {}",
        number(count),
        if count == 1 { one } else { several }
    )
}

fn transport(mcp: &Mcp) -> &'static str {
    match mcp.transport {
        McpTransport::Http => "HTTP",
        McpTransport::Npm => "npm",
        McpTransport::Builtin => "Built-in",
    }
}

/// `5 min ago`, `in 3 days`: how far a moment is from now.
pub fn relative(at: Timestamp, now: Timestamp) -> String {
    let seconds = (now - at).num_seconds();
    let (amount, future) = (seconds.unsigned_abs(), seconds < 0);
    let words = match amount {
        0..=59 => {
            return if future {
                "in a moment".into()
            } else {
                "just now".into()
            };
        }
        60..=3_599 => format!("{} min", amount / 60),
        3_600..=86_399 => counted((amount / 3_600) as i64, "hour", "hours"),
        _ => counted((amount / 86_400) as i64, "day", "days"),
    };
    if future {
        format!("in {words}")
    } else {
        format!("{words} ago")
    }
}

/// How a KPI card's sentence starts (`.kpi__footer`): a growth is a chip,
/// a plain count a word of the sentence.
enum Lead {
    Growth(i64),
    Count(i64),
    None,
}

/// A KPI card (`.kpi`): what it counts, the figure, and a sentence.
fn kpi(label: &str, value: Option<String>, lead: Lead, footer: &str) -> Div {
    let empty = value.is_none();
    let sentence = text(footer.to_string())
        .text_size(12.)
        .line_height(16.)
        .flex_1()
        .min_w(0.)
        .truncate()
        .text_color(color::text_tertiary());
    card()
        .attr("data-kpi", label)
        .gap(8.)
        .p(20.)
        .child(
            text(label)
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_secondary()),
        )
        .child(
            text(value.unwrap_or_else(|| "—".into()))
                .attr("data-kpi-value", if empty { "empty" } else { "known" })
                .text_size(24.)
                .line_height(32.)
                .semibold()
                .tabular_nums()
                .text_color(if empty {
                    color::text_tertiary()
                } else {
                    color::text()
                }),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .min_w(0.)
                .min_h(20.)
                .map(|footer_row| match lead {
                    Lead::Growth(count) if count > 0 => {
                        footer_row.child(plain_badge(format!("+{}", number(count)), Tone::Success))
                    }
                    Lead::Growth(_) => footer_row.child(plain_badge("0", Tone::Neutral)),
                    Lead::Count(count) => footer_row.child(
                        text(number(count))
                            .text_size(12.)
                            .line_height(16.)
                            .medium()
                            .tabular_nums()
                            .mr(-4.)
                            .text_color(color::text_secondary()),
                    ),
                    Lead::None => footer_row,
                })
                .child(sentence),
        )
}

fn kpis(home: &Home) -> Div {
    let columns = if home.team.is_some() { 4 } else { 3 };
    // A narrow window shows four figures two by two, three one under the
    // other (`.grid--4.grid--keep-2`, `.grid--3`).
    let mut row = div()
        .attr("data-section", "kpis")
        .grid()
        .cols(if columns == 4 { 2 } else { 1 })
        .gap(12.)
        .at_width(MOBILE_WIDTH, move |s| s.cols(columns).gap(16.))
        .child(kpi(
            "MCPs",
            Some(number(home.mcps.len() as i64)),
            Lead::Growth(home.recent_mcps() as i64),
            "in the last 30 days",
        ))
        .child(match home.tools {
            Some(tools) => kpi(
                "Tools exposed",
                Some(number(tools.tools as i64)),
                Lead::None,
                &format!(
                    "across {}",
                    counted(tools.mcps as i64, "enabled MCP", "enabled MCPs")
                ),
            ),
            None => kpi("Tools exposed", None, Lead::None, "listed on first use"),
        })
        .child(kpi(
            "Active tokens",
            Some(number(home.active_tokens() as i64)),
            Lead::Count(home.tokens_used_recently() as i64),
            "used this week",
        ));
    if let Some((members, invites)) = home.team {
        row = row.child(kpi(
            "Teammates",
            Some(number(members)),
            Lead::Count(invites),
            if invites == 1 {
                "pending invite"
            } else {
                "pending invites"
            },
        ));
    }
    row
}

/// One thing that needs the person (`.attention__item`): a chip in the
/// tone of the badge the same fact has elsewhere, linking to where it is
/// dealt with.
fn attention_item(path: &str, tone: Tone, icon_name: &str, words: String) -> Div {
    let (wash, hover, fg, mark) = match tone {
        Tone::Critical => (
            prism::adaptive(prism::rgb(0xfff1ef), prism::rgb(0x2c191a)),
            prism::adaptive(prism::rgb(0xffe8e6), prism::rgb(0x3a1512)),
            color::text_critical(),
            prism::adaptive(prism::rgb(0xd92d20), prism::rgb(0xf0554a)),
        ),
        _ => (
            prism::adaptive(prism::rgb(0xfff6e0), prism::rgb(0x2a2414)),
            prism::adaptive(prism::rgb(0xfff0cc), prism::rgb(0x332400)),
            prism::adaptive(prism::rgb(0x4a3000), prism::rgb(0xffd98a)),
            prism::rgb(0xf2a20c),
        ),
    };
    link_to(
        div()
            .attr("data-badge", tone.name())
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(8.)
            .h(32.)
            .pl(12.)
            .pr(14.)
            .rounded(999.)
            .bg(wash)
            .hover(move |s| s.bg(hover))
            .child(icon(icon_name, 16.).text_color(mark))
            .child(
                text(words)
                    .text_size(13.)
                    .line_height(20.)
                    .medium()
                    .nowrap()
                    .text_color(fg),
            ),
        path,
    )
}

/// What needs the person, each a link to where it is dealt with.
fn attention(home: &Home) -> Option<Div> {
    let mut items: Vec<(String, Tone, &str, String)> = Vec::new();
    let mut mcps =
        |mcps: Vec<&Mcp>, tone: Tone, icon_name: &'static str, one: &str, several: &str| match mcps
            .as_slice()
        {
            [] => {}
            [mcp] => items.push((
                if home.admin {
                    format!("/mcps/{}/edit", mcp.id)
                } else {
                    "/mcps".into()
                },
                tone,
                icon_name,
                format!("{} {one}", mcp.name),
            )),
            many => items.push((
                "/mcps".into(),
                tone,
                icon_name,
                format!("{} MCPs {several}", number(many.len() as i64)),
            )),
        };
    mcps(
        home.mcps_awaiting_authorization(),
        Tone::Warning,
        "triangle-alert",
        "needs authorization",
        "need authorization",
    );
    mcps(
        home.mcps_in_error(),
        Tone::Critical,
        "unplug",
        "is in error",
        "are in error",
    );
    if home.pending_approvals > 0 {
        items.push((
            "/approvals".into(),
            Tone::Warning,
            "shield-check",
            if home.pending_approvals == 1 {
                "1 tool call waits for approval".into()
            } else {
                format!(
                    "{} tool calls wait for approval",
                    number(home.pending_approvals)
                )
            },
        ));
    }
    let expiring = home.token_count(TokenState::Expiring) as i64;
    if expiring > 0 {
        items.push((
            "/tokens".into(),
            Tone::Warning,
            "key-round",
            if expiring == 1 {
                "1 token expires this week".into()
            } else {
                format!("{} tokens expire this week", number(expiring))
            },
        ));
    }
    if let Some(stats) = home.stats.filter(|stats| stats.metrics.errors > 0) {
        items.push((
            format!("/logs?range={}&outcome=error", home.query.range.as_str()),
            Tone::Critical,
            "circle-alert",
            format!(
                "{} {}",
                counted(stats.metrics.errors, "error", "errors"),
                match home.query.range {
                    LogRange::Hours24 => "in the last 24 hours",
                    LogRange::Days30 => "in the last 30 days",
                    _ => "in the last 7 days",
                }
            ),
        ));
    }
    (!items.is_empty()).then(|| {
        div()
            .attr("data-section", "attention")
            .flex_row()
            .flex_wrap()
            .justify_center()
            .gap(8.)
            .children(items.into_iter().map(|(path, tone, icon_name, words)| {
                attention_item(&path, tone, icon_name, words)
            }))
    })
}

/// A figure of the context bar (`.stat`): its label, then its value.
fn stat(label: &str, value: Option<String>) -> Div {
    let empty = value.is_none();
    div()
        .attr("data-stat", label)
        .flex_col()
        .child(
            text(label)
                .text_size(12.)
                .line_height(16.)
                .nowrap()
                .text_color(color::text_secondary()),
        )
        .child(
            text(value.unwrap_or_else(|| "—".into()))
                .text_size(13.)
                .line_height(20.)
                .semibold()
                .tabular_nums()
                .text_color(if empty {
                    color::text_tertiary()
                } else {
                    color::text_secondary()
                }),
        )
}

/// The period and its figures, for an administrator (`.context-bar`).
fn context_bar(screen: &HomeScreen, home: &Home, cx: &mut Context<HomeScreen>) -> Option<Div> {
    let stats = home.stats?;
    let rates = stats.has_rates();
    // The period: a chip that names it and opens the menu of the others.
    let mut menu = Menu::titled("Period");
    for range in [LogRange::Hours24, LogRange::Days7, LogRange::Days30] {
        let query = HomeQuery {
            range,
            ..screen.query.clone()
        };
        menu = menu.item(
            MenuItem::new(range.label())
                .checked(range == screen.query.range)
                .on_select(cx.listener(move |this, _, cx| this.choose(query.clone(), cx))),
        );
    }
    let ranges = chip(screen.query.range.label(), None)
        .attr("data-range", screen.query.range.as_str())
        .on_click_menu(menu);
    Some(
        div()
            .attr("data-section", "context")
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(16.)
            .min_w(0.)
            .child(ranges)
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .gap_x(32.)
                    .gap_y(8.)
                    .child(stat("Tool calls", Some(number(stats.metrics.total))))
                    .child(stat(
                        "Success rate",
                        rates.then(|| format!("{:.1}%", stats.metrics.success_rate())),
                    ))
                    .child(stat(
                        "Avg. duration",
                        rates.then(|| format!("{} ms", number(stats.metrics.average_duration_ms))),
                    ))
                    .child(stat(
                        "Tools exposed",
                        home.tools.map(|tools| number(tools.tools as i64)),
                    )),
            ),
    )
}

/// The gateway endpoint, the tool mode, and the way to install it in a
/// client (`.hero-card`).
fn endpoint_card(
    screen: &HomeScreen,
    viewer: &Viewer,
    home: &Home,
    cx: &mut Context<HomeScreen>,
) -> Div {
    let gateway_url = viewer
        .page
        .gateway_url()
        .filter(|_| viewer.page.app_url_configured);
    // The client to install in: a chip and the menu of the clients.
    let mut menu = Menu::titled("Client");
    for client in Client::ALL {
        let query = HomeQuery {
            client,
            ..screen.query.clone()
        };
        menu = menu.item(
            MenuItem::new(client.label())
                .checked(client == screen.query.client)
                .on_select(cx.listener(move |this, _, cx| this.choose(query.clone(), cx))),
        );
    }
    let clients = chip(&format!("Client: {}", screen.query.client.label()), None)
        .attr("data-client", screen.query.client.id())
        .on_click_menu(menu);
    let tool_mode = text(format!(
        "Tool mode: {}",
        crate::views::label(home.tool_mode.as_str())
    ))
    .text_size(12.)
    .line_height(16.)
    .nowrap()
    .text_color(color::text_secondary());
    card()
        .attr("data-section", "endpoint")
        .gap(16.)
        .p(20.)
        .w_full()
        .max_w(680.)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(
                    text("Gateway endpoint")
                        .text_size(13.)
                        .line_height(20.)
                        .text_color(color::text_secondary()),
                )
                .child(match &gateway_url {
                    Some(_) => badge("Online", Tone::Success),
                    None => badge("APP_URL not set", Tone::Warning),
                }),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(12.)
                .h(48.)
                .pl(16.)
                .pr(8.)
                .rounded(12.)
                .bg(color::surface_tertiary())
                .child(match &gateway_url {
                    Some(url) => text(url.clone())
                        .attr("data-gateway-url", url.clone())
                        .text_size(13.)
                        .line_height(20.)
                        .font_mono()
                        .flex_1()
                        .min_w(0.)
                        .truncate()
                        .text_color(color::text())
                        .copy_on_click(url.clone()),
                    None => text("Configure APP_URL to reveal the gateway URL.")
                        .text_size(13.)
                        .line_height(20.)
                        .flex_1()
                        .min_w(0.)
                        .text_color(color::text_tertiary()),
                })
                .when_some(gateway_url.clone(), |field, url| {
                    field.child(
                        div()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .size(32.)
                            .rounded(999.)
                            .group()
                            .hover(|s| s.bg(color::fill_secondary()))
                            .accessibility_role(prism::Role::Button)
                            .accessibility_label("Copy gateway URL")
                            .tooltip("Copy gateway URL")
                            .child(
                                icon("copy", 16.)
                                    .text_color(color::icon_secondary())
                                    .group_hover(|s| s.text_color(color::text())),
                            )
                            .copy_on_click(url),
                    )
                }),
        )
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(8.)
                .child(
                    div()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .gap(12.)
                        .child(if home.admin {
                            link_to(div().child(tool_mode), "/settings")
                        } else {
                            div().child(tool_mode)
                        })
                        .child(clients),
                )
                .child(link_pill(
                    "Install in a client",
                    &format!("/tokens?install=1&client={}", screen.query.client.id()),
                    Look::Primary,
                    Some("download"),
                )),
        )
}

fn no_mcps(admin: bool) -> Div {
    card().attr("data-section", "empty").w_full().child(
        empty_state(
            "plug",
            "No MCPs yet",
            if admin {
                "Create an MCP to start routing agent traffic."
            } else {
                "An admin of this team adds the MCPs its agents can reach."
            },
        )
        .when(admin, |empty| {
            empty.child(link_pill(
                "Add MCP",
                "/mcps/new",
                Look::Primary,
                Some("plus"),
            ))
        }),
    )
}

fn mcp_subtitle(mcp: &Mcp) -> String {
    match mcp.health() {
        McpHealth::AwaitingSignIn | McpHealth::SignInRejected(_) => {
            format!("{} · awaiting OAuth", transport(mcp))
        }
        McpHealth::Failing(_) => mcp
            .last_error
            .clone()
            .filter(|error| !error.is_empty())
            .unwrap_or_else(|| format!("{} · connection failed", transport(mcp))),
        McpHealth::Untested => format!("{} · not tested yet", transport(mcp)),
        McpHealth::Ready if mcp.enabled => transport(mcp).to_string(),
        McpHealth::Ready => format!("{} · disabled", transport(mcp)),
    }
}

/// A row of a card (`.list-row`): its icon, a title and a line under it,
/// and what goes at its end.
fn list_row(icon_name: &str, title: String, subtitle: String, end: Div) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .min_w(0.)
        .px(20.)
        .py(12.)
        .border_bottom(1., color::border_secondary())
        .hover(|s| s.bg(color::surface_secondary()))
        .child(tile(icon_name))
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .child(
                    text(title)
                        .text_size(13.)
                        .line_height(20.)
                        .medium()
                        .truncate()
                        .text_color(color::text()),
                )
                .child(
                    text(subtitle)
                        .text_size(12.)
                        .line_height(16.)
                        .line_clamp(2)
                        .text_color(color::text_secondary()),
                ),
        )
        .child(end)
}

fn mcps_card(home: &Home) -> Div {
    let needs_someone = |mcp: &&Mcp| mcp.health().needs_attention();
    let mut waiting: Vec<&Mcp> = home.mcps.iter().filter(needs_someone).collect();
    waiting.sort_by_key(|mcp| {
        let health = mcp.health();
        (!health.awaits_sign_in(), !health.is_failing())
    });
    let ready: Vec<&Mcp> = home.mcps.iter().filter(|mcp| !needs_someone(mcp)).collect();
    let row = |mcp: &Mcp| {
        let path = if home.admin {
            format!("/mcps/{}/edit", mcp.id)
        } else {
            "/mcps".into()
        };
        link_to(
            list_row(
                crate::mcp_templates::icon_of(mcp),
                mcp.name.clone(),
                mcp_subtitle(mcp),
                if mcp.enabled {
                    mcp_status_badge(mcp.status)
                } else {
                    badge("Disabled", Tone::Neutral)
                },
            )
            .attr("data-mcp", mcp.slug.clone()),
            &path,
        )
    };
    let hidden = waiting.len().saturating_sub(SIDE_ROWS);
    let disabled = ready.iter().filter(|mcp| !mcp.enabled).count();
    let mut card = card()
        .attr("data-section", "mcps")
        .child(
            card_header("MCPs", Some("Connection status".into())).child(link_pill(
                "View all",
                "/mcps",
                Look::Tertiary,
                None,
            )),
        )
        .children(waiting.iter().take(SIDE_ROWS).map(|mcp| row(mcp)));
    if hidden > 0 {
        card = card.child(link_to(
            list_row(
                "plug",
                format!("{} more", number(hidden as i64)),
                "Not connected yet".into(),
                div(),
            ),
            "/mcps",
        ));
    }
    if ready.len() > 3 {
        let mut subtitle = format!("{} enabled", number((ready.len() - disabled) as i64));
        if disabled > 0 {
            subtitle.push_str(&format!(" · {} disabled", number(disabled as i64)));
        }
        card.child(link_to(
            list_row(
                "plug",
                format!(
                    "{}{}",
                    number(ready.len() as i64),
                    if waiting.is_empty() {
                        " MCPs"
                    } else {
                        " other MCPs"
                    }
                ),
                subtitle,
                if disabled == 0 {
                    mcp_status_badge(McpStatus::Ready)
                } else {
                    div()
                },
            ),
            "/mcps",
        ))
    } else {
        card.children(ready.into_iter().map(row))
    }
}

fn token_subtitle(token: &AccessToken, state: TokenState, now: Timestamp) -> String {
    let how = if token.source == TokenSource::Oauth {
        "OAuth"
    } else {
        "Manual"
    };
    let when = match (
        state,
        connection_expires_at(token),
        token.revoked_at,
        token.last_used_at,
    ) {
        (TokenState::Revoked, _, Some(revoked_at), _) => {
            format!("revoked {}", revoked_at.as_datetime().format("%d/%m/%Y"))
        }
        (TokenState::Expired, Some(expires_at), ..) => {
            format!("expired {}", expires_at.as_datetime().format("%d/%m/%Y"))
        }
        (TokenState::Expiring, Some(expires_at), ..) => {
            format!("expires {}", relative(expires_at, now))
        }
        (.., Some(used_at)) => format!("used {}", relative(used_at, now)),
        _ => "never used".into(),
    };
    format!("{how} · {when}")
}

fn tokens_card(home: &Home) -> Div {
    let card = card().attr("data-section", "tokens").child(
        card_header(
            "Access tokens",
            Some("Clients connected to the gateway".into()),
        )
        .child(link_pill("View all", "/tokens", Look::Tertiary, None)),
    );
    if home.tokens.is_empty() {
        return card.child(
            empty_state(
                "key-round",
                "No access tokens yet",
                "Create a token, or connect a client with OAuth.",
            )
            .child(link_pill(
                "Create token",
                "/tokens/new",
                Look::Secondary,
                Some("plus"),
            )),
        );
    }
    card.children(home.tokens.iter().take(SIDE_ROWS).map(|token| {
        let state = token_state(token, home.now);
        link_to(
            list_row(
                "key-round",
                token.name.clone(),
                token_subtitle(token, state, home.now),
                token_state_badge(state),
            )
            .attr("data-token", token.id.to_string()),
            "/tokens",
        )
    }))
}

fn called_tool(log: &McpCallLog) -> String {
    match (&log.mcp_slug, &log.tool_name) {
        (Some(slug), Some(tool)) => format!("{slug}__{tool}"),
        _ => log.requested_tool_name.clone(),
    }
}

fn activity_card(home: &Home) -> Option<Div> {
    let activity = home.activity.as_ref()?;
    let mut card = card().attr("data-section", "activity").child(
        card_header(
            "Gateway activity",
            Some(format!(
                "Tool calls · last {ACTIVITY_DAYS} days · {}",
                activity.time_zone
            )),
        )
        .child(link_pill("Open logs", "/logs", Look::Tertiary, None)),
    );
    if activity.total == 0 {
        card = card.child(
            empty_state(
                "activity",
                format!("No tool calls in the last {ACTIVITY_DAYS} days"),
                if activity.logging_off {
                    "Call logging is off. Enable logging in Settings to capture new calls."
                } else {
                    "Make a tool call through the MCP gateway to see it here."
                },
            )
            .when(activity.logging_off, |empty| {
                empty.child(link_pill(
                    "Open settings",
                    "/settings",
                    Look::Secondary,
                    None,
                ))
            }),
        );
    } else {
        let change = activity
            .change()
            .map(|change| format!("{change:+}% vs previous {ACTIVITY_DAYS} days"));
        let mut chart = ui::bar_chart().height(132.);
        for day in &activity.days {
            chart = chart.bar(day.label.clone(), day.value as f64);
        }
        card = card.child(
            div()
                .flex_col()
                .gap(20.)
                .px(20.)
                .pt(20.)
                .pb(16.)
                .border_bottom(1., color::border_secondary())
                .child(
                    div()
                        .flex_row()
                        .items_end()
                        .gap(12.)
                        .child(
                            text(number(activity.total))
                                .attr("data-activity-total", activity.total.to_string())
                                .text_size(24.)
                                .line_height(32.)
                                .semibold()
                                .tabular_nums()
                                .text_color(color::text()),
                        )
                        .child(
                            text(format!(
                                "{} · {}{}",
                                if activity.total == 1 { "call" } else { "calls" },
                                counted(activity.errors, "error", "errors"),
                                change
                                    .map(|change| format!(" · {change}"))
                                    .unwrap_or_default()
                            ))
                            .text_size(13.)
                            .line_height(24.)
                            .text_color(color::text_secondary()),
                        ),
                )
                .child(chart),
        );
    }
    let now = home.now;
    let call_icon = |log: &McpCallLog| {
        home.mcps
            .iter()
            .find(|mcp| Some(mcp.id) == log.mcp_id)
            .map(crate::mcp_templates::icon_of)
            .unwrap_or("square-terminal")
    };
    Some(card.children(activity.recent.iter().map(|log| {
        link_to(
            list_row(
                call_icon(log),
                called_tool(log),
                format!(
                    "{} · {} · {}",
                    log.mcp_name
                        .as_deref()
                        .or(log.mcp_slug.as_deref())
                        .unwrap_or("Unknown MCP"),
                    log.access_token_name,
                    relative(log.created_at, now)
                ),
                match log.outcome {
                    CallOutcome::Success => badge("Success", Tone::Success),
                    CallOutcome::Error => badge("Error", Tone::Critical),
                },
            )
            .attr("data-call", log.id.to_string()),
            &format!("/logs?range=all&logId={}", log.id),
        )
    })))
}

/// The greeting of an administrator (`.hero__greeting`): centred, its
/// second line what is behind the endpoint.
fn greeting(home: &Home) -> Div {
    let sentence = match (home.mcps.len(), home.enabled_mcps()) {
        (0, _) => "Add your first MCP to get started.".to_string(),
        (_, 0) => "No MCP is enabled right now.".into(),
        (_, 1) => "1 MCP behind one endpoint.".into(),
        (_, enabled) => format!("{} MCPs behind one endpoint.", number(enabled as i64)),
    };
    let name = home
        .first_name
        .as_ref()
        .map(|name| format!(", {name}"))
        .unwrap_or_default();
    div()
        .attr("data-page-header", "")
        .flex_col()
        .items_center()
        .child(
            text(format!("Welcome back{name}."))
                .heading(1)
                .text_size(24.)
                .line_height(32.)
                .semibold()
                .text_center()
                .text_color(color::text()),
        )
        .child(
            text(sentence)
                .text_size(20.)
                .line_height(28.)
                .semibold()
                .text_center()
                .text_color(color::text_tertiary()),
        )
}

impl Render for HomeScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Home").child(text("Sign in to see this page"));
        };
        let Some(home) = self.home.clone() else {
            let error = self.error.clone().unwrap_or_default();
            return app_screen(&viewer, "/", "Home", div().child(text(error)), cx);
        };
        let empty = home.mcps.is_empty();
        let mut content = div().flex_col().gap(24.);
        if let Some(bar) = context_bar(self, &home, cx) {
            content = content.child(bar);
        }
        // The greeting, the endpoint and what needs someone, centred
        // (`.hero`); a member gets the plain page header.
        let mut hero = div()
            .attr("data-hero", "")
            .flex_col()
            .items_center()
            .gap(20.)
            .py(12.);
        if home.admin {
            hero = hero.child(greeting(&home));
        } else {
            content = content.child(page_header(
                "Home",
                format!(
                    "Signed in as {}. Use the MCPs of this team with access tokens of your own.",
                    home.display_name
                ),
            ));
        }
        hero = hero.child(if empty {
            no_mcps(home.admin)
        } else {
            endpoint_card(self, &viewer, &home, cx)
        });
        if let Some(attention) = attention(&home) {
            hero = hero.child(attention);
        }
        content = content.child(hero);
        if !empty {
            content = content.child(kpis(&home));
            content = content.child(match activity_card(&home) {
                // The main card and a 360px column of side cards (`.overview`).
                // In a narrow window the side cards go under it.
                Some(activity) => div()
                    .grid()
                    .cols(1)
                    .at_width(MOBILE_WIDTH, |s| {
                        s.grid_cols([
                            prism::minmax(0., prism::fr(1.)),
                            prism::GridTrack::from(360.),
                        ])
                    })
                    .items_start()
                    .gap(16.)
                    .child(activity)
                    .child(
                        div()
                            .flex_col()
                            .gap(16.)
                            .min_w(0.)
                            .child(mcps_card(&home))
                            .child(tokens_card(&home)),
                    ),
                None => div()
                    .grid()
                    .cols(1)
                    .at_width(MOBILE_WIDTH, |s| s.cols(2))
                    .items_start()
                    .gap(16.)
                    .child(mcps_card(&home))
                    .child(tokens_card(&home)),
            });
        }
        app_screen(&viewer, "/", "Home", content, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_offset_of_the_browser() {
        assert_eq!(
            browser_offset(Some("a=b; prism_tz=7200")),
            Some("+02:00".into())
        );
        assert_eq!(
            browser_offset(Some("prism_tz=-12600")),
            Some("-03:30".into())
        );
        assert_eq!(browser_offset(Some("prism_tz=0")), Some("+00:00".into()));
        assert_eq!(browser_offset(Some("prism_tz=999999")), None);
        assert_eq!(browser_offset(Some("prism_tz=x")), None);
        assert_eq!(browser_offset(None), None);
    }
}
