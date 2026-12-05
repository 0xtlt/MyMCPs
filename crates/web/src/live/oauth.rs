//! `/authorize`: the consent a signed-in person gives an MCP client, for the
//! MCPs of one of their teams. The server checks the request first, as it
//! always did (its client, its redirect URI, its rate limit, who is signed
//! in): the screen is only drawn for a valid `GET` of someone signed in.
//! The answer goes through the handler of `POST /authorize`, which records
//! the decision and says where the browser goes: the client's redirect URI,
//! exactly as the server wrote it, which the browser then loads in place of
//! the screen.

use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::{HeaderMap, HeaderValue, Method, StatusCode};
use mymcps_core::models::Membership;
use mymcps_gateway::oauth::{GATEWAY_OAUTH_SCOPE, GatewayAuthorizationRequest};
use prism::prelude::*;
use prism::{Params, UrlTarget};
use serde_json::{Map, Value, json};

use crate::auth::Auth;
use crate::client_ip::client_ip;
use crate::live::bridge::{Answer, Viewer};
use crate::live::chrome::{Look, Tone, banner, color, switch};
use crate::live::kit::{self, Need, action, block_button, field, setting_row};
use crate::routes::oauth_server::{authorization_gate, redirect_host};
use crate::session::Session;
use crate::state::AppState;

/// `GET /authorize`: the server answers anything but a valid request of
/// someone signed in (sign in first, an error, the client's redirect URI);
/// the screen shows that one.
pub async fn check_authorization(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let ip = client_ip(&state.core, &parts);
    let auth = parts.extensions.get::<Auth>().cloned().unwrap_or_default();
    let session = parts
        .extensions
        .get::<Session>()
        .cloned()
        .unwrap_or_default();
    let answer = authorization_gate(
        &state,
        &parts.method,
        &parts.uri,
        &parts.headers,
        &session,
        auth,
        &ip,
        Map::new(),
    )
    .await;
    match answer {
        Ok(Some(response)) => response,
        Ok(None) => next.run(Request::from_parts(parts, body)).await,
        Err(error) => error.into_response(),
    }
}

/// What the consent shows and sends back.
#[derive(Clone)]
struct Consent {
    request: GatewayAuthorizationRequest,
    redirect_host: String,
    loopback: bool,
    teams: Vec<Membership>,
    /// Whether the person is an admin or an owner of one of their teams:
    /// the only ones who may let the client manage MCPs.
    can_manage_mcps: bool,
}

pub struct ConsentScreen {
    viewer: Option<Viewer>,
    consent: Option<Consent>,
    team_id: i64,
    manage_mcps: bool,
    error: Option<String>,
    busy: bool,
}

/// The query string of the request, as the server parsed it.
fn query_of(pairs: &[(String, String)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), Value::String(value.to_string())))
        .collect()
}

pub fn build(cx: &mut App, params: &Params) -> Entity<ConsentScreen> {
    let viewer = kit::admit(cx, Need::SignedIn);
    let query = query_of(params.query_pairs());
    let consent = viewer.as_ref().and_then(|viewer| {
        let request = viewer
            .block_on(
                viewer
                    .state
                    .gateway
                    .oauth
                    .parse_authorization_request(&Value::Object(query.clone())),
            )
            .ok()?;
        let teams = viewer.page.teams.clone();
        Some(Consent {
            redirect_host: redirect_host(&request.redirect_uri),
            loopback: mymcps_gateway::oauth::is_loopback_redirect_uri(&request.redirect_uri),
            can_manage_mcps: teams.iter().any(|membership| membership.role.is_admin()),
            teams,
            request,
        })
    });
    // A request that no longer holds: the server answers it.
    if viewer.is_some() && consent.is_none() && kit::is_live(cx) {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(params.query_pairs())
            .finish();
        cx.open_url(format!("/authorize?{query}"));
    }
    let team_id = viewer
        .as_ref()
        .and_then(Viewer::team)
        .map_or(0, |membership| membership.team.id);
    cx.new_entity(|_| ConsentScreen {
        viewer,
        consent,
        team_id,
        manage_mcps: false,
        error: None,
        busy: false,
    })
}

