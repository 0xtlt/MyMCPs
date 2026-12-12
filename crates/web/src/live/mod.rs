//! The live screens of the dashboard, drawn with PrismSDK: the server renders
//! each page as plain HTML, then the page opens a WebSocket (`/ws`) and the
//! server keeps it current with DOM patches. Clicks and typing go back over
//! the socket to the Rust handlers below. No WASM, and no script of ours.
//!
//! The screens are mounted on the same paths, behind the same layers, as the
//! pages they replace: the session, who is signed in, the guards of their
//! [`FeatureRoutes`] group, the security headers. [`context_layer`] then
//! hands Prism who is looking ([`Viewer`]), for the page request and for
//! the socket handshake alike.
//!
//! What a screen changes goes through the very handlers the HTML forms post
//! to ([`bridge`]): the same validation, rate limits and checks, and the
//! same session cookie, which the socket gives back to the browser with
//! `cx.set_cookie`. The socket refuses a handshake from another origin, so
//! no other site can drive a screen: that is the CSRF check of the socket.
//!
//! Every page of the interface is a screen; only the error pages and the
//! page an OAuth consent hands over with are static documents
//! ([`crate::document`]). A link to a path that is not a screen loads it as
//! a page, whose guards answer. The screens are `/`, `/login`, `/mcps` with the
//! gallery, the form and the tool approvals of an MCP, the settings, the
//! team, the users, the screens before sign-in (the backup import among
//! them), `/tokens`, `/credentials`, `/tailnets`, `/approvals`, `/logs` and
//! `/analytics` (see [`is_screen`]).

pub mod analytics;
pub mod approvals;
pub mod auth;
pub mod backup;
pub mod bridge;
pub mod chrome;
pub mod credentials;
pub mod home;
pub mod invites;
pub mod kit;
pub mod login;
pub mod logs;
pub mod mcp_tools;
pub mod mcps;
pub mod mcps_builtin;
pub mod mcps_form;
pub mod oauth;
pub mod settings;
pub mod tailnets;
pub mod teams;
pub mod tokens;
pub mod two_factor;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{FromRequestParts, Request, State};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get_service};
use http::HeaderValue;
use http::header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, COOKIE, X_FRAME_OPTIONS};
use prism::prelude::*;
use prism::web::WebApp;

use crate::assets::asset_url;
use crate::client_ip::client_ip;
use crate::forms::FormState;
use crate::routes::FeatureRoutes;
use crate::security::CspNonce;
use crate::session::Session;
use crate::state::AppState;
use crate::views::PageContext;

pub use bridge::Viewer;

/// The paths Prism draws, besides those of one credential, one access token
/// or one approval request ([`is_screen`]). Every other path of a page is a page of its
/// own, which a link loads in full.
pub const SCREENS: &[&str] = &[
    "/",
    "/login",
    "/mcps",
    "/mcps/new",
    "/settings",
    "/team",
    "/teams/new",
    "/users",
    "/credentials",
    "/credentials/new",
    "/approvals",
    "/logs",
    "/analytics",
    "/tokens",
    "/tokens/new",
    "/tokens/install",
    "/tailnets",
    "/tailnets/new",
];

/// Whether `path` (without its query string) is one of [`SCREENS`], the
/// form of a credential (`/credentials/{id}/edit`) or of an access token
/// (`/tokens/{id}/edit`), the form or the tool approvals of an MCP
/// (`/mcps/{id}/edit`, `/mcps/{id}/tools`) or the page of an approval
/// request (`/approvals/{id}`).
pub fn is_screen(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or(path);
    if SCREENS.contains(&path) {
        return true;
    }
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match segments.as_slice() {
        ["credentials", id, "edit"] | ["mcps", id, "edit" | "tools"] => {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
        }
        ["approvals", id] => !id.is_empty(),
        ["tokens", id, "edit"] => !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        _ => false,
    }
}

