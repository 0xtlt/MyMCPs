//! `/mcps`: the MCPs of the team, searched and filtered as the address
//! says, with their status kept current while the page is open. What a row
//! does goes through the handler of its route: `POST /mcps/{id}/toggle`,
//! `/probe` and `/update`, `DELETE /mcps/{id}`. Adding and editing one are
//! the dialogs of `/mcps/new` and `/mcps/{id}/edit`, pages the server
//! draws, as are the tool approvals and the OAuth flow of an MCP.

use std::time::Duration;

use axum::extract::{OriginalUri, Path, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, Method};
use mymcps_core::models::{McpStatus, McpTransport};
use prism::prelude::*;
use prism::ui;
use prism::{Div, InputEvent, Params, RequestKind};
use serde_json::{Map, Value, json};

use crate::auth::{Auth, CurrentTeam};
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer};
use crate::live::chrome::{
    Look, MOBILE_WIDTH, Tone, app_screen, badge, banner, card, cell_text, chip, color, empty_state,
    icon, icon_button, link_pill, mcp_status_badge, open, page_header, pill, plain_badge,
    show_flashes, switch, table_heading as heading, tile,
};
use crate::live::viewer;
use crate::mcp_view::{McpView, NO_APP_URL, ROWS_PER_PAGE, auth_display, href};
use crate::redirect::redirect_to;
use crate::routes::mcps::{EDITING_KEY, Registry, find_mcp};
use crate::session::Session;
use crate::state::AppState;
use crate::validators::mcp::{AUTH_LABELS, McpListQuery};
use crate::validators::session::FLASHED_RECORD_ID_VALIDATOR;
use crate::views::charts::number;

/// How often an open list reads the MCPs again: their status changes as
/// the gateway reaches them.
const REFRESH: Duration = Duration::from_secs(10);

/// After a save that left something to do, the form of that MCP opens
/// again: its page is the server's, `/mcps/{id}/edit`, which shows the
/// messages of the save. Only an MCP of the team does: a flashed id the
/// server did not write opens nothing.
pub async fn reopen_editing(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    if request.method() == Method::GET {
        let session = request
            .extensions()
            .get::<Session>()
            .cloned()
            .unwrap_or_default();
        let team = request
            .extensions()
            .get::<Auth>()
            .and_then(|auth| auth.team.clone())
            .filter(|membership| membership.role.is_admin());
        let editing = session
            .flashed(EDITING_KEY)
            .and_then(|id| FLASHED_RECORD_ID_VALIDATOR.validate(&id).ok())
            .and_then(|id| id.as_i64());
        if let (Some(id), Some(team)) = (editing, team) {
            let mcp = find_mcp(&state, &CurrentTeam(team), &id.to_string()).await;
            if let Ok(Some(mcp)) = mcp {
                session.reflash();
                let query = request
                    .uri()
                    .query()
                    .map(|query| format!("?{query}"))
                    .unwrap_or_default();
                return redirect_to(&format!("/mcps/{}/edit{query}", mcp.id));
            }
        }
    }
    next.run(request).await
}

/// `GET /mcps/{id}/edit` or `/mcps/{id}/tools` of an MCP the team does
/// not have goes back to the list with a message, as the pages did.
pub async fn find_guard(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
    next: Next,
) -> Response {
    let session = request
        .extensions()
        .get::<Session>()
        .cloned()
        .unwrap_or_default();
    let team = request
        .extensions()
        .get::<Auth>()
        .and_then(|auth| auth.team.clone());
    let found = match team {
        Some(team) => find_mcp(&state, &CurrentTeam(team), &id).await,
        None => Ok(None),
    };
    match found {
        Ok(Some(_)) => next.run(request).await,
        Ok(None) => {
            session.flash("error", "MCP not found");
            redirect_to(&crate::redirect::with_query("/mcps", request.uri().query()))
        }
        Err(error) => crate::error::AppError::from(error).into_response(),
    }
}

pub struct McpsScreen {
    viewer: Option<Viewer>,
    query: McpListQuery,
    registry: Option<Registry>,
    error: Option<String>,
}

