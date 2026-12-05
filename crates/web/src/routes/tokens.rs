//! The Access tokens: the tokens made by hand and the OAuth connections of
//! MCP clients. (`access_tokens_controller.ts`)
//!
//! `GET /tokens`, `/tokens/new`, `/tokens/install` and `/tokens/{id}/edit`
//! are a live screen, `crate::live::tokens`: these are what its forms and
//! its rows send, and what it reads.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{FromRequestParts, OriginalUri, Path, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use chrono::{DateTime, Utc};
use http::header::CONTENT_TYPE;
use http::request::Parts;
use http::{HeaderMap, StatusCode, Uri};
use mymcps_core::models::{AccessToken, Mcp, ScopeMode, TokenSource, TokenStatus};
use mymcps_core::{Db, Timestamp};
use mymcps_gateway::access_token::{self, AccessTokenUpdate, NewAccessToken};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{QueryBuilder, Sqlite};

use crate::auth::{Auth, CurrentUser};
use crate::error::{AppError, is_fetch};
use crate::forms::{FormState, refusal};
use crate::input::Input;
use crate::redirect::{redirect_back, with_query};
use crate::respond::navigate;
use crate::routes::FeatureRoutes;
use crate::session::Session;
use crate::state::AppState;
use crate::validators::access_token::{
    ACCESS_TOKEN_PARAMS_VALIDATOR, CREATE_ACCESS_TOKEN_VALIDATOR, DELETE_ACCESS_TOKENS_VALIDATOR,
    TOKEN_PAGE_VALIDATOR, TOKEN_STATUS_VALIDATOR, UPDATE_ACCESS_TOKEN_VALIDATOR,
};
use crate::views::shell::PageContext;

/// How many tokens one page of the list shows.
pub const ROWS_PER_PAGE: usize = 25;

/// Which tokens the list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusFilter {
    #[default]
    All,
    Active,
    /// Expired and revoked: the tokens that can be deleted.
    Inactive,
}

impl StatusFilter {
    pub fn parse(value: Option<&str>) -> Self {
        match value {
            Some("active") => Self::Active,
            Some("inactive") => Self::Inactive,
            _ => Self::All,
        }
    }

    /// Its value in the query string, `None` for the default.
    pub fn key(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Active => Some("active"),
            Self::Inactive => Some("inactive"),
        }
    }

    pub fn shows(self, row: &TokenRow) -> bool {
        match self {
            Self::All => true,
            Self::Active => row.is_active(),
            Self::Inactive => !row.is_active(),
        }
    }
}

/// The part of the list a request asks for. Its query string travels with
/// the addresses of the screen, so that an action comes back to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ListView {
    pub status: StatusFilter,
    /// From 1.
    pub page: usize,
}

impl ListView {
    /// The pairs of its query string, without what is the default.
    pub fn pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = Vec::new();
        if let Some(status) = self.status.key() {
            pairs.push(("status", status.to_string()));
        }
        if self.page > 1 {
            pairs.push(("page", self.page.to_string()));
        }
        pairs
    }

    /// `status=inactive&page=2`, without what is the default.
    pub fn query(&self) -> String {
        self.pairs()
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("&")
    }

    /// `path` with the view's query string after it.
    pub fn url(&self, path: &str) -> String {
        let query = self.query();
        let separator = if path.contains('?') { '&' } else { '?' };
        if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}{separator}{query}")
        }
    }
}

/// A token of the list with the MCPs it is limited to, and where it stands
/// at the time it is read.
#[derive(Debug, Clone)]
pub struct TokenRow {
    pub token: AccessToken,
    pub mcp_ids: Vec<i64>,
    pub status: TokenStatus,
    /// The status as its badge says it: an active token that ends within a
    /// week is "Expiring", as on Home.
    pub state: crate::routes::home::TokenState,
}

impl TokenRow {
    pub fn new(token: AccessToken, mcp_ids: Vec<i64>, now: Timestamp) -> Self {
        Self {
            status: token.status_at(now),
            state: crate::routes::home::token_state(&token, now),
            token,
            mcp_ids,
        }
    }

    pub fn is_manual(&self) -> bool {
        self.token.source == TokenSource::Manual
    }

    pub fn is_active(&self) -> bool {
        self.status.is_active()
    }

    /// A token, or an OAuth connection, can be revoked while it works.
    pub fn can_revoke(&self) -> bool {
        self.is_active()
    }

