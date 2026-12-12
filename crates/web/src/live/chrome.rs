//! The look of the live screens, from `docs/design-system.md`: the colors
//! of `app.css` as Prism colors, the frame with its navigation, and the
//! pieces every screen is made of (page header, cards, badges).

use std::rc::Rc;

use axum::extract::{OriginalUri, State};
use axum::response::IntoResponse;
use mymcps_core::models::{McpStatus, Membership, User};
use prism::prelude::*;
use prism::ui::{self, Theme};
use prism::{
    BackEvent, ClickEvent, Color, Div, Edges, EntityId, Handler, Menu, MenuItem, Params, adaptive,
    rgb, rgba, svg,
};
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

/// The few rules the screens need that a node style cannot say: the fixed
/// layout of a table (`.table`: its fixed columns keep their width, the
/// others share the rest and cut their text), the header row of one, the
/// navigation drawer of a narrow window (`.sidebar` as a popover in
/// `app.css`: on the left edge, the full height, sliding in over a dim), and
/// the Large controls of a narrow window.
pub const APP_CSS: &str = "body dialog.prism-overlay-box:has([data-nav-drawer]){inset:0 auto 0 0;margin:0;width:min(280px,calc(100vw - 48px));max-width:none;height:auto;max-height:none;\
overflow:hidden;background:#0b0f12;border-right:1px solid #252d33;box-shadow:0 0 2px rgb(11 15 18/20%),0 4px 8px rgb(11 15 18/6%),0 12px 24px rgb(11 15 18/8%),0 32px 64px rgb(11 15 18/12%);\
animation:mm-drawer-in .18s cubic-bezier(.2,0,0,1)}\
body dialog.prism-overlay-box:has([data-nav-drawer])::backdrop{background:rgb(11 15 18/55%);-webkit-backdrop-filter:none;backdrop-filter:none;animation:mm-fade-in .18s ease-out}\
html:has(dialog[open] [data-nav-drawer]){overflow:hidden}\
@keyframes mm-drawer-in{from{translate:-100% 0}}@keyframes mm-fade-in{from{opacity:0}}\
@media (prefers-reduced-motion:reduce){body dialog.prism-overlay-box:has([data-nav-drawer]),body dialog.prism-overlay-box:has([data-nav-drawer])::backdrop{animation:none}}\
@media not all and (min-width:768px){:is(#prism-root,body) [data-page-header]>:not(:first-child){min-height:44px}\
:is(#prism-root,body) [data-section=decision]>[role]{flex:1 1 0;min-height:44px}}\
:is(#prism-root,body) [data-table] .prism-table{table-layout:fixed;border-collapse:separate;border-spacing:0}\
:is(#prism-root,body) [data-table] .prism-table th{height:40px;padding-top:0;padding-bottom:0;background:#fafbfb;border-bottom:1px solid #eceff1;white-space:nowrap;overflow:hidden}\
:is(#prism-root,body) [data-table] .prism-table td{height:56px;overflow:hidden}\
:is(#prism-root,body) [data-table] .prism-table :is(th,td):first-child{padding-left:20px}\
:is(#prism-root,body) [data-table] .prism-table :is(th,td):last-child{padding-right:20px}\
:is(#prism-root,body) [data-table] .prism-table td>*{max-width:100%}\
body .prism-menu{min-width:180px;max-width:320px;padding:4px;gap:1px;border:0;border-radius:12px;background:#fff;color:#141a1e;\
box-shadow:0 0 2px rgb(11 15 18/20%),0 2px 4px rgb(11 15 18/5%),0 6px 12px rgb(11 15 18/6%);font-size:13px;line-height:20px}\
body .prism-menu [role^=menuitem]{min-height:32px;padding:6px 8px;gap:8px;border-radius:8px;font-size:13px;line-height:20px}\
body .prism-menu [role^=menuitem]>span:first-child:empty,body .prism-menu [role=menuitemcheckbox]>span:first-child{display:none}\
body .prism-menu [role^=menuitem]:is(:hover,:focus){background:#e4e8eb}\
body .prism-menu [role=menuitemcheckbox][aria-checked=true]{font-weight:500;color:#395667;background:#eef3f6}\
body .prism-menu [role^=menuitem]:disabled{color:#9aa4ab;background:none;cursor:not-allowed}\
body .prism-menu [data-role=destructive]{color:#b42318}\
body .prism-menu [data-role=destructive]:is(:hover,:focus){background:#ffe8e6}\
body .prism-menu [role=separator]{margin:4px -4px;background:#eceff1}\
body .prism-menu .prism-menu-group{padding:6px 8px 2px;font-size:11px;line-height:16px;font-weight:500;color:#66727a;opacity:1}\
@media (prefers-color-scheme:dark){:is(#prism-root,body) [data-panel]{box-shadow:inset 0 0 0 1px #252d33}\
body dialog.prism-overlay-box:has([data-nav-drawer]){background:#050708;border-right-color:#1b2228}\
body dialog.prism-overlay-box:has([data-nav-drawer])::backdrop{background:rgb(5 7 8/72%)}\
:is(#prism-root,body) [data-table] .prism-table th{background:#171d22;border-bottom-color:#252d33}\
body .prism-menu{background:#20272d;color:#f4f6f7;box-shadow:0 0 0 1px #2f3940,0 6px 12px rgb(0 0 0/30%)}\
body .prism-menu [role^=menuitem]:is(:hover,:focus){background:#2f3940}\
body .prism-menu [role=menuitemcheckbox][aria-checked=true]{color:#fafbfb;background:#263a46}\
body .prism-menu [data-role=destructive]{color:#ffb4ad}\
body .prism-menu [data-role=destructive]:is(:hover,:focus){background:#3a1512}\
body .prism-menu [role=separator]{background:#252d33}body .prism-menu .prism-menu-group{color:#9aa4ab}}";

pub const FONT_SANS: &str = "\"Inter\", ui-sans-serif, system-ui, -apple-system, \"Segoe UI\", Roboto, \"Helvetica Neue\", Arial, sans-serif";

/// The tokens of `app.css` the screens use, light and dark: the same
/// values as its `--mm-color-*` variables, so a screen and a page the
/// server draws look the same side by side.
pub mod color {
    use prism::{Color, adaptive, rgb};