fn read(viewer: &Viewer) -> Result<Registry, String> {
    // The account of now, never the handshake's: a socket may outlive a
    // sign-out, a new password or a removal from the team.
    let viewer = &viewer.current().ok_or("Sign in to see this page")?;
    let team = viewer.team().ok_or("Sign in to see this page")?;
    viewer
        .block_on(Registry::read(&viewer.state, team.team.id))
        .map_err(|error| error.to_string())
}

pub fn build(cx: &mut App, params: &Params) -> Entity<McpsScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let mut input = Map::new();
    for (name, value) in params.query_pairs() {
        input.insert(name.clone(), Value::String(value.clone()));
    }
    let query = McpListQuery::read(&input);
    let (registry, error) = match viewer.as_ref().map(read) {
        Some(Ok(registry)) => (Some(registry), None),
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
                    let Some(viewer) = cx
                        .update_entity(&this, |screen: &mut McpsScreen, _| screen.viewer.clone())
                        .flatten()
                    else {
                        return;
                    };
                    let registry = cx.background(move || read(&viewer)).await;
                    if cx
                        .update_entity(&this, |screen, _| {
                            if let Ok(registry) = registry {
                                screen.registry = Some(registry);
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
        McpsScreen {
            viewer,
            query,
            registry,
            error,
        }
    })
}

/// What a row asks of an MCP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    /// On or off.
    Toggle(bool),
    /// Test the connection.
    Probe,
    /// Install the latest version of its npm package.
    Update,
    Delete,
}

impl Action {
    fn path(self, id: i64) -> String {
        match self {
            Self::Toggle(_) => format!("/mcps/{id}/toggle"),
            Self::Probe => format!("/mcps/{id}/probe"),
            Self::Update => format!("/mcps/{id}/update"),
            Self::Delete => format!("/mcps/{id}"),
        }
    }
}

/// What the handler of an action flashed: its message, or its error.
type Outcome = Option<Result<String, String>>;

/// Runs an action through the handler of its route, as a form of the row
/// would have sent it, and reads back what it flashed.
fn run(viewer: &Viewer, id: i64, action: Action) -> Option<(Answer, Outcome)> {
    let viewer = viewer.current()?;
    let team = viewer.admin_team()?.clone();
    let browser = viewer.browser();
    let state = State(viewer.state.clone());
    let session = browser.session.clone();
    let uri = OriginalUri(action.path(id).parse().ok()?);
    let path = Path(id.to_string());
    let team = CurrentTeam(team);
    // The answer of a row of the list, not of the edit dialog.
    let from_list = || {
        let mut input = Map::new();
        input.insert("from".into(), json!("list"));
        Input(input)
    };
    let response = viewer.block_on(async {
        match action {
            Action::Toggle(enabled) => {
                let mut input = Map::new();
                input.insert("enabled".into(), json!(enabled));
                crate::routes::mcps::toggle(
                    state,
                    session,
                    team,
                    uri,
                    HeaderMap::new(),
                    path,
                    Input(input),
                )
                .await
                .into_response()
            }
            Action::Probe => crate::routes::mcps::probe(
                state,
                session,
                team,
                uri,
                HeaderMap::new(),
                path,
                from_list(),
            )
            .await
            .into_response(),
            Action::Update => crate::routes::mcps::update_npm(
                state,
                session,
                team,
                uri,
                HeaderMap::new(),
                path,
                from_list(),
            )
            .await
            .into_response(),
            Action::Delete => {
                crate::routes::mcps::destroy(state, session, team, uri, HeaderMap::new(), path)
                    .await
                    .into_response()
            }
        }
    });
    let answer = viewer.block_on(Answer::read(response));
    let flashed = Session::from_values(browser.session.snapshot());
    let outcome = flashed
        .flashed_text("error")
        .map(Err)
        .or_else(|| flashed.flashed_text("success").map(Ok));
    Some((answer, outcome))
}

