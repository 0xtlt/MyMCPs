//! `/tailnets`: the Tailscale networks a team connects, for its HTTP MCPs to
//! reach devices that only answer inside them. `/tailnets/new` is the same
//! screen with the form that connects one open above the list. What the
//! form and the rows send goes through the handlers of their routes:
//! `POST /tailnets`, `DELETE /tailnets/{id}` and
//! `POST /tailnets/{id}/sign-in`.
//!
//! For the owners and administrators of the team alone: the socket serves
//! every screen to every member, so each read, each opening of the form,
//! each refresh and each change checks the role in the database again. An
//! auth key is typed, sent once and forgotten: it is never put back in the
//! form, in the page, nor in a message.

use std::time::Duration;

use axum::extract::{OriginalUri, Path, State};
use axum::response::IntoResponse;
use http::{HeaderMap, HeaderValue, StatusCode};
use mymcps_tailnet::TailnetState;
use prism::prelude::*;
use prism::ui;
use prism::{Div, InputEvent, Params, RequestKind};
use serde_json::{Map, Value, json};
use url::Url;

use crate::auth::CurrentUser;
use crate::input::Input;
use crate::live::bridge::{Answer, Browser, Viewer};
use crate::live::chrome::{
    Look, Tone, app_screen, badge, banner, card, card_header, cell_text, color, empty_state, field,
    icon_button, input_box, option_card, page_header, pill, show_flashes, table_heading, tile,
};
use crate::live::viewer;
use crate::routes::tailnets::{
    ControlField, FORM_ERROR, MAX_TAILNETS_PER_TEAM, TailnetRow, can_sign_in_again, control_field,
    rows,
};
use crate::session::Session;
use crate::validators::tailnet::SignInMethod;

/// How often the list reads itself again while a tailnet is about to change.
const REFRESH: Duration = Duration::from_secs(5);

/// What a member who does not administer the team is told.
const ADMIN_REQUIRED: &str = "Admin access required";
const SIGN_IN: &str = "Sign in to see this page";

/// How a tailnet is told apart in the list: a tone and a label.
struct Standing {
    tone: Tone,
    label: &'static str,
    /// What the second line of the status cell says.
    note: Option<String>,
}

fn standing(row: &TailnetRow) -> Standing {
    let plain = |tone, label| Standing {
        tone,
        label,
        note: None,
    };
    match &row.state {
        None => plain(Tone::Neutral, "Unavailable"),
        Some(TailnetState::Starting) => plain(Tone::Info, "Starting"),
        Some(TailnetState::NeedsLogin { auth_url }) => Standing {
            tone: Tone::Warning,
            label: "Needs sign-in",
            note: auth_url
                .as_ref()
                .is_none_or(|url| !is_web_link(url))
                .then(|| "Waiting for the sign-in link".to_string()),
        },
        Some(TailnetState::NeedsMachineAuth) => Standing {
            tone: Tone::Warning,
            label: "Needs approval",
            note: Some("Approve this device in the admin console".to_string()),
        },
        Some(TailnetState::Running { .. }) => plain(Tone::Success, "Connected"),
        Some(TailnetState::Stopped) => plain(Tone::Neutral, "Stopped"),
        Some(TailnetState::Failed(reason)) => Standing {
            tone: Tone::Critical,
            label: "Error",
            note: Some(reason.clone()),
        },
    }
}