    /// An OAuth connection that was allowed to manage MCPs, while it works.
    pub fn manages_mcps(&self) -> bool {
        access_token::grants_mcp_management(&self.token)
    }

    /// The permission to manage MCPs can be taken off while the connection works.
    pub fn can_remove_mcp_management(&self) -> bool {
        self.manages_mcps() && self.is_active()
    }

    /// Expired and revoked tokens: the ones nothing can use any more.
    pub fn can_delete(&self) -> bool {
        !self.is_active()
    }

    /// Only manual tokens that are not revoked: the secret is never rotated.
    pub fn can_edit(&self) -> bool {
        self.is_manual() && self.status != TokenStatus::Revoked
    }

    /// When the token, or the OAuth connection, stops working: the date its
    /// badge goes by.
    pub fn display_expires_at(&self) -> Option<Timestamp> {
        self.token.connection_expires_at()
    }

    pub fn scope_label(&self) -> String {
        if self.token.scope_mode == ScopeMode::All {
            return "All MCPs".to_string();
        }
        let count = self.mcp_ids.len();
        format!("{count} MCP{}", if count == 1 { "" } else { "s" })
    }

    pub fn source_label(&self) -> &'static str {
        if self.is_manual() { "Manual" } else { "OAuth" }
    }

    /// The prefix of the token: what tells it apart, never the secret.
    pub fn identifier(&self) -> String {
        format!("{}…", self.token.token_prefix)
    }
}

/// Session key of the token the previous request created, shown once.
pub const CREATED_PLAINTEXT_KEY: &str = "createdPlaintext";

const TOKEN_NOT_FOUND: &str = "Token not found";
const UNKNOWN_MCPS: &str = "One or more selected MCPs do not exist";

/// The fields of the token form, in the order it shows them.
pub const FIELDS: [&str; 4] = ["name", "scopeMode", "mcpIds", "expiresAt"];

pub fn routes() -> FeatureRoutes {
    FeatureRoutes {
        signed_in: Router::new()
            .route("/tokens", post(store).delete(destroy))
            .route("/tokens/{id}", put(update))
            .route("/tokens/{id}/revoke", post(revoke))
            .route(
                "/tokens/{id}/remove-mcp-management",
                post(remove_mcp_management),
            ),
        ..Default::default()
    }
}

/// The token list, followed by the query string of the request being
/// answered, as the Node app's redirects carried it over: the forms of the
/// page name the view they were sent from there. The method override of an
/// HTML form is how the request was sent, not part of the view.
fn forwarded_index(uri: &Uri) -> String {
    let kept: Vec<&str> = uri
        .query()
        .unwrap_or("")
        .split('&')
        .filter(|pair| !pair.is_empty() && pair.split('=').next() != Some("_method"))
        .collect();
    with_query("/tokens", Some(&kept.join("&")))
}

/// The part of the list the query string asks for. A value that is not one
/// of the choices asks for the default.
pub fn list_view(input: &Map<String, Value>) -> ListView {
    let status = TOKEN_STATUS_VALIDATOR.validate(input.get("status")).ok();
    let page = TOKEN_PAGE_VALIDATOR
        .validate(input.get("page"))
        .ok()
        .and_then(|page| page.as_u64())
        .and_then(|page| usize::try_from(page).ok())
        .unwrap_or(1);
    ListView {
        status: StatusFilter::parse(status.as_ref().and_then(Value::as_str)),
        page,
    }
}

/// The id in a path segment, or `None` when the segment is not one.
fn token_id(segment: &str) -> Option<i64> {
    ACCESS_TOKEN_PARAMS_VALIDATOR
        .try_validate(&json!({ "id": segment }))
        .ok()?
        .get("id")?
        .as_i64()
}

/// Whose access tokens someone sees and manages in the team they work in:
/// all of them for an administrator of it, their own for a member. A token
/// outside of that is answered like one that does not exist.
#[derive(Debug, Clone, Copy)]
pub struct TokenScope {
    team_id: i64,
    user_id: i64,
    admin: bool,
}

impl TokenScope {
    /// The scope of the person a page is drawn for.
    pub fn of(context: &PageContext) -> Result<Self, AppError> {
        match (&context.user, &context.team) {
            (Some(user), Some(team)) => Ok(Self {
                team_id: team.team.id,
                user_id: user.id,
                admin: team.role.is_admin(),
            }),
            _ => Err(AppError::Unauthorized),
        }
    }

