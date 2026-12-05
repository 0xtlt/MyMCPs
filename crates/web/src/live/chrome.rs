//! The look of the live screens, from `docs/design-system.md`: the colors
//! of `app.css` as Prism colors, the frame with its navigation, and the
//! pieces every screen is made of (page header, cards, badges).

use std::rc::Rc;

use axum::extract::{OriginalUri, State};
use axum::response::IntoResponse;
use mymcps_core::models::{McpStatus, User};
use prism::prelude::*;
use prism::ui::{self, Theme};
use prism::{ClickEvent, Color, Div, Handler, Params, adaptive, rgb};
use serde_json::{Map, json};

use crate::auth::{Auth, CurrentUser};
use crate::input::Input;
use crate::live::bridge::{Answer, Viewer, set_cookies_and_open};
use crate::live::{flashes, is_screen};
use crate::routes::home::TokenState;
use crate::views::label;

/// Inter and JetBrains Mono, served from the instance's own assets.
pub const FONTS_CSS: &str = "@font-face{font-family:\"Inter\";font-style:normal;font-weight:100 900;\
font-display:swap;src:url(\"{inter}\") format(\"woff2\")}\
@font-face{font-family:\"JetBrains Mono\";font-style:normal;font-weight:100 800;\
font-display:swap;src:url(\"{mono}\") format(\"woff2\")}";

pub const FONT_SANS: &str = "\"Inter\", ui-sans-serif, system-ui, -apple-system, \"Segoe UI\", Roboto, \"Helvetica Neue\", Arial, sans-serif";

/// The tokens of `app.css` the screens use, light and dark.
pub mod color {
    use prism::{Color, adaptive, rgb};

    pub fn frame() -> Color {
        adaptive(rgb(0x0b0f12), rgb(0x050708))
    }
    pub fn frame_selected() -> Color {
        adaptive(rgb(0x1b2228), rgb(0x141a1e))
    }
    pub fn on_frame() -> Color {
        rgb(0xc5ccd1)
    }
    pub fn on_frame_active() -> Color {
        rgb(0xfafbfb)
    }
    pub fn on_frame_secondary() -> Color {
        rgb(0x808b93)
    }
    pub fn canvas() -> Color {
        adaptive(rgb(0xf7f9fa), rgb(0x101519))
    }
    pub fn surface() -> Color {
        adaptive(rgb(0xffffff), rgb(0x1b2228))
    }
    pub fn surface_secondary() -> Color {
        adaptive(rgb(0xfafbfb), rgb(0x171d22))
    }
    pub fn border() -> Color {
        adaptive(rgb(0xdde2e5), rgb(0x2f3940))
    }
    pub fn text() -> Color {
        adaptive(rgb(0x141a1e), rgb(0xf4f6f7))
    }
    pub fn text_secondary() -> Color {
        adaptive(rgb(0x4a555d), rgb(0xc5ccd1))
    }
    pub fn text_tertiary() -> Color {
        adaptive(rgb(0x66727a), rgb(0x9aa4ab))
    }
    pub fn brand() -> Color {
        adaptive(rgb(0x395667), rgb(0xdce6eb))
    }
    pub fn on_brand() -> Color {
        adaptive(rgb(0xffffff), rgb(0x0b0f12))
    }
    pub fn text_brand() -> Color {
        adaptive(rgb(0x395667), rgb(0xb9ccd6))
    }
    pub fn critical() -> Color {
        rgb(0xd92d20)
    }
}

/// The theme of Prism's own components (buttons, fields, toasts).
pub fn theme() -> Theme {
    let mut theme = Theme::system().accent(color::brand());
    theme.on_accent = color::on_brand();
    theme.background = color::canvas();
    theme.surface = color::surface();
    theme.surface_alt = adaptive(rgb(0xeceff1), rgb(0x252d33));
    theme.text = color::text();
    theme.muted = color::text_tertiary();
    theme.border = color::border();
    theme.danger = color::critical();
    theme.success = adaptive(rgb(0x2e9a4b), rgb(0x4cc26d));
    theme.radius = 8.;
    theme.font_size = 14.;
    theme
}

/// The tone of a badge or a banner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Critical,
    Info,
}