    pub fn frame() -> Color {
        adaptive(rgb(0x0b0f12), rgb(0x050708))
    }
    pub fn frame_hover() -> Color {
        adaptive(rgb(0x141a1e), rgb(0x0b0f12))
    }
    pub fn frame_selected() -> Color {
        adaptive(rgb(0x1b2228), rgb(0x141a1e))
    }
    pub fn border_frame() -> Color {
        adaptive(rgb(0x252d33), rgb(0x1b2228))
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
    pub fn icon_on_frame() -> Color {
        rgb(0x9aa4ab)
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
    pub fn surface_tertiary() -> Color {
        adaptive(rgb(0xf4f6f7), rgb(0x252d33))
    }
    pub fn fill_secondary() -> Color {
        adaptive(rgb(0xeceff1), rgb(0x252d33))
    }
    pub fn fill_secondary_hover() -> Color {
        adaptive(rgb(0xe4e8eb), rgb(0x2f3940))
    }
    pub fn border() -> Color {
        adaptive(rgb(0xdde2e5), rgb(0x2f3940))
    }
    pub fn border_control() -> Color {
        adaptive(rgb(0x808b93), rgb(0x66727a))
    }
    pub fn border_focus() -> Color {
        adaptive(rgb(0x395667), rgb(0x8faab8))
    }
    pub fn input() -> Color {
        adaptive(rgb(0xffffff), rgb(0x141a1e))
    }
    pub fn border_secondary() -> Color {
        adaptive(rgb(0xeceff1), rgb(0x252d33))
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
    pub fn icon_secondary() -> Color {
        adaptive(rgb(0x66727a), rgb(0x9aa4ab))
    }
    pub fn brand() -> Color {
        adaptive(rgb(0x395667), rgb(0xdce6eb))
    }
    pub fn brand_hover() -> Color {
        adaptive(rgb(0x2f4857), rgb(0xeef3f6))
    }
    pub fn on_brand() -> Color {
        adaptive(rgb(0xffffff), rgb(0x0b0f12))
    }
    pub fn text_brand() -> Color {
        adaptive(rgb(0x395667), rgb(0xb9ccd6))
    }
    pub fn icon_brand() -> Color {
        adaptive(rgb(0x395667), rgb(0x8faab8))
    }
    pub fn chip_active() -> Color {
        adaptive(rgb(0xdce6eb), rgb(0x263a46))
    }
    pub fn text_chip_active() -> Color {
        adaptive(rgb(0x263a46), rgb(0xfafbfb))
    }
    pub fn switch_off() -> Color {
        adaptive(rgb(0x9aa4ab), rgb(0x55616a))
    }
    pub fn critical() -> Color {
        rgb(0xd92d20)
    }
    pub fn text_critical() -> Color {
        adaptive(rgb(0x6b0f0a), rgb(0xffb4ad))
    }
    pub fn success_dot() -> Color {
        adaptive(rgb(0x2e9a4b), rgb(0x4cc26d))
    }
}

/// The theme of Prism's own components (fields, menus, toasts, alerts).
pub fn theme() -> Theme {
    let mut theme = Theme::system().accent(color::brand());
    theme.on_accent = color::on_brand();
    theme.background = color::canvas();
    theme.surface = color::surface();
    theme.surface_alt = color::fill_secondary();
    theme.text = color::text();
    theme.muted = color::text_tertiary();
    theme.border = color::border();
    theme.danger = color::critical();
    theme.success = color::success_dot();
    theme.radius = 8.;
    theme.font_size = 13.;
    theme
}

/// An icon of `assets/icons` (`plug`, `brands/github`) at `size` points, in
/// the color of its text: `.text_color(…)` paints it.
pub fn icon(name: &str, size: f32) -> prism::Picture {
    let document = crate::views::icon::icon_document(name).unwrap_or_else(|| {
        tracing::warn!(icon = name, "Unknown icon");
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" viewBox=\"0 0 24 24\"></svg>"
            .into()
    });
    svg(document).w(size).h(size).flex_shrink_0()
}

/// The square behind an icon in rows and cards (`.tile`).
pub fn tile(name: &str) -> Div {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(32.)
        .rounded(8.)
        .bg(color::surface_tertiary())
        .child(icon(name, 16.).text_color(color::icon_secondary()))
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
    /// Background, text, and the dot or icon.
    fn colors(self) -> (Color, Color, Color) {
        match self {
            Tone::Neutral => (
                adaptive(rgb(0xeceff1), rgb(0x252d33)),
                adaptive(rgb(0x3d4850), rgb(0xc5ccd1)),
                adaptive(rgb(0x66727a), rgb(0x9aa4ab)),
            ),
            Tone::Success => (
                adaptive(rgb(0xe4f8e9), rgb(0x10291a)),
                adaptive(rgb(0x0f3d1d), rgb(0xa6e9b8)),
                adaptive(rgb(0x2e9a4b), rgb(0x4cc26d)),
            ),
            Tone::Warning => (
                adaptive(rgb(0xfff0cc), rgb(0x332400)),
                adaptive(rgb(0x4a3000), rgb(0xffd98a)),
                rgb(0xf2a20c),
            ),
            Tone::Critical => (
                adaptive(rgb(0xffe8e6), rgb(0x3a1512)),
                adaptive(rgb(0x6b0f0a), rgb(0xffb4ad)),
                adaptive(rgb(0xd92d20), rgb(0xf0554a)),
            ),
            Tone::Info => (
                adaptive(rgb(0xdaf3fc), rgb(0x082c3a)),
                adaptive(rgb(0x063f54), rgb(0x9fddf4)),
                adaptive(rgb(0x0e8fbc), rgb(0x2ca9d6)),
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
    /// The icon of a banner of this tone.
    fn icon(self) -> &'static str {
        match self {
            Tone::Neutral | Tone::Info => "info",
            Tone::Success => "circle-check",
            Tone::Warning => "triangle-alert",
            Tone::Critical => "circle-alert",
        }
    }
}

/// A small label with a tone and its dot, such as an MCP's status (`.badge`).
pub fn badge(text_: impl Into<String>, tone: Tone) -> Div {
    badge_with(text_, tone, true)
}

/// A badge without a dot (`.badge--no-dot`), such as how an MCP signs in.
pub fn plain_badge(text_: impl Into<String>, tone: Tone) -> Div {
    badge_with(text_, tone, false)
}

fn badge_with(text_: impl Into<String>, tone: Tone, dot: bool) -> Div {
    let (bg, fg, mark) = tone.colors();
    div()
        .attr("data-badge", tone.name())
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(6.)
        .h(20.)
        .px(8.)
        .rounded(6.)
        .bg(bg)
        .when(dot, |badge| {
            badge.child(div().size(6.).rounded(999.).bg(mark).flex_shrink_0())
        })
        .child(
            text(text_)
                .text_size(12.)
                .line_height(16.)
                .medium()
                .text_color(fg)
                .nowrap(),
        )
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

/// A banner across the page: its icon, a title and what to do (`.banner`).
pub fn banner(tone: Tone, title: impl Into<String>, body: Option<String>) -> Div {
    let (bg, fg, mark) = tone.colors();
    div()
        .attr("data-banner", tone.name())
        // What went wrong is announced at once, as `role="alert"`.
        .when(tone == Tone::Critical, |banner| {
            banner.accessibility_role(prism::Role::Alert)
        })
        .flex_row()
        .items_start()
        .gap(10.)
        .px(16.)
        .py(12.)
        .rounded(12.)
        .bg(bg)
        .child(icon(tone.icon(), 16.).text_color(mark).mt(2.))
        .child(
            div()
                .flex_col()
                .gap(2.)
                .flex_1()
                .min_w(0.)
                .child(
                    text(title)
                        .attr("data-banner-title", "")
                        .text_size(13.)
                        .line_height(20.)
                        .semibold()
                        .text_color(fg),
                )
                .when_some(body, |banner, body| {
                    banner.child(text(body).text_size(13.).line_height(20.).text_color(fg))
                }),
        )
}

/// A raised surface for a section of a page (`.card`). Its parts carry
/// their own padding: a [`card_header`], a [`card_body`], rows.
pub fn card() -> Div {
    div()
        .flex_col()
        .min_w(0.)
        .clip()
        .rounded(16.)
        .bg(color::surface())
        .border(1.)
        .border_color(color::border())
        .shadow(prism::Shadow::new(0., 1., 2., rgba(0x0b0f12, 0.04)))
}

/// The padded content of a [`card`] (`.card__body`).
pub fn card_body() -> Div {
    div().flex_col().gap(16.).min_w(0.).p(20.)
}

/// The title of a card, with its subtitle and what goes on its right
/// (`.card__header`).
pub fn card_header(title: impl Into<String>, subtitle: Option<String>) -> Div {
    div()
        .flex_row()
        .items_center()
        .gap(12.)
        .min_w(0.)
        .pl(20.)
        .pr(12.)
        .py(14.)
        .border_bottom(1., color::border_secondary())
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .child(
                    text(title)
                        .heading(2)
                        .text_size(16.)
                        .line_height(24.)
                        .semibold()
                        .text_color(color::text()),
                )
                .when_some(subtitle, |heading, subtitle| {
                    heading.child(
                        text(subtitle)
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_secondary())
                            .truncate(),
                    )
                }),
        )
}

/// What a card says when it has nothing to list: an icon in a circle, a
/// title, a sentence (`.empty-state`).
pub fn empty_state(
    icon_name: &str,
    title: impl Into<String>,
    description: impl Into<String>,
) -> Div {
    div()
        .attr("data-empty-state", "")
        .flex_col()
        .items_center()
        .justify_center()
        .gap(16.)
        .px(24.)
        .py(40.)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .size(48.)
                .rounded(999.)
                .bg(color::surface_tertiary())
                .child(icon(icon_name, 20.).text_color(color::icon_secondary())),
        )
        .child(
            div()
                .flex_col()
                .items_center()
                .gap(4.)
                .max_w(392.)
                .child(
                    text(title)
                        .text_size(16.)
                        .line_height(24.)
                        .semibold()
                        .text_center()
                        .text_color(color::text()),
                )
                .child(
                    text(description)
                        .text_size(13.)
                        .line_height(20.)
                        .text_center()
                        .text_color(color::text_secondary()),
                ),
        )
}

/// The title of a page, the sentence under it, and its actions on the
/// right (`.page-header`). In a narrow window the actions go under the
/// title, as wide as the page.
pub fn page_header(title: impl Into<String>, subtitle: impl Into<String>) -> Div {
    div()
        .attr("data-page-header", "")
        .flex_col()
        .items_stretch()
        .gap(20.)
        .min_w(0.)
        .at_width(MOBILE_WIDTH, |s| s.flex_row().items_start().gap(24.))
        .child(
            div()
                .flex_col()
                .gap(4.)
                .flex_1()
                .min_w(0.)
                .child(
                    text(title)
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
                        .max_w(720.)
                        .text_color(color::text_secondary()),
                ),
        )
}

/// How a [`button`](fn@pill) looks (`.button--*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Primary,
    Secondary,
    Tertiary,
}

/// A button of the design (`.button`): a 32px pill, its label 13px medium,
/// an optional icon before it. A link with [`link_to`], an action with
/// `.on_click`.
pub fn pill(label_: impl Into<String>, look: Look, icon_name: Option<&str>) -> Div {
    let label_ = label_.into();
    let (bg, hover, fg) = match look {
        Look::Primary => (color::brand(), color::brand_hover(), color::on_brand()),
        Look::Secondary => (
            color::fill_secondary(),
            color::fill_secondary_hover(),
            color::text(),
        ),
        Look::Tertiary => (
            prism::Color::TRANSPARENT,
            color::fill_secondary(),
            color::text(),
        ),
    };
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .gap(6.)
        .h(32.)
        .px(12.)
        .rounded(999.)
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Button)
        .accessibility_label(label_.clone())
        .when_some(icon_name, |button, name| {
            button.child(icon(name, 16.).text_color(fg))
        })
        .child(
            text(label_)
                .text_size(13.)
                .line_height(20.)
                .medium()
                .nowrap()
                .text_color(fg)
                .accessibility_hidden(),
        )
}

/// A round button that holds an icon alone (`.icon-button`), named for
/// screen readers by `label_`.
pub fn icon_button(icon_name: &str, label_: impl Into<String>) -> Div {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(32.)
        .rounded(999.)
        .group()
        .hover(|s| s.bg(color::fill_secondary()))
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Button)
        .accessibility_label(label_.into())
        .child(
            icon(icon_name, 16.)
                .text_color(color::icon_secondary())
                .group_hover(|s| s.text_color(color::text())),
        )
}

