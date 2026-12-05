//! What the screens of the account, the team and the sign-in share beyond
//! [`chrome`](crate::live::chrome): who may look at a screen, the fields of
//! a form and the dialogs that hold one, the card of the screens before
//! sign-in, and the round trip of a form through the handler of its route.

use std::future::Future;

use axum::response::Response;
use http::StatusCode;
use mymcps_core::Timestamp;
use prism::prelude::*;
use prism::ui;
use prism::{Div, Handler, InputEvent, RequestKind, TextInput, svg};
use serde_json::{Map, Value};

use crate::forms::FormState;
use crate::live::bridge::{Answer, Browser, Viewer, set_cookies_and_open};
use crate::live::chrome::{Look, Tone, banner, color, icon, icon_button, pill};
use crate::live::viewer;
use crate::session::Session;

/// Who may look at a screen: the guard of the route group of the page it
/// replaces. The page request went through that guard already; the live
/// session did not, and a socket can ask for any screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Anyone, who the screen looks at itself.
    Anyone,
    /// A visitor who is not signed in.
    Guest,
    /// Someone signed in, in a team.
    SignedIn,
    /// One of those who run the instance.
    SuperAdmin,
}

pub fn admitted(viewer: &Viewer, need: Need) -> bool {
    match need {
        Need::Anyone => true,
        Need::Guest => viewer.user().is_none(),
        Need::SignedIn => viewer.user().is_some() && viewer.team().is_some(),
        Need::SuperAdmin => viewer.user().is_some() && viewer.page.super_admin,
    }
}

/// What an action of a live screen needs of the viewer in their team.
/// The socket went through no guard of the routes, and opened before the
/// action: what the viewer is now is read again when it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Right {
    /// An owner or an administrator of the team they work in.
    TeamAdmin,
    /// An owner of the team they work in.
    TeamOwner,
}

/// What the guard of a route answers someone it refuses: the reason
/// flashed, the browser sent home.
fn refuse_action(browser: &Browser, message: &str) -> Response {
    browser.session.flash("error", message);
    crate::redirect::redirect_to("/")
}

/// The viewer's membership of the team they work in, as the database has
/// it now, when it gives `right`; otherwise the refusal of the route's guard.
pub async fn team_right(
    viewer: &Viewer,
    browser: &Browser,
    right: Right,
) -> Result<mymcps_core::models::Membership, Box<Response>> {
    let membership = match (viewer.user(), viewer.team()) {
        (Some(user), Some(team)) => {
            mymcps_core::models::Team::membership(&*viewer.state.core.db, team.team.id, user.id)
                .await
                .ok()
                .flatten()
        }
        _ => None,
    };
    match membership {
        Some(membership)
            if match right {
                Right::TeamAdmin => membership.role.is_admin(),
                Right::TeamOwner => membership.role.is_owner(),
            } =>
        {
            Ok(membership)
        }
        _ => Err(Box::new(refuse_action(browser, "Admin access required"))),
    }
}

/// Whether the viewer runs the instance now, as the database has it;
/// otherwise the refusal of the route's guard.
pub async fn super_admin_right(viewer: &Viewer, browser: &Browser) -> Result<(), Box<Response>> {
    let now = match viewer.user() {
        Some(user) => mymcps_core::models::User::find(&*viewer.state.core.db, user.id)
            .await
            .ok()
            .flatten(),
        None => None,
    };
    if now.is_some_and(|user| user.is_super_admin) {
        Ok(())
    } else {
        Err(Box::new(refuse_action(
            browser,
            crate::guards::SUPER_ADMIN_REQUIRED,
        )))
    }
}

/// Whether the screen is drawn in the live session (the socket), not for
/// the page request.
pub fn is_live(cx: &App) -> bool {
    cx.request()
        .is_some_and(|request| request.kind == RequestKind::Socket)
}

/// The viewer of a screen when they may look at it, as the database has
/// them now ([`Viewer::current`]): the socket may be older than a sign-out,
/// a new password, a change of role or a removal from the team. Someone who
/// may not, in the live session, gets the page of the path from the server,
/// whose guards answer them (sign in, go home).
pub fn admit(cx: &mut App, need: Need) -> Option<Viewer> {
    let viewer = viewer(cx).and_then(|viewer| viewer.current());
    match viewer {
        Some(viewer) if admitted(&viewer, need) => Some(viewer),
        _ => {
            // While the first screen of the socket is built the router has
            // no path yet: the one the client asked for is the request's.
            if is_live(cx)
                && let Some(path) = here(cx)
            {
                cx.open_url(path);
            }
            None
        }
    }
}