impl Tone {
    fn colors(self) -> (Color, Color) {
        match self {
            Tone::Neutral => (
                adaptive(rgb(0xeceff1), rgb(0x252d33)),
                adaptive(rgb(0x3d4850), rgb(0xc5ccd1)),
            ),
            Tone::Success => (
                adaptive(rgb(0xe4f8e9), rgb(0x10291a)),
                adaptive(rgb(0x0f3d1d), rgb(0xa6e9b8)),
            ),
            Tone::Warning => (
                adaptive(rgb(0xfff0cc), rgb(0x332400)),
                adaptive(rgb(0x4a3000), rgb(0xffd98a)),
            ),
            Tone::Critical => (
                adaptive(rgb(0xffe8e6), rgb(0x3a1512)),
                adaptive(rgb(0x6b0f0a), rgb(0xffb4ad)),
            ),
            Tone::Info => (
                adaptive(rgb(0xdaf3fc), rgb(0x082c3a)),
                adaptive(rgb(0x063f54), rgb(0x9fddf4)),
            ),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Tone::Neutral => "neutral",
            Tone::Success => "success",
            Tone::Warning => "warning",
            Tone::Critical => "critical",
            Tone::Info => "info",
        }
    }
}

/// A small label with a tone, such as an MCP's status.
pub fn badge(text_: impl Into<String>, tone: Tone) -> Div {
    let (bg, fg) = tone.colors();
    div()
        .attr("data-badge", tone.name())
        .flex_row()
        .px(8.)
        .py(2.)
        .rounded(999.)
        .bg(bg)
        .child(text(text_).text_size(12.).medium().text_color(fg).nowrap())
}

pub fn mcp_status_badge(status: McpStatus) -> Div {
    let tone = match status {
        McpStatus::Ready => Tone::Success,
        McpStatus::Error => Tone::Critical,
        McpStatus::Draft => Tone::Warning,
    };
    badge(crate::views::mcp_status_label(status), tone)
}

pub fn token_state_badge(state: TokenState) -> Div {
    match state {
        TokenState::Active => badge("Active", Tone::Success),
        TokenState::Expiring => badge("Expiring", Tone::Warning),
        TokenState::Expired => badge("Expired", Tone::Neutral),
        TokenState::Revoked => badge("Revoked", Tone::Neutral),
    }
}

/// A banner across the page: a title and what to do.
pub fn banner(tone: Tone, title: impl Into<String>, body: Option<String>) -> Div {
    let (bg, fg) = tone.colors();
    div()
        .attr("data-banner", tone.name())
        .flex_col()
        .gap(4.)
        .p(12.)
        .rounded(8.)
        .bg(bg)
        .child(text(title).semibold().text_color(fg))
        .when_some(body, |banner, body| banner.child(text(body).text_color(fg)))
}

/// A raised surface for a section of a page.
pub fn card() -> Div {
    div()
        .flex_col()
        .gap(12.)
        .p(16.)
        .rounded(12.)
        .bg(color::surface())
        .border(1.)
        .border_color(color::border())
}

/// The title of a card, with what goes on its right.
pub fn card_header(title: impl Into<String>) -> Div {
    div()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .child(
            text(title)
                .heading(2)
                .text_size(16.)
                .semibold()
                .text_color(color::text()),
        )
}

/// The title of a page and the sentence under it.
pub fn page_header(title: impl Into<String>, subtitle: impl Into<String>) -> Div {
    div()
        .flex_row()
        .flex_wrap()
        .items_start()
        .justify_between()
        .gap(16.)
        .child(
            div()
                .flex_col()
                .gap(4.)
                .flex_1()
                .min_w(240.)
                .child(
                    text(title)
                        .heading(1)
                        .text_size(22.)
                        .semibold()
                        .text_color(color::text()),
                )
                .child(text(subtitle).text_color(color::text_secondary())),
        )
}

/// What a click on a link does: in the app for a screen, a page load for
/// the pages the server draws.
pub fn open(path: impl Into<String>) -> Handler<ClickEvent> {
    let path = path.into();
    Rc::new(move |_: &ClickEvent, cx: &mut App| cx.open_url(path.clone()))
}

