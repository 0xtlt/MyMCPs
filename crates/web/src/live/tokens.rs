//! `/tokens`: the access tokens made by hand and the OAuth connections of MCP
//! clients, the gateway URL, and how to install it in a client.
//! `/tokens/new`, `/tokens/{id}/edit` and `/tokens/install` are the same
//! screen with a panel open above the list. What the panels and the rows
//! send goes through the handlers of their routes: `POST`, `PUT` and
//! `DELETE /tokens`, `POST /tokens/{id}/revoke` and
//! `POST /tokens/{id}/remove-mcp-management`.
//!
//! An administrator of the team sees and manages every token of it, a member
//! their own: each read and each change takes the membership from the
//! database again, never from the handshake of the socket.

use std::time::SystemTime;

use axum::extract::{OriginalUri, Path, State};
use axum::response::IntoResponse;
use chrono::{DateTime, Utc};
use http::{HeaderMap, HeaderValue, StatusCode};
use mymcps_core::Timestamp;
use mymcps_core::models::{Mcp, ScopeMode};
use prism::prelude::*;
use prism::ui;
use prism::{ChangeEvent, Div, InputEvent, Params};
use serde_json::{Map, Value, json};

use crate::auth::CurrentUser;
use crate::input::Input;
use crate::install_config::{McpClient, McpInstallAuthMode, create_mcp_install_config};
use crate::live::bridge::{Answer, Browser, Viewer};
use crate::live::chrome::{
    Look, Segment, Tone, app_screen, banner, card, card_body, card_header, cell_text, check_box,
    color, copy_field, empty_state, field, icon_button, input_box, minute, option_card,
    page_button, page_header, pill, plain_badge, plain_sentence, segmented, switch, table_heading,
    token_state_badge,
};
use crate::live::viewer;
use crate::routes::tokens::{
    CREATED_PLAINTEXT_KEY, FIELDS, ListView, ROWS_PER_PAGE, StatusFilter, TokenRow, TokenScope,
    list_view, load_mcps, load_rows,
};
use crate::session::Session;
use crate::validators::session::FLASHED_TEXT_VALIDATOR;
use crate::views::grouped;

/// What a snippet shows where its token goes, until one is there.
const TOKEN_PLACEHOLDER: &str = "<YOUR_ACCESS_TOKEN>";
/// What a snippet shows in place of the gateway URL while `APP_URL` is not set.
const GATEWAY_PLACEHOLDER: &str = "<YOUR_GATEWAY_URL>";

const DELETE_NOTE: &str =
    "This cannot be undone. Existing activity logs will keep their token names and identifiers.";
const SIGN_IN: &str = "Sign in to see this page";
const NOT_MEMBER: &str = "You are no longer a member of this team";
const TOKEN_NOT_FOUND: &str = "Token not found";

/// A token just created, shown this once: handed to the list by the screen
/// that created it, or flashed by a plain post.
#[derive(Debug, Clone)]
pub struct Created {
    pub plaintext: String,
    pub message: String,
}

/// What the screen lists, read for the person as they are in the team now.
#[derive(Debug, Clone, Default)]
struct Tokens {
    rows: Vec<TokenRow>,
    mcps: Vec<Mcp>,
}

impl Tokens {
    fn deletable_ids(&self) -> Vec<i64> {
        self.rows
            .iter()
            .filter(|row| row.can_delete())
            .map(|row| row.token.id)
            .collect()
    }

    fn count(&self, status: StatusFilter) -> usize {
        self.rows.iter().filter(|row| status.shows(row)).count()
    }
}

fn read(viewer: &Viewer) -> Result<Tokens, String> {
    if viewer.user().is_none() {
        return Err(SIGN_IN.into());
    }
    let page = viewer.page_now().ok_or(NOT_MEMBER)?;
    let scope = TokenScope::of(&page).map_err(|_| NOT_MEMBER.to_string())?;
    let db = &viewer.state.core.db;
    viewer.block_on(async {
        let rows = load_rows(db, scope, Timestamp::now())
            .await
            .map_err(|error| error.to_string())?;
        let mcps = load_mcps(db, scope)
            .await
            .map_err(|error| error.to_string())?;
        Ok(Tokens { rows, mcps })
    })
}

/// What the token form holds: what was typed, and what was refused.
#[derive(Debug, Clone, Default)]
struct TokenForm {
    /// The token edited: its id, its name as saved, its identifier.
    editing: Option<(i64, String, String)>,
    name: String,
    selected: bool,
    mcp_ids: Vec<i64>,
    expires_at: Option<SystemTime>,
    errors: Vec<(String, String)>,
    saving: bool,
}

impl TokenForm {
    fn of_row(row: &TokenRow) -> Self {
        Self {
            editing: Some((row.token.id, row.token.name.clone(), row.identifier())),
            name: row.token.name.clone(),
            selected: row.token.scope_mode == ScopeMode::Selected,
            mcp_ids: row.mcp_ids.clone(),
            expires_at: row
                .token
                .expires_at
                .map(|expires_at| SystemTime::from(expires_at.as_datetime())),
            ..Self::default()
        }
    }

    fn error(&self, field: &str) -> Option<&str> {
        self.errors
            .iter()
            .find(|(name, _)| name == field || name.starts_with(&format!("{field}.")))
            .map(|(_, message)| message.as_str())
    }

    /// What the fields do not say.
    fn unshown(&self) -> Vec<&str> {
        self.errors
            .iter()
            .filter(|(field, _)| {
                !FIELDS
                    .iter()
                    .any(|shown| field == shown || field.starts_with(&format!("{shown}.")))
            })
            .map(|(_, message)| message.as_str())
            .collect()
    }

    /// What `POST /tokens` and `PUT /tokens/{id}` read.
    fn input(&self) -> Map<String, Value> {
        let mut input = Map::new();
        input.insert("name".into(), json!(self.name));
        input.insert(
            "scopeMode".into(),
            json!(if self.selected { "selected" } else { "all" }),
        );
        if self.selected {
            input.insert("mcpIds".into(), json!(self.mcp_ids));
        }
        if let Some(expires_at) = self.expires_at {
            let expires_at: DateTime<Utc> = expires_at.into();
            input.insert(
                "expiresAt".into(),
                json!(expires_at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()),
            );
        }
        input
    }
}

/// How the install panel stands: what it shows the configuration for.
#[derive(Debug, Clone)]
struct Install {
    auth: McpInstallAuthMode,
    lazy: bool,
    client: McpClient,
    /// A token pasted in the panel, or the one just created. Never sent
    /// anywhere but into the snippets.
    token: String,
    show_token: bool,
}

/// What is open above the list.
#[derive(Debug, Clone)]
enum Panel {
    None,
    Form(TokenForm),
    Install,
}

pub struct TokensScreen {
    viewer: Option<Viewer>,
    view: ListView,
    tokens: Tokens,
    error: Option<String>,
    panel: Panel,
    /// Whether the screen is the list itself (`/tokens`): a panel opened
    /// there closes in place, keeping a token just created on screen.
    at_list: bool,
    created: Option<Created>,
    install: Install,
    /// The tokens checked for deletion, in the view of the inactive ones.
    checked: Vec<i64>,
    gateway_url: Option<String>,
}

