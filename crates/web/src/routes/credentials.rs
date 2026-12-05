//! The Credentials page: the OAuth clients a team saves once and shares
//! between its built-in MCPs of a provider. For the owners and
//! administrators of the team, as the MCPs that choose them.

use std::collections::HashMap;

use axum::Router;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{post, put};
use http::header::CONTENT_TYPE;
use http::{HeaderMap, StatusCode};
use mymcps_core::models::ProviderCredential;
use serde_json::{Map, Value, json};

use crate::auth::CurrentUser;
use crate::error::{AppError, is_fetch};
use crate::forms::{FormState, refusal};
use crate::input::Input;
use crate::redirect::redirect_to;
use crate::respond::navigate;
use crate::routes::FeatureRoutes;
use crate::session::Session;
use crate::state::AppState;
use crate::validators::credential::{
    CREATE_CREDENTIAL_VALIDATOR, CredentialPayload, UPDATE_CREDENTIAL_VALIDATOR, credential_id,
};
use crate::views::shell::PageContext;

const NOT_FOUND: &str = "OAuth client not found";
const NAME_TAKEN: &str = "This team already has a credential with this name";
const CLIENT_TAKEN: &str = "This Client ID is already saved for this team";

/// How many credentials a team saves.
pub const MAX_CREDENTIALS_PER_TEAM: usize = 50;

/// How many names of MCPs the refusal to delete a credential lists.
const NAMES_SHOWN: usize = 5;

/// The name of the "field" that holds what is wrong with the form as a whole.
pub const FORM_ERROR: &str = "form";

/// The fields of the form, in the order it shows them.
pub const FIELDS: [&str; 3] = ["name", "clientId", "clientSecret"];

/// `GET /credentials`, `/credentials/new` and `/credentials/{id}/edit` are
/// a live screen, `crate::live::credentials`: these are what its form and
/// its rows send.
pub fn routes() -> FeatureRoutes {
    FeatureRoutes {
        // As the MCPs that choose them: the owners and administrators of the team.
        admin: Router::new()
            .route("/credentials", post(store))
            .route("/credentials/{id}", put(update).delete(destroy)),
        ..Default::default()
    }
}

/// What the list shows of a credential. Never its secret.
#[derive(Debug, Clone)]
pub struct CredentialRow {
    pub id: i64,
    pub name: String,
    pub provider: String,
    pub client_id: String,
    /// The MCPs that sign in with it, by name.
    pub mcps: Vec<String>,
}

/// How the pages name a provider.
pub fn provider_label(provider: &str) -> &str {
    match provider {
        "google" => "Google",
        other => other,
    }
}

/// The credentials of a team as the list shows them.
pub async fn rows(state: &AppState, team_id: i64) -> Result<Vec<CredentialRow>, sqlx::Error> {
    let db = &*state.core.db;
    let credentials = ProviderCredential::of_team(db, team_id, None).await?;
    let used: Vec<(i64, String)> = sqlx::query_as(
        "select `provider_credential_id`, `name` from `mcps` \
         where `team_id` = ? and `provider_credential_id` is not null order by `name` collate nocase asc, `id` asc",
    )
    .bind(team_id)
    .fetch_all(db)
    .await?;
    let mut names: HashMap<i64, Vec<String>> = HashMap::new();
    for (id, name) in used {
        names.entry(id).or_default().push(name);
    }
    Ok(credentials
        .into_iter()
        .map(|credential| CredentialRow {
            mcps: names.remove(&credential.id).unwrap_or_default(),
            id: credential.id,
            name: credential.name,
            provider: credential.provider,
            client_id: credential.client_id,
        })
        .collect())
}

/// The credential of a team an address names, with how many MCPs use it.
pub async fn find_in_team(
    state: &AppState,
    team_id: i64,
    id: &str,
) -> Result<Option<(ProviderCredential, usize)>, sqlx::Error> {
    let Some(id) = credential_id(id) else {
        return Ok(None);
    };
    let db = &*state.core.db;
    let Some(credential) = ProviderCredential::find_in_team(db, team_id, id).await? else {
        return Ok(None);
    };
    let used_by = credential.mcps(db).await?.len();
    Ok(Some((credential, used_by)))
}

