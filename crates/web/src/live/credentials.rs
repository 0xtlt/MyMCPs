//! `/credentials`: the OAuth clients a team saves once and signs its
//! built-in MCPs in with, such as one Google Cloud client for Google Ads
//! and Google Search Console. `/credentials/new` and
//! `/credentials/{id}/edit` are the same screen with the form beside the
//! list. What the form and the rows send goes through the handlers of
//! their routes: `POST /credentials`, `PUT` and `DELETE /credentials/{id}`.

use axum::extract::{Path, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, HeaderValue, StatusCode};
use prism::prelude::*;
use prism::ui;
use prism::{Div, InputEvent, Params};
use serde_json::{Map, Value, json};

use crate::auth::{Auth, CurrentUser};
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer};
use crate::live::chrome::{
    Look, MOBILE_WIDTH, Tone, app_screen, banner, card, card_header, cell_text, color, empty_state,
    field, icon_button, input_box, page_header, pill, show_flashes, table_heading, tile,
};
use crate::live::viewer;
use crate::mcp_view::PublicApp;
use crate::redirect::redirect_to;
use crate::routes::credentials::{CredentialRow, FIELDS, find_in_team, provider_label};
use crate::session::Session;
use crate::state::AppState;

const NOT_FOUND: &str = "OAuth client not found";

/// `GET /credentials/{id}/edit` of a credential the team does not have
/// goes back to the list with a message, as the page did.
pub async fn edit_guard(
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
    let found = match &team {
        Some(team) => find_in_team(&state, team.team.id, &id).await,
        None => Ok(None),
    };
    match found {
        Ok(Some(_)) => next.run(request).await,
        Ok(None) => {
            session.flash("error", NOT_FOUND);
            redirect_to("/credentials")
        }
        Err(error) => crate::error::AppError::from(error).into_response(),
    }
}

/// What the form holds: what was typed, and what was refused. The secret
/// is never filled in again: a refused form asks for it once more.
#[derive(Debug, Clone, Default)]
struct Form {
    /// The credential edited. `None`: one is added.
    editing: Option<i64>,
    /// The name it is saved under, for the title of the form.
    saved_name: String,
    name: String,
    client_id: String,
    secret: String,
    show_secret: bool,
    /// How many MCPs use the credential edited.
    used_by: usize,
    errors: Vec<(String, String)>,
    saving: bool,
}

impl Form {
    fn error(&self, field: &str) -> Option<&str> {
        self.errors
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, message)| message.as_str())
    }

    /// What the fields do not say.
    fn unshown(&self) -> Vec<&str> {
        self.errors
            .iter()
            .filter(|(field, _)| !FIELDS.contains(&field.as_str()))
            .map(|(_, message)| message.as_str())
            .collect()
    }
}

pub struct CredentialsScreen {
    viewer: Option<Viewer>,
    rows: Vec<CredentialRow>,
    error: Option<String>,
    form: Option<Form>,
    /// The redirect URI to register with Google, when the instance has a public address.
    redirect_uri: Option<String>,
}

/// What a member who does not administer the team is told.
const ADMIN_REQUIRED: &str = "Admin access required";

fn read(viewer: &Viewer) -> Result<Vec<CredentialRow>, String> {
    if viewer.user().is_none() {
        return Err("Sign in to see this page".into());
    }
    let team = viewer.admin_team_now().ok_or(ADMIN_REQUIRED)?;
    viewer
        .block_on(crate::routes::credentials::rows(
            &viewer.state,
            team.team.id,
        ))
        .map_err(|error| error.to_string())
}

/// What opens the form: nothing, a new credential, or one of the team's.
enum Opening {
    None,
    New,
    Edit(String),
}