    pub fn team_id(&self) -> i64 {
        self.team_id
    }

    pub fn holds(&self, token: &AccessToken) -> bool {
        token.team_id == self.team_id && (self.admin || token.created_by == self.user_id)
    }

    /// Continue a `where` on `access_tokens` with what this scope holds.
    fn push_filter(&self, query: &mut QueryBuilder<Sqlite>) {
        query
            .push("`access_tokens`.`team_id` = ")
            .push_bind(self.team_id);
        if !self.admin {
            query
                .push(" and `access_tokens`.`created_by` = ")
                .push_bind(self.user_id);
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for TokenScope {
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        let auth = parts.extensions.get::<Auth>();
        match auth.and_then(|auth| Some((auth.user.as_ref()?, auth.team.as_ref()?))) {
            Some((user, team)) => Ok(Self {
                team_id: team.team.id,
                user_id: user.id,
                admin: team.role.is_admin(),
            }),
            None => Err(AppError::Unauthorized),
        }
    }
}

/// The token a route names, when this scope holds it.
pub async fn find_token(
    db: &Db,
    scope: TokenScope,
    id: Option<i64>,
) -> Result<Option<AccessToken>, sqlx::Error> {
    let token = match id {
        Some(id) => AccessToken::find(&**db, id).await?,
        None => None,
    };
    Ok(token.filter(|token| scope.holds(token)))
}

/// The MCPs of the team, which a token can be limited to.
pub async fn load_mcps(db: &Db, scope: TokenScope) -> Result<Vec<Mcp>, sqlx::Error> {
    sqlx::query_as("select * from `mcps` where `team_id` = ? order by `name` asc")
        .bind(scope.team_id)
        .fetch_all(&**db)
        .await
}

/// Every token of the scope, newest first, with the MCPs it is limited to.
pub async fn load_rows(
    db: &Db,
    scope: TokenScope,
    now: Timestamp,
) -> Result<Vec<TokenRow>, sqlx::Error> {
    let mut tokens = QueryBuilder::<Sqlite>::new("select * from `access_tokens` where ");
    scope.push_filter(&mut tokens);
    tokens.push(" order by `created_at` desc, `id` desc");
    let tokens: Vec<AccessToken> = tokens.build_query_as().fetch_all(&**db).await?;
    let mut links = QueryBuilder::<Sqlite>::new(
        "select `access_token_mcps`.`access_token_id`, `mcps`.`id` from `mcps` \
         inner join `access_token_mcps` on `mcps`.`id` = `access_token_mcps`.`mcp_id` \
         inner join `access_tokens` on `access_tokens`.`id` = `access_token_mcps`.`access_token_id` \
         where ",
    );
    scope.push_filter(&mut links);
    links.push(" order by `mcps`.`id` asc");
    let links: Vec<(i64, i64)> = links.build_query_as().fetch_all(&**db).await?;
    let mut mcp_ids: HashMap<i64, Vec<i64>> = HashMap::new();
    for (token_id, mcp_id) in links {
        mcp_ids.entry(token_id).or_default().push(mcp_id);
    }
    Ok(tokens
        .into_iter()
        .map(|token| {
            let ids = mcp_ids.remove(&token.id).unwrap_or_default();
            TokenRow::new(token, ids, now)
        })
        .collect())
}

/// Whether every one of these ids is the id of an MCP of the team: a token
/// is never limited to the MCP of another one. An id given twice counts
/// twice, and so is refused.
async fn all_mcps_exist(db: &Db, scope: TokenScope, mcp_ids: &[i64]) -> Result<bool, sqlx::Error> {
    if mcp_ids.is_empty() {
        return Ok(true);
    }
    let mut query = QueryBuilder::<Sqlite>::new("select count(*) from `mcps` where `team_id` = ");
    query.push_bind(scope.team_id).push(" and `id` in (");
    let mut ids = query.separated(", ");
    for mcp_id in mcp_ids {
        ids.push_bind(*mcp_id);
    }
    query.push(")");
    let existing: i64 = query.build_query_scalar().fetch_one(&**db).await?;
    Ok(usize::try_from(existing).is_ok_and(|existing| existing == mcp_ids.len()))
}

/// Why a token cannot be edited, if it cannot.
pub fn edit_refusal(token: &AccessToken) -> Option<&'static str> {
    if token.is_revoked() {
        return Some("Revoked tokens cannot be edited");
    }
    if token.source == TokenSource::Oauth {
        return Some("OAuth connections cannot be edited — revoke the connection instead");
    }
    None
}

/// `GET /tokens/{id}/edit` of a token the person may not edit (another's,
/// one that does not exist, a revoked one, an OAuth connection) goes back to
/// the list with why, as the page did.
pub async fn edit_guard(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let headers = parts.headers.clone();
    let session = parts
        .extensions
        .get::<Session>()
        .cloned()
        .unwrap_or_default();
    let input: Map<String, Value> = parts
        .uri
        .query()
        .map(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .map(|(name, value)| (name.into_owned(), Value::String(value.into_owned())))
                .collect()
        })
        .unwrap_or_default();
    let scope = match TokenScope::from_request_parts(&mut parts, &()).await {
        Ok(scope) => scope,
        Err(error) => return error.into_response(),
    };
    let token = match find_token(&state.core.db, scope, token_id(&id)).await {
        Ok(token) => token,
        Err(error) => return AppError::from(error).into_response(),
    };
    let reason = match &token {
        Some(token) => edit_refusal(token),
        None => Some(TOKEN_NOT_FOUND),
    };
    match reason {
        None => next.run(Request::from_parts(parts, body)).await,
        Some(reason) => {
            session.flash("error", reason);
            navigate(&headers, &list_view(&input).url("/tokens"))
        }
    }
}