impl McpsScreen {
    /// Another search, filter or page: the address follows it.
    fn set_query(&mut self, query: McpListQuery, cx: &mut Context<Self>) {
        let mut pairs: Vec<(&str, String)> = Vec::new();
        if let Some(q) = query.q.as_ref().filter(|q| !q.is_empty()) {
            pairs.push(("q", q.clone()));
        }
        if let Some(status) = query.status {
            pairs.push(("status", status.as_str().to_string()));
        }
        if let Some(transport) = query.transport {
            pairs.push(("transport", transport.as_str().to_string()));
        }
        if let Some(auth) = &query.auth {
            pairs.push(("auth", auth.clone()));
        }
        if let Some(page) = query.page.filter(|page| *page > 1) {
            pairs.push(("page", page.to_string()));
        }
        cx.replace_query(pairs.iter().map(|(name, value)| (*name, value.as_str())));
        self.query = query;
    }

    /// Runs what a row asked, then says how it went and reads the MCPs again.
    fn act(&mut self, id: i64, action: Action, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        let name = self
            .registry
            .as_ref()
            .and_then(|registry| registry.mcps.iter().find(|mcp| mcp.id == id))
            .map(|mcp| mcp.name.clone())
            .unwrap_or_else(|| "the MCP".into());
        match action {
            Action::Probe => ui::show_toast(cx, ui::toast(format!("Testing {name}…"))),
            Action::Update => ui::show_toast(cx, ui::toast(format!("Updating {name}…"))),
            _ => {}
        }
        cx.spawn(async move |this, cx| {
            let done = cx
                .background(move || {
                    let done = run(&viewer, id, action);
                    (done, read(&viewer).ok())
                })
                .await;
            if done.0.is_none() && done.1.is_none() {
                cx.update(|cx| cx.open_url("/mcps"));
                return;
            }
            cx.update(|cx| match &done.0 {
                Some((_, Some(Err(error)))) => {
                    ui::show_toast(cx, ui::toast(error.clone()).tone(ui::Variant::Danger));
                }
                Some((_, Some(Ok(message)))) => ui::show_toast(cx, ui::toast(message.clone())),
                _ => ui::show_toast(
                    cx,
                    ui::toast("Admin access required").tone(ui::Variant::Danger),
                ),
            });
            if let (_, Some(registry)) = done {
                cx.update_entity(&this, |screen, _| screen.registry = Some(registry));
            }
        });
    }

    /// Asks before deleting: it cannot be undone.
    fn confirm_delete(&mut self, id: i64, name: String, cx: &mut Context<Self>) {
        let delete = cx.listener(move |this, _, cx| this.act(id, Action::Delete, cx));
        cx.show_alert(
            Alert::new(format!("Delete {name}?"))
                .message("This cannot be undone.")
                .destructive("Delete", delete)
                .cancel("Cancel"),
        );
    }
}

fn transport_label(transport: McpTransport) -> &'static str {
    match transport {
        McpTransport::Http => "HTTP",
        McpTransport::Npm => "npm",
        McpTransport::Builtin => "Built-in",
    }
}

/// One filter of the toolbar: a chip that names it, or the value it keeps,
/// and opens the menu of its values (`.chip` and its `.menu`). The chip
/// carries the value in effect (`data-status="error"`, `all` for none).
fn filter<T: Copy + PartialEq + 'static>(
    name: &'static str,
    all: &'static str,
    choices: Vec<(T, &'static str, &'static str)>,
    current: Option<T>,
    with: impl Fn(&McpListQuery, Option<T>) -> McpListQuery + Copy + 'static,
    screen: &McpsScreen,
    cx: &mut Context<McpsScreen>,
) -> Div {
    let attribute = format!("data-{}", name.to_lowercase());
    let chosen = choices
        .iter()
        .find(|(value, ..)| Some(*value) == current)
        .map(|(_, id, label)| (*id, *label));
    let mut menu = Menu::titled(name);
    let options = std::iter::once((None, all)).chain(
        choices
            .into_iter()
            .map(|(value, _, label)| (Some(value), label)),
    );
    for (value, label) in options {
        let next = McpListQuery {
            page: None,
            ..with(&screen.query, value)
        };
        menu = menu.item(
            MenuItem::new(label)
                .checked(current == value)
                .on_select(cx.listener(move |this, _, cx| this.set_query(next.clone(), cx))),
        );
    }
    chip(name, chosen.map(|(_, label)| label))
        .attr(attribute, chosen.map_or("all", |(id, _)| id))
        .on_click_menu(menu)
}

