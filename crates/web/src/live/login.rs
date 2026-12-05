//! `/login`: the email and password, or a passkey. Both go through the
//! handlers of `POST /login` and `POST /login/passkey`, with their rate
//! limits, their second step and the destination they choose.

use axum::extract::{OriginalUri, State};
use axum::response::IntoResponse;
use http::{HeaderMap, StatusCode};
use prism::prelude::*;
use prism::ui;
use prism::{Div, InputEvent, Keyboard, Params, svg};
use serde_json::{Map, Value};

use crate::client_ip::ClientIp;
use crate::forms::FormState;
use crate::input::Input;
use crate::live::bridge::{Answer, Browser, Viewer, set_cookies_and_open};
use crate::live::chrome::{Look, Tone, banner, color, link_to, pill, show_flashes};
use crate::live::viewer;
use crate::session::Session;

pub struct Login {
    viewer: Option<Viewer>,
    /// The query string of the page, which the destination keeps.
    query: Option<String>,
    email: String,
    password: String,
    /// The first error of the form, above its fields.
    error: Option<String>,
    email_error: Option<String>,
    password_error: Option<String>,
    busy: bool,
}

pub fn build(cx: &mut App, params: &Params) -> Entity<Login> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    // Someone signed in who follows a link here in the app goes home, as
    // the guest guard sends them.
    if viewer
        .as_ref()
        .is_some_and(|viewer| viewer.user().is_some())
        && cx.page_request().is_none()
    {
        cx.open_url("/");
    }
    show_flashes(cx);
    let query = (!params.query_pairs().is_empty()).then(|| {
        url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params.query_pairs())
            .finish()
    });
    // A form sent back with its errors: the email is kept, the password is not.
    let form = cx
        .page_request_context::<Viewer>()
        .map(|viewer| viewer.form.clone())
        .unwrap_or_default();
    cx.new_entity(|_| Login {
        viewer,
        query,
        email: form.old("email"),
        password: String::new(),
        error: form.first_error().map(str::to_string),
        email_error: form.error("email").map(str::to_string),
        password_error: form.error("password").map(str::to_string),
        busy: false,
    })
}

/// How a sign-in ended.
enum Outcome {
    /// Signed in, or on to the second step: the cookies and where to go.
    Go(Vec<prism::Cookie>, String),
    Refused {
        error: Option<String>,
        email: Option<String>,
        password: Option<String>,
    },
}

fn too_many(answer: &Answer) -> Option<Outcome> {
    (answer.status == StatusCode::TOO_MANY_REQUESTS).then(|| Outcome::Refused {
        error: Some("Too many sign-in attempts. Wait a few minutes, then try again.".into()),
        email: None,
        password: None,
    })
}

/// What `POST /login` answered, read as the form shows it.
fn outcome(viewer: &Viewer, browser: &Browser, answer: Answer) -> Outcome {
    if let Some(refused) = too_many(&answer) {
        return refused;
    }
    match answer.location {
        Some(location)
            if answer.status.is_redirection()
                && !location.starts_with("/login?")
                && location != "/login" =>
        {
            Outcome::Go(browser.outgoing(&viewer.state), location)
        }
        _ => {
            // A refused form leaves its errors for the next page, as a flash.
            let form = FormState::from_session(&Session::from_values(browser.session.snapshot()));
            Outcome::Refused {
                error: form.first_error().map(str::to_string),
                email: form.error("email").map(str::to_string),
                password: form.error("password").map(str::to_string),
            }
        }
    }
}