/// A refused form. The live screen asks as a script does, and gets the
/// messages by field; a plain post goes back where it came from with the
/// first one.
fn refused(session: &Session, headers: &HeaderMap, form: &FormState) -> Response {
    let first = form.first_error().unwrap_or_default().to_string();
    if is_fetch(headers) {
        let by_field: Map<String, Value> = form
            .errors()
            .iter()
            .rev()
            .map(|(field, message)| (field.clone(), Value::String(message.clone())))
            .collect();
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            [(CONTENT_TYPE, "application/json; charset=utf-8")],
            json!({ "message": first, "errors": by_field }).to_string(),
        )
            .into_response();
    }
    session.flash("error", &first);
    redirect_back(headers, "/tokens")
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TokenPayload {
    name: String,
    scope_mode: ScopeMode,
    mcp_ids: Option<Vec<i64>>,
    expires_at: Option<DateTime<Utc>>,
}

/// `POST /tokens`
pub async fn store(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    CurrentUser(user): CurrentUser,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Input(input): Input,
) -> Result<Response, AppError> {
    let scope = TokenScope::of(&context)?;
    let db = &state.core.db;
    let index = forwarded_index(&uri);
    let payload: TokenPayload =
        match CREATE_ACCESS_TOKEN_VALIDATOR.validate_as(&Value::Object(input.clone())) {
            Ok(payload) => payload,
            Err(error) => {
                let form = FormState::new(&refusal(error)?, &input);
                return Ok(refused(&session, &headers, &form));
            }
        };
    let mcp_ids = payload.mcp_ids.unwrap_or_default();

    if payload.scope_mode == ScopeMode::Selected && !all_mcps_exist(db, scope, &mcp_ids).await? {
        session.flash("error", UNKNOWN_MCPS);
        return Ok(navigate(&headers, &index));
    }

    let created = access_token::create(
        db,
        NewAccessToken {
            name: &payload.name,
            scope_mode: payload.scope_mode,
            mcp_ids: match payload.scope_mode {
                ScopeMode::Selected => &mcp_ids,
                ScopeMode::All => &[],
            },
            expires_at: payload.expires_at.map(Timestamp::from),
            created_by: user.id,
            team_id: scope.team_id,
        },
    )
    .await?;

    session.flash(
        "success",
        "Access token created — copy it now, it will not be shown again",
    );
    session.flash(CREATED_PLAINTEXT_KEY, created.plaintext);
    Ok(navigate(&headers, &index))
}

