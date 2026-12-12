//! `/settings`: the account of the signed-in person (email, password), what
//! they ask for besides their password at sign-in (an authenticator app,
//! passkeys, recovery codes) and, for those who run the instance, its
//! settings and its backup. Each change goes through the handler of its
//! route, with its validation and its password check: `PATCH
//! /settings/email`, `/settings/password`, `/settings/mcp-logging`, `DELETE
//! /settings/two-factor`, `POST /settings/passkeys/options` then
//! `/settings/passkeys`, `DELETE /settings/passkeys/{id}`, `POST
//! /settings/backup`. `/settings/passkeys/{id}/delete` is this screen with
//! the dialog that removes that passkey open.

use axum::body::to_bytes;
use axum::extract::{OriginalUri, Path, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::header::CONTENT_DISPOSITION;
use http::{HeaderMap, StatusCode};
use mymcps_core::models::{
    DEFAULT_MCP_AUTO_UPDATE_CRON, InstanceSetting, McpLogLevel, Passkey, RECOVERY_CODES,
    RecoveryCode,
};
use prism::prelude::*;
use prism::{Div, InputEvent, Params, SaveFile};
use serde_json::{Map, Value, json};

use crate::auth::{Auth, CurrentUser};
use crate::forms::FormState;
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer, set_cookies_and_open};
use crate::live::chrome::{
    Look, Tone, app_screen, banner, card, color, link_pill, page_header, pill, show_flashes, switch,
};
use crate::live::kit::{
    self, Need, PASSWORD_HELP, Refusal, action, critical_pill, detail_row, dialog_frame, field,
    form_banner, modal, new_password_field, password_field, section, setting_row, text_box,
    text_field,
};
use crate::redirect::redirect_to;
use crate::routes::settings::{
    AUTHENTICATOR_FORM, BACKUP_FORM, EMAIL_FORM, INSTANCE_FORM, PASSWORD_FORM, REFUSED_FORM_KEY,
    REMOVE_PASSKEY_FORM,
};
use crate::session::Session;
use crate::state::AppState;

/// `/settings/passkeys/{id}/delete` names a passkey of the account, or the
/// browser goes back to Settings and is told it was not found.
pub async fn find_passkey(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let id = request
        .uri()
        .path()
        .trim_start_matches("/settings/passkeys/")
        .trim_end_matches("/delete")
        .to_string();
    let user = request
        .extensions()
        .get::<Auth>()
        .and_then(|auth| auth.user.clone());
    let session = request.extensions().get::<Session>().cloned();
    if let (Some(user), Some(session)) = (user, session) {
        match crate::routes::passkeys::own_passkey(&state, &user, &id).await {
            Ok(Some(_)) => {}
            Ok(None) => {
                session.flash("error", "Passkey not found");
                return redirect_to("/settings");
            }
            Err(error) => return crate::error::AppError::from(error).into_response(),
        }
    }
    next.run(request).await
}

/// What the screen reads of the instance.
#[derive(Clone)]
struct Data {
    /// For those who run the instance only.
    instance: Option<InstanceSetting>,
    /// Oldest first.
    passkeys: Vec<Passkey>,
    recovery_codes_left: i64,
}

fn read(viewer: &Viewer) -> Result<Data, String> {
    let user = viewer.user().ok_or("Sign in to see this page")?;
    let db = &*viewer.state.core.db;
    viewer
        .block_on(async {
            let instance = if viewer.page.super_admin {
                Some(InstanceSetting::current(db).await?)
            } else {
                None
            };
            Ok::<_, sqlx::Error>(Data {
                instance,
                passkeys: Passkey::of_user(db, user.id).await?,
                recovery_codes_left: RecoveryCode::remaining(db, user.id).await?,
            })
        })
        .map_err(|error| error.to_string())
}

/// The dialogs of the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialog {
    Email,
    Password,
    AuthenticatorOff,
    AddPasskey,
    RemovePasskey(i64),
    Backup,
}

impl Dialog {
    /// The name its refused form is flashed under.
    fn form_name(self) -> &'static str {
        match self {
            Dialog::Email => EMAIL_FORM,
            Dialog::Password => PASSWORD_FORM,
            Dialog::AuthenticatorOff => AUTHENTICATOR_FORM,
            Dialog::AddPasskey => "add-passkey",
            Dialog::RemovePasskey(_) => REMOVE_PASSKEY_FORM,
            Dialog::Backup => BACKUP_FORM,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Dialog::Email => "change-email",
            Dialog::Password => "change-password",
            Dialog::AuthenticatorOff => "authenticator-off",
            Dialog::AddPasskey => "add-passkey",
            Dialog::RemovePasskey(_) => "remove-passkey",
            Dialog::Backup => "export-backup",
        }
    }
}

/// What the instance form shows in its controls.
#[derive(Clone, Default)]
struct InstanceForm {
    tool_mode: String,
    log_level: String,
    retention_days: String,
    auto_update: bool,
    cron: String,
    registration: bool,
    npm: bool,
}

