//! Sign-in protection that has a screen of its own: `/settings/two-factor`,
//! where an authenticator app gets its secret (a QR code, or a key to type)
//! and proves it has it; `/settings/recovery-codes`, which shows the codes
//! just made, once, or makes new ones; and `/login/two-factor`, the second
//! step of a sign-in, answered with a code or a passkey. Each form goes
//! through the handler of its route: `POST /settings/two-factor`, `POST
//! /settings/recovery-codes`, `POST /login/two-factor`, and the passkey
//! sign-in of `POST /login/passkey/options` then `/login/passkey`.

use std::fmt::Write;

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, StatusCode};
use mymcps_core::crypto::totp;
use mymcps_core::models::{Passkey, RECOVERY_CODES, RecoveryCode};
use prism::prelude::*;
use prism::{Div, InputEvent, Params, svg};
use serde_json::json;

use crate::auth::{Auth, CurrentUser};
use crate::client_ip::ClientIp;
use crate::error::AppError;
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer, set_cookies_and_open};
use crate::live::chrome::{
    Look, Tone, app_screen, banner, card, color, link_pill, link_to, page_header, pill,
    show_flashes,
};
use crate::live::kit::{
    self, Need, PASSWORD_HELP, Refusal, action, block_button, field, form_banner, password_field,
    text_box,
};
use crate::redirect::redirect_to;
use crate::routes::passkeys::ISSUER;
use crate::routes::two_factor::{
    flashed_recovery_codes, pending_sign_in, setup_secret, shown_secret,
};
use crate::session::Session;
use crate::state::AppState;

// --- Gates ---------------------------------------------------------------------

/// `GET /settings/two-factor`: an account that has an app already goes back
/// to Settings. Otherwise this browser gets the secret the screen shows, in
/// its session, where it stays until a code proves the app has it.
pub async fn prepare_setup(request: Request, next: Next) -> Response {
    let user = request
        .extensions()
        .get::<Auth>()
        .and_then(|auth| auth.user.clone());
    let session = request.extensions().get::<Session>().cloned();
    if let (Some(user), Some(session)) = (user, session) {
        if user.has_authenticator() {
            return redirect_to("/settings");
        }
        setup_secret(&session);
    }
    next.run(request).await
}

/// `GET /settings/recovery-codes`: the codes just made, or the form that
/// makes new ones for an account that has a protection. Any other account
/// goes back to Settings.
pub async fn check_recovery_codes(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let user = request
        .extensions()
        .get::<Auth>()
        .and_then(|auth| auth.user.clone());
    let session = request.extensions().get::<Session>().cloned();
    if let (Some(user), Some(session)) = (user, session)
        && flashed_recovery_codes(&session.flashed_values()).is_none()
    {
        match user.is_protected(&*state.core.db).await {
            Ok(true) => {}
            Ok(false) => return redirect_to("/settings"),
            Err(error) => return AppError::from(error).into_response(),
        }
    }
    next.run(request).await
}

/// `GET /login/two-factor`: only after a password that was right, a moment
/// ago, in this browser.
pub async fn check_second_step(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let session = request
        .extensions()
        .get::<Session>()
        .cloned()
        .unwrap_or_default();
    match pending_sign_in(&state, &session).await {
        Ok(Some(_)) => next.run(request).await,
        Ok(None) => redirect_to("/login"),
        Err(error) => AppError::from(error).into_response(),
    }
}

// --- The QR code ---------------------------------------------------------------

/// A QR code as one SVG path, dark on a light square whatever the theme:
/// what a camera reads.
fn qr_document(text: &str) -> Option<String> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    // The margin a reader needs around the code, in modules.
    const QUIET: usize = 4;
    let width = code.width();
    let modules = code.to_colors();
    let mut path = String::new();
    for (y, row) in modules.chunks(width).enumerate() {
        let mut x = 0;
        while x < width {
            let start = x;
            while x < width && row[x] == qrcode::Color::Dark {
                x += 1;
            }
            if x > start {
                // One rectangle for a run of dark modules.
                let _ = write!(
                    path,
                    "M{} {}h{}v1h-{}z",
                    start + QUIET,
                    y + QUIET,
                    x - start,
                    x - start
                );
            }
            x += 1;
        }
    }
    let size = width + 2 * QUIET;
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {size} {size}\" shape-rendering=\"crispEdges\">\
         <rect width=\"{size}\" height=\"{size}\" fill=\"#ffffff\"/><path fill=\"#0b0f12\" d=\"{path}\"/></svg>"
    ))
}

