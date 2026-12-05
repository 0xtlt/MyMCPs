//! What a request knows of who is looking: the account, its teams, the
//! session's flash messages and CSRF token. The live screens read it from
//! their [`Viewer`](crate::live::Viewer); handlers take it as an extractor.

use std::sync::Arc;

use axum::extract::{FromRef, FromRequestParts};
use http::request::Parts;
use mymcps_core::Core;
use mymcps_core::models::{InstanceSetting, Membership, User};
use mymcps_gateway::approvals::ApprovalScope;

use crate::auth::{Auth, CurrentTeam};
use crate::cookies::Cookies;
use crate::csrf::csrf_token;
use crate::error::AppError;
use crate::error::is_fetch;
use crate::security::CspNonce;
use crate::session::Session;
use crate::state::AppState;

/// Cookie the page script writes when the sidebar is collapsed, so the next
/// page is drawn collapsed from the start.
const SIDEBAR_COOKIE: &str = "mm_sidebar";

/// What every screen needs to draw itself.
#[derive(Debug, Clone)]
pub struct PageContext {
    pub user: Option<User>,
    /// The team the signed-in person works in, and what they are in it.
    pub team: Option<Membership>,
    /// Their teams, in the order they joined them, for the team switcher.
    pub teams: Vec<Membership>,
    /// Whether they run the instance, whatever they are in their teams.
    pub super_admin: bool,
    /// Whether a visitor may create an account. Only read for a visitor.
    pub registration_open: bool,
    /// The path of the request, to mark the current navigation entry.
    pub path: String,
    /// The token of this response's forms.
    pub csrf: String,
    pub nonce: String,
    /// Flashed by the previous request.
    pub flash_success: Option<String>,
    pub flash_error: Option<String>,
    /// Shown beside Approvals in the navigation, on every page.
    pub pending_approvals: i64,
    /// `APP_URL` without its trailing slash, for the links shown to people.
    pub app_url: Option<String>,
    /// Whether `APP_URL` can be used for OAuth endpoints and signed links.
    pub app_url_configured: bool,
    pub sidebar_collapsed: bool,
    /// The page's script sent the request and expects a fragment back.
    pub is_fetch: bool,
}

impl PageContext {
    /// Whether the person is an owner or an administrator of the team they
    /// work in: a member reads what the team has, and changes nothing of it
    /// but their own access tokens.
    pub fn is_team_admin(&self) -> bool {
        self.team
            .as_ref()
            .is_some_and(|membership| membership.role.is_admin())
    }

    /// The team the signed-in person works in, for a handler behind
    /// [`crate::guards::require_auth`].
    pub fn current_team(&self) -> Result<CurrentTeam, AppError> {
        self.team
            .clone()
            .map(CurrentTeam)
            .ok_or(AppError::Unauthorized)
    }

    /// The address MCP clients connect to, when `APP_URL` is set.
    pub fn gateway_url(&self) -> Option<String> {
        self.app_url
            .as_ref()
            .map(|app_url| format!("{app_url}/mcp"))
    }
}

impl<S> FromRequestParts<S> for PageContext
where
    S: Send + Sync,
    AppState: FromRef<S>,
{
    /// Counting the approvals that wait reads the database.
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let state = AppState::from_ref(state);
        let core: &Arc<Core> = &state.core;
        let session = parts
            .extensions
            .get::<Session>()
            .cloned()
            .unwrap_or_default();
        let auth = parts.extensions.get::<Auth>().cloned().unwrap_or_default();
        let super_admin = auth.is_super_admin();
        let Auth { user, teams, team } = auth;
        let cookies = parts
            .extensions
            .get::<Cookies>()
            .cloned()
            .unwrap_or_default();
        let pending_approvals = match (&user, &team) {
            (Some(user), Some(membership)) => {
                state
                    .pending_approvals(ApprovalScope {
                        team_id: membership.team.id,
                        user_id: user.id,
                        admin: membership.role.is_admin(),
                    })
                    .await?
            }
            _ => 0,
        };
        // The screens before sign-in say whether an account can be made.
        let registration_open = match &user {
            Some(_) => false,
            None => InstanceSetting::registration_enabled(&*core.db).await?,
        };

        Ok(Self {
            user,
            team,
            teams,
            super_admin,
            registration_open,
            path: parts.uri.path().to_string(),
            csrf: csrf_token(&session),
            nonce: parts
                .extensions
                .get::<CspNonce>()
                .map(|nonce| nonce.0.clone())
                .unwrap_or_default(),
            flash_success: session.flashed_text("success"),
            flash_error: session.flashed_text("error"),
            pending_approvals,
            app_url: core.config.public_app_url(),
            app_url_configured: core.config.public_oauth_app_url().is_some(),
            sidebar_collapsed: cookies.get(SIDEBAR_COOKIE).as_deref() == Some("collapsed"),
            is_fetch: is_fetch(&parts.headers),
        })
    }
}