/// What opens a panel: nothing, a new token, one of the person's, the install.
enum Opening {
    None,
    New,
    Edit(String),
    Install,
}

fn client_named(key: &str) -> Option<McpClient> {
    McpClient::ALL
        .into_iter()
        .find(|client| client.key() == key)
}

fn build_with(cx: &mut App, params: &Params, opening: Opening) -> Entity<TokensScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let mut query = Map::new();
    for (name, value) in params.query_pairs() {
        query.insert(name.clone(), Value::String(value.clone()));
    }
    let asked = |name: &str| query.get(name).and_then(Value::as_str).map(str::to_string);
    let mut view = list_view(&query);
    let (tokens, error) = match viewer.as_ref().map(read) {
        Some(Ok(tokens)) => (tokens, None),
        Some(Err(error)) => (Tokens::default(), Some(error)),
        None => (Tokens::default(), Some(SIGN_IN.into())),
    };
    // A page past the end, such as the last one after its tokens were deleted.
    view.page = view
        .page
        .min(tokens.count(view.status).div_ceil(ROWS_PER_PAGE).max(1));

    // The token created by the screen that sent here, or by a plain post.
    let flashed = cx.page_request_context::<Viewer>().and_then(|page| {
        let plaintext = FLASHED_TEXT_VALIDATOR
            .validate_as::<String>(page.flashed.get(CREATED_PLAINTEXT_KEY))
            .ok()?;
        Some(Created {
            plaintext,
            message: page
                .page
                .flash_success
                .clone()
                .unwrap_or_else(|| "Access token created".into()),
        })
    });
    let created = params.state::<Created>().cloned().or(flashed.clone());
    // The sentence that announces the token stays next to it, in a banner:
    // it is not shown a second time as a toast.
    match &flashed {
        Some(_) => {
            if let Some(message) = crate::live::flashes(cx).1 {
                ui::show_toast(cx, ui::toast(message).tone(ui::Variant::Danger));
            }
        }
        None => crate::live::chrome::show_flashes(cx),
    }

    let gateway_url = viewer.as_ref().and_then(|viewer| {
        viewer
            .state
            .core
            .config
            .public_oauth_app_url()
            .map(|app_url| format!("{app_url}/mcp"))
    });
    // A new token is what the person came to install; without a gateway
    // URL, OAuth cannot work.
    let auth = match (asked("auth").as_deref(), &created, &gateway_url) {
        (_, Some(_), _) | (_, _, None) | (Some("token"), _, _) => McpInstallAuthMode::Token,
        _ => McpInstallAuthMode::Oauth,
    };
    let install = Install {
        auth,
        lazy: asked("lazy").as_deref() == Some("on"),
        client: asked("client")
            .as_deref()
            .and_then(client_named)
            .unwrap_or(McpClient::Claude),
        token: created
            .as_ref()
            .map(|created| created.plaintext.clone())
            .unwrap_or_default(),
        show_token: created.is_some(),
    };

    let member = error.is_none();
    let at_list = matches!(opening, Opening::None);
    let panel = match opening {
        _ if !member => Panel::None,
        _ if created.is_some() => Panel::Install,
        Opening::None if asked("install").as_deref() == Some("1") => Panel::Install,
        Opening::None => Panel::None,
        Opening::New => Panel::Form(TokenForm::default()),
        Opening::Install => Panel::Install,
        Opening::Edit(id) => {
            let row = id.parse::<i64>().ok().and_then(|id| {
                tokens
                    .rows
                    .iter()
                    .find(|row| row.token.id == id && row.can_edit())
            });
            match row {
                Some(row) => Panel::Form(TokenForm::of_row(row)),
                None => {
                    ui::show_toast(cx, ui::toast(TOKEN_NOT_FOUND).tone(ui::Variant::Danger));
                    Panel::None
                }
            }
        }
    };
    cx.new_entity(move |_| TokensScreen {
        viewer,
        view,
        tokens,
        error,
        panel,
        at_list,
        created,
        install,
        checked: Vec::new(),
        gateway_url,
    })
}

pub fn build(cx: &mut App, params: &Params) -> Entity<TokensScreen> {
    build_with(cx, params, Opening::None)
}

pub fn build_new(cx: &mut App, params: &Params) -> Entity<TokensScreen> {
    build_with(cx, params, Opening::New)
}

pub fn build_install(cx: &mut App, params: &Params) -> Entity<TokensScreen> {
    build_with(cx, params, Opening::Install)
}

pub fn build_edit(cx: &mut App, params: &Params) -> Entity<TokensScreen> {
    let id = params.get("id").unwrap_or_default().to_string();
    build_with(cx, params, Opening::Edit(id))
}

/// What a handler answered the screen.
enum Outcome {
    /// It saved or changed something: the message it flashed, and whether
    /// it is an error.
    Done(String, bool),
    /// A token was created, shown this once.
    Created(Created),
    /// The form was refused: its messages by field.
    Refused(Vec<(String, String)>),
}

/// The headers of a request of the page script: refusals come back as JSON.
fn script_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-requested-with", HeaderValue::from_static("fetch"));
    headers
}