/// A secret as an app shows it and as people type it: in groups of four.
fn spaced(secret: &str) -> String {
    secret
        .as_bytes()
        .chunks(4)
        .map(String::from_utf8_lossy)
        .collect::<Vec<_>>()
        .join(" ")
}

/// A step of a card (`.step`): its number, its title, what it holds.
fn step(number: usize, title: &str, content: Div) -> Div {
    div()
        .attr("data-step", number.to_string())
        .flex_row()
        .items_start()
        .gap(16.)
        .min_w(0.)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(28.)
                .rounded(999.)
                .bg(color::chip_active())
                .child(
                    text(number.to_string())
                        .text_size(13.)
                        .line_height(20.)
                        .semibold()
                        .text_color(color::text_chip_active()),
                ),
        )
        .child(
            div()
                .flex_col()
                .gap(12.)
                .flex_1()
                .min_w(0.)
                .pt(4.)
                .child(
                    text(title.to_string())
                        .heading(3)
                        .text_size(14.)
                        .line_height(20.)
                        .semibold()
                        .text_color(color::text()),
                )
                .child(content),
        )
}

/// A value to copy (`.copy-field`): monospace, with its copy button.
fn copy_field(name: &str, shown: String, copied: String, label: &str) -> Div {
    div()
        .attr("data-copy-field", name)
        .flex_row()
        .items_center()
        .gap(8.)
        .min_w(0.)
        .pl(12.)
        .pr(4.)
        .py(4.)
        .rounded(8.)
        .border(1.)
        .border_color(color::border())
        .bg(color::surface_secondary())
        .child(
            text(shown)
                .flex_1()
                .min_w(0.)
                .text_size(13.)
                .line_height(20.)
                .font_mono()
                .text_color(color::text()),
        )
        .child(kit::copy_button(label, copied))
}

// --- `/settings/two-factor` ----------------------------------------------------

pub struct SetupScreen {
    viewer: Option<Viewer>,
    secret: Option<String>,
    code: String,
    password: String,
    refusal: Refusal,
    busy: bool,
}

pub fn setup(cx: &mut App, _: &Params) -> Entity<SetupScreen> {
    let viewer = kit::admit(cx, Need::SignedIn);
    let secret = viewer
        .as_ref()
        .and_then(|viewer| shown_secret(&Session::from_values(viewer.session.clone())));
    // An account that has an app already, or a key that expired: the
    // server answers (Settings, or a new key).
    if viewer.is_some() && secret.is_none() && kit::is_live(cx) {
        cx.open_url("/settings/two-factor");
    }
    let refusal = Refusal {
        form: cx
            .page_request_context::<Viewer>()
            .map(|viewer| viewer.form.clone())
            .unwrap_or_default(),
        message: None,
    };
    if !refusal.form.has_errors() {
        show_flashes(cx);
    }
    cx.new_entity(|_| SetupScreen {
        viewer,
        secret,
        code: String::new(),
        password: String::new(),
        refusal,
        busy: false,
    })
}

impl SetupScreen {
    fn turn_on(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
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
        let input = kit::input([
            ("code", json!(self.code.trim())),
            ("currentPassword", json!(self.password)),
        ]);
        kit::submit(
            cx,
            viewer,
            move |viewer, browser| async move {
                let Some(user) = viewer.user().cloned() else {
                    return kit::signed_out();
                };
                crate::routes::two_factor::enable(
                    State(viewer.state.clone()),
                    browser.session,
                    CurrentUser(user),
                    Input(input),
                )
                .await
                .into_response()
            },
            |screen: &mut Self, refusal| {
                screen.busy = false;
                screen.password.clear();
                screen.refusal = refusal;
            },
        );
    }
}

