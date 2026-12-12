//! `/approvals`: the tool calls that agents may not make on their own, what
//! waits for a decision apart from what was decided, kept current while
//! the page is open. `/approvals/{id}` is the page of one request, behind
//! the link an agent hands over. A decision goes through the handler of
//! its route, `POST /approvals/{id}`. (`approvals_controller.ts`)

use std::time::Duration;

use axum::extract::{OriginalUri, Path, State};
use axum::response::IntoResponse;
use http::{HeaderMap, HeaderValue};
use mymcps_core::Timestamp;
use mymcps_core::models::ApprovalState;
use mymcps_gateway::approvals::SavedApprovalSummary;
use prism::prelude::*;
use prism::ui;
use prism::{Div, Params, RequestKind};
use serde_json::{Map, json};

use crate::auth::Auth;
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer};
use crate::live::chrome::{
    Look, MOBILE_WIDTH, Tone, app_screen, badge, banner, card, card_header, cell_text, code_block,
    color, empty_state, icon, icon_button, key_value, link_pill, link_to, minute, open,
    page_header, pill, second, show_flashes, table_heading, tile, value_text,
};
use crate::live::viewer;
use crate::routes::analytics::Zone;
use crate::routes::approvals::{ApprovalDetail, ApprovalView, NOT_FOUND, detail, list};
use crate::session::Session;

/// How often an open page reads the requests again: agents ask, and other
/// members decide, while it is open.
const REFRESH: Duration = Duration::from_secs(10);

/// Where a request stands, as a badge.
fn state_badge(state: ApprovalState) -> Div {
    match state {
        ApprovalState::Pending => badge("Waiting", Tone::Warning),
        ApprovalState::Approved => badge("Approved", Tone::Success),
        ApprovalState::Used => badge("Approved and run", Tone::Success),
        ApprovalState::Denied => badge("Denied", Tone::Neutral),
        ApprovalState::Expired => badge("Expired", Tone::Neutral),
    }
    .attr("data-state", state_name(state))
}

fn state_name(state: ApprovalState) -> &'static str {
    match state {
        ApprovalState::Pending => "pending",
        ApprovalState::Approved => "approved",
        ApprovalState::Used => "used",
        ApprovalState::Denied => "denied",
        ApprovalState::Expired => "expired",
    }
}

/// An instant as the page writes it, on the clock of the viewer, with the
/// instant itself in `data-at`.
fn time_text(at: Timestamp, zone: Zone, to_second: bool) -> prism::Text {
    text(if to_second {
        second(at, zone)
    } else {
        minute(at, zone)
    })
    .attr("data-at", at.to_iso())
    .attr("data-format", if to_second { "second" } else { "minute" })
}

/// What a decision asks: approve or deny.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Approve,
    Deny,
}

impl Choice {
    fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Deny => "deny",
        }
    }
}

/// Sends a decision through `POST /approvals/{id}`, as the page script
/// did, and reads back what it flashed: its message, or its error.
fn decide(viewer: &Viewer, id: &str, choice: Choice) -> Option<Result<String, String>> {
    // The account of now decides, never the handshake's.
    let viewer = &viewer.current()?;
    let user = viewer.user()?.clone();
    let browser = viewer.browser();
    let auth = Auth {
        user: Some(user),
        teams: viewer.page.teams.clone(),
        team: viewer.page.team.clone(),
    };
    let mut headers = HeaderMap::new();
    headers.insert("x-requested-with", HeaderValue::from_static("fetch"));
    let mut input = Map::new();
    input.insert("decision".into(), json!(choice.as_str()));
    let path = format!("/approvals/{id}");
    let response = viewer.block_on(async {
        crate::routes::approvals::decide(
            State(viewer.state.clone()),
            browser.session.clone(),
            auth,
            OriginalUri(path.parse().ok()?),
            headers,
            Ok(Path(id.to_string())),
            Input(input),
        )
        .await
        .ok()
        .map(IntoResponse::into_response)
    })?;
    let _ = viewer.block_on(Answer::read(response));
    let flashed = Session::from_values(browser.session.snapshot());
    flashed
        .flashed_text("error")
        .map(Err)
        .or_else(|| flashed.flashed_text("success").map(Ok))
}