/// How long a screen that hears nothing from its page is kept: past it, the
/// page reconnects at the next pointer, key or focus event.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// The Prism app of this instance. It holds no state of its own: each
/// screen reads the instance from the [`Viewer`] of its request.
pub fn web_app(state: &AppState) -> WebApp {
    let config = &state.core.config;
    let app = Application::new().title("MyMCPs").web_app(|cx| {
        prism::ui::set_theme(cx, chrome::theme());
        chrome::close_drawer_when_wide(cx);
        Router::new()
            .header(false)
            .route("/", home::build)
            .route("/login", login::build)
            .route("/mcps", mcps::build)
            .route("/mcps/new", mcps_form::build_new)
            .route("/mcps/:id/edit", mcps_form::build_edit)
            .route("/mcps/:id/tools", mcp_tools::build)
            .route("/onboarding/import", backup::build)
            .route("/settings", settings::build)
            .route("/settings/passkeys/:id/delete", settings::build)
            .route("/settings/two-factor", two_factor::setup)
            .route("/settings/recovery-codes", two_factor::recovery_codes)
            .route("/login/two-factor", two_factor::second_step)
            .route("/onboarding", auth::onboarding)
            .route("/signup", auth::signup)
            .route("/invite/:token", invites::build)
            .route("/authorize", oauth::build)
            .route("/team", teams::team)
            .route("/teams/new", teams::new_team)
            .route("/users", teams::users)
            .route("/users/:id/super-admin", teams::users)
            .route("/users/:id/protection", teams::users)
            .route("/users/:id/delete", teams::users)
            .route("/credentials", credentials::build)
            .route("/credentials/new", credentials::build_new)
            .route("/credentials/:id/edit", credentials::build_edit)
            .route("/approvals", approvals::build)
            .route("/approvals/:id", approvals::build_one)
            .route("/logs", logs::build)
            .route("/analytics", analytics::build)
            .route("/tokens", tokens::build)
            .route("/tokens/new", tokens::build_new)
            .route("/tokens/install", tokens::build_install)
            .route("/tokens/:id/edit", tokens::build_edit)
            .route("/tailnets", tailnets::build)
            .route("/tailnets/new", tailnets::build_new)
            .not_found(chrome::elsewhere)
            .build(cx)
    });
    let mut app = app
        .data_dir(config.data_dir.join("prism"))
        .favicon(asset_url("brand/favicon.svg"))
        .apple_touch_icon(asset_url("brand/apple-touch-icon.png"))
        // The instance is private: nothing of it belongs in a search engine.
        .meta("robots", "noindex, nofollow, noarchive, nosnippet")
        .meta("googlebot", "noindex, nofollow, noarchive, nosnippet")
        .theme_color("#0b0f12")
        .style(
            chrome::FONTS_CSS
                .replace("{inter}", &asset_url("fonts/inter-latin-wght-normal.woff2"))
                .replace(
                    "{mono}",
                    &asset_url("fonts/jetbrains-mono-latin-wght-normal.woff2"),
                ),
        )
        .style(chrome::APP_CSS)
        .font_family(chrome::FONT_SANS)
        .body_background("#0b0f12")
        .idle_timeout(IDLE_TIMEOUT)
        // The one file a screen takes: the backup an instance is set up
        // from, which goes up over the socket (`live::backup`).
        .max_upload_files(1)
        .max_upload_bytes(crate::routes::backup::MAX_UPLOAD_BYTES);
    // Behind a proxy the address people use is `APP_URL`, once it is one the
    // OAuth endpoints may use: it decides whether the browser id cookie is
    // `Secure`, and which origin may open the socket.
    if let Some(origin) = config.public_oauth_app_url().as_deref().and_then(origin_of) {
        app = app.public_origin(origin);
    }
    app
}

/// `scheme://host[:port]` of an address, which Prism takes as the public origin.
fn origin_of(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    matches!(url.scheme(), "http" | "https")
        .then(|| url.origin().ascii_serialization())
        .filter(|origin| origin != "null")
}

/// The instance's Prism app, made on first use: pages and sockets of every
/// router built from this state share it.
pub fn shared(state: &AppState) -> WebApp {
    state.prism.get_or_init(|| web_app(state)).clone()
}

/// A route answered by Prism: a page (GET, HEAD) or the socket, with the
/// [`Viewer`] attached.
fn prism_route(state: &AppState) -> MethodRouter<AppState> {
    get_service(shared(state).router::<()>())
        .layer(from_fn_with_state(state.clone(), context_layer))
}

/// `/users/{id}/<dialog>`: the Users screen, once the account is found.
fn users_dialog(state: &AppState) -> MethodRouter<AppState> {
    prism_route(state).layer(from_fn_with_state(state.clone(), teams::find_user))
}