impl Render for SetupScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("Authenticator app");
        };
        let path = "/settings/two-factor";
        let Some(secret) = self.secret.clone() else {
            return app_screen(&viewer, path, "Authenticator app", div(), cx);
        };
        let account = viewer
            .user()
            .map(|user| user.email.clone())
            .unwrap_or_default();
        let uri = totp::provisioning_uri(ISSUER, &account, &secret);
        let form = &self.refusal.form;
        let qr = qr_document(&uri).map(|document| {
            div()
                .attr("data-qr", "")
                .flex_row()
                .self_start()
                .p(8.)
                .rounded(12.)
                .bg(prism::rgb(0xffffff))
                .border(1.)
                .border_color(color::border())
                .child(
                    svg(document)
                        .w(176.)
                        .h(176.)
                        .accessibility_label("QR code of the authenticator secret"),
                )
        });
        let scan = div()
            .flex_col()
            .gap(12.)
            .child(
                text("1Password, Google Authenticator, Authy and most password managers read it.")
                    .text_size(13.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            )
            .when_some(qr, |content, qr| content.child(qr))
            .child(
                text("Or type this key in the app:")
                    .text_size(13.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            )
            .child(copy_field(
                "secret",
                spaced(&secret),
                secret.clone(),
                "Copy the key",
            ));
        let code = field(
            "6-digit code",
            false,
            text_box(self.code.clone(), form.error("code").is_some())
                .keyboard(prism::Keyboard::Number)
                .attr("autocomplete", "one-time-code")
                .max_length(16)
                .accessibility_label("6-digit code")
                .on_input(cx.listener(|this, e: &InputEvent, _| this.code = e.value.clone()))
                .on_submit(cx.listener(|this, _, cx| this.turn_on(cx))),
            form.error("code"),
            None,
        )
        .max_w(240.);
        let password = password_field(
            "Your password",
            &self.password,
            form.error("currentPassword"),
            Some(PASSWORD_HELP),
            cx.listener(|this, e: &InputEvent, _| this.password = e.value.clone()),
        )
        .max_w(360.);
        let mut body = div().flex_col().gap(28.).p(24.);
        if let Some(message) = self.refusal.message.clone() {
            body = body.child(
                banner(Tone::Critical, message, None).accessibility_role(prism::Role::Alert),
            );
        }
        body = body
            .child(step(1, "Scan this code with your app", scan))
            .child(step(2, "Type the code the app shows", div().child(code)))
            .child(step(3, "Confirm it is you", div().child(password)));
        let busy = self.busy;
        let footer = div()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(8.)
            .px(24.)
            .py(14.)
            .border_top(1., color::border_secondary())
            .child(link_pill("Cancel", "/settings", Look::Secondary, None))
            .child(action(
                pill(
                    if busy { "Turning on…" } else { "Turn on" },
                    Look::Primary,
                    None,
                )
                .attr("data-action", "turn-on"),
                busy,
                cx.listener(|this, _, cx| this.turn_on(cx)),
            ));
        let content = div()
            .flex_col()
            .gap(24.)
            .w_full()
            .max_w(720.)
            .child(page_header(
                "Set up an authenticator app",
                "Once it is on, signing in asks for your password, then for a code of the app.",
            ))
            .child(
                card()
                    .attr("data-card", "authenticator")
                    .child(body)
                    .child(footer),
            );
        app_screen(&viewer, path, "Authenticator app", content, cx)
    }
}

// --- `/settings/recovery-codes` ------------------------------------------------

pub struct RecoveryCodesScreen {
    viewer: Option<Viewer>,
    /// The codes just made, shown this once.
    codes: Option<Vec<String>>,
    left: i64,
    password: String,
    refusal: Refusal,
    busy: bool,
}

pub fn recovery_codes(cx: &mut App, _: &Params) -> Entity<RecoveryCodesScreen> {
    let viewer = kit::admit(cx, Need::SignedIn);
    let codes = flashed_recovery_codes(&kit::page_flashed(cx));
    let left = viewer
        .as_ref()
        .and_then(|viewer| {
            let user = viewer.user()?;
            viewer
                .block_on(RecoveryCode::remaining(&*viewer.state.core.db, user.id))
                .ok()
        })
        .unwrap_or_default();
    let refusal = Refusal {
        form: cx
            .page_request_context::<Viewer>()
            .map(|viewer| viewer.form.clone())
            .unwrap_or_default(),
        message: None,
    };
    if !refusal.form.has_errors() {
        show_flashes(cx);
    }
    cx.new_entity(|_| RecoveryCodesScreen {
        viewer,
        codes,
        left,
        password: String::new(),
        refusal,
        busy: false,
    })
}