/// What a screen says when the account it was opened for changed under it.
pub const SESSION_CHANGED: &str = "Your session changed. Load the page again.";

/// What a handler run for a screen answers when the viewer `send` read
/// again is no longer signed in: the sign-in page.
pub fn signed_out() -> Response {
    crate::redirect::redirect_to("/login")
}

/// Loads the page of `path` from the server, whose guards answer a viewer
/// whose account changed under the socket ([`Viewer::current`]).
pub fn reload(cx: &prism::AsyncApp, path: String) {
    cx.update(|cx| cx.open_url(path));
}

/// The address of the screen, its query string included, to load it again
/// as a page. While the first screen of the socket is built the router has
/// no path yet: the one the client asked for is the request's.
pub fn here(cx: &App) -> Option<String> {
    cx.current_path()
        .map(str::to_string)
        .or_else(|| cx.request().map(|request| request.path().to_string()))
}

/// The path of the screen being built: the router's, or while the first
/// screen of a page is built (the router has none yet), the page's.
pub fn screen_path(cx: &App) -> Option<String> {
    if let Some(path) = cx.current_path() {
        return Some(path.split('?').next().unwrap_or(path).to_string());
    }
    let request = cx.page_request()?;
    url::Url::parse(&request.url)
        .ok()
        .map(|url| url.path().to_string())
}

/// What the page request of this very screen flashed: a reconnect, or
/// another screen opened in the app, gets nothing.
pub fn page_flashed(cx: &App) -> Map<String, Value> {
    let Some(request) = cx.page_request() else {
        return Map::new();
    };
    let path = url::Url::parse(&request.url)
        .map(|url| url.path().to_string())
        .unwrap_or_default();
    // While the first screen is built the router has no path yet: that
    // screen is the page's.
    if let Some(current) = cx.current_path()
        && current.split('?').next().unwrap_or(current) != path
    {
        return Map::new();
    }
    cx.page_request_context::<Viewer>()
        .map(|viewer| viewer.flashed.clone())
        .unwrap_or_default()
}

/// The form a refused post of the page request left, when it is the one
/// named `name` (`settingsForm=email`).
pub fn page_form(flashed: &Map<String, Value>, key: &str, name: &str) -> FormState {
    if flashed.get(key).and_then(Value::as_str) != Some(name) {
        return FormState::default();
    }
    let mut values = Map::new();
    values.insert("__flash__".into(), Value::Object(flashed.clone()));
    FormState::from_session(&Session::from_values(values))
}

/// A date and time to the minute in the viewer's zone, as Prism's client
/// gives its offset (`prism_tz`), else in UTC.
pub fn time_minute(viewer: &Viewer, at: Timestamp) -> String {
    local(viewer, at).format("%d/%m/%Y, %H:%M").to_string()
}

/// A date alone, in the viewer's zone.
pub fn date(viewer: &Viewer, at: Timestamp) -> String {
    local(viewer, at).format("%d/%m/%Y").to_string()
}

fn local(viewer: &Viewer, at: Timestamp) -> chrono::DateTime<chrono::FixedOffset> {
    let offset = viewer
        .cookie_header
        .as_deref()
        .and_then(|header| {
            header
                .split(';')
                .find_map(|pair| pair.trim().strip_prefix("prism_tz="))
        })
        .and_then(|seconds| seconds.parse::<i32>().ok())
        .filter(|seconds| seconds.abs() <= 14 * 3_600)
        .and_then(chrono::FixedOffset::east_opt)
        .unwrap_or_else(|| chrono::FixedOffset::east_opt(0).expect("UTC"));
    at.as_datetime().with_timezone(&offset)
}

// --- The round trip of a form ----------------------------------------------

const TOO_MANY: &str = "Too many attempts. Wait a few minutes, then try again.";
const FAILED: &str = "Something went wrong. Try again.";

/// How a handler answered a form a screen sent it.
pub enum Outcome {
    /// Done: the cookies it set, and the page it sends to.
    Go(Vec<prism::Cookie>, String),
    /// Sent back: what is wrong with each field.
    Refused(FormState),
    /// Refused as a whole (too many attempts, an error), with what to say.
    Failed(String),
}