/// A switch of the design (`.switch`): 32 by 18, a 14px knob, the brand
/// fill when on. Its name is for screen readers only: the row says what it
/// turns on.
pub fn switch(label_: impl Into<String>, on: bool, on_click: Handler<ClickEvent>) -> Div {
    div()
        .attr("data-switch", if on { "on" } else { "off" })
        .flex_row()
        .items_center()
        .when(on, |track| track.justify_end())
        .flex_shrink_0()
        .w(32.)
        .h(18.)
        .p(2.)
        .rounded(999.)
        .bg(if on {
            color::brand()
        } else {
            color::switch_off()
        })
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Switch)
        .accessibility_label(label_.into())
        .accessibility_checked(on)
        .child(
            div()
                .size(14.)
                .rounded(999.)
                .bg(if on {
                    color::on_brand()
                } else {
                    color::on_frame_active()
                })
                .shadow(prism::Shadow::new(0., 1., 2., rgba(0x0b0f12, 0.2)))
                .accessibility_hidden(),
        )
        .on_click(on_click)
}

/// A filter chip (`.chip`): its name and a chevron while it lets every
/// value through, `name: value` on the brand tint once it filters.
pub fn chip(name: &str, chosen: Option<&str>) -> Div {
    let active = chosen.is_some();
    let label_ = match chosen {
        Some(value) => format!("{name}: {value}"),
        None => name.to_string(),
    };
    div()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(4.)
        .h(28.)
        .pl(12.)
        .pr(8.)
        .rounded(999.)
        .bg(if active {
            color::chip_active()
        } else {
            color::fill_secondary()
        })
        .when(!active, |chip| {
            chip.hover(|s| s.bg(color::fill_secondary_hover()))
        })
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Button)
        .accessibility_label(label_.clone())
        .child(
            text(label_)
                .text_size(12.)
                .line_height(16.)
                .medium()
                .nowrap()
                .text_color(if active {
                    color::text_chip_active()
                } else {
                    color::text()
                })
                .accessibility_hidden(),
        )
        .child(icon("chevron-down", 14.).text_color(if active {
            color::icon_brand()
        } else {
            color::icon_secondary()
        }))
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

