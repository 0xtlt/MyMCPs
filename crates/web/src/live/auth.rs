//! The screens that make an account: `/onboarding`, where the first one,
//! which owns the instance, is made before anything else; and `/signup`,
//! while those who run the instance let anyone register. Both go through
//! the handler of their route (`POST /onboarding`, `POST /signup`), which
//! signs the new account in.

use axum::extract::{OriginalUri, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::HeaderMap;
use mymcps_core::models::User;
use prism::prelude::*;
use prism::{Div, InputEvent, Params};
use serde_json::{Map, Value, json};

use crate::client_ip::ClientIp;
use crate::forms::FormState;
use crate::input::Input;
use crate::live::bridge::Viewer;
use crate::live::chrome::{Look, link_to, show_flashes};
use crate::live::kit::{
    self, Need, Refusal, action, block_button, form_banner, new_password_field, text_box,
};
use crate::routes::auth::registration_closed;
use crate::state::AppState;

// --- The form of a new account ---------------------------------------------------

/// The fields of a new account: its name, its email (none for an invite,
/// whose address it is), its password twice.
#[derive(Default)]
pub struct AccountForm {
    pub full_name: String,
    pub email: String,
    pub password: String,
    pub confirmation: String,
}

impl AccountForm {
    /// What was refused is kept, but the passwords.
    pub fn of(form: &FormState) -> Self {
        Self {
            full_name: form.old("fullName"),
            email: form.old("email"),
            ..Self::default()
        }
    }

    pub fn input(&self, with_email: bool) -> Map<String, Value> {
        let mut input = kit::input([
            ("fullName", json!(self.full_name)),
            ("password", json!(self.password)),
            ("passwordConfirmation", json!(self.confirmation)),
        ]);
        if with_email {
            input.insert("email".into(), json!(self.email.trim()));
        }
        input
    }

    /// Forgets the passwords, after a refusal.
    pub fn refused(&mut self) {
        self.password.clear();
        self.confirmation.clear();
    }
}

/// A screen that holds an [`AccountForm`].
pub trait HasAccountForm: 'static {
    fn account(&mut self) -> &mut AccountForm;
    fn submit(&mut self, cx: &mut Context<Self>)
    where
        Self: Sized;
}

/// The fields of an [`AccountForm`], with the first error above them.
pub fn account_fields<T: HasAccountForm>(
    form: &AccountForm,
    refusal: &Refusal,
    with_email: bool,
    cx: &mut Context<T>,
) -> Div {
    let errors = &refusal.form;
    let mut fields = div().attr("data-form", "account").flex_col().gap(16.);
    if let Some(banner) = form_banner(refusal) {
        fields = fields.child(banner);
    }
    fields = fields.child(kit::field(
        "Full name",
        false,
        text_box(form.full_name.clone(), errors.error("fullName").is_some())
            .attr("autocomplete", "name")
            .accessibility_label("Full name")
            .on_input(cx.listener(|this: &mut T, e: &InputEvent, _| {
                this.account().full_name = e.value.clone()
            })),
        errors.error("fullName"),
        None,
    ));
    if with_email {
        fields = fields.child(kit::field(
            "Email",
            false,
            text_box(form.email.clone(), errors.error("email").is_some())
                .keyboard(prism::Keyboard::Email)
                .autocorrect(false)
                .capitalize(prism::Capitalize::None)
                .attr("autocomplete", "email")
                .accessibility_label("Email")
                .on_input(cx.listener(|this: &mut T, e: &InputEvent, _| {
                    this.account().email = e.value.clone()
                })),
            errors.error("email"),
            None,
        ));
    }
    fields
        .child(new_password_field(
            "Password",
            &form.password,
            errors.error("password"),
            Some("Between 8 and 32 characters."),
            cx.listener(|this: &mut T, e: &InputEvent, _| {
                this.account().password = e.value.clone()
            }),
        ))
        .child(new_password_field(
            "Confirm password",
            &form.confirmation,
            errors.error("passwordConfirmation"),
            None,
            cx.listener(|this: &mut T, e: &InputEvent, _| {
                this.account().confirmation = e.value.clone()
            }),
        ))
}

/// The button that sends an [`AccountForm`].
pub fn account_submit<T: HasAccountForm>(
    label: &str,
    working: &str,
    busy: bool,
    cx: &mut Context<T>,
) -> Div {
    action(
        block_button(if busy { working } else { label }, Look::Primary, None)
            .attr("data-action", "submit"),
        busy,
        cx.listener(|this: &mut T, _, cx| this.submit(cx)),
    )
}

/// The refused form of the page request, if any.
fn page_refusal(cx: &App) -> Refusal {
    Refusal {
        form: cx
            .page_request_context::<Viewer>()
            .map(|viewer| viewer.form.clone())
            .unwrap_or_default(),
        message: None,
    }
}

