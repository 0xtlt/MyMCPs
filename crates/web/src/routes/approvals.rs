//! Where people decide the tool calls that agents may not make on their own:
//! the administrators of a team any of its calls, its members the ones their
//! own access tokens made.
//! What a page says about a call is read by MyMCPs from the call itself: the
//! agent only ever hands over the link. (`approvals_controller.ts`)

use std::collections::{BTreeSet, HashMap};

use axum::Router;
use axum::extract::rejection::PathRejection;
use axum::extract::{OriginalUri, Path, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use http::header::ALLOW;
use http::{HeaderMap, Method, StatusCode};
use mymcps_core::models::{AccessToken, ApprovalRequest, ApprovalState, Mcp, Membership, User};
use mymcps_core::{Db, Timestamp};
use mymcps_gateway::approvals::{ApprovalScope, ApprovalService, Decision, SavedApprovalSummary};
use mymcps_gateway::validators::approvals::{APPROVAL_DECISION, APPROVAL_PARAMS};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::sqlite::SqliteRow;
use sqlx::{QueryBuilder, Sqlite};

use crate::auth::{Auth, switch_team};
use crate::error::{AppError, is_fetch};
use crate::forms::{FormState, refusal};
use crate::input::Input;
use crate::mcp_templates::icon_of;
use crate::redirect::{redirect_back, redirect_to, with_query};
use crate::respond::navigate;
use crate::routes::FeatureRoutes;
use crate::session::Session;
use crate::state::AppState;

const MAX_LISTED_PAST_REQUESTS: i64 = 50;

pub const NOT_FOUND: &str = "This approval request does not exist, was deleted after it expired, or belongs to the access token of another member";

/// Where sign-in sends a visitor who followed an approval link.
const RETURN_TO_KEY: &str = "approvalReturnTo";

/// `GET /approvals` and `GET /approvals/{id}` are live screens,
/// `crate::live::approvals`, drawn from [`list`] and [`detail`]. The page
/// behind an approval link checks its link first, in [`open_link`].
pub fn routes() -> FeatureRoutes {
    FeatureRoutes {
        signed_in: Router::new().route("/approvals/{id}", post(decide)),
        ..Default::default()
    }
}

/// An approval request as the pages list it.
/// (`app/transformers/approval_request_transformer.ts`)
#[derive(Debug, Clone)]
pub struct ApprovalView {
    /// The id its link names.
    pub id: String,
    pub state: ApprovalState,
    pub tool_name: String,
    /// What MyMCPs read in the call. `None` when it can no longer be decrypted.
    pub title: Option<String>,
    pub mcp_id: i64,
    pub mcp_name: String,
    pub mcp_slug: String,
    pub mcp_icon: &'static str,
    pub token_name: String,
    pub token_prefix: String,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
    pub decided_at: Option<Timestamp>,
    /// The person who decided. `None` while nobody has, and once their
    /// account is gone.
    pub decided_by: Option<String>,
    pub consumed_at: Option<Timestamp>,
    /// The access token that made the request was revoked or has expired
    /// before the call ran: the request then counts as expired, and nobody
    /// can decide it any more.
    pub token_ended: bool,
}

impl ApprovalView {
    pub fn of(
        request: &ApprovalRequest,
        mcp: &Mcp,
        access_token: &AccessToken,
        decider: Option<&User>,
        summary: Option<&SavedApprovalSummary>,
        now: Timestamp,
    ) -> Self {
        let state = request.state_at(now);
        let token_ended = matches!(state, ApprovalState::Pending | ApprovalState::Approved)
            && !access_token.status_at(now).is_active();
        Self {
            id: request.public_id.clone(),
            state: if token_ended {
                ApprovalState::Expired
            } else {
                state
            },
            tool_name: request.tool_name.clone(),
            title: summary.map(|summary| summary.title.clone()),
            mcp_id: mcp.id,
            mcp_name: mcp.name.clone(),
            mcp_slug: mcp.slug.clone(),
            mcp_icon: icon_of(mcp),
            token_name: access_token.name.clone(),
            token_prefix: access_token.token_prefix.clone(),
            created_at: request.created_at,
            expires_at: request.expires_at,
            decided_at: request.decided_at,
            decided_by: decider.map(|decider| {
                decider
                    .full_name
                    .clone()
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| decider.email.clone())
            }),
            consumed_at: request.consumed_at,
            token_ended,
        }
    }

    /// The sentence the call goes by, which names its tool when nothing
    /// more can be read of it.
    pub fn title(&self) -> String {
        self.title
            .clone()
            .unwrap_or_else(|| format!("Run the tool “{}”", self.tool_name))
    }

    pub fn path(&self) -> String {
        format!("/approvals/{}", self.id)
    }

    pub fn is_pending(&self) -> bool {
        self.state == ApprovalState::Pending
    }
}