fn show_outcome(cx: &mut App, outcome: Option<Result<String, String>>) {
    match outcome {
        Some(Ok(message)) => ui::show_toast(cx, ui::toast(message)),
        Some(Err(message)) => ui::show_toast(cx, ui::toast(message).tone(ui::Variant::Danger)),
        None => ui::show_toast(
            cx,
            ui::toast("The decision could not be saved").tone(ui::Variant::Danger),
        ),
    }
}

/// Reads the page again every few seconds while its socket is open.
fn keep_current<V: 'static>(
    cx: &mut Context<V>,
    live: bool,
    refresh: impl Fn(&mut V, &mut Context<V>) + 'static,
) {
    if !live {
        return;
    }
    cx.spawn(async move |this, cx| {
        loop {
            cx.sleep(REFRESH).await;
            if cx
                .update_entity(&this, |screen, cx| refresh(screen, cx))
                .is_none()
            {
                return;
            }
        }
    })
    .cancel_on_release();
}

fn is_live(cx: &App) -> bool {
    cx.request()
        .is_some_and(|request| request.kind == RequestKind::Socket)
}

// ------------------------------------------------------------------ the list

pub struct ApprovalsScreen {
    viewer: Option<Viewer>,
    waiting: Vec<ApprovalView>,
    past: Vec<ApprovalView>,
    error: Option<String>,
    /// The requests a decision is on its way for.
    deciding: Vec<String>,
}

type Lists = (Vec<ApprovalView>, Vec<ApprovalView>);

fn read_lists(viewer: &Viewer) -> Result<Lists, String> {
    // The account of now, never the handshake's: a socket may outlive a
    // sign-out, a new password or a removal from the team.
    let viewer = &viewer.current().ok_or("Sign in to see this page")?;
    let (Some(user), Some(team)) = (viewer.user(), viewer.team()) else {
        return Err("Sign in to see this page".into());
    };
    viewer
        .block_on(list(&viewer.state, user, team))
        .map_err(|error| error.to_string())
}

pub fn build(cx: &mut App, _: &Params) -> Entity<ApprovalsScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let (waiting, past, error) = match viewer.as_ref().map(read_lists) {
        Some(Ok((waiting, past))) => (waiting, past, None),
        Some(Err(error)) => (Vec::new(), Vec::new(), Some(error)),
        None => (
            Vec::new(),
            Vec::new(),
            Some("Sign in to see this page".into()),
        ),
    };
    show_flashes(cx);
    let live = is_live(cx);
    cx.new_entity(move |cx| {
        keep_current(cx, live, |screen: &mut ApprovalsScreen, cx| {
            screen.reload(cx)
        });
        ApprovalsScreen {
            viewer,
            waiting,
            past,
            error,
            deciding: Vec::new(),
        }
    })
}

impl ApprovalsScreen {
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let lists = cx.background(move || read_lists(&viewer)).await;
            if let Ok((waiting, past)) = lists {
                cx.update_entity(&this, |screen, _| {
                    screen.waiting = waiting;
                    screen.past = past;
                });
            }
        });
    }

    fn decide(&mut self, id: String, choice: Choice, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.deciding.contains(&id) {
            return;
        }
        self.deciding.push(id.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let done = cx
                .background(move || {
                    let outcome = decide(&viewer, &id, choice);
                    (id, outcome, read_lists(&viewer).ok())
                })
                .await;
            let (id, outcome, lists) = done;
            cx.update(|cx| show_outcome(cx, outcome));
            cx.update_entity(&this, |screen, _| {
                screen.deciding.retain(|other| *other != id);
                if let Some((waiting, past)) = lists {
                    screen.waiting = waiting;
                    screen.past = past;
                }
            });
        });
    }
}

/// Which of the two lists a card holds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Listing {
    Waiting,
    Past,
}

impl Listing {
    fn title(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting for a decision",
            Self::Past => "Decided or expired",
        }
    }

    fn id(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Past => "past",
        }
    }
}

/// `2 requests`, under the title of a list.
fn counted(count: usize) -> String {
    match count {
        1 => "1 request".to_string(),
        count => format!("{count} requests"),
    }
}

