//! The MCPs page: the registry of upstream MCP servers, creating, editing
//! and deleting one, testing it, updating an npm one, and the OAuth
//! connection of the ones that sign in that way. (`mcps_controller.ts`)

use std::collections::HashSet;

use axum::Router;
use axum::extract::{OriginalUri, Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use http::header::ALLOW;
use http::{HeaderMap, Method, StatusCode, Uri};
use mymcps_builtin::{BuiltinMcpDefinition, BuiltinOauthConfig, BuiltinPasswordConfig};
use mymcps_core::models::{
    InstanceSetting, Mcp, McpAuthType, McpHealth, McpStatus, McpTransport, ProviderCredential,
    Tailnet,
};
use mymcps_core::redaction::{
    sanitize_diagnostic, sanitize_diagnostic_with, sanitize_mcp_diagnostic,
    sanitize_mcp_diagnostic_with,
};
use mymcps_core::secrets::{
    EnvironmentInput, decrypt_environment, environment_has_name, merge_environment,
};
use mymcps_core::{Core, Db};
use mymcps_net::parse_http_url;
use mymcps_upstream::Upstream;
use mymcps_upstream::validators::{OAUTH_CALLBACK_VALIDATOR, OAUTH_START_VALIDATOR};
use mymcps_vine::{FieldError, ValidationError};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::sqlite::SqliteExecutor;
use url::Url;

use crate::auth::{CurrentTeam, CurrentUser};
use crate::error::{AppError, is_fetch};
use crate::forms::refusal;
use crate::input::{Input, parse_query};
use crate::mcp_templates::{McpTemplate, builtin_template, find_template};
use crate::redirect::{redirect_back, redirect_to, with_query};
use crate::respond::{fragment, invalid_form, navigate, page};
use crate::routes::FeatureRoutes;
use crate::session::Session;
use crate::state::AppState;
use crate::validators::mcp::{
    CREATE_MCP_VALIDATOR, MCP_ACTION_ORIGIN_VALIDATOR, MCP_TOGGLE_VALIDATOR, McpListQuery,
    McpPayload, UPDATE_MCP_VALIDATOR,
};
use crate::validators::route_params::record_id;
use crate::views::mcps::{
    CreateDialog, CredentialChoice, Dialog, EDIT_DIALOG_ID, EditDialog, FormValues, McpForm,
    McpView, McpsPage, PublicApp, ROWS_PER_PAGE, TailnetChoice, create_fragment, edit_fragment,
    mcps_page,
};
use crate::views::shell::PageContext;

const MAX_NPM_ENV_TOTAL_BYTES: usize = 64 * 1024;

const MAX_BUILTIN_ALIASES: usize = 20;

/// Flashed for the page that follows: the MCP whose edit dialog reopens.
pub(crate) const EDITING_KEY: &str = "editingMcpId";

const NOT_FOUND: &str = "MCP not found";

/// Why a form that adds an npm MCP is refused while they are off.
const NPM_MCPS_OFF: &str =
    "npm MCPs are turned off on this instance. Choose HTTP, or ask a super admin to turn them on.";

pub fn routes() -> FeatureRoutes {
    FeatureRoutes {
        // Everyone in a team reads its registry. What changes it, or shows
        // the form of an MCP, is for its owners and administrators.
        signed_in: Router::new().route("/mcps/{id}", get(show)),
        admin: Router::new()
            .route("/mcps", post(store))
            .route("/mcps/new", get(new))
            .route("/mcps/oauth/callback", get(oauth_callback))
            .route("/mcps/{id}", put(update).delete(destroy))
            .route("/mcps/{id}/edit", get(edit))
            .route("/mcps/{id}/toggle", post(toggle))
            .route("/mcps/{id}/probe", post(probe))
            .route("/mcps/{id}/update", post(update_npm))
            .route("/mcps/{id}/oauth/start", get(oauth_start)),
        ..Default::default()
    }
}

/// Why a submitted form cannot be assigned to an MCP.
#[derive(Debug, thiserror::Error)]
pub enum AssignError {
    /// The form is refused. Nothing of it is saved.
    #[error(transparent)]
    Refused(#[from] ValidationError),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

fn http_credential_refusal() -> ValidationError {
    ValidationError::single(
        "httpCredentialId",
        "credential",
        "Choose an OAuth client saved for this team, or enter one",
    )
}

/// Save an assigned MCP, with its saved OAuth client as it is now.
pub(crate) async fn save_assigned(core: &Core, mcp: &mut Mcp) -> Result<(), AssignError> {
    if ProviderCredential::save_mcp(&core.db, &core.encryption, mcp).await? {
        Ok(())
    } else {
        Err(http_credential_refusal().into())
    }
}

fn npm_env_refusal(field: String, message: impl Into<String>) -> ValidationError {
    ValidationError::single(field, "npmEnvironment", message)
}

fn is_set(column: &Option<String>) -> bool {
    column.as_deref().is_some_and(|value| !value.is_empty())
}

fn filled(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}

/// The validator has checked the URL; this gives it its canonical form.
fn normalized_http_url(value: &str) -> Result<String, ValidationError> {
    parse_http_url(value, "MCP URL")
        .map(|url| url.to_string())
        .map_err(|error| ValidationError::single("httpUrl", "mcpEndpointUrl", error.to_string()))
}

/// `keeps_saved_values` is false when the MCP now runs another package: the
/// saved values were entered for the previous one and must be typed again.
fn assign_npm_environment(
    core: &Core,
    mcp: &mut Mcp,
    payload: &McpPayload,
    keeps_saved_values: bool,
) -> Result<(), ValidationError> {
    if payload.transport != McpTransport::Npm {
        mcp.npm_env = None;
        return Ok(());
    }

    let entries = payload.npm_env.clone().unwrap_or_default();
    let mut seen_names = HashSet::new();
    let saved_env = if keeps_saved_values {
        mcp.npm_env.clone()
    } else {
        None
    };

    for (index, entry) in entries.iter().enumerate() {
        if !seen_names.insert(entry.name.as_str()) {
            return Err(npm_env_refusal(
                format!("npmEnv.{index}.name"),
                "Environment variable names must be unique",
            ));
        }

        if entry.value.is_none() && !environment_has_name(saved_env.as_deref(), &entry.name) {
            return Err(npm_env_refusal(
                format!("npmEnv.{index}.value"),
                if environment_has_name(mcp.npm_env.as_deref(), &entry.name) {
                    "Enter this value again: saved values are not passed on to a different package"
                } else {
                    "A value is required for a new environment variable"
                },
            ));
        }
    }

    let inputs: Vec<EnvironmentInput> = entries
        .into_iter()
        .map(|entry| EnvironmentInput {
            name: entry.name,
            value: entry.value,
        })
        .collect();
    let next_value = merge_environment(&core.encryption, saved_env.as_deref(), &inputs);
    let environment = decrypt_environment(&core.encryption, next_value.as_deref())
        .map_err(|error| npm_env_refusal("npmEnv".into(), error.to_string()))?;

    let total_bytes: usize = environment
        .iter()
        .map(|(name, value)| name.len() + value.len())
        .sum();
    if total_bytes > MAX_NPM_ENV_TOTAL_BYTES {
        return Err(npm_env_refusal(
            "npmEnv".into(),
            "Environment variables must not exceed 64 KiB in total",
        ));
    }

    mcp.npm_env = next_value;
    Ok(())
}

fn apply_secrets(core: &Core, mcp: &mut Mcp, payload: &McpPayload) {
    if let Some(bearer) = filled(&payload.auth_bearer) {
        mcp.auth_bearer = core.encrypt_secret_keeping(mcp.auth_bearer.as_deref(), Some(bearer));
    }
    if let Some(value) = filled(&payload.auth_header_value) {
        mcp.auth_header_value =
            core.encrypt_secret_keeping(mcp.auth_header_value.as_deref(), Some(value));
    }
}

/// Every column of the sign-in that [`forget_oauth_connection`] empties.
const OAUTH_CONNECTION_COLUMNS: &[&str] = &[
    "oauth_authorize_url",
    "oauth_token_url",
    "oauth_scopes",
    "oauth_client_id",
    "oauth_client_secret",
    "oauth_access_token",
    "oauth_refresh_token",
    "oauth_token_expires_at",
    "oauth_issuer",
    "oauth_resource",
    "oauth_redirect_uri",
    "oauth_client_auth_method",
    "oauth_token_type",
    "oauth_required",
];

/// The secrets entered for one destination, which a move forgets.
const DESTINATION_SECRET_COLUMNS: &[&str] = &["auth_bearer", "auth_header_value"];

/// Forget the sign-in, and name a new one, so that an authorization started
/// before can no longer finish. The row is written with these columns
/// emptied whatever the edit read: tokens a code exchange saved since would
/// look unchanged to a comparison with an empty read, and stay.
fn forget_oauth_connection(mcp: &mut Mcp) {
    mcp.renew_oauth_generation();
    mcp.write_over(OAUTH_CONNECTION_COLUMNS);
    mcp.clear_oauth_connection();
}

/// Clear secrets that no longer apply to the selected auth type. `was_auto`:
/// the MCP signed in with OAuth until this edit, which is when its sign-in
/// is forgotten.
fn clear_unused_auth_secrets(mcp: &mut Mcp, was_auto: bool) {
    if mcp.auth_type != McpAuthType::Bearer {
        mcp.auth_bearer = None;
    }
    if mcp.auth_type != McpAuthType::Header {
        mcp.auth_header_name = None;
        mcp.auth_header_value = None;
    }
    if mcp.auth_type != McpAuthType::Auto {
        if was_auto {
            forget_oauth_connection(mcp);
            mcp.forget_oauth_support();
        } else {
            mcp.clear_oauth_connection();
        }
    }
}

/// Save the API application credentials of a built-in MCP. Tokens belong to
/// the application that issued them, so new credentials disconnect the account.
/// Returns what is wrong with them, and then saves nothing.
fn assign_oauth_application(
    core: &Core,
    mcp: &mut Mcp,
    payload: &McpPayload,
    name: &str,
    oauth: &BuiltinOauthConfig,
    credential: Option<&CredentialPick>,
) -> Vec<FieldError> {
    match credential {
        Some(CredentialPick::Saved(credential)) => {
            let secret = credential.secret(&core.encryption);
            let saved_secret = core.decrypt_secret(mcp.oauth_client_secret.as_deref());
            if mcp.oauth_client_id.as_deref() != Some(credential.client_id.as_str())
                || saved_secret != secret
            {
                forget_oauth_connection(mcp);
            }
            mcp.provider_credential_id = Some(credential.id);
            mcp.oauth_client_id = Some(credential.client_id.clone());
            mcp.oauth_client_secret =
                core.encrypt_secret_keeping(mcp.oauth_client_secret.as_deref(), secret.as_deref());
            return Vec::new();
        }
        Some(CredentialPick::Refused(failure)) => return vec![failure.clone()],
        // A new one: the client ID and secret below, which the caller saves
        // as a credential once everything else passed.
        Some(CredentialPick::New { .. }) | None => mcp.provider_credential_id = None,
    }
    let client_id = payload.client_id().unwrap_or_default().to_owned();
    let saved_secret = core.decrypt_secret(mcp.oauth_client_secret.as_deref());
    let client_secret = filled(&payload.oauth_client_secret)
        .map(str::to_string)
        .or_else(|| saved_secret.clone());

    // Report both fields at once: they are copied from the same provider page.
    let mut failures = Vec::new();
    if client_id.is_empty() {
        failures.push(FieldError::new(
            "oauthClientId",
            "required",
            format!("Enter the Client ID of your {name} API application"),
        ));
    } else if oauth
        .client_id_pattern
        .as_ref()
        .is_some_and(|pattern| !pattern.is_match(&client_id))
    {
        failures.push(FieldError::new(
            "oauthClientId",
            "regex",
            oauth
                .client_id_hint
                .map_or_else(|| format!("{name} Client ID is not valid"), str::to_string),
        ));
    }
    let Some(client_secret) = client_secret else {
        failures.push(FieldError::new(
            "oauthClientSecret",
            "required",
            format!("Enter the Client Secret of your {name} API application"),
        ));
        return failures;
    };
    if !failures.is_empty() {
        return failures;
    }

    if mcp.oauth_client_id.as_deref() != Some(client_id.as_str())
        || saved_secret.as_deref() != Some(client_secret.as_str())
    {
        forget_oauth_connection(mcp);
    }
    mcp.oauth_client_id = Some(client_id);
    mcp.oauth_client_secret =
        core.encrypt_secret_keeping(mcp.oauth_client_secret.as_deref(), Some(&client_secret));
    Vec::new()
}

/// Save the OAuth client and the scopes entered for an HTTP MCP, for a
/// provider that registers no client by itself. `before` is the row as it
/// was read, and `moved` says that this edit has forgotten its sign-in: what
/// the form then still shows of it is not a new choice.
///
/// Tokens belong to the client that got them, so another client disconnects
/// the account. A blank secret keeps the saved one for the same client only,
/// and never the one of a saved client of the team. `credential` is the one
/// the form chose: it is copied, and the fields of a client are ignored.
fn assign_http_oauth_client(
    core: &Core,
    mcp: &mut Mcp,
    payload: &McpPayload,
    credential: Option<&ProviderCredential>,
    before: &Mcp,
    moved: bool,
) {
    if mcp.transport != McpTransport::Http || mcp.auth_type != McpAuthType::Auto {
        if mcp.transport != McpTransport::Builtin {
            mcp.provider_credential_id = None;
        }
        return;
    }
    let typed_secret = filled(&payload.oauth_client_secret);
    // The form sends back the client it was linked to. Like one entered by
    // hand, it was chosen for the server it had then.
    let carried = moved
        && credential
            .is_some_and(|credential| Some(credential.id) == before.provider_credential_id);
    let credential = credential.filter(|_| !carried);
    // A form without these fields keeps the saved client of the team.
    let unlinks = before.provider_credential_id.is_some()
        && (moved || payload.http_credential_id.is_some() || payload.oauth_client_id.is_some());
    let entered = payload
        .oauth_client_id
        .as_ref()
        .filter(|_| !carried)
        .or(unlinks.then_some(&None));
    if let Some(credential) = credential {
        let secret = credential.secret(&core.encryption);
        let same_client = before.entered_oauth_client() == Some(credential.client_id.as_str())
            && core.decrypt_secret(before.oauth_client_secret.as_deref()) == secret;
        if !same_client && !moved {
            forget_oauth_connection(mcp);
        }
        mcp.provider_credential_id = Some(credential.id);
        mcp.oauth_client_id = Some(credential.client_id.clone());
        mcp.oauth_client_secret =
            core.encrypt_secret_keeping(mcp.oauth_client_secret.as_deref(), secret.as_deref());
        // Chosen: for the redirect URI there is now.
        mcp.oauth_redirect_uri = None;
    } else if let Some(client_id) = entered {
        if unlinks {
            mcp.provider_credential_id = None;
        }
        let client_id = client_id.as_deref();
        let shown = before.entered_oauth_client().filter(|_| !unlinks);
        match client_id {
            // The validator refuses a secret without a client.
            None => {
                if (shown.is_some() || unlinks) && !moved {
                    forget_oauth_connection(mcp);
                }
            }
            Some(_) if client_id == shown && typed_secret.is_none() => {}
            Some(client_id) => {
                let same_client = Some(client_id) == shown && !moved;
                let saved_secret = core.decrypt_secret(mcp.oauth_client_secret.as_deref());
                if !same_client || typed_secret != saved_secret.as_deref() {
                    if !moved {
                        forget_oauth_connection(mcp);
                    }
                    mcp.oauth_client_id = Some(client_id.to_owned());
                    mcp.oauth_client_secret = core.encrypt_secret(typed_secret);
                }
                // Entered again: for the redirect URI there is now.
                mcp.oauth_redirect_uri = None;
            }
        }
    }
    if let Some(scopes) = &payload.oauth_scopes
        && !(moved && *scopes == before.oauth_requested_scopes)
    {
        mcp.oauth_requested_scopes = scopes.clone();
    }
}

/// Save the account name and app password of a built-in MCP, what agents may
/// do with them, and which other addresses of the account they may act as. A
/// blank password keeps the saved one, which is never sent back to the browser.
/// Returns what is wrong with them, and then saves nothing.
fn assign_password_sign_in(
    core: &Core,
    mcp: &mut Mcp,
    payload: &McpPayload,
    name: &str,
    sign_in: &BuiltinPasswordConfig,
) -> Vec<FieldError> {
    let username = payload.builtin_username.clone().unwrap_or_default();
    let password = filled(&payload.builtin_password)
        .map(str::to_string)
        .or_else(|| core.decrypt_secret(mcp.builtin_password.as_deref()));

    let mut failures = Vec::new();
    if !sign_in.username_pattern.is_match(&username) {
        failures.push(FieldError::new(
            "builtinUsername",
            if username.is_empty() {
                "required"
            } else {
                "regex"
            },
            sign_in.username_hint,
        ));
    }
    if !password
        .as_deref()
        .is_some_and(|password| sign_in.password_pattern.is_match(password))
    {
        failures.push(FieldError::new(
            "builtinPassword",
            if password.is_some() {
                "regex"
            } else {
                "required"
            },
            sign_in.password_hint,
        ));
    }
    let requested = payload.builtin_permissions.clone().unwrap_or_default();
    let unknown = requested
        .iter()
        .find(|name| !sign_in.permissions.contains(&name.as_str()));
    if unknown.is_some() || requested.is_empty() {
        failures.push(match unknown {
            None => FieldError::new(
                "builtinPermissions",
                "required",
                "Allow at least one permission",
            ),
            Some(unknown) => FieldError::new(
                "builtinPermissions",
                "enum",
                format!("{name} has no \"{unknown}\" permission"),
            ),
        });
    }
    let mut seen = HashSet::from([username.to_lowercase()]);
    let aliases: Vec<String> = payload
        .builtin_aliases
        .clone()
        .unwrap_or_default()
        .into_iter()
        .filter(|alias| seen.insert(alias.to_lowercase()))
        .collect();
    if aliases.len() > MAX_BUILTIN_ALIASES
        || aliases
            .iter()
            .any(|alias| !sign_in.username_pattern.is_match(alias))
    {
        failures.push(FieldError::new(
            "builtinAliases",
            "regex",
            sign_in.alias_hint,
        ));
    }
    let Some(password) = password.filter(|_| failures.is_empty()) else {
        return failures;
    };

    mcp.builtin_username = Some(username);
    mcp.builtin_password =
        core.encrypt_secret_keeping(mcp.builtin_password.as_deref(), Some(&password));
    mcp.builtin_permissions = Some(
        sign_in
            .permissions
            .iter()
            .filter(|name| requested.iter().any(|requested| requested == *name))
            .copied()
            .collect::<Vec<_>>()
            .join(" "),
    );
    mcp.builtin_aliases = (!aliases.is_empty()).then(|| aliases.join(" "));
    Vec::new()
}

/// Save what a built-in MCP needs beyond its sign-in, such as the account it
/// acts through. Returns what is wrong, and then saves nothing.
fn assign_builtin_settings(
    core: &Core,
    mcp: &mut Mcp,
    payload: &McpPayload,
    definition: &BuiltinMcpDefinition,
) -> Vec<FieldError> {
    let mut failures = Vec::new();
    let mut entries = Vec::new();
    for field in definition.settings() {
        let entered = payload
            .builtin_settings
            .as_ref()
            .and_then(|settings| settings.get(field.key))
            .and_then(|value| value.as_deref())
            .map(mymcps_vine::js::trim)
            .unwrap_or_default();
        let value = match (entered.is_empty(), field.normalize) {
            (true, _) => String::new(),
            (false, Some(normalize)) => normalize(entered),
            (false, None) => entered.to_string(),
        };
        let name = format!("builtinSettings.{}", field.key);
        if value.is_empty() {
            if field.required {
                failures.push(FieldError::new(name, "required", field.hint.clone()));
            }
        } else if !field.pattern.is_match(&value) {
            failures.push(FieldError::new(name, "regex", field.hint.clone()));
        } else {
            entries.push(EnvironmentInput {
                name: field.key.to_string(),
                value: Some(value),
            });
        }
    }
    if !failures.is_empty() {
        return failures;
    }

    // Encrypted like the rest of what is entered in this dialog.
    mcp.builtin_settings = merge_environment(&core.encryption, None, &entries);
    Vec::new()
}

fn assign_builtin_credentials(
    upstream: &Upstream,
    mcp: &mut Mcp,
    payload: &McpPayload,
    credential: Option<&CredentialPick>,
) -> Result<(), ValidationError> {
    let core = upstream.core();
    let definition = if payload.transport == McpTransport::Builtin {
        upstream.builtin_mcp(payload.builtin_key.as_deref())
    } else {
        None
    };
    if definition.is_none_or(|definition| definition.password().is_none()) {
        mcp.builtin_username = None;
        mcp.builtin_password = None;
        mcp.builtin_permissions = None;
        mcp.builtin_aliases = None;
    }
    if payload.transport == McpTransport::Builtin
        && definition.is_none_or(|definition| definition.oauth().is_none())
    {
        mcp.provider_credential_id = None;
    }
    let Some(definition) = definition else {
        mcp.builtin_settings = None;
        return Ok(());
    };

    // Everything wrong is reported at once: it all comes from the same setup.
    let mut failures = match (definition.oauth(), definition.password()) {
        (Some(oauth), _) => {
            assign_oauth_application(core, mcp, payload, definition.name(), oauth, credential)
        }
        (None, Some(sign_in)) => {
            assign_password_sign_in(core, mcp, payload, definition.name(), sign_in)
        }
        (None, None) => Vec::new(),
    };
    failures.extend(assign_builtin_settings(core, mcp, payload, definition));
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ValidationError::new(failures))
    }
}

/// The OAuth client a built-in MCP whose provider shares its clients
/// ([`BuiltinOauthConfig::credential_provider`]) signs in with.
#[derive(Debug, Clone)]
pub enum CredentialPick {
    /// A credential of the team.
    Saved(ProviderCredential),
    /// The client ID and secret of the form, to save as a credential with
    /// this name once the form passed.
    New {
        provider: &'static str,
        name: String,
    },
    /// Why the choice is refused.
    Refused(FieldError),
}

/// What [`CredentialPick::New`] is called when the form names nothing: the
/// first of "Google Cloud", "Google Cloud 2"… the team does not use.
fn unused_credential_name(saved: &[ProviderCredential], base: &str) -> String {
    let taken = |name: &str| {
        saved
            .iter()
            .any(|saved| saved.name.eq_ignore_ascii_case(name))
    };
    (1..)
        .map(|index| match index {
            1 => base.to_owned(),
            index => format!("{base} {index}"),
        })
        .find(|name| !taken(name))
        .expect("a name is free")
}

/// Which credential the form chose, for a provider that shares its clients:
/// the one it names, the one of the team that holds the client ID it was
/// given, or a new one. A form that names none and gives no client keeps
/// the MCP's.
async fn pick_credential(
    core: &Core,
    mcp: &Mcp,
    payload: &McpPayload,
    provider: &'static str,
) -> Result<CredentialPick, sqlx::Error> {
    let db = &*core.db;
    let refused = |field: &str, message: &str| {
        CredentialPick::Refused(FieldError::new(field, "credential", message))
    };
    let chosen = payload.oauth_credential_id.as_deref();
    let in_team = |credential: Option<ProviderCredential>| {
        credential.filter(|credential| credential.provider == provider)
    };
    if let Some(id) = chosen.and_then(record_id) {
        return Ok(
            match in_team(ProviderCredential::find_in_team(db, mcp.team_id, id).await?) {
                Some(credential) => CredentialPick::Saved(credential),
                None => refused(
                    "oauthCredentialId",
                    "Choose an OAuth client saved for this team, or add one",
                ),
            },
        );
    }
    let client_id = payload.client_id();
    if chosen.is_none()
        && client_id.is_none()
        && let Some(id) = mcp.provider_credential_id
        && let Some(credential) =
            in_team(ProviderCredential::find_in_team(db, mcp.team_id, id).await?)
    {
        return Ok(CredentialPick::Saved(credential));
    }
    if let Some(client_id) = client_id
        && let Some(credential) =
            ProviderCredential::find_by_client_id(db, mcp.team_id, provider, client_id).await?
    {
        // The secret of a shared client is changed on the Credentials page,
        // where every MCP that uses it is told.
        return Ok(match filled(&payload.oauth_client_secret) {
            Some(secret) if credential.secret(&core.encryption).as_deref() != Some(secret) => {
                refused(
                    "oauthClientSecret",
                    &format!(
                        "This Client ID is already saved as \"{}\" with another Client Secret. Choose it, or change its secret on the Credentials page",
                        credential.name
                    ),
                )
            }
            _ => CredentialPick::Saved(credential),
        });
    }
    let saved = ProviderCredential::of_team(db, mcp.team_id, None).await?;
    let name = match filled(&payload.credential_name) {
        Some(name)
            if saved
                .iter()
                .any(|saved| saved.name.eq_ignore_ascii_case(name)) =>
        {
            return Ok(refused(
                "credentialName",
                "This team already has a credential with this name",
            ));
        }
        Some(name) => name.to_owned(),
        None => unused_credential_name(&saved, credential_base_name(provider)),
    };
    Ok(CredentialPick::New { provider, name })
}

/// What a credential of a provider is called by default.
pub fn credential_base_name(provider: &str) -> &'static str {
    match provider {
        "google" => "Google Cloud",
        _ => "OAuth client",
    }
}

