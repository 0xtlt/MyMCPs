//! `/mcps/new` and `/mcps/{id}/edit`: the gallery of templates an MCP
//! starts from, and the form that adds or edits one. Choosing a template
//! opens its form on the same screen (`/mcps/new?template=…`), and the
//! list behind it keeps its search and filters.
//!
//! What the form sends goes through the handlers of its routes, as the
//! form posts of the page did: `POST /mcps`, `PUT` and `DELETE
//! /mcps/{id}`, `POST /mcps/{id}/probe` and `/update`. The viewer is read
//! again, and must administer the team, when the screen is built and when
//! anything is sent: a socket can outlive a sign-out or a change of role.
//!
//! No saved secret reaches the screen: an MCP is drawn from its
//! [`McpView`], which only says whether a token, a header value, a client
//! secret or a password is saved. What the person types stays theirs.

use std::cell::RefCell;
use std::collections::HashSet;

use axum::extract::{OriginalUri, Path, State};
use axum::response::IntoResponse;
use http::{HeaderMap, HeaderValue};
use mymcps_core::models::{
    DEFAULT_TOOL_TIMEOUT_SECONDS, InstanceSetting, McpAuthType, McpTransport,
};
use prism::prelude::*;
use prism::ui;
use prism::{ClickEvent, Div, Handler, InputEvent, Params};
use serde_json::{Map, Value, json};

use crate::auth::{CurrentTeam, CurrentUser};
use crate::input::{Input, normalize_body};
use crate::live::bridge::{Answer, Viewer};
use crate::live::chrome::{
    Look, MOBILE_WIDTH, Tone, app_screen, badge, banner, card, color, empty_state, icon,
    icon_button, link_to, mcp_status_badge, page_header, pill, plain_badge, switch, tile,
};
use crate::live::flashes;
use crate::live::kit::{self, Need, Refusal};
use crate::live::mcps_builtin;
use crate::mcp_templates::{MCP_TEMPLATES, McpTemplate, TemplateCategory, find_template};
use crate::mcp_view::{
    CredentialChoice, EnvRow, FormValues, MAX_ENVIRONMENT_VARIABLES, McpView, PublicApp,
    TailnetChoice, builtin_provider_name, builtin_setup_guide, href, keeps_saved_credentials,
};
use crate::routes::credentials::provider_label;
use crate::routes::mcps::{credential_choices, find_mcp, tailnet_choices};
use crate::session::Session;
use crate::validators::mcp::McpListQuery;

const ADMIN_REQUIRED: &str = "Admin access required";
const NOT_FOUND: &str = "MCP not found";

/// What a test of the connection or an update says, and the MCP after it.
type Acted = (Option<Result<String, String>>, Option<McpView>);

/// The tab the gallery opens on.
const POPULAR: &str = "popular";

/// What the screen shows.
#[derive(Clone)]
enum Mode {
    /// The templates to start from.
    Gallery,
    /// The form that adds an MCP, from a template or from nothing.
    Create(Option<&'static McpTemplate>),
    /// The form of a saved MCP.
    Edit(Box<McpView>),
}

/// What the form holds beyond its values: what was refused, and the state
/// of its controls.
#[derive(Clone, Default)]
pub(crate) struct Form {
    pub values: FormValues,
    /// The Client Secret typed for this save. Never filled in again after
    /// a refusal: it is typed once more.
    pub oauth_client_secret: String,
    pub show_client_secret: bool,
    /// The custom OAuth client of an HTTP MCP, opened by its button.
    pub custom_oauth_open: bool,
    /// The address a provider that only redirects to a loopback address
    /// ended on, pasted to finish connecting.
    pub callback: String,
    pub callback_invalid: bool,
    /// The paste box of a re-authorization, shown once it started.
    pub reauthorizing: bool,
    pub errors: Vec<(String, String)>,
    pub message: Option<String>,
    pub saving: bool,
    /// A test of the connection or an update is running.
    pub acting: bool,
}

/// The errors of a form while it is drawn: each control takes the one of
/// its field, and what no control took is said above the form.
pub(crate) struct Errors<'a> {
    errors: &'a [(String, String)],
    shown: RefCell<HashSet<String>>,
}

impl<'a> Errors<'a> {
    fn new(errors: &'a [(String, String)]) -> Self {
        Self {
            errors,
            shown: RefCell::default(),
        }
    }

    /// The message of a field, for the control that shows it.
    pub fn take(&self, field: &str) -> Option<String> {
        let message = self
            .errors
            .iter()
            .find(|(name, _)| name == field)
            .map(|(_, message)| message.clone())?;
        self.shown.borrow_mut().insert(field.to_string());
        Some(message)
    }

    /// Whether a field was refused, for what does not show its message.
    pub fn refuses(&self, field: &str) -> bool {
        self.errors.iter().any(|(name, _)| name == field)
    }

    fn unshown(&self) -> Vec<(String, String)> {
        let shown = self.shown.borrow();
        self.errors
            .iter()
            .filter(|(field, _)| !shown.contains(field))
            .cloned()
            .collect()
    }
}

pub struct McpFormScreen {
    viewer: Option<Viewer>,
    error: Option<String>,
    /// The list behind the screen, which its links keep.
    query: McpListQuery,
    npm_enabled: bool,
    tailnets: Vec<TailnetChoice>,
    credentials: Vec<CredentialChoice>,
    public_app: Option<PublicApp>,
    mode: Mode,
    search: String,
    tab: String,
    form: Form,
}

/// What the screen reads of the team.
struct Team {
    tailnets: Vec<TailnetChoice>,
    credentials: Vec<CredentialChoice>,
    npm_enabled: bool,
}

fn read_team(viewer: &Viewer, team_id: i64) -> Result<Team, String> {
    viewer
        .block_on(async {
            let db = &viewer.state.core.db;
            Ok::<_, sqlx::Error>(Team {
                tailnets: tailnet_choices(db, team_id).await?,
                credentials: credential_choices(db, team_id).await?,
                npm_enabled: InstanceSetting::npm_enabled(&**db).await?,
            })
        })
        .map_err(|error| error.to_string())
}

/// The saved MCP `id` of the team, as the pages show it.
fn read_mcp(
    viewer: &Viewer,
    team: &mymcps_core::models::Membership,
    id: &str,
    tailnets: &[TailnetChoice],
) -> Option<McpView> {
    let mcp = viewer
        .block_on(find_mcp(&viewer.state, &CurrentTeam(team.clone()), id))
        .ok()
        .flatten()?;
    let tool_count = viewer.state.known_tool_counts().get(&mcp.id).copied();
    Some(McpView::of(&viewer.state.upstream, &mcp, tool_count).through(tailnets))
}

/// What opens the screen.
enum Opening {
    New,
    Edit(String),
}

fn query_of(params: &Params) -> McpListQuery {
    let mut input = Map::new();
    for (name, value) in params.query_pairs() {
        input.insert(name.clone(), Value::String(value.clone()));
    }
    McpListQuery::read(&input)
}

fn build_with(cx: &mut App, params: &Params, opening: Opening) -> Entity<McpFormScreen> {
    let query = query_of(params);
    let viewer = kit::admit(cx, Need::SignedIn);
    let mut screen = McpFormScreen {
        viewer: viewer.clone(),
        error: None,
        query: query.clone(),
        npm_enabled: true,
        tailnets: Vec::new(),
        credentials: Vec::new(),
        public_app: None,
        mode: Mode::Gallery,
        search: String::new(),
        tab: POPULAR.into(),
        form: Form::default(),
    };
    let Some(viewer) = viewer else {
        return cx.new_entity(move |_| screen);
    };
    screen.public_app = PublicApp::of(&viewer.state.core.config);
    // Only those who administer the team see its forms, or anything of it.
    let Some(team) = viewer.admin_team_now() else {
        screen.error = Some(ADMIN_REQUIRED.into());
        return cx.new_entity(move |_| screen);
    };
    match read_team(&viewer, team.team.id) {
        Ok(read) => {
            screen.tailnets = read.tailnets;
            screen.credentials = read.credentials;
            screen.npm_enabled = read.npm_enabled;
        }
        Err(error) => {
            screen.error = Some(error);
            return cx.new_entity(move |_| screen);
        }
    }
    let mut last_error_shown = None;
    match opening {
        Opening::New => {
            let template = match query.template.as_deref() {
                Some("custom") => Some(None),
                Some(id) => find_template(id)
                    .filter(|template| !template.is_npm() || screen.npm_enabled)
                    .map(Some),
                None => None,
            };
            if let Some(template) = template {
                screen.open_form(template);
            }
        }
        Opening::Edit(id) => match read_mcp(&viewer, &team, &id, &screen.tailnets) {
            Some(mcp) => {
                if shows_last_error(&mcp) {
                    last_error_shown = mcp.last_error.clone();
                }
                screen.form = Form {
                    values: FormValues::from_mcp(&mcp),
                    ..Form::default()
                };
                screen.mode = Mode::Edit(Box::new(mcp));
            }
            None => screen.error = Some(NOT_FOUND.into()),
        },
    }
    // What the form already says is not said again in a toast.
    let (success, error) = flashes(cx);
    if let Some(message) = error.filter(|error| Some(error) != last_error_shown.as_ref()) {
        kit::toast_error(cx, message);
    }
    if let Some(message) = success {
        ui::show_toast(cx, ui::toast(message));
    }
    cx.new_entity(move |_| screen)
}