/// The call of a row: the icon of its MCP, the sentence it goes by, and
/// `create_issue · Linear · token Claude Desktop`.
fn call_cell(approval: &ApprovalView) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .w_full()
        .min_w(0.)
        .child(tile(approval.mcp_icon))
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .child(
                    cell_text(approval.title())
                        .medium()
                        .text_color(color::text()),
                )
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(4.)
                        .min_w(0.)
                        .child(
                            text(approval.tool_name.clone())
                                .flex_shrink_0()
                                .max_w(200.)
                                .truncate()
                                .text_size(12.)
                                .line_height(16.)
                                .font_mono()
                                .text_color(color::text_secondary()),
                        )
                        .child(
                            text(format!(
                                "· {} · token {}",
                                approval.mcp_name, approval.token_name
                            ))
                            .flex_1()
                            .min_w(0.)
                            .truncate()
                            .tooltip_when_truncated()
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_tertiary()),
                        ),
                ),
        )
}

/// What a row offers: the page of the request, and the menu that decides it
/// while it waits.
fn row_actions(
    approval: &ApprovalView,
    listing: Listing,
    viewer: &Viewer,
    screen: &ApprovalsScreen,
    cx: &mut Context<ApprovalsScreen>,
) -> Div {
    let review = link_pill(
        if listing == Listing::Waiting {
            "Review"
        } else {
            "Open"
        },
        &approval.path(),
        Look::Tertiary,
        None,
    )
    .accessibility_label(format!(
        "{}: {}",
        if listing == Listing::Waiting {
            "Review"
        } else {
            "Open"
        },
        approval.title()
    ));
    let mut actions = div()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(2.)
        .child(review);
    if approval.is_pending() {
        let deciding = screen.deciding.contains(&approval.id);
        let (approve_id, deny_id) = (approval.id.clone(), approval.id.clone());
        let mut menu = Menu::new()
            .item(MenuItem::new("Approve once").enabled(!deciding).on_select(
                cx.listener(move |this, _, cx| {
                    this.decide(approve_id.clone(), Choice::Approve, cx)
                }),
            ))
            .item(
                MenuItem::new("Deny")
                    .enabled(!deciding)
                    .destructive()
                    .on_select(cx.listener(move |this, _, cx| {
                        this.decide(deny_id.clone(), Choice::Deny, cx)
                    })),
            );
        if viewer.is_admin() {
            // Whether a tool asks is set in the Tool approvals of its MCP.
            menu = menu.separator().item(
                MenuItem::new("Stop asking for this tool…")
                    .on_select(open(format!("/mcps/{}/tools", approval.mcp_id))),
            );
        }
        actions = actions.child(
            icon_button("ellipsis", format!("Decide {}", approval.title()))
                .attr("data-action", "decide")
                .on_click_menu(menu),
        );
    }
    actions
}

/// Whether a request of `listing` has a time it waits or expires until: a
/// request denied or run has none.
fn has_until(approval: &ApprovalView, listing: Listing) -> bool {
    !matches!(
        (listing, approval.state),
        (Listing::Past, ApprovalState::Denied | ApprovalState::Used)
    )
}

fn approval_row(
    approval: &ApprovalView,
    listing: Listing,
    viewer: &Viewer,
    screen: &ApprovalsScreen,
    zone: Zone,
    cx: &mut Context<ApprovalsScreen>,
) -> prism::TableRow {
    let until = if has_until(approval, listing) {
        time_text(approval.expires_at, zone, false)
            .w_full()
            .text_size(13.)
            .line_height(20.)
            .truncate()
            .text_color(color::text_secondary())
    } else {
        cell_text("—").text_color(color::text_tertiary())
    };
    let actions = row_actions(approval, listing, viewer, screen, cx);
    prism::row()
        .key(approval.id.clone())
        .child(cell(
            call_cell(approval).attr("data-approval", approval.id.clone()),
        ))
        .child(cell(
            time_text(approval.created_at, zone, false)
                .w_full()
                .text_size(13.)
                .line_height(20.)
                .truncate()
                .text_color(color::text_secondary()),
        ))
        .child(cell(until))
        .child(cell(div().flex_row().child(state_badge(approval.state))))
        .child(cell(actions))
}