fn outcome(browser: &Browser, answer: Answer, failure: &str) -> Outcome {
    if answer.status == StatusCode::UNPROCESSABLE_ENTITY {
        let errors = serde_json::from_str::<Value>(&answer.body)
            .ok()
            .and_then(|body| body.get("errors").and_then(Value::as_object).cloned())
            .map(|errors| {
                errors
                    .into_iter()
                    .filter_map(|(field, message)| Some((field, message.as_str()?.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        return Outcome::Refused(errors);
    }
    let flashed = Session::from_values(browser.session.snapshot());
    if let (Some(plaintext), None) = (
        flashed.flashed_text(CREATED_PLAINTEXT_KEY),
        flashed.flashed_text("error"),
    ) {
        return Outcome::Created(Created {
            plaintext,
            message: flashed
                .flashed_text("success")
                .unwrap_or_else(|| "Access token created".into()),
        });
    }
    match (
        flashed.flashed_text("error"),
        flashed.flashed_text("success"),
    ) {
        (Some(error), _) => Outcome::Done(error, true),
        (None, Some(message)) => Outcome::Done(message, false),
        (None, None) => Outcome::Done(failure.into(), true),
    }
}

/// The request of a handler, as the page that sends it: who sends it as
/// they are in the team now, and the scope of tokens that gives them.
fn request(viewer: &Viewer) -> Result<(crate::views::PageContext, TokenScope), Outcome> {
    let page = viewer
        .page_now()
        .ok_or_else(|| Outcome::Done(NOT_MEMBER.into(), true))?;
    let scope = TokenScope::of(&page).map_err(|_| Outcome::Done(NOT_MEMBER.into(), true))?;
    Ok((page, scope))
}

fn list_uri() -> OriginalUri {
    OriginalUri(http::Uri::from_static("/tokens"))
}

/// Sends the form through `POST /tokens` or `PUT /tokens/{id}`.
fn save(viewer: &Viewer, form: &TokenForm) -> Outcome {
    if viewer.user().is_none() {
        return Outcome::Done(SIGN_IN.into(), true);
    }
    let page = match request(viewer) {
        Ok((page, _)) => page,
        Err(outcome) => return outcome,
    };
    // The account as the database has it now, not as the handshake read it.
    let Some(user) = page.user.clone() else {
        return Outcome::Done(SIGN_IN.into(), true);
    };
    let browser = viewer.browser();
    let input = form.input();
    let state = State(viewer.state.clone());
    let response = viewer.block_on(async {
        match &form.editing {
            None => crate::routes::tokens::store(
                state,
                page,
                browser.session.clone(),
                CurrentUser(user),
                list_uri(),
                script_headers(),
                Input(input),
            )
            .await
            .into_response(),
            Some((id, _, _)) => crate::routes::tokens::update(
                state,
                page,
                browser.session.clone(),
                list_uri(),
                script_headers(),
                Path(id.to_string()),
                Input(input),
            )
            .await
            .into_response(),
        }
    });
    let answer = viewer.block_on(Answer::read(response));
    outcome(&browser, answer, "The token could not be saved")
}

/// What a row or the toolbar asks of a handler.
#[derive(Debug, Clone)]
enum Action {
    Revoke(i64),
    RemoveMcpManagement(i64),
    Delete(Vec<i64>),
}

fn act(viewer: &Viewer, action: &Action) -> Outcome {
    let scope = match request(viewer) {
        Ok((_, scope)) => scope,
        Err(outcome) => return outcome,
    };
    let browser = viewer.browser();
    let state = State(viewer.state.clone());
    let session = browser.session.clone();
    let response = viewer.block_on(async {
        match action {
            Action::Revoke(id) => crate::routes::tokens::revoke(
                state,
                session,
                scope,
                list_uri(),
                script_headers(),
                Path(id.to_string()),
            )
            .await
            .into_response(),
            Action::RemoveMcpManagement(id) => crate::routes::tokens::remove_mcp_management(
                state,
                session,
                scope,
                list_uri(),
                script_headers(),
                Path(id.to_string()),
            )
            .await
            .into_response(),
            Action::Delete(ids) => {
                let mut input = Map::new();
                input.insert("ids".into(), json!(ids));
                crate::routes::tokens::destroy(
                    state,
                    session,
                    scope,
                    list_uri(),
                    script_headers(),
                    Input(input),
                )
                .await
                .into_response()
            }
        }
    });
    let answer = viewer.block_on(Answer::read(response));
    outcome(&browser, answer, "The token could not be changed")
}

fn toast(cx: &mut App, message: String, error: bool) {
    if error {
        ui::show_toast(cx, ui::toast(message).tone(ui::Variant::Danger));
    } else {
        ui::show_toast(cx, ui::toast(message));
    }
}

fn plural(count: usize) -> &'static str {
    if count == 1 { "" } else { "s" }
}

fn delete_message(count: usize) -> String {
    format!(
        "Permanently delete {} token{}? {DELETE_NOTE}",
        grouped(count),
        plural(count)
    )
}

impl TokensScreen {
    fn edit_form(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut TokenForm)) {
        if let Panel::Form(form) = &mut self.panel {
            change(form);
            cx.notify();
        }
    }

    fn edit_install(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Install)) {
        change(&mut self.install);
        // The choices are part of the address, never the token.
        let install = &self.install;
        let mut pairs: Vec<(&str, String)> = self.view.pairs().into_iter().collect();
        if self.at_list {
            pairs.push(("install", "1".into()));
        }
        pairs.push(("client", install.client.key().into()));
        pairs.push(("auth", install.auth.key().into()));
        if install.lazy {
            pairs.push(("lazy", "on".into()));
        }
        cx.replace_query(pairs.iter().map(|(name, value)| (*name, value.as_str())));
        cx.notify();
    }

    /// Opens `path` (a panel, or the list), keeping the view.
    fn open(&self, path: &str, cx: &mut Context<Self>) {
        cx.replace(self.view.url(path));
    }

    fn close_panel(&mut self, cx: &mut Context<Self>) {
        if self.at_list {
            self.panel = Panel::None;
            cx.replace_query(
                self.view
                    .pairs()
                    .iter()
                    .map(|(name, value)| (*name, value.as_str())),
            );
            cx.notify();
        } else {
            self.open("/tokens", cx);
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let read = cx.background(move || read(&viewer)).await;
            cx.update_entity(&this, |screen, cx| match read {
                Ok(tokens) => {
                    screen.checked.retain(|id| {
                        tokens
                            .rows
                            .iter()
                            .any(|row| row.token.id == *id && row.can_delete())
                    });
                    // A page past the end, such as the last one after its
                    // tokens were deleted.
                    let last = tokens
                        .count(screen.view.status)
                        .div_ceil(ROWS_PER_PAGE)
                        .max(1);
                    screen.tokens = tokens;
                    screen.error = None;
                    if screen.view.page > last {
                        let mut view = screen.view;
                        view.page = last;
                        screen.set_view(view, cx);
                    }
                }
                Err(error) => {
                    screen.tokens = Tokens::default();
                    screen.checked.clear();
                    screen.panel = Panel::None;
                    screen.error = Some(error);
                }
            });
        });
    }

    fn set_view(&mut self, view: ListView, cx: &mut Context<Self>) {
        self.view = view;
        self.checked.clear();
        cx.replace_query(
            view.pairs()
                .iter()
                .map(|(name, value)| (*name, value.as_str())),
        );
        cx.notify();
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Panel::Form(form)) = (self.viewer.clone(), self.panel.clone()) else {
            return;
        };
        if form.saving {
            return;
        }
        self.edit_form(cx, |form| form.saving = true);
        let list = self.view.url("/tokens");
        cx.spawn(async move |this, cx| {
            let done = cx.background(move || save(&viewer, &form)).await;
            match done {
                Outcome::Refused(errors) => {
                    cx.update_entity(&this, |screen, cx| {
                        screen.edit_form(cx, |form| {
                            form.errors = errors;
                            form.saving = false;
                        });
                    });
                }
                // Refused as a whole (an MCP that is gone, a token that is
                // gone): said in the form, which stays open.
                Outcome::Done(message, true) => {
                    cx.update_entity(&this, |screen, cx| {
                        screen.edit_form(cx, |form| {
                            form.errors = vec![("form".into(), message)];
                            form.saving = false;
                        });
                    });
                }
                Outcome::Done(message, false) => cx.update(|cx| {
                    toast(cx, message, false);
                    cx.replace(list);
                }),
                Outcome::Created(created) => cx.update(|cx| {
                    cx.replace_with(list, created);
                }),
            }
        });
    }

    fn run(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let done = cx.background(move || act(&viewer, &action)).await;
            cx.update(|cx| match done {
                Outcome::Done(message, error) => toast(cx, message, error),
                _ => toast(cx, "The token could not be changed".into(), true),
            });
            cx.update_entity(&this, |screen, cx| screen.reload(cx));
        });
    }

    fn confirm(&mut self, row: &TokenRow, action: Action, cx: &mut Context<Self>) {
        let name = row.token.name.clone();
        let alert = match &action {
            Action::Revoke(_) => Alert::new(format!("Revoke {name}?"))
                .message(if row.is_manual() {
                    format!("Agents that use {name} lose access to the gateway immediately.")
                } else {
                    "Revoking this OAuth connection stops both its access and refresh tokens."
                        .to_string()
                }),
            Action::RemoveMcpManagement(_) => Alert::new("Remove MCP management?").message(format!(
                "{name} keeps its access to the tools of your MCPs, and can no longer add, edit, delete or test them."
            )),
            Action::Delete(ids) => Alert::new("Delete tokens?").message(delete_message(ids.len())),
        };
        let label = match &action {
            Action::Revoke(_) => "Revoke",
            Action::RemoveMcpManagement(_) => "Remove",
            Action::Delete(_) => "Delete tokens",
        };
        let destructive = !matches!(action, Action::RemoveMcpManagement(_));
        let handler = cx.listener(move |this, _, cx| this.run(action.clone(), cx));
        let alert = if destructive {
            alert.destructive(label, handler)
        } else {
            alert.action(label, handler)
        };
        cx.show_alert(alert.cancel("Cancel"));
    }

    fn confirm_delete_many(&mut self, ids: Vec<i64>, all: bool, cx: &mut Context<Self>) {
        if ids.is_empty() {
            return;
        }
        let title = if all {
            "Delete all expired and revoked tokens?"
        } else {
            "Delete tokens?"
        };
        let message = if all {
            delete_message(ids.len())
        } else {
            format!("Permanently delete the selected tokens? {DELETE_NOTE}")
        };
        let label = if all { "Delete all" } else { "Delete tokens" };
        let delete = cx.listener(move |this, _, cx| this.run(Action::Delete(ids.clone()), cx));
        cx.show_alert(
            Alert::new(title)
                .message(message)
                .destructive(label, delete)
                .cancel("Cancel"),
        );
    }
}