impl InstanceForm {
    fn of(settings: &InstanceSetting, form: &FormState) -> Self {
        let on = |name: &str| matches!(form.old(name).as_str(), "on" | "true" | "1");
        if form.has_errors() {
            return Self {
                tool_mode: form.old("gatewayToolMode"),
                log_level: form.old("mcpLogLevel"),
                retention_days: form.old("mcpLogRetentionDays"),
                auto_update: on("mcpAutoUpdateEnabled"),
                cron: form.old("mcpAutoUpdateCron"),
                registration: on("registrationEnabled"),
                npm: on("npmEnabled"),
            };
        }
        let cron = if settings.mcp_auto_update_cron.is_empty() {
            DEFAULT_MCP_AUTO_UPDATE_CRON
        } else {
            &settings.mcp_auto_update_cron
        };
        Self {
            tool_mode: settings.gateway_tool_mode.as_str().to_string(),
            log_level: settings.mcp_log_level.as_str().to_string(),
            retention_days: settings.mcp_log_retention_days.to_string(),
            auto_update: settings.mcp_auto_update_enabled,
            cron: cron.to_string(),
            registration: settings.is_registration_enabled,
            npm: settings.is_npm_enabled,
        }
    }

    /// As the form posts it: a switch that is off sends nothing.
    fn input(&self) -> Map<String, Value> {
        let mut input = kit::input([
            ("gatewayToolMode", json!(self.tool_mode)),
            ("mcpLogLevel", json!(self.log_level)),
            ("mcpLogRetentionDays", json!(self.retention_days.trim())),
            ("mcpAutoUpdateCron", json!(self.cron.trim())),
        ]);
        for (name, on) in [
            ("mcpAutoUpdateEnabled", self.auto_update),
            ("registrationEnabled", self.registration),
            ("npmEnabled", self.npm),
        ] {
            if on {
                input.insert(name.into(), json!("on"));
            }
        }
        input
    }
}

pub struct SettingsScreen {
    viewer: Option<Viewer>,
    data: Option<Data>,
    error: Option<String>,
    open: Option<Dialog>,
    /// The fields of the open dialog.
    value: String,
    secret: String,
    confirmation: String,
    password: String,
    refusal: Refusal,
    busy: bool,
    instance: InstanceForm,
    instance_refusal: Refusal,
    instance_busy: bool,
}

pub fn build(cx: &mut App, params: &Params) -> Entity<SettingsScreen> {
    let viewer = kit::admit(cx, Need::SignedIn);
    let (data, error) = match viewer.as_ref().map(read) {
        Some(Ok(data)) => (Some(data), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, None),
    };
    let flashed = kit::page_flashed(cx);
    let refused = flashed
        .get(REFUSED_FORM_KEY)
        .and_then(Value::as_str)
        .map(str::to_string);
    let form = |name: &str| kit::page_form(&flashed, REFUSED_FORM_KEY, name);
    // `/settings/passkeys/{id}/delete`: the dialog of that passkey.
    let removing = params.parse::<i64>("id").filter(|id| {
        data.as_ref()
            .is_some_and(|data| data.passkeys.iter().any(|passkey| passkey.id == *id))
    });
    let mut open = removing.map(Dialog::RemovePasskey);
    let mut refusal = Refusal::default();
    for dialog in [
        Dialog::Email,
        Dialog::Password,
        Dialog::AuthenticatorOff,
        Dialog::Backup,
    ] {
        if refused.as_deref() == Some(dialog.form_name()) {
            open = Some(dialog);
            refusal.form = form(dialog.form_name());
        }
    }
    if let Some(Dialog::RemovePasskey(_)) = open {
        refusal.form = form(REMOVE_PASSKEY_FORM);
    }
    let instance_form = form(INSTANCE_FORM);
    let instance = data
        .as_ref()
        .and_then(|data| data.instance.as_ref())
        .map(|settings| InstanceForm::of(settings, &instance_form))
        .unwrap_or_default();
    let value = match open {
        Some(Dialog::Email) if refusal.form.has_errors() => refusal.form.old("email"),
        Some(Dialog::Email) => viewer
            .as_ref()
            .and_then(Viewer::user)
            .map(|user| user.email.clone())
            .unwrap_or_default(),
        _ => String::new(),
    };
    // What an open dialog says under its field is not said again in a toast.
    if !refusal.form.has_errors() && !instance_form.has_errors() {
        show_flashes(cx);
    }
    cx.new_entity(|_| SettingsScreen {
        viewer,
        data,
        error,
        open,
        value,
        secret: String::new(),
        confirmation: String::new(),
        password: String::new(),
        refusal,
        busy: false,
        instance,
        instance_refusal: Refusal {
            form: instance_form,
            message: None,
        },
        instance_busy: false,
    })
}