/// `/mcps/new`: the gallery, or the form of `?template=` (`custom` for a
/// blank one).
pub fn build_new(cx: &mut App, params: &Params) -> Entity<McpFormScreen> {
    build_with(cx, params, Opening::New)
}

/// `/mcps/{id}/edit`: the form of a saved MCP.
pub fn build_edit(cx: &mut App, params: &Params) -> Entity<McpFormScreen> {
    let id = params.get("id").unwrap_or_default().to_string();
    build_with(cx, params, Opening::Edit(id))
}

/// Whether the form of a saved MCP opens on the reason its last
/// connection failed.
fn shows_last_error(mcp: &McpView) -> bool {
    !mcp.oauth_required && !mcp.awaits_write_authorization() && last_error(mcp).is_some()
}

fn last_error(mcp: &McpView) -> Option<&str> {
    mcp.last_error.as_deref().filter(|error| !error.is_empty())
}

/// The headers of a request of the page script: refusals come back as JSON.
fn script_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("x-requested-with", HeaderValue::from_static("fetch"));
    headers
}

/// The OAuth client a built-in MCP whose provider shares them signs in
/// with: one of the team's, or `new`. Empty means the first one.
pub(crate) fn chosen_credential(values: &FormValues, credentials: &[CredentialChoice]) -> String {
    if values.oauth_credential_id.is_empty() {
        credentials
            .first()
            .map_or_else(|| "new".to_string(), |credential| credential.id.to_string())
    } else {
        values.oauth_credential_id.clone()
    }
}

/// Whether the custom OAuth client of a saved HTTP MCP applies to it, and
/// whether it shows open.
fn oauth_client_section(mcp: &McpView, form: &Form, errors: &Errors) -> (bool, bool) {
    let refused = [
        "httpCredentialId",
        "oauthClientId",
        "oauthClientSecret",
        "oauthScopes",
    ]
    .iter()
    .any(|field| errors.refuses(field));
    let linked = mcp.provider_credential_id.is_some();
    let custom =
        linked || mcp.oauth_client_id.is_some() || mcp.oauth_requested_scopes.is_some() || refused;
    let applies = (mcp.offers_oauth || mcp.oauth_required || mcp.has_oauth_access_token || custom)
        && !mcp.oauth_pasted_callback;
    let values = &form.values;
    let shown =
        applies && values.transport == McpTransport::Http && values.auth_type == McpAuthType::Auto;
    let open = custom
        || form.custom_oauth_open
        || !values.http_credential_id.is_empty()
        || !values.oauth_client_id.is_empty()
        || !values.oauth_scopes.is_empty();
    (shown, open)
}