impl ConsentScreen {
    /// `POST /authorize` with the decision, as the page's script sent it:
    /// the server says where the browser goes, and it goes there.
    fn answer(&mut self, approve: bool, cx: &mut Context<Self>) {
        let (Some(viewer), Some(consent)) = (self.viewer.clone(), self.consent.clone()) else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.error = None;
        let request = &consent.request;
        let mut body = kit::input([
            ("client_id", json!(request.client.client_id)),
            ("redirect_uri", json!(request.redirect_uri)),
            ("response_type", json!("code")),
            ("code_challenge", json!(request.code_challenge)),
            ("code_challenge_method", json!("S256")),
            ("scope", json!(request.scopes)),
            ("resource", json!(request.resource)),
            ("decision", json!(if approve { "approve" } else { "deny" })),
            ("team_id", json!(self.team_id.to_string())),
        ]);
        if let Some(state) = request.state.as_deref().filter(|state| !state.is_empty()) {
            body.insert("state".into(), json!(state));
        }
        if self.manage_mcps && consent.can_manage_mcps {
            body.insert("manage_mcps".into(), json!("on"));
        }
        let here = kit::here(cx).unwrap_or_else(|| "/authorize".into());
        cx.spawn(async move |this, cx| {
            let answer = cx
                .background(move || {
                    // The consent is given by the account of now, in the
                    // teams it is in now, never by the handshake's.
                    let viewer = viewer.current()?;
                    let browser = viewer.browser();
                    let auth = Auth {
                        user: viewer.user().cloned(),
                        teams: viewer.page.teams.clone(),
                        team: viewer.team().cloned(),
                    };
                    let mut headers = HeaderMap::new();
                    headers.insert("x-requested-with", HeaderValue::from_static("fetch"));
                    let response = viewer.block_on(authorization_gate(
                        &viewer.state,
                        &Method::POST,
                        &"/authorize".parse().unwrap_or_default(),
                        &headers,
                        &browser.session,
                        auth,
                        &viewer.client_ip,
                        body,
                    ));
                    let response = match response {
                        Ok(Some(response)) => response,
                        Ok(None) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                        Err(error) => error.into_response(),
                    };
                    Some(viewer.block_on(Answer::read(response)))
                })
                .await;
            let Some(answer) = answer else {
                kit::reload(&cx, here);
                return;
            };
            match answer.location.clone() {
                Some(location) if answer.status == StatusCode::NO_CONTENT => {
                    // The client's redirect URI, on another origin: this
                    // tab leaves for it, as the page's script did.
                    cx.update(|cx| cx.open_url_in(location, UrlTarget::SameTab));
                }
                _ => {
                    let message = answer
                        .message()
                        .unwrap_or_else(|| "The OAuth request could not be completed".into());
                    cx.update_entity(&this, |screen: &mut Self, _| {
                        screen.busy = false;
                        screen.error = Some(message);
                    });
                }
            }
        });
    }
}