/// The screens, each in the group of the page it replaces, plus the socket
/// and Prism's own files.
pub fn routes(state: &AppState) -> FeatureRoutes {
    let prism = shared(state).router::<()>();
    FeatureRoutes {
        // The client script, the stylesheet and the cookie tickets: no
        // session, no CSRF token (the cookie ticket checks its origin and
        // its browser itself).
        machine: axum::Router::new().route_service("/_prism/{*path}", prism),
        // Anyone may open the socket, before the setup too (for
        // `/onboarding`): each screen checks who is looking, as the guards
        // of its page do.
        anytime: axum::Router::new().route("/ws", prism_route(state)),
        open: axum::Router::new()
            .route(
                "/invite/{token}",
                prism_route(state).layer(from_fn_with_state(state.clone(), invites::check_invite)),
            )
            .route(
                "/authorize",
                prism_route(state).layer(from_fn_with_state(
                    state.clone(),
                    oauth::check_authorization,
                )),
            )
            .route(
                "/approvals/{id}",
                prism_route(state).layer(from_fn_with_state(
                    state.clone(),
                    crate::routes::approvals::open_link,
                )),
            ),
        first_run: axum::Router::new()
            .route("/onboarding", prism_route(state))
            // Its form post reads the file itself (`first_run_raw`).
            .route("/onboarding/import", prism_route(state)),
        guest: axum::Router::new()
            .route("/login", prism_route(state))
            .route(
                "/login/two-factor",
                prism_route(state).layer(from_fn_with_state(
                    state.clone(),
                    two_factor::check_second_step,
                )),
            )
            .route(
                "/signup",
                prism_route(state)
                    .layer(from_fn_with_state(state.clone(), auth::check_registration)),
            ),
        signed_in: axum::Router::new()
            .route("/", prism_route(state))
            .route(
                "/mcps",
                prism_route(state).layer(from_fn_with_state(state.clone(), mcps::reopen_editing)),
            )
            .route("/settings", prism_route(state))
            .route(
                "/settings/passkeys/{id}/delete",
                prism_route(state).layer(from_fn_with_state(state.clone(), settings::find_passkey)),
            )
            .route(
                "/settings/two-factor",
                prism_route(state).layer(axum::middleware::from_fn(two_factor::prepare_setup)),
            )
            .route(
                "/settings/recovery-codes",
                prism_route(state).layer(from_fn_with_state(
                    state.clone(),
                    two_factor::check_recovery_codes,
                )),
            )
            .route("/team", prism_route(state))
            .route("/teams/new", prism_route(state))
            .route("/approvals", prism_route(state))
            .route("/tokens", prism_route(state))
            .route("/tokens/new", prism_route(state))
            .route("/tokens/install", prism_route(state))
            .route(
                "/tokens/{id}/edit",
                prism_route(state).layer(from_fn_with_state(
                    state.clone(),
                    crate::routes::tokens::edit_guard,
                )),
            ),
        super_admin: axum::Router::new()
            .route("/users", prism_route(state))
            .route("/users/{id}/super-admin", users_dialog(state))
            .route("/users/{id}/protection", users_dialog(state))
            .route("/users/{id}/delete", users_dialog(state)),
        admin: axum::Router::new()
            .route("/mcps/new", prism_route(state))
            .route(
                "/mcps/{id}/edit",
                prism_route(state).layer(from_fn_with_state(state.clone(), mcps::find_guard)),
            )
            .route(
                "/mcps/{id}/tools",
                prism_route(state).layer(from_fn_with_state(state.clone(), mcps::find_guard)),
            )
            .route("/tailnets", prism_route(state))
            .route("/tailnets/new", prism_route(state))
            .route("/credentials", prism_route(state))
            .route("/credentials/new", prism_route(state))
            .route(
                "/credentials/{id}/edit",
                prism_route(state)
                    .layer(from_fn_with_state(state.clone(), credentials::edit_guard)),
            )
            .route(
                "/logs",
                prism_route(state).layer(from_fn_with_state(
                    state.clone(),
                    crate::routes::logs::guard,
                )),
            )
            .route(
                "/analytics",
                prism_route(state).layer(from_fn_with_state(
                    state.clone(),
                    crate::routes::analytics::guard,
                )),
            ),
        ..Default::default()
    }
}

/// The policy of a Prism page: the one of every page, with Prism's style
/// rules allowed by nonce. Its client writes the rules it adds afterwards
/// through the CSSOM, which `style-src` does not restrict.
fn content_security_policy(nonce: &str) -> String {
    format!(
        "default-src 'self'; script-src 'self' 'nonce-{nonce}'; style-src 'self' 'nonce-{nonce}'; \
         img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; object-src 'none'; \
         base-uri 'self'; form-action 'self'; frame-ancestors 'none'"
    )
}