/// A request in the list of a narrow window, where the columns of the table
/// do not fit: the call, when it was asked and until when it waits, then its
/// status and its actions.
fn approval_item(
    approval: &ApprovalView,
    listing: Listing,
    viewer: &Viewer,
    screen: &ApprovalsScreen,
    zone: Zone,
    cx: &mut Context<ApprovalsScreen>,
) -> Div {
    let until_label = if listing == Listing::Waiting {
        "Waits until"
    } else {
        "Expires"
    };
    let mut times = div()
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap_x(8.)
        .min_w(0.)
        .child(times_text(format!(
            "Asked {}",
            minute(approval.created_at, zone)
        )));
    if has_until(approval, listing) {
        times = times.child(times_text(format!(
            "{until_label} {}",
            minute(approval.expires_at, zone)
        )));
    }
    div()
        .key(approval.id.clone())
        .attr("data-approval-item", approval.id.clone())
        .flex_col()
        .gap(10.)
        .min_w(0.)
        .px(20.)
        .py(14.)
        .child(call_cell(approval).attr("data-approval", approval.id.clone()))
        .child(times)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .min_w(0.)
                .child(state_badge(approval.state))
                .child(row_actions(approval, listing, viewer, screen, cx)),
        )
}

/// A time of an [`approval_item`], under its call.
fn times_text(value: String) -> prism::Text {
    text(value)
        .text_size(12.)
        .line_height(16.)
        .tabular_nums()
        .text_color(color::text_secondary())
}

fn listing_card(
    listing: Listing,
    requests: &[ApprovalView],
    viewer: &Viewer,
    screen: &ApprovalsScreen,
    cx: &mut Context<ApprovalsScreen>,
) -> Div {
    let header = card_header(listing.title(), Some(counted(requests.len())));
    let card = card().attr("data-section", listing.id()).child(header);
    if requests.is_empty() {
        return card.child(empty_state(
            "shield-check",
            "Nothing is waiting",
            "When an agent calls a tool that asks for approval, it gets a link to give you, and the call is listed here.",
        ));
    }
    let zone = viewer.zone();
    // The table needs 760 points: a narrow window lists the requests.
    if cx.viewport().0 < MOBILE_WIDTH {
        let mut list = div().attr("data-list", listing.id()).flex_col();
        for (index, approval) in requests.iter().enumerate() {
            let item = approval_item(approval, listing, viewer, screen, zone, cx);
            list = list.child(if index == 0 {
                item
            } else {
                item.border_top(1., color::border_secondary())
            });
        }
        return card.child(list);
    }
    let mut table = table()
        .w_full()
        .min_w(760.)
        .cell_padding(10., 8.)
        .separators()
        .separator_color(color::border_secondary())
        .column(table_heading("Call").min_width(220.))
        .column(table_heading("Asked").width(156.))
        .column(
            table_heading(if listing == Listing::Waiting {
                "Waits until"
            } else {
                "Expires"
            })
            .width(156.),
        )
        .column(table_heading("Status").width(152.))
        .column(table_heading("Actions").width(124.).align_end());
    for approval in requests {
        table = table.row(approval_row(approval, listing, viewer, screen, zone, cx));
    }
    card.child(scroll_x().child(div().attr("data-table", listing.id()).w_full().child(table)))
}

impl Render for ApprovalsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Approvals").child(text("Sign in to see this page"));
        };
        let mut content = div().flex_col().gap(24.).child(page_header(
            "Approvals",
            "Tool calls that agents may not make on their own. Administrators see all of them, and members the ones made with their own access tokens. Choose which tools ask from the Tool approvals of each MCP.",
        ));
        if let Some(error) = &self.error {
            content = content.child(banner(Tone::Critical, error.clone(), None));
        }
        let (waiting, past) = (self.waiting.clone(), self.past.clone());
        content = content.child(listing_card(Listing::Waiting, &waiting, &viewer, self, cx));
        if !past.is_empty() {
            content = content.child(listing_card(Listing::Past, &past, &viewer, self, cx));
        }
        app_screen(&viewer, "/approvals", "Approvals", content, cx)
    }
}

// --------------------------------------------------------- one request

pub struct ApprovalScreen {
    viewer: Option<Viewer>,
    link: String,
    detail: Option<ApprovalDetail>,
    error: Option<String>,
    deciding: bool,
}