/// What the handler answered, read as a form shows it. A refused form
/// leaves its errors for the next page, as a flash: they stay in this
/// screen, and nothing of the refusal reaches the browser.
pub fn outcome(viewer: &Viewer, browser: &Browser, answer: &Answer) -> Outcome {
    if answer.status == StatusCode::TOO_MANY_REQUESTS {
        return Outcome::Failed(TOO_MANY.into());
    }
    let form = FormState::from_session(&Session::from_values(browser.session.snapshot()));
    if form.has_errors() {
        return Outcome::Refused(form);
    }
    if let Some(form) = json_form(&answer.body) {
        return Outcome::Refused(form);
    }
    let done = answer.status.is_redirection() || answer.status.is_success();
    match (done, &answer.location) {
        (true, Some(location)) => Outcome::Go(browser.outgoing(&viewer.state), location.clone()),
        _ => Outcome::Failed(answer.message().unwrap_or_else(|| FAILED.into())),
    }
}

/// The field errors of a JSON refusal (`{"errors": {"name": "…"}}`).
fn json_form(body: &str) -> Option<FormState> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    let errors = parsed.get("errors")?.as_object()?;
    let (field, message) = errors.iter().next()?;
    let mut form = FormState::with_error(field, message.as_str()?, &Map::new());
    for (field, message) in errors.iter().skip(1) {
        if let Some(message) = message.as_str() {
            form = form.and(field, message);
        }
    }
    Some(form)
}

/// What a screen is told when its form did not go through.
#[derive(Debug, Clone, Default)]
pub struct Refusal {
    pub form: FormState,
    /// What went wrong that is no field's.
    pub message: Option<String>,
}

/// Sends a form through the handler of its route on Prism's background
/// pool. Done, the browser gets the cookies the handler set and loads the
/// page it sends to, which shows its message. Refused, `refused` puts what
/// is wrong in the screen.
pub fn submit<T, F, Fut>(
    cx: &mut Context<T>,
    viewer: Viewer,
    call: F,
    refused: impl FnOnce(&mut T, Refusal) + 'static,
) where
    T: 'static,
    F: FnOnce(Viewer, Browser) -> Fut + Send + 'static,
    Fut: Future<Output = Response>,
{
    send(cx, viewer, call, refused, false);
}

/// [`submit`] for a form that signs someone in: done, the browser gets a
/// new Prism id first, so that one planted before opens nothing.
pub fn submit_sign_in<T, F, Fut>(
    cx: &mut Context<T>,
    viewer: Viewer,
    call: F,
    refused: impl FnOnce(&mut T, Refusal) + 'static,
) where
    T: 'static,
    F: FnOnce(Viewer, Browser) -> Fut + Send + 'static,
    Fut: Future<Output = Response>,
{
    send(cx, viewer, call, refused, true);
}

fn send<T, F, Fut>(
    cx: &mut Context<T>,
    viewer: Viewer,
    call: F,
    refused: impl FnOnce(&mut T, Refusal) + 'static,
    signs_in: bool,
) where
    T: 'static,
    F: FnOnce(Viewer, Browser) -> Fut + Send + 'static,
    Fut: Future<Output = Response>,
{
    let here = here(cx).unwrap_or_else(|| "/".into());
    cx.spawn(async move |this, cx| {
        let done = cx
            .background(move || {
                // The handler gets the viewer of now, never the handshake's.
                let Some(viewer) = viewer.current() else {
                    return Outcome::Go(Vec::new(), here);
                };
                let browser = viewer.browser();
                let response = viewer.block_on(call(viewer.clone(), browser.clone()));
                let answer = viewer.block_on(Answer::read(response));
                outcome(&viewer, &browser, &answer)
            })
            .await;
        let refusal = match done {
            Outcome::Go(cookies, location) => {
                if signs_in {
                    let _ = cx.renew_browser_id().await;
                }
                match set_cookies_and_open(&cx, cookies, location).await {
                    Ok(()) => return,
                    Err(error) => Refusal {
                        message: Some(error),
                        ..Refusal::default()
                    },
                }
            }
            Outcome::Refused(form) => Refusal {
                form,
                message: None,
            },
            Outcome::Failed(message) => Refusal {
                message: Some(message),
                ..Refusal::default()
            },
        };
        cx.update_entity(&this, |screen, _| refused(screen, refusal));
    });
}

/// `AuthenticationResponseJSON` as the sign-in handler reads it: the id
/// and the three fields of the response, base64url.
pub fn flatten_assertion(assertion: &str) -> Map<String, Value> {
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

/// `{"name": value}` for a handler's [`Input`](crate::input::Input).
pub fn input<'a>(fields: impl IntoIterator<Item = (&'a str, Value)>) -> Map<String, Value> {
    fields
        .into_iter()
        .map(|(name, value)| (name.to_string(), value))
        .collect()
}