/// A [`pill`] that leads to `path`.
pub fn link_pill(label_: &str, path: &str, look: Look, icon_name: Option<&str>) -> Div {
    link_to(pill(label_, look, icon_name), path)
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
                .child(link_pill("Go home", "/", Look::Primary, None)),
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
        let here = crate::live::kit::here(cx).unwrap_or_else(|| "/".into());
        cx.spawn(async move |cx| {
            let state = viewer.state.clone();
            let done = cx
                .background(move || {
                    // The handler gets the viewer of now, never the
                    // handshake's: gone, the page of the path answers.
                    let Some(viewer) = viewer.current() else {
                        return Some((Vec::new(), Some(here)));
                    };
                    let browser = viewer.browser();
                    let answer = viewer.block_on(call(viewer.clone(), browser.clone()))?;
                    Some((browser.outgoing(&state), answer.location))
                })
                .await;
            if let Some((cookies, location)) = done {
                let path = location.unwrap_or_else(|| "/".into());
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

/// Under this width, in CSS pixels, the navigation leaves the frame: a top
/// bar takes its place and opens it as a drawer (the 48rem of `app.css`).
pub const MOBILE_WIDTH: f32 = 768.;

/// The navigation drawer of a narrow window, open over the screen whose
/// menu button opened it: every other screen, the one a link of the drawer
/// opens among them, shows it closed. `teams`: whether it lists the teams
/// of the person under the one they work in.
#[derive(Default)]
struct NavDrawer {
    over: Option<EntityId>,
    teams: bool,
}

/// Opens the drawer over the screen `over`, its teams folded.
fn open_drawer(over: EntityId) -> Handler<ClickEvent> {
    Rc::new(move |_: &ClickEvent, cx: &mut App| {
        cx.update_global(|drawer: &mut NavDrawer| {
            *drawer = NavDrawer {
                over: Some(over),
                teams: false,
            }
        })
    })
}

/// Closes the drawer, if it is open.
fn close_drawer(cx: &mut App) {
    if cx
        .try_global::<NavDrawer>()
        .is_some_and(|drawer| drawer.over.is_some() || drawer.teams)
    {
        cx.update_global(|drawer: &mut NavDrawer| *drawer = NavDrawer::default());
    }
}

/// Unfolds the teams of the drawer, or folds them.
fn toggle_drawer_teams() -> Handler<ClickEvent> {
    Rc::new(|_: &ClickEvent, cx: &mut App| {
        cx.update_global(|drawer: &mut NavDrawer| drawer.teams = !drawer.teams)
    })
}

/// Closes the drawer once the window is wide: the sidebar is back in the
/// frame, and a window narrowed again later shows the drawer closed, not
/// as it was left.
pub fn close_drawer_when_wide(cx: &mut App) {
    cx.on_resize(|(width, _), cx| {
        if width >= MOBILE_WIDTH {
            close_drawer(cx);
        }
    });
}

/// What a click in the drawer does: close it, then what `handler` does.
fn closing(handler: Handler<ClickEvent>) -> Handler<ClickEvent> {
    Rc::new(move |event: &ClickEvent, cx: &mut App| {
        close_drawer(cx);
        handler(event, cx)
    })
}

/// A navigation entry of the drawer: like [`nav_link_to`], once the drawer
/// is closed.
fn drawer_link_to(element: Div, path: &str) -> Div {
    let target = path.to_string();
    if is_screen(path) {
        element
            .link_root(path)
            .on_click(Rc::new(move |_: &ClickEvent, cx: &mut App| {
                close_drawer(cx);
                cx.navigate_root(target.clone());
            }))
    } else {
        element.link(path).on_click(closing(open(target)))
    }
}

/// Where the navigation is drawn: in the frame of a wide window, or in the
/// drawer of a narrow one, its teams unfolded or not.
#[derive(Clone, Copy, PartialEq, Eq)]
enum NavPlace {
    Frame,
    Drawer { teams: bool },
}

impl NavPlace {
    fn link(self, element: Div, path: &str) -> Div {
        match self {
            NavPlace::Frame => nav_link_to(element, path),
            NavPlace::Drawer { .. } => drawer_link_to(element, path),
        }
    }

    fn handler(self, handler: Handler<ClickEvent>) -> Handler<ClickEvent> {
        match self {
            NavPlace::Frame => handler,
            NavPlace::Drawer { .. } => closing(handler),
        }
    }

    /// The height of an entry: taller in the drawer, under a finger.
    fn row_height(self) -> f32 {
        match self {
            NavPlace::Frame => 32.,
            NavPlace::Drawer { .. } => 40.,
        }
    }
}

fn nav_item(
    place: NavPlace,
    current: &str,
    path: &str,
    icon_name: &str,
    label_: &str,
    count: Option<i64>,
) -> Div {
    let selected = if path == "/" {
        current == "/"
    } else {
        current.starts_with(path)
    };
    let count = count.filter(|count| *count > 0);
    let item = div()
        .attr("data-nav", path.trim_start_matches('/'))
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(8.)
        .w_full()
        .h(place.row_height())
        .px(8.)
        .rounded(8.)
        .group()
        .when(selected, |item| {
            item.bg(color::frame_selected())
                .border(1.)
                .border_color(color::border_frame())
                .attr("data-current", "page")
                .accessibility_current(true)
        })
        .when(!selected, |item| item.hover(|s| s.bg(color::frame_hover())))
        .when_some(count, |item, count| {
            item.accessibility_label(format!("{label_}, {count} waiting"))
        })
        .child(
            icon(icon_name, 16.)
                .text_color(if selected {
                    color::on_frame_active()
                } else {
                    color::icon_on_frame()
                })
                .group_hover(|s| s.text_color(color::on_frame_active())),
        )
        .child(
            text(label_)
                .text_size(13.)
                .line_height(20.)
                .medium()
                .flex_1()
                .min_w(0.)
                .truncate()
                .text_color(if selected {
                    color::on_frame_active()
                } else {
                    color::on_frame()
                })
                .group_hover(|s| s.text_color(color::on_frame_active())),
        )
        .when_some(count, |item, count| {
            item.child(
                div()
                    .flex_row()
                    .items_center()
                    .h(18.)
                    .px(6.)
                    .rounded(6.)
                    .bg(if selected {
                        color::frame_hover()
                    } else {
                        color::frame_selected()
                    })
                    .accessibility_hidden()
                    .child(
                        text(count.to_string())
                            .text_size(11.)
                            .line_height(16.)
                            .medium()
                            .text_color(color::on_frame()),
                    ),
            )
        });
    place.link(item, path)
}

fn nav_section(title: &str) -> Div {
    div()
        .flex_row()
        .items_start()
        .flex_shrink_0()
        .h(32.)
        .px(8.)
        .pt(12.)
        .pb(4.)
        .child(
            text(title)
                .text_size(12.)
                .line_height(16.)
                .nowrap()
                .text_color(color::on_frame_secondary()),
        )
}

/// The team the person works in, and the menu that takes them to another
/// of theirs or to the form that makes a new one. In the drawer, the teams
/// unfold under it instead ([`drawer_team_switcher`]).
fn team_switcher(viewer: &Viewer, place: NavPlace) -> Option<Div> {
    let team = viewer.team()?;
    if let NavPlace::Drawer { teams } = place {
        return Some(drawer_team_switcher(viewer, team, teams));
    }
    let mut menu = Menu::titled("Teams");
    for membership in &viewer.page.teams {
        let is_current = membership.team.id == team.team.id;
        let item = MenuItem::new(membership.team.name.clone()).checked(is_current);
        menu = menu.item(if is_current {
            item
        } else {
            item.on_select(switch_team(viewer, membership.team.id))
        });
    }
    let menu = menu
        .separator()
        .item(MenuItem::new("Create team").on_select(open("/teams/new")));
    Some(
        div()
            .attr("data-team-switcher", team.team.id.to_string())
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(8.)
            .w_full()
            .h(32.)
            .px(8.)
            .rounded(8.)
            .group()
            .hover(|s| s.bg(color::frame_hover()))
            .accessibility_role(prism::Role::Button)
            .accessibility_label(format!("Team: {}. Switch team", team.team.name))
            .child(
                icon("chevrons-up-down", 16.)
                    .text_color(color::icon_on_frame())
                    .group_hover(|s| s.text_color(color::on_frame_active())),
            )
            .child(
                text(team.team.name.clone())
                    .text_size(13.)
                    .line_height(20.)
                    .medium()
                    .flex_1()
                    .min_w(0.)
                    .truncate()
                    .text_color(color::on_frame())
                    .group_hover(|s| s.text_color(color::on_frame_active()))
                    .accessibility_hidden(),
            )
            .on_click_menu(menu),
    )
}

/// The team switcher of the drawer. The drawer is a modal dialog, above
/// the rest of the page: a menu would open beneath it, out of reach, so
/// the button unfolds the teams in the drawer itself, under the one the
/// person works in, with the link to the form that makes a new one. A
/// choice closes the drawer.
fn drawer_team_switcher(viewer: &Viewer, team: &Membership, unfolded: bool) -> Div {
    let row = || {
        div()
            .flex_row()
            .items_center()
            .flex_shrink_0()
            .gap(8.)
            .w_full()
            .h(40.)
            .px(8.)
            .rounded(8.)
            .group()
            .hover(|s| s.bg(color::frame_hover()))
    };
    let label_ = |name: String, color_: Color| {
        text(name)
            .text_size(13.)
            .line_height(20.)
            .medium()
            .flex_1()
            .min_w(0.)
            .truncate()
            .text_color(color_)
            .accessibility_hidden()
    };
    let button = row()
        .attr("data-team-switcher", team.team.id.to_string())
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Button)
        .accessibility_label(format!("Team: {}. Switch team", team.team.name))
        .accessibility_expanded(unfolded)
        .accessibility_controls("drawer-teams")
        .child(
            icon("chevrons-up-down", 16.)
                .text_color(color::icon_on_frame())
                .group_hover(|s| s.text_color(color::on_frame_active())),
        )
        .child(
            label_(team.team.name.clone(), color::on_frame())
                .group_hover(|s| s.text_color(color::on_frame_active())),
        )
        .child(
            icon(
                if unfolded {
                    "chevron-down"
                } else {
                    "chevron-right"
                },
                16.,
            )
            .text_color(color::icon_on_frame())
            .accessibility_hidden(),
        )
        .on_click(toggle_drawer_teams());
    let switcher = div()
        .attr(
            "data-drawer-teams",
            if unfolded { "open" } else { "closed" },
        )
        .flex_col()
        .flex_shrink_0()
        .gap(2.)
        .w_full()
        .child(button);
    if !unfolded {
        return switcher;
    }
    let mut list = div()
        .id("drawer-teams")
        .attr("data-team-list", "")
        .flex_col()
        .gap(2.)
        .w_full()
        .pl(16.)
        .pb(8.);
    for membership in &viewer.page.teams {
        let name = membership.team.name.clone();
        list = list.child(if membership.team.id == team.team.id {
            row()
                .attr("data-team-option", membership.team.id.to_string())
                .accessibility_label(format!("{name}, current team"))
                .accessibility_current(true)
                .child(icon("check", 16.).text_color(color::on_frame_active()))
                .child(label_(name, color::on_frame_active()))
        } else {
            row()
                .attr("data-team-option", membership.team.id.to_string())
                .cursor(prism::Cursor::Pointer)
                .accessibility_role(prism::Role::Button)
                .accessibility_label(format!("Switch to {name}"))
                .child(div().size(16.).flex_shrink_0())
                .child(
                    label_(name, color::on_frame())
                        .group_hover(|s| s.text_color(color::on_frame_active())),
                )
                .on_click(closing(switch_team(viewer, membership.team.id)))
        });
    }
    let create = row()
        .attr("data-action", "create-team")
        .accessibility_label("Create team")
        .child(
            icon("plus", 16.)
                .text_color(color::icon_on_frame())
                .group_hover(|s| s.text_color(color::on_frame_active())),
        )
        .child(
            label_("Create team".into(), color::on_frame())
                .group_hover(|s| s.text_color(color::on_frame_active())),
        );
    switcher.child(list.child(drawer_link_to(create, "/teams/new")))
}

/// The logo and the wordmark on the dark frame, linking home.
fn logo_on_frame(place: NavPlace) -> Div {
    let logo = div()
        .attr("data-logo", "")
        .flex_row()
        .items_center()
        .gap(10.)
        .accessibility_label("MyMCPs home")
        .child(
            svg(crate::views::icon::logo_document("#fafbfb", "#395667"))
                .w(28.)
                .h(28.),
        )
        .child(
            text("MyMCPs")
                .text_size(16.)
                .line_height(24.)
                .semibold()
                .nowrap()
                .text_color(color::on_frame_active())
                .accessibility_hidden(),
        );
    match place {
        NavPlace::Frame => link_to(logo, "/"),
        NavPlace::Drawer { .. } => drawer_link_to(logo, "/"),
    }
}

fn gateway_card(viewer: &Viewer) -> Option<Div> {
    let page = &viewer.page;
    let url = page.gateway_url().filter(|_| page.app_url_configured)?;
    let shown = url
        .split_once("://")
        .map_or(url.clone(), |(_, rest)| rest.to_string());
    Some(
        div()
            .attr("data-gateway", url.clone())
            .flex_col()
            .flex_shrink_0()
            .gap(8.)
            .w_full()
            .p(12.)
            .mb(8.)
            .rounded(12.)
            .border(1.)
            .border_color(color::border_frame())
            .bg(color::frame_hover())
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .child(div().size(8.).rounded(999.).bg(color::success_dot()))
                    .child(
                        text("Gateway online")
                            .text_size(12.)
                            .line_height(16.)
                            .medium()
                            .text_color(color::on_frame_active()),
                    ),
            )
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .gap(8.)
                    .min_w(0.)
                    .child(
                        text(shown)
                            .text_size(12.)
                            .line_height(16.)
                            .font_mono()
                            .flex_1()
                            .min_w(0.)
                            .truncate()
                            .text_color(color::on_frame_secondary()),
                    )
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .justify_center()
                            .rounded(4.)
                            .group()
                            .accessibility_role(prism::Role::Button)
                            .accessibility_label("Copy gateway URL")
                            .tooltip("Copy gateway URL")
                            .child(
                                icon("copy", 14.)
                                    .text_color(color::icon_on_frame())
                                    .group_hover(|s| s.text_color(color::on_frame_active())),
                            )
                            .copy_on_click(url),
                    ),
            ),
    )
}