/// The row above the table (`.toolbar`): the search, the filters, and how
/// many MCPs they let through.
fn toolbar(screen: &McpsScreen, summary: String, cx: &mut Context<McpsScreen>) -> Div {
    let query = &screen.query;
    let statuses = filter(
        "Status",
        "All statuses",
        [McpStatus::Ready, McpStatus::Draft, McpStatus::Error]
            .into_iter()
            .map(|status| {
                (
                    status,
                    status.as_str(),
                    crate::views::mcp_status_label(status),
                )
            })
            .collect(),
        query.status,
        |query, status| McpListQuery {
            status,
            ..query.clone()
        },
        screen,
        cx,
    );
    let transports = filter(
        "Transport",
        "All transports",
        McpTransport::ALL
            .iter()
            .map(|transport| (*transport, transport.as_str(), transport_label(*transport)))
            .collect(),
        query.transport,
        |query, transport| McpListQuery {
            transport,
            ..query.clone()
        },
        screen,
        cx,
    );
    let auth = filter(
        "Auth",
        "All auth types",
        AUTH_LABELS
            .into_iter()
            .map(|label| (label, label, auth_display(label)))
            .collect(),
        AUTH_LABELS
            .into_iter()
            .find(|label| query.auth.as_deref() == Some(*label)),
        |query, auth: Option<&'static str>| McpListQuery {
            auth: auth.map(str::to_string),
            ..query.clone()
        },
        screen,
        cx,
    );
    let filtered = query.status.is_some() || query.transport.is_some() || query.auth.is_some();
    div()
        .attr("data-section", "filters")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(12.)
        .min_w(0.)
        .min_h(32.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .w(320.)
                .h(32.)
                .px(10.)
                .rounded(8.)
                .border(1.)
                .border_color(color::border_control())
                .bg(color::input())
                .shadow(prism::Shadow::new(0., 1., 2., prism::rgba(0x0b0f12, 0.05)))
                .focus_within(|s| s.border_color(color::border_focus()))
                .child(icon("search", 16.).text_color(color::icon_secondary()))
                .child(
                    text_input()
                        .attr("data-testid", "mcp-search")
                        .placeholder("Search MCPs")
                        .accessibility_label("Search MCPs")
                        .value(query.q.clone().unwrap_or_default())
                        .flex_1()
                        .min_w(0.)
                        .text_size(13.)
                        .h(30.)
                        .p(0.)
                        .border(0.)
                        .rounded(0.)
                        .bg(prism::Color::TRANSPARENT)
                        .focus(|s| s.shadow_none())
                        .on_input(cx.listener(|this, e: &InputEvent, cx| {
                            let next = McpListQuery {
                                q: Some(e.value.trim().to_string()).filter(|q| !q.is_empty()),
                                page: None,
                                ..this.query.clone()
                            };
                            this.set_query(next, cx);
                        })),
                ),
        )
        .child(statuses)
        .child(transports)
        .child(auth)
        .when(filtered, |bar| {
            bar.child(
                pill("Clear", Look::Tertiary, Some("x"))
                    .attr("data-action", "clear-filters")
                    .on_click(cx.listener(|this, _, cx| {
                        let next = McpListQuery {
                            q: this.query.q.clone(),
                            ..McpListQuery::default()
                        };
                        this.set_query(next, cx)
                    })),
            )
        })
        .child(
            text(summary)
                .attr("data-testid", "mcp-count")
                .ml_auto()
                .text_size(13.)
                .line_height(20.)
                .nowrap()
                .text_color(color::text_secondary()),
        )
}