fn is_web_link(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// The name of this server in the tailnet, once it is connected.
fn device(row: &TailnetRow) -> Option<&str> {
    match &row.state {
        Some(TailnetState::Running { dns_name, .. }) if !dns_name.is_empty() => Some(dns_name),
        _ => None,
    }
}

/// The link that signs the device in, when the tailnet waits for it. Only a
/// web address is linked: the control server of a Headscale chooses it.
fn sign_in_url(row: &TailnetRow) -> Option<&Url> {
    match &row.state {
        Some(TailnetState::NeedsLogin {
            auth_url: Some(url),
        }) if is_web_link(url) => Some(url),
        _ => None,
    }
}

fn may_sign_in_again(row: &TailnetRow) -> bool {
    row.state.as_ref().is_some_and(can_sign_in_again)
}

/// Whether the tailnet is about to change by itself.
fn is_settling(row: &TailnetRow) -> bool {
    matches!(
        row.state,
        Some(
            TailnetState::Starting
                | TailnetState::NeedsLogin { .. }
                | TailnetState::NeedsMachineAuth
        )
    )
}

fn control_host(row: &TailnetRow) -> Option<String> {
    let url = Url::parse(row.control_url.as_deref()?).ok()?;
    url.host_str().map(str::to_string)
}

/// What the screen lists.
#[derive(Debug, Clone, Default)]
struct Tailnets {
    rows: Vec<TailnetRow>,
    /// Whether this server runs tailnets at all.
    enabled: bool,
}

impl Tailnets {
    fn at_limit(&self) -> bool {
        self.rows.len() >= MAX_TAILNETS_PER_TEAM
    }

    fn can_connect(&self) -> bool {
        self.enabled && !self.at_limit()
    }
}

fn read(viewer: &Viewer) -> Result<Tailnets, String> {
    if viewer.user().is_none() {
        return Err(SIGN_IN.into());
    }
    let team = viewer.admin_team_now().ok_or(ADMIN_REQUIRED)?;
    let rows = viewer
        .block_on(rows(&viewer.state, team.team.id))
        .map_err(|error| error.to_string())?;
    Ok(Tailnets {
        rows,
        enabled: viewer.state.upstream.tailnets().is_some(),
    })
}

/// What the form holds: what was typed, and what was refused. The key is
/// typed again after a refusal: it is never filled in.
#[derive(Debug, Clone)]
struct ConnectForm {
    name: String,
    method: SignInMethod,
    key: String,
    show_key: bool,
    control_url: String,
    control: ControlField,
    errors: Vec<(String, String)>,
    saving: bool,
}

impl ConnectForm {
    fn new(control: ControlField) -> Self {
        Self {
            name: String::new(),
            method: SignInMethod::Link,
            key: String::new(),
            show_key: false,
            control_url: String::new(),
            control,
            errors: Vec::new(),
            saving: false,
        }
    }

    fn error(&self, field: &str) -> Option<&str> {
        self.errors
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, message)| message.as_str())
    }

    /// What the fields do not say: the cap, a refused connection, and a
    /// control server when the form has no field for it.
    fn unshown(&self) -> Vec<&str> {
        let shown_control = self.control.is_shown();
        self.errors
            .iter()
            .filter(|(field, _)| {
                !(["name", "authKey"].contains(&field.as_str())
                    || (field == "controlUrl" && shown_control))
            })
            .map(|(_, message)| message.as_str())
            .collect()
    }

    /// What `POST /tailnets` reads. The key only for the method that uses it.
    fn input(&self) -> Map<String, Value> {
        let mut input = Map::new();
        input.insert("name".into(), json!(self.name));
        input.insert(
            "method".into(),
            json!(match self.method {
                SignInMethod::Link => "link",
                SignInMethod::Key => "key",
            }),
        );
        if self.method == SignInMethod::Key {
            input.insert("authKey".into(), json!(self.key));
        }
        if self.control.is_shown() {
            input.insert("controlUrl".into(), json!(self.control_url));
        }
        input
    }
}

pub struct TailnetsScreen {
    viewer: Option<Viewer>,
    tailnets: Tailnets,
    error: Option<String>,
    form: Option<ConnectForm>,
}