fn nav_user(viewer: &Viewer, user: &User, place: NavPlace) -> Div {
    div()
        .attr("data-nav-user", "")
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(8.)
        .w_full()
        .p(8.)
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(28.)
                .rounded(8.)
                .bg(color::frame_selected())
                .accessibility_hidden()
                .child(
                    text(user.initials())
                        .text_size(11.)
                        .line_height(16.)
                        .medium()
                        .text_color(color::on_frame_active()),
                ),
        )
        .child(
            div()
                .flex_col()
                .flex_1()
                .min_w(0.)
                .child(
                    text(user.display_name().to_string())
                        .text_size(13.)
                        .line_height(20.)
                        .medium()
                        .truncate()
                        .text_color(color::on_frame_active()),
                )
                .when_some(viewer.team(), |who, team| {
                    who.child(
                        text(label(team.role.as_str()))
                            .text_size(11.)
                            .line_height(16.)
                            .medium()
                            .truncate()
                            .text_color(color::on_frame_secondary()),
                    )
                }),
        )
        .child(
            div()
                .attr("data-action", "logout")
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .size(32.)
                .rounded(999.)
                .group()
                .hover(|s| s.bg(color::frame_selected()))
                .accessibility_role(prism::Role::Button)
                .accessibility_label("Log out")
                .tooltip("Log out")
                .child(
                    icon("log-out", 16.)
                        .text_color(color::icon_on_frame())
                        .group_hover(|s| s.text_color(color::on_frame_active())),
                )
                .on_click(place.handler(log_out(viewer))),
        )
}

