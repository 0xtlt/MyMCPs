//! `/mcps/{id}/tools`: which tools of an MCP run when an agent calls them,
//! and which wait for a person. One switch a tool, the bulk buttons, a
//! search; Save sends every choice through the handler of the route,
//! `PUT /mcps/{id}/tools`, and reads back what is saved.

use axum::extract::{OriginalUri, Path, State};
use axum::response::IntoResponse;
use http::{HeaderMap, HeaderValue, StatusCode};
use mymcps_upstream::approvals::ToolApprovalMode;
use prism::prelude::*;
use prism::ui;
use prism::{Div, InputEvent, Params};
use serde_json::{Map, Value, json};

use crate::auth::CurrentTeam;
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer};
use crate::live::chrome::{
    Look, Tone, app_screen, badge, banner, card, card_header, color, empty_state, icon, link_pill,
    link_to, page_header, pill, show_flashes, switch, table_heading,
};
use crate::live::kit::{self, Need};
use crate::routes::mcp_tools::{McpToolsPage, ToolRow, find_mcp, tools_page};
use crate::session::Session;

const ADMIN_REQUIRED: &str = "Admin access required";
const NOT_FOUND: &str = "MCP not found";
const SAVED: &str = "Tool approvals saved";

pub struct ToolsScreen {
    viewer: Option<Viewer>,
    id: String,
    page: Option<McpToolsPage>,
    error: Option<String>,
    /// The choice shown for each tool that can be chosen, in the order of
    /// [`McpToolsPage::choosable`]: what is saved, until the person changes it.
    modes: Vec<ToolApprovalMode>,
    search: String,
    saving: bool,
}

/// The tools of the MCP, as the viewer of now may see them.
fn read(viewer: &Viewer, id: &str) -> Result<McpToolsPage, String> {
    let viewer = viewer.current().ok_or(kit::SESSION_CHANGED)?;
    let team = viewer.admin_team_now().ok_or(ADMIN_REQUIRED)?;
    viewer.block_on(async {
        let found = find_mcp(&viewer.state, &CurrentTeam(team), id)
            .await
            .map_err(|error| error.to_string())?;
        let mut mcp = found.ok_or(NOT_FOUND)?;
        Ok(tools_page(&viewer.state, &mut mcp).await)
    })
}

fn saved_modes(page: &McpToolsPage) -> Vec<ToolApprovalMode> {
    page.choosable().map(|tool| tool.mode).collect()
}