// ------------------------------------------------------------------ panels

fn panel_footer(
    primary: &str,
    saving: bool,
    cx: &mut Context<TokensScreen>,
    on_primary: Option<prism::Handler<prism::ClickEvent>>,
) -> Div {
    div()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(8.)
        .px(20.)
        .py(14.)
        .border_top(1., color::border_secondary())
        .child(
            pill(
                if on_primary.is_some() {
                    "Cancel"
                } else {
                    "Close"
                },
                Look::Secondary,
                None,
            )
            .attr("data-action", "cancel")
            .on_click(cx.listener(|this, _, cx| this.close_panel(cx))),
        )
        .when_some(on_primary, |footer, on_primary| {
            footer.child(
                pill(
                    if saving { "Saving…" } else { primary },
                    Look::Primary,
                    None,
                )
                .attr("data-action", "save")
                .accessibility_disabled(saving)
                .on_click(on_primary),
            )
        })
}

fn mcp_choice(mcp: &Mcp, checked: bool, cx: &mut Context<TokensScreen>) -> Div {
    let id = mcp.id;
    let toggle = cx.listener(move |this, _, cx| {
        this.edit_form(cx, |form| {
            if let Some(at) = form.mcp_ids.iter().position(|chosen| *chosen == id) {
                form.mcp_ids.remove(at);
            } else {
                form.mcp_ids.push(id);
            }
        });
    });
    div()
        .attr("data-choice", mcp.id.to_string())
        .flex_row()
        .items_start()
        .gap(10.)
        .min_w(0.)
        .px(12.)
        .py(10.)
        .rounded(10.)
        .border(1.)
        .border_color(color::border_secondary())
        .cursor(prism::Cursor::Pointer)
        .hover(|s| s.bg(color::surface_secondary()))
        .child(
            div()
                .mt(2.)
                .child(check_box(mcp.name.clone(), checked, toggle.clone())),
        )
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .accessibility_hidden()
                .child(
                    cell_text(mcp.name.clone())
                        .medium()
                        .text_color(color::text()),
                )
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(6.)
                        .min_w(0.)
                        .child(
                            text(mcp.slug.clone())
                                .text_size(12.)
                                .line_height(16.)
                                .font_mono()
                                .truncate()
                                .text_color(color::text_tertiary()),
                        )
                        .when(!mcp.enabled, |line| {
                            line.child(plain_badge("Disabled", Tone::Neutral))
                        }),
                ),
        )
        .on_click(toggle)
}

fn form_panel(form: &TokenForm, mcps: &[Mcp], cx: &mut Context<TokensScreen>) -> Div {
    let editing = form.editing.clone();
    let (title, subtitle) = match &editing {
        Some((_, name, identifier)) => (format!("Edit {name}"), identifier.clone()),
        None => (
            "Create token".to_string(),
            "Issue an identifier for the /mcp gateway".to_string(),
        ),
    };
    let mut body = card_body().gap(20.).max_w(760.);
    for message in form.unshown() {
        body = body.child(banner(
            Tone::Critical,
            "This token could not be saved",
            Some(message.to_string()),
        ));
    }
    body = body.child(field(
        "name",
        "Name",
        input_box(form.error("name").is_some())
            .attr("data-testid", "token-name")
            .attr("autocomplete", "off")
            .placeholder("Cursor agent")
            .accessibility_label("Name")
            .value(form.name.clone())
            .autofocus()
            .on_input(cx.listener(|this, e: &InputEvent, cx| {
                let value = e.value.clone();
                this.edit_form(cx, |form| form.name = value);
            }))
            .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
        form.error("name"),
        None,
    ));
    body = body.child(field(
        "scopeMode",
        "MCP access",
        div().flex_col().gap(8.).child(
            div()
                .flex_row()
                .gap(8.)
                .accessibility_role(prism::Role::RadioGroup)
                .accessibility_label("MCP access")
                .child(option_card(
                    "all",
                    "All MCPs",
                    Some("Every enabled MCP, including ones added later."),
                    !form.selected,
                    cx.listener(|this, _, cx| this.edit_form(cx, |form| form.selected = false)),
                ))
                .child(option_card(
                    "selected",
                    "Selected MCPs",
                    Some("Only the MCPs you check below."),
                    form.selected,
                    cx.listener(|this, _, cx| this.edit_form(cx, |form| form.selected = true)),
                )),
        ),
        form.error("scopeMode"),
        None,
    ));
    if form.selected {
        let list = if mcps.is_empty() {
            div().child(banner(Tone::Warning, "Add an MCP first", None))
        } else {
            let mut grid = div()
                .attr("data-mcp-choices", "")
                .grid()
                .grid_cols([
                    prism::minmax(0., prism::fr(1.)),
                    prism::minmax(0., prism::fr(1.)),
                ])
                .gap(8.);
            for mcp in mcps {
                grid = grid.child(mcp_choice(mcp, form.mcp_ids.contains(&mcp.id), cx));
            }
            grid
        };
        body = body.child(field("mcpIds", "MCPs", list, form.error("mcpIds"), None));
    }
    body = body.child(field(
        "expiresAt",
        "Expires at (optional)",
        div()
            .flex_row()
            .items_center()
            .gap(4.)
            .min_w(0.)
            .max_w(360.)
            .child(
                date_picker_opt(form.expires_at)
                    .date_time()
                    .placeholder("No expiration")
                    .accessibility_label("Expires at")
                    .flex_1()
                    .h(36.)
                    .px(12.)
                    .text_size(13.)
                    .rounded(8.)
                    .border(1.)
                    .border_color(if form.error("expiresAt").is_some() {
                        color::critical()
                    } else {
                        color::border_control()
                    })
                    .bg(color::input())
                    .text_color(color::text())
                    .on_change(cx.listener(|this, e: &ChangeEvent, cx| {
                        let value = e.date_opt();
                        this.edit_form(cx, |form| form.expires_at = value);
                    })),
            )
            .when(form.expires_at.is_some(), |row| {
                row.child(
                    icon_button("x", "Clear the expiration")
                        .tooltip("Clear the expiration")
                        .on_click(cx.listener(|this, _, cx| {
                            this.edit_form(cx, |form| form.expires_at = None);
                        })),
                )
            }),
        form.error("expiresAt"),
        Some("Leave empty for no expiration. The time is in your local time zone."),
    ));
    let primary = if editing.is_some() {
        "Save changes"
    } else {
        "Create token"
    };
    card()
        .attr("data-section", "token-form")
        .attr(
            "data-editing",
            editing.map_or("new".to_string(), |(id, _, _)| id.to_string()),
        )
        .child(
            card_header(title, Some(subtitle)).child(
                icon_button("x", "Close")
                    .attr("data-action", "close")
                    .on_click(cx.listener(|this, _, cx| this.close_panel(cx))),
            ),
        )
        .child(body)
        .child(panel_footer(
            primary,
            form.saving,
            cx,
            Some(cx.listener(|this, _, cx| this.submit(cx))),
        ))
}