fn build_with(cx: &mut App, open: bool) -> Entity<TailnetsScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let (tailnets, error) = match viewer.as_ref().map(read) {
        Some(Ok(tailnets)) => (tailnets, None),
        Some(Err(error)) => (Tailnets::default(), Some(error)),
        None => (Tailnets::default(), Some(SIGN_IN.into())),
    };
    // The form opens for an administrator, read again, and while one more
    // tailnet can be connected.
    let form = match &viewer {
        Some(viewer) if open && error.is_none() && tailnets.can_connect() => viewer
            .admin_team_now()
            .map(|_| ConnectForm::new(control_field(&viewer.state))),
        _ => None,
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
                    let Some(settling) =
                        cx.update_entity(&this, |screen: &mut TailnetsScreen, _| {
                            screen.tailnets.rows.iter().any(is_settling)
                        })
                    else {
                        return;
                    };
                    if settling {
                        cx.update_entity(&this, |screen, cx| screen.reload(cx));
                    }
                }
            })
            .cancel_on_release();
        }
        TailnetsScreen {
            viewer,
            tailnets,
            error,
            form,
        }
    })
}

pub fn build(cx: &mut App, _: &Params) -> Entity<TailnetsScreen> {
    build_with(cx, false)
}

pub fn build_new(cx: &mut App, _: &Params) -> Entity<TailnetsScreen> {
    build_with(cx, true)
}

/// What a handler answered the screen.
enum Outcome {
    /// It connected, deleted or signed in again: the message it flashed,
    /// and whether it is an error.
    Done(String, bool),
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
    if answer.status == StatusCode::FORBIDDEN {
        return Outcome::Done(ADMIN_REQUIRED.into(), true);
    }
    let flashed = Session::from_values(browser.session.snapshot());
    match (
        flashed.flashed_text("error"),
        flashed.flashed_text("success"),
    ) {
        (Some(error), _) => Outcome::Done(error, true),
        (None, Some(message)) => Outcome::Done(message, false),
        (None, None) => Outcome::Done(failure.into(), true),
    }
}

/// The page of the request a handler gets: the person as they are in the
/// team now, refused unless they administer it.
fn admin_page(viewer: &Viewer) -> Option<crate::views::PageContext> {
    let team = viewer.admin_team_now()?;
    let mut page = viewer.page.clone();
    page.team = Some(team);
    Some(page)
}

fn list_uri() -> OriginalUri {
    OriginalUri(http::Uri::from_static("/tailnets"))
}

/// Sends the form through `POST /tailnets`.
fn connect(viewer: &Viewer, form: &ConnectForm) -> Outcome {
    let Some(user) = viewer.user().cloned() else {
        return Outcome::Done(SIGN_IN.into(), true);
    };
    let Some(page) = admin_page(viewer) else {
        return Outcome::Done(ADMIN_REQUIRED.into(), true);
    };
    let browser = viewer.browser();
    let response = viewer.block_on(async {
        crate::routes::tailnets::store(
            State(viewer.state.clone()),
            page,
            browser.session.clone(),
            CurrentUser(user),
            list_uri(),
            script_headers(),
            Input(form.input()),
        )
        .await
        .into_response()
    });
    let answer = viewer.block_on(Answer::read(response));
    outcome(&browser, answer, "The tailnet could not be connected")
}

/// What a row asks of a handler.
#[derive(Debug, Clone, Copy)]
enum Action {
    Delete(i64),
    SignInAgain(i64),
}

fn act(viewer: &Viewer, action: Action) -> Outcome {
    let Some(page) = admin_page(viewer) else {
        return Outcome::Done(ADMIN_REQUIRED.into(), true);
    };
    let browser = viewer.browser();
    let state = State(viewer.state.clone());
    let session = browser.session.clone();
    let response = viewer.block_on(async {
        match action {
            Action::Delete(id) => crate::routes::tailnets::destroy(
                state,
                page,
                session,
                list_uri(),
                script_headers(),
                Path(id.to_string()),
            )
            .await
            .into_response(),
            Action::SignInAgain(id) => crate::routes::tailnets::sign_in_again(
                state,
                page,
                session,
                list_uri(),
                script_headers(),
                Path(id.to_string()),
            )
            .await
            .into_response(),
        }
    });
    let answer = viewer.block_on(Answer::read(response));
    outcome(&browser, answer, "The tailnet could not be changed")
}