async fn find(
    state: &AppState,
    context: &PageContext,
    id: &str,
) -> Result<Option<ProviderCredential>, AppError> {
    let team = context.current_team()?;
    Ok(match credential_id(id) {
        Some(id) => ProviderCredential::find_in_team(&*state.core.db, team.id(), id).await?,
        None => None,
    })
}

/// A refused form. The live screen asks as a script does, and gets the
/// messages by field; a plain post goes back to the form, which shows them
/// with what was typed, never the secret.
fn refused(
    session: &Session,
    headers: &HeaderMap,
    input: &Map<String, Value>,
    editing: Option<i64>,
    errors: Vec<(String, String)>,
) -> Response {
    let first = errors
        .first()
        .map(|(_, message)| message.clone())
        .unwrap_or_default();
    if is_fetch(headers) {
        let by_field: Map<String, Value> = errors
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
    let old: Map<String, Value> = ["name", "clientId"]
        .into_iter()
        .map(|field| (field.to_string(), Value::String(text(input, field))))
        .collect();
    FormState::from_errors(errors, old).flash(session);
    session.flash("error", &first);
    redirect_to(&match editing {
        Some(id) => format!("/credentials/{id}/edit"),
        None => "/credentials/new".into(),
    })
}

fn text(input: &Map<String, Value>, field: &str) -> String {
    match input.get(field) {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

fn validated(
    validator: &mymcps_vine::Validator,
    input: &Map<String, Value>,
) -> Result<Result<CredentialPayload, Vec<(String, String)>>, AppError> {
    match validator.validate_as(&Value::Object(input.clone())) {
        Ok(payload) => Ok(Ok(payload)),
        Err(error) => {
            let error = refusal(error)?;
            Ok(Err(error
                .messages
                .iter()
                .map(|message| (message.field.clone(), message.message.clone()))
                .collect()))
        }
    }
}

/// Which unique index a refused write broke, as the field that says so.
fn taken(error: &sqlx::Error) -> Option<(String, String)> {
    let database = error.as_database_error()?;
    if !database.is_unique_violation() {
        return None;
    }
    Some(if database.message().contains("client_id") {
        ("clientId".into(), CLIENT_TAKEN.into())
    } else {
        ("name".into(), NAME_TAKEN.into())
    })
}

/// `POST /credentials`
/// Signed in and administering the team, or refused: the routes sit behind
/// the admin layer, and the live screen calls them directly.
fn require_admin(context: &PageContext) -> Result<(), AppError> {
    context.current_team()?;
    if context.is_team_admin() {
        Ok(())
    } else {
        Err(AppError::Forbidden)
    }
}

pub async fn store(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    CurrentUser(user): CurrentUser,
    headers: HeaderMap,
    Input(input): Input,
) -> Result<Response, AppError> {
    require_admin(&context)?;
    let team = context.current_team()?;
    let refuse = |errors: Vec<(String, String)>| refused(&session, &headers, &input, None, errors);
    let payload = match validated(&CREATE_CREDENTIAL_VALIDATOR, &input)? {
        Ok(payload) => payload,
        Err(errors) => return Ok(refuse(errors)),
    };
    let db = &*state.core.db;
    let existing = ProviderCredential::of_team(db, team.id(), None).await?;
    if existing.len() >= MAX_CREDENTIALS_PER_TEAM {
        return Ok(refuse(vec![(
            FORM_ERROR.into(),
            format!("A team can save up to {MAX_CREDENTIALS_PER_TEAM} OAuth clients"),
        )]));
    }
    let mut credential = ProviderCredential {
        team_id: team.id(),
        provider: payload.provider.clone().unwrap_or_default(),
        name: payload.name.clone(),
        client_id: payload.client_id.clone(),
        client_secret: state
            .core
            .encrypt_secret(payload.client_secret.as_deref())
            .unwrap_or_default(),
        created_by: user.id,
        ..Default::default()
    };
    if let Err(error) = credential.insert(db).await {
        return match taken(&error) {
            Some(field) => Ok(refuse(vec![field])),
            None => Err(error.into()),
        };
    }
    session.flash("success", "OAuth client added");
    Ok(navigate(&headers, "/credentials"))
}

/// `PUT /credentials/{id}`: the MCPs that use it get the new client at once.
pub async fn update(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(input): Input,
) -> Result<Response, AppError> {
    require_admin(&context)?;
    let Some(mut credential) = find(&state, &context, &id).await? else {
        session.flash("error", NOT_FOUND);
        return Ok(navigate(&headers, "/credentials"));
    };
    let db = &*state.core.db;
    let credential_id = credential.id;
    let refuse = |errors: Vec<(String, String)>| {
        refused(&session, &headers, &input, Some(credential_id), errors)
    };
    let payload = match validated(&UPDATE_CREDENTIAL_VALIDATOR, &input)? {
        Ok(payload) => payload,
        Err(errors) => return Ok(refuse(errors)),
    };
    credential.name = payload.name.clone();
    credential.client_id = payload.client_id.clone();
    if let Some(secret) = payload.client_secret.as_deref() {
        credential.client_secret = state
            .core
            .encrypt_secret_keeping(Some(&credential.client_secret), Some(secret))
            .unwrap_or_default();
    }
    let change = match credential.save_to_mcps(db, &state.core.encryption).await {
        Ok(change) => change,
        Err(error) => {
            return match taken(&error) {
                Some(field) => Ok(refuse(vec![field])),
                None => Err(error.into()),
            };
        }
    };
    let message = match change.signed_out {
        0 => "OAuth client saved".to_owned(),
        1 => "OAuth client saved. Its MCP has to be connected again: the Client ID changed"
            .to_owned(),
        many => format!(
            "OAuth client saved. Its {many} MCPs have to be connected again: the Client ID changed"
        ),
    };
    session.flash("success", &message);
    Ok(navigate(&headers, "/credentials"))
}

/// The names of MCPs as a sentence: "A, B and 3 more".
fn names_sentence(names: &[String]) -> String {
    let shown: Vec<&str> = names.iter().take(NAMES_SHOWN).map(String::as_str).collect();
    match names.len().saturating_sub(NAMES_SHOWN) {
        0 => match shown.as_slice() {
            [] => String::new(),
            [only] => (*only).to_string(),
            [init @ .., last] => format!("{} and {last}", init.join(", ")),
        },
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

/// `DELETE /credentials/{id}`: refused while an MCP signs in with it.
pub async fn destroy(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    require_admin(&context)?;
    let back = |kind: &str, message: &str| {
        session.flash(kind, message);
        navigate(&headers, "/credentials")
    };
    let Some(credential) = find(&state, &context, &id).await? else {
        return Ok(back("error", NOT_FOUND));
    };
    let db = &*state.core.db;
    let users: Vec<String> = credential
        .mcps(db)
        .await?
        .into_iter()
        .map(|mcp| mcp.name)
        .collect();
    if !users.is_empty() || !credential.delete_unused(db).await? {
        let names = if users.is_empty() {
            "an MCP".to_owned()
        } else {
            names_sentence(&users)
        };
        return Ok(back(
            "error",
            &format!(
                "{} is used by {names}. Choose another OAuth client for {} first.",
                credential.name,
                if users.len() == 1 { "it" } else { "them" },
            ),
        ));
    }
    Ok(back("success", "OAuth client deleted"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_the_mcps_that_keep_a_credential() {
        let names =
            |count: usize| -> Vec<String> { (1..=count).map(|n| format!("M{n}")).collect() };
        assert_eq!(names_sentence(&names(1)), "M1");
        assert_eq!(names_sentence(&names(3)), "M1, M2 and M3");
        assert_eq!(names_sentence(&names(7)), "M1, M2, M3, M4, M5 and 2 more");
    }
}