/// A link to `path`: an `<a href>` that opens a screen in the app, or loads
/// another page of the instance.
pub fn link_to(element: Div, path: &str) -> Div {
    if is_screen(path) {
        element.link(path)
    } else {
        element.link(path).on_click(open(path))
    }
}

/// A navigation entry: like [`link_to`], but the screen it opens replaces
/// the one shown instead of stacking on it, as a sidebar does.
pub fn nav_link_to(element: Div, path: &str) -> Div {
    if is_screen(path) {
        element.link_root(path)
    } else {
        element.link(path).on_click(open(path))
    }
}

/// A themed button that leads to `path`.
pub fn link_button(label_: &str, path: &str) -> ui::Button {
    let button = ui::button(label_).link(path);
    if is_screen(path) {
        button
    } else {
        button.on_click(open(path))
    }
}

/// One of a few choices that filter or scope a screen (a period, a
/// client, a status): pressed while it is the one in effect, which screen
/// readers hear (`aria-pressed`) and the page shows.
pub fn choice(label_: impl Into<String>, chosen: bool, on_click: Handler<ClickEvent>) -> Div {
    let label_ = label_.into();
    div()
        .flex_row()
        .items_center()
        .px(10.)
        .py(5.)
        .rounded(8.)
        .border(1.)
        .border_color(if chosen {
            color::brand()
        } else {
            color::border()
        })
        .bg(if chosen {
            color::brand()
        } else {
            color::surface()
        })
        .accessibility_role(prism::Role::Button)
        .accessibility_label(label_.clone())
        .accessibility_checked(chosen)
        .child(
            text(label_)
                .text_size(13.)
                .medium()
                .text_color(if chosen {
                    color::on_brand()
                } else {
                    color::text_secondary()
                })
                .nowrap()
                .accessibility_hidden(),
        )
        .on_click(on_click)
}

/// The screen shown for a path no screen draws (an app link the client
/// followed): it loads that page from the server.
pub struct Elsewhere;

impl Render for Elsewhere {
    fn render(&mut self, _: &mut Context<Self>) -> impl IntoElement {
        screen("MyMCPs").child(
            div()
                .p(24.)
                .gap(12.)
                .child(text("Page not found").text_size(20.).semibold())
                .child(link_button("Go home", "/")),
        )
    }
}

pub fn elsewhere(cx: &mut App, _: &Params) -> Entity<Elsewhere> {
    if let Some(path) = cx.current_path().map(str::to_string)
        && !is_screen(&path)
        && cx.page_request().is_none()
    {
        cx.open_url(path);
    }
    cx.set_page_status(404);
    cx.new_entity(|_| Elsewhere)
}

/// Shows the messages the previous request flashed, once.
pub fn show_flashes(cx: &mut App) {
    let (success, error) = flashes(cx);
    if let Some(message) = error {
        ui::show_toast(cx, ui::toast(message).tone(ui::Variant::Danger));
    }
    if let Some(message) = success {
        ui::show_toast(cx, ui::toast(message));
    }
}

/// Runs a handler on Prism's background pool, then gives the browser the
/// cookies it set and loads the page it sends to. `call` gets the browser's
/// session and cookies, and answers where to go (`None`: nowhere).
pub fn run_handler<F, Fut>(viewer: Viewer, call: F) -> Handler<ClickEvent>
where
    F: Fn(Viewer, crate::live::bridge::Browser) -> Fut + Clone + Send + Sync + 'static,
    Fut: std::future::Future<Output = Option<Answer>>,
{
    Rc::new(move |_: &ClickEvent, cx: &mut App| {
        let viewer = viewer.clone();
        let call = call.clone();
        cx.spawn(async move |cx| {
            let state = viewer.state.clone();
            let done = cx
                .background(move || {
                    let browser = viewer.browser();
                    let answer = viewer.block_on(call(viewer.clone(), browser.clone()))?;
                    Some((browser.outgoing(&state), answer))
                })
                .await;
            if let Some((cookies, answer)) = done {
                let path = answer.location.unwrap_or_else(|| "/".into());
                if let Err(error) = set_cookies_and_open(&cx, cookies, path).await {
                    cx.update(|cx| ui::show_toast(cx, ui::toast(error).tone(ui::Variant::Danger)));
                }
            }
        });
    })
}