/// The navigation (`.sidebar`): the logo, the entries in a column that
/// scrolls on its own when the window is short, then the gateway and who
/// is signed in, always in view. In the frame of a wide window, or in the
/// drawer of a narrow one, with its close button.
fn sidebar(viewer: &Viewer, user: &User, current: &str, place: NavPlace, safe: Edges) -> Div {
    let page = &viewer.page;
    let admin = viewer.is_admin();
    let item = |path: &str, icon_name: &str, label_: &str, count: Option<i64>| {
        nav_item(place, current, path, icon_name, label_, count)
    };
    let nav = div()
        .attr("data-nav-list", "")
        .flex_col()
        .gap(2.)
        .pb(16.)
        .accessibility_role(prism::Role::Navigation)
        .accessibility_label("Main navigation")
        .when_some(team_switcher(viewer, place), |nav, switcher| {
            nav.child(switcher)
        })
        .child(item("/", "house", "Home", None))
        .child(nav_section("Gateway"))
        .child(item("/mcps", "plug", "MCPs", None))
        .child(item("/tokens", "key-round", "Access tokens", None))
        .when(admin, |nav| {
            nav.child(item("/credentials", "lock", "Credentials", None))
                .child(item("/tailnets", "network", "Tailnets", None))
        })
        .child(item(
            "/approvals",
            "shield-check",
            "Approvals",
            Some(page.pending_approvals),
        ))
        .when(admin, |nav| {
            nav.child(nav_section("Observability"))
                .child(item("/logs", "scroll-text", "Logs", None))
                .child(item("/analytics", "chart-column", "Analytics", None))
        })
        .child(nav_section("Instance"))
        .child(item("/team", "users", "Team", None))
        .when(page.super_admin, |nav| {
            nav.child(item("/users", "user", "Users", None))
        })
        .child(item("/settings", "settings", "Settings", None));

    let header = div()
        .flex_row()
        .items_center()
        .justify_between()
        .flex_shrink_0()
        .pl(8.)
        .pb(12.)
        .h(44.)
        .child(logo_on_frame(place))
        .when(matches!(place, NavPlace::Drawer { .. }), |header| {
            header.child(
                frame_button("x", "Close navigation")
                    .attr("data-action", "close-navigation")
                    .on_click(Rc::new(|_: &ClickEvent, cx: &mut App| close_drawer(cx))),
            )
        });
    let column = div()
        .attr("data-sidebar", "")
        .flex_col()
        .flex_shrink_0()
        .h_full()
        .min_h(0.)
        .bg(color::frame());
    match place {
        NavPlace::Frame => column.w(248.).pt(16.).px(8.).pb(8.),
        // The drawer reaches the edges of the window: its content keeps
        // clear of what the system draws there.
        NavPlace::Drawer { .. } => column
            .attr("data-nav-drawer", "")
            .w_full()
            .pt(12. + safe.top)
            .pl(8. + safe.left)
            .pr(8.)
            .pb(8. + safe.bottom),
    }
    .child(header)
    // The entries take the height left and scroll inside it: without
    // `min_h(0)` a column keeps the height of its content and the
    // footer pushes the list out of sight.
    .child(scroll().flex_1().min_h(0.).child(nav))
    .when_some(gateway_card(viewer), |sidebar, card| sidebar.child(card))
    .child(nav_user(viewer, user, place))
}

/// A round 44px button on the dark frame (`.icon-button--on-frame
/// .icon-button--lg`), named for screen readers by `label_`.
fn frame_button(icon_name: &str, label_: impl Into<String>) -> Div {
    frame_icon(icon_name, label_).accessibility_role(prism::Role::Button)
}

/// The look of a [`frame_button`], without its role: a link takes it and
/// stays a link to screen readers.
fn frame_icon(icon_name: &str, label_: impl Into<String>) -> Div {
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(44.)
        .rounded(999.)
        .group()
        .hover(|s| s.bg(color::frame_selected()))
        .cursor(prism::Cursor::Pointer)
        .accessibility_label(label_.into())
        .child(
            icon(icon_name, 20.)
                .text_color(color::icon_on_frame())
                .group_hover(|s| s.text_color(color::on_frame_active())),
        )
}

/// The approvals that wait, in the top bar: a shortcut to their page with
/// their count, amber as what waits for the person (`.badge--warning`).
fn approvals_shortcut(count: i64) -> Div {
    let shown = if count > 99 {
        "99+".to_string()
    } else {
        count.to_string()
    };
    nav_link_to(
        frame_icon("shield-check", format!("Approvals, {count} waiting"))
            .attr("data-topbar-approvals", count.to_string())
            .child(
                div()
                    .absolute()
                    .top(5.)
                    .right(3.)
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .min_w(18.)
                    .h(18.)
                    .px(5.)
                    .rounded(999.)
                    .bg(rgb(0xf2a20c))
                    .border(2.)
                    .border_color(color::frame())
                    .accessibility_hidden()
                    .child(
                        text(shown)
                            .text_size(10.)
                            .line_height(12.)
                            .semibold()
                            .tabular_nums()
                            .nowrap()
                            .text_color(rgb(0x0b0f12)),
                    ),
            ),
        "/approvals",
    )
}

/// Who is signed in, in the top bar: their initials, a link to the
/// settings (`.topbar__account`).
fn account_shortcut(user: &User) -> Div {
    nav_link_to(
        div()
            .attr("data-topbar-account", "")
            .flex_row()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .size(44.)
            .rounded(999.)
            .accessibility_label("Settings")
            .child(
                div()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .size(28.)
                    .rounded(8.)
                    .bg(color::frame_selected())
                    .accessibility_hidden()
                    .child(
                        text(user.initials())
                            .text_size(11.)
                            .line_height(16.)
                            .medium()
                            .text_color(color::on_frame_active()),
                    ),
            ),
        "/settings",
    )
}

/// The bar of a narrow window in place of the sidebar (`.topbar`): the
/// button that opens the navigation, the logo in the middle, then the
/// approvals that wait and who is signed in.
fn topbar(viewer: &Viewer, user: &User, over: EntityId, safe: Edges) -> Div {
    let pending = viewer.page.pending_approvals;
    let side = || div().flex_row().items_center().flex_1().min_w(0.).gap(4.);
    div()
        .attr("data-topbar", "")
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(8.)
        .h(56. + safe.top)
        .pt(safe.top)
        .pl(6. + safe.left)
        .pr(6. + safe.right)
        .bg(color::frame())
        .child(
            side().child(
                frame_button("menu", "Open navigation")
                    .attr("data-action", "open-navigation")
                    .on_click(open_drawer(over)),
            ),
        )
        .child(logo_on_frame(NavPlace::Frame))
        .child(
            side()
                .justify_end()
                .when(pending > 0, |side| side.child(approvals_shortcut(pending)))
                .child(account_shortcut(user)),
        )
}