/// The configuration of `client` as the install panel shows it.
fn snippet(install: &Install, gateway_url: Option<&str>) -> String {
    let token = if install.token.trim().is_empty() {
        TOKEN_PLACEHOLDER
    } else {
        install.token.trim()
    };
    create_mcp_install_config(
        install.client,
        gateway_url.unwrap_or(GATEWAY_PLACEHOLDER),
        token,
        install.lazy,
        install.auth,
    )
    .code
}

fn snippet_block(install: &Install, gateway_url: Option<&str>) -> Div {
    let config = create_mcp_install_config(
        install.client,
        "",
        "",
        install.lazy,
        McpInstallAuthMode::Oauth,
    );
    let code = snippet(install, gateway_url);
    // Nothing to copy without a gateway URL, nor before a token is there.
    let copyable = gateway_url.is_some()
        && (install.auth == McpInstallAuthMode::Oauth || !install.token.trim().is_empty());
    div()
        .attr(
            "data-snippet",
            format!(
                "{}-{}{}",
                install.client.key(),
                install.auth.key(),
                if install.lazy { "-lazy" } else { "" }
            ),
        )
        .flex_col()
        .min_w(0.)
        .rounded(12.)
        .clip()
        .border(1.)
        .border_color(color::border())
        .bg(color::surface_secondary())
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .min_h(40.)
                .pl(12.)
                .pr(4.)
                .py(4.)
                .border_bottom(1., color::border_secondary())
                .child(
                    text(config.title)
                        .flex_1()
                        .min_w(0.)
                        .truncate()
                        .text_size(12.)
                        .line_height(16.)
                        .medium()
                        .font_mono()
                        .text_color(color::text_secondary()),
                )
                .when(copyable, |header| {
                    header.child(
                        icon_button("copy", "Copy configuration")
                            .attr("data-action", "copy-snippet")
                            .tooltip("Copy configuration")
                            .copy_on_click(code.clone()),
                    )
                }),
        )
        .child(
            scroll_x().child(
                text(code)
                    .attr("data-code", "")
                    .p(12.)
                    .text_size(12.)
                    .line_height(18.)
                    .font_mono()
                    .nowrap()
                    .text_color(color::text()),
            ),
        )
}