fn toast(cx: &mut App, message: String, error: bool) {
    if error {
        ui::show_toast(cx, ui::toast(message).tone(ui::Variant::Danger));
    } else {
        ui::show_toast(cx, ui::toast(message));
    }
}

impl TailnetsScreen {
    fn edit_form(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut ConnectForm)) {
        if let Some(form) = self.form.as_mut() {
            change(form);
            cx.notify();
        }
    }

    /// Reads the list again. An error (the person is no longer an
    /// administrator, the database failed) leaves nothing of it on screen.
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let read = cx.background(move || read(&viewer)).await;
            cx.update_entity(&this, |screen, _| match read {
                Ok(tailnets) => {
                    screen.tailnets = tailnets;
                    screen.error = None;
                }
                Err(error) => {
                    screen.tailnets = Tailnets::default();
                    screen.form = None;
                    screen.error = Some(error);
                }
            });
        });
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Some(form)) = (self.viewer.clone(), self.form.clone()) else {
            return;
        };
        if form.saving {
            return;
        }
        self.edit_form(cx, |form| form.saving = true);
        cx.spawn(async move |this, cx| {
            let done = cx.background(move || connect(&viewer, &form)).await;
            match done {
                Outcome::Refused(errors) => {
                    cx.update_entity(&this, |screen, cx| {
                        screen.edit_form(cx, |form| {
                            form.errors = errors;
                            form.saving = false;
                            form.key.clear();
                            form.show_key = false;
                        });
                    });
                }
                Outcome::Done(message, true) => {
                    cx.update_entity(&this, |screen, cx| {
                        screen.edit_form(cx, |form| {
                            form.errors = vec![(FORM_ERROR.into(), message)];
                            form.saving = false;
                            form.key.clear();
                            form.show_key = false;
                        });
                    });
                }
                Outcome::Done(message, false) => cx.update(|cx| {
                    toast(cx, message, false);
                    cx.replace("/tailnets");
                }),
            }
        });
    }

    fn run(&mut self, action: Action, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let done = cx.background(move || act(&viewer, action)).await;
            cx.update(|cx| match done {
                Outcome::Done(message, error) => toast(cx, message, error),
                Outcome::Refused(_) => toast(cx, "The tailnet could not be changed".into(), true),
            });
            cx.update_entity(&this, |screen, cx| screen.reload(cx));
        });
    }

    fn confirm_delete(&mut self, id: i64, name: String, cx: &mut Context<Self>) {
        let delete = cx.listener(move |this, _, cx| this.run(Action::Delete(id), cx));
        cx.show_alert(
            Alert::new(format!("Delete {name}?"))
                .message("This cannot be undone. MyMCPs leaves the tailnet and forgets its node.")
                .destructive("Delete", delete)
                .cancel("Cancel"),
        );
    }

    fn open_form(&mut self, cx: &mut Context<Self>) {
        cx.replace("/tailnets/new");
    }
}

fn connect_button(screen: &TailnetsScreen, cx: &mut Context<TailnetsScreen>) -> Div {
    let tailnets = &screen.tailnets;
    let button =
        pill("Connect a tailnet", Look::Primary, Some("plus")).attr("data-action", "connect");
    if tailnets.can_connect() {
        button
            .link("/tailnets/new")
            .on_click(cx.listener(|this, _, cx| this.open_form(cx)))
    } else {
        let why = if tailnets.enabled {
            format!("A team can connect up to {MAX_TAILNETS_PER_TEAM} tailnets")
        } else {
            "Tailscale is off on this server".to_string()
        };
        button
            .attr("data-disabled", "true")
            .accessibility_disabled(true)
            .opacity(0.5)
            .cursor(prism::Cursor::Default)
            .tooltip(why)
    }
}

fn off_banner() -> Div {
    banner(
        Tone::Warning,
        "Tailscale is off on this server",
        Some("Tailnets need the tailscaled program. Set TAILSCALED_BINARY to its path, or install it where the server finds it, then restart MyMCPs. The Docker image already has it.".into()),
    )
}