impl SettingsScreen {
    fn open(&mut self, dialog: Dialog) {
        self.open = Some(dialog);
        self.value = match dialog {
            Dialog::Email => self
                .viewer
                .as_ref()
                .and_then(Viewer::user)
                .map(|user| user.email.clone())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.secret.clear();
        self.confirmation.clear();
        self.password.clear();
        self.refusal = Refusal::default();
        self.busy = false;
    }

    fn close(&mut self) {
        if !self.busy {
            self.open = None;
            self.password.clear();
            self.secret.clear();
            self.confirmation.clear();
        }
    }

    fn refused(&mut self, refusal: Refusal) {
        self.busy = false;
        self.password.clear();
        self.secret.clear();
        self.confirmation.clear();
        self.refusal = refusal;
    }

    /// Sends the form of the open dialog.
    fn send(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Some(dialog)) = (self.viewer.clone(), self.open) else {
            return;
        };
        if viewer.user().is_none() {
            return;
        }
        if self.busy {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        let password = json!(self.password);
        match dialog {
            Dialog::Email => {
                let input =
                    kit::input([("email", json!(self.value)), ("currentPassword", password)]);
                kit::submit(
                    cx,
                    viewer,
                    move |viewer, browser| async move {
                        let Some(user) = viewer.user().cloned() else {
                            return kit::signed_out();
                        };
                        crate::routes::settings::update_email(
                            State(viewer.state.clone()),
                            browser.session,
                            CurrentUser(user),
                            OriginalUri("/settings/email".parse().unwrap_or_default()),
                            HeaderMap::new(),
                            Input(input),
                        )
                        .await
                        .into_response()
                    },
                    Self::refused,
                );
            }
            Dialog::Password => {
                let input = kit::input([
                    ("currentPassword", password),
                    ("newPassword", json!(self.secret)),
                    ("passwordConfirmation", json!(self.confirmation)),
                ]);
                kit::submit(
                    cx,
                    viewer,
                    move |viewer, browser| async move {
                        let Some(user) = viewer.user().cloned() else {
                            return kit::signed_out();
                        };
                        crate::routes::settings::update_password(
                            State(viewer.state.clone()),
                            browser.session,
                            CurrentUser(user),
                            OriginalUri("/settings/password".parse().unwrap_or_default()),
                            HeaderMap::new(),
                            Input(input),
                        )
                        .await
                        .into_response()
                    },
                    Self::refused,
                );
            }
            Dialog::AuthenticatorOff => {
                let input = kit::input([("currentPassword", password)]);
                kit::submit(
                    cx,
                    viewer,
                    move |viewer, browser| async move {
                        let Some(user) = viewer.user().cloned() else {
                            return kit::signed_out();
                        };
                        crate::routes::two_factor::disable(
                            State(viewer.state.clone()),
                            browser.session,
                            CurrentUser(user),
                            HeaderMap::new(),
                            Input(input),
                        )
                        .await
                        .into_response()
                    },
                    Self::refused,
                );
            }
            Dialog::RemovePasskey(id) => {
                let input = kit::input([("currentPassword", password)]);
                kit::submit(
                    cx,
                    viewer,
                    move |viewer, browser| async move {
                        let Some(user) = viewer.user().cloned() else {
                            return kit::signed_out();
                        };
                        crate::routes::passkeys::destroy(
                            State(viewer.state.clone()),
                            browser.session,
                            CurrentUser(user),
                            HeaderMap::new(),
                            Path(id.to_string()),
                            Input(input),
                        )
                        .await
                        .into_response()
                    },
                    Self::refused,
                );
            }
            Dialog::AddPasskey => self.add_passkey(viewer, cx),
            Dialog::Backup => self.export_backup(viewer, cx),
        }
    }

    /// The server checks the name and the password and says what the
    /// passkey signs; the browser asks the person for one; the server
    /// checks what it made. The challenge stays in this session between
    /// the two requests.
    fn add_passkey(&mut self, viewer: Viewer, cx: &mut Context<Self>) {
        if viewer.user().is_none() {
            return;
        }
        let mut input = kit::input([("currentPassword", json!(self.password))]);
        if !self.value.trim().is_empty() {
            input.insert("name".into(), json!(self.value.trim()));
        }
        let here = kit::here(cx).unwrap_or_else(|| "/settings".into());
        cx.spawn(async move |this, cx| {
            // Each step reads the account again: the socket may be older
            // than a sign-out or a new password.
            let asked = cx
                .background(move || {
                    let viewer = viewer.current()?;
                    let user = viewer.user()?.clone();
                    let browser = viewer.browser();
                    let response = viewer.block_on(crate::routes::passkeys::options(
                        State(viewer.state.clone()),
                        browser.session.clone(),
                        CurrentUser(user),
                        Input(input),
                    ));
                    let answer = viewer.block_on(Answer::read(response.into_response()));
                    Some((viewer, browser, answer))
                })
                .await;
            let Some((viewer, browser, answer)) = asked else {
                kit::reload(&cx, here);
                return;
            };
            if answer.status != StatusCode::OK {
                let refusal = match kit::outcome(&viewer, &browser, &answer) {
                    kit::Outcome::Refused(form) => Refusal {
                        form,
                        message: None,
                    },
                    kit::Outcome::Failed(message) => Refusal {
                        message: Some(message),
                        ..Refusal::default()
                    },
                    kit::Outcome::Go(..) => Refusal {
                        message: Some("Passkeys are not available".into()),
                        ..Refusal::default()
                    },
                };
                cx.update_entity(&this, |screen: &mut SettingsScreen, _| {
                    screen.refused(refusal)
                });
                return;
            }
            let created = match cx.webauthn_create(answer.body).await {
                Ok(created) => created,
                Err(error) => {
                    cx.update_entity(&this, |screen: &mut SettingsScreen, _| {
                        screen.refused(Refusal {
                            message: Some(format!("No passkey was added: {error}")),
                            ..Refusal::default()
                        })
                    });
                    return;
                }
            };
            let done = cx
                .background(move || {
                    let Some((viewer, user)) = viewer
                        .current()
                        .and_then(|viewer| Some((viewer.clone(), viewer.user()?.clone())))
                    else {
                        return kit::Outcome::Go(Vec::new(), here);
                    };
                    let response = viewer.block_on(crate::routes::passkeys::store(
                        State(viewer.state.clone()),
                        browser.session.clone(),
                        CurrentUser(user),
                        HeaderMap::new(),
                        Input(flatten_registration(&created)),
                    ));
                    let answer = viewer.block_on(Answer::read(response.into_response()));
                    kit::outcome(&viewer, &browser, &answer)
                })
                .await;
            let refusal = match done {
                kit::Outcome::Go(cookies, location) => {
                    match set_cookies_and_open(&cx, cookies, location).await {
                        Ok(()) => return,
                        Err(error) => Refusal {
                            message: Some(error),
                            ..Refusal::default()
                        },
                    }
                }
                kit::Outcome::Refused(form) => Refusal {
                    form,
                    message: None,
                },
                kit::Outcome::Failed(message) => Refusal {
                    message: Some(message),
                    ..Refusal::default()
                },
            };
            cx.update_entity(&this, |screen: &mut SettingsScreen, _| {
                screen.refused(refusal)
            });
        });
    }

    /// The backup comes back as a file, which the browser saves while the
    /// screen stays where it is.
    fn export_backup(&mut self, viewer: Viewer, cx: &mut Context<Self>) {
        if viewer.user().is_none() || !viewer.page.super_admin {
            self.busy = false;
            return;
        }
        let here = kit::here(cx).unwrap_or_else(|| "/settings".into());
        let input = kit::input([
            ("password", json!(self.secret)),
            ("passwordConfirmation", json!(self.confirmation)),
            ("currentPassword", json!(self.password)),
        ]);
        cx.spawn(async move |this, cx| {
            let done = cx
                .background(move || {
                    // The password checked and the right checked are the
                    // account's of now, never the handshake's.
                    let Some((viewer, user)) = viewer
                        .current()
                        .and_then(|viewer| Some((viewer.clone(), viewer.user()?.clone())))
                    else {
                        return Err(None);
                    };
                    let browser = viewer.browser();
                    let response = viewer.block_on(async {
                        if let Err(refused) = kit::super_admin_right(&viewer, &browser).await {
                            return *refused;
                        }
                        crate::routes::backup::export(
                            State(viewer.state.clone()),
                            browser.session.clone(),
                            CurrentUser(user),
                            HeaderMap::new(),
                            Input(input),
                        )
                        .await
                        .into_response()
                    });
                    let file = response
                        .headers()
                        .get(CONTENT_DISPOSITION)
                        .and_then(|value| value.to_str().ok())
                        .and_then(|value| value.split("filename=\"").nth(1))
                        .and_then(|rest| rest.split('"').next())
                        .map(str::to_string);
                    match file {
                        Some(name) if response.status() == StatusCode::OK => {
                            let bytes = viewer.block_on(to_bytes(response.into_body(), usize::MAX));
                            match bytes {
                                Ok(bytes) => Ok((name, bytes.to_vec())),
                                Err(_) => Err(Some(Refusal {
                                    message: Some("The backup could not be written".into()),
                                    ..Refusal::default()
                                })),
                            }
                        }
                        _ => {
                            let answer = viewer.block_on(Answer::read(response));
                            Err(Some(match kit::outcome(&viewer, &browser, &answer) {
                                kit::Outcome::Refused(form) => Refusal {
                                    form,
                                    message: None,
                                },
                                kit::Outcome::Failed(message) => Refusal {
                                    message: Some(message),
                                    ..Refusal::default()
                                },
                                kit::Outcome::Go(..) => Refusal {
                                    message: Some("The backup could not be exported".into()),
                                    ..Refusal::default()
                                },
                            }))
                        }
                    }
                })
                .await;
            match done {
                Ok((name, bytes)) => {
                    let saved = cx.save_file(SaveFile::bytes(bytes, name)).await;
                    cx.update_entity(&this, |screen: &mut SettingsScreen, cx| {
                        screen.busy = false;
                        match saved {
                            Ok(_) => {
                                screen.close();
                                prism::ui::show_toast(cx, prism::ui::toast("Backup exported"));
                            }
                            Err(error) => screen.refused(Refusal {
                                message: Some(error.to_string()),
                                ..Refusal::default()
                            }),
                        }
                    });
                }
                Err(Some(refusal)) => {
                    cx.update_entity(&this, |screen: &mut SettingsScreen, _| {
                        screen.refused(refusal)
                    });
                }
                Err(None) => kit::reload(&cx, here),
            }
        });
    }

    fn save_instance(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if viewer.user().is_none() {
            return;
        }
        if self.instance_busy || !viewer.page.super_admin {
            return;
        }
        self.instance_busy = true;
        let input = self.instance.input();
        kit::submit(
            cx,
            viewer,
            move |viewer, browser| async move {
                let Some(user) = viewer.user().cloned() else {
                    return kit::signed_out();
                };
                if let Err(refused) = kit::super_admin_right(&viewer, &browser).await {
                    return *refused;
                }
                crate::routes::settings::update_mcp_logging(
                    State(viewer.state.clone()),
                    browser.session,
                    CurrentUser(user),
                    OriginalUri("/settings/mcp-logging".parse().unwrap_or_default()),
                    HeaderMap::new(),
                    Input(input),
                )
                .await
                .into_response()
            },
            |screen: &mut Self, refusal| {
                screen.instance_busy = false;
                screen.instance_refusal = refusal;
            },
        );
    }
}

/// `RegistrationResponseJSON` as `POST /settings/passkeys` reads it: the id
/// and the two fields of the response, base64url.
fn flatten_registration(created: &str) -> Map<String, Value> {
    let parsed: Value = serde_json::from_str(created).unwrap_or_default();
    let mut input = Map::new();
    if let Some(id) = parsed.get("id") {
        input.insert("id".into(), id.clone());
    }
    for field in ["clientDataJSON", "attestationObject"] {
        if let Some(value) = parsed
            .get("response")
            .and_then(|response| response.get(field))
        {
            input.insert(field.into(), value.clone());
        }
    }
    input
}

fn secondary(label_: &str) -> Div {
    pill(label_, Look::Secondary, None)
}

fn account_section(viewer: &Viewer, cx: &mut Context<SettingsScreen>) -> Option<Div> {
    let user = viewer.user()?;
    let name = user
        .full_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or("Not set");
    Some(section(
        "account",
        "My account",
        None,
        "Update the credentials used to sign in to MyMCPs.",
        card()
            .child(detail_row("Name", name, None))
            .child(detail_row(
                "Email",
                user.email.clone(),
                Some(
                    secondary("Change email")
                        .attr("data-action", "change-email")
                        .on_click(cx.listener(|this, _, _| this.open(Dialog::Email))),
                ),
            ))
            .child(
                detail_row(
                    "Password",
                    "Change your password whenever you need to secure your account.",
                    Some(
                        secondary("Change password")
                            .attr("data-action", "change-password")
                            .on_click(cx.listener(|this, _, _| this.open(Dialog::Password))),
                    ),
                )
                .border_bottom(0., color::border_secondary()),
            ),
    ))
}

fn protection_section(viewer: &Viewer, data: &Data, cx: &mut Context<SettingsScreen>) -> Div {
    let since = viewer.user().and_then(|user| {
        user.two_factor_confirmed_at
            .filter(|_| user.has_authenticator())
    });
    let protected = since.is_some() || !data.passkeys.is_empty();
    let authenticator = match since {
        Some(since) => detail_row(
            "Authenticator app",
            format!(
                "On since {}. A 6-digit code is asked after your password.",
                kit::date(viewer, since)
            ),
            Some(
                secondary("Turn off")
                    .attr("data-action", "authenticator-off")
                    .on_click(cx.listener(|this, _, _| this.open(Dialog::AuthenticatorOff))),
            ),
        ),
        None => detail_row(
            "Authenticator app",
            "An app such as 1Password, Google Authenticator or Authy shows a 6-digit code, asked after your password.",
            Some(
                link_pill("Set up", "/settings/two-factor", Look::Secondary, None)
                    .attr("data-action", "authenticator-setup"),
            ),
        ),
    };
    let mut content = card().attr("data-card", "protection").child(authenticator);
    for passkey in &data.passkeys {
        let id = passkey.id;
        let used = match passkey.last_used_at {
            Some(used) => format!("last used {}.", kit::date(viewer, used)),
            None => "never used.".into(),
        };
        content = content.child(
            detail_row(
                passkey.name.clone(),
                format!(
                    "Passkey added {}, {used}",
                    kit::date(viewer, passkey.created_at)
                ),
                Some(
                    secondary("Remove")
                        .attr("data-action", "remove-passkey")
                        .accessibility_label(format!("Remove {}", passkey.name))
                        .on_click(
                            cx.listener(move |this, _, _| this.open(Dialog::RemovePasskey(id))),
                        ),
                ),
            )
            .attr("data-passkey", id.to_string()),
        );
    }
    content = content.child(
        detail_row(
            "Passkeys",
            "Sign in with your fingerprint, your face or a security key. A passkey works without your password, and in place of a code.",
            Some(
                secondary("Add passkey")
                    .attr("data-action", "add-passkey")
                    .on_click(cx.listener(|this, _, _| this.open(Dialog::AddPasskey))),
            ),
        )
        .when(!protected, |row| row.border_bottom(0., color::border_secondary())),
    );
    if protected {
        content = content.child(
            detail_row(
                "Recovery codes",
                format!(
                    "{} of {RECOVERY_CODES} left. Each one signs you in once, when you have neither your app nor a passkey at hand.",
                    data.recovery_codes_left
                ),
                Some(link_pill(
                    "New codes",
                    "/settings/recovery-codes",
                    Look::Secondary,
                    None,
                )),
            )
            .border_bottom(0., color::border_secondary()),
        );
    }
    section(
        "protection",
        "Sign-in protection",
        None,
        "Ask for more than your password when you sign in: a code of an authenticator app, or a passkey.",
        content,
    )
}

fn log_level_label(level: McpLogLevel) -> &'static str {
    match level {
        McpLogLevel::Off => "Off",
        McpLogLevel::Metadata => "Metadata",
        McpLogLevel::Arguments => "Metadata + arguments",
        McpLogLevel::Responses => "Metadata + arguments + responses",
    }
}