fn install_panel(screen: &TokensScreen, cx: &mut Context<TokensScreen>) -> Div {
    let install = &screen.install;
    let gateway_url = screen.gateway_url.as_deref();
    let token_mode = install.auth == McpInstallAuthMode::Token;
    let mut body = card_body().gap(20.);
    if gateway_url.is_some() {
        body = body.child(segmented(
            "auth",
            "Authentication",
            [
                (McpInstallAuthMode::Oauth, "OAuth (recommended)"),
                (McpInstallAuthMode::Token, "Access token"),
            ]
            .into_iter()
            .map(|(auth, label_)| Segment {
                key: auth.key().into(),
                label: label_.into(),
                chosen: install.auth == auth,
                on_click: cx.listener(move |this, _, cx| {
                    this.edit_install(cx, |install| install.auth = auth);
                }),
            })
            .collect(),
        ));
    } else {
        body = body.child(banner(
            Tone::Warning,
            "OAuth is unavailable",
            Some(
                "Set APP_URL to this instance's public HTTPS origin to enable OAuth installation."
                    .into(),
            ),
        ));
    }
    if token_mode {
        body = body
            .child(banner(
                Tone::Warning,
                "Your token will be stored in plaintext",
                Some("These quick-install configurations include the access token directly. Keep the configuration private and revoke the token immediately if it is exposed.".into()),
            ))
            .child(field(
                "token",
                "Access token",
                div()
                    .flex_row()
                    .items_center()
                    .gap(4.)
                    .min_w(0.)
                    .child(
                        input_box(false)
                            .attr("data-testid", "install-token")
                            .attr("autocomplete", "off")
                            .attr("data-1p-ignore", "")
                            .placeholder("Paste your MyMCPs access token")
                            .accessibility_label("Access token")
                            .secure(!install.show_token)
                            .capitalize(prism::Capitalize::None)
                            .value(install.token.clone())
                            .flex_1()
                            .on_input(cx.listener(|this, e: &InputEvent, cx| {
                                this.install.token = e.value.clone();
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button(
                            if install.show_token { "eye-off" } else { "eye" },
                            if install.show_token {
                                "Hide access token"
                            } else {
                                "Show access token"
                            },
                        )
                        .on_click(cx.listener(|this, _, cx| {
                            this.install.show_token = !this.install.show_token;
                            cx.notify();
                        })),
                    ),
                None,
                Some("This value stays in this screen and is cleared when you leave it."),
            ));
    } else {
        body = body.child(banner(
            Tone::Info,
            "No token to copy",
            Some("Add the gateway URL to your MCP client. The client will open this instance in your browser so you can sign in and approve the connection.".into()),
        ));
    }
    body = body.child(
        div()
            .attr("data-setting", "lazy")
            .flex_row()
            .items_center()
            .gap(16.)
            .min_w(0.)
            .child(
                div()
                    .flex_col()
                    .gap(2.)
                    .flex_1()
                    .min_w(0.)
                    .child(
                        text("Enable lazy tool mode")
                            .text_size(13.)
                            .line_height(20.)
                            .medium()
                            .text_color(color::text()),
                    )
                    .child(
                        text("Adds X-MyMCPs-Tool-Mode: lazy so clients discover tools on demand.")
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_secondary()),
                    ),
            )
            .child(switch(
                "Enable lazy tool mode",
                install.lazy,
                cx.listener(|this, _, cx| {
                    this.edit_install(cx, |install| install.lazy = !install.lazy)
                }),
            )),
    );
    body = body.child(segmented(
        "client",
        "MCP client",
        McpClient::ALL
            .into_iter()
            .map(|client| Segment {
                key: client.key().into(),
                label: client.label().into(),
                chosen: install.client == client,
                on_click: cx.listener(move |this, _, cx| {
                    this.edit_install(cx, |install| install.client = client);
                }),
            })
            .collect(),
    ));
    body = body.child(snippet_block(install, gateway_url));
    if gateway_url.is_none() {
        body = body.child(banner(
            Tone::Info,
            "Configure APP_URL before copying this configuration.",
            None,
        ));
    } else if token_mode && install.token.trim().is_empty() {
        body = body.child(banner(
            Tone::Info,
            "Paste an access token to enable copying.",
            None,
        ));
    }
    let config = create_mcp_install_config(install.client, "", "", false, install.auth);
    let mut steps = div().attr("data-steps", "").flex_col().gap(6.);
    for (index, step) in [config.restart_instruction, config.verify_instruction]
        .into_iter()
        .enumerate()
    {
        steps = steps.child(
            div()
                .flex_row()
                .items_start()
                .gap(10.)
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .size(20.)
                        .rounded(999.)
                        .bg(color::fill_secondary())
                        .child(
                            text((index + 1).to_string())
                                .text_size(11.)
                                .line_height(16.)
                                .medium()
                                .text_color(color::text_secondary()),
                        ),
                )
                .child(
                    text(plain_sentence(step))
                        .flex_1()
                        .min_w(0.)
                        .text_size(13.)
                        .line_height(20.)
                        .text_color(color::text_secondary()),
                ),
        );
    }
    body = body.child(steps);
    card()
        .attr("data-section", "install")
        .child(
            card_header(
                "Install in a client",
                Some("Connect this gateway to your MCP client".into()),
            )
            .child(
                icon_button("x", "Close")
                    .attr("data-action", "close")
                    .on_click(cx.listener(|this, _, cx| this.close_panel(cx))),
            ),
        )
        .child(body)
        .child(panel_footer("", false, cx, None))
}

// --------------------------------------------------------------------- list

fn created_banner(created: &Created) -> Div {
    div()
        .attr("data-created", "")
        .flex_col()
        .gap(10.)
        .px(16.)
        .py(12.)
        .rounded(12.)
        .bg(prism::adaptive(prism::rgb(0xe4f8e9), prism::rgb(0x10291a)))
        .accessibility_role(prism::Role::Status)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(10.)
                .child(
                    crate::live::chrome::icon("circle-check", 16.)
                        .text_color(prism::adaptive(prism::rgb(0x2e9a4b), prism::rgb(0x4cc26d))),
                )
                .child(
                    text(created.message.clone())
                        .attr("data-banner-title", "")
                        .flex_1()
                        .min_w(0.)
                        .text_size(13.)
                        .line_height(20.)
                        .semibold()
                        .text_color(prism::adaptive(prism::rgb(0x0f3d1d), prism::rgb(0xa6e9b8))),
                ),
        )
        .child(div().pl(26.).max_w(720.).child(copy_field(
            "created-token",
            Some(&created.plaintext),
            "",
            "Copy the new access token to the clipboard",
        )))
}

fn gateway_card(screen: &TokensScreen, cx: &mut Context<TokensScreen>) -> Div {
    let install_opened = matches!(screen.panel, Panel::Install);
    card().attr("data-section", "gateway").child(
        card_body()
            .child(
                div()
                    .flex_col()
                    .gap(4.)
                    .child(
                        text("Gateway URL")
                            .heading(2)
                            .text_size(16.)
                            .line_height(24.)
                            .semibold()
                            .text_color(color::text()),
                    )
                    .child(
                        text("MCP clients can sign in with OAuth. Manual integrations can still send Authorization: Bearer <token> on every request.")
                            .text_size(13.)
                            .line_height(20.)
                            .text_color(color::text_secondary()),
                    ),
            )
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(12.)
                    .child(
                        div().flex_1().min_w(280.).max_w(640.).child(copy_field(
                            "gateway-url",
                            screen.gateway_url.as_deref(),
                            "Configure APP_URL to reveal the gateway URL.",
                            "Copy gateway URL",
                        )),
                    )
                    .when(!install_opened, |row| {
                        row.child(
                            pill("Install in a client", Look::Secondary, Some("download"))
                                .attr("data-action", "install")
                                .link(screen.view.url("/tokens/install"))
                                .on_click(cx.listener(|this, _, cx| this.open("/tokens/install", cx))),
                        )
                    }),
            )
            .child(banner(
                Tone::Info,
                "Reduce tool-definition overhead",
                Some("Optional: configure your MCP client to send X-MyMCPs-Tool-Mode: lazy. The gateway then exposes list_mcps, tool_search, and call_tool instead of loading every upstream tool definition.".into()),
            )),
    )
}

/// What the menu of a row offers, in its order: the names its button
/// carries, so what a row lets one do reads without opening it.
fn row_actions(row: &TokenRow) -> Vec<&'static str> {
    let mut actions = Vec::new();
    if row.can_edit() {
        actions.push("edit");
    }
    if row.can_remove_mcp_management() {
        actions.push("remove-mcp-management");
    }
    if row.can_delete() {
        actions.push("delete");
    } else if row.can_revoke() {
        actions.push("revoke");
    }
    actions
}

fn row_menu(row: &TokenRow, cx: &mut Context<TokensScreen>) -> Option<Menu> {
    let ends = row.can_delete() || row.can_revoke();
    let precedes = row.can_edit() || row.can_remove_mcp_management();
    if !ends && !precedes {
        return None;
    }
    let id = row.token.id;
    let mut menu = Menu::new();
    if row.can_edit() {
        menu = menu.item(
            MenuItem::new("Edit").on_select(cx.listener(move |this, _, cx| {
                this.open(&format!("/tokens/{id}/edit"), cx);
            })),
        );
    }
    if row.can_remove_mcp_management() {
        let row = row.clone();
        menu = menu.item(MenuItem::new("Remove MCP management").on_select(
            cx.listener(move |this, _, cx| this.confirm(&row, Action::RemoveMcpManagement(id), cx)),
        ));
    }
    if ends && precedes {
        menu = menu.separator();
    }
    if row.can_delete() {
        let row = row.clone();
        menu = menu.item(MenuItem::new("Delete").destructive().on_select(
            cx.listener(move |this, _, cx| this.confirm(&row, Action::Delete(vec![id]), cx)),
        ));
    } else if row.can_revoke() {
        let row = row.clone();
        menu =
            menu.item(MenuItem::new("Revoke").destructive().on_select(
                cx.listener(move |this, _, cx| this.confirm(&row, Action::Revoke(id), cx)),
            ));
    }
    Some(menu)
}