fn table_row(row: &TailnetRow, cx: &mut Context<TailnetsScreen>) -> prism::TableRow {
    let standing = standing(row);
    let id = row.id;
    let name = row.name.clone();
    let menu = Menu::new().item(
        MenuItem::new("Delete")
            .destructive()
            .on_select(cx.listener(move |this, _, cx| this.confirm_delete(id, name.clone(), cx))),
    );
    let used_by = match row.mcps.len() {
        0 => cell_text("—").text_color(color::text_tertiary()),
        count => cell_text(format!(
            "{count} {}",
            if count == 1 { "MCP" } else { "MCPs" }
        ))
        .tooltip(row.mcps.join(", "))
        .text_color(color::text_secondary()),
    };
    let actions = div()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(4.)
        .when_some(sign_in_url(row), |actions, url| {
            // The page of the control server, which is not this site's.
            actions.child(
                pill("Sign in", Look::Secondary, None)
                    .attr("data-action", "sign-in")
                    .attr("data-href", url.as_str().to_string())
                    .link(url.as_str().to_string()),
            )
        })
        .when(may_sign_in_again(row), |actions| {
            actions.child(
                pill("Sign in again", Look::Tertiary, None)
                    .attr("data-action", "sign-in-again")
                    .accessibility_label(format!("Sign {} in again", row.name))
                    .on_click(
                        cx.listener(move |this, _, cx| this.run(Action::SignInAgain(id), cx)),
                    ),
            )
        })
        .child(
            icon_button("ellipsis", format!("More actions for {}", row.name))
                .attr("data-action", "more")
                .on_click_menu(menu),
        );
    prism::row()
        .key(id.to_string())
        .child(cell(
            div()
                .attr("data-tailnet", id.to_string())
                .flex_row()
                .items_center()
                .gap(12.)
                .w_full()
                .min_w(0.)
                .child(tile("network"))
                .child(
                    div()
                        .flex_col()
                        .flex_1()
                        .min_w(0.)
                        .child(
                            cell_text(row.name.clone())
                                .medium()
                                .text_color(color::text()),
                        )
                        .when_some(control_host(row), |name, host| {
                            name.child(
                                text(format!("Headscale · {host}"))
                                    .w_full()
                                    .text_size(12.)
                                    .line_height(16.)
                                    .truncate()
                                    .tooltip_when_truncated()
                                    .text_color(color::text_tertiary()),
                            )
                        }),
                ),
        ))
        .child(cell(
            div()
                .attr("data-standing", standing.tone.name())
                .flex_col()
                .items_start()
                .gap(2.)
                .w_full()
                .min_w(0.)
                .child(badge(standing.label, standing.tone))
                .when_some(standing.note, |status, note| {
                    status.child(
                        text(note)
                            .w_full()
                            .text_size(12.)
                            .line_height(16.)
                            .truncate()
                            .tooltip_when_truncated()
                            .text_color(if standing.tone == Tone::Critical {
                                color::text_critical()
                            } else {
                                color::text_tertiary()
                            }),
                    )
                }),
        ))
        .child(cell(match device(row) {
            Some(device) => cell_text(device.to_string())
                .font_mono()
                .text_size(12.)
                .text_color(color::text_secondary()),
            None => cell_text("—").text_color(color::text_tertiary()),
        }))
        .child(cell(used_by))
        .child(cell(actions))
}

fn tailnets_table(screen: &TailnetsScreen, cx: &mut Context<TailnetsScreen>) -> Div {
    let mut table = table()
        .w_full()
        .min_w(820.)
        .cell_padding(10., 8.)
        .separators()
        .separator_color(color::border_secondary())
        .column(table_heading("Name").min_width(200.))
        .column(table_heading("Status").width(200.))
        .column(table_heading("Device").min_width(160.))
        .column(table_heading("Used by").width(96.))
        .column(table_heading("Actions").width(232.).align_end());
    for row in &screen.tailnets.rows {
        table = table.row(table_row(row, cx));
    }
    card()
        .attr("data-section", "tailnets")
        .child(scroll_x().child(div().attr("data-table", "tailnets").w_full().child(table)))
}