impl McpFormScreen {
    fn template(&self) -> Option<&'static McpTemplate> {
        match &self.mode {
            Mode::Create(template) => *template,
            _ => None,
        }
    }

    fn editing(&self) -> Option<&McpView> {
        match &self.mode {
            Mode::Edit(mcp) => Some(mcp),
            _ => None,
        }
    }

    /// Opens the form of a template, or a blank one.
    fn open_form(&mut self, template: Option<&'static McpTemplate>) {
        self.form = Form {
            values: template.map(FormValues::from_template).unwrap_or_default(),
            ..Form::default()
        };
        self.mode = Mode::Create(template);
    }

    /// The address of the screen: the list behind it, and the template.
    fn follow(&self, cx: &mut Context<Self>) {
        let template = match &self.mode {
            Mode::Create(Some(template)) => Some(template.id),
            Mode::Create(None) => Some("custom"),
            _ => None,
        };
        let path = href(
            "/mcps/new",
            &self.query,
            &template
                .map(|id| ("template", id))
                .into_iter()
                .collect::<Vec<_>>(),
        );
        let query = path.split_once('?').map(|(_, query)| query).unwrap_or("");
        let pairs: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        cx.replace_query(
            pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
    }

    fn choose_template(&mut self, template: Option<&'static McpTemplate>, cx: &mut Context<Self>) {
        self.open_form(template);
        self.follow(cx);
        cx.notify();
    }

    fn back_to_gallery(&mut self, cx: &mut Context<Self>) {
        self.mode = Mode::Gallery;
        self.form = Form::default();
        self.follow(cx);
        cx.notify();
    }

    pub(crate) fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Form)) {
        change(&mut self.form);
        cx.notify();
    }

    /// A handler that writes what is typed into the form.
    pub(crate) fn bind(
        cx: &mut Context<Self>,
        set: impl Fn(&mut Form, String) + 'static,
    ) -> Handler<InputEvent> {
        cx.listener(move |this: &mut Self, e: &InputEvent, cx| {
            set(&mut this.form, e.value.clone());
            cx.notify();
        })
    }

    /// What the form sends, as its fields would post it: only the fields
    /// the form shows, as the page script sent them.
    fn input(&self) -> Map<String, Value> {
        let form = &self.form;
        let values = &form.values;
        let mut input = Map::new();
        let mut put = |name: &str, value: Value| {
            input.insert(name.to_string(), value);
        };
        let text = |value: &str| Value::String(value.to_string());
        put("name", text(&values.name));
        put("description", text(&values.description));
        put("enabled", Value::Bool(values.enabled));
        if let Some(template) = self.template() {
            put("template", text(template.id));
        }
        match values.transport {
            McpTransport::Builtin => {
                put("transport", text("builtin"));
                put("builtinKey", text(&values.builtin_key));
                put("authType", text("auto"));
                match builtin_setup_guide(Some(&values.builtin_key)).map(|guide| &guide.sign_in) {
                    Some(crate::mcp_view::SignIn::Oauth(oauth)) => {
                        if oauth.shares_credentials {
                            let chosen = chosen_credential(values, &self.credentials);
                            put("oauthCredentialId", text(&chosen));
                            if chosen == "new" {
                                put("credentialName", text(&values.credential_name));
                                put("oauthClientId", text(&values.oauth_client_id));
                                put("oauthClientSecret", text(&form.oauth_client_secret));
                            }
                        } else {
                            put("oauthClientId", text(&values.oauth_client_id));
                            put("oauthClientSecret", text(&form.oauth_client_secret));
                        }
                        if !oauth.settings.is_empty() {
                            let settings: Map<String, Value> = oauth
                                .settings
                                .iter()
                                .map(|setting| {
                                    (
                                        setting.key.to_string(),
                                        text(
                                            values
                                                .builtin_settings
                                                .get(setting.key)
                                                .map_or("", String::as_str),
                                        ),
                                    )
                                })
                                .collect();
                            put("builtinSettings", Value::Object(settings));
                        }
                        put(
                            "builtinWriteEnabled",
                            Value::Bool(values.builtin_write_enabled),
                        );
                    }
                    Some(crate::mcp_view::SignIn::Password(_)) => {
                        put("builtinUsername", text(&values.builtin_username));
                        put("builtinPassword", text(&values.builtin_password));
                        put("builtinAliases", text(&values.builtin_aliases));
                        put(
                            "builtinPermissions",
                            Value::Array(
                                values
                                    .builtin_permissions
                                    .iter()
                                    .map(|permission| text(permission))
                                    .collect(),
                            ),
                        );
                    }
                    None => {}
                }
            }
            transport => {
                put("transport", text(transport.as_str()));
                if transport == McpTransport::Http {
                    put("httpUrl", text(&values.http_url));
                    if !self.tailnets.is_empty() {
                        put("tailnetId", text(&values.tailnet_id));
                    }
                } else {
                    put("npmPackage", text(&values.npm_package));
                    put("npmVersion", text(&values.npm_version));
                    put("npmArgs", text(&values.npm_args));
                    put(
                        "npmEnv",
                        Value::Array(
                            values
                                .npm_env
                                .iter()
                                .map(|row| json!({ "name": row.name, "value": row.value }))
                                .collect(),
                        ),
                    );
                }
                put("toolTimeoutSeconds", text(&values.tool_timeout_seconds));
                put("authType", text(values.auth_type.as_str()));
                match values.auth_type {
                    McpAuthType::Bearer => put("authBearer", text(&values.auth_bearer)),
                    McpAuthType::Header => {
                        put("authHeaderName", text(&values.auth_header_name));
                        put("authHeaderValue", text(&values.auth_header_value));
                    }
                    _ => {}
                }
                if let Some(mcp) = self.editing() {
                    let errors = Errors::new(&form.errors);
                    let (shown, open) = oauth_client_section(mcp, form, &errors);
                    if shown && open {
                        let manual =
                            self.credentials.is_empty() || values.http_credential_id.is_empty();
                        if !self.credentials.is_empty() {
                            put("httpCredentialId", text(&values.http_credential_id));
                        }
                        if manual {
                            put("oauthClientId", text(&values.oauth_client_id));
                            put("oauthClientSecret", text(&form.oauth_client_secret));
                        }
                        put("oauthScopes", text(&values.oauth_scopes));
                    }
                }
            }
        }
        let mut body = Value::Object(input);
        normalize_body(&mut body);
        match body {
            Value::Object(input) => input,
            _ => Map::new(),
        }
    }

    /// Sends the form through `POST /mcps` or `PUT /mcps/{id}`.
    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.form.saving {
            return;
        }
        let input = self.input();
        let editing = self.editing().map(|mcp| mcp.id);
        let list = href("/mcps", &self.query, &[]);
        self.form.saving = true;
        self.form.message = None;
        cx.notify();
        kit::submit(
            cx,
            viewer,
            move |viewer, browser| async move {
                // The viewer of now, who must still administer the team.
                if viewer.admin_team().is_none() {
                    browser.session.flash("error", ADMIN_REQUIRED);
                    return crate::redirect::redirect_to("/");
                }
                let Some(user) = viewer.user().cloned() else {
                    return kit::signed_out();
                };
                let state = State(viewer.state.clone());
                let uri = OriginalUri(list.parse().unwrap_or_default());
                match editing {
                    None => crate::routes::mcps::store(
                        state,
                        viewer.page.clone(),
                        browser.session.clone(),
                        CurrentUser(user),
                        uri,
                        script_headers(),
                        Input(input),
                    )
                    .await
                    .into_response(),
                    Some(id) => crate::routes::mcps::update(
                        state,
                        viewer.page.clone(),
                        browser.session.clone(),
                        uri,
                        script_headers(),
                        Path(id.to_string()),
                        Input(input),
                    )
                    .await
                    .into_response(),
                }
            },
            |screen: &mut Self, refusal: Refusal| {
                screen.form.saving = false;
                screen.form.oauth_client_secret.clear();
                screen.form.errors = refusal.form.errors().to_vec();
                screen.form.message = refusal.message;
            },
        );
    }

    /// Tests the connection of the saved MCP, or updates its npm package,
    /// through the handler of its route, then reads it again.
    fn act(&mut self, update: bool, cx: &mut Context<Self>) {
        let (Some(viewer), Some(mcp)) = (self.viewer.clone(), self.editing().cloned()) else {
            return;
        };
        if self.form.acting {
            return;
        }
        self.form.acting = true;
        ui::show_toast(
            cx,
            ui::toast(if update {
                format!("Updating {}…", mcp.name)
            } else {
                format!("Testing {}…", mcp.name)
            }),
        );
        cx.notify();
        let id = mcp.id;
        let tailnets = self.tailnets.clone();
        let here = format!("/mcps/{id}/edit");
        cx.spawn(async move |this, cx| {
            let done = cx
                .background(move || -> Option<Acted> {
                    let viewer = viewer.current()?;
                    let Some(team) = viewer.admin_team_now() else {
                        return Some((Some(Err(ADMIN_REQUIRED.into())), None));
                    };
                    let browser = viewer.browser();
                    let mut input = Map::new();
                    input.insert("from".into(), json!("list"));
                    let path = if update {
                        format!("/mcps/{id}/update")
                    } else {
                        format!("/mcps/{id}/probe")
                    };
                    let args = (
                        State(viewer.state.clone()),
                        browser.session.clone(),
                        CurrentTeam(team.clone()),
                        OriginalUri(path.parse().unwrap_or_default()),
                        script_headers(),
                        Path(id.to_string()),
                        Input(input),
                    );
                    viewer.block_on(async {
                        let (state, session, team, uri, headers, path, input) = args;
                        if update {
                            crate::routes::mcps::update_npm(
                                state, session, team, uri, headers, path, input,
                            )
                            .await
                            .into_response()
                        } else {
                            crate::routes::mcps::probe(
                                state, session, team, uri, headers, path, input,
                            )
                            .await
                            .into_response()
                        }
                    });
                    let flashed = Session::from_values(browser.session.snapshot());
                    let outcome = flashed
                        .flashed_text("error")
                        .map(Err)
                        .or_else(|| flashed.flashed_text("success").map(Ok));
                    Some((
                        outcome,
                        read_mcp(&viewer, &team, &id.to_string(), &tailnets),
                    ))
                })
                .await;
            let Some((outcome, mcp)) = done else {
                kit::reload(&cx, here);
                return;
            };
            cx.update(|cx| match outcome {
                Some(Ok(message)) => ui::show_toast(cx, ui::toast(message)),
                Some(Err(message)) => kit::toast_error(cx, message),
                None => {}
            });
            cx.update_entity(&this, |screen, cx| {
                screen.form.acting = false;
                if let Some(mcp) = mcp {
                    screen.mode = Mode::Edit(Box::new(mcp));
                }
                cx.notify();
            });
        });
    }

    fn confirm_delete(&mut self, cx: &mut Context<Self>) {
        let Some(mcp) = self.editing() else {
            return;
        };
        let delete = cx.listener(|this, _, cx| this.delete(cx));
        cx.show_alert(
            Alert::new(format!("Delete {}?", mcp.name))
                .message("This cannot be undone.")
                .destructive("Delete", delete)
                .cancel("Cancel"),
        );
    }

    /// Deletes the saved MCP through `DELETE /mcps/{id}`, then goes back
    /// to the list.
    fn delete(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Some(id)) = (self.viewer.clone(), self.editing().map(|mcp| mcp.id))
        else {
            return;
        };
        let list = href("/mcps", &self.query, &[]);
        let here = format!("/mcps/{id}/edit");
        cx.spawn(async move |_, cx| {
            let done = cx
                .background(move || -> Option<Result<String, String>> {
                    let viewer = viewer.current()?;
                    let Some(team) = viewer.admin_team_now() else {
                        return Some(Err(ADMIN_REQUIRED.into()));
                    };
                    let browser = viewer.browser();
                    let response = viewer.block_on(async {
                        crate::routes::mcps::destroy(
                            State(viewer.state.clone()),
                            browser.session.clone(),
                            CurrentTeam(team),
                            OriginalUri(format!("/mcps/{id}").parse().unwrap_or_default()),
                            script_headers(),
                            Path(id.to_string()),
                        )
                        .await
                        .into_response()
                    });
                    viewer.block_on(Answer::read(response));
                    let flashed = Session::from_values(browser.session.snapshot());
                    Some(
                        flashed.flashed_text("error").map(Err).unwrap_or_else(|| {
                            Ok(flashed.flashed_text("success").unwrap_or_default())
                        }),
                    )
                })
                .await;
            match done {
                None => kit::reload(&cx, here),
                Some(Err(message)) => cx.update(|cx| kit::toast_error(cx, message)),
                Some(Ok(message)) => cx.update(|cx| {
                    ui::show_toast(cx, ui::toast(message));
                    cx.replace(list);
                }),
            }
        });
    }

    /// Opens the provider of an MCP that only redirects to a loopback
    /// address in another tab, so that this screen stays open to receive
    /// the pasted callback.
    fn connect(&mut self, reveals: bool, cx: &mut Context<Self>) {
        let Some(mcp) = self.editing() else {
            return;
        };
        let start = format!("/mcps/{}/oauth/start", mcp.id);
        cx.open_url_in(start, prism::request::UrlTarget::NewTab);
        if reveals {
            self.form.reauthorizing = true;
            cx.notify();
        }
    }

    /// Finishes OAuth with the address the provider's tab ended on: its
    /// answer goes to the callback of the instance.
    fn finish_connecting(&mut self, cx: &mut Context<Self>) {
        let pasted = self.form.callback.trim().to_string();
        let answer = url::Url::parse(&pasted).ok().and_then(|url| {
            let has = |name: &str| url.query_pairs().any(|(key, _)| key == name);
            (has("error") || (has("code") && has("state")))
                .then(|| url.query().unwrap_or_default().to_string())
        });
        match answer {
            Some(query) => cx.open_url(format!("/mcps/oauth/callback?{query}")),
            None => {
                self.form.callback_invalid = true;
                cx.notify();
            }
        }
    }
}

// --- What the screens of the form are made of -----------------------------------

/// A text box for an identifier (a URL, a package, a header name): written
/// as code, typed as it is.
pub(crate) fn code_box(value: &str, invalid: bool) -> prism::TextInput {
    kit::text_box(value, invalid)
        .font_mono()
        .text_size(13.)
        .capitalize(prism::Capitalize::None)
        .autocorrect(false)
}

/// A text field of the form: its label (with "Optional"), its control,
/// its error and its help.
pub(crate) fn text_field(
    name: &str,
    label: &str,
    optional: bool,
    control: prism::TextInput,
    error: Option<String>,
    help: Option<String>,
) -> Div {
    kit::field(
        label,
        optional,
        control
            .accessibility_label(label.to_string())
            .attr("autocomplete", "off"),
        error.as_deref(),
        help.as_deref(),
    )
    .attr("data-field", name)
}