impl Login {
    fn sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let mut input = Map::new();
        input.insert("email".into(), Value::String(self.email.clone()));
        input.insert("password".into(), Value::String(self.password.clone()));
        let uri = match &self.query {
            Some(query) => format!("/login?{query}"),
            None => "/login".into(),
        };
        cx.spawn(async move |this, cx| {
            let done = cx
                .background(move || {
                    let browser = viewer.browser();
                    let response = viewer.block_on(crate::routes::auth::login(
                        State(viewer.state.clone()),
                        browser.session.clone(),
                        browser.cookies.clone(),
                        ClientIp(viewer.client_ip.clone()),
                        OriginalUri(uri.parse().unwrap_or_default()),
                        HeaderMap::new(),
                        Input(input),
                    ));
                    let answer = viewer.block_on(Answer::read(response.into_response()));
                    outcome(&viewer, &browser, answer)
                })
                .await;
            finish(&this, &cx, done).await;
        });
    }

    fn sign_in_with_passkey(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        cx.spawn(async move |this, cx| {
            // 1. The challenge, kept in this browser's session.
            let asking = viewer.clone();
            let asked = cx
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
            let (browser, answer) = asked;
            if let Some(refused) = too_many(&answer) {
                return finish(&this, &cx, refused).await;
            }
            if answer.status != StatusCode::OK {
                let error = answer
                    .message()
                    .unwrap_or_else(|| "Passkeys are not available".into());
                return finish(&this, &cx, refused(error)).await;
            }
            // 2. The browser asks the person for a passkey.
            let assertion = match cx.webauthn_get(answer.body).await {
                Ok(assertion) => assertion,
                Err(error) => {
                    return finish(&this, &cx, refused(format!("No passkey was used: {error}")))
                        .await;
                }
            };
            // 3. What it answered, checked by `POST /login/passkey`.
            let done = cx
                .background(move || {
                    let response = viewer.block_on(crate::routes::passkeys::sign_in_with_passkey(
                        State(viewer.state.clone()),
                        browser.session.clone(),
                        browser.cookies.clone(),
                        ClientIp(viewer.client_ip.clone()),
                        HeaderMap::new(),
                        Input(flatten_assertion(&assertion)),
                    ));
                    let answer = viewer.block_on(Answer::read(response.into_response()));
                    if let Some(refused) = too_many(&answer) {
                        return refused;
                    }
                    match answer.location {
                        Some(location)
                            if answer.status.is_redirection()
                                || answer.status == StatusCode::NO_CONTENT =>
                        {
                            Outcome::Go(browser.outgoing(&viewer.state), location)
                        }
                        _ => refused(
                            answer
                                .message()
                                .unwrap_or_else(|| "The passkey was refused".into()),
                        ),
                    }
                })
                .await;
            finish(&this, &cx, done).await;
        });
    }
}

fn refused(error: String) -> Outcome {
    Outcome::Refused {
        error: Some(error),
        email: None,
        password: None,
    }
}

/// `AuthenticationResponseJSON` as the sign-in handler reads it: the id
/// and the three fields of the response, base64url.
fn flatten_assertion(assertion: &str) -> Map<String, Value> {
    let parsed: Value = serde_json::from_str(assertion).unwrap_or_default();
    let mut input = Map::new();
    if let Some(id) = parsed.get("id") {
        input.insert("id".into(), id.clone());
    }
    for field in ["clientDataJSON", "authenticatorData", "signature"] {
        if let Some(value) = parsed
            .get("response")
            .and_then(|response| response.get(field))
        {
            input.insert(field.into(), value.clone());
        }
    }
    input
}

async fn finish(this: &Entity<Login>, cx: &prism::AsyncApp, outcome: Outcome) {
    match outcome {
        Outcome::Go(cookies, location) => {
            // A sign-in gives the browser a new Prism id: one planted before opens nothing.
            let _ = cx.renew_browser_id().await;
            if let Err(error) = set_cookies_and_open(cx, cookies, location).await {
                cx.update_entity(this, |login, _| {
                    login.busy = false;
                    login.error = Some(error);
                });
            }
        }
        Outcome::Refused {
            error,
            email,
            password,
        } => {
            cx.update_entity(this, |login, _| {
                login.busy = false;
                login.password.clear();
                login.error = error;
                login.email_error = email;
                login.password_error = password;
            });
        }
    }
}

/// A full-width button of the sign-in card (`.button--block` in a
/// `.control-lg` card): 44px high.
fn block_button(label_: &str, look: Look, icon_name: Option<&str>, busy: bool) -> Div {
    pill(label_, look, icon_name)
        .w_full()
        .h(44.)
        .px(20.)
        .when(busy, |button| {
            button.opacity(0.6).accessibility_disabled(true)
        })
}

/// The logo with its wordmark on the card (`.logo`).
fn logo() -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(10.)
        .child(
            svg(crate::views::icon::logo_document("#395667", "#ffffff"))
                .w(28.)
                .h(28.),
        )
        .child(
            text("MyMCPs")
                .text_size(16.)
                .line_height(24.)
                .semibold()
                .text_color(color::text()),
        )
}