/// The control server: a field for the operator's choice, and nothing when
/// only Tailscale's own is allowed.
fn control_input(form: &ConnectForm, cx: &mut Context<TailnetsScreen>) -> Option<Div> {
    let error = form.error("controlUrl");
    match &form.control {
        ControlField::Hidden => None,
        ControlField::Free => Some(field(
            "controlUrl",
            "Control server URL (optional)",
            input_box(error.is_some())
                .attr("data-testid", "tailnet-control-url")
                .attr("autocomplete", "off")
                .placeholder("https://headscale.example.com")
                .accessibility_label("Control server URL")
                .capitalize(prism::Capitalize::None)
                .value(form.control_url.clone())
                .on_input(cx.listener(|this, e: &InputEvent, cx| {
                    let value = e.value.clone();
                    this.edit_form(cx, |form| form.control_url = value);
                }))
                .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
            error,
            Some("Leave empty for Tailscale. Set it for Headscale."),
        )),
        ControlField::Choice(origins) => {
            let mut choices = div()
                .attr("data-control-choices", "")
                .flex_col()
                .gap(8.)
                .accessibility_role(prism::Role::RadioGroup)
                .accessibility_label("Control server");
            let chosen = |origin: &str| {
                let typed = form.control_url.trim();
                typed == origin || typed.strip_suffix('/') == Some(origin)
            };
            choices = choices.child(option_card(
                "tailscale",
                "Tailscale",
                None,
                form.control_url.trim().is_empty(),
                cx.listener(|this, _, cx| this.edit_form(cx, |form| form.control_url.clear())),
            ));
            for origin in origins {
                let value = origin.clone();
                choices = choices.child(option_card(
                    origin,
                    origin,
                    None,
                    chosen(origin),
                    cx.listener(move |this, _, cx| {
                        let value = value.clone();
                        this.edit_form(cx, |form| form.control_url = value);
                    }),
                ));
            }
            Some(field(
                "controlUrl",
                "Control server",
                choices,
                error,
                Some("Tailscale, or a control server your operator allows."),
            ))
        }
    }
}