/// A secret field with the button that shows what is typed.
pub(crate) fn secret_box(
    value: &str,
    invalid: bool,
    shown: bool,
    label: &str,
    on_input: Handler<InputEvent>,
    toggle: Handler<ClickEvent>,
) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(4.)
        .min_w(0.)
        .child(
            code_box(value, invalid)
                .secure(!shown)
                .attr("autocomplete", "off")
                .accessibility_label(label.to_string())
                .flex_1()
                .on_input(on_input),
        )
        .child(
            icon_button(
                if shown { "eye-off" } else { "eye" },
                if shown {
                    format!("Hide {}", label.to_lowercase())
                } else {
                    format!("Show {}", label.to_lowercase())
                },
            )
            .on_click(toggle),
        )
}

/// Two fields side by side, each taking half; one under the other in a
/// narrow window (`.grid--2`).
pub(crate) fn pair(left: Div, right: Div) -> Div {
    div()
        .grid()
        .cols(1)
        .at_width(MOBILE_WIDTH, |s| s.cols(2))
        .items_start()
        .gap(16.)
        .child(left)
        .child(right)
}

/// A group of fields under a title (`fieldset` and its `legend`).
pub(crate) fn group(name: &str, title: &str, help: Option<&str>) -> Div {
    div()
        .attr("data-fieldset", name)
        .flex_col()
        .gap(10.)
        .min_w(0.)
        .child(
            text(title.to_string())
                .text_size(13.)
                .line_height(20.)
                .medium()
                .text_color(color::text()),
        )
        .when_some(help.map(str::to_string), |group, help| {
            group.child(
                text(help)
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_secondary()),
            )
        })
}

/// One choice of a set of cards (`.option-card`): its radio, a title and
/// what it means.
pub(crate) fn option_card(
    choice: &str,
    title: &str,
    description: &str,
    selected: bool,
    on_click: Handler<ClickEvent>,
) -> Div {
    div()
        .attr("data-choice", choice)
        .attr("data-chosen", if selected { "true" } else { "false" })
        .flex_row()
        .items_start()
        .gap(10.)
        .min_w(0.)
        .p(12.)
        .rounded(12.)
        .border(1.)
        .border_color(if selected {
            color::brand()
        } else {
            color::border_control()
        })
        .bg(if selected {
            color::chip_active()
        } else {
            color::surface()
        })
        .cursor(prism::Cursor::Pointer)
        .hover(|s| s.border_color(color::border_focus()))
        .accessibility_role(prism::Role::Radio)
        .accessibility_label(title.to_string())
        .accessibility_checked(selected)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .mt(2.)
                .size(16.)
                .rounded(999.)
                .border(if selected { 5. } else { 1. })
                .border_color(if selected {
                    color::brand()
                } else {
                    color::border_control()
                })
                .bg(color::surface())
                .accessibility_hidden(),
        )
        .child(
            div()
                .flex_col()
                .gap(2.)
                .flex_1()
                .min_w(0.)
                .accessibility_hidden()
                .child(
                    text(title.to_string())
                        .text_size(13.)
                        .line_height(20.)
                        .medium()
                        .text_color(color::text()),
                )
                .child(
                    text(description.to_string())
                        .text_size(12.)
                        .line_height(16.)
                        .text_color(color::text_secondary()),
                ),
        )
        .on_click(on_click)
}

/// A row of option cards, each taking an equal share; one under the other
/// in a narrow window, where two of them do not fit (`.option-cards`).
pub(crate) fn option_cards(cards: Vec<Div>) -> Div {
    let columns = u16::try_from(cards.len()).unwrap_or(u16::MAX);
    let mut row = div()
        .accessibility_role(prism::Role::RadioGroup)
        .grid()
        .cols(1)
        .at_width(MOBILE_WIDTH, move |s| s.cols(columns))
        .gap(8.);
    for card in cards {
        row = row.child(card);
    }
    row
}

/// A control that opens a menu of choices, as a select does: what is
/// chosen, and a chevron.
pub(crate) fn select_box(label: &str, chosen: String, invalid: bool, menu: Menu) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(8.)
        .min_w(0.)
        .h(36.)
        .px(12.)
        .rounded(8.)
        .border(1.)
        .border_color(if invalid {
            color::critical()
        } else {
            color::border_control()
        })
        .bg(color::input())
        .cursor(prism::Cursor::Pointer)
        .hover(|s| s.border_color(color::border_focus()))
        .accessibility_role(prism::Role::Button)
        .accessibility_label(format!("{label}: {chosen}"))
        .child(
            text(chosen)
                .flex_1()
                .min_w(0.)
                .text_size(14.)
                .truncate()
                .text_color(color::text())
                .accessibility_hidden(),
        )
        .child(icon("chevron-down", 16.).text_color(color::icon_secondary()))
        .on_click_menu(menu)
}

/// A row that a switch turns on (`.choice`): the switch says nothing, the
/// row says what it does.
pub(crate) fn switch_row(
    name: &str,
    title: &str,
    description: &str,
    on: bool,
    on_click: Handler<ClickEvent>,
) -> Div {
    kit::setting_row(title, description, switch(title.to_string(), on, on_click))
        .attr("data-switch-row", name)
}

/// A value to enter on the provider's site, with a button that copies it.
pub(crate) fn copy_field(label: &str, value: &str, copy_label: &str) -> Div {
    kit::field(
        label,
        false,
        div()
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
                text(value.to_string())
                    .flex_1()
                    .min_w(0.)
                    .text_size(12.)
                    .line_height(16.)
                    .font_mono()
                    .text_color(color::text()),
            )
            .child(
                icon_button("copy", copy_label.to_string())
                    .tooltip(copy_label.to_string())
                    .copy_on_click(value.to_string()),
            ),
        None,
        None,
    )
    .attr("data-copy-field", label)
}

/// A banner with a button at its end.
fn banner_with(tone: Tone, title: &str, body: String, action: Option<Div>) -> Div {
    let banner = banner(tone, title.to_string(), Some(body));
    match action {
        Some(action) => banner.child(action),
        None => banner,
    }
}

// --- The gallery ------------------------------------------------------------------

fn template_card(template: &'static McpTemplate, cx: &mut Context<McpFormScreen>) -> Div {
    let mut header = div()
        .flex_row()
        .items_start()
        .gap(12.)
        .min_w(0.)
        .child(tile(template.icon).size(40.))
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .child(
                    text(template.name)
                        .heading(3)
                        .text_size(14.)
                        .line_height(20.)
                        .semibold()
                        .truncate()
                        .text_color(color::text()),
                )
                .child(
                    text(template.category.label())
                        .text_size(12.)
                        .line_height(16.)
                        .text_color(color::text_secondary()),
                ),
        );
    if template.is_builtin() {
        header = header.child(plain_badge("Built-in", Tone::Neutral));
    }
    div()
        .attr("data-template", template.id)
        .flex_col()
        .gap(12.)
        .min_w(0.)
        .p(16.)
        .rounded(16.)
        .bg(color::surface())
        .border(1.)
        .border_color(color::border())
        .child(header)
        .child(
            text(template.description)
                .flex_1()
                .text_size(13.)
                .line_height(20.)
                .line_clamp(3)
                .text_color(color::text_secondary()),
        )
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(8.)
                .min_w(0.)
                .child(
                    pill(format!("Set up {}", template.name), Look::Secondary, None)
                        .attr("data-action", "set-up")
                        .min_w(0.)
                        .on_click(
                            cx.listener(move |this, _, cx| {
                                this.choose_template(Some(template), cx)
                            }),
                        ),
                )
                .when(template.popular, |row| {
                    row.child(plain_badge("Popular", Tone::Neutral))
                }),
        )
}

fn tab(value: &'static str, label: &str, selected: bool, cx: &mut Context<McpFormScreen>) -> Div {
    div()
        .attr("data-tab", value)
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .h(32.)
        .px(12.)
        .rounded(999.)
        .bg(if selected {
            color::chip_active()
        } else {
            prism::Color::TRANSPARENT
        })
        .hover(|s| s.bg(color::fill_secondary()))
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Tab)
        .accessibility_label(label.to_string())
        .accessibility_selected(selected)
        .child(
            text(label.to_string())
                .text_size(13.)
                .line_height(20.)
                .medium()
                .nowrap()
                .text_color(if selected {
                    color::text_chip_active()
                } else {
                    color::text_secondary()
                })
                .accessibility_hidden(),
        )
        .on_click(cx.listener(move |this, _, cx| {
            this.tab = value.to_string();
            cx.notify();
        }))
}