/// What the page of one request shows.
#[derive(Debug, Clone)]
pub struct ApprovalDetail {
    pub approval: ApprovalView,
    /// `None` when the summary can no longer be decrypted.
    pub summary: Option<SavedApprovalSummary>,
    /// The exact arguments, as JSON. `None` when they can no longer be decrypted.
    pub arguments: Option<String>,
    /// Whether the call could still run if it were approved.
    pub runnable: bool,
}

/// The id a link names, or `None` when its last segment is not one.
fn link_id(path: Result<Path<String>, PathRejection>) -> Option<String> {
    let Path(segment) = path.ok()?;
    let link = APPROVAL_PARAMS.validate(&json!({ "id": segment })).ok()?;
    link.get("id")?.as_str().map(str::to_string)
}

/// What someone reads and decides of the requests of the team they work in.
fn scope_of(user: &User, team: &Membership) -> ApprovalScope {
    ApprovalScope {
        team_id: team.team.id,
        user_id: user.id,
        admin: team.role.is_admin(),
    }
}

/// The request a link names, or `None` when it matches none, or names a
/// request this person may not read: both get the same answer.
async fn find_request(
    state: &AppState,
    public_id: &str,
    scope: ApprovalScope,
) -> Result<Option<ApprovalRequest>, sqlx::Error> {
    let mut query = ApprovalService::visible_to(scope);
    query
        .push(" and `approval_requests`.`public_id` = ")
        .push_bind(public_id)
        .push(" limit 1");
    query.build_query_as().fetch_optional(&*state.core.db).await
}

async fn rows_by_id<T>(
    db: &Db,
    select: &'static str,
    ids: BTreeSet<i64>,
    id_of: fn(&T) -> i64,
) -> Result<HashMap<i64, T>, sqlx::Error>
where
    T: for<'row> sqlx::FromRow<'row, SqliteRow> + Send + Unpin,
{
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut query = QueryBuilder::<Sqlite>::new(select);
    query.push(" where `id` in (");
    let mut listed = query.separated(", ");
    for id in ids {
        listed.push_bind(id);
    }
    query.push(")");
    let rows: Vec<T> = query.build_query_as().fetch_all(&**db).await?;
    Ok(rows.into_iter().map(|row| (id_of(&row), row)).collect())
}

/// What the pages show of some requests besides their own row: the MCP and
/// the access token of each, and who decided it.
struct Related {
    mcps: HashMap<i64, Mcp>,
    access_tokens: HashMap<i64, AccessToken>,
    deciders: HashMap<i64, User>,
}

impl Related {
    async fn of(db: &Db, requests: &[&ApprovalRequest]) -> Result<Self, sqlx::Error> {
        let ids = |id_of: fn(&ApprovalRequest) -> Option<i64>| -> BTreeSet<i64> {
            requests
                .iter()
                .filter_map(|request| id_of(request))
                .collect()
        };
        Ok(Self {
            mcps: rows_by_id(
                db,
                "select * from `mcps`",
                ids(|request| Some(request.mcp_id)),
                |mcp: &Mcp| mcp.id,
            )
            .await?,
            access_tokens: rows_by_id(
                db,
                "select * from `access_tokens`",
                ids(|request| Some(request.access_token_id)),
                |token: &AccessToken| token.id,
            )
            .await?,
            deciders: rows_by_id(
                db,
                "select * from `users`",
                ids(|request| request.decided_by),
                |user: &User| user.id,
            )
            .await?,
        })
    }