/// A choice of the tool mode (`.option-card`): a radio, its title and what
/// it does.
fn option_card(
    value: &'static str,
    title: &str,
    description: &str,
    current: &str,
    cx: &mut Context<SettingsScreen>,
) -> Div {
    let chosen = current == value;
    div()
        .attr("data-tool-mode", value)
        .flex_row()
        .items_start()
        .gap(12.)
        .flex_1()
        .min_w(220.)
        .p(16.)
        .rounded(12.)
        .border(if chosen { 2. } else { 1. })
        .border_color(if chosen {
            color::border_focus()
        } else {
            color::border()
        })
        .bg(if chosen {
            color::surface_secondary()
        } else {
            color::surface()
        })
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Radio)
        .accessibility_label(title.to_string())
        .accessibility_checked(chosen)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(18.)
                .mt(1.)
                .rounded(999.)
                .border(if chosen { 5. } else { 1.5 })
                .border_color(if chosen {
                    color::brand()
                } else {
                    color::border_control()
                })
                .bg(color::input())
                .accessibility_hidden(),
        )
        .child(
            div()
                .flex_col()
                .gap(2.)
                .flex_1()
                .min_w(0.)
                .child(
                    text(title.to_string())
                        .text_size(14.)
                        .line_height(20.)
                        .medium()
                        .text_color(color::text()),
                )
                .child(
                    text(description.to_string())
                        .text_size(13.)
                        .line_height(20.)
                        .text_color(color::text_secondary()),
                ),
        )
        .on_click(cx.listener(move |this, _, _| this.instance.tool_mode = value.to_string()))
}