fn build_with(cx: &mut App, opening: Opening) -> Entity<CredentialsScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let (rows, error) = match viewer.as_ref().map(read) {
        Some(Ok(rows)) => (rows, None),
        Some(Err(error)) => (Vec::new(), Some(error)),
        None => (Vec::new(), Some("Sign in to see this page".into())),
    };
    let mut form = match (&opening, &viewer) {
        (Opening::None, _) | (_, None) => None,
        (Opening::New, Some(viewer)) => viewer.admin_team_now().map(|_| Form::default()),
        (Opening::Edit(id), Some(viewer)) => viewer
            .admin_team_now()
            .and_then(|team| {
                viewer
                    .block_on(find_in_team(&viewer.state, team.team.id, id))
                    .ok()
                    .flatten()
            })
            .map(|(credential, used_by)| Form {
                editing: Some(credential.id),
                saved_name: credential.name.clone(),
                name: credential.name,
                client_id: credential.client_id,
                used_by,
                ..Form::default()
            }),
    };
    // A plain post that was refused comes back with what was typed and why.
    if let (Some(form), Some(viewer)) = (form.as_mut(), viewer.as_ref())
        && viewer.form.has_errors()
        && cx.page_request().is_some()
    {
        form.name = viewer.form.old("name");
        form.client_id = viewer.form.old("clientId");
        form.errors = viewer.form.errors().to_vec();
    }
    if matches!(opening, Opening::Edit(_))
        && form.is_none()
        && viewer
            .as_ref()
            .is_some_and(|viewer| viewer.admin_team_now().is_some())
    {
        ui::show_toast(cx, ui::toast(NOT_FOUND).tone(ui::Variant::Danger));
    }
    show_flashes(cx);
    let redirect_uri = viewer.as_ref().and_then(|viewer| {
        PublicApp::of(&viewer.state.core.config)
            .map(|public| format!("{}/mcps/oauth/callback", public.url))
    });
    cx.new_entity(move |_| CredentialsScreen {
        viewer,
        rows,
        error,
        form,
        redirect_uri,
    })
}

pub fn build(cx: &mut App, _: &Params) -> Entity<CredentialsScreen> {
    build_with(cx, Opening::None)
}

pub fn build_new(cx: &mut App, _: &Params) -> Entity<CredentialsScreen> {
    build_with(cx, Opening::New)
}

pub fn build_edit(cx: &mut App, params: &Params) -> Entity<CredentialsScreen> {
    let id = params.get("id").unwrap_or_default().to_string();
    build_with(cx, Opening::Edit(id))
}

/// What a handler answered the screen: where it went, or what it refused.
enum Outcome {
    /// It saved or deleted: the message it flashed, and whether it is an error.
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

fn outcome(browser: &crate::live::bridge::Browser, answer: Answer) -> Outcome {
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
    match (
        flashed.flashed_text("error"),
        flashed.flashed_text("success"),
    ) {
        (Some(error), _) => Outcome::Done(error, true),
        (None, Some(message)) => Outcome::Done(message, false),
        (None, None) => Outcome::Done("The OAuth client could not be saved".into(), true),
    }
}

/// Sends the form through `POST /credentials` or `PUT /credentials/{id}`.
fn save(viewer: &Viewer, form: &Form) -> Option<Outcome> {
    // The account of now saves, never the handshake's.
    let viewer = &viewer.current()?;
    let user = viewer.user()?.clone();
    if viewer.admin_team_now().is_none() {
        return Some(Outcome::Done(ADMIN_REQUIRED.into(), true));
    }
    let browser = viewer.browser();
    let mut input = Map::new();
    input.insert("name".into(), json!(form.name));
    input.insert("clientId".into(), json!(form.client_id));
    if !form.secret.is_empty() || form.editing.is_none() {
        input.insert("clientSecret".into(), json!(form.secret));
    }
    let state = State(viewer.state.clone());
    let page = viewer.page.clone();
    let response = viewer.block_on(async {
        match form.editing {
            None => {
                input.insert("provider".into(), json!("google"));
                crate::routes::credentials::store(
                    state,
                    page,
                    browser.session.clone(),
                    CurrentUser(user),
                    script_headers(),
                    Input(input),
                )
                .await
                .into_response()
            }
            Some(id) => crate::routes::credentials::update(
                state,
                page,
                browser.session.clone(),
                script_headers(),
                Path(id.to_string()),
                Input(input),
            )
            .await
            .into_response(),
        }
    });
    let answer = viewer.block_on(Answer::read(response));
    Some(outcome(&browser, answer))
}

/// Sends `DELETE /credentials/{id}`.
fn delete(viewer: &Viewer, id: i64) -> Option<Outcome> {
    if viewer.admin_team_now().is_none() {
        return Some(Outcome::Done(ADMIN_REQUIRED.into(), true));
    }
    let browser = viewer.browser();
    let response = viewer.block_on(async {
        crate::routes::credentials::destroy(
            State(viewer.state.clone()),
            viewer.page.clone(),
            browser.session.clone(),
            script_headers(),
            Path(id.to_string()),
        )
        .await
        .into_response()
    });
    let answer = viewer.block_on(Answer::read(response));
    Some(outcome(&browser, answer))
}

fn toast(cx: &mut App, message: String, error: bool) {
    if error {
        ui::show_toast(cx, ui::toast(message).tone(ui::Variant::Danger));
    } else {
        ui::show_toast(cx, ui::toast(message));
    }
}

impl CredentialsScreen {
    fn edit_form(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Form)) {
        if let Some(form) = self.form.as_mut() {
            change(form);
            cx.notify();
        }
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
            let done = cx.background(move || save(&viewer, &form)).await;
            match done {
                Some(Outcome::Refused(errors)) => {
                    cx.update_entity(&this, |screen, _| {
                        if let Some(form) = screen.form.as_mut() {
                            form.errors = errors;
                            form.saving = false;
                            form.secret.clear();
                        }
                    });
                }
                Some(Outcome::Done(message, error)) => cx.update(|cx| {
                    toast(cx, message, error);
                    cx.replace("/credentials");
                }),
                None => cx.update(|cx| {
                    toast(cx, "The OAuth client could not be saved".into(), true);
                }),
            }
        });
    }

    fn confirm_delete(&mut self, id: i64, name: String, cx: &mut Context<Self>) {
        let delete = cx.listener(move |this, _, cx| this.delete(id, cx));
        cx.show_alert(
            Alert::new(format!("Delete {name}?"))
                .message("MyMCPs forgets this client. It stays in your Google Cloud project.")
                .destructive("Delete", delete)
                .cancel("Cancel"),
        );
    }

    fn delete(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let done = cx
                .background(move || {
                    let done = delete(&viewer, id);
                    (done, read(&viewer).ok())
                })
                .await;
            cx.update(|cx| match &done.0 {
                Some(Outcome::Done(message, error)) => toast(cx, message.clone(), *error),
                _ => toast(cx, "The OAuth client could not be deleted".into(), true),
            });
            if let (_, Some(rows)) = done {
                cx.update_entity(&this, |screen, _| screen.rows = rows);
            }
        });
    }
}