    /// The MCP and the access token of a request. A request goes with
    /// either of them, so both are there unless it just went.
    fn origin(&self, request: &ApprovalRequest) -> Option<(&Mcp, &AccessToken)> {
        Some((
            self.mcps.get(&request.mcp_id)?,
            self.access_tokens.get(&request.access_token_id)?,
        ))
    }

    fn view(
        &self,
        request: &ApprovalRequest,
        summary: Option<&SavedApprovalSummary>,
        now: Timestamp,
    ) -> Option<ApprovalView> {
        let (mcp, access_token) = self.origin(request)?;
        let decider = request
            .decided_by
            .and_then(|user_id| self.deciders.get(&user_id));
        Some(ApprovalView::of(
            request,
            mcp,
            access_token,
            decider,
            summary,
            now,
        ))
    }
}

/// The requests of the team that wait, newest first, and the last ones
/// decided or expired.
pub async fn list(
    state: &AppState,
    user: &User,
    team: &Membership,
) -> Result<(Vec<ApprovalView>, Vec<ApprovalView>), sqlx::Error> {
    let db = &state.core.db;
    let now = Timestamp::now();
    let scope = scope_of(user, team);
    // Requests made within the same second are listed the last one first.
    // One clock sorts the requests and draws them.
    let mut waiting = ApprovalService::visible_to(scope);
    ApprovalService::push_waiting(&mut waiting, now, true);
    waiting.push(" order by `approval_requests`.`created_at` desc, `approval_requests`.`id` desc");
    let waiting: Vec<ApprovalRequest> = waiting.build_query_as().fetch_all(&**db).await?;
    let mut past = ApprovalService::visible_to(scope);
    ApprovalService::push_waiting(&mut past, now, false);
    past.push(
        " order by `approval_requests`.`created_at` desc, `approval_requests`.`id` desc limit ",
    )
    .push_bind(MAX_LISTED_PAST_REQUESTS);
    let past: Vec<ApprovalRequest> = past.build_query_as().fetch_all(&**db).await?;

    let all: Vec<&ApprovalRequest> = waiting.iter().chain(&past).collect();
    let related = Related::of(db, &all).await?;
    let approvals = &state.mcp_gateway.approvals;
    let views = |requests: &[ApprovalRequest]| -> Vec<ApprovalView> {
        requests
            .iter()
            .filter_map(|request| related.view(request, approvals.summary(request).as_ref(), now))
            .collect()
    };
    Ok((views(&waiting), views(&past)))
}

/// The request a link names, as its page shows it: `None` when it matches
/// none, or one this person may not read.
pub async fn detail(
    state: &AppState,
    user: &User,
    team: &Membership,
    link: &str,
) -> Result<Option<ApprovalDetail>, sqlx::Error> {
    let Some(public_id) = link_id(Ok(Path(link.to_string()))) else {
        return Ok(None);
    };
    let Some(request) = find_request(state, &public_id, scope_of(user, team)).await? else {
        return Ok(None);
    };
    let related = Related::of(&state.core.db, &[&request]).await?;
    let Some((mcp, access_token)) = related.origin(&request) else {
        return Ok(None);
    };
    // Read from the stored request, for someone who may read it: nothing
    // here comes from what the agent can still change.
    let approvals = &state.mcp_gateway.approvals;
    let now = Timestamp::now();
    let summary = approvals.summary(&request);
    let arguments = approvals.arguments_text(&request);
    let runnable = mcp.enabled && access_token.status_at(now).is_active();
    Ok(related
        .view(&request, summary.as_ref(), now)
        .map(|approval| ApprovalDetail {
            approval,
            summary,
            arguments,
            runnable,
        }))
}