fn instance_section(screen: &SettingsScreen, cx: &mut Context<SettingsScreen>) -> Div {
    let values = &screen.instance;
    let form = &screen.instance_refusal.form;
    let levels: Vec<&str> = McpLogLevel::ALL
        .iter()
        .map(|level| log_level_label(*level))
        .collect();
    let level = McpLogLevel::ALL
        .iter()
        .position(|level| level.as_str() == values.log_level);
    let mut body = div().flex_col().gap(20.).p(20.);
    if form.has_errors() || screen.instance_refusal.message.is_some() {
        let count = form.error_count();
        body = body.child(
            banner(
                Tone::Critical,
                "The instance settings were not saved",
                Some(match (&screen.instance_refusal.message, count) {
                    (Some(message), _) => message.clone(),
                    (None, 1) => "Check the field marked below, then save again.".into(),
                    (None, count) => {
                        format!("Check the {count} fields marked below, then save again.")
                    }
                }),
            )
            .accessibility_role(prism::Role::Alert),
        );
    }
    let tool_mode = div()
        .flex_col()
        .gap(8.)
        .attr("data-field", "gatewayToolMode")
        .accessibility_role(prism::Role::RadioGroup)
        .accessibility_label("Default MCP tool mode")
        .child(
            text("Default MCP tool mode")
                .text_size(13.)
                .line_height(20.)
                .medium()
                .text_color(color::text()),
        )
        .child(
            text("Used when a client does not send X-MyMCPs-Tool-Mode. A request header always overrides this default.")
                .text_size(12.)
                .line_height(16.)
                .text_color(color::text_secondary()),
        )
        .child(
            div()
                .flex_row()
                .flex_wrap()
                .gap(12.)
                .child(option_card(
                    "eager",
                    "Eager",
                    "Expose every allowed upstream tool in tools/list.",
                    &values.tool_mode,
                    cx,
                ))
                .child(option_card(
                    "lazy",
                    "Lazy",
                    "Expose only list_mcps, tool_search, and call_tool until tools are requested.",
                    &values.tool_mode,
                    cx,
                )),
        )
        .when_some(form.error("gatewayToolMode").map(str::to_string), |group, error| {
            group.child(
                text(error)
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_critical()),
            )
        });
    body = body.child(tool_mode).child(banner(
        Tone::Warning,
        "Arguments and responses can contain sensitive data",
        Some("Argument and response capture stores exact MCP JSON without redaction. Tool responses may contain secrets, personal data, or large payloads.".into()),
    ));
    let level_picker = picker(levels, level)
        .accessibility_label("Call logging level")
        .w_full()
        .px(12.)
        .py(7.)
        .line_height(20.)
        .text_size(14.)
        .rounded(8.)
        .border(1.)
        .border_color(color::border_control())
        .bg(color::input())
        .text_color(color::text())
        .on_change(cx.listener(|this, e: &prism::ChangeEvent, _| {
            if let Some(level) = McpLogLevel::ALL.get(e.index()) {
                this.instance.log_level = level.as_str().to_string();
            }
        }));
    let retention =
        div()
            .flex_row()
            .items_center()
            .gap(8.)
            .child(
                text_box(
                    values.retention_days.clone(),
                    form.error("mcpLogRetentionDays").is_some(),
                )
                .keyboard(prism::Keyboard::Number)
                .accessibility_label("Log retention in days")
                .flex_1()
                .on_input(cx.listener(|this, e: &InputEvent, _| {
                    this.instance.retention_days = e.value.clone()
                })),
            )
            .child(
                text("days")
                    .text_size(14.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            );
    body = body.child(
        div()
            .flex_row()
            .flex_wrap()
            .gap(16.)
            .child(
                field(
                    "Call logging level",
                    false,
                    level_picker,
                    form.error("mcpLogLevel"),
                    Some("Changes apply to future tool calls only."),
                )
                .flex_1()
                .min_w(240.),
            )
            .child(
                field(
                    "Log retention",
                    false,
                    retention,
                    form.error("mcpLogRetentionDays"),
                    Some("Records older than this are deleted."),
                )
                .flex_1()
                .min_w(240.),
            ),
    );
    body = body
        .child(setting_row(
            "Allow registration",
            "Anyone who reaches this instance can create an account, with a team of its own. Off: an invite is the only way in.",
            switch(
                "Allow registration",
                values.registration,
                cx.listener(|this, _, _| this.instance.registration = !this.instance.registration),
            )
            .attr("data-setting", "registrationEnabled"),
        ))
        .child(setting_row(
            "Allow npm MCPs",
            "Teams can add MCPs that run an npm package on this server. Off: no package is installed, started or updated, and agents do not see the npm MCPs that exist.",
            switch(
                "Allow npm MCPs",
                values.npm,
                cx.listener(|this, _, _| this.instance.npm = !this.instance.npm),
            )
            .attr("data-setting", "npmEnabled"),
        ))
        .child(setting_row(
            "Auto-update npm MCPs",
            "Installs the latest version of npm MCPs that already track latest. Pinned versions are never changed.",
            switch(
                "Auto-update npm MCPs",
                values.auto_update,
                cx.listener(|this, _, _| this.instance.auto_update = !this.instance.auto_update),
            )
            .attr("data-setting", "mcpAutoUpdateEnabled"),
        ))
        .when_some(form.error("mcpAutoUpdateEnabled").map(str::to_string), |body, error| {
            body.child(
                text(error)
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_critical()),
            )
        })
        .child(
            div().flex_row().child(
                field(
                    "Auto-update schedule",
                    false,
                    text_box(values.cron.clone(), form.error("mcpAutoUpdateCron").is_some())
                        .placeholder(DEFAULT_MCP_AUTO_UPDATE_CRON)
                        .font_mono()
                        .autocorrect(false)
                        .accessibility_label("Auto-update schedule")
                        .on_input(cx.listener(|this, e: &InputEvent, _| {
                            this.instance.cron = e.value.clone()
                        })),
                    form.error("mcpAutoUpdateCron"),
                    Some("5-field cron in UTC. Default is every day at 02:00."),
                )
                .flex_1()
                .max_w(360.),
            ),
        );
    let save = action(
        pill(
            if screen.instance_busy {
                "Saving…"
            } else {
                "Save instance settings"
            },
            Look::Primary,
            None,
        )
        .attr("data-action", "save-instance"),
        screen.instance_busy,
        cx.listener(|this, _, cx| this.save_instance(cx)),
    );
    section(
        "instance",
        "My instance",
        Some("Super admin"),
        "Configure settings that apply to everyone using this MyMCPs instance.",
        card().attr("data-form", "instance").child(body).child(
            div()
                .flex_row()
                .justify_end()
                .px(20.)
                .py(14.)
                .border_top(1., color::border_secondary())
                .child(save),
        ),
    )
}