/// A screen of a signed-in person: the navigation on the dark frame, and
/// `content` in the rounded panel that scrolls, as `app_page` lays out the
/// pages the server draws (`.app`, `.panel`, `.page`). Under
/// [`MOBILE_WIDTH`] a top bar takes the place of the navigation and opens
/// it as a drawer.
pub fn app_screen<T: 'static>(
    viewer: &Viewer,
    current: &str,
    title: &str,
    content: Div,
    cx: &Context<T>,
) -> prism::Screen {
    let Some(user) = viewer.user() else {
        return screen(title.to_string()).child(div());
    };
    let narrow = cx.viewport().0 < MOBILE_WIDTH;
    let safe = cx.safe_area();
    let me = cx.entity().id();
    let page = div()
        .attr("data-page-body", "")
        .flex_col()
        .gap(20.)
        .w_full()
        .max_w(1280.)
        .mx_auto()
        .at_width(MOBILE_WIDTH, |s| s.gap(24.))
        .when(!viewer.page.app_url_configured, |page| {
            page.child(banner(
                Tone::Warning,
                "Set APP_URL to enable public links",
                Some(
                    "Define APP_URL as this instance’s public HTTPS origin, then redeploy.".into(),
                ),
            ))
        })
        .child(content);
    let panel = div()
        .attr("data-panel", "")
        .flex_1()
        .min_w(0.)
        .min_h(0.)
        .clip()
        .rounded(20.)
        .bg(color::canvas())
        .ml(8. + safe.left)
        .mr(8. + safe.right)
        .mb(8. + safe.bottom)
        .at_width(MOBILE_WIDTH, |s| s.h_full().ml(0.).mr(0.).mb(0.))
        .child(
            scroll().size_full().child(
                div()
                    .px(16.)
                    .py(24.)
                    .at_width(MOBILE_WIDTH, |s| s.p(32.))
                    .child(page),
            ),
        );
    let frame = div()
        .attr(
            "data-screen",
            if current == "/" {
                "home"
            } else {
                current.trim_start_matches('/')
            },
        )
        .flex_col()
        .size_full()
        .bg(color::frame())
        .at_width(MOBILE_WIDTH, |s| s.flex_row().pt(8.).pr(8.).pb(8.));
    let frame = if narrow {
        let drawer = cx.try_global::<NavDrawer>();
        let open = drawer.is_some_and(|drawer| drawer.over == Some(me));
        let place = NavPlace::Drawer {
            teams: open && drawer.is_some_and(|drawer| drawer.teams),
        };
        frame
            .child(topbar(viewer, user, me, safe))
            .child(panel)
            .child(
                dialog(sidebar(viewer, user, current, place, safe))
                    .bare()
                    .backdrop(prism::Backdrop::Dim)
                    .open(open)
                    .on_dismiss(Rc::new(|_: &BackEvent, cx: &mut App| close_drawer(cx))),
            )
    } else {
        frame
            .child(sidebar(viewer, user, current, NavPlace::Frame, safe))
            .child(panel)
    };
    screen(title.to_string()).child(frame)
}

/// The title of a column, as the pages write it (`.table th`).
pub fn table_heading(title: &str) -> prism::Column {
    column(
        text(title)
            .text_size(12.)
            .line_height(16.)
            .medium()
            .text_color(color::text_secondary()),
    )
}

/// What a cell holds when it has one line: cut to the width of its column.
pub fn cell_text(value: impl Into<String>) -> prism::Text {
    text(value)
        .w_full()
        .text_size(13.)
        .line_height(20.)
        .truncate()
        .tooltip_when_truncated()
}

/// A figure and its label on a card (`.kpi`): `—` while it is not known.
pub fn kpi_card(label_: &str, value: Option<String>) -> Div {
    let empty = value.is_none();
    card()
        .attr("data-kpi", label_)
        .gap(8.)
        .p(20.)
        .child(
            text(label_)
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_secondary()),
        )
        .child(
            text(value.unwrap_or_else(|| "—".into()))
                .attr("data-kpi-value", if empty { "empty" } else { "known" })
                .text_size(24.)
                .line_height(32.)
                .semibold()
                .tabular_nums()
                .text_color(if empty {
                    color::text_tertiary()
                } else {
                    color::text()
                }),
        )
}

/// The live refresh of a list (`.live`): a dot, what it does, and its
/// switch, named for screen readers only.
pub fn live_switch(seconds: u64, on: bool, on_click: Handler<ClickEvent>) -> Div {
    div()
        .attr("data-live", if on { "on" } else { "off" })
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .gap(8.)
        .child(div().size(8.).rounded(999.).flex_shrink_0().bg(if on {
            color::success_dot()
        } else {
            color::switch_off()
        }))
        .child(
            text(if on {
                format!("Live · refreshes every {seconds} s")
            } else {
                "Live refresh off".into()
            })
            .text_size(13.)
            .line_height(20.)
            .nowrap()
            .text_color(color::text_secondary())
            .accessibility_hidden(),
        )
        .child(switch(
            format!("Refresh every {seconds} seconds"),
            on,
            on_click,
        ))
}

/// A round button of a pagination (`.icon-button--secondary`): greyed and
/// inert when there is no page that way.
pub fn page_button(label_: &str, icon_name: &str, on_click: Option<Handler<ClickEvent>>) -> Div {
    let possible = on_click.is_some();
    div()
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(32.)
        .rounded(999.)
        .bg(color::fill_secondary())
        .accessibility_role(prism::Role::Button)
        .accessibility_label(label_.to_string())
        .accessibility_disabled(!possible)
        .child(icon(icon_name, 16.).text_color(if possible {
            color::text()
        } else {
            color::text_tertiary()
        }))
        .when_some(on_click, |button, on_click| {
            button
                .cursor(prism::Cursor::Pointer)
                .hover(|s| s.bg(color::fill_secondary_hover()))
                .on_click(on_click)
        })
}

/// A label and its value, one above the other (`.key-value`).
pub fn key_value(label_: &str, value: impl IntoElement) -> Div {
    div()
        .attr("data-key", label_)
        .flex_col()
        .gap(2.)
        .min_w(0.)
        .child(
            text(label_)
                .text_size(12.)
                .line_height(16.)
                .medium()
                .text_color(color::text_secondary()),
        )
        .child(value)
}

/// The text of a [`key_value`].
pub fn value_text(value: impl Into<String>) -> prism::Text {
    text(value)
        .text_size(13.)
        .line_height(20.)
        .text_color(color::text())
}

/// A block of code with its title and a button that copies it
/// (`.code-block`). Its lines are kept, and wrap where they must.
pub fn code_block(title: &str, code: &str, copy_label: &str) -> Div {
    div()
        .attr("data-code-block", title)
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
                .pl(12.)
                .pr(4.)
                .py(4.)
                .border_bottom(1., color::border_secondary())
                .child(
                    text(title)
                        .flex_1()
                        .min_w(0.)
                        .truncate()
                        .text_size(12.)
                        .line_height(16.)
                        .medium()
                        .text_color(color::text_secondary()),
                )
                .child(
                    icon_button("copy", copy_label)
                        .tooltip(copy_label.to_string())
                        .copy_on_click(code.to_string()),
                ),
        )
        .child(
            scroll().fit().max_h(360.).child(
                text(code.to_string())
                    .attr("data-code", "")
                    .p(12.)
                    .text_size(12.)
                    .line_height(18.)
                    .font_mono()
                    .text_color(color::text()),
            ),
        )
}