// --- Fields ------------------------------------------------------------------

/// A text box of a form (`.input`): 36px high, its border the control's,
/// the brand's while it has the focus.
pub fn text_box(value: impl Into<String>, invalid: bool) -> TextInput {
    text_input()
        .value(value.into())
        .w_full()
        .h(36.)
        .px(12.)
        .text_size(14.)
        .rounded(8.)
        .border(1.)
        .border_color(if invalid {
            color::critical()
        } else {
            color::border_control()
        })
        .bg(color::input())
        .text_color(color::text())
        .focus(|s| s.border_color(color::border_focus()))
}

/// A field (`.field`): its label, the control, then its error or its help.
pub fn field(
    label: &str,
    optional: bool,
    control: impl IntoElement,
    error: Option<&str>,
    help: Option<&str>,
) -> Div {
    div()
        .flex_col()
        .gap(6.)
        .min_w(0.)
        .child(
            div()
                .flex_row()
                .items_center()
                .gap(6.)
                .child(
                    text(label.to_string())
                        .text_size(13.)
                        .line_height(20.)
                        .medium()
                        .text_color(color::text())
                        .accessibility_hidden(),
                )
                .when(optional, |row| {
                    row.child(
                        text("Optional")
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_tertiary())
                            .accessibility_hidden(),
                    )
                }),
        )
        .child(control)
        .when_some(error.map(str::to_string), |field, error| {
            field.child(
                text(error)
                    .attr("data-field-error", "")
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_critical()),
            )
        })
        .when_some(help.map(str::to_string), |field, help| {
            field.child(
                text(help)
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_secondary()),
            )
        })
}

/// A text field whose every edit `on_input` gets.
pub fn text_field(
    label: &str,
    value: &str,
    error: Option<&str>,
    help: Option<&str>,
    on_input: Handler<InputEvent>,
) -> Div {
    field(
        label,
        false,
        text_box(value, error.is_some())
            .accessibility_label(label.to_string())
            .on_input(on_input),
        error,
        help,
    )
}

/// A password field. What is typed in it is never drawn back by the server.
pub fn password_field(
    label: &str,
    value: &str,
    error: Option<&str>,
    help: Option<&str>,
    on_input: Handler<InputEvent>,
) -> Div {
    secret_field(label, value, error, help, "current-password", on_input)
}

/// A field for a password that is being chosen, which a password manager
/// offers to make and keep.
pub fn new_password_field(
    label: &str,
    value: &str,
    error: Option<&str>,
    help: Option<&str>,
    on_input: Handler<InputEvent>,
) -> Div {
    secret_field(label, value, error, help, "new-password", on_input)
}

fn secret_field(
    label: &str,
    value: &str,
    error: Option<&str>,
    help: Option<&str>,
    autocomplete: &str,
    on_input: Handler<InputEvent>,
) -> Div {
    field(
        label,
        false,
        text_box(value, error.is_some())
            .secure(true)
            .attr("autocomplete", autocomplete)
            .accessibility_label(label.to_string())
            .on_input(on_input),
        error,
        help,
    )
}

/// The help under the password that confirms a change, the same everywhere.
pub const PASSWORD_HELP: &str = "Your account password, to confirm it is you.";

/// The first error of a form, above its fields.
pub fn form_banner(refusal: &Refusal) -> Option<Div> {
    refusal
        .message
        .clone()
        .or_else(|| refusal.form.first_error().map(str::to_string))
        .map(|message| banner(Tone::Critical, message, None).accessibility_role(prism::Role::Alert))
}

// --- Buttons -------------------------------------------------------------------

/// A destructive button (`.button--critical`).
pub fn critical_pill(label_: &str) -> Div {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .h(32.)
        .px(12.)
        .rounded(999.)
        .bg(color::critical())
        .hover(|s| s.opacity(0.9))
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Button)
        .accessibility_label(label_.to_string())
        .child(
            text(label_.to_string())
                .text_size(13.)
                .line_height(20.)
                .medium()
                .nowrap()
                .text_color(prism::rgb(0xffffff))
                .accessibility_hidden(),
        )
}