fn form_panel(form: &ConnectForm, cx: &mut Context<TailnetsScreen>) -> Div {
    let keyed = form.method == SignInMethod::Key;
    let mut body = div().flex_col().gap(20.).p(20.).min_w(0.).max_w(640.);
    for message in form.unshown() {
        body = body.child(banner(
            Tone::Critical,
            "This tailnet could not be connected",
            Some(message.to_string()),
        ));
    }
    body = body.child(field(
        "name",
        "Name",
        input_box(form.error("name").is_some())
            .attr("data-testid", "tailnet-name")
            .attr("autocomplete", "off")
            .placeholder("pro")
            .accessibility_label("Name")
            .value(form.name.clone())
            .autofocus()
            .on_input(cx.listener(|this, e: &InputEvent, cx| {
                let value = e.value.clone();
                this.edit_form(cx, |form| form.name = value);
            }))
            .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
        form.error("name"),
        Some("MyMCPs joins it as mymcps-<name>."),
    ));
    let mut authentication = div().flex_col().gap(8.).child(
        div()
            .flex_row()
            .gap(8.)
            .accessibility_role(prism::Role::RadioGroup)
            .accessibility_label("Authentication")
            .child(option_card(
                "link",
                "Sign in with Tailscale",
                Some("You get a sign-in link after Connect."),
                !keyed,
                cx.listener(|this, _, cx| {
                    this.edit_form(cx, |form| {
                        form.method = SignInMethod::Link;
                        form.key.clear();
                        form.show_key = false;
                    })
                }),
            ))
            .child(option_card(
                "key",
                "Auth key",
                Some("A key from the Tailscale admin console. Nothing to sign in to."),
                keyed,
                cx.listener(|this, _, cx| {
                    this.edit_form(cx, |form| form.method = SignInMethod::Key)
                }),
            )),
    );
    if keyed {
        authentication = authentication.child(
            div()
                .attr("data-field", "authKey")
                .flex_col()
                .gap(6.)
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(4.)
                        .min_w(0.)
                        .child(
                            // Never filled in from the server: a key is typed
                            // again after a refusal.
                            input_box(form.error("authKey").is_some())
                                .attr("data-testid", "tailnet-auth-key")
                                .attr("autocomplete", "off")
                                .attr("data-1p-ignore", "")
                                .placeholder("tskey-auth-…")
                                .accessibility_label("Auth key")
                                .secure(!form.show_key)
                                .capitalize(prism::Capitalize::None)
                                .value(form.key.clone())
                                .flex_1()
                                .on_input(cx.listener(|this, e: &InputEvent, cx| {
                                    let value = e.value.clone();
                                    this.edit_form(cx, |form| form.key = value);
                                }))
                                .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
                        )
                        .child(
                            icon_button(
                                if form.show_key { "eye-off" } else { "eye" },
                                if form.show_key {
                                    "Hide auth key"
                                } else {
                                    "Show auth key"
                                },
                            )
                            .on_click(cx.listener(|this, _, cx| {
                                this.edit_form(cx, |form| form.show_key = !form.show_key);
                            })),
                        ),
                )
                .when_some(form.error("authKey"), |key, message| {
                    key.child(
                        text(message.to_string())
                            .attr("data-error", "authKey")
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_critical()),
                    )
                }),
        );
    }
    body = body.child(field(
        "method",
        "Authentication",
        authentication,
        form.error("method").filter(|_| false),
        None,
    ));
    if let Some(control) = control_input(form, cx) {
        body = body.child(control);
    }
    let footer = div()
        .flex_row()
        .items_center()
        .justify_end()
        .gap(8.)
        .px(20.)
        .py(14.)
        .border_top(1., color::border_secondary())
        .child(
            pill("Cancel", Look::Secondary, None)
                .attr("data-action", "cancel")
                .on_click(cx.listener(|_, _, cx| cx.replace("/tailnets"))),
        )
        .child(
            pill(
                if form.saving {
                    "Connecting…"
                } else {
                    "Connect"
                },
                Look::Primary,
                None,
            )
            .attr("data-action", "save")
            .accessibility_disabled(form.saving)
            .on_click(cx.listener(|this, _, cx| this.submit(cx))),
        );
    card()
        .attr("data-section", "tailnet-form")
        .child(
            card_header(
                "Connect a tailnet",
                Some("MyMCPs joins it as a device".into()),
            )
            .child(
                icon_button("x", "Close")
                    .attr("data-action", "close")
                    .on_click(cx.listener(|_, _, cx| cx.replace("/tailnets"))),
            ),
        )
        .child(body)
        .child(footer)
}