/// Attaches the [`Viewer`] and the CSP nonce to a page request or a socket
/// handshake, then sends the page's own security headers.
pub async fn context_layer(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let page = match PageContext::from_request_parts(&mut parts, &state).await {
        Ok(page) => page,
        Err(error) => return error.into_response(),
    };
    let session = parts
        .extensions
        .get::<Session>()
        .cloned()
        .unwrap_or_default();
    let nonce = parts
        .extensions
        .get::<CspNonce>()
        .map(|nonce| nonce.0.clone())
        .unwrap_or_default();
    let viewer = Viewer {
        state: state.clone(),
        runtime: tokio::runtime::Handle::current(),
        page,
        form: FormState::from_session(&session),
        flashed: session.flashed_values(),
        session: session.snapshot(),
        cookie_header: parts
            .headers
            .get(COOKIE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string),
        client_ip: client_ip(&state.core, &parts),
        secure_cookies: state.core.config.is_production(),
    };
    parts
        .extensions
        .insert(prism::web::RequestContext::new(viewer));
    parts.extensions.insert(prism::web::CspNonce(nonce.clone()));

    let mut response = next.run(Request::from_parts(parts, body)).await;
    let headers = response.headers_mut();
    // In place of Prism's `frame-ancestors 'self'`: no page of the instance
    // is shown in a frame, as `security_headers_layer` says for the others.
    if let Ok(policy) = HeaderValue::from_str(&content_security_policy(&nonce)) {
        headers.insert(CONTENT_SECURITY_POLICY, policy);
    }
    headers.insert(X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    // As every page says it (Prism's own `private, no-store` means the same).
    let is_page = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    if is_page {
        headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    response
}

/// The [`Viewer`] of this session: the page request's during the first
/// paint, the socket handshake's in the live session.
pub fn viewer(cx: &App) -> Option<Arc<Viewer>> {
    cx.request_context::<Viewer>()
}

/// What the page request carried once and the socket handshake no longer
/// does: the messages the previous request flashed.
pub fn flashes(cx: &App) -> (Option<String>, Option<String>) {
    cx.page_request_context::<Viewer>()
        .map(|viewer| {
            (
                viewer.page.flash_success.clone(),
                viewer.page.flash_error.clone(),
            )
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_its_screens() {
        assert!(is_screen("/"));
        assert!(is_screen("/mcps?status=error"));
        assert!(is_screen("/login#x"));
        assert!(is_screen("/credentials/new"));
        assert!(is_screen("/credentials/12/edit"));
        assert!(is_screen("/approvals?x=1"));
        assert!(is_screen("/approvals/AbCdEf123"));
        assert!(is_screen("/logs?range=7d&logId=3"));
        assert!(is_screen("/analytics"));
        assert!(is_screen("/tokens?status=inactive&page=2"));
        assert!(is_screen("/tokens/new"));
        assert!(is_screen("/tokens/install?client=codex"));
        assert!(is_screen("/tokens/7/edit"));
        assert!(is_screen("/tailnets"));
        assert!(is_screen("/tailnets/new"));
        assert!(!is_screen("/tokens/x/edit"));
        assert!(!is_screen("/tokens/7"));
        assert!(!is_screen("/credentials/x/edit"));
        assert!(!is_screen("/approvals/a/b"));
        assert!(is_screen("/mcps/new?template=notion"));
        assert!(is_screen("/mcps/12/edit"));
        assert!(is_screen("/mcps/12/tools"));
        assert!(!is_screen("/mcps/x/edit"));
        assert!(!is_screen("/mcps/12/oauth/start"));
        assert!(is_screen("/settings"));
        assert!(is_screen("/team"));
        assert!(is_screen("/users"));
        // Screens behind a gate of their own load as pages.
        assert!(!is_screen("/users/7/delete"));
        assert!(!is_screen("/settings/two-factor"));
    }

    #[test]
    fn takes_the_origin_of_app_url() {
        assert_eq!(
            origin_of("https://mcp.example.com").as_deref(),
            Some("https://mcp.example.com")
        );
        assert_eq!(
            origin_of("https://mcp.example.com:8443/app/").as_deref(),
            Some("https://mcp.example.com:8443")
        );
        assert_eq!(origin_of("ftp://mcp.example.com"), None);
        assert_eq!(origin_of("not a url"), None);
    }

    #[test]
    fn allows_prism_styles_by_nonce_only() {
        let policy = content_security_policy("abc");
        assert!(policy.contains("style-src 'self' 'nonce-abc';"));
        assert!(policy.contains("frame-ancestors 'none'"));
        assert!(!policy.contains("unsafe-inline"));
    }
}