impl RecoveryCodesScreen {
    fn renew(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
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
        let input = kit::input([("currentPassword", json!(self.password))]);
        kit::submit(
            cx,
            viewer,
            move |viewer, browser| async move {
                let Some(user) = viewer.user().cloned() else {
                    return kit::signed_out();
                };
                crate::routes::two_factor::renew_recovery_codes(
                    State(viewer.state.clone()),
                    browser.session,
                    CurrentUser(user),
                    Input(input),
                )
                .await
                .into_response()
            },
            |screen: &mut Self, refusal| {
                screen.busy = false;
                screen.password.clear();
                screen.refusal = refusal;
            },
        );
    }
}

impl Render for RecoveryCodesScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("Recovery codes");
        };
        let header = page_header(
            "Recovery codes",
            "Each code signs you in once, in place of your authenticator app or your passkey.",
        );
        let footer = || {
            div()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(8.)
                .px(24.)
                .py(14.)
                .border_top(1., color::border_secondary())
        };
        let section = match &self.codes {
            Some(codes) => {
                let mut list = div()
                    .attr("data-recovery-codes", "")
                    .flex_row()
                    .flex_wrap()
                    .gap(8.)
                    .p(16.);
                for code in codes {
                    list = list.child(
                        text(code.clone())
                            .w(180.)
                            .text_size(14.)
                            .line_height(24.)
                            .font_mono()
                            .text_color(color::text()),
                    );
                }
                card()
                    .attr("data-card", "recovery-codes")
                    .child(
                        div()
                            .flex_col()
                            .gap(16.)
                            .p(24.)
                            .child(banner(
                                Tone::Warning,
                                "Save these codes now",
                                Some("They are shown this once. Keep them where you keep your passwords, not on the device that holds your app or your passkey.".into()),
                            ))
                            .child(
                                div()
                                    .flex_col()
                                    .rounded(12.)
                                    .border(1.)
                                    .border_color(color::border())
                                    .bg(color::surface_secondary())
                                    .child(
                                        div()
                                            .flex_row()
                                            .items_center()
                                            .gap(8.)
                                            .pl(16.)
                                            .pr(4.)
                                            .py(4.)
                                            .border_bottom(1., color::border_secondary())
                                            .child(
                                                text("MyMCPs recovery codes")
                                                    .flex_1()
                                                    .text_size(12.)
                                                    .line_height(16.)
                                                    .medium()
                                                    .text_color(color::text_secondary()),
                                            )
                                            .child(kit::copy_button(
                                                "Copy the codes",
                                                codes.join("\n"),
                                            )),
                                    )
                                    .child(list),
                            ),
                    )
                    .child(footer().child(link_pill("I saved them", "/settings", Look::Primary, None)))
            }
            None => {
                let busy = self.busy;
                let mut body = div().flex_col().gap(16.).p(24.).child(
                    text(format!(
                        "{} of {RECOVERY_CODES} codes are left. New codes replace them: the ones you saved stop working.",
                        self.left
                    ))
                    .text_size(14.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
                );
                if let Some(banner) = form_banner(&Refusal {
                    message: self.refusal.message.clone(),
                    ..Refusal::default()
                }) {
                    body = body.child(banner);
                }
                body = body.child(
                    password_field(
                        "Your password",
                        &self.password,
                        self.refusal.form.error("currentPassword"),
                        Some(PASSWORD_HELP),
                        cx.listener(|this, e: &InputEvent, _| this.password = e.value.clone()),
                    )
                    .max_w(360.),
                );
                card()
                    .attr("data-card", "new-recovery-codes")
                    .child(body)
                    .child(
                        footer()
                            .child(link_pill("Cancel", "/settings", Look::Secondary, None))
                            .child(action(
                                pill(
                                    if busy {
                                        "Making codes…"
                                    } else {
                                        "Make new codes"
                                    },
                                    Look::Primary,
                                    None,
                                )
                                .attr("data-action", "renew"),
                                busy,
                                cx.listener(|this, _, cx| this.renew(cx)),
                            )),
                    )
            }
        };
        app_screen(
            &viewer,
            "/settings/recovery-codes",
            "Recovery codes",
            div()
                .flex_col()
                .gap(24.)
                .w_full()
                .max_w(720.)
                .child(header)
                .child(section),
            cx,
        )
    }
}