pub fn build(cx: &mut App, params: &Params) -> Entity<ToolsScreen> {
    let id = params.get("id").unwrap_or_default().to_string();
    let viewer = kit::admit(cx, Need::SignedIn);
    let (page, error) = match viewer.as_ref().map(|viewer| read(viewer, &id)) {
        Some(Ok(page)) => (Some(page), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    show_flashes(cx);
    let modes = page.as_ref().map(saved_modes).unwrap_or_default();
    cx.new_entity(move |_| ToolsScreen {
        viewer,
        id,
        page,
        error,
        modes,
        search: String::new(),
        saving: false,
    })
}

/// The headers of a request of the page script: refusals come back as JSON.
fn script_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-requested-with", HeaderValue::from_static("fetch"));
    headers
}

/// What a save came to: the page as it is now saved, or why it was not.
enum Saved {
    Done(Box<McpToolsPage>),
    Refused(String),
    /// The account changed under the socket: the page of the path answers.
    Reload,
}

/// Sends every choice through `PUT /mcps/{id}/tools`, as the form of the
/// page sent them: how many tools it holds, then each name with its mode.
fn save(viewer: &Viewer, id: &str, choices: Vec<(String, ToolApprovalMode)>) -> Saved {
    let Some(viewer) = viewer.current() else {
        return Saved::Reload;
    };
    if viewer.admin_team_now().is_none() {
        return Saved::Refused(ADMIN_REQUIRED.into());
    }
    let mut input = Map::new();
    input.insert("toolCount".into(), json!(choices.len()));
    input.insert(
        "tools".into(),
        Value::Array(
            choices
                .iter()
                .map(|(name, mode)| json!({ "name": name, "mode": mode.as_str() }))
                .collect(),
        ),
    );
    let browser = viewer.browser();
    let path = format!("/mcps/{id}/tools");
    let response = viewer.block_on(async {
        crate::routes::mcp_tools::update(
            State(viewer.state.clone()),
            viewer.page.clone(),
            browser.session.clone(),
            OriginalUri(path.parse().unwrap_or_default()),
            script_headers(),
            Path(id.to_string()),
            Input(input),
        )
        .await
        .into_response()
    });
    let answer = viewer.block_on(Answer::read(response));
    if answer.status == StatusCode::UNPROCESSABLE_ENTITY {
        return Saved::Refused(
            answer
                .message()
                .unwrap_or_else(|| "The tool approvals could not be saved".into()),
        );
    }
    let flashed = Session::from_values(browser.session.snapshot());
    if let Some(error) = flashed.flashed_text("error") {
        return Saved::Refused(error);
    }
    if !(answer.status.is_success() || answer.status.is_redirection()) {
        return Saved::Refused("The tool approvals could not be saved".into());
    }
    match read(&viewer, id) {
        Ok(page) => Saved::Done(Box::new(page)),
        Err(error) => Saved::Refused(error),
    }
}

impl ToolsScreen {
    fn choosable(&self) -> Vec<ToolRow> {
        self.page
            .as_ref()
            .map(|page| page.choosable().cloned().collect())
            .unwrap_or_default()
    }

    /// How many choices differ from what is saved.
    fn unsaved(&self) -> usize {
        self.choosable()
            .iter()
            .zip(&self.modes)
            .filter(|(tool, mode)| tool.mode != **mode)
            .count()
    }

    fn set_all(&mut self, mode: ToolApprovalMode, cx: &mut Context<Self>) {
        self.modes.fill(mode);
        cx.notify();
    }

    fn flip(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(mode) = self.modes.get_mut(index) {
            *mode = match mode {
                ToolApprovalMode::Ask => ToolApprovalMode::Auto,
                ToolApprovalMode::Auto => ToolApprovalMode::Ask,
            };
            cx.notify();
        }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.saving {
            return;
        }
        let choices: Vec<(String, ToolApprovalMode)> = self
            .choosable()
            .into_iter()
            .zip(self.modes.iter().copied())
            .map(|(tool, mode)| (tool.name, mode))
            .collect();
        let id = self.id.clone();
        let here = format!("/mcps/{id}/tools");
        self.saving = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let saved = cx.background(move || save(&viewer, &id, choices)).await;
            match saved {
                Saved::Reload => kit::reload(&cx, here),
                Saved::Refused(message) => {
                    cx.update(|cx| kit::toast_error(cx, message));
                    cx.update_entity(&this, |screen, cx| {
                        screen.saving = false;
                        cx.notify();
                    });
                }
                Saved::Done(page) => {
                    cx.update(|cx| ui::show_toast(cx, ui::toast(SAVED)));
                    cx.update_entity(&this, |screen, cx| {
                        screen.modes = saved_modes(&page);
                        screen.page = Some(*page);
                        screen.saving = false;
                        cx.notify();
                    });
                }
            }
        });
    }
}

fn banners(page: &McpToolsPage) -> Div {
    let mut banners = div().flex_col().gap(12.);
    if let Some(error) = &page.list_error {
        banners = banners.child(
            banner(
                Tone::Critical,
                format!("{} did not list its tools", page.mcp_name),
                Some("Only the tools with a saved choice are shown.".into()),
            )
            .attr("data-section", "list-error")
            .child(
                // What the server answered is data (status, headers): written as code.
                text(error.clone())
                    .font_mono()
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_secondary())
                    .max_w(360.),
            ),
        );
    }
    if page.saved_unreadable {
        banners = banners.child(banner(
            Tone::Warning,
            "The saved choices could not be read",
            Some("Every tool of this MCP asks for approval until you save this page again.".into()),
        ));
    }
    banners
}

/// The name of a tool, what it does, and what is known of it.
fn tool_cell(tool: &ToolRow, note: Option<&str>) -> Div {
    let description = tool
        .description
        .as_deref()
        .filter(|description| !description.is_empty());
    let mut badges = div().flex_row().flex_wrap().gap(6.);
    let mut any_badge = false;
    if !tool.is_listed {
        badges = badges.child(badge("No longer listed by the MCP", Tone::Neutral));
        any_badge = true;
    }
    // A tool no choice can be saved for says why it always asks instead.
    if tool.default_mode == ToolApprovalMode::Ask && tool.can_be_chosen {
        badges = badges.child(badge("Asks by default", Tone::Warning));
        any_badge = true;
    }
    div()
        .attr("data-tool", tool.name.clone())
        .flex_col()
        .gap(4.)
        .w_full()
        .min_w(0.)
        .py(6.)
        .child(
            text(tool.name.clone())
                .w_full()
                .text_size(13.)
                .line_height(20.)
                .medium()
                .font_mono()
                .text_color(color::text())
                .truncate()
                .tooltip_when_truncated(),
        )
        .when_some(description.map(str::to_string), |cell, description| {
            cell.child(
                text(description)
                    .attr("data-description", "")
                    .w_full()
                    .text_size(12.)
                    .line_height(16.)
                    .line_clamp(3)
                    .text_color(color::text_secondary()),
            )
        })
        .when_some(note.map(str::to_string), |cell, note| {
            cell.child(
                text(note)
                    .attr("data-note", "")
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_critical()),
            )
        })
        .when(any_badge, |cell| cell.child(badges))
}