/// `PUT /tokens/{id}`
pub async fn update(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(input): Input,
) -> Result<Response, AppError> {
    let scope = TokenScope::of(&context)?;
    let db = &state.core.db;
    let index = forwarded_index(&uri);
    let refuse = |message: &str| {
        session.flash("error", message);
        navigate(&headers, &index)
    };

    // Unlike the other actions, an id that is not one is a refused form.
    let id = match ACCESS_TOKEN_PARAMS_VALIDATOR.validate(&json!({ "id": id })) {
        Ok(route) => route.get("id").and_then(Value::as_i64),
        Err(error) => {
            let form = FormState::new(&error, &input);
            form.flash(&session);
            session.flash("error", form.first_error().unwrap_or_default());
            return Ok(if is_fetch(&headers) {
                navigate(&headers, &index)
            } else {
                redirect_back(&headers, "/tokens")
            });
        }
    };
    let Some(mut token) = find_token(db, scope, id).await? else {
        return Ok(refuse(TOKEN_NOT_FOUND));
    };
    if let Some(message) = edit_refusal(&token) {
        return Ok(refuse(message));
    }

    let payload: TokenPayload =
        match UPDATE_ACCESS_TOKEN_VALIDATOR.validate_as(&Value::Object(input.clone())) {
            Ok(payload) => payload,
            Err(error) => {
                let form = FormState::new(&refusal(error)?, &input);
                return Ok(refused(&session, &headers, &form));
            }
        };
    let mcp_ids = payload.mcp_ids.unwrap_or_default();

    if payload.scope_mode == ScopeMode::Selected && !all_mcps_exist(db, scope, &mcp_ids).await? {
        return Ok(refuse(UNKNOWN_MCPS));
    }

    access_token::update(
        db,
        &mut token,
        AccessTokenUpdate {
            name: &payload.name,
            scope_mode: payload.scope_mode,
            mcp_ids: &mcp_ids,
            expires_at: payload.expires_at.map(Timestamp::from),
        },
    )
    .await?;

    session.flash("success", "Token updated");
    Ok(navigate(&headers, &index))
}

/// `POST /tokens/{id}/revoke`
pub async fn revoke(
    State(state): State<AppState>,
    session: Session,
    scope: TokenScope,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let db = &state.core.db;
    let index = forwarded_index(&uri);
    let Some(mut token) = find_token(db, scope, token_id(&id)).await? else {
        session.flash("error", TOKEN_NOT_FOUND);
        return Ok(navigate(&headers, &index));
    };
    // Of two revocations sent at once, the second finds it revoked.
    if token.is_revoked() || !access_token::revoke(db, &mut token).await? {
        session.flash("error", "Token already revoked");
        return Ok(navigate(&headers, &index));
    }
    session.flash("success", "Token revoked");
    Ok(navigate(&headers, &index))
}

/// `POST /tokens/{id}/remove-mcp-management`: the connection stays and keeps
/// its access to the tools; only the permission to manage MCPs goes. Whoever
/// may revoke a token may do this to it.
pub async fn remove_mcp_management(
    State(state): State<AppState>,
    session: Session,
    scope: TokenScope,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let db = &state.core.db;
    let index = forwarded_index(&uri);
    let Some(mut token) = find_token(db, scope, token_id(&id)).await? else {
        session.flash("error", TOKEN_NOT_FOUND);
        return Ok(navigate(&headers, &index));
    };
    if access_token::remove_mcp_management(db, &mut token).await? {
        session.flash("success", "MCP management removed");
    } else {
        session.flash("error", "This connection cannot manage MCPs");
    }
    Ok(navigate(&headers, &index))
}

/// Why a deletion was refused as a whole.
enum CleanupRefusal {
    Missing,
    Active,
}

/// Delete these tokens, all of them or none: every one must be a token the
/// scope holds, and be revoked or expired.
async fn delete_inactive(
    db: &Db,
    scope: TokenScope,
    ids: &[i64],
) -> Result<Result<(), CleanupRefusal>, sqlx::Error> {
    let mut transaction = db.begin().await?;

    let mut selection = QueryBuilder::<Sqlite>::new("select count(*) from `access_tokens` where ");
    scope.push_filter(&mut selection);
    selection.push(" and `id` in (");
    let mut list = selection.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    selection.push(")");
    let found: i64 = selection
        .build_query_scalar()
        .fetch_one(&mut *transaction)
        .await?;
    if usize::try_from(found).ok() != Some(ids.len()) {
        return Ok(Err(CleanupRefusal::Missing));
    }

    let now = Timestamp::now();
    let mut removal = QueryBuilder::<Sqlite>::new("delete from `access_tokens` where ");
    scope.push_filter(&mut removal);
    removal.push(" and `id` in (");
    let mut list = removal.separated(", ");
    for id in ids {
        list.push_bind(*id);
    }
    // What the page offers to delete: the tokens that are not active.
    removal.push(") and not ");
    AccessToken::push_active_condition(&mut removal, "access_tokens", now);
    let deleted = removal
        .build()
        .execute(&mut *transaction)
        .await?
        .rows_affected();
    if usize::try_from(deleted).ok() != Some(ids.len()) {
        // Dropping the transaction undoes what was deleted.
        return Ok(Err(CleanupRefusal::Active));
    }

    transaction.commit().await?;
    Ok(Ok(()))
}