/// The second line of the endpoint: why the last connection failed, else
/// the version of the package that is installed, else the tailnet.
fn endpoint_note(mcp: &McpView) -> Option<(String, bool)> {
    if let Some(error) = mcp
        .last_error
        .as_ref()
        .filter(|error| mcp.status == McpStatus::Error && !error.is_empty())
    {
        return Some((error.clone(), true));
    }
    if let (McpTransport::Npm, Some(installed)) = (mcp.transport, &mcp.npm_installed_version) {
        return Some((format!("installed {installed}"), false));
    }
    mcp.tailnet
        .as_ref()
        .map(|tailnet| (format!("via tailnet {tailnet}"), false))
}

/// The other actions of a row, in the order of the design, in a menu.
fn row_menu(
    mcp: &McpView,
    viewer: &Viewer,
    query: &McpListQuery,
    cx: &mut Context<McpsScreen>,
) -> Menu {
    let id = mcp.id;
    let mut menu = Menu::new().item(
        MenuItem::new("Test connection")
            .on_select(cx.listener(move |this, _, cx| this.act(id, Action::Probe, cx))),
    );
    if mcp.tracks_latest() {
        menu = menu.item(
            MenuItem::new("Update MCP")
                .on_select(cx.listener(move |this, _, cx| this.act(id, Action::Update, cx))),
        );
    }
    menu = menu.item(MenuItem::new("Tool approvals").on_select(open(format!("/mcps/{id}/tools"))));
    let oauth = if mcp.can_connect() || (mcp.oauth_required && !mcp.has_oauth_access_token) {
        Some("Connect")
    } else if mcp.oauth_required || mcp.can_reauthorize() {
        Some("Re-authorize")
    } else {
        None
    };
    if let Some(label_) = oauth {
        menu = menu.item(if !viewer.page.app_url_configured {
            MenuItem::new(format!("{label_} ({NO_APP_URL})")).enabled(false)
        } else if mcp.oauth_pasted_callback {
            // The provider redirects to a loopback address, pasted back in the edit dialog.
            MenuItem::new(label_).on_select(open(href(&format!("/mcps/{id}/edit"), query, &[])))
        } else {
            MenuItem::new(label_).on_select(open(format!("/mcps/{id}/oauth/start")))
        });
    }
    let enabled = mcp.enabled;
    let name = mcp.name.clone();
    menu.separator()
        .item(
            MenuItem::new(if enabled { "Disable" } else { "Enable" }).on_select(
                cx.listener(move |this, _, cx| this.act(id, Action::Toggle(!enabled), cx)),
            ),
        )
        .item(
            MenuItem::new("Delete").destructive().on_select(
                cx.listener(move |this, _, cx| this.confirm_delete(id, name.clone(), cx)),
            ),
        )
}