/// What `GET /approvals/{id}` checks before its screen draws it: the page
/// behind the link an agent was given. Whoever follows it signs in first
/// and comes back here: the link names a request and grants nothing.
///
/// The request belongs to a team, which may not be the one the person works
/// in at the moment. When they are in that team too, they are taken to it:
/// the page then shows the request among those of its own team.
pub async fn open_link(
    State(state): State<AppState>,
    method: Method,
    session: Session,
    auth: Auth,
    path: Result<Path<String>, PathRejection>,
    request: Request,
    next: Next,
) -> Response {
    match check_link(&state, &method, &session, &auth, path).await {
        Ok(None) => next.run(request).await,
        Ok(Some(answer)) => answer,
        Err(error) => error.into_response(),
    }
}

async fn check_link(
    state: &AppState,
    method: &Method,
    session: &Session,
    auth: &Auth,
    path: Result<Path<String>, PathRejection>,
) -> Result<Option<Response>, AppError> {
    // The router also sends HEAD requests here, which must not leave a return path behind.
    if method != Method::GET {
        return Ok(Some(
            (StatusCode::METHOD_NOT_ALLOWED, [(ALLOW, "GET")]).into_response(),
        ));
    }

    let link = link_id(path);
    let (Some(user), Some(team)) = (&auth.user, &auth.team) else {
        if let Some(public_id) = &link {
            session.put(RETURN_TO_KEY, format!("/approvals/{public_id}"));
        }
        return Ok(Some(redirect_to("/login")));
    };

    // A request of another team of theirs: the same link, read from there.
    if let Some(public_id) = &link
        && let Some(team_id) = state.mcp_gateway.approvals.team_of(public_id).await?
        && team_id != team.team.id
        && let Some(other) = auth.teams.iter().find(|other| other.team.id == team_id)
        && find_request(state, public_id, scope_of(user, other))
            .await?
            .is_some()
    {
        let mut user = user.clone();
        switch_team(&state.core, session, &mut user, team_id).await?;
        return Ok(Some(redirect_to(&format!("/approvals/{public_id}"))));
    }

    let found = match &link {
        Some(public_id) => detail(state, user, team, public_id).await?.is_some(),
        None => false,
    };
    if !found {
        session.flash("error", NOT_FOUND);
        return Ok(Some(redirect_to("/approvals")));
    }
    Ok(None)
}

#[derive(Deserialize)]
struct Submitted {
    decision: String,
}

/// `POST /approvals/{id}`
pub async fn decide(
    State(state): State<AppState>,
    session: Session,
    auth: Auth,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    path: Result<Path<String>, PathRejection>,
    Input(input): Input,
) -> Result<Response, AppError> {
    let (user, team) = auth.signed_in()?;
    let request = match link_id(path) {
        Some(public_id) => find_request(&state, &public_id, scope_of(&user, &team)).await?,
        None => None,
    };
    let Some(request) = request else {
        session.flash("error", NOT_FOUND);
        return Ok(navigate(&headers, &with_query("/approvals", uri.query())));
    };
    let request_page = format!("/approvals/{}", request.public_id);

    let submitted = APPROVAL_DECISION.validate_as::<Submitted>(&Value::Object(input.clone()));
    let decision = match submitted {
        Ok(submitted) => Decision::parse(&submitted.decision)
            .ok_or_else(|| AppError::internal("a decision the validator let through"))?,
        Err(error) => {
            let form = FormState::new(&refusal(error)?, &input);
            form.flash(&session);
            if let Some(message) = form.first_error() {
                session.flash("error", message);
            }
            return Ok(if is_fetch(&headers) {
                navigate(&headers, &request_page)
            } else {
                redirect_back(&headers, &request_page)
            });
        }
    };

    // Of two decisions made at once, the first to be written wins.
    let approvals = &state.mcp_gateway.approvals;
    if approvals.decide(&request, decision, &user).await? {
        session.flash(
            "success",
            match decision {
                Decision::Approve => "Approved. The agent can now run this call, once.",
                Decision::Deny => "Denied. The agent is told the call was refused.",
            },
        );
    } else {
        session.flash("error", "This request has expired or was already decided");
    }
    Ok(navigate(&headers, &with_query(&request_page, uri.query())))
}