/// Sign out: what `POST /logout` does.
fn log_out(viewer: &Viewer) -> Handler<ClickEvent> {
    run_handler(viewer.clone(), |viewer, browser| async move {
        let user = viewer.user()?.clone();
        let response = crate::routes::auth::logout(
            State(viewer.state.clone()),
            browser.session,
            browser.cookies,
            OriginalUri("/logout".parse().ok()?),
            CurrentUser(user),
        )
        .await
        .into_response();
        Some(Answer::read(response).await)
    })
}

/// Work in another team: what `POST /teams/switch` does.
fn switch_team(viewer: &Viewer, team_id: i64) -> Handler<ClickEvent> {
    run_handler(viewer.clone(), move |viewer, browser| async move {
        let user = viewer.user()?.clone();
        let auth = Auth {
            user: Some(user.clone()),
            teams: viewer.page.teams.clone(),
            team: viewer.page.team.clone(),
        };
        let mut input = Map::new();
        input.insert("teamId".into(), json!(team_id));
        let response = crate::routes::teams::switch(
            State(viewer.state.clone()),
            browser.session,
            auth,
            CurrentUser(user),
            http::HeaderMap::new(),
            Input(input),
        )
        .await
        .into_response();
        Some(Answer::read(response).await)
    })
}

fn nav_item(current: &str, path: &str, label_: &str, count: Option<i64>) -> Div {
    let selected = if path == "/" {
        current == "/"
    } else {
        current.starts_with(path)
    };
    let item = div()
        .attr("data-nav", path.trim_start_matches('/'))
        .flex_row()
        .items_center()
        .justify_between()
        .gap(8.)
        .px(10.)
        .py(7.)
        .rounded(6.)
        .when(selected, |item| {
            item.bg(color::frame_selected())
                .attr("data-current", "page")
        })
        .hover(|s| s.bg(color::frame_selected()))
        .child(
            text(label_)
                .text_size(14.)
                .medium()
                .text_color(if selected {
                    color::on_frame_active()
                } else {
                    color::on_frame()
                }),
        )
        .when_some(count.filter(|count| *count > 0), |item, count| {
            item.child(
                div().px(6.).rounded(999.).bg(color::brand()).child(
                    text(count.to_string())
                        .text_size(12.)
                        .text_color(color::on_brand()),
                ),
            )
        });
    nav_link_to(item, path)
}

fn nav_section(title: &str) -> Div {
    div().px(10.).pt(12.).pb(4.).child(
        text(title)
            .text_size(11.)
            .semibold()
            .uppercase()
            .text_color(color::on_frame_secondary()),
    )
}