fn matches(tool: &ToolRow, search: &str) -> bool {
    let search = search.trim().to_lowercase();
    search.is_empty()
        || tool.name.to_lowercase().contains(&search)
        || tool
            .description
            .as_deref()
            .is_some_and(|description| description.to_lowercase().contains(&search))
}

impl ToolsScreen {
    fn tools_card(&self, page: &McpToolsPage, cx: &mut Context<Self>) -> Div {
        let choosable = self.choosable();
        let asking = self
            .modes
            .iter()
            .filter(|mode| **mode == ToolApprovalMode::Ask)
            .count();
        let mut table = table()
            .w_full()
            .min_w(560.)
            .cell_padding(10., 8.)
            .separators()
            .separator_color(color::border_secondary())
            .column(table_heading("Tool"))
            .column(table_heading("Asks for approval").width(156.).align_end());
        let mut shown = 0;
        for (index, tool) in choosable.iter().enumerate() {
            if !matches(tool, &self.search) {
                continue;
            }
            shown += 1;
            let asks = self.modes.get(index) == Some(&ToolApprovalMode::Ask);
            table = table.row(
                prism::row()
                    .key(format!("tool-{index}"))
                    .child(cell(tool_cell(tool, None)))
                    .child(cell(
                        div().flex_row().justify_end().w_full().child(
                            switch(
                                format!("Ask for approval before {} runs", tool.name),
                                asks,
                                cx.listener(move |this, _, cx| this.flip(index, cx)),
                            )
                            .attr("data-mode", if asks { "ask" } else { "auto" }),
                        ),
                    )),
            );
        }
        // A tool whose name the form cannot send asks, whatever is chosen.
        for (index, tool) in page
            .tools
            .iter()
            .filter(|tool| !tool.can_be_chosen)
            .enumerate()
        {
            if !matches(tool, &self.search) {
                continue;
            }
            shown += 1;
            table = table.row(
                prism::row()
                    .key(format!("fixed-{index}"))
                    .child(cell(tool_cell(
                        tool,
                        Some("Always asks: no choice can be saved for a name that is blank or this long"),
                    )))
                    .child(cell(div())),
            );
        }
        let unsaved = self.unsaved();
        let footer = div()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_end()
            .gap(8.)
            .px(20.)
            .py(14.)
            .border_top(1., color::border_secondary())
            .child(
                text(match unsaved {
                    0 => "No unsaved changes".to_string(),
                    1 => "1 unsaved change".to_string(),
                    count => format!("{count} unsaved changes"),
                })
                .attr("data-testid", "unsaved")
                .mr_auto()
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_secondary()),
            )
            .child(link_pill("Back to MCPs", "/mcps", Look::Secondary, None))
            .child(kit::action(
                pill(
                    if self.saving { "Saving…" } else { "Save" },
                    Look::Primary,
                    None,
                )
                .attr("data-action", "save-tools"),
                self.saving,
                cx.listener(|this, _, cx| this.save(cx)),
            ));
        let body = if shown == 0 {
            empty_state(
                "search",
                format!("No tool matches “{}”.", self.search.trim()),
                "Try another name or a word of its description.",
            )
        } else {
            div()
                .w_full()
                .min_w(0.)
                .child(scroll_x().child(div().attr("data-table", "tools").w_full().child(table)))
        };
        card()
            .attr("data-section", "tools")
            .child(card_header(
                format!("{asking} of {} tools ask for approval", choosable.len()),
                None,
            ))
            .child(body)
            .child(footer)
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        div()
            .attr("data-section", "tool-filters")
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(8.)
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .w(320.)
                    .max_w(prism::relative(1.))
                    .h(32.)
                    .px(10.)
                    .rounded(8.)
                    .border(1.)
                    .border_color(color::border_control())
                    .bg(color::input())
                    .focus_within(|s| s.border_color(color::border_focus()))
                    .child(icon("search", 16.).text_color(color::icon_secondary()))
                    .child(
                        text_input()
                            .placeholder("Name or description")
                            .accessibility_label("Find a tool")
                            .value(self.search.clone())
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
                                this.search = e.value.clone();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                pill("All run", Look::Secondary, None)
                    .attr("data-action", "all-run")
                    .on_click(cx.listener(|this, _, cx| this.set_all(ToolApprovalMode::Auto, cx))),
            )
            .child(
                pill("All ask", Look::Secondary, None)
                    .attr("data-action", "all-ask")
                    .on_click(cx.listener(|this, _, cx| this.set_all(ToolApprovalMode::Ask, cx))),
            )
    }
}