#[derive(Deserialize)]
struct Deletion {
    ids: Vec<i64>,
}

/// `DELETE /tokens`
pub async fn destroy(
    State(state): State<AppState>,
    session: Session,
    scope: TokenScope,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Input(input): Input,
) -> Result<Response, AppError> {
    let index = forwarded_index(&uri);
    let Deletion { ids } =
        match DELETE_ACCESS_TOKENS_VALIDATOR.validate_as(&Value::Object(input.clone())) {
            Ok(deletion) => deletion,
            Err(error) => {
                let form = FormState::new(&refusal(error)?, &input);
                session.flash("error", form.first_error().unwrap_or_default());
                return Ok(if is_fetch(&headers) {
                    navigate(&headers, &index)
                } else {
                    redirect_back(&headers, "/tokens")
                });
            }
        };
    let mut unique_ids: Vec<i64> = Vec::with_capacity(ids.len());
    for id in ids {
        if !unique_ids.contains(&id) {
            unique_ids.push(id);
        }
    }

    if let Err(refusal) = delete_inactive(&state.core.db, scope, &unique_ids).await? {
        session.flash(
            "error",
            match refusal {
                CleanupRefusal::Missing => "One or more tokens no longer exist",
                CleanupRefusal::Active => {
                    "Active tokens must be revoked before they can be deleted"
                }
            },
        );
        return Ok(navigate(&headers, &index));
    }

    let suffix = if unique_ids.len() == 1 { "" } else { "s" };
    session.flash(
        "success",
        format!("{} token{suffix} deleted", unique_ids.len()),
    );
    Ok(navigate(&headers, &index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn carries_the_view_over_and_drops_the_method_override() {
        let index = |uri: &str| forwarded_index(&uri.parse::<Uri>().unwrap());
        assert_eq!(index("/tokens"), "/tokens");
        assert_eq!(index("/tokens/4?_method=PUT"), "/tokens");
        assert_eq!(
            index("/tokens?_method=DELETE&status=inactive&page=2"),
            "/tokens?status=inactive&page=2"
        );
        assert_eq!(
            index("/tokens/4/revoke?status=active"),
            "/tokens?status=active"
        );
    }

    #[test]
    fn a_view_names_itself_in_links() {
        let all = ListView {
            status: StatusFilter::All,
            page: 1,
        };
        assert_eq!(all.url("/tokens"), "/tokens");
        assert_eq!(all.url("/tokens?_method=DELETE"), "/tokens?_method=DELETE");

        let inactive = ListView {
            status: StatusFilter::Inactive,
            page: 3,
        };
        assert_eq!(inactive.query(), "status=inactive&page=3");
        assert_eq!(
            inactive.url("/tokens/4/edit"),
            "/tokens/4/edit?status=inactive&page=3"
        );
        assert_eq!(StatusFilter::parse(Some("active")), StatusFilter::Active);
        assert_eq!(StatusFilter::parse(Some("other")), StatusFilter::All);
        assert_eq!(StatusFilter::parse(None), StatusFilter::All);
    }

    #[test]
    fn reads_the_view_a_query_string_asks_for() {
        let view = |input: Value| list_view(input.as_object().unwrap());
        assert_eq!(
            view(json!({})),
            ListView {
                status: StatusFilter::All,
                page: 1
            }
        );
        assert_eq!(
            view(json!({ "status": "inactive", "page": "3" })),
            ListView {
                status: StatusFilter::Inactive,
                page: 3
            }
        );
        for unreadable in [
            json!({ "status": "revoked", "page": "0" }),
            json!({ "status": ["active", "inactive"], "page": "1.5" }),
            json!({ "status": "", "page": "abc" }),
        ] {
            assert_eq!(
                view(unreadable),
                ListView {
                    status: StatusFilter::All,
                    page: 1
                }
            );
        }
    }
}