fn backup_section(cx: &mut Context<SettingsScreen>) -> Div {
    section(
        "backup",
        "Backup",
        Some("Super admin"),
        "Export everything this instance stores to one encrypted file. Import it on the setup screen of a new instance.",
        card().child(
            detail_row(
                "Export backup",
                "Users, MCPs with their credentials, access tokens, call logs and settings.",
                Some(
                    secondary("Export backup")
                        .attr("data-action", "export-backup")
                        .on_click(cx.listener(|this, _, _| this.open(Dialog::Backup))),
                ),
            )
            .border_bottom(0., color::border_secondary()),
        ),
    )
}

/// The open dialog.
fn dialog_of(screen: &SettingsScreen, dialog: Dialog, cx: &mut Context<SettingsScreen>) -> Div {
    let form = &screen.refusal.form;
    let busy = screen.busy;
    let password = |label: &str, cx: &mut Context<SettingsScreen>| {
        password_field(
            label,
            &screen.password,
            form.error("currentPassword"),
            Some(PASSWORD_HELP),
            cx.listener(|this, e: &InputEvent, _| this.password = e.value.clone()),
        )
    };
    let submit_label =
        |idle: &'static str, working: &'static str| if busy { working } else { idle };
    let mut body = div().flex_col().gap(16.);
    if let Some(banner) = form_banner(&Refusal {
        form: FormState::default(),
        message: screen.refusal.message.clone(),
    }) {
        body = body.child(banner);
    }
    let (title, subtitle, submit): (String, String, Div) = match dialog {
        Dialog::Email => {
            body = body
                .child(text_field(
                    "New email",
                    &screen.value,
                    form.error("email"),
                    None,
                    cx.listener(|this, e: &InputEvent, _| this.value = e.value.clone()),
                ))
                .child(password("Your password", cx));
            (
                "Change email".into(),
                "Confirm the change with your password".into(),
                pill(submit_label("Save email", "Saving…"), Look::Primary, None),
            )
        }
        Dialog::Password => {
            body = body
                .child(password_field(
                    "Current password",
                    &screen.password,
                    form.error("currentPassword"),
                    None,
                    cx.listener(|this, e: &InputEvent, _| this.password = e.value.clone()),
                ))
                .child(new_password_field(
                    "New password",
                    &screen.secret,
                    form.error("newPassword"),
                    None,
                    cx.listener(|this, e: &InputEvent, _| this.secret = e.value.clone()),
                ))
                .child(new_password_field(
                    "Confirm new password",
                    &screen.confirmation,
                    form.error("passwordConfirmation"),
                    None,
                    cx.listener(|this, e: &InputEvent, _| this.confirmation = e.value.clone()),
                ));
            (
                "Change password".into(),
                "Use between 8 and 32 characters".into(),
                pill(
                    submit_label("Save password", "Saving…"),
                    Look::Primary,
                    None,
                ),
            )
        }
        Dialog::AuthenticatorOff => {
            body = body.child(password("Your password", cx));
            (
                "Turn off the authenticator app?".into(),
                "Signing in no longer asks for a code of the app.".into(),
                critical_pill(submit_label("Turn off", "Turning off…")),
            )
        }
        Dialog::AddPasskey => {
            body = body
                .child(field(
                    "Name",
                    true,
                    text_box(screen.value.clone(), form.error("name").is_some())
                        .accessibility_label("Name")
                        .max_length(120)
                        .autofocus()
                        .on_input(
                            cx.listener(|this, e: &InputEvent, _| this.value = e.value.clone()),
                        ),
                    form.error("name"),
                    Some("To tell your passkeys apart, such as “MacBook” or “YubiKey”."),
                ))
                .child(password("Your password", cx));
            (
                "Add a passkey".into(),
                "Your browser then asks where to keep it: this device, a phone, a password manager or a security key.".into(),
                pill(submit_label("Continue", "Waiting for the passkey…"), Look::Primary, None),
            )
        }
        Dialog::RemovePasskey(id) => {
            let name = screen
                .data
                .as_ref()
                .and_then(|data| data.passkeys.iter().find(|passkey| passkey.id == id))
                .map(|passkey| passkey.name.clone())
                .unwrap_or_else(|| "this passkey".into());
            body = body.child(password("Your password", cx));
            (
                format!("Remove {name}?"),
                "It no longer signs you in. Delete it from the device or the password manager that keeps it as well.".into(),
                critical_pill(submit_label("Remove passkey", "Removing…")),
            )
        }
        Dialog::Backup => {
            body = body
                .child(new_password_field(
                    "Backup password",
                    &screen.secret,
                    form.error("password"),
                    None,
                    cx.listener(|this, e: &InputEvent, _| this.secret = e.value.clone()),
                ))
                .child(new_password_field(
                    "Confirm backup password",
                    &screen.confirmation,
                    form.error("passwordConfirmation"),
                    None,
                    cx.listener(|this, e: &InputEvent, _| this.confirmation = e.value.clone()),
                ))
                .child(password("Your password", cx));
            (
                "Export backup".into(),
                "The file is encrypted with the password you choose. It cannot be opened without it.".into(),
                pill(submit_label("Export backup", "Exporting…"), Look::Primary, None),
            )
        }
    };
    dialog_frame(
        dialog.name(),
        title,
        subtitle,
        body,
        action(
            submit.attr("data-action", "submit"),
            busy,
            cx.listener(|this, _, cx| this.send(cx)),
        ),
        cx.listener(|this, _, _| this.close()),
    )
}