fn read_detail(viewer: &Viewer, link: &str) -> Result<Option<ApprovalDetail>, String> {
    // The account of now, never the handshake's: a socket may outlive a
    // sign-out, a new password or a removal from the team.
    let viewer = &viewer.current().ok_or("Sign in to see this page")?;
    let (Some(user), Some(team)) = (viewer.user(), viewer.team()) else {
        return Err("Sign in to see this page".into());
    };
    viewer
        .block_on(detail(&viewer.state, user, team, link))
        .map_err(|error| error.to_string())
}

pub fn build_one(cx: &mut App, params: &Params) -> Entity<ApprovalScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let link = params.get("id").unwrap_or_default().to_string();
    let (detail, error) = match viewer.as_ref().map(|viewer| read_detail(viewer, &link)) {
        Some(Ok(Some(detail))) => (Some(detail), None),
        Some(Ok(None)) => (None, Some(NOT_FOUND.to_string())),
        Some(Err(error)) => (None, Some(error)),
        None => (None, Some("Sign in to see this page".into())),
    };
    show_flashes(cx);
    let live = is_live(cx);
    cx.new_entity(move |cx| {
        keep_current(cx, live, |screen: &mut ApprovalScreen, cx| {
            // A request that no longer waits does not change any more.
            if screen
                .detail
                .as_ref()
                .is_some_and(|detail| detail.approval.is_pending())
            {
                screen.reload(cx);
            }
        });
        ApprovalScreen {
            viewer,
            link,
            detail,
            error,
            deciding: false,
        }
    })
}

impl ApprovalScreen {
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let read = cx.background(move || read_detail(&viewer, &link)).await;
            if let Ok(Some(detail)) = read {
                cx.update_entity(&this, |screen, _| screen.detail = Some(detail));
            }
        });
    }

    fn decide(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let (Some(viewer), Some(detail)) = (self.viewer.clone(), self.detail.as_ref()) else {
            return;
        };
        if self.deciding {
            return;
        }
        self.deciding = true;
        cx.notify();
        let id = detail.approval.id.clone();
        let link = self.link.clone();
        cx.spawn(async move |this, cx| {
            let (outcome, read) = cx
                .background(move || {
                    let outcome = decide(&viewer, &id, choice);
                    (outcome, read_detail(&viewer, &link))
                })
                .await;
            cx.update(|cx| show_outcome(cx, outcome));
            cx.update_entity(&this, |screen, _| {
                screen.deciding = false;
                if let Ok(Some(detail)) = read {
                    screen.detail = Some(detail);
                }
            });
        });
    }
}

/// Who decided, and when: `Olga Owner on 05/12/2026, 14:03:12`.
fn decision(approval: &ApprovalView, zone: Zone) -> String {
    format!(
        "{} on {}",
        approval
            .decided_by
            .as_deref()
            .unwrap_or("a member who has since left"),
        approval
            .decided_at
            .map(|at| second(at, zone))
            .unwrap_or_default()
    )
}

/// What became of a request that no longer waits.
fn state_banner(approval: &ApprovalView, zone: Zone) -> Option<Div> {
    Some(match approval.state {
        ApprovalState::Pending => return None,
        ApprovalState::Approved => banner(
            Tone::Success,
            "Approved",
            Some(format!(
                "Approved by {}. The agent can run this call once, with these exact arguments, until {}.",
                decision(approval, zone),
                second(approval.expires_at, zone)
            )),
        ),
        ApprovalState::Used => banner(
            Tone::Success,
            "Approved and run",
            Some(format!(
                "Approved by {}. The agent ran the call on {}.",
                decision(approval, zone),
                approval
                    .consumed_at
                    .map_or("an unknown date".into(), |at| second(at, zone))
            )),
        ),
        // A request that no longer waits and did not run is a terminal
        // state: neutral, as its badge is.
        ApprovalState::Denied => banner(
            Tone::Neutral,
            "Denied",
            Some(format!(
                "Denied by {}. The call was not run.",
                decision(approval, zone)
            )),
        ),
        ApprovalState::Expired => banner(
            Tone::Neutral,
            "Expired",
            Some(if approval.token_ended {
                "Its access token was revoked or has expired, so the call can no longer run. It was not run, and nobody can decide it any more.".into()
            } else if approval.decided_at.is_some() {
                format!(
                    "Approved by {}, but the agent did not run the call in time. It was not run.",
                    decision(approval, zone)
                )
            } else {
                "Nobody decided in time. The call was not run, and the agent has to ask again."
                    .into()
            }),
        ),
    })
}