impl McpFormScreen {
    fn gallery(&self, cx: &mut Context<Self>) -> Div {
        let search = self.search.trim().to_lowercase();
        let templates: Vec<&'static McpTemplate> = MCP_TEMPLATES
            .iter()
            // While npm MCPs are off, none of the templates that run one.
            .filter(|template| self.npm_enabled || !template.is_npm())
            .filter(|template| {
                // A search looks through every category.
                if !search.is_empty() {
                    return template.searchable_text().to_lowercase().contains(&search);
                }
                match self.tab.as_str() {
                    POPULAR => template.popular,
                    "all" => true,
                    key => template.category.key() == key,
                }
            })
            .collect();
        let mut tabs = div()
            .attr("data-section", "template-tabs")
            .accessibility_role(prism::Role::TabList)
            .accessibility_label("Template categories")
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(4.);
        let searching = !search.is_empty();
        tabs = tabs
            .child(tab(
                POPULAR,
                "Popular",
                !searching && self.tab == POPULAR,
                cx,
            ))
            .child(tab("all", "All", !searching && self.tab == "all", cx));
        for category in TemplateCategory::ALL {
            tabs = tabs.child(tab(
                category.key(),
                category.label(),
                !searching && self.tab == category.key(),
                cx,
            ));
        }
        let search_box = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .w_full()
            .max_w(420.)
            .h(36.)
            .px(12.)
            .rounded(8.)
            .border(1.)
            .border_color(color::border_control())
            .bg(color::input())
            .focus_within(|s| s.border_color(color::border_focus()))
            .child(icon("search", 16.).text_color(color::icon_secondary()))
            .child(
                text_input()
                    .attr("data-testid", "template-search")
                    .placeholder("Search Notion, Shopify, GitHub…")
                    .accessibility_label("Search templates")
                    .value(self.search.clone())
                    .flex_1()
                    .min_w(0.)
                    .text_size(14.)
                    .h(34.)
                    .p(0.)
                    .border(0.)
                    .rounded(0.)
                    .bg(prism::Color::TRANSPARENT)
                    .focus(|s| s.shadow_none())
                    .on_input(cx.listener(|this, e: &InputEvent, cx| {
                        this.search = e.value.clone();
                        cx.notify();
                    })),
            );
        let count = text(format!(
            "{} {}",
            templates.len(),
            if templates.len() == 1 {
                "template"
            } else {
                "templates"
            }
        ))
        .attr("data-testid", "template-count")
        .text_size(12.)
        .line_height(16.)
        .text_color(color::text_tertiary());
        let body =
            if templates.is_empty() {
                empty_state(
                    "search",
                    "No templates found",
                    "Try another search or clear the active category.",
                )
                .child(pill("Clear filters", Look::Secondary, None).on_click(
                    cx.listener(|this, _, cx| {
                        this.search.clear();
                        this.tab = POPULAR.into();
                        cx.notify();
                    }),
                ))
            } else {
                let mut grid = div()
                    .attr("data-section", "templates")
                    .grid()
                    .cols(1)
                    .at_width(MOBILE_WIDTH, |s| s.cols(3))
                    .gap(16.);
                for template in templates {
                    grid = grid.child(template_card(template, cx));
                }
                grid
            };
        card().attr("data-section", "gallery").child(
            div()
                .flex_col()
                .gap(16.)
                .p(20.)
                .min_w(0.)
                .child(search_box)
                .child(tabs)
                .child(count)
                .child(body),
        )
    }
}

// --- The form ---------------------------------------------------------------------

/// The label of a secret the MCP may already hold: it says so while the
/// form keeps the saved one. The help says why it must be typed again once
/// the form points the MCP at another server.
fn secret_label(
    label: &str,
    saved: bool,
    kept: bool,
    moved: &str,
) -> (String, bool, Option<String>) {
    match (saved, kept) {
        (true, true) => (format!("{label} (leave blank to keep)"), true, None),
        (true, false) => (label.to_string(), false, Some(moved.to_string())),
        _ => (label.to_string(), false, None),
    }
}

impl McpFormScreen {
    fn identity_fields(&self, errors: &Errors, cx: &mut Context<Self>) -> Div {
        let values = &self.form.values;
        pair(
            text_field(
                "name",
                "Name",
                false,
                kit::text_box(values.name.clone(), errors.refuses("name"))
                    .on_input(Self::bind(cx, |form, value| form.values.name = value)),
                errors.take("name"),
                None,
            ),
            text_field(
                "description",
                "Description",
                true,
                kit::text_box(values.description.clone(), errors.refuses("description")).on_input(
                    Self::bind(cx, |form, value| form.values.description = value),
                ),
                errors.take("description"),
                None,
            ),
        )
    }

    fn network_field(&self, errors: &Errors, cx: &mut Context<Self>) -> Option<Div> {
        if self.tailnets.is_empty() {
            return None;
        }
        let chosen = self.form.values.tailnet_id.clone();
        let mut menu = Menu::titled("Network").item(
            MenuItem::new("Internet")
                .checked(chosen.is_empty())
                .on_select(
                    cx.listener(|this, _, cx| this.edit(cx, |form| form.values.tailnet_id.clear())),
                ),
        );
        let mut label = "Internet".to_string();
        for tailnet in &self.tailnets {
            let id = tailnet.id.to_string();
            if id == chosen {
                label = format!("Tailnet: {}", tailnet.name);
            }
            let set = id.clone();
            menu = menu.item(
                MenuItem::new(format!("Tailnet: {}", tailnet.name))
                    .checked(id == chosen)
                    .on_select(cx.listener(move |this, _, cx| {
                        let set = set.clone();
                        this.edit(cx, |form| form.values.tailnet_id = set)
                    })),
            );
        }
        let error = errors.take("tailnetId");
        Some(
            kit::field(
                "Network",
                false,
                select_box("Network", label, error.is_some(), menu),
                error.as_deref(),
                Some("Requests to the devices and subnet routes of a tailnet go through it."),
            )
            .attr("data-field", "tailnetId"),
        )
    }

    fn environment(&self, errors: &Errors, cx: &mut Context<Self>) -> Div {
        let values = &self.form.values;
        let saved = self.editing().cloned();
        let kept = saved
            .as_ref()
            .is_some_and(|mcp| keeps_saved_credentials(mcp, values));
        let mut list = group(
            "npmEnv",
            "Environment variables",
            Some("Values are encrypted and only provided to this MCP process."),
        );
        for (index, row) in values.npm_env.iter().enumerate() {
            let row_saved = saved
                .as_ref()
                .is_some_and(|mcp| !row.name.is_empty() && mcp.npm_env.contains(&row.name));
            let value_help = row_saved.then(|| {
                if kept {
                    "Leave blank to keep the saved value".to_string()
                } else {
                    "Enter the value again for the new package".to_string()
                }
            });
            let name_field = format!("npmEnv.{index}.name");
            let value_field = format!("npmEnv.{index}.value");
            let remove = if row.name.is_empty() {
                "Remove environment variable".to_string()
            } else {
                format!("Remove {}", row.name)
            };
            list = list.child(
                div()
                    .attr("data-env-row", index.to_string())
                    .grid()
                    .grid_cols([
                        prism::minmax(0., prism::fr(1.)),
                        prism::minmax(0., prism::fr(1.)),
                        prism::GridTrack::from(36.),
                    ])
                    .items_start()
                    .gap(12.)
                    .child(text_field(
                        &name_field,
                        "Name",
                        false,
                        code_box(&row.name, errors.refuses(&name_field))
                            .placeholder("API_KEY")
                            .on_input(Self::bind(cx, move |form, value| {
                                if let Some(row) = form.values.npm_env.get_mut(index) {
                                    row.name = value;
                                }
                            })),
                        errors.take(&name_field),
                        None,
                    ))
                    .child(text_field(
                        &value_field,
                        "Value",
                        row_saved && kept,
                        code_box(&row.value, errors.refuses(&value_field))
                            .secure(true)
                            .on_input(Self::bind(cx, move |form, value| {
                                if let Some(row) = form.values.npm_env.get_mut(index) {
                                    row.value = value;
                                }
                            })),
                        errors.take(&value_field),
                        value_help,
                    ))
                    .child(
                        icon_button("trash", remove)
                            .mt(26.)
                            .attr("data-action", "remove-variable")
                            .on_click(cx.listener(move |this, _, cx| {
                                this.edit(cx, |form| {
                                    if index < form.values.npm_env.len() {
                                        form.values.npm_env.remove(index);
                                    }
                                })
                            })),
                    ),
            );
        }
        if values.npm_env.len() < MAX_ENVIRONMENT_VARIABLES {
            list = list.child(
                div().flex_row().child(
                    pill("Add variable", Look::Secondary, Some("plus"))
                        .attr("data-action", "add-variable")
                        .on_click(cx.listener(|this, _, cx| {
                            this.edit(cx, |form| form.values.npm_env.push(EnvRow::default()))
                        })),
                ),
            );
        }
        list
    }