fn used_by(row: &CredentialRow) -> prism::Text {
    match row.mcps.len() {
        0 => cell_text("—").text_color(color::text_tertiary()),
        count => cell_text(format!(
            "{count} {}",
            if count == 1 { "MCP" } else { "MCPs" }
        ))
        .tooltip(row.mcps.join(", "))
        .text_color(color::text_secondary()),
    }
}

fn table_row(
    row: &CredentialRow,
    editing: Option<i64>,
    cx: &mut Context<CredentialsScreen>,
) -> prism::TableRow {
    let id = row.id;
    let name = row.name.clone();
    let menu = Menu::new().item(
        MenuItem::new("Delete")
            .destructive()
            .on_select(cx.listener(move |this, _, cx| this.confirm_delete(id, name.clone(), cx))),
    );
    let current = editing == Some(id);
    prism::row()
        .key(id.to_string())
        .child(cell(
            div()
                .attr("data-credential", id.to_string())
                .flex_row()
                .items_center()
                .gap(12.)
                .w_full()
                .min_w(0.)
                .child(tile("lock"))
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
                        .child(
                            text(row.client_id.clone())
                                .w_full()
                                .text_size(12.)
                                .line_height(16.)
                                .font_mono()
                                .truncate()
                                .tooltip_when_truncated()
                                .text_color(color::text_tertiary()),
                        ),
                ),
        ))
        .child(cell(
            cell_text(provider_label(&row.provider).to_string())
                .text_color(color::text_secondary()),
        ))
        .child(cell(used_by(row)))
        .child(cell(
            div()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(2.)
                .child(
                    pill(
                        "Edit",
                        if current {
                            Look::Secondary
                        } else {
                            Look::Tertiary
                        },
                        None,
                    )
                    .accessibility_label(format!("Edit {}", row.name))
                    .link(format!("/credentials/{id}/edit"))
                    .on_click(cx.listener(move |_, _, cx| {
                        cx.replace(format!("/credentials/{id}/edit"));
                    })),
                )
                .child(
                    icon_button("ellipsis", format!("More actions for {}", row.name))
                        .attr("data-action", "more")
                        .on_click_menu(menu),
                ),
        ))
}