/// A destructive action that reads as text (`.button--critical-text`).
pub fn critical_text_pill(label_: &str, enabled: bool) -> Div {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .h(32.)
        .px(12.)
        .rounded(999.)
        .accessibility_role(prism::Role::Button)
        .accessibility_label(label_.to_string())
        .accessibility_disabled(!enabled)
        .when(enabled, |button| {
            button
                .hover(|s| s.bg(color::fill_secondary()))
                .cursor(prism::Cursor::Pointer)
        })
        .child(
            text(label_.to_string())
                .text_size(13.)
                .line_height(20.)
                .medium()
                .nowrap()
                .text_color(if enabled {
                    color::text_critical()
                } else {
                    color::text_tertiary()
                })
                .accessibility_hidden(),
        )
}

/// A button that is busy or may not be used: dimmed and inert.
pub fn inert(button: Div, inert: bool) -> Div {
    button.when(inert, |button| {
        button
            .opacity(0.6)
            .accessibility_disabled(true)
            .cursor(prism::Cursor::Default)
    })
}

/// A button that runs `on_click`, unless it is busy.
pub fn action(button: Div, busy: bool, on_click: Handler<prism::ClickEvent>) -> Div {
    if busy {
        inert(button, true)
    } else {
        button.on_click(on_click)
    }
}

// --- Rows, sections, dialogs ----------------------------------------------------

/// A row of a card (`.detail-row`): its name, the line under it, and what it
/// does on the right.
pub fn detail_row(
    label: impl Into<String>,
    description: impl Into<String>,
    action: Option<Div>,
) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(16.)
        .min_w(0.)
        .px(20.)
        .py(14.)
        .border_bottom(1., color::border_secondary())
        .child(
            div()
                .flex_col()
                .gap(2.)
                .flex_1()
                .min_w(0.)
                .child(
                    text(label)
                        .text_size(14.)
                        .line_height(20.)
                        .medium()
                        .text_color(color::text()),
                )
                .child(
                    text(description)
                        .text_size(13.)
                        .line_height(20.)
                        .text_color(color::text_secondary()),
                ),
        )
        .when_some(action, |row, action| row.child(action))
}

/// A row with a switch on its right (`.setting-row`). The row says what
/// the switch turns on: the switch has no text of its own.
pub fn setting_row(title: &str, description: &str, control: Div) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(16.)
        .min_w(0.)
        .p(16.)
        .rounded(12.)
        .border(1.)
        .border_color(color::border_secondary())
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
        .child(control)
}

/// A section of a page (`.section`): its title, with a badge, and what it
/// is for on the left; its card on the right, or under it when narrow.
pub fn section(id: &str, title: &str, badge: Option<&str>, description: &str, content: Div) -> Div {
    div()
        .attr("data-section", id)
        .flex_row()
        .flex_wrap()
        .items_start()
        .gap(24.)
        .min_w(0.)
        .child(
            div()
                .flex_col()
                .gap(4.)
                .w(280.)
                .flex_shrink_0()
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .gap(8.)
                        .child(
                            text(title.to_string())
                                .heading(2)
                                .text_size(16.)
                                .line_height(24.)
                                .semibold()
                                .text_color(color::text()),
                        )
                        .when_some(badge, |row, badge| {
                            row.child(crate::live::chrome::plain_badge(badge, Tone::Neutral))
                        }),
                )
                .child(
                    text(description.to_string())
                        .text_size(13.)
                        .line_height(20.)
                        .text_color(color::text_secondary()),
                ),
        )
        .child(div().flex_col().flex_1().min_w(320.).child(content))
}

/// A dialog of a page (`.dialog--sm`): its title and subtitle with a close
/// button, its fields, then its buttons.
pub fn dialog_frame(
    name: &str,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    body: Div,
    footer: Div,
    close: Handler<prism::ClickEvent>,
) -> Div {
    let buttons = div()
        .flex_row()
        .items_center()
        .gap(8.)
        .child(pill("Cancel", Look::Secondary, None).on_click(close.clone()))
        .child(footer);
    dialog_frame_with(name, title, subtitle, body, buttons, close)
}