    fn timeout_field(&self, errors: &Errors, cx: &mut Context<Self>) -> Div {
        let http = self.form.values.transport == McpTransport::Http;
        let max =
            |transport: McpTransport| transport.max_tool_timeout_seconds().unwrap_or_default();
        let help = format!(
            "How long a tool call waits for its answer. Blank waits {DEFAULT_TOOL_TIMEOUT_SECONDS} seconds. {}",
            if http {
                format!("At most {} for a remote server.", max(McpTransport::Http))
            } else {
                format!(
                    "At most {}: the package runs on this server for the whole call.",
                    max(McpTransport::Npm)
                )
            }
        );
        let error = errors.take("toolTimeoutSeconds");
        kit::field(
            "Tool call timeout",
            true,
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .min_w(0.)
                .max_w(240.)
                .child(
                    kit::text_box(
                        self.form.values.tool_timeout_seconds.clone(),
                        error.is_some(),
                    )
                    .placeholder(DEFAULT_TOOL_TIMEOUT_SECONDS.to_string())
                    .keyboard(prism::Keyboard::Number)
                    .accessibility_label("Tool call timeout")
                    .flex_1()
                    .on_input(Self::bind(cx, |form, value| {
                        form.values.tool_timeout_seconds = value
                    })),
                )
                .child(
                    text("seconds")
                        .text_size(13.)
                        .line_height(20.)
                        .text_color(color::text_secondary()),
                ),
            error.as_deref(),
            Some(&help),
        )
        .attr("data-field", "toolTimeoutSeconds")
    }