fn credentials_table(screen: &CredentialsScreen, cx: &mut Context<CredentialsScreen>) -> Div {
    let editing = screen.form.as_ref().and_then(|form| form.editing);
    let mut table = table()
        .w_full()
        .min_w(560.)
        .cell_padding(10., 8.)
        .separators()
        .separator_color(color::border_secondary())
        .column(table_heading("Name").min_width(200.))
        .column(table_heading("Provider").width(112.))
        .column(table_heading("Used by").width(112.))
        .column(table_heading("Actions").width(124.).align_end());
    for row in &screen.rows {
        table = table.row(table_row(row, editing, cx));
    }
    card().attr("data-section", "credentials").child(
        scroll_x().child(
            div()
                .attr("data-table", "credentials")
                .w_full()
                .child(table),
        ),
    )
}

/// The form beside the list (`.panel`): adds a credential or edits one.
fn form_panel(form: &Form, redirect_uri: Option<&str>, cx: &mut Context<CredentialsScreen>) -> Div {
    let editing = form.editing.is_some();
    let title = if editing {
        format!("Edit {}", form.saved_name)
    } else {
        "Add an OAuth client".to_owned()
    };
    let mut body = div().flex_col().gap(16.).p(20.).min_w(0.);
    for message in form.unshown() {
        body = body.child(banner(
            Tone::Critical,
            "This OAuth client could not be saved",
            Some(message.to_string()),
        ));
    }
    if form.used_by > 0 {
        body = body.child(banner(
            Tone::Warning,
            format!(
                "Used by {} {}",
                form.used_by,
                if form.used_by == 1 { "MCP" } else { "MCPs" }
            ),
            Some(
                "A new Client Secret applies to them at once. A new Client ID disconnects them: connect each one again."
                    .into(),
            ),
        ));
    }
    body = body.child(
        text(
            "In a Google Cloud project, set up the OAuth consent screen and create an OAuth client of the type Web application. Enable the API of each Google MCP in the same project: the Google Ads API, the Google Search Console API.",
        )
        .text_size(13.)
        .line_height(20.)
        .text_color(color::text_secondary()),
    );
    if let Some(uri) = redirect_uri {
        body = body.child(field(
            "redirectUri",
            "Authorized redirect URI",
            div()
                .attr("data-copy-field", "")
                .flex_row()
                .items_center()
                .gap(8.)
                .min_w(0.)
                .pl(12.)
                .pr(2.)
                .py(2.)
                .rounded(8.)
                .bg(color::surface_tertiary())
                .child(
                    text(uri.to_string())
                        .flex_1()
                        .min_w(0.)
                        .text_size(12.)
                        .line_height(16.)
                        .font_mono()
                        .text_color(color::text()),
                )
                .child(
                    icon_button("copy", "Copy authorized redirect URI")
                        .tooltip("Copy authorized redirect URI")
                        .copy_on_click(uri.to_string()),
                ),
            None,
            None,
        ));
    }
    body = body
        .child(field(
            "name",
            "Name",
            input_box(form.error("name").is_some())
                .attr("data-testid", "credential-name")
                .placeholder("Google Cloud")
                .accessibility_label("Name")
                .value(form.name.clone())
                .on_input(cx.listener(|this, e: &InputEvent, cx| {
                    let value = e.value.clone();
                    this.edit_form(cx, |form| form.name = value);
                }))
                .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
            form.error("name"),
            Some("What the form of an MCP lists it as."),
        ))
        .child(field(
            "clientId",
            "Client ID",
            input_box(form.error("clientId").is_some())
                .attr("data-testid", "credential-client-id")
                .placeholder("1234567890-abc123.apps.googleusercontent.com")
                .accessibility_label("Client ID")
                .capitalize(prism::Capitalize::None)
                .value(form.client_id.clone())
                .on_input(cx.listener(|this, e: &InputEvent, cx| {
                    let value = e.value.clone();
                    this.edit_form(cx, |form| form.client_id = value);
                }))
                .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
            form.error("clientId"),
            None,
        ))
        .child(field(
            "clientSecret",
            if editing {
                "Client Secret (leave blank to keep)"
            } else {
                "Client Secret"
            },
            div()
                .flex_row()
                .items_center()
                .gap(4.)
                .min_w(0.)
                .child(
                    input_box(form.error("clientSecret").is_some())
                        .attr("data-testid", "credential-client-secret")
                        .accessibility_label("Client Secret")
                        .secure(!form.show_secret)
                        .capitalize(prism::Capitalize::None)
                        .value(form.secret.clone())
                        .flex_1()
                        .on_input(cx.listener(|this, e: &InputEvent, cx| {
                            let value = e.value.clone();
                            this.edit_form(cx, |form| form.secret = value);
                        }))
                        .on_submit(cx.listener(|this, _, cx| this.submit(cx))),
                )
                .child(
                    icon_button(
                        if form.show_secret { "eye-off" } else { "eye" },
                        if form.show_secret {
                            "Hide client secret"
                        } else {
                            "Show client secret"
                        },
                    )
                    .on_click(cx.listener(|this, _, cx| {
                        this.edit_form(cx, |form| form.show_secret = !form.show_secret);
                    })),
                ),
            form.error("clientSecret"),
            Some("Encrypted at rest and only sent to Google."),
        ));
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
                .on_click(cx.listener(|_, _, cx| cx.replace("/credentials"))),
        )
        .child(
            pill(
                if form.saving {
                    "Saving…"
                } else if editing {
                    "Save"
                } else {
                    "Add OAuth client"
                },
                Look::Primary,
                None,
            )
            .attr("data-action", "save")
            .accessibility_disabled(form.saving)
            .on_click(cx.listener(|this, _, cx| this.submit(cx))),
        );
    card()
        .attr("data-section", "credential-form")
        .attr(
            "data-editing",
            form.editing.map_or("new".to_string(), |id| id.to_string()),
        )
        .child(
            card_header(
                title,
                Some("A Google Cloud OAuth client your Google MCPs share".into()),
            )
            .child(
                icon_button("x", "Close")
                    .attr("data-action", "close")
                    .on_click(cx.listener(|_, _, cx| cx.replace("/credentials"))),
            ),
        )
        .child(body)
        .child(footer)
}