impl Render for TailnetsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Tailnets").child(text(SIGN_IN));
        };
        let title = if self.form.is_some() {
            "Connect a tailnet"
        } else {
            "Tailnets"
        };
        let mut header = page_header(
            "Tailnets",
            "Private Tailscale networks your HTTP MCPs can reach.",
        );
        let denied = self.error.is_some();
        if !denied && self.form.is_none() {
            header = header.child(connect_button(self, cx));
        }
        let mut content = div().flex_col().gap(24.).child(header);
        if let Some(error) = &self.error {
            content = content.child(banner(Tone::Critical, error.clone(), None));
        }
        if denied {
            return app_screen(&viewer, "/tailnets", title, content, cx);
        }
        if !self.tailnets.enabled {
            content = content.child(off_banner());
        }
        if let Some(form) = self.form.clone() {
            content = content.child(form_panel(&form, cx));
        }
        content = content.child(if self.tailnets.rows.is_empty() {
            // The page header holds the action: an empty state repeats none.
            card().attr("data-section", "tailnets").child(empty_state(
                "network",
                "No tailnets yet",
                "Connect a Tailscale network, then choose it on an HTTP MCP to reach its devices.",
            ))
        } else {
            tailnets_table(self, cx)
        });
        app_screen(&viewer, "/tailnets", title, content, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: TailnetState) -> TailnetRow {
        TailnetRow {
            id: 1,
            name: "pro".into(),
            control_url: None,
            state: Some(state),
            mcps: Vec::new(),
        }
    }

    #[test]
    fn says_above_the_form_what_no_field_shows() {
        let mut form = ConnectForm::new(ControlField::Hidden);
        form.errors = vec![
            ("name".into(), "name".into()),
            ("authKey".into(), "key".into()),
            ("method".into(), "method".into()),
            ("controlUrl".into(), "control".into()),
            (FORM_ERROR.into(), "form".into()),
        ];
        // No field for the control server: it is said above, with the rest.
        assert_eq!(form.unshown(), ["method", "control", "form"]);
        form.control = ControlField::Free;
        assert_eq!(form.unshown(), ["method", "form"]);
    }

    #[test]
    fn links_only_a_web_address_to_sign_in() {
        let web = row(TailnetState::NeedsLogin {
            auth_url: Url::parse("https://login.tailscale.com/a/abc").ok(),
        });
        assert!(sign_in_url(&web).is_some());
        assert_eq!(standing(&web).note, None);
        for hostile in [
            "javascript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
        ] {
            let row = row(TailnetState::NeedsLogin {
                auth_url: Url::parse(hostile).ok(),
            });
            assert!(sign_in_url(&row).is_none(), "{hostile}");
            assert_eq!(
                standing(&row).note.as_deref(),
                Some("Waiting for the sign-in link")
            );
        }
    }

    #[test]
    fn offers_to_sign_in_again_unless_connected_or_waiting_for_an_admin() {
        assert!(!may_sign_in_again(&row(TailnetState::NeedsMachineAuth)));
        assert!(!may_sign_in_again(&TailnetRow {
            state: None,
            ..row(TailnetState::Stopped)
        }));
        assert!(!may_sign_in_again(&row(TailnetState::Running {
            magic_dns_suffix: String::new(),
            dns_name: String::new(),
            addresses: Vec::new(),
        })));
        for state in [
            TailnetState::Starting,
            TailnetState::NeedsLogin { auth_url: None },
            TailnetState::NeedsLogin {
                auth_url: Url::parse("https://login.tailscale.com/a/abc").ok(),
            },
            TailnetState::Stopped,
            TailnetState::Failed("x".into()),
        ] {
            assert!(may_sign_in_again(&row(state.clone())), "{state:?}");
        }
    }

    #[test]
    fn a_tailnet_that_will_change_by_itself_is_settling() {
        assert!(is_settling(&row(TailnetState::Starting)));
        assert!(is_settling(&row(TailnetState::NeedsLogin {
            auth_url: None
        })));
        assert!(is_settling(&row(TailnetState::NeedsMachineAuth)));
        assert!(!is_settling(&row(TailnetState::Stopped)));
        assert!(!is_settling(&row(TailnetState::Failed("x".into()))));
    }

    #[test]
    fn sends_the_key_only_with_the_method_that_uses_it() {
        let mut form = ConnectForm::new(ControlField::Hidden);
        form.name = "pro".into();
        form.key = "tskey-auth-secret".into();
        assert_eq!(
            Value::Object(form.input()),
            json!({ "name": "pro", "method": "link" })
        );
        form.method = SignInMethod::Key;
        form.control = ControlField::Free;
        form.control_url = "https://hs.example.com".into();
        assert_eq!(
            Value::Object(form.input()),
            json!({
                "name": "pro",
                "method": "key",
                "authKey": "tskey-auth-secret",
                "controlUrl": "https://hs.example.com",
            })
        );
    }
}