fn sidebar(viewer: &Viewer, user: &User, current: &str) -> Div {
    let page = &viewer.page;
    let admin = viewer.is_admin();
    let mut nav = div().flex_col().gap(2.);
    if let Some(team) = viewer.team() {
        let mut teams = div().flex_col().gap(2.).child(nav_section("Team"));
        for membership in &page.teams {
            let is_current = membership.team.id == team.team.id;
            let entry = div()
                .attr("data-team", membership.team.id.to_string())
                .px(10.)
                .py(6.)
                .rounded(6.)
                .when(is_current, |entry| entry.bg(color::frame_selected()))
                .hover(|s| s.bg(color::frame_selected()))
                .child(
                    text(membership.team.name.clone())
                        .text_size(14.)
                        .text_color(if is_current {
                            color::on_frame_active()
                        } else {
                            color::on_frame()
                        }),
                );
            // The team worked in is the current one; another is a button
            // that switches to it.
            teams = teams.child(if is_current {
                entry.accessibility_current(true)
            } else {
                entry
                    .accessibility_role(prism::Role::Button)
                    .accessibility_label(format!("Switch to {}", membership.team.name))
                    .on_click(switch_team(viewer, membership.team.id))
            });
        }
        teams = teams.child(link_to(
            div().px(10.).py(6.).child(
                text("+ Create team")
                    .text_size(14.)
                    .text_color(color::on_frame_secondary()),
            ),
            "/teams/new",
        ));
        nav = nav.child(teams);
    }
    nav = nav
        .child(nav_section("Overview"))
        .child(nav_item(current, "/", "Home", None))
        .child(nav_section("Gateway"))
        .child(nav_item(current, "/mcps", "MCPs", None))
        .child(nav_item(current, "/tokens", "Access tokens", None))
        .when(admin, |nav| {
            nav.child(nav_item(current, "/credentials", "Credentials", None))
                .child(nav_item(current, "/tailnets", "Tailnets", None))
        })
        .child(nav_item(
            current,
            "/approvals",
            "Approvals",
            Some(page.pending_approvals),
        ))
        .when(admin, |nav| {
            nav.child(nav_section("Observability"))
                .child(nav_item(current, "/logs", "Logs", None))
                .child(nav_item(current, "/analytics", "Analytics", None))
        })
        .child(nav_section("Instance"))
        .child(nav_item(current, "/team", "Team", None))
        .when(page.super_admin, |nav| {
            nav.child(nav_item(current, "/users", "Users", None))
        })
        .child(nav_item(current, "/settings", "Settings", None));

    let gateway = match (page.gateway_url(), page.app_url_configured) {
        (Some(url), true) => Some(
            div()
                .attr("data-gateway", url.clone())
                .flex_col()
                .gap(4.)
                .p(10.)
                .rounded(8.)
                .border(1.)
                .border_color(rgb(0x252d33))
                .child(
                    text("● Gateway online")
                        .text_size(12.)
                        .text_color(rgb(0x4cc26d)),
                )
                .child(
                    text(
                        url.split_once("://")
                            .map_or(url.clone(), |(_, rest)| rest.to_string()),
                    )
                    .text_size(12.)
                    .font_mono()
                    .text_color(color::on_frame())
                    .copy_on_click(url),
                ),
        ),
        _ => None,
    };

    div()
        .attr("data-sidebar", "")
        .flex_col()
        .justify_between()
        .gap(16.)
        .w(240.)
        .flex_shrink_0()
        .h_full()
        .p(12.)
        .bg(color::frame())
        .child(
            div()
                .flex_col()
                .gap(12.)
                .child(
                    text("MyMCPs")
                        .text_size(18.)
                        .semibold()
                        .text_color(color::on_frame_active())
                        .px(10.)
                        .py(6.),
                )
                .child(scroll().flex_1().child(nav)),
        )
        .child(
            div()
                .flex_col()
                .gap(10.)
                .when_some(gateway, |footer, gateway| footer.child(gateway))
                .child(
                    div()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(8.)
                        .child(
                            div()
                                .flex_col()
                                .child(
                                    text(user.display_name().to_string())
                                        .text_size(14.)
                                        .medium()
                                        .text_color(color::on_frame_active())
                                        .truncate(),
                                )
                                .when_some(viewer.team(), |who, team| {
                                    who.child(
                                        text(label(team.role.as_str()))
                                            .text_size(12.)
                                            .text_color(color::on_frame_secondary()),
                                    )
                                }),
                        )
                        .child(
                            button("Log out")
                                .attr("data-action", "logout")
                                .px(10.)
                                .py(6.)
                                .rounded(6.)
                                .bg(color::frame_selected())
                                .text_color(color::on_frame())
                                .on_click(log_out(viewer)),
                        ),
                ),
        )
}

/// A screen of a signed-in person: the navigation, then `content` in the
/// scrolling panel.
pub fn app_screen(viewer: &Viewer, current: &str, title: &str, content: Div) -> prism::Screen {
    let Some(user) = viewer.user() else {
        return screen(title.to_string()).child(div());
    };
    let panel = div()
        .flex_col()
        .gap(20.)
        .w_full()
        .max_w(1200.)
        .mx_auto()
        .p(24.)
        .when(!viewer.page.app_url_configured, |panel| {
            panel.child(banner(
                Tone::Warning,
                "Set APP_URL to enable public links",
                Some(
                    "Define APP_URL as this instance’s public HTTPS origin, then redeploy.".into(),
                ),
            ))
        })
        .child(content);
    screen(title.to_string()).child(
        div()
            .attr(
                "data-screen",
                if current == "/" {
                    "home"
                } else {
                    current.trim_start_matches('/')
                },
            )
            .flex_row()
            .size_full()
            .bg(color::canvas())
            .child(sidebar(viewer, user, current))
            .child(scroll().flex_1().h_full().child(panel)),
    )
}