impl Render for ConsentScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(viewer), Some(consent)) = (self.viewer.clone(), self.consent.clone()) else {
            return kit::nothing("Authorize MCP client");
        };
        let email = viewer
            .user()
            .map(|user| user.email.clone())
            .unwrap_or_default();
        let client = consent.request.client.client_name.clone();
        let host = consent.redirect_host.clone();
        let well = div()
            .attr("data-section", "access")
            // What the client asked for, sent back with the answer.
            .attr("data-requested-scope", consent.request.scopes.clone())
            .flex_col()
            .gap(8.)
            .p(16.)
            .rounded(12.)
            .bg(color::surface_secondary())
            .border(1.)
            .border_color(color::border_secondary())
            .child(
                text("Allow access to MyMCPs?")
                    .heading(2)
                    .text_size(14.)
                    .line_height(20.)
                    .semibold()
                    .text_color(color::text()),
            )
            .child(
                text("This client will be able to call every enabled MCP of one team through your gateway. You can revoke the connection at any time from Access tokens.")
                    .text_size(13.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            )
            .child(
                text(if consent.can_manage_mcps {
                    "Managing the MCPs of the team is not included, unless you turn it on below."
                } else {
                    "Managing the MCPs of the team is not included."
                })
                .text_size(13.)
                .line_height(20.)
                .text_color(color::text_secondary()),
            )
            .child(
                div()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(8.)
                    .pt(4.)
                    .child(
                        div()
                            .flex_row()
                            .items_center()
                            .gap(8.)
                            .child(
                                text("Permission")
                                    .text_size(13.)
                                    .line_height(20.)
                                    .medium()
                                    .text_color(color::text()),
                            )
                            .child(
                                text(GATEWAY_OAUTH_SCOPE)
                                    .attr("data-scope", GATEWAY_OAUTH_SCOPE)
                                    .px(6.)
                                    .rounded(6.)
                                    .bg(color::chip_active())
                                    .text_size(12.)
                                    .line_height(20.)
                                    .font_mono()
                                    .text_color(color::text_chip_active()),
                            ),
                    )
                    .child(
                        text(format!("Callback: {host}"))
                            .attr("data-callback", host.clone())
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_tertiary()),
                    ),
            );
        // A client registers itself, under the name it likes: the name in
        // the title says nothing of who receives the access.
        let warning = if consent.loopback {
            banner(
                Tone::Warning,
                "Local callback",
                Some(format!(
                    "After approval, the authorization code will be sent to {host}. Only continue if you started this connection from an MCP client on this device."
                )),
            )
        } else {
            banner(
                Tone::Warning,
                "Check where the access goes",
                Some(format!(
                    "This client chose its own name, which MyMCPs cannot verify. After approval, the authorization code will be sent to {host}. Only continue if you started this connection yourself and that address belongs to the client you expect."
                )),
            )
        };
        let team = if let [only] = consent.teams.as_slice() {
            field(
                "Team",
                false,
                div()
                    .attr("data-field", "team")
                    .attr("data-team", only.team.id.to_string())
                    .flex_row()
                    .items_center()
                    .h(36.)
                    .px(12.)
                    .rounded(8.)
                    .border(1.)
                    .border_color(color::border_control())
                    .bg(color::surface_secondary())
                    .child(
                        text(only.team.name.clone())
                            .text_size(14.)
                            .truncate()
                            .text_color(color::text()),
                    ),
                None,
                None,
            )
        } else {
            let selected = consent
                .teams
                .iter()
                .position(|membership| membership.team.id == self.team_id);
            let ids: Vec<i64> = consent
                .teams
                .iter()
                .map(|membership| membership.team.id)
                .collect();
            field(
                "Team",
                false,
                picker(
                    consent
                        .teams
                        .iter()
                        .map(|membership| membership.team.name.clone()),
                    selected,
                )
                .attr("data-field", "team")
                .attr(
                    "data-teams",
                    ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
                )
                .accessibility_label("Team")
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
                .on_change(cx.listener(move |this, e: &prism::ChangeEvent, _| {
                    if let Some(id) = ids.get(e.index()) {
                        this.team_id = *id;
                    }
                })),
                None,
                None,
            )
        };
        let mut content = div()
            .attr("data-form", "consent")
            .flex_col()
            .gap(20.)
            .child(well)
            .child(warning)
            .child(team);
        // Off by default, whatever the client asked for. Shown to those who
        // may give it, and checked again when the answer is sent.
        if consent.can_manage_mcps {
            content = content.child(
                setting_row(
                    "Allow this agent to manage your MCPs",
                    "Add, edit, delete and test the MCPs of this team, and read the links that connect them. Requires the admin or owner role in this team.",
                    switch(
                        "Allow this agent to manage your MCPs",
                        self.manage_mcps,
                        cx.listener(|this, _, _| this.manage_mcps = !this.manage_mcps),
                    )
                    .attr("data-setting", "manage-mcps"),
                ),
            );
        }
        if let Some(error) = self.error.clone() {
            content = content
                .child(banner(Tone::Critical, error, None).accessibility_role(prism::Role::Alert));
        }
        let busy = self.busy;
        content = content.child(
            div()
                .flex_row()
                .gap(12.)
                .child(
                    action(
                        block_button("Cancel", Look::Secondary, None).attr("data-action", "deny"),
                        busy,
                        cx.listener(|this, _, cx| this.answer(false, cx)),
                    )
                    .flex_1(),
                )
                .child(
                    action(
                        block_button("Authorize client", Look::Primary, None)
                            .attr("data-action", "approve"),
                        busy,
                        cx.listener(|this, _, cx| this.answer(true, cx)),
                    )
                    .flex_1(),
                ),
        );
        kit::auth_screen(
            "authorize",
            "Authorize MCP client",
            format!("Authorize {client}"),
            format!("Signed in as {email}"),
            content,
            kit::footnote(viewer.page.registration_open),
            true,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_query_of_the_request() {
        let query = query_of(&[
            ("client_id".into(), "abc".into()),
            ("redirect_uri".into(), "http://127.0.0.1:3000/cb".into()),
        ]);
        assert_eq!(query.get("client_id"), Some(&json!("abc")));
        assert_eq!(
            query.get("redirect_uri"),
            Some(&json!("http://127.0.0.1:3000/cb"))
        );
    }
}