// --- `/onboarding` -------------------------------------------------------------

pub struct OnboardingScreen {
    viewer: Option<Viewer>,
    form: AccountForm,
    refusal: Refusal,
    busy: bool,
}

pub fn onboarding(cx: &mut App, _: &Params) -> Entity<OnboardingScreen> {
    let viewer = kit::admit(cx, Need::Anyone);
    // Once the instance has its owner, the server answers (sign in).
    let set_up = viewer.as_ref().is_some_and(|viewer| {
        viewer
            .block_on(User::setup_complete(&*viewer.state.core.db))
            .unwrap_or(true)
    });
    let viewer = if set_up {
        if kit::is_live(cx) {
            cx.open_url("/onboarding");
        }
        None
    } else {
        viewer
    };
    let refusal = page_refusal(cx);
    show_flashes(cx);
    cx.new_entity(|_| OnboardingScreen {
        viewer,
        form: AccountForm::of(&refusal.form),
        refusal,
        busy: false,
    })
}

impl HasAccountForm for OnboardingScreen {
    fn account(&mut self) -> &mut AccountForm {
        &mut self.form
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        let input = self.form.input(true);
        kit::submit_sign_in(
            cx,
            viewer,
            move |viewer, browser| async move {
                crate::routes::auth::onboarding(
                    State(viewer.state.clone()),
                    browser.session,
                    browser.cookies,
                    OriginalUri("/onboarding".parse().unwrap_or_default()),
                    HeaderMap::new(),
                    Input(input),
                )
                .await
                .into_response()
            },
            |screen: &mut Self, refusal| {
                screen.busy = false;
                screen.form.refused();
                screen.refusal = refusal;
            },
        );
    }
}

impl Render for OnboardingScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.viewer.is_none() {
            return kit::nothing("Set up MyMCPs");
        }
        let content = div()
            .flex_col()
            .gap(24.)
            .child(account_fields(&self.form, &self.refusal, true, cx))
            .child(
                div()
                    .flex_col()
                    .gap(12.)
                    .child(account_submit("Create admin", "Creating…", self.busy, cx))
                    .child(link_to(
                        block_button("Import a backup", Look::Secondary, None),
                        "/onboarding/import",
                    )),
            );
        kit::auth_screen(
            "onboarding",
            "Set up MyMCPs",
            "Set up MyMCPs",
            "Create the account that owns this self-hosted instance.",
            content,
            "Self-hosted",
            false,
        )
    }
}

// --- `/signup` -----------------------------------------------------------------

/// `GET /signup` while registration is closed: the sign-in page.
pub async fn check_registration(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    match registration_closed(&state, request.uri()).await {
        Ok(Some(response)) => response,
        Ok(None) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

pub struct SignupScreen {
    viewer: Option<Viewer>,
    form: AccountForm,
    refusal: Refusal,
    busy: bool,
}

pub fn signup(cx: &mut App, _: &Params) -> Entity<SignupScreen> {
    let viewer = kit::admit(cx, Need::Guest);
    let viewer = match viewer {
        Some(viewer) if !viewer.page.registration_open => {
            if kit::is_live(cx) {
                cx.open_url("/signup");
            }
            None
        }
        viewer => viewer,
    };
    let refusal = page_refusal(cx);
    show_flashes(cx);
    cx.new_entity(|_| SignupScreen {
        viewer,
        form: AccountForm::of(&refusal.form),
        refusal,
        busy: false,
    })
}

impl HasAccountForm for SignupScreen {
    fn account(&mut self) -> &mut AccountForm {
        &mut self.form
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        let input = self.form.input(true);
        kit::submit_sign_in(
            cx,
            viewer,
            move |viewer, browser| async move {
                crate::routes::auth::register(
                    State(viewer.state.clone()),
                    browser.session,
                    browser.cookies,
                    ClientIp(viewer.client_ip.clone()),
                    OriginalUri("/signup".parse().unwrap_or_default()),
                    HeaderMap::new(),
                    Input(input),
                )
                .await
                .into_response()
            },
            |screen: &mut Self, refusal| {
                screen.busy = false;
                screen.form.refused();
                screen.refusal = refusal;
            },
        );
    }
}

impl Render for SignupScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return kit::nothing("Create an account");
        };
        let content = div()
            .flex_col()
            .gap(24.)
            .child(account_fields(&self.form, &self.refusal, true, cx))
            .child(
                div()
                    .flex_col()
                    .gap(12.)
                    .child(account_submit("Create account", "Creating…", self.busy, cx))
                    .child(link_to(
                        block_button("Sign in instead", Look::Tertiary, None),
                        "/login",
                    )),
            );
        kit::auth_screen(
            "signup",
            "Create an account",
            "Create an account",
            "You get a team of your own, with its MCPs and access tokens.",
            content,
            kit::footnote(viewer.page.registration_open),
            false,
        )
    }
}