/// Save the client the form entered as a credential of the team, and point
/// the MCP to it. A credential with the same client ID or name saved
/// meanwhile refuses the form.
async fn save_new_credential(
    core: &Core,
    mcp: &mut Mcp,
    provider: &str,
    name: &str,
) -> Result<(), AssignError> {
    let mut credential = ProviderCredential {
        team_id: mcp.team_id,
        provider: provider.to_owned(),
        name: name.to_owned(),
        client_id: mcp.oauth_client_id.clone().unwrap_or_default(),
        client_secret: mcp.oauth_client_secret.clone().unwrap_or_default(),
        created_by: mcp.created_by,
        ..Default::default()
    };
    match credential.insert(&*core.db).await {
        Ok(()) => {
            mcp.provider_credential_id = Some(credential.id);
            Ok(())
        }
        Err(error)
            if error
                .as_database_error()
                .is_some_and(|error| error.is_unique_violation()) =>
        {
            Err(ValidationError::single(
                "oauthClientId",
                "credential",
                "This OAuth client was just saved for this team: choose it",
            )
            .into())
        }
        Err(error) => Err(error.into()),
    }
}

/// Strava reports the granted scopes as `scope=read,activity:read_all`, and
/// the query parser splits comma-separated values into an array. The value is
/// only a hint that is sanitized before use, so it is read outside the
/// validator and can never fail the callback.
fn granted_scope_from_callback(value: Option<&Value>) -> Option<String> {
    let scopes: Vec<&str> = match value {
        Some(Value::Array(values)) => values.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(scope)) => vec![scope.as_str()],
        _ => Vec::new(),
    };
    (!scopes.is_empty()).then(|| scopes.join(" "))
}