fn date_cell(
    at: Option<Timestamp>,
    none: &str,
    zone: crate::routes::analytics::Zone,
) -> prism::Text {
    match at {
        Some(at) => cell_text(minute(at, zone))
            .tabular_nums()
            .text_color(color::text_secondary()),
        None => cell_text(none.to_string()).text_color(color::text_tertiary()),
    }
}

fn table_row(
    screen: &TokensScreen,
    row: &TokenRow,
    zone: crate::routes::analytics::Zone,
    cx: &mut Context<TokensScreen>,
) -> prism::TableRow {
    let id = row.token.id;
    let selecting = screen.view.status == StatusFilter::Inactive;
    let checked = screen.checked.contains(&id);
    let name = div()
        .flex_col()
        .flex_1()
        .min_w(0.)
        .child(
            cell_text(row.token.name.clone())
                .medium()
                .text_color(color::text()),
        )
        .when(row.manages_mcps(), |name| {
            name.child(
                text("Manages MCPs")
                    .attr("data-manages-mcps", "")
                    .text_size(12.)
                    .line_height(16.)
                    .medium()
                    .text_color(prism::adaptive(prism::rgb(0x8a5a00), prism::rgb(0xffd98a))),
            )
        });
    let name_cell = div()
        .attr("data-token", id.to_string())
        .flex_row()
        .items_center()
        .gap(12.)
        .w_full()
        .min_w(0.)
        .when(selecting, |cell| {
            cell.child(check_box(
                format!("Select {} for deletion", row.token.name),
                checked,
                cx.listener(move |this, _, cx| {
                    if let Some(at) = this.checked.iter().position(|chosen| *chosen == id) {
                        this.checked.remove(at);
                    } else {
                        this.checked.push(id);
                    }
                    cx.notify();
                }),
            ))
        })
        .child(name);
    let actions = div()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(2.)
        .when_some(row_menu(row, cx), |actions, menu| {
            actions.child(
                icon_button("ellipsis", format!("Actions for {}", row.token.name))
                    .attr("data-action", "more")
                    .attr("data-actions", row_actions(row).join(" "))
                    .on_click_menu(menu),
            )
        });
    prism::row()
        .key(id.to_string())
        .child(cell(name_cell))
        .child(cell(plain_badge(row.source_label(), Tone::Neutral)))
        .child(cell(
            cell_text(row.identifier())
                .font_mono()
                .text_size(12.)
                .text_color(color::text_secondary()),
        ))
        .child(cell(
            cell_text(row.scope_label()).text_color(color::text_secondary()),
        ))
        .child(cell(date_cell(row.display_expires_at(), "No expiry", zone)))
        .child(cell(date_cell(row.token.last_used_at, "Never", zone)))
        .child(cell(token_state_badge(row.state)))
        .child(cell(actions))
}

fn toolbar(screen: &TokensScreen, cx: &mut Context<TokensScreen>) -> Div {
    let view = screen.view;
    let tokens = &screen.tokens;
    let deletable = tokens.deletable_ids();
    let segments = [
        (StatusFilter::All, "All"),
        (StatusFilter::Active, "Active"),
        (StatusFilter::Inactive, "Expired & revoked"),
    ]
    .into_iter()
    .map(|(status, label_)| Segment {
        key: status.key().unwrap_or("all").into(),
        label: format!("{label_} {}", grouped(tokens.count(status))),
        chosen: view.status == status,
        on_click: cx.listener(move |this, _, cx| {
            this.set_view(ListView { status, page: 1 }, cx);
        }),
    })
    .collect();
    let mut bar = div()
        .attr("data-toolbar", "")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(12.)
        .child(segmented("status", "Token status", segments));
    if !deletable.is_empty() {
        let mut end = div().ml_auto().flex_row().items_center().gap(12.);
        if view.status == StatusFilter::Inactive && !screen.checked.is_empty() {
            let ids = screen.checked.clone();
            end = end
                .child(
                    text(format!("{} selected", grouped(screen.checked.len())))
                        .attr("data-selected-count", "")
                        .text_size(13.)
                        .line_height(20.)
                        .text_color(color::text_secondary()),
                )
                .child(
                    pill("Delete selected", Look::Secondary, None)
                        .attr("data-action", "delete-selected")
                        .on_click(cx.listener(move |this, _, cx| {
                            this.confirm_delete_many(ids.clone(), false, cx);
                        })),
                );
        } else {
            end = end.child(
                text(format!("{} expired or revoked", grouped(deletable.len())))
                    .attr("data-deletable", deletable.len().to_string())
                    .text_size(13.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            );
        }
        end = end.child(
            div()
                .attr("data-action", "delete-all")
                .flex_row()
                .items_center()
                .gap(6.)
                .h(32.)
                .px(12.)
                .rounded(999.)
                .cursor(prism::Cursor::Pointer)
                .hover(|s| s.bg(color::fill_secondary()))
                .accessibility_role(prism::Role::Button)
                .accessibility_label("Delete all expired and revoked tokens")
                .child(crate::live::chrome::icon("trash", 16.).text_color(color::text_critical()))
                .child(
                    text("Delete all")
                        .text_size(13.)
                        .line_height(20.)
                        .medium()
                        .nowrap()
                        .text_color(color::text_critical())
                        .accessibility_hidden(),
                )
                .on_click(cx.listener(move |this, _, cx| {
                    this.confirm_delete_many(deletable.clone(), true, cx);
                })),
        );
        bar = bar.child(end);
    }
    bar
}

fn token_list(screen: &TokensScreen, cx: &mut Context<TokensScreen>) -> Div {
    let tokens = &screen.tokens;
    if tokens.rows.is_empty() {
        // No token at all: no toolbar, and the empty state takes the place of the table.
        return card().attr("data-section", "tokens").child(empty_state(
            "key-round",
            "No tokens yet",
            "Create a token so agents can call the gateway.",
        ));
    }
    let view = screen.view;
    let in_view: Vec<&TokenRow> = tokens
        .rows
        .iter()
        .filter(|row| view.status.shows(row))
        .collect();
    let total = in_view.len();
    let shown: Vec<&TokenRow> = in_view
        .into_iter()
        .skip((view.page - 1) * ROWS_PER_PAGE)
        .take(ROWS_PER_PAGE)
        .collect();
    let mut list = div().flex_col().gap(16.).child(toolbar(screen, cx));
    if shown.is_empty() {
        let (title, description) = match view.status {
            StatusFilter::Inactive => (
                "No expired or revoked tokens",
                "Tokens that expire or are revoked can be deleted from here.",
            ),
            _ => (
                "No active tokens",
                "Create a token so agents can call the gateway.",
            ),
        };
        return list.child(
            card().attr("data-section", "tokens").child(
                empty_state("key-round", title, description).child(
                    pill("Show all tokens", Look::Secondary, None).on_click(
                        cx.listener(|this, _, cx| this.set_view(ListView::default(), cx)),
                    ),
                ),
            ),
        );
    }
    let zone = screen
        .viewer
        .as_ref()
        .map(Viewer::zone)
        .unwrap_or_else(|| crate::routes::analytics::resolve_time_zone(None).1);
    let selecting = view.status == StatusFilter::Inactive;
    let all_checked = selecting
        && shown
            .iter()
            .all(|row| screen.checked.contains(&row.token.id));
    let shown_ids: Vec<i64> = shown.iter().map(|row| row.token.id).collect();
    let name_heading = if selecting {
        column(
            div()
                .flex_row()
                .items_center()
                .gap(12.)
                .child(check_box(
                    "Select all",
                    all_checked,
                    cx.listener(move |this, _, cx| {
                        if all_checked {
                            this.checked.retain(|id| !shown_ids.contains(id));
                        } else {
                            for id in &shown_ids {
                                if !this.checked.contains(id) {
                                    this.checked.push(*id);
                                }
                            }
                        }
                        cx.notify();
                    }),
                ))
                .child(
                    text("Name")
                        .text_size(12.)
                        .line_height(16.)
                        .medium()
                        .text_color(color::text_secondary()),
                ),
        )
        .min_width(220.)
    } else {
        table_heading("Name").min_width(220.)
    };
    let mut table = table()
        .w_full()
        .min_w(960.)
        .cell_padding(10., 8.)
        .separators()
        .separator_color(color::border_secondary())
        .column(name_heading)
        .column(table_heading("Type").width(96.))
        .column(table_heading("Identifier").width(136.))
        .column(table_heading("Scope").width(96.))
        .column(table_heading("Expires").width(148.))
        .column(table_heading("Last used").width(148.))
        .column(table_heading("Status").width(108.))
        .column(table_heading("Actions").width(80.).align_end());
    for row in &shown {
        table = table.row(table_row(screen, row, zone, cx));
    }
    let first = (view.page - 1) * ROWS_PER_PAGE + 1;
    let last = (view.page * ROWS_PER_PAGE).min(total);
    let previous = (view.page > 1).then(|| {
        cx.listener(move |this, _, cx| {
            let view = ListView {
                page: view.page - 1,
                ..this.view
            };
            this.set_view(view, cx);
        })
    });
    let next = (last < total).then(|| {
        cx.listener(move |this, _, cx| {
            let view = ListView {
                page: view.page + 1,
                ..this.view
            };
            this.set_view(view, cx);
        })
    });
    let footer = div()
        .attr("data-pagination", "")
        .flex_row()
        .items_center()
        .justify_end()
        .gap(16.)
        .px(20.)
        .py(10.)
        .border_top(1., color::border_secondary())
        .child(
            text(format!("{ROWS_PER_PAGE} per page"))
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_tertiary()),
        )
        .child(
            text(format!(
                "{}–{} of {}",
                grouped(first),
                grouped(last),
                grouped(total)
            ))
            .attr("data-range", "")
            .text_size(13.)
            .line_height(20.)
            .tabular_nums()
            .text_color(color::text_secondary()),
        )
        .child(
            div()
                .flex_row()
                .gap(4.)
                .child(page_button("Previous page", "chevron-left", previous))
                .child(page_button("Next page", "chevron-right", next)),
        );
    list = list.child(
        card()
            .attr("data-section", "tokens")
            .child(scroll_x().child(div().attr("data-table", "tokens").w_full().child(table)))
            .child(footer),
    );
    list
}