impl Render for SettingsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("Settings");
        };
        let Some(data) = self.data.clone() else {
            let error = self.error.clone().unwrap_or_default();
            return app_screen(
                &viewer,
                "/settings",
                "Settings",
                div().child(banner(Tone::Critical, error, None)),
                cx,
            );
        };
        let mut content = div().flex_col().gap(32.).child(page_header(
            "Settings",
            "Manage your account and this MyMCPs instance.",
        ));
        if let Some(account) = account_section(&viewer, cx) {
            content = content.child(account);
        }
        content = content.child(protection_section(&viewer, &data, cx));
        if data.instance.is_some() && viewer.page.super_admin {
            content = content
                .child(instance_section(self, cx))
                .child(backup_section(cx));
        }
        let overlay = self.open.map(|dialog| dialog_of(self, dialog, cx));
        let open = overlay.is_some();
        let close = cx.listener(|this, _, _| this.close());
        content = content.child(modal(cx, overlay.unwrap_or_else(div), open, close));
        app_screen(&viewer, "/settings", "Settings", content, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_a_passkey_registration() {
        let input = flatten_registration(
            r#"{"id":"abc","rawId":"abc","type":"public-key","response":{"clientDataJSON":"c","attestationObject":"a","transports":["internal"]}}"#,
        );
        assert_eq!(
            Value::Object(input),
            json!({"id": "abc", "clientDataJSON": "c", "attestationObject": "a"})
        );
    }

    #[test]
    fn posts_a_switch_that_is_off_as_nothing() {
        let form = InstanceForm {
            tool_mode: "lazy".into(),
            log_level: "metadata".into(),
            retention_days: " 30 ".into(),
            auto_update: false,
            cron: "0 2 * * *".into(),
            registration: true,
            npm: false,
        };
        let input = form.input();
        assert_eq!(input.get("registrationEnabled"), Some(&json!("on")));
        assert!(!input.contains_key("npmEnabled"));
        assert!(!input.contains_key("mcpAutoUpdateEnabled"));
        assert_eq!(input.get("mcpLogRetentionDays"), Some(&json!("30")));
    }
}