/// The banners above the card, in the order a person should read them: the
/// decision, what stops the call from running, what the summary warns
/// about, then how much MyMCPs knows of the call.
fn banners(detail: &ApprovalDetail, zone: Zone) -> Vec<Div> {
    let approval = &detail.approval;
    let mut banners: Vec<Div> = state_banner(approval, zone).into_iter().collect();
    if approval.is_pending() && !detail.runnable {
        banners.push(banner(
            Tone::Warning,
            "This call can no longer run",
            Some(
                "Its MCP is disabled, or its access token was revoked or has expired. Approving it changes nothing."
                    .into(),
            ),
        ));
    }
    match &detail.summary {
        Some(summary) => {
            for warning in summary.warnings.iter().flatten() {
                banners.push(banner(Tone::Warning, warning.clone(), None));
            }
            if !summary.interpreted {
                banners.push(banner(
                    Tone::Info,
                    "MyMCPs does not know what this tool does",
                    Some(format!(
                        "It lists the arguments exactly as the agent sent them. {}{}",
                        approval.mcp_name,
                        match &summary.tool_description {
                            Some(description) => format!(" describes the tool as: {description}"),
                            None => " does not describe the tool.".into(),
                        }
                    )),
                ));
            }
        }
        None => banners.push(banner(
            Tone::Critical,
            "This request can no longer be read",
            Some(
                "It was encrypted with another APP_KEY. Deny it and have the agent ask again."
                    .into(),
            ),
        )),
    }
    banners
}

fn section_title(title: &str) -> prism::Text {
    text(title)
        .heading(2)
        .text_size(16.)
        .line_height(24.)
        .semibold()
        .text_color(color::text())
}

/// What MyMCPs read in the call. Every value is shown as it is.
fn details(summary: &SavedApprovalSummary) -> Div {
    let mut section = div()
        .attr("data-section", "details")
        .flex_col()
        .gap(12.)
        .child(section_title(if summary.interpreted {
            "What it changes"
        } else {
            "Arguments"
        }));
    if summary.details.is_empty() {
        return section.child(
            text("The call has no arguments.")
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_secondary()),
        );
    }
    // Two rows may carry the same label.
    for detail in &summary.details {
        let mut value = div()
            .flex_col()
            .gap(2.)
            .child(value_text(detail.value.clone()).attr("data-detail-value", ""));
        if let Some(before) = &detail.before {
            value = value.child(
                text(format!("Now: {before}"))
                    .attr("data-detail-before", "")
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_tertiary()),
            );
        }
        section = section.child(key_value(&detail.label, value).attr("data-detail", ""));
    }
    section
}

/// The facts of a request, two by two.
fn request_facts(approval: &ApprovalView, zone: Zone) -> Div {
    let code = |value: String| {
        text(value)
            .text_size(12.)
            .line_height(20.)
            .font_mono()
            .text_color(color::text_secondary())
    };
    let pair = |main: String, extra: String| {
        div()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(6.)
            .child(value_text(main))
            .child(code(extra))
    };
    let mut facts = div()
        .attr("data-section", "request")
        .grid()
        // One fact under the other in a narrow window: two by two, values
        // such as tool names break in the middle.
        .cols(1)
        .at_width(MOBILE_WIDTH, |s| s.cols(2))
        .gap(16.)
        .child(key_value(
            "MCP",
            pair(
                approval.mcp_name.clone(),
                format!("({})", approval.mcp_slug),
            ),
        ))
        .child(key_value(
            "Tool",
            code(approval.tool_name.clone()).text_color(color::text()),
        ))
        .child(key_value(
            "Access token",
            pair(
                approval.token_name.clone(),
                format!("({}…)", approval.token_prefix),
            ),
        ));
    if approval.is_pending() {
        facts = facts.child(key_value(
            "Waits until",
            time_text(approval.expires_at, zone, true)
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text()),
        ));
    }
    div()
        .flex_col()
        .gap(12.)
        .child(section_title("Request"))
        .child(facts)
}