/// A field of a form (`.field`): its label, the control, then what is wrong
/// with it or what helps fill it in.
pub fn field(
    name: &str,
    label_: impl Into<String>,
    control: impl IntoElement,
    error: Option<&str>,
    help: Option<&str>,
) -> Div {
    div()
        .attr("data-field", name)
        .flex_col()
        .gap(6.)
        .min_w(0.)
        .child(
            text(label_)
                .text_size(13.)
                .line_height(20.)
                .medium()
                .text_color(color::text()),
        )
        .child(control)
        .when_some(error, |field, message| {
            field.child(
                text(message.to_string())
                    .attr("data-error", name)
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_critical()),
            )
        })
        .when_some(help, |field, help| {
            field.child(
                text(help.to_string())
                    .text_size(12.)
                    .line_height(16.)
                    .text_color(color::text_tertiary()),
            )
        })
}

/// A text box of the design (`.input`): 36px, its border red while what
/// it holds is refused.
pub fn input_box(invalid: bool) -> prism::TextInput {
    text_input()
        .w_full()
        .h(36.)
        .px(12.)
        .text_size(13.)
        .rounded(8.)
        .border(1.)
        .border_color(if invalid {
            color::critical()
        } else {
            color::border_control()
        })
        .bg(color::input())
        .text_color(color::text())
}

/// A date and time to the minute, on the clock of `zone` (`05/12/2026, 14:03`).
pub fn minute(at: mymcps_core::Timestamp, zone: crate::routes::analytics::Zone) -> String {
    crate::routes::analytics::ZonedTime::at(at.as_datetime().timestamp(), zone)
        .format("%d/%m/%Y, %H:%M")
}

/// A date and time to the second, on the clock of `zone`.
pub fn second(at: mymcps_core::Timestamp, zone: crate::routes::analytics::Zone) -> String {
    crate::routes::analytics::ZonedTime::at(at.as_datetime().timestamp(), zone)
        .format("%d/%m/%Y, %H:%M:%S")
}

/// One choice of a [`segmented`] control: its label, whether it is the one
/// chosen, and what choosing it does.
pub struct Segment {
    pub key: String,
    pub label: String,
    pub chosen: bool,
    pub on_click: Handler<ClickEvent>,
}

/// A row of choices on a track, the chosen one raised (`.segmented`): the
/// views of a list, the way to install a client.
pub fn segmented(name: &str, label_: &str, segments: Vec<Segment>) -> Div {
    let mut track = div()
        .attr("data-segmented", name)
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .self_start()
        .gap(2.)
        .h(32.)
        .p(2.)
        .rounded(999.)
        .bg(color::fill_secondary())
        .accessibility_role(prism::Role::RadioGroup)
        .accessibility_label(label_.to_string());
    for segment in segments {
        let chosen = segment.chosen;
        track = track.child(
            div()
                .attr("data-segment", segment.key)
                .attr("data-chosen", if chosen { "true" } else { "false" })
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .h(28.)
                .px(12.)
                .rounded(999.)
                .cursor(prism::Cursor::Pointer)
                .accessibility_role(prism::Role::Radio)
                .accessibility_checked(chosen)
                .accessibility_label(segment.label.clone())
                .when(chosen, |segment| {
                    segment.bg(color::surface()).shadow(prism::Shadow::new(
                        0.,
                        1.,
                        2.,
                        rgba(0x0b0f12, 0.12),
                    ))
                })
                .when(!chosen, |segment| {
                    segment.hover(|s| s.bg(color::fill_secondary_hover()))
                })
                .child(
                    text(segment.label)
                        .text_size(13.)
                        .line_height(20.)
                        .medium()
                        .nowrap()
                        .text_color(if chosen {
                            color::text()
                        } else {
                            color::text_secondary()
                        })
                        .accessibility_hidden(),
                )
                .on_click(segment.on_click),
        );
    }
    track
}

/// A choice of a form that carries a sentence (`.option-card`): a radio
/// dot, its title and what it means.
pub fn option_card(
    key: &str,
    title: &str,
    description: Option<&str>,
    chosen: bool,
    on_click: Handler<ClickEvent>,
) -> Div {
    div()
        .attr("data-option", key.to_string())
        .attr("data-chosen", if chosen { "true" } else { "false" })
        .flex_row()
        .items_start()
        .gap(10.)
        .flex_1()
        .min_w(0.)
        .px(12.)
        .py(10.)
        .rounded(12.)
        .border(1.)
        .border_color(if chosen {
            color::border_focus()
        } else {
            color::border_control()
        })
        .bg(if chosen {
            color::chip_active()
        } else {
            color::surface()
        })
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Radio)
        .accessibility_checked(chosen)
        .accessibility_label(title.to_string())
        .child(
            div()
                .flex_row()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .mt(2.)
                .size(16.)
                .rounded(999.)
                .border(1.)
                .border_color(if chosen {
                    color::brand()
                } else {
                    color::border_control()
                })
                .bg(color::input())
                .accessibility_hidden()
                .when(chosen, |dot| {
                    dot.child(div().size(8.).rounded(999.).bg(color::brand()))
                }),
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
                .when_some(description, |card, description| {
                    card.child(
                        text(description.to_string())
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_secondary()),
                    )
                }),
        )
        .on_click(on_click)
}

/// A box that is checked or not (`.checkbox`), named for screen readers by
/// `label_`: the text beside it, when there is one, is its own element.
pub fn check_box(label_: impl Into<String>, checked: bool, on_click: Handler<ClickEvent>) -> Div {
    div()
        .attr("data-checkbox", if checked { "on" } else { "off" })
        .flex_row()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .size(16.)
        .rounded(4.)
        .border(1.)
        .border_color(if checked {
            color::brand()
        } else {
            color::border_control()
        })
        .bg(if checked {
            color::brand()
        } else {
            color::input()
        })
        .cursor(prism::Cursor::Pointer)
        .accessibility_role(prism::Role::Checkbox)
        .accessibility_checked(checked)
        .accessibility_label(label_.into())
        .when(checked, |box_| {
            box_.child(
                icon("check", 12.)
                    .text_color(color::on_brand())
                    .accessibility_hidden(),
            )
        })
        .on_click(on_click)
}

/// A value to copy, in a mono field with its copy button (`.copy-field`).
/// `None` for `value` shows `empty` instead, and nothing to copy.
pub fn copy_field(name: &str, value: Option<&str>, empty: &str, copy_label: &str) -> Div {
    div()
        .attr("data-copy-field", name.to_string())
        .flex_row()
        .items_center()
        .gap(8.)
        .min_w(0.)
        .min_h(40.)
        .pl(12.)
        .pr(4.)
        .py(4.)
        .rounded(10.)
        .bg(color::surface_tertiary())
        .child(match value {
            Some(value) => text(value.to_string())
                .attr("data-copy-value", name.to_string())
                .flex_1()
                .min_w(0.)
                .text_size(13.)
                .line_height(20.)
                .font_mono()
                .text_color(color::text()),
            None => text(empty.to_string())
                .flex_1()
                .min_w(0.)
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_tertiary()),
        })
        .child(match value {
            Some(value) => icon_button("copy", copy_label.to_string())
                .tooltip(copy_label.to_string())
                .copy_on_click(value.to_string()),
            None => icon_button("copy", copy_label.to_string())
                .accessibility_disabled(true)
                .opacity(0.5)
                .tooltip("Set APP_URL to enable public links"),
        })
}

/// A sentence whose `backticked` words are identifiers, as plain text.
pub fn plain_sentence(sentence: &str) -> String {
    sentence.replace('`', "")
}