fn breadcrumb(page: Option<&McpToolsPage>) -> Div {
    let crumb = |label: String| {
        text(label)
            .text_size(13.)
            .line_height(20.)
            .text_color(color::text_secondary())
    };
    let mut trail = div()
        .attr("data-section", "breadcrumb")
        .flex_row()
        .items_center()
        .gap(6.)
        .min_w(0.)
        .child(link_to(div().child(crumb("MCPs".into())), "/mcps"));
    if let Some(page) = page {
        trail = trail
            .child(icon("chevron-right", 14.).text_color(color::icon_secondary()))
            .child(link_to(
                div()
                    .min_w(0.)
                    .child(crumb(page.mcp_name.clone()).truncate()),
                &format!("/mcps/{}/edit", page.mcp_id),
            ));
    }
    trail
        .child(icon("chevron-right", 14.).text_color(color::icon_secondary()))
        .child(
            text("Tool approvals")
                .text_size(13.)
                .line_height(20.)
                .medium()
                .text_color(color::text()),
        )
}

impl Render for ToolsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("Tool approvals");
        };
        let page = self.page.clone();
        let title = match &page {
            Some(page) => format!("Tool approvals · {}", page.mcp_name),
            None => "Tool approvals".into(),
        };
        let subtitle = match &page {
            Some(page) => format!(
                "Choose what happens when an agent calls a tool of {}. A tool that asks is not run: the agent gets a link to give you, and the call runs once you have signed in and approved it. The page you approve on is written by MyMCPs from the call itself, never by the agent.",
                page.mcp_name
            ),
            None => "Choose which tools run on their own and which wait for a person.".into(),
        };
        let mut content = div()
            .attr("data-section", "mcp-tools")
            .flex_col()
            .gap(24.)
            .child(
                div()
                    .flex_col()
                    .gap(12.)
                    .child(breadcrumb(page.as_ref()))
                    .child(page_header("Tool approvals", subtitle)),
            );
        let Some(page) = page else {
            content = content.child(banner(
                Tone::Critical,
                self.error.clone().unwrap_or_else(|| NOT_FOUND.into()),
                None,
            ));
            return app_screen(&viewer, "/mcps", &title, content, cx);
        };
        content = content.child(banners(&page));
        if page.tools.is_empty() {
            content = content.child(
                card().attr("data-section", "tools").child(
                    empty_state(
                        "wrench",
                        "No tools to set up",
                        if page.list_error.is_some() {
                            "Fix the connection from the MCPs page, then come back."
                        } else {
                            "This MCP has no tools."
                        },
                    )
                    .child(link_pill(
                        "Back to MCPs",
                        "/mcps",
                        Look::Secondary,
                        None,
                    )),
                ),
            );
            return app_screen(&viewer, "/mcps", &title, content, cx);
        }
        content = content
            .child(self.toolbar(cx))
            .child(self.tools_card(&page, cx));
        app_screen(&viewer, "/mcps", &title, content, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, description: Option<&str>) -> ToolRow {
        ToolRow {
            name: name.into(),
            description: description.map(str::to_string),
            mode: ToolApprovalMode::Auto,
            default_mode: ToolApprovalMode::Auto,
            is_listed: true,
            can_be_chosen: true,
        }
    }

    #[test]
    fn finds_a_tool_by_its_name_or_a_word_of_its_description() {
        let listed = tool("list_contacts", Some("List the contacts of the account."));
        assert!(matches(&listed, ""));
        assert!(matches(&listed, "  "));
        assert!(matches(&listed, "LIST_"));
        assert!(matches(&listed, " the Account "));
        assert!(!matches(&listed, "delete"));
        let silent = tool("silent", None);
        assert!(matches(&silent, "sil"));
        assert!(!matches(&silent, "contacts"));
    }
}