fn row(
    mcp: &McpView,
    viewer: &Viewer,
    query: &McpListQuery,
    cx: &mut Context<McpsScreen>,
) -> prism::TableRow {
    let id = mcp.id;
    let admin = viewer.is_admin();
    let status = if mcp.enabled {
        mcp_status_badge(mcp.status)
    } else {
        badge("Disabled", Tone::Neutral)
    };
    let name = div()
        .attr("data-mcp", mcp.slug.clone())
        .flex_row()
        .items_center()
        .gap(12.)
        .w_full()
        .min_w(0.)
        .child(tile(mcp.icon))
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .child(
                    cell_text(mcp.name.clone())
                        .medium()
                        .text_color(color::text()),
                )
                .child(
                    text(mcp.slug.clone())
                        .w_full()
                        .text_size(12.)
                        .line_height(16.)
                        .font_mono()
                        .truncate()
                        .text_color(color::text_tertiary()),
                ),
        );
    let endpoint = div()
        .flex_col()
        .w_full()
        .min_w(0.)
        .child(if mcp.transport == McpTransport::Builtin {
            cell_text(mcp.endpoint_label()).text_color(color::text_secondary())
        } else {
            cell_text(mcp.endpoint_label())
                .text_size(12.)
                .line_height(16.)
                .font_mono()
                .text_color(color::text())
        })
        .when_some(endpoint_note(mcp), |endpoint, (note, error)| {
            endpoint.child(
                text(note.clone())
                    .w_full()
                    .text_size(12.)
                    .line_height(16.)
                    .truncate()
                    .tooltip(note)
                    .text_color(if error {
                        color::text_critical()
                    } else {
                        color::text_tertiary()
                    }),
            )
        });
    let tools = match mcp.tool_count {
        Some(count) => cell_text(number(count as i64))
            .tabular_nums()
            .text_color(color::text_secondary()),
        None => cell_text("—").text_color(color::text_tertiary()),
    };
    let enabled = if admin {
        switch(
            format!("{} enabled", mcp.name),
            mcp.enabled,
            cx.listener(move |this, _, cx| {
                let on = this
                    .registry
                    .as_ref()
                    .and_then(|registry| registry.mcps.iter().find(|mcp| mcp.id == id))
                    .is_some_and(|mcp| mcp.enabled);
                this.act(id, Action::Toggle(!on), cx)
            }),
        )
    } else if mcp.enabled {
        badge("On", Tone::Success)
    } else {
        badge("Off", Tone::Neutral)
    };
    let actions = if admin {
        div()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(2.)
            .child(link_pill(
                "Edit",
                &href(&format!("/mcps/{id}/edit"), query, &[]),
                Look::Tertiary,
                None,
            ))
            .child(
                icon_button("ellipsis", format!("More actions for {}", mcp.name))
                    .attr("data-action", "more")
                    .on_click_menu(row_menu(mcp, viewer, query, cx)),
            )
    } else {
        div()
    };
    prism::row()
        .key(id.to_string())
        .child(cell(status))
        .child(cell(name))
        .child(cell(endpoint))
        .child(cell(plain_badge(
            auth_display(mcp.auth_label()),
            Tone::Neutral,
        )))
        .child(cell(tools))
        .child(cell(div().flex_row().child(enabled)))
        .child(cell(actions))
}

fn npm_off(registry: &Registry) -> Option<Div> {
    let npm_registered = registry.npm_registered();
    (!registry.npm_enabled && npm_registered > 0).then(|| {
        banner(
            Tone::Warning,
            "npm MCPs are turned off on this instance",
            Some(if npm_registered == 1 {
                "The npm MCP of this team does not run, and agents do not see it, until a super admin turns npm MCPs back on.".into()
            } else {
                format!(
                    "The {npm_registered} npm MCPs of this team do not run, and agents do not see them, until a super admin turns npm MCPs back on."
                )
            }),
        )
    })
}