/// [`dialog_frame`] whose footer holds `buttons` alone, with no Cancel.
pub fn dialog_frame_with(
    name: &str,
    title: impl Into<String>,
    subtitle: impl Into<String>,
    body: Div,
    buttons: Div,
    close: Handler<prism::ClickEvent>,
) -> Div {
    div()
        .attr("data-dialog", name)
        .flex_col()
        .w_full()
        .max_w(440.)
        .bg(color::surface())
        .rounded(16.)
        .accessibility_role(prism::Role::Dialog)
        .child(
            div()
                .flex_row()
                .items_start()
                .gap(12.)
                .pl(24.)
                .pr(16.)
                .pt(20.)
                .pb(4.)
                .child(
                    div()
                        .flex_col()
                        .gap(4.)
                        .flex_1()
                        .min_w(0.)
                        .child(
                            text(title)
                                .heading(2)
                                .text_size(18.)
                                .line_height(28.)
                                .semibold()
                                .text_color(color::text()),
                        )
                        .child(
                            text(subtitle)
                                .text_size(13.)
                                .line_height(20.)
                                .text_color(color::text_secondary()),
                        ),
                )
                .child(icon_button("x", "Close").on_click(close)),
        )
        .child(div().flex_col().gap(16.).px(24.).py(16.).child(body))
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(8.)
                .px(24.)
                .pt(8.)
                .pb(20.)
                .child(buttons),
        )
}

/// [`dialog_frame`] in a modal dialog, open while `open` is.
///
/// Prism draws a dialog's content once its client runs. On the first paint
/// of a page whose dialog is open (a refused form, an address that names
/// it), the same frame is drawn over a scrim instead, so that the page
/// says at once what the dialog says; the live session then opens the
/// dialog itself in its place.
pub fn modal(cx: &App, frame: Div, open: bool, close: Handler<prism::BackEvent>) -> Div {
    if open && !is_live(cx) {
        return div()
            .attr("data-modal", "first-paint")
            .fixed()
            .inset(0.)
            .z_index(50)
            .flex_col()
            .items_center()
            .justify_center()
            .p(16.)
            .bg(prism::rgba(0x0b0f12, 0.55))
            .child(frame);
    }
    div().child(dialog(frame).open(open).on_dismiss(close))
}

// --- The screens before sign-in -------------------------------------------------

/// The logo with its wordmark on a card (`.logo`).
pub fn logo() -> Div {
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

/// A screen before sign-in (`.auth`): the card in the middle of the dark
/// frame, and what the instance lets visitors do under it. `wide` for the
/// consent screen.
pub fn auth_screen(
    name: &str,
    title: &str,
    heading: impl Into<String>,
    subtitle: impl Into<String>,
    content: Div,
    footnote: &str,
    wide: bool,
) -> prism::Screen {
    screen(title.to_string()).child(
        div()
            .attr("data-screen", name)
            .flex_col()
            .items_center()
            .size_full()
            .bg(color::frame())
            .child(
                scroll().size_full().child(
                    div()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(24.)
                        .w_full()
                        .min_h(prism::relative(1.))
                        .px(16.)
                        .py(32.)
                        .child(
                            div()
                                .flex_col()
                                .gap(24.)
                                .w_full()
                                .max_w(if wide { 560. } else { 420. })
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
                                            text(heading)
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
                                .child(content),
                        )
                        .child(
                            text(footnote.to_string())
                                .text_size(12.)
                                .line_height(16.)
                                .text_center()
                                .text_color(color::on_frame_secondary()),
                        ),
                ),
            ),
    )
}

/// What an auth screen says under its card.
pub fn footnote(registration_open: bool) -> &'static str {
    if registration_open {
        "Self-hosted · registration open"
    } else {
        "Self-hosted · invite-only"
    }
}

/// A full-width button of an auth card (`.button--block`): 44px high.
pub fn block_button(label_: &str, look: Look, icon_name: Option<&str>) -> Div {
    pill(label_, look, icon_name).w_full().h(44.).px(20.)
}

/// A screen that shows nothing: the viewer may not look at it, and the
/// server is asked for the page instead.
pub fn nothing(title: &str) -> prism::Screen {
    screen(title.to_string()).child(div())
}

/// Shows `message` as a toast of danger.
pub fn toast_error(cx: &mut App, message: impl Into<String>) {
    ui::show_toast(cx, ui::toast(message.into()).tone(ui::Variant::Danger));
}

/// An icon in the color of the secondary text.
pub fn muted_icon(name: &str, size: f32) -> prism::Picture {
    icon(name, size).text_color(color::icon_secondary())
}

/// A button that puts `copied` on the clipboard (`.copy-button`), named for
/// screen readers by `label_`.
pub fn copy_button(label_: &str, copied: impl Into<String>) -> Div {
    crate::live::chrome::icon_button("copy", label_.to_string())
        .attr("data-copy", "")
        .copy_on_click(copied.into())
}
