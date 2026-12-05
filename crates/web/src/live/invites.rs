//! `/invite/{token}`: the screen behind an invite link. Someone signed in
//! with the invited address joins with one button; a visitor whose address
//! has no account makes one there. Both go through `POST /invite/{token}`.
//! Anyone else is answered by the server, before the screen: a link that
//! no longer works, an address that must sign in first, another account.

use axum::extract::{OriginalUri, Path, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use http::HeaderMap;
use mymcps_core::models::{Invite, Team};
use prism::Params;
use prism::prelude::*;
use serde_json::Map;

use crate::auth::Auth;
use crate::input::Input;
use crate::live::auth::{AccountForm, HasAccountForm, account_fields, account_submit};
use crate::live::bridge::Viewer;
use crate::live::chrome::{Look, link_to, show_flashes};
use crate::live::kit::{self, Need, Refusal, action, block_button};
use crate::routes::invites::{InvitePage, invite_page};
use crate::session::Session;
use crate::state::AppState;

/// The token of `/invite/{token}`.
fn token_of(path: &str) -> &str {
    path.trim_start_matches("/invite/")
        .split(['/', '?'])
        .next()
        .unwrap_or_default()
}

/// `GET /invite/{token}`: the screen only for an invite this browser may
/// use; the server answers the rest.
pub async fn check_invite(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let token = token_of(request.uri().path()).to_string();
    let user = request
        .extensions()
        .get::<Auth>()
        .and_then(|auth| auth.user.clone());
    let session = request
        .extensions()
        .get::<Session>()
        .cloned()
        .unwrap_or_default();
    match invite_page(&state, &session, user.as_ref(), request.uri(), &token).await {
        Ok(InvitePage::Elsewhere(response)) => response,
        Ok(_) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

#[derive(Clone)]
enum Shown {
    /// Signed in with the invited address.
    Join(Invite, Team),
    /// A visitor who makes an account.
    Accept(Invite, Team),
}

pub struct InviteScreen {
    viewer: Option<Viewer>,
    token: String,
    shown: Option<Shown>,
    form: AccountForm,
    refusal: Refusal,
    busy: bool,
}

pub fn build(cx: &mut App, params: &Params) -> Entity<InviteScreen> {
    let viewer = kit::admit(cx, Need::Anyone);
    let token = params.get("token").unwrap_or_default().to_string();
    let path = format!("/invite/{token}");
    // Read in a session of its own: what the server says to someone it
    // sends elsewhere is said when it does.
    let shown = viewer.as_ref().and_then(|viewer| {
        let scratch = Session::from_values(Map::new());
        let uri = path.parse().ok()?;
        match viewer
            .block_on(invite_page(
                &viewer.state,
                &scratch,
                viewer.user(),
                &uri,
                &token,
            ))
            .ok()?
        {
            InvitePage::Join(invite, team) => Some(Shown::Join(invite, team)),
            InvitePage::Accept(invite, team) => Some(Shown::Accept(invite, team)),
            InvitePage::Elsewhere(_) => None,
        }
    });
    if viewer.is_some() && shown.is_none() && kit::is_live(cx) {
        cx.open_url(path);
    }
    let refusal = Refusal {
        form: cx
            .page_request_context::<Viewer>()
            .map(|viewer| viewer.form.clone())
            .unwrap_or_default(),
        message: None,
    };
    show_flashes(cx);
    cx.new_entity(|_| InviteScreen {
        viewer,
        token,
        shown,
        form: AccountForm::of(&refusal.form),
        refusal,
        busy: false,
    })
}

impl HasAccountForm for InviteScreen {
    fn account(&mut self) -> &mut AccountForm {
        &mut self.form
    }

    /// Joins, or makes the account and joins: `POST /invite/{token}`.
    fn submit(&mut self, cx: &mut Context<Self>) {
        let (Some(viewer), Some(shown)) = (self.viewer.clone(), self.shown.clone()) else {
            return;
        };
        if self.busy {
            return;
        }
        self.busy = true;
        self.refusal = Refusal::default();
        let token = self.token.clone();
        let (input, signs_in) = match shown {
            Shown::Join(..) => (Map::new(), false),
            Shown::Accept(..) => (self.form.input(false), true),
        };
        let call = move |viewer: Viewer, browser: crate::live::bridge::Browser| async move {
            crate::routes::invites::accept(
                State(viewer.state.clone()),
                browser.session,
                browser.cookies,
                Auth {
                    user: viewer.user().cloned(),
                    teams: Vec::new(),
                    team: viewer.team().cloned(),
                },
                OriginalUri(format!("/invite/{token}").parse().unwrap_or_default()),
                HeaderMap::new(),
                Path(token),
                Input(input),
            )
            .await
            .into_response()
        };
        let refused = |screen: &mut Self, refusal| {
            screen.busy = false;
            screen.form.refused();
            screen.refusal = refusal;
        };
        if signs_in {
            kit::submit_sign_in(cx, viewer, call, refused);
        } else {
            kit::submit(cx, viewer, call, refused);
        }
    }
}

impl Render for InviteScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (Some(viewer), Some(shown)) = (self.viewer.clone(), self.shown.clone()) else {
            return kit::nothing("Join a team");
        };
        let footnote = kit::footnote(viewer.page.registration_open);
        match shown {
            Shown::Join(invite, team) => {
                let content = div()
                    .attr("data-form", "join")
                    .flex_col()
                    .gap(12.)
                    .when_some(kit::form_banner(&self.refusal), |content, banner| {
                        content.child(banner)
                    })
                    .child(action(
                        block_button(
                            if self.busy { "Joining…" } else { "Join team" },
                            Look::Primary,
                            None,
                        )
                        .attr("data-action", "join"),
                        self.busy,
                        cx.listener(|this, _, cx| this.submit(cx)),
                    ))
                    .child(link_to(block_button("Not now", Look::Tertiary, None), "/"));
                kit::auth_screen(
                    "invite",
                    "Join a team",
                    format!("Join {}", team.name),
                    format!(
                        "You were invited as {}, to join this team as {}.",
                        invite.email,
                        invite.role.as_str()
                    ),
                    content,
                    footnote,
                    false,
                )
            }
            Shown::Accept(invite, team) => {
                let content = div()
                    .flex_col()
                    .gap(24.)
                    .child(account_fields(&self.form, &self.refusal, false, cx))
                    .child(account_submit("Create account", "Creating…", self.busy, cx));
                kit::auth_screen(
                    "invite",
                    "Join MyMCPs",
                    format!("Join {}", team.name),
                    format!("You were invited as {}", invite.email),
                    content,
                    footnote,
                    false,
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_token_of_an_invite_path() {
        assert_eq!(token_of("/invite/abc123"), "abc123");
        assert_eq!(token_of("/invite/abc123/"), "abc123");
        assert_eq!(token_of("/invite/"), "");
    }
}