impl Render for McpsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("MCPs").child(text("Sign in to see this page"));
        };
        let Some(registry) = self.registry.clone() else {
            let error = self.error.clone().unwrap_or_default();
            return app_screen(
                &viewer,
                "/mcps",
                "MCPs",
                div().child(banner(Tone::Critical, error, None)),
                cx,
            );
        };
        let admin = viewer.is_admin();
        let mut header = page_header(
            "MCPs",
            if admin {
                "Register upstream MCP servers. Agents reach them through MyMCPs with an access token."
            } else {
                "The upstream MCP servers of this team. Agents reach them through MyMCPs with an access token."
            },
        );
        if admin {
            header = header.child(
                link_pill("Add MCP", "/mcps/new", Look::Primary, Some("plus"))
                    .attr("data-action", "add-mcp"),
            );
        }
        let mut content = div().flex_col().gap(24.).child(header);
        if let Some(banner) = npm_off(&registry) {
            content = content.child(banner.attr("data-section", "npm-off"));
        }

        if registry.mcps.is_empty() {
            let empty = card().attr("data-section", "registry").child(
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
            );
            return app_screen(&viewer, "/mcps", "MCPs", content.child(empty), cx);
        }

        let matching = registry.matching(&self.query);
        let pages = matching.len().div_ceil(ROWS_PER_PAGE).max(1);
        let current = (self.query.page.unwrap_or(1).max(1) as usize).min(pages);
        let enabled = matching.iter().filter(|mcp| mcp.enabled).count();
        let rows: Vec<McpView> = matching
            .iter()
            .skip((current - 1) * ROWS_PER_PAGE)
            .take(ROWS_PER_PAGE)
            .map(|mcp| (*mcp).clone())
            .collect();
        let summary = format!(
            "{} {} · {} enabled",
            number(matching.len() as i64),
            if matching.len() == 1 { "MCP" } else { "MCPs" },
            number(enabled as i64)
        );
        content = content.child(toolbar(self, summary, cx));
        if rows.is_empty() {
            return app_screen(
                &viewer,
                "/mcps",
                "MCPs",
                content.child(
                    card().attr("data-section", "registry").child(
                        empty_state(
                            "search",
                            "No MCPs match",
                            "Try another search or clear the filters.",
                        )
                        .child(
                            pill("Clear filters", Look::Secondary, None).on_click(cx.listener(
                                |this, _, cx| this.set_query(McpListQuery::default(), cx),
                            )),
                        ),
                    ),
                ),
                cx,
            );
        }

        // A narrow window scrolls the table rather than cut the names and
        // endpoints down to a letter.
        let narrow = cx.viewport().0 < MOBILE_WIDTH;
        let mut table = table()
            .w_full()
            .min_w(if narrow { 880. } else { 680. })
            .cell_padding(10., 8.)
            .separators()
            .separator_color(color::border_secondary())
            // The widths of the page's `.col-*` columns, with their padding.
            .column(heading("Status").width(116.))
            .column(heading("Name"))
            .column(heading("Endpoint"))
            .column(heading("Auth").width(112.))
            .column(heading("Tools").width(88.))
            .column(heading("Enabled").width(88.))
            .column(heading("Actions").width(124.).align_end());
        for mcp in &rows {
            table = table.row(row(mcp, &viewer, &self.query, cx));
        }
        let first = (current - 1) * ROWS_PER_PAGE + 1;
        let last = first + rows.len() - 1;
        let page_button =
            |label: &str, icon_name: &str, page: usize, possible: bool, cx: &mut Context<Self>| {
                let next = McpListQuery {
                    page: u32::try_from(page).ok(),
                    ..self.query.clone()
                };
                div()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .size(32.)
                    .rounded(999.)
                    .bg(color::fill_secondary())
                    .accessibility_role(prism::Role::Button)
                    .accessibility_label(label.to_string())
                    .accessibility_disabled(!possible)
                    .child(icon(icon_name, 16.).text_color(if possible {
                        color::text()
                    } else {
                        color::text_tertiary()
                    }))
                    .when(possible, |button| {
                        button
                            .hover(|s| s.bg(color::fill_secondary_hover()))
                            .on_click(
                                cx.listener(move |this, _, cx| this.set_query(next.clone(), cx)),
                            )
                    })
            };
        let footer = div()
            .attr("data-section", "pagination")
            .flex_row()
            .items_center()
            .justify_end()
            .gap(12.)
            .pl(20.)
            .pr(12.)
            .py(10.)
            .border_top(1., color::border_secondary())
            .child(
                text(format!("{ROWS_PER_PAGE} per page"))
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_secondary()),
            )
            .child(
                text(format!(
                    "{}–{} of {}",
                    number(first as i64),
                    number(last as i64),
                    number(matching.len() as i64)
                ))
                .attr("data-testid", "mcp-range")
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
                    .child(page_button(
                        "Previous",
                        "chevron-left",
                        current.saturating_sub(1),
                        current > 1,
                        cx,
                    ))
                    .child(page_button(
                        "Next",
                        "chevron-right",
                        current + 1,
                        current < pages,
                        cx,
                    )),
            );
        content = content.child(
            card()
                .attr("data-section", "registry")
                // Fixed columns, as `.table` lays them out: the name and the
                // endpoint share the rest and cut what does not fit.
                .child(scroll_x().child(div().attr("data-table", "mcps").w_full().child(table)))
                .child(footer),
        );
        app_screen(&viewer, "/mcps", "MCPs", content, cx)
    }
}