impl Render for Login {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let registration_open = self
            .viewer
            .as_ref()
            .is_some_and(|viewer| viewer.page.registration_open);
        let subtitle = if registration_open {
            "Access this self-hosted MyMCPs instance."
        } else {
            "Access this self-hosted MyMCPs instance. New users join by invite only."
        };
        let busy = self.busy;
        let mut sign_in = block_button(
            if busy { "Signing in…" } else { "Sign in" },
            Look::Primary,
            None,
            busy,
        )
        .attr("data-action", "sign-in");
        if !busy {
            sign_in = sign_in.on_click(cx.listener(|this, _, cx| this.sign_in(cx)));
        }
        let mut passkey = block_button(
            "Sign in with a passkey",
            Look::Tertiary,
            Some("key-round"),
            busy,
        )
        .attr("data-action", "passkey");
        if !busy {
            passkey = passkey.on_click(cx.listener(|this, _, cx| this.sign_in_with_passkey(cx)));
        }
        let form =
            div()
                .attr("data-form", "login")
                .flex_col()
                .gap(24.)
                .child(
                    div()
                        .flex_col()
                        .gap(16.)
                        .when_some(self.error.clone(), |form, error| {
                            form.child(banner(Tone::Critical, error, None))
                        })
                        .child(
                            ui::text_field("Email", self.email.clone())
                                .keyboard(Keyboard::Email)
                                .autocorrect(false)
                                .error(self.email_error.clone())
                                .on_input(cx.listener(|this, e: &InputEvent, _| {
                                    this.email = e.value.clone()
                                }))
                                .on_submit(cx.listener(|this, _, cx| this.sign_in(cx))),
                        )
                        .child(
                            ui::text_field("Password", self.password.clone())
                                .secure()
                                .error(self.password_error.clone())
                                .on_input(cx.listener(|this, e: &InputEvent, _| {
                                    this.password = e.value.clone()
                                }))
                                .on_submit(cx.listener(|this, _, cx| this.sign_in(cx))),
                        ),
                )
                .child(div().flex_col().gap(12.).child(sign_in).when(
                    registration_open,
                    |actions| {
                        actions.child(link_to(
                            block_button("Create an account", Look::Tertiary, None, false),
                            "/signup",
                        ))
                    },
                ))
                .child(passkey);
        let footnote = if registration_open {
            "Self-hosted · registration open"
        } else {
            "Self-hosted · invite-only"
        };
        screen("Sign in").child(
            div()
                .attr("data-screen", "login")
                .flex_col()
                .items_center()
                .justify_center()
                .gap(24.)
                .size_full()
                .px(16.)
                .py(24.)
                .bg(color::frame())
                .child(
                    div()
                        .flex_col()
                        .gap(24.)
                        .w_full()
                        .max_w(420.)
                        .p(32.)
                        .rounded(20.)
                        .bg(color::surface())
                        .shadow(prism::Shadow::new(
                            0.,
                            24.,
                            48.,
                            prism::rgba(0x000000, 0.35),
                        ))
                        .child(logo())
                        .child(
                            div()
                                .flex_col()
                                .gap(4.)
                                .child(
                                    text("Sign in")
                                        .heading(1)
                                        .text_size(24.)
                                        .line_height(32.)
                                        .semibold()
                                        .text_color(color::text()),
                                )
                                .child(
                                    text(subtitle)
                                        .text_size(14.)
                                        .line_height(20.)
                                        .text_color(color::text_secondary()),
                                ),
                        )
                        .child(form),
                )
                .child(
                    text(footnote)
                        .text_size(12.)
                        .line_height(16.)
                        .text_center()
                        .text_color(color::on_frame_secondary()),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flattens_a_passkey_assertion() {
        let input = flatten_assertion(
            r#"{"id":"abc","rawId":"abc","type":"public-key","response":{"clientDataJSON":"c","authenticatorData":"a","signature":"s","userHandle":"u"}}"#,
        );
        assert_eq!(
            Value::Object(input),
            serde_json::json!({"id": "abc", "clientDataJSON": "c", "authenticatorData": "a", "signature": "s"})
        );
    }
}