// --- `/login/two-factor` ------------------------------------------------------

/// What the second step can be answered with.
#[derive(Clone)]
struct Pending {
    email: String,
    authenticator: bool,
    passkeys: bool,
}

pub struct SecondStepScreen {
    viewer: Option<Viewer>,
    pending: Option<Pending>,
    code: String,
    refusal: Refusal,
    busy: bool,
}

fn pending(viewer: &Viewer) -> Option<Pending> {
    let session = Session::from_values(viewer.session.clone());
    viewer.block_on(async {
        let (user, _) = pending_sign_in(&viewer.state, &session).await.ok()??;
        let passkeys = Passkey::count_of_user(&*viewer.state.core.db, user.id)
            .await
            .ok()?;
        Some(Pending {
            email: user.email.clone(),
            authenticator: user.has_authenticator(),
            passkeys: passkeys > 0,
        })
    })
}

pub fn second_step(cx: &mut App, _: &Params) -> Entity<SecondStepScreen> {
    let viewer = kit::admit(cx, Need::Guest);
    let pending = viewer.as_ref().and_then(pending);
    if viewer.is_some() && pending.is_none() && kit::is_live(cx) {
        cx.open_url("/login");
    }
    let refusal = Refusal {
        form: cx
            .page_request_context::<Viewer>()
            .map(|viewer| viewer.form.clone())
            .unwrap_or_default(),
        message: None,
    };
    show_flashes(cx);
    cx.new_entity(|_| SecondStepScreen {
        viewer,
        pending,
        code: String::new(),
        refusal,
        busy: false,
    })
}

impl SecondStepScreen {
    fn refused(&mut self, refusal: Refusal) {
        self.busy = false;
        self.code.clear();
        self.refusal = refusal;
    }

    fn verify(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        let input = kit::input([("code", json!(self.code.trim()))]);
        kit::submit_sign_in(
            cx,
            viewer,
            move |viewer, browser| async move {
                crate::routes::two_factor::second_step(
                    State(viewer.state.clone()),
                    browser.session,
                    browser.cookies,
                    Input(input),
                )
                .await
                .into_response()
            },
            Self::refused,
        );
    }

    /// The challenge, kept in this browser's session; the browser asks the
    /// person for a passkey; `POST /login/passkey` checks what it answered.
    fn use_passkey(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        cx.spawn(async move |this, cx| {
            let asking = viewer.clone();
            let (browser, answer) = cx
                .background(move || {
                    let browser = asking.browser();
                    let response = asking.block_on(crate::routes::passkeys::sign_in_options(
                        State(asking.state.clone()),
                        browser.session.clone(),
                        ClientIp(asking.client_ip.clone()),
                    ));
                    let answer = asking.block_on(Answer::read(response.into_response()));
                    (browser, answer)
                })
                .await;
            let failed = |message: String| Refusal {
                message: Some(message),
                ..Refusal::default()
            };
            if answer.status != StatusCode::OK {
                let refusal = match kit::outcome(&viewer, &browser, &answer) {
                    kit::Outcome::Failed(message) => failed(message),
                    _ => failed("Passkeys are not available".into()),
                };
                cx.update_entity(&this, |screen: &mut Self, _| screen.refused(refusal));
                return;
            }
            let assertion = match cx.webauthn_get(answer.body).await {
                Ok(assertion) => assertion,
                Err(error) => {
                    cx.update_entity(&this, |screen: &mut Self, _| {
                        screen.refused(failed(format!("No passkey was used: {error}")))
                    });
                    return;
                }
            };
            let done = cx
                .background(move || {
                    let response = viewer.block_on(crate::routes::passkeys::sign_in_with_passkey(
                        State(viewer.state.clone()),
                        browser.session.clone(),
                        browser.cookies.clone(),
                        ClientIp(viewer.client_ip.clone()),
                        HeaderMap::new(),
                        Input(kit::flatten_assertion(&assertion)),
                    ));
                    let answer = viewer.block_on(Answer::read(response.into_response()));
                    kit::outcome(&viewer, &browser, &answer)
                })
                .await;
            let refusal = match done {
                kit::Outcome::Go(cookies, location) => {
                    let _ = cx.renew_browser_id().await;
                    match set_cookies_and_open(&cx, cookies, location).await {
                        Ok(()) => return,
                        Err(error) => failed(error),
                    }
                }
                kit::Outcome::Refused(form) => Refusal {
                    form,
                    message: None,
                },
                kit::Outcome::Failed(message) => failed(message),
            };
            cx.update_entity(&this, |screen: &mut Self, _| screen.refused(refusal));
        });
    }
}