impl Render for TokensScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Access tokens").child(text(SIGN_IN));
        };
        let title = match &self.panel {
            Panel::Form(form) if form.editing.is_some() => "Edit token",
            Panel::Form(_) => "Create token",
            Panel::Install => "Install in a client",
            Panel::None => "Access tokens",
        };
        let mut header = page_header(
            "Access tokens",
            "Manual access tokens and OAuth connections used by MCP clients. Revoking an OAuth connection stops both its access and refresh tokens.",
        );
        let creating = matches!(&self.panel, Panel::Form(form) if form.editing.is_none());
        if self.error.is_none() && !creating {
            header = header.child(
                pill("Create token", Look::Primary, Some("plus"))
                    .attr("data-action", "create-token")
                    .link(self.view.url("/tokens/new"))
                    .on_click(cx.listener(|this, _, cx| this.open("/tokens/new", cx))),
            );
        }
        let mut content = div().flex_col().gap(24.).child(header);
        if let Some(error) = &self.error {
            content = content.child(banner(Tone::Critical, error.clone(), None));
            return app_screen(&viewer, "/tokens", title, content, cx);
        }
        if let Some(created) = &self.created {
            content = content.child(created_banner(created));
        }
        match self.panel.clone() {
            Panel::Form(form) => {
                content = content.child(form_panel(&form, &self.tokens.mcps, cx));
            }
            Panel::Install => content = content.child(install_panel(self, cx)),
            Panel::None => {}
        }
        content = content
            .child(gateway_card(self, cx))
            .child(token_list(self, cx));
        app_screen(&viewer, "/tokens", title, content, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_each_configuration_as_the_install_config_does() {
        for client in McpClient::ALL {
            for auth in [McpInstallAuthMode::Oauth, McpInstallAuthMode::Token] {
                for lazy in [false, true] {
                    let install = Install {
                        auth,
                        lazy,
                        client,
                        token: String::new(),
                        show_token: false,
                    };
                    assert_eq!(
                        snippet(&install, Some("https://mcp.example.com/mcp")),
                        create_mcp_install_config(
                            client,
                            "https://mcp.example.com/mcp",
                            TOKEN_PLACEHOLDER,
                            lazy,
                            auth
                        )
                        .code
                    );
                    let pasted = Install {
                        token: " mcp_abc ".into(),
                        ..install
                    };
                    assert_eq!(
                        snippet(&pasted, None),
                        create_mcp_install_config(
                            client,
                            GATEWAY_PLACEHOLDER,
                            "mcp_abc",
                            lazy,
                            auth
                        )
                        .code
                    );
                }
            }
        }
    }

    #[test]
    fn sends_what_the_form_holds() {
        let form = TokenForm {
            name: "Agent".into(),
            selected: true,
            mcp_ids: vec![3, 1],
            expires_at: Some(
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(2_073_000_000),
            ),
            ..TokenForm::default()
        };
        assert_eq!(
            Value::Object(form.input()),
            json!({
                "name": "Agent",
                "scopeMode": "selected",
                "mcpIds": [3, 1],
                "expiresAt": "2035-09-10T01:20:00.000Z",
            })
        );
        let all = TokenForm {
            name: "All".into(),
            mcp_ids: vec![3],
            ..TokenForm::default()
        };
        assert_eq!(
            Value::Object(all.input()),
            json!({ "name": "All", "scopeMode": "all" })
        );
    }

    #[test]
    fn tells_which_errors_its_fields_show() {
        let form = TokenForm {
            errors: vec![
                ("mcpIds.0".into(), "The 0 field must be a number".into()),
                (
                    "form".into(),
                    "One or more selected MCPs do not exist".into(),
                ),
            ],
            ..TokenForm::default()
        };
        assert_eq!(form.error("mcpIds"), Some("The 0 field must be a number"));
        assert_eq!(
            form.unshown(),
            vec!["One or more selected MCPs do not exist"]
        );
    }
}