impl Render for CredentialsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Credentials").child(text("Sign in to see this page"));
        };
        let title = match &self.form {
            Some(form) if form.editing.is_some() => "Edit OAuth client",
            Some(_) => "Add OAuth client",
            None => "Credentials",
        };
        let mut header = page_header(
            "Credentials",
            "OAuth clients your MCPs sign in with, saved once for the team.",
        );
        let denied = self.error.as_deref() == Some(ADMIN_REQUIRED);
        if !denied && self.form.as_ref().is_none_or(|form| form.editing.is_some()) {
            header = header.child(
                pill("Add OAuth client", Look::Primary, Some("plus"))
                    .attr("data-action", "add-credential")
                    .link("/credentials/new")
                    .on_click(cx.listener(|_, _, cx| cx.replace("/credentials/new"))),
            );
        }
        let mut content = div().flex_col().gap(24.).child(header);
        if let Some(error) = &self.error {
            content = content.child(banner(Tone::Critical, error.clone(), None));
        }
        if denied {
            return app_screen(&viewer, "/credentials", title, content, cx);
        }
        let list = if self.rows.is_empty() {
            card().attr("data-section", "credentials").child(
                empty_state(
                    "lock",
                    "No OAuth clients yet",
                    "Add a Google Cloud OAuth client once, then choose it for Google Ads, Google Search Console, and any other Google MCP.",
                )
                .when(self.form.is_none(), |empty| {
                    empty.child(
                        pill("Add OAuth client", Look::Secondary, Some("plus"))
                            .link("/credentials/new")
                            .on_click(cx.listener(|_, _, cx| cx.replace("/credentials/new"))),
                    )
                }),
            )
        } else {
            credentials_table(self, cx)
        };
        content = content.child(match self.form.clone() {
            // The list and the form side by side; the form keeps its width.
            // A narrow window has room for one column: the form comes first.
            Some(form) => div()
                .grid()
                .cols(1)
                .at_width(MOBILE_WIDTH, |s| {
                    s.grid_cols([
                        prism::minmax(0., prism::fr(1.)),
                        prism::GridTrack::from(400.),
                    ])
                })
                .items_start()
                .gap(16.)
                .child(list)
                .child(
                    form_panel(&form, self.redirect_uri.as_deref(), cx)
                        .order(-1)
                        .at_width(MOBILE_WIDTH, |s| s.order(0)),
                ),
            None => list,
        });
        app_screen(&viewer, "/credentials", title, content, cx)
    }
}