fn http_origin(http_url: Option<&str>) -> Option<String> {
    let http_url = http_url.filter(|url| !url.is_empty())?;
    Url::parse(http_url)
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

/// A slug for `name` that no other MCP of the team has. Another team may
/// have the same one: an access token only ever reaches the MCPs of its own.
async fn unique_slug<'e, E>(
    db: E,
    team_id: i64,
    name: &str,
    exclude_id: Option<i64>,
) -> Result<String, sqlx::Error>
where
    E: SqliteExecutor<'e> + Copy,
{
    let base = Mcp::slugify(name);
    let mut candidate = base.clone();
    let mut suffix = 2;
    loop {
        let existing: Option<i64> = match exclude_id.filter(|id| *id != 0) {
            Some(exclude_id) => {
                sqlx::query_scalar(
                    "select `id` from `mcps` where `team_id` = ? and `slug` = ? and not `id` = ? limit 1",
                )
                .bind(team_id)
                .bind(&candidate)
                .bind(exclude_id)
                .fetch_optional(db)
                .await?
            }
            None => {
                sqlx::query_scalar("select `id` from `mcps` where `team_id` = ? and `slug` = ? limit 1")
                    .bind(team_id)
                    .bind(&candidate)
                    .fetch_optional(db)
                    .await?
            }
        };
        if existing.is_none() {
            return Ok(candidate);
        }
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
}

/// Assign what a validated form holds to the row of an MCP, new or saved.
/// Nothing is written to the database: the caller saves the row, or drops
/// it when the form is refused. (`assignMcpFromPayload`)
pub async fn assign_mcp_from_payload(
    upstream: &Upstream,
    mcp: &mut Mcp,
    payload: &McpPayload,
    exclude_id: Option<i64>,
) -> Result<(), AssignError> {
    let core = upstream.core();
    // What it connected to and with before this edit.
    let before = mcp.probe_basis();
    let saved = mcp.clone();
    let transport = payload.transport;
    // While npm MCPs are off, none is added: neither a new one nor one that
    // was something else. One that exists can still be changed.
    let becomes_npm = transport == McpTransport::Npm
        && (!mcp.is_persisted() || mcp.transport != McpTransport::Npm);
    if becomes_npm && !InstanceSetting::npm_enabled(&*core.db).await? {
        return Err(ValidationError::single("transport", "npmDisabled", NPM_MCPS_OFF).into());
    }
    let next_http_url = match transport {
        McpTransport::Http => Some(normalized_http_url(
            payload.http_url.as_deref().unwrap_or_default(),
        )?),
        _ => None,
    };
    let next_builtin_key = payload
        .builtin_key
        .clone()
        .filter(|_| transport == McpTransport::Builtin);
    let next_npm_package = payload
        .npm_package
        .clone()
        .filter(|_| transport == McpTransport::Npm);
    // Only an HTTP MCP is reached over a network, and a tailnet is only
    // ever one of the team's, whatever id the form names.
    let next_tailnet_id = match (transport, payload.tailnet_id) {
        (McpTransport::Http, Some(id)) => {
            match Tailnet::find_in_team(&*core.db, mcp.team_id, id).await? {
                Some(tailnet) => Some(tailnet.id),
                None => {
                    return Err(ValidationError::single(
                        "tailnetId",
                        "tailnet",
                        "Choose a tailnet of this team, or the internet",
                    )
                    .into());
                }
            }
        }
        _ => None,
    };

    let http_credential = match payload.http_credential_id.flatten() {
        Some(id) if transport == McpTransport::Http && payload.auth_type == McpAuthType::Auto => {
            match ProviderCredential::find_in_team(&*core.db, mcp.team_id, id).await? {
                Some(credential) => Some(credential),
                None => {
                    return Err(http_credential_refusal().into());
                }
            }
        }
        _ => None,
    };

    // A row that was never saved has no transport yet.
    let transport_changed = !mcp.is_persisted() || mcp.transport != transport;
    // The network is part of where a request goes: the same URL names another
    // machine on another network, which is not the one that was signed in to
    // or given a secret.
    let network_changed = mcp.tailnet_id != next_tailnet_id;
    let oauth_server_changed = transport_changed
        || network_changed
        || mcp.http_url != next_http_url
        || mcp.builtin_key != next_builtin_key;
    if transport_changed {
        mcp.provider_credential_id = None;
    }
    if oauth_server_changed {
        forget_oauth_connection(mcp);
        mcp.forget_oauth_support();
    }

    // Saved secrets are write-only and were entered for one destination. They
    // must not follow the MCP to another origin, network or package, where the
    // probe after saving would hand them over. A new path or version keeps them.
    let credential_target_changed = transport_changed
        || network_changed
        || http_origin(mcp.http_url.as_deref()) != http_origin(next_http_url.as_deref())
        || mcp.npm_package != next_npm_package;
    if credential_target_changed {
        mcp.write_over(DESTINATION_SECRET_COLUMNS);
        mcp.auth_bearer = None;
        mcp.auth_header_value = None;
    }

    mcp.tailnet_id = next_tailnet_id;
    mcp.name = payload.name.clone();
    mcp.slug = unique_slug(&*core.db, mcp.team_id, &payload.name, exclude_id).await?;
    mcp.description = payload
        .description
        .clone()
        .filter(|description| !description.is_empty());
    mcp.transport = transport;
    mcp.http_url = next_http_url;
    mcp.builtin_key = next_builtin_key;
    mcp.builtin_write_enabled =
        transport == McpTransport::Builtin && payload.builtin_write_enabled.unwrap_or(false);
    mcp.npm_package = next_npm_package;
    mcp.npm_version = payload
        .npm_version
        .clone()
        .filter(|version| transport == McpTransport::Npm && !version.is_empty());
    mcp.set_npm_args_list(&match transport {
        McpTransport::Npm => payload.npm_args.clone().unwrap_or_default(),
        _ => Vec::new(),
    });
    assign_npm_environment(core, mcp, payload, !credential_target_changed)?;
    // A built-in MCP has no timeout to set: each request to its provider has its own.
    mcp.tool_timeout_seconds = payload
        .tool_timeout_seconds
        .filter(|_| transport != McpTransport::Builtin);
    let was_auto = mcp.auth_type == McpAuthType::Auto;
    // Built-in MCPs sign in the one way their provider supports.
    mcp.auth_type = match transport {
        McpTransport::Builtin => McpAuthType::Auto,
        _ => payload.auth_type,
    };
    mcp.auth_header_name = payload
        .auth_header_name
        .clone()
        .filter(|_| mcp.auth_type == McpAuthType::Header);
    mcp.enabled = payload.enabled.unwrap_or(false);
    clear_unused_auth_secrets(mcp, was_auto);
    apply_secrets(core, mcp, payload);
    assign_http_oauth_client(
        core,
        mcp,
        payload,
        http_credential.as_ref(),
        &saved,
        oauth_server_changed,
    );
    let credential_provider = match transport {
        McpTransport::Builtin => upstream
            .builtin_mcp(payload.builtin_key.as_deref())
            .and_then(|definition| definition.oauth())
            .and_then(|oauth| oauth.credential_provider),
        _ => None,
    };
    let credential = match credential_provider {
        Some(provider) => Some(pick_credential(core, mcp, payload, provider).await?),
        None => None,
    };
    assign_builtin_credentials(upstream, mcp, payload, credential.as_ref())?;
    if let Some(CredentialPick::New { provider, name }) = &credential {
        save_new_credential(core, mcp, provider, name).await?;
    }
    // What was known of it was found with what it connected to and with
    // before: it holds no longer. A new name or a switch keeps it.
    if mcp.probe_basis() != before {
        mcp.mark_untested();
    }
    Ok(())
}

/// Whether saving left something for the admin to do in the dialog: connect an
/// account, or correct a sign-in the provider just rejected.
fn needs_attention(upstream: &Upstream, mcp: &Mcp) -> bool {
    let health = mcp.health();
    health.awaits_sign_in()
        || (health.is_failing()
            && upstream
                .builtin_mcp(mcp.builtin_key.as_deref())
                .is_some_and(|definition| definition.password().is_some()))
}

/// Files left in a sandbox are not worth failing a save or a delete over; a
/// leftover directory is reported for the operator to remove.
pub(crate) async fn discard_sandbox(upstream: &Upstream, mcp_id: i64) {
    if let Err(error) = upstream.remove_mcp_sandbox(mcp_id).await {
        tracing::warn!(
            mcp_id,
            error = %sanitize_diagnostic(&error.to_string()),
            "Could not delete the sandbox directory of an npm MCP"
        );
    }
}

/// Files agents uploaded for a built-in MCP expire by themselves, so neither are these.
pub(crate) async fn discard_uploads(upstream: &Upstream, mcp_id: i64) {
    if let Err(error) = upstream.builtin_env().uploads.remove_all(mcp_id).await {
        tracing::warn!(
            mcp_id,
            error = %sanitize_diagnostic(&error.to_string()),
            "Could not delete the uploaded files of a built-in MCP"
        );
    }
}

/// The MCP a route names, or `None` when its `{id}` is not an id, matches
/// none, or names the MCP of another team: all three get the same answer.
pub(crate) async fn find_mcp(
    state: &AppState,
    team: &CurrentTeam,
    id: &str,
) -> Result<Option<Mcp>, sqlx::Error> {
    let mcp = match record_id(id) {
        Some(id) => Mcp::find(&*state.core.db, id).await?,
        None => None,
    };
    Ok(mcp.filter(|mcp| mcp.team_id == team.id()))
}

/// The tailnets of a team, for the Network field of the form and for the
/// list to name the one an MCP goes through.
async fn tailnet_choices(db: &Db, team_id: i64) -> Result<Vec<TailnetChoice>, sqlx::Error> {
    Ok(Tailnet::of_team(&**db, team_id)
        .await?
        .into_iter()
        .map(|tailnet| TailnetChoice {
            id: tailnet.id,
            name: tailnet.name,
        })
        .collect())
}

/// The saved OAuth clients of a team, for the built-in MCPs whose provider
/// shares them and for HTTP MCPs.
async fn credential_choices(db: &Db, team_id: i64) -> Result<Vec<CredentialChoice>, sqlx::Error> {
    Ok(ProviderCredential::of_team(&**db, team_id, None)
        .await?
        .into_iter()
        .map(|credential| CredentialChoice {
            id: credential.id,
            name: credential.name,
            client_id: credential.client_id,
            provider: credential.provider,
        })
        .collect())
}

/// The registry, where every request of this page ends, with the query
/// string of the request being answered as the Node app's redirects carried it.
fn registry(uri: &Uri) -> String {
    with_query("/mcps", uri.query())
}

fn not_found(session: &Session, headers: &HeaderMap, uri: &Uri) -> Response {
    session.flash("error", NOT_FOUND);
    navigate(headers, &registry(uri))
}

/// Whether the page script asks for the content of one of the page's
/// dialogs, to put it in place itself.
fn wants_fragment(headers: &HeaderMap, dialog_id: &str) -> bool {
    is_fetch(headers)
        && headers
            .get("x-fragment")
            .and_then(|value| value.to_str().ok())
            == Some(dialog_id)
}

/// The rows of the environment editor as a list, whatever index the page
/// script gave them. A form names them `npmEnv[7][name]`, and the body
/// parser only reads small indexes as a list: a row added after others were
/// removed would otherwise turn the whole editor into something else.
fn list_environment_rows(input: &mut Map<String, Value>) {
    let Some(Value::Object(rows)) = input.get("npmEnv") else {
        return;
    };
    let mut indexed: Vec<(u32, Value)> = Vec::with_capacity(rows.len());
    for (key, row) in rows {
        match key.parse::<u32>() {
            Ok(index) if index.to_string() == *key => indexed.push((index, row.clone())),
            _ => return,
        }
    }
    indexed.sort_by_key(|(index, _)| *index);
    let rows = indexed.into_iter().map(|(_, row)| row).collect();
    input.insert("npmEnv".to_string(), Value::Array(rows));
}

/// What the page behind a dialog opens on.
enum Open {
    Gallery,
    Create(Option<&'static McpTemplate>),
    Edit(i64),
}

fn keeps(query: &McpListQuery, mcp: &McpView) -> bool {
    query.q.as_deref().is_none_or(|search| mcp.matches(search))
        && query.status.is_none_or(|status| mcp.status == status)
        && query
            .transport
            .is_none_or(|transport| mcp.transport == transport)
        && query
            .auth
            .as_deref()
            .is_none_or(|auth| mcp.auth_label() == auth)
}

/// Every MCP of a team as the pages show it, by name, and whether npm MCPs
/// run on this instance.
#[derive(Debug, Clone)]
pub struct Registry {
    pub mcps: Vec<McpView>,
    pub npm_enabled: bool,
}

impl Registry {
    pub async fn read(state: &AppState, team_id: i64) -> Result<Self, AppError> {
        let mcps: Vec<Mcp> = sqlx::query_as(
            "select * from `mcps` where `team_id` = ? order by `name` asc, `id` asc",
        )
        .bind(team_id)
        .fetch_all(&*state.core.db)
        .await?;
        let tool_counts = state.known_tool_counts();
        let tailnets = tailnet_choices(&state.core.db, team_id).await?;
        Ok(Self {
            mcps: mcps
                .iter()
                .map(|mcp| {
                    McpView::of(&state.upstream, mcp, tool_counts.get(&mcp.id).copied())
                        .through(&tailnets)
                })
                .collect(),
            npm_enabled: InstanceSetting::npm_enabled(&*state.core.db).await?,
        })
    }

    /// The MCPs the search and the filters keep.
    pub fn matching(&self, query: &McpListQuery) -> Vec<&McpView> {
        self.mcps.iter().filter(|mcp| keeps(query, mcp)).collect()
    }

    /// How many of the team's MCPs run an npm package.
    pub fn npm_registered(&self) -> usize {
        self.mcps
            .iter()
            .filter(|mcp| mcp.transport == McpTransport::Npm)
            .count()
    }
}

/// The page of the registry, with one of its dialogs open or none.
async fn registry_page(
    state: &AppState,
    context: &PageContext,
    mut query: McpListQuery,
    open: Open,
) -> Result<Response, AppError> {
    let Some(team) = &context.team else {
        return Err(AppError::Unauthorized);
    };
    let mcps: Vec<Mcp> =
        sqlx::query_as("select * from `mcps` where `team_id` = ? order by `name` asc, `id` asc")
            .bind(team.team.id)
            .fetch_all(&*state.core.db)
            .await?;
    let tool_counts = state.known_tool_counts();
    let tailnets = tailnet_choices(&state.core.db, team.team.id).await?;
    let credentials = credential_choices(&state.core.db, team.team.id).await?;
    let npm_enabled = InstanceSetting::npm_enabled(&*state.core.db).await?;
    let views: Vec<McpView> = mcps
        .iter()
        .map(|mcp| {
            McpView::of(&state.upstream, mcp, tool_counts.get(&mcp.id).copied()).through(&tailnets)
        })
        .collect();

    let matching: Vec<&McpView> = views.iter().filter(|mcp| keeps(&query, mcp)).collect();
    let pages = matching.len().div_ceil(ROWS_PER_PAGE).max(1);
    let current = (query.page.unwrap_or(1).max(1) as usize).min(pages);
    query.page = u32::try_from(current).ok();
    let rows: Vec<McpView> = matching
        .iter()
        .skip((current - 1) * ROWS_PER_PAGE)
        .take(ROWS_PER_PAGE)
        .map(|mcp| (*mcp).clone())
        .collect();
    let matching_enabled = matching.iter().filter(|mcp| mcp.enabled).count();

    let public_app = PublicApp::of(&state.core.config);
    let render = |dialog: Dialog| {
        page(mcps_page(
            context,
            &McpsPage {
                query: &query,
                rows: &rows,
                matching: matching.len(),
                matching_enabled,
                registered: views.len(),
                npm_enabled,
                npm_registered: mcps
                    .iter()
                    .filter(|mcp| mcp.transport == McpTransport::Npm)
                    .count(),
                dialog,
            },
        ))
    };
    Ok(match open {
        Open::Gallery => render(Dialog::Gallery),
        Open::Create(template) => {
            let form = McpForm::new(template.map(FormValues::from_template).unwrap_or_default())
                .with_tailnets(tailnets.clone())
                .with_credentials(credentials.clone())
                .with_npm_off(!npm_enabled);
            render(Dialog::Create(&CreateDialog {
                template,
                form: &form,
                public_app: public_app.as_ref(),
                query: &query,
            }))
        }
        Open::Edit(id) => match views.iter().find(|mcp| mcp.id == id) {
            Some(mcp) => {
                let form = McpForm::new(FormValues::from_mcp(mcp))
                    .with_tailnets(tailnets.clone())
                    .with_credentials(credentials.clone())
                    .with_npm_off(!npm_enabled);
                render(Dialog::Edit(&EditDialog {
                    mcp,
                    form: &form,
                    public_app: public_app.as_ref(),
                }))
            }
            None => render(Dialog::None),
        },
    })
}

/// `GET /mcps/new`: the registry with the gallery open, or with the create
/// form of `?template=` (`custom` for a blank one).
pub async fn new(
    State(state): State<AppState>,
    context: PageContext,
    Input(input): Input,
) -> Result<Response, AppError> {
    let query = McpListQuery::read(&input);
    let open = match query.template.as_deref() {
        Some("custom") => Open::Create(None),
        Some(id) => match find_template(id) {
            Some(template)
                if !template.is_npm() || InstanceSetting::npm_enabled(&*state.core.db).await? =>
            {
                Open::Create(Some(template))
            }
            _ => Open::Gallery,
        },
        None => Open::Gallery,
    };
    registry_page(&state, &context, query, open).await
}

/// `GET /mcps/{id}/edit`: the registry with the edit dialog of an MCP open.
/// The page script asks for the content of the dialog alone.
pub async fn edit(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(input): Input,
) -> Result<Response, AppError> {
    let team = context.current_team()?;
    let Some(mcp) = find_mcp(&state, &team, &id).await? else {
        return Ok(not_found(&session, &headers, &uri));
    };
    if !wants_fragment(&headers, EDIT_DIALOG_ID) {
        return registry_page(
            &state,
            &context,
            McpListQuery::read(&input),
            Open::Edit(mcp.id),
        )
        .await;
    }

    let tool_count = state.known_tool_counts().get(&mcp.id).copied();
    let tailnets = tailnet_choices(&state.core.db, team.id()).await?;
    let credentials = credential_choices(&state.core.db, team.id()).await?;
    let view = McpView::of(&state.upstream, &mcp, tool_count).through(&tailnets);
    let npm_enabled = InstanceSetting::npm_enabled(&*state.core.db).await?;
    let form = McpForm::new(FormValues::from_mcp(&view))
        .with_tailnets(tailnets)
        .with_credentials(credentials)
        .with_npm_off(!npm_enabled);
    Ok(fragment(
        StatusCode::OK,
        edit_fragment(
            &context,
            &EditDialog {
                mcp: &view,
                form: &form,
                public_app: PublicApp::of(&state.core.config).as_ref(),
            },
        ),
    ))
}

/// `GET /mcps/{id}`
pub async fn show(
    State(state): State<AppState>,
    session: Session,
    team: CurrentTeam,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    match find_mcp(&state, &team, &id).await? {
        Some(mcp) => session.flash(EDITING_KEY, mcp.id),
        None => session.flash("error", NOT_FOUND),
    }
    Ok(redirect_to(&registry(&uri)))
}

/// A refused create form: the page script gets the dialog again with what
/// is wrong, a plain post goes back with the first error.
fn refused_create(
    state: &AppState,
    context: &PageContext,
    session: &Session,
    headers: &HeaderMap,
    input: &Map<String, Value>,
    form: McpForm,
) -> Response {
    // The form says which template it started from. A built-in MCP has one
    // of its own whatever the form says.
    let template = match form.values.transport {
        McpTransport::Builtin => builtin_template(&form.values.builtin_key),
        _ => input
            .get("template")
            .and_then(Value::as_str)
            .and_then(find_template),
    };
    let dialog = create_fragment(
        context,
        &CreateDialog {
            template,
            form: &form,
            public_app: PublicApp::of(&state.core.config).as_ref(),
            query: &McpListQuery::default(),
        },
    );
    invalid_form(
        headers,
        session,
        dialog,
        form.first_error().unwrap_or_default(),
        "/mcps",
    )
}

/// `POST /mcps`
pub async fn store(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    CurrentUser(user): CurrentUser,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Input(mut input): Input,
) -> Result<Response, AppError> {
    let team = context.current_team()?;
    let tailnets = tailnet_choices(&state.core.db, team.id()).await?;
    let credentials = credential_choices(&state.core.db, team.id()).await?;
    let npm_enabled = InstanceSetting::npm_enabled(&*state.core.db).await?;
    list_environment_rows(&mut input);
    let refused_form = |error: &ValidationError| {
        McpForm::refused(FormValues::from_input(&input), error)
            .with_tailnets(tailnets.clone())
            .with_credentials(credentials.clone())
            .with_npm_off(!npm_enabled)
    };
    let payload: McpPayload = match CREATE_MCP_VALIDATOR.validate_as(&Value::Object(input.clone()))
    {
        Ok(payload) => payload,
        Err(error) => {
            let error = refusal(error)?;
            return Ok(refused_create(
                &state,
                &context,
                &session,
                &headers,
                &input,
                refused_form(&error),
            ));
        }
    };

    let mut mcp = Mcp {
        status: McpStatus::Draft,
        created_by: user.id,
        team_id: team.id(),
        ..Default::default()
    };
    let mut assigned = assign_mcp_from_payload(&state.upstream, &mut mcp, &payload, None).await;
    if assigned.is_ok() {
        assigned = save_assigned(&state.core, &mut mcp).await;
    }
    match assigned {
        Ok(()) => {}
        Err(AssignError::Refused(error)) => {
            return Ok(refused_create(
                &state,
                &context,
                &session,
                &headers,
                &input,
                refused_form(&error),
            ));
        }
        Err(AssignError::Database(error)) => return Err(error.into()),
    }

    state
        .upstream
        .test_and_update_status(&mut mcp)
        .await
        .map_err(AppError::internal)?;
    // A new MCP that can be connected opens on it, like one that has to be.
    if needs_attention(&state.upstream, &mcp) || mcp.offers_oauth_sign_in() {
        session.flash(EDITING_KEY, mcp.id);
    }
    session.flash("success", "MCP created");
    Ok(navigate(&headers, &registry(&uri)))
}

/// A refused edit form, answered like a refused create form. The dialog is
/// drawn from the row as it is saved: nothing of the refused form was.
fn refused_update(
    state: &AppState,
    context: &PageContext,
    session: &Session,
    headers: &HeaderMap,
    mcp: &Mcp,
    form: McpForm,
) -> Response {
    let tool_count = state.known_tool_counts().get(&mcp.id).copied();
    let view = McpView::of(&state.upstream, mcp, tool_count).through(&form.tailnets);
    let dialog = edit_fragment(
        context,
        &EditDialog {
            mcp: &view,
            form: &form,
            public_app: PublicApp::of(&state.core.config).as_ref(),
        },
    );
    invalid_form(
        headers,
        session,
        dialog,
        form.first_error().unwrap_or_default(),
        "/mcps",
    )
}

/// `PUT /mcps/{id}`
pub async fn update(
    State(state): State<AppState>,
    context: PageContext,
    session: Session,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(mut input): Input,
) -> Result<Response, AppError> {
    let team = context.current_team()?;
    let Some(saved) = find_mcp(&state, &team, &id).await? else {
        return Ok(not_found(&session, &headers, &uri));
    };

    let tailnets = tailnet_choices(&state.core.db, team.id()).await?;

    let credentials = credential_choices(&state.core.db, team.id()).await?;
    let npm_enabled = InstanceSetting::npm_enabled(&*state.core.db).await?;
    list_environment_rows(&mut input);
    let payload: McpPayload = match UPDATE_MCP_VALIDATOR.validate_as(&Value::Object(input.clone()))
    {
        Ok(payload) => payload,
        Err(error) => {
            let error = refusal(error)?;
            let form = McpForm::refused(FormValues::from_input(&input), &error)
                .with_tailnets(tailnets)
                .with_credentials(credentials)
                .with_npm_off(!npm_enabled);
            return Ok(refused_update(
                &state, &context, &session, &headers, &saved, form,
            ));
        }
    };
    let previous_npm_package = saved
        .npm_package
        .clone()
        .filter(|package| saved.transport == McpTransport::Npm && !package.is_empty());
    let mut mcp = saved.clone();
    let mut assigned =
        assign_mcp_from_payload(&state.upstream, &mut mcp, &payload, Some(saved.id)).await;
    if assigned.is_ok() {
        assigned = save_assigned(&state.core, &mut mcp).await;
    }
    match assigned {
        Ok(()) => {}
        Err(AssignError::Refused(error)) => {
            let form = McpForm::refused(FormValues::from_input(&input), &error)
                .with_tailnets(tailnets)
                .with_credentials(credentials)
                .with_npm_off(!npm_enabled);
            return Ok(refused_update(
                &state, &context, &session, &headers, &saved, form,
            ));
        }
        Err(AssignError::Database(error)) => return Err(error.into()),
    }
    let entered_oauth_client_changed = mcp.entered_oauth_client() != saved.entered_oauth_client()
        || (mcp.entered_oauth_client().is_some()
            && (mcp.oauth_client_secret != saved.oauth_client_secret
                || mcp.provider_credential_id != saved.provider_credential_id));
    // Another package must not start in what the previous one left behind.
    if previous_npm_package.is_some() && previous_npm_package != mcp.npm_package {
        discard_sandbox(&state.upstream, mcp.id).await;
    }

    state
        .upstream
        .test_and_update_status(&mut mcp)
        .await
        .map_err(AppError::internal)?;
    // Entering its OAuth client is the step before Connect.
    if needs_attention(&state.upstream, &mcp)
        || (mcp.offers_oauth_sign_in() && entered_oauth_client_changed)
    {
        session.flash(EDITING_KEY, mcp.id);
    }
    session.flash("success", "MCP updated");
    Ok(navigate(&headers, &registry(&uri)))
}

/// `DELETE /mcps/{id}`
pub async fn destroy(
    State(state): State<AppState>,
    session: Session,
    team: CurrentTeam,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    let Some(mcp) = find_mcp(&state, &team, &id).await? else {
        return Ok(not_found(&session, &headers, &uri));
    };
    mcp.delete(&*state.core.db).await?;
    discard_sandbox(&state.upstream, mcp.id).await;
    discard_uploads(&state.upstream, mcp.id).await;
    state.upstream.forget_tool_count(mcp.id);
    session.flash("success", "MCP deleted");
    Ok(navigate(&headers, &registry(&uri)))
}

/// `POST /mcps/{id}/toggle`: the switch of a row. The Node app only changed
/// this from the edit form.
pub async fn toggle(
    State(state): State<AppState>,
    session: Session,
    team: CurrentTeam,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(input): Input,
) -> Result<Response, AppError> {
    let Some(mut mcp) = find_mcp(&state, &team, &id).await? else {
        return Ok(not_found(&session, &headers, &uri));
    };
    let asked = MCP_TOGGLE_VALIDATOR
        .validate(&Value::Object(input))
        .ok()
        .and_then(|toggle| toggle.get("enabled").and_then(Value::as_bool));
    let db = &*state.core.db;
    let written = match asked {
        Some(enabled) => {
            mcp.enabled = enabled;
            mcp.save(db).await?;
            true
        }
        // A switch that says nothing flips what was read, and only that:
        // two flips sent at once must not both land, and undo each other.
        None => {
            let read = mcp.enabled;
            mcp.enabled = !read;
            mcp.save_if(db, |query| {
                query.push(" and `enabled` = ");
                query.push_bind(read);
            })
            .await?
        }
    };
    if !written {
        // Switched meanwhile, or deleted: report what it is now.
        match Mcp::find(db, mcp.id).await? {
            Some(current) => mcp = current,
            None => return Ok(not_found(&session, &headers, &uri)),
        }
    }
    session.flash(
        "success",
        if mcp.enabled {
            "MCP enabled"
        } else {
            "MCP disabled"
        },
    );
    Ok(back_to_list(&headers, &uri))
}

/// Back to the list as the person left it, for what a row of it asked.
fn back_to_list(headers: &HeaderMap, uri: &Uri) -> Response {
    if is_fetch(headers) {
        navigate(headers, &registry(uri))
    } else {
        redirect_back(headers, &registry(uri))
    }
}

/// Whether a row of the list sent the request, and not the edit dialog.
fn from_list(input: &Map<String, Value>) -> bool {
    MCP_ACTION_ORIGIN_VALIDATOR
        .validate(&Value::Object(input.clone()))
        .ok()
        .is_some_and(|origin| origin.get("from").and_then(Value::as_str) == Some("list"))
}

/// Answer a request that tested or updated an MCP. The edit dialog, where
/// the Node app had these actions, opens again on the result. A row of the
/// list reads the result in the list.
fn tested(
    session: &Session,
    headers: &HeaderMap,
    uri: &Uri,
    input: &Map<String, Value>,
    mcp: &Mcp,
) -> Response {
    if from_list(input) {
        return back_to_list(headers, uri);
    }
    session.flash(EDITING_KEY, mcp.id);
    navigate(headers, &registry(uri))
}

/// `POST /mcps/{id}/probe`
pub async fn probe(
    State(state): State<AppState>,
    session: Session,
    team: CurrentTeam,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(input): Input,
) -> Result<Response, AppError> {
    let Some(mut mcp) = find_mcp(&state, &team, &id).await? else {
        return Ok(not_found(&session, &headers, &uri));
    };
    state
        .upstream
        .test_and_update_status(&mut mcp)
        .await
        .map_err(AppError::internal)?;
    if mcp.status == McpStatus::Ready {
        session.flash(
            "success",
            if mcp.offers_oauth_sign_in() {
                "Connection OK. Connect an account if tools are refused."
            } else {
                "Connection OK"
            },
        );
    } else {
        session.flash(
            "error",
            filled(&mcp.last_error).unwrap_or("Connection failed"),
        );
    }
    Ok(tested(&session, &headers, &uri, &input, &mcp))
}

/// `POST /mcps/{id}/update`
pub async fn update_npm(
    State(state): State<AppState>,
    session: Session,
    team: CurrentTeam,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
    Input(input): Input,
) -> Result<Response, AppError> {
    let Some(mut mcp) = find_mcp(&state, &team, &id).await? else {
        return Ok(not_found(&session, &headers, &uri));
    };

    match state.upstream.update_mcp_to_latest(&mut mcp).await {
        Ok(()) if mcp.status == McpStatus::Ready => {
            session.flash("success", "MCP updated to latest");
        }
        Ok(()) => session.flash("error", filled(&mcp.last_error).unwrap_or("Update failed")),
        Err(error) if error.is_npm_update_error() => session.flash("error", error.to_string()),
        Err(error) => session.flash(
            "error",
            sanitize_mcp_diagnostic(&state.core.encryption, &error.to_string(), &mcp),
        ),
    }
    Ok(tested(&session, &headers, &uri, &input, &mcp))
}

/// Whether an MCP signs in with OAuth: a built-in one whose provider does, or
/// one that signs in by itself and asked for it, offers it, or already holds
/// a token.
pub(crate) fn uses_oauth(upstream: &Upstream, mcp: &Mcp) -> bool {
    match mcp.transport {
        McpTransport::Builtin => upstream
            .builtin_mcp(mcp.builtin_key.as_deref())
            .is_some_and(|definition| definition.oauth().is_some()),
        _ => {
            mcp.auth_type == McpAuthType::Auto
                && (mcp.oauth_required
                    || is_set(&mcp.oauth_access_token)
                    || mcp.offers_oauth_sign_in())
        }
    }
}

/// `GET /mcps/{id}/oauth/start`
///
/// Starting a flow registers a client with the provider and replaces the
/// saved OAuth configuration, on a route that has to stay a GET navigation.
pub async fn oauth_start(
    State(state): State<AppState>,
    session: Session,
    team: CurrentTeam,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, AppError> {
    // The router also sends HEAD requests to GET routes.
    if method != Method::GET {
        return Ok((StatusCode::METHOD_NOT_ALLOWED, [(ALLOW, "GET")]).into_response());
    }
    // Browsers say where a request comes from. Another site must not be able
    // to start, and so reset, an authorization by linking to or embedding this URL.
    let site: Vec<String> = headers
        .get_all("sec-fetch-site")
        .iter()
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .collect();
    let mut request_headers = Map::new();
    if !site.is_empty() {
        request_headers.insert("sec-fetch-site".to_string(), Value::String(site.join(", ")));
    }
    if OAUTH_START_VALIDATOR
        .validate(&json!({ "headers": request_headers }))
        .is_err()
    {
        session.flash("error", "Start the OAuth connection from the MCPs page");
        return Ok(redirect_to("/mcps"));
    }

    let Some(mut mcp) = find_mcp(&state, &team, &id).await? else {
        session.flash("error", NOT_FOUND);
        return Ok(redirect_to(&registry(&uri)));
    };
    if !uses_oauth(&state.upstream, &mcp) {
        session.flash("error", "This MCP does not require OAuth authorization");
        session.flash(EDITING_KEY, mcp.id);
        return Ok(redirect_to(&registry(&uri)));
    }

    match state.upstream.start_oauth_flow(&session, &mut mcp).await {
        // The query string of this request is not carried over: it would
        // append whatever followed this URL to the provider's authorization request.
        Ok(authorization_url) => Ok(redirect_to(&authorization_url)),
        Err(error) => {
            session.flash(
                "error",
                sanitize_mcp_diagnostic(&state.core.encryption, &error.to_string(), &mcp),
            );
            session.flash(EDITING_KEY, mcp.id);
            Ok(redirect_to(&registry(&uri)))
        }
    }
}

/// The query string as the Node app's parser read it: a value with commas
/// is a list, whatever the commas stand for once decoded.
fn comma_separated_query(query: Option<&str>) -> Map<String, Value> {
    let pairs: Vec<String> = query
        .unwrap_or_default()
        .split('&')
        .flat_map(|pair| match pair.split_once('=') {
            Some((key, value)) if value.contains(',') => value
                .split(',')
                .map(|part| format!("{key}={part}"))
                .collect(),
            _ => vec![pair.to_string()],
        })
        .collect();
    parse_query(&pairs.join("&"))
}

/// Query params on `/mcps/oauth/callback` from the authorization server.
#[derive(Deserialize)]
struct OauthCallback {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

/// `GET /mcps/oauth/callback`
pub async fn oauth_callback(
    State(state): State<AppState>,
    session: Session,
    team: CurrentTeam,
    OriginalUri(uri): OriginalUri,
) -> Result<Response, AppError> {
    let db = &*state.core.db;
    let encryption = &state.core.encryption;
    let upstream = &state.upstream;
    // Nothing of the callback is carried over to the registry.
    let to_registry = || redirect_to("/mcps");
    let invalid = || {
        session.flash("error", "Invalid OAuth callback");
        to_registry()
    };

    let query = comma_separated_query(uri.query());
    let callback: OauthCallback =
        match OAUTH_CALLBACK_VALIDATOR.validate_as(&Value::Object(query.clone())) {
            Ok(callback) => callback,
            Err(error) => {
                // A validation error would send the browser back without a word.
                refusal(error)?;
                return Ok(invalid());
            }
        };
    let code = callback.code.filter(|code| !code.is_empty());
    let callback_state = callback.state.filter(|state| !state.is_empty());
    let oauth = upstream.read_oauth_session(&session, callback_state.as_deref());
    upstream.clear_oauth_session(&session, callback_state.as_deref());

    if let Some(oauth_error) = callback.error.filter(|error| !error.is_empty()) {
        // Only the answer to an authorization this session started is the
        // word of a provider. Any page can send a browser here with an
        // `error` of its own, which the registry would show as its message.
        let Some(oauth) = &oauth else {
            return Ok(invalid());
        };
        let mcp = Mcp::find(db, oauth.mcp_id)
            .await?
            .filter(|mcp| mcp.team_id == team.id());
        let message = format!("OAuth error: {oauth_error}");
        let callback_credentials = [code.as_deref(), callback_state.as_deref()]
            .into_iter()
            .flatten();
        session.flash(
            "error",
            match &mcp {
                Some(mcp) => sanitize_mcp_diagnostic_with(
                    encryption,
                    &message,
                    mcp,
                    500,
                    callback_credentials,
                ),
                None => sanitize_diagnostic_with(&message, 500, callback_credentials),
            },
        );
        session.flash(EDITING_KEY, oauth.mcp_id);
        return Ok(to_registry());
    }

    let (Some(oauth), Some(code), Some(callback_state)) = (oauth, code, callback_state) else {
        return Ok(invalid());
    };
    if callback_state != oauth.state {
        return Ok(invalid());
    }

    // The authorization was started in the team the person worked in then:
    // the MCP of another team is answered like one that is gone.
    let Some(mut mcp) = Mcp::find(db, oauth.mcp_id)
        .await?
        .filter(|mcp| mcp.team_id == team.id())
    else {
        session.flash("error", NOT_FOUND);
        return Ok(to_registry());
    };

    // An authorization that began before the MCP was moved or signed out is
    // not this MCP's to finish, and says nothing about the MCP as it is now:
    // its status stays as it is.
    if let Err(error) = oauth.check_current(&mcp) {
        session.flash("error", error.to_string());
        session.flash(EDITING_KEY, mcp.id);
        return Ok(to_registry());
    }

    let granted_scope = granted_scope_from_callback(query.get("scope"));
    let basis = mcp.probe_basis();
    let connected = match upstream
        .exchange_authorization_code(&mut mcp, &oauth, &code, granted_scope.as_deref())
        .await
    {
        Ok(()) => upstream.test_and_update_status(&mut mcp).await,
        Err(error) => Err(error),
    };
    match connected {
        Ok(()) if mcp.status == McpStatus::Ready => session.flash("success", "OAuth connected"),
        Ok(()) => session.flash(
            "error",
            filled(&mcp.last_error).unwrap_or("OAuth connected, but the connection test failed"),
        ),
        Err(error) => {
            let reason = sanitize_mcp_diagnostic_with(
                encryption,
                &error.to_string(),
                &mcp,
                500,
                [code.as_str(), callback_state.as_str()],
            );
            // A sign-in dropped because the MCP changed meanwhile says nothing
            // of the MCP as it is now, which may be connected by another one.
            // One that still holds a sign-in keeps it, and what was known
            // of it: a failed attempt to sign in again takes nothing away.
            if !error.is_superseded() && !mcp.holds_oauth_sign_in() {
                mcp.set_health(McpHealth::SignInRejected(reason.clone()));
                // Unless the MCP changed while the sign-in ran.
                mcp.save_probe_result(db, &basis).await?;
            }
            session.flash("error", reason);
        }
    }

    session.flash(EDITING_KEY, mcp.id);
    Ok(to_registry())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_scopes_a_provider_reports_in_its_callback() {
        let query = comma_separated_query(Some(
            "state=abc&code=strava-code&scope=read,activity:read_all",
        ));
        assert_eq!(
            Value::Object(query.clone()),
            json!({ "state": "abc", "code": "strava-code", "scope": ["read", "activity:read_all"] })
        );
        assert_eq!(
            granted_scope_from_callback(query.get("scope")).as_deref(),
            Some("read activity:read_all")
        );

        // A comma that was encoded is part of the value, and a single scope is itself.
        let query = comma_separated_query(Some("state=one%2Ctwo&scope=read"));
        assert_eq!(query["state"], "one,two");
        assert_eq!(
            granted_scope_from_callback(query.get("scope")).as_deref(),
            Some("read")
        );
        assert_eq!(granted_scope_from_callback(None), None);
        assert_eq!(granted_scope_from_callback(Some(&json!({ "a": 1 }))), None);
        assert_eq!(
            granted_scope_from_callback(Some(&json!(["read", 3, "write"]))).as_deref(),
            Some("read write")
        );

        // A comma makes the validator see a list, which is not a state.
        let query = comma_separated_query(Some("state=one,two&code=strava-code"));
        assert!(
            OAUTH_CALLBACK_VALIDATOR
                .validate(&Value::Object(query))
                .is_err()
        );
        assert!(comma_separated_query(None).is_empty());
    }

    #[test]
    fn lists_the_rows_of_the_environment_editor_whatever_their_index() {
        let rows = |input: Value| {
            let mut input = input.as_object().cloned().unwrap();
            list_environment_rows(&mut input);
            input.get("npmEnv").cloned()
        };
        // Rows the body parser already listed are left as they are.
        let listed = json!([{ "name": "A", "value": "1" }]);
        assert_eq!(rows(json!({ "npmEnv": listed })), Some(listed));
        assert_eq!(rows(json!({ "name": "x" })), None);

        // An index past what the parser lists keeps the rows in their order.
        assert_eq!(
            rows(json!({ "npmEnv": {
                "25": { "name": "B", "value": "2" },
                "3": { "name": "A", "value": null },
            } })),
            Some(json!([{ "name": "A", "value": null }, { "name": "B", "value": "2" }]))
        );
        // Anything else is for the validator to refuse.
        let named = json!({ "first": { "name": "A" } });
        assert_eq!(rows(json!({ "npmEnv": named })), Some(named));
        let padded = json!({ "07": { "name": "A" } });
        assert_eq!(rows(json!({ "npmEnv": padded })), Some(padded));
    }

    #[test]
    fn compares_the_origins_of_two_endpoints() {
        assert_eq!(
            http_origin(Some("https://user:pass@old.example/mcp?x=1")).as_deref(),
            Some("https://old.example")
        );
        assert_eq!(
            http_origin(Some("https://old.example:8443/mcp")).as_deref(),
            Some("https://old.example:8443")
        );
        assert_eq!(
            http_origin(Some("http://old.example:80/mcp")).as_deref(),
            Some("http://old.example")
        );
        assert_eq!(http_origin(Some("")), None);
        assert_eq!(http_origin(Some("not a url")), None);
        assert_eq!(http_origin(None), None);
    }
}