impl Render for SecondStepScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(viewer), Some(pending)) = (self.viewer.clone(), self.pending.clone()) else {
            return kit::nothing("Confirm it is you");
        };
        let subtitle = format!(
            "The password of {} is right. {}",
            pending.email,
            if pending.authenticator && pending.passkeys {
                "Use a passkey, or type a code of your authenticator app."
            } else if pending.authenticator {
                "Type a code of your authenticator app."
            } else {
                "Use your passkey to sign in."
            }
        );
        let (label, help) = if pending.authenticator {
            (
                "Authentication code",
                "The 6 digits your authenticator app shows, or one of your recovery codes.",
            )
        } else {
            (
                "Recovery code",
                "One of the codes you saved when you added your passkey.",
            )
        };
        let busy = self.busy;
        let mut content = div().attr("data-form", "second-step").flex_col().gap(24.);
        if pending.passkeys {
            content = content.child(action(
                block_button(
                    "Use a passkey",
                    if pending.authenticator {
                        Look::Tertiary
                    } else {
                        Look::Primary
                    },
                    Some("key-round"),
                )
                .attr("data-action", "passkey"),
                busy,
                cx.listener(|this, _, cx| this.use_passkey(cx)),
            ));
        }
        let mut fields = div().flex_col().gap(16.);
        if let Some(banner) = form_banner(&self.refusal) {
            fields = fields.child(banner);
        }
        fields = fields.child(field(
            label,
            false,
            text_box(self.code.clone(), self.refusal.form.has_errors())
                .autocorrect(false)
                .capitalize(prism::Capitalize::None)
                .max_length(64)
                .attr("autocomplete", "one-time-code")
                .accessibility_label(label)
                .on_input(cx.listener(|this, e: &InputEvent, _| this.code = e.value.clone()))
                .on_submit(cx.listener(|this, _, cx| this.verify(cx))),
            None,
            Some(help),
        ));
        content = content.child(fields).child(
            div()
                .flex_col()
                .gap(12.)
                .child(action(
                    block_button(
                        if busy { "Verifying…" } else { "Verify" },
                        if pending.authenticator {
                            Look::Primary
                        } else {
                            Look::Tertiary
                        },
                        None,
                    )
                    .attr("data-action", "verify"),
                    busy,
                    cx.listener(|this, _, cx| this.verify(cx)),
                ))
                .child(link_to(
                    block_button("Use another account", Look::Tertiary, None),
                    "/login",
                )),
        );
        kit::auth_screen(
            "second-step",
            "Confirm it is you",
            "Confirm it is you",
            subtitle,
            content,
            kit::footnote(viewer.page.registration_open),
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_qr_code_dark_on_light_as_one_path() {
        let drawn = qr_document("otpauth://totp/MyMCPs:ada@example.com?secret=MZXW6YTBOI").unwrap();
        assert!(drawn.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 "));
        // A light square whatever the theme, then the modules, with the
        // margin a reader needs.
        assert!(drawn.contains("fill=\"#ffffff\""));
        assert!(drawn.contains("<path fill=\"#0b0f12\" d=\"M4 4h7v1h-7z"));
        assert_eq!(drawn.matches("<path").count(), 1);
    }

    #[test]
    fn writes_a_secret_in_groups_of_four() {
        assert_eq!(spaced("MZXW6YTBOIMZXW6Y"), "MZXW 6YTB OIMZ XW6Y");
        assert_eq!(spaced("MZXW6"), "MZXW 6");
        assert_eq!(spaced(""), "");
    }
}