    /// Transport, its fields and Authentication: what a custom MCP chooses.
    fn custom_fields(&self, errors: &Errors, cx: &mut Context<Self>) -> Div {
        let values = &self.form.values;
        let http = values.transport == McpTransport::Http;
        let saved = self.editing().cloned();
        let installed = saved
            .as_ref()
            .and_then(|mcp| mcp.npm_installed_version.clone());
        // An MCP that runs a package keeps its choice while npm MCPs are off,
        // so that it can still be changed; no other becomes one.
        let offers_npm = self.npm_enabled || values.transport == McpTransport::Npm;
        let mut transports = vec![option_card(
            "http",
            "HTTP",
            "Remote Streamable HTTP URL",
            http,
            cx.listener(|this, _, cx| {
                this.edit(cx, |form| form.values.transport = McpTransport::Http)
            }),
        )];
        if offers_npm {
            transports.push(option_card(
                "npm",
                "npm package",
                "Runs in a Node.js sandbox",
                !http,
                cx.listener(|this, _, cx| {
                    this.edit(cx, |form| form.values.transport = McpTransport::Npm)
                }),
            ));
        }
        let mut fields = div().flex_col().gap(20.).child(
            group(
                "transport",
                "Transport",
                (!self.npm_enabled)
                    .then_some("npm MCPs are turned off on this instance by a super admin."),
            )
            .child(option_cards(transports)),
        );
        if http {
            fields = fields.child(text_field(
                "httpUrl",
                "HTTP URL",
                false,
                code_box(&values.http_url, errors.refuses("httpUrl"))
                    .placeholder("https://example.com/mcp")
                    .keyboard(prism::Keyboard::Url)
                    .on_input(Self::bind(cx, |form, value| form.values.http_url = value)),
                errors.take("httpUrl"),
                None,
            ));
            if let Some(network) = self.network_field(errors, cx) {
                fields = fields.child(network);
            }
        } else {
            fields = fields
                .child(text_field(
                    "npmPackage",
                    "npm package",
                    false,
                    code_box(&values.npm_package, errors.refuses("npmPackage"))
                        .placeholder("@modelcontextprotocol/server-everything")
                        .on_input(Self::bind(cx, |form, value| {
                            form.values.npm_package = value
                        })),
                    errors.take("npmPackage"),
                    None,
                ))
                .child(pair(
                    text_field(
                        "npmVersion",
                        "Version",
                        true,
                        code_box(&values.npm_version, errors.refuses("npmVersion"))
                            .placeholder("latest")
                            .on_input(Self::bind(cx, |form, value| {
                                form.values.npm_version = value
                            })),
                        errors.take("npmVersion"),
                        installed.map(|installed| format!("Installed: {installed}")),
                    ),
                    text_field(
                        "npmArgs",
                        "Extra args",
                        true,
                        code_box(&values.npm_args, errors.refuses("npmArgs"))
                            .on_input(Self::bind(cx, |form, value| form.values.npm_args = value)),
                        errors.take("npmArgs"),
                        None,
                    ),
                ))
                .child(self.environment(errors, cx));
        }
        fields = fields.child(self.timeout_field(errors, cx));

        let auth = values.auth_type;
        let choose = |auth: McpAuthType, cx: &mut Context<Self>| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, cx| {
                this.edit(cx, |form| form.values.auth_type = auth)
            })
        };
        fields = fields.child(
            group("authType", "Authentication", None).child(option_cards(vec![
                option_card(
                    "auto",
                    "Auto",
                    "No credentials, or OAuth detected automatically",
                    auth == McpAuthType::Auto,
                    choose(McpAuthType::Auto, cx),
                ),
                option_card(
                    "bearer",
                    "Bearer token",
                    "Send a static token",
                    auth == McpAuthType::Bearer,
                    choose(McpAuthType::Bearer, cx),
                ),
                option_card(
                    "header",
                    "Custom header",
                    "Send a named header",
                    auth == McpAuthType::Header,
                    choose(McpAuthType::Header, cx),
                ),
            ])),
        );
        let kept = saved
            .as_ref()
            .is_some_and(|mcp| keeps_saved_credentials(mcp, values));
        match auth {
            McpAuthType::Bearer => {
                let (label, optional, help) = secret_label(
                    "Bearer token",
                    saved.as_ref().is_some_and(|mcp| mcp.has_auth_bearer),
                    kept,
                    "The saved token is not sent to a different server. Enter the token for this one.",
                );
                fields = fields.child(text_field(
                    "authBearer",
                    &label,
                    optional,
                    code_box(&values.auth_bearer, errors.refuses("authBearer"))
                        .secure(true)
                        .on_input(Self::bind(cx, |form, value| {
                            form.values.auth_bearer = value
                        })),
                    errors.take("authBearer"),
                    help,
                ));
            }
            McpAuthType::Header => {
                let (label, optional, help) = secret_label(
                    "Header value",
                    saved.as_ref().is_some_and(|mcp| mcp.has_auth_header_value),
                    kept,
                    "The saved value is not sent to a different server. Enter the value for this one.",
                );
                fields = fields.child(pair(
                    text_field(
                        "authHeaderName",
                        "Header name",
                        false,
                        code_box(&values.auth_header_name, errors.refuses("authHeaderName"))
                            .on_input(Self::bind(cx, |form, value| {
                                form.values.auth_header_name = value
                            })),
                        errors.take("authHeaderName"),
                        None,
                    ),
                    text_field(
                        "authHeaderValue",
                        &label,
                        optional,
                        code_box(&values.auth_header_value, errors.refuses("authHeaderValue"))
                            .secure(true)
                            .on_input(Self::bind(cx, |form, value| {
                                form.values.auth_header_value = value
                            })),
                        errors.take("authHeaderValue"),
                        help,
                    ),
                ));
            }
            _ => {}
        }
        if let Some(mcp) = &saved
            && let Some(section) = self.oauth_client_fields(mcp, errors, cx)
        {
            fields = fields.child(section);
        }
        fields
    }

    /// The OAuth client of a saved HTTP MCP, for a provider that registers
    /// none by itself. Not asked for when an MCP is added: most providers
    /// register the client, and the others only show once Connect is selected.
    fn oauth_client_fields(
        &self,
        mcp: &McpView,
        errors: &Errors,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (shown, open) = oauth_client_section(mcp, &self.form, errors);
        if !shown {
            return None;
        }
        if !open {
            return Some(
                div().attr("data-section", "oauth-client").flex_row().child(
                    pill("Custom OAuth client", Look::Secondary, None)
                        .attr("data-action", "custom-oauth-client")
                        .accessibility_expanded(false)
                        .on_click(cx.listener(|this, _, cx| {
                            this.edit(cx, |form| form.custom_oauth_open = true)
                        })),
                ),
            );
        }
        let values = &self.form.values;
        let chosen = self
            .credentials
            .iter()
            .find(|credential| credential.id.to_string() == values.http_credential_id);
        let manual = chosen.is_none();
        let linked = mcp.provider_credential_id.is_some();
        // What it has of a saved client of the team is not entered for it.
        let has_secret = mcp.has_oauth_client_secret && !linked;
        let saved_id = mcp.oauth_client_id.as_deref().unwrap_or_default();
        let kept =
            keeps_saved_credentials(mcp, values) && values.oauth_client_id.trim() == saved_id;
        let redirect_hint = if self.public_app.is_some() {
            "Create an OAuth client there with this redirect URI."
        } else {
            "Set APP_URL to see the redirect URI."
        };
        let help = if manual {
            format!(
                "Only for providers without automatic registration or that restrict it, such as Google or Meta Ads. {redirect_hint}"
            )
        } else {
            "Only for providers without automatic registration or that restrict it, such as Google or Meta Ads.".to_string()
        };
        let mut section = group("oauthClient", "Custom OAuth client (Optional)", Some(&help))
            .attr("data-section", "oauth-client");
        if !self.credentials.is_empty() {
            let mut menu = Menu::titled("OAuth client").item(
                MenuItem::new("Enter manually")
                    .checked(manual)
                    .on_select(cx.listener(|this, _, cx| {
                        this.edit(cx, |form| form.values.http_credential_id.clear())
                    })),
            );
            for credential in &self.credentials {
                let id = credential.id.to_string();
                let set = id.clone();
                menu = menu.item(
                    MenuItem::new(format!(
                        "{} ({})",
                        credential.name,
                        provider_label(&credential.provider)
                    ))
                    .checked(values.http_credential_id == id)
                    .on_select(cx.listener(move |this, _, cx| {
                        let set = set.clone();
                        this.edit(cx, |form| form.values.http_credential_id = set)
                    })),
                );
            }
            let label = match chosen {
                Some(credential) => format!(
                    "{} ({})",
                    credential.name,
                    provider_label(&credential.provider)
                ),
                None => "Enter manually".into(),
            };
            let error = errors.take("httpCredentialId");
            section = section.child(
                kit::field(
                    "OAuth client",
                    false,
                    select_box("OAuth client", label, error.is_some(), menu),
                    error.as_deref(),
                    Some("Saved on the Credentials page, where a change applies to every MCP that uses it."),
                )
                .attr("data-field", "httpCredentialId"),
            );
        }
        if manual {
            if let Some(app) = &self.public_app {
                section = section.child(copy_field(
                    "Redirect URI",
                    &format!("{}/mcps/oauth/callback", app.url),
                    "Copy redirect URI",
                ));
            }
            let (secret_label_text, _, secret_help) = secret_label(
                "Client Secret",
                has_secret,
                kept,
                "The saved secret only works with the saved Client ID and server. Enter the new one.",
            );
            let secret_help = secret_help.or_else(|| {
                (!has_secret).then(|| "Leave blank for public PKCE providers.".to_string())
            });
            let secret_error = errors.take("oauthClientSecret");
            section = section.child(pair(
                text_field(
                    "oauthClientId",
                    "Client ID",
                    false,
                    code_box(&values.oauth_client_id, errors.refuses("oauthClientId")).on_input(
                        Self::bind(cx, |form, value| form.values.oauth_client_id = value),
                    ),
                    errors.take("oauthClientId"),
                    mcp.has_oauth_access_token.then(|| {
                        "Changing the Client ID or Client Secret disconnects the account."
                            .to_string()
                    }),
                ),
                kit::field(
                    &secret_label_text,
                    true,
                    secret_box(
                        &self.form.oauth_client_secret,
                        secret_error.is_some(),
                        self.form.show_client_secret,
                        "Client secret",
                        Self::bind(cx, |form, value| form.oauth_client_secret = value),
                        cx.listener(|this, _, cx| {
                            this.edit(cx, |form| {
                                form.show_client_secret = !form.show_client_secret
                            })
                        }),
                    ),
                    secret_error.as_deref(),
                    secret_help.as_deref(),
                )
                .attr("data-field", "oauthClientSecret"),
            ));
        }
        section = section.child(text_field(
            "oauthScopes",
            "Scopes",
            false,
            code_box(&values.oauth_scopes, errors.refuses("oauthScopes"))
                .on_input(Self::bind(cx, |form, value| form.values.oauth_scopes = value)),
            errors.take("oauthScopes"),
            Some("Separate with spaces. Blank requests every listed scope. Applies at the next sign-in.".into()),
        ));
        Some(section)
    }

    fn enabled_field(&self, cx: &mut Context<Self>) -> Div {
        switch_row(
            "enabled",
            "Enabled",
            "Disabled MCPs are excluded from the gateway",
            self.form.values.enabled,
            cx.listener(|this, _, cx| {
                this.edit(cx, |form| form.values.enabled = !form.values.enabled)
            }),
        )
    }

    /// The button that sends the browser to the provider to approve access.
    fn oauth_button(&self, label: &str, reveals: bool, cx: &mut Context<Self>) -> Div {
        let configured = self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.page.app_url_configured);
        let button = pill(label.to_string(), Look::Secondary, None).attr("data-action", "connect");
        if !configured {
            return kit::inert(button, true).tooltip("Set APP_URL to connect with OAuth");
        }
        match self.editing() {
            // The provider comes back to this instance: the page goes there.
            Some(mcp) if !mcp.oauth_pasted_callback => {
                link_to(button, &format!("/mcps/{}/oauth/start", mcp.id))
            }
            _ => button.on_click(cx.listener(move |this, _, cx| this.connect(reveals, cx))),
        }
    }

    /// Finishes OAuth for providers that only redirect to a loopback address.
    fn callback_paste(&self, cx: &mut Context<Self>) -> Div {
        let invalid = self.form.callback_invalid;
        kit::field(
            "Callback address",
            false,
            div()
                .flex_row()
                .items_center()
                .gap(8.)
                .min_w(0.)
                .child(
                    code_box(&self.form.callback, invalid)
                        .placeholder("http://localhost:…/callback?code=…&state=…")
                        .keyboard(prism::Keyboard::Url)
                        .accessibility_label("Callback address")
                        .flex_1()
                        .on_input(cx.listener(|this, e: &InputEvent, cx| {
                            let value = e.value.clone();
                            this.edit(cx, |form| {
                                form.callback = value;
                                form.callback_invalid = false;
                            })
                        }))
                        .on_submit(cx.listener(|this, _, cx| this.finish_connecting(cx))),
                )
                .child(
                    pill("Finish connecting", Look::Secondary, None)
                        .attr("data-action", "finish-connecting")
                        .on_click(cx.listener(|this, _, cx| this.finish_connecting(cx))),
                ),
            invalid.then_some("Paste the full localhost address, including ?code=…"),
            Some("After you approve access, the provider's tab lands on a localhost address that fails to load. Copy it from the address bar and paste it here."),
        )
        .attr("data-section", "oauth-paste")
    }

    fn authorization_banner(&self, mcp: &McpView, cx: &mut Context<Self>) -> Div {
        let description = if mcp.transport == McpTransport::Builtin {
            format!(
                "Connect opens {} so you can approve access with your account.",
                builtin_provider_name(mcp.builtin_key.as_deref())
            )
        } else if mcp.oauth_pasted_callback {
            "This MCP requires OAuth. Connect opens the provider in a new tab; paste the address it ends on below.".to_string()
        } else {
            "This MCP requires OAuth. Connect your account to finish setup.".to_string()
        };
        let label = if mcp.has_oauth_access_token {
            "Re-authorize"
        } else {
            "Connect"
        };
        banner_with(
            Tone::Warning,
            "Authorization required",
            description,
            Some(self.oauth_button(label, false, cx)),
        )
        .attr("data-section", "authorization")
    }

    /// What the form of a saved MCP opens on: the first of these that applies.
    fn edit_banner(&self, mcp: &McpView, cx: &mut Context<Self>) -> Option<Div> {
        let paste = |screen: &Self, banner: Div, cx: &mut Context<Self>| {
            if mcp.oauth_pasted_callback {
                div()
                    .flex_col()
                    .gap(12.)
                    .child(banner)
                    .child(screen.callback_paste(cx))
            } else {
                banner
            }
        };
        if mcp.oauth_required {
            let banner = self.authorization_banner(mcp, cx);
            return Some(paste(self, banner, cx));
        }
        if mcp.awaits_write_authorization() {
            return Some(banner_with(
                Tone::Warning,
                "Write access not granted yet",
                format!(
                    "Select Re-authorize and keep the write permissions checked on {}. Until then, only the read tools are available.",
                    builtin_provider_name(mcp.builtin_key.as_deref())
                ),
                Some(self.oauth_button("Re-authorize", false, cx)),
            ));
        }
        match last_error(mcp) {
            Some(error) => {
                let action = if mcp.can_connect() {
                    Some(self.oauth_button("Connect", false, cx))
                } else if mcp.can_reauthorize() {
                    Some(self.oauth_button("Re-authorize", mcp.oauth_pasted_callback, cx))
                } else {
                    None
                };
                let banner = banner_with(
                    Tone::Critical,
                    "Last connection error",
                    error.to_string(),
                    action,
                )
                .attr("data-section", "last-error");
                Some(if mcp.can_connect() {
                    paste(self, banner, cx)
                } else {
                    banner
                })
            }
            None if mcp.can_connect() => {
                let banner = banner_with(
                    Tone::Info,
                    "Account may be needed",
                    if mcp.oauth_pasted_callback {
                        "This server lists its tools without an account, but may refuse calls until you connect one. Connect opens the provider in a new tab; paste the address it ends on below.".to_string()
                    } else {
                        "This server lists its tools without an account, but may refuse calls until you connect one.".to_string()
                    },
                    Some(self.oauth_button("Connect", false, cx)),
                )
                .attr("data-section", "connect");
                Some(paste(self, banner, cx))
            }
            None => None,
        }
    }

    /// What the form of a saved MCP does besides saving it.
    fn edit_actions(&self, mcp: &McpView, cx: &mut Context<Self>) -> Div {
        let banner_reauthorizes = mcp.awaits_write_authorization() || shows_last_error(mcp);
        let reauthorize = mcp.can_reauthorize() && !banner_reauthorizes;
        let busy = self.form.acting;
        let mut actions = div()
            .attr("data-section", "mcp-actions")
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(8.)
            .child(kit::action(
                pill("Test connection", Look::Secondary, Some("refresh-cw"))
                    .attr("data-action", "probe"),
                busy,
                cx.listener(|this, _, cx| this.act(false, cx)),
            ));
        if mcp.tracks_latest() {
            actions = actions.child(kit::action(
                pill("Update MCP", Look::Secondary, Some("download")).attr("data-action", "update"),
                busy,
                cx.listener(|this, _, cx| this.act(true, cx)),
            ));
        }
        actions = actions.child(
            link_to(
                pill("Tool approvals", Look::Secondary, None),
                &format!("/mcps/{}/tools", mcp.id),
            )
            .tooltip("Choose which tools run on their own and which wait for a person"),
        );
        if reauthorize {
            actions = actions.child(self.oauth_button("Re-authorize", true, cx));
        }
        actions.child(div().ml_auto().child(mcp_status_badge(mcp.status)))
    }

    fn form_card(&self, cx: &mut Context<Self>) -> Div {
        let errors = Errors::new(&self.form.errors);
        let values = &self.form.values;
        let builtin = values.transport == McpTransport::Builtin;
        let editing = self.editing().cloned();
        let mut fields = div()
            .flex_col()
            .gap(20.)
            .child(self.identity_fields(&errors, cx));
        if builtin {
            fields = fields.child(mcps_builtin::fields(self, &errors, editing.as_ref(), cx));
        } else {
            fields = fields.child(self.custom_fields(&errors, cx));
        }
        fields = fields.child(self.enabled_field(cx));

        let mut body = div().flex_col().gap(16.).p(24.).min_w(0.);
        if let Some(message) = &self.form.message {
            body = body.child(banner(Tone::Critical, message.clone(), None));
        }
        for (field, message) in errors.unshown() {
            body = body.child(banner(
                Tone::Critical,
                if field == "npmEnv" {
                    "Environment variables error"
                } else {
                    "This MCP could not be saved"
                },
                Some(message),
            ));
        }
        if let Some(mcp) = &editing {
            if let Some(banner) = self.edit_banner(mcp, cx) {
                body = body.child(banner);
            }
            // Authorizing again opens the provider in another tab too: what
            // receives the pasted callback waits here until then.
            if mcp.oauth_pasted_callback && mcp.can_reauthorize() && self.form.reauthorizing {
                body = body
                    .child(self.authorization_banner(mcp, cx))
                    .child(self.callback_paste(cx));
            }
            body = body.child(self.edit_actions(mcp, cx));
        }
        body = body.child(fields);

        let saving = self.form.saving;
        let mut footer = div()
            .flex_row()
            .items_center()
            .gap(8.)
            .px(24.)
            .py(16.)
            .border_top(1., color::border_secondary());
        if editing.is_some() {
            footer = footer.child(
                kit::critical_text_pill("Delete", true)
                    .attr("data-action", "delete")
                    .on_click(cx.listener(|this, _, cx| this.confirm_delete(cx))),
            );
        }
        let list = href("/mcps", &self.query, &[]);
        footer = footer
            .child(div().flex_1())
            .child(link_to(
                pill("Cancel", Look::Secondary, None).attr("data-action", "cancel"),
                &list,
            ))
            .child(kit::action(
                pill(
                    match (saving, editing.is_some()) {
                        (true, _) => "Saving…",
                        (false, true) => "Save changes",
                        (false, false) => "Add MCP",
                    },
                    Look::Primary,
                    None,
                )
                .attr("data-action", "save"),
                saving,
                cx.listener(|this, _, cx| this.submit(cx)),
            ));
        card()
            .attr("data-section", "mcp-form")
            .attr(
                "data-editing",
                editing.map_or("new".to_string(), |mcp| mcp.id.to_string()),
            )
            .w_full()
            .max_w(840.)
            .child(body)
            .child(footer)
    }
}