fn breadcrumb(title: &str) -> Div {
    div()
        .attr("data-breadcrumb", "")
        .flex_row()
        .items_center()
        .gap(6.)
        .min_w(0.)
        .accessibility_role(prism::Role::Navigation)
        .accessibility_label("Breadcrumb")
        .child(link_to(
            div().child(
                text("Approvals")
                    .text_size(13.)
                    .line_height(20.)
                    .medium()
                    .nowrap()
                    .text_color(color::text_secondary())
                    .hover(|s| s.text_color(color::text())),
            ),
            "/approvals",
        ))
        .child(icon("chevron-right", 14.).text_color(color::icon_secondary()))
        .child(
            text(title.to_string())
                .flex_1()
                .min_w(0.)
                .truncate()
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_tertiary()),
        )
}

impl Render for ApprovalScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Approval request").child(text("Sign in to see this page"));
        };
        let Some(detail) = self.detail.clone() else {
            let content = div()
                .flex_col()
                .gap(24.)
                .child(breadcrumb("Request not found"))
                .child(banner(
                    Tone::Critical,
                    self.error.clone().unwrap_or_default(),
                    None,
                ))
                .child(div().flex_row().child(link_pill(
                    "Back to approvals",
                    "/approvals",
                    Look::Secondary,
                    None,
                )));
            return app_screen(&viewer, "/approvals", "Approval request", content, cx);
        };
        let zone = viewer.zone();
        let approval = &detail.approval;
        let title = approval.title();
        let pending = approval.is_pending();
        let heading = div()
            .flex_col()
            .gap(12.)
            .child(breadcrumb(&title))
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(12.)
                    .child(state_badge(approval.state))
                    .child(
                        div()
                            .flex_row()
                            .gap(4.)
                            .child(
                                text("Asked on")
                                    .text_size(13.)
                                    .line_height(20.)
                                    .text_color(color::text_secondary()),
                            )
                            .child(
                                time_text(approval.created_at, zone, true)
                                    .text_size(13.)
                                    .line_height(20.)
                                    .text_color(color::text_secondary()),
                            ),
                    ),
            )
            .child(page_header(
                title.clone(),
                format!(
                    "An agent using the access token “{}” {} MyMCPs wrote this page from the call itself: the agent cannot change what it says.",
                    approval.token_name,
                    if pending {
                        format!(
                            "wants to do this on {}. Nothing has been done yet.",
                            approval.mcp_name
                        )
                    } else {
                        format!("asked to do this on {}.", approval.mcp_name)
                    }
                ),
            ));
        let mut content = div().flex_col().gap(24.).max_w(880.).child(heading);
        let banners = banners(&detail, zone);
        if !banners.is_empty() {
            content = content.child(
                div()
                    .attr("data-section", "banners")
                    .flex_col()
                    .gap(12.)
                    .children(banners),
            );
        }
        let mut body = div().flex_col().gap(24.).p(20.).min_w(0.);
        if let Some(summary) = &detail.summary {
            body = body.child(details(summary));
        }
        body = body.child(request_facts(approval, zone));
        if let Some(arguments) = &detail.arguments {
            body = body.child(
                code_block(
                    "Exact arguments sent by the agent",
                    arguments,
                    "Copy the arguments",
                )
                .attr("data-arguments", ""),
            );
        }
        if pending {
            body = body.child(
                text("Approving lets the agent run this call once, with these exact arguments. It then has to call the tool again: tell it once you have decided.")
                    .text_size(13.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            );
        }
        let mut request_card = card().attr("data-section", "approval").child(body);
        if pending {
            let deciding = self.deciding;
            request_card = request_card.child(
                div()
                    .attr("data-section", "decision")
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(8.)
                    .px(20.)
                    .py(14.)
                    .border_top(1., color::border_secondary())
                    .bg(color::surface_secondary())
                    .child(
                        pill("Deny", Look::Secondary, None)
                            .attr("data-decision", "deny")
                            .accessibility_disabled(deciding)
                            .on_click(cx.listener(|this, _, cx| this.decide(Choice::Deny, cx))),
                    )
                    .child(
                        pill("Approve", Look::Primary, None)
                            .attr("data-decision", "approve")
                            .accessibility_disabled(deciding)
                            .on_click(cx.listener(|this, _, cx| this.decide(Choice::Approve, cx))),
                    ),
            );
        }
        content = content.child(request_card);
        app_screen(&viewer, "/approvals", "Approval request", content, cx)
    }
}