fn breadcrumb(trail: Vec<(String, Option<String>)>) -> Div {
    let mut row = div()
        .attr("data-section", "breadcrumb")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(6.)
        .min_w(0.);
    let last = trail.len().saturating_sub(1);
    for (index, (label, path)) in trail.into_iter().enumerate() {
        if index > 0 {
            row = row.child(icon("chevron-right", 14.).text_color(color::icon_secondary()));
        }
        let crumb = text(label)
            .text_size(13.)
            .line_height(20.)
            .when(index == last, |crumb| crumb.medium())
            .text_color(if index == last {
                color::text()
            } else {
                color::text_secondary()
            });
        row = match path {
            Some(path) => row.child(link_to(div().child(crumb), &path)),
            None => row.child(crumb),
        };
    }
    row
}

impl Render for McpFormScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("MCPs");
        };
        let list = href("/mcps", &self.query, &[]);
        let gallery = href("/mcps/new", &self.query, &[]);
        if let Some(error) = &self.error {
            let content = div()
                .attr("data-section", "mcp-form")
                .flex_col()
                .gap(24.)
                .child(page_header(
                    "MCPs",
                    "The upstream MCP servers of this team.",
                ))
                .child(banner(Tone::Critical, error.clone(), None))
                .child(
                    div()
                        .flex_row()
                        .child(link_to(pill("Back to MCPs", Look::Secondary, None), &list)),
                );
            return app_screen(&viewer, "/mcps", "MCPs", content, cx);
        }
        match self.mode.clone() {
            Mode::Gallery => {
                let header = page_header(
                    "Add an MCP",
                    "Start from a trusted template or configure your own server",
                )
                .child(
                    pill("Custom MCP", Look::Secondary, Some("plus"))
                        .attr("data-action", "custom-mcp")
                        .on_click(cx.listener(|this, _, cx| this.choose_template(None, cx))),
                );
                let content = div()
                    .attr("data-section", "add-mcp")
                    .flex_col()
                    .gap(24.)
                    .child(
                        div()
                            .flex_col()
                            .gap(12.)
                            .child(breadcrumb(vec![
                                ("MCPs".into(), Some(list)),
                                ("Add an MCP".into(), None),
                            ]))
                            .child(header),
                    )
                    .child(self.gallery(cx));
                app_screen(&viewer, "/mcps", "Add an MCP", content, cx)
            }
            Mode::Create(template) => {
                let values = &self.form.values;
                let builtin = values.transport == McpTransport::Builtin;
                let title = match template {
                    Some(template) => format!("Set up {}", template.name),
                    None => "Set up a custom MCP".to_string(),
                };
                let subtitle = if builtin {
                    builtin_setup_guide(Some(&values.builtin_key))
                        .map_or("Runs inside MyMCPs", |guide| guide.requirement)
                } else if template.is_some() {
                    "Review the prefilled settings, then add this MCP"
                } else {
                    "Register an HTTP or npm upstream server"
                };
                let header = page_header(title.clone(), subtitle).child(
                    pill("Back to templates", Look::Secondary, Some("arrow-left"))
                        .attr("data-action", "back-to-templates")
                        .link(gallery)
                        .on_click(cx.listener(|this, _, cx| this.back_to_gallery(cx))),
                );
                let content = div()
                    .attr("data-section", "new-mcp")
                    .flex_col()
                    .gap(24.)
                    .child(
                        div()
                            .flex_col()
                            .gap(12.)
                            .child(breadcrumb(vec![
                                ("MCPs".into(), Some(list)),
                                ("Add an MCP".into(), None),
                                (title.clone(), None),
                            ]))
                            .child(header),
                    )
                    .child(self.form_card(cx));
                app_screen(&viewer, "/mcps", &title, content, cx)
            }
            Mode::Edit(mcp) => {
                let title = format!("Edit {}", mcp.name);
                let header = div()
                    .attr("data-page-header", "")
                    .flex_col()
                    .gap(4.)
                    .min_w(0.)
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(12.)
                            .min_w(0.)
                            .child(tile(mcp.icon))
                            .child(
                                text(title.clone())
                                    .heading(1)
                                    .text_size(24.)
                                    .line_height(32.)
                                    .semibold()
                                    .truncate()
                                    .text_color(color::text()),
                            )
                            .when(!mcp.enabled, |row| {
                                row.child(badge("Disabled", Tone::Neutral))
                            }),
                    )
                    .child(
                        text(mcp.slug.clone())
                            .text_size(13.)
                            .line_height(20.)
                            .font_mono()
                            .text_color(color::text_secondary()),
                    );
                let content = div()
                    .attr("data-section", "edit-mcp")
                    .flex_col()
                    .gap(24.)
                    .child(
                        div()
                            .flex_col()
                            .gap(12.)
                            .child(breadcrumb(vec![
                                ("MCPs".into(), Some(list)),
                                (mcp.name.clone(), None),
                            ]))
                            .child(header),
                    )
                    .child(self.form_card(cx));
                app_screen(&viewer, "/mcps", &title, content, cx)
            }
        }
    }
}

impl McpFormScreen {
    pub(crate) fn form(&self) -> &Form {
        &self.form
    }

    pub(crate) fn credentials(&self) -> &[CredentialChoice] {
        &self.credentials
    }

    pub(crate) fn public_app(&self) -> Option<&PublicApp> {
        self.public_app.as_ref()
    }
}
