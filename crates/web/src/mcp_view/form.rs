//! The values of the form that adds or edits an MCP. Secrets are only
//! ever what the person typed on the screen being answered: a saved one
//! is never read back into them.

use std::collections::BTreeMap;

use mymcps_core::models::{McpAuthType, McpTransport};
use url::Url;

use crate::mcp_templates::McpTemplate;
use crate::mcp_view::McpView;

/// The most environment variables an npm MCP takes.
pub const MAX_ENVIRONMENT_VARIABLES: usize = 50;

/// A tailnet of the team an HTTP MCP can be reached through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetChoice {
    pub id: i64,
    pub name: String,
}

/// A saved OAuth client of the team a built-in or HTTP MCP can sign in with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialChoice {
    pub id: i64,
    pub name: String,
    pub client_id: String,
    /// Who issued it, such as `google`.
    pub provider: String,
}

/// One row of the environment editor.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvRow {
    pub name: String,
    /// What was typed. A saved value is never put here.
    pub value: String,
}

/// What the fields of the form hold. Secrets are only ever what the person
/// typed in the request being answered: a saved one is never read back. A
/// Client Secret is not even that: it is typed again after a refusal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormValues {
    pub name: String,
    pub description: String,
    pub transport: McpTransport,
    pub http_url: String,
    /// The id of the chosen tailnet. Empty: the internet.
    pub tailnet_id: String,
    pub npm_package: String,
    pub npm_version: String,
    pub npm_args: String,
    pub npm_env: Vec<EnvRow>,
    /// Seconds, as typed. Blank waits the default.
    pub tool_timeout_seconds: String,
    pub builtin_key: String,
    pub oauth_client_id: String,
    /// What an HTTP MCP asks its OAuth provider for. Blank: what is listed.
    pub oauth_scopes: String,
    /// `new`, or the id of the saved OAuth client chosen. Empty: the first.
    pub oauth_credential_id: String,
    /// The id of the saved OAuth client an HTTP MCP uses. Empty: the one
    /// entered.
    pub http_credential_id: String,
    /// What a new saved OAuth client is called. Empty: a name of its own.
    pub credential_name: String,
    pub builtin_username: String,
    pub builtin_password: String,
    pub builtin_aliases: String,
    pub builtin_permissions: Vec<String>,
    /// What a built-in MCP needs beyond its sign-in.
    pub builtin_settings: BTreeMap<String, String>,
    pub builtin_write_enabled: bool,
    pub auth_type: McpAuthType,
    pub auth_bearer: String,
    pub auth_header_name: String,
    pub auth_header_value: String,
    pub enabled: bool,
}

impl Default for FormValues {
    /// A new form: HTTP, automatic authentication, enabled.
    fn default() -> Self {
        Self {
            name: String::new(),
            description: String::new(),
            transport: McpTransport::Http,
            http_url: String::new(),
            tailnet_id: String::new(),
            npm_package: String::new(),
            npm_version: String::new(),
            npm_args: String::new(),
            npm_env: Vec::new(),
            tool_timeout_seconds: String::new(),
            builtin_key: String::new(),
            oauth_client_id: String::new(),
            oauth_scopes: String::new(),
            oauth_credential_id: String::new(),
            http_credential_id: String::new(),
            credential_name: String::new(),
            builtin_username: String::new(),
            builtin_password: String::new(),
            builtin_aliases: String::new(),
            builtin_permissions: Vec::new(),
            builtin_settings: BTreeMap::new(),
            builtin_write_enabled: false,
            auth_type: McpAuthType::Auto,
            auth_bearer: String::new(),
            auth_header_name: String::new(),
            auth_header_value: String::new(),
            enabled: true,
        }
    }
}

impl FormValues {
    /// The form a template of the gallery prefills.
    pub fn from_template(template: &McpTemplate) -> Self {
        let values = &template.values;
        Self {
            name: values.name.to_string(),
            description: values.description.to_string(),
            transport: values.transport,
            http_url: values.http_url.unwrap_or_default().to_string(),
            npm_package: values.npm_package.unwrap_or_default().to_string(),
            npm_version: values.npm_version.unwrap_or_default().to_string(),
            npm_args: values.npm_args.unwrap_or_default().to_string(),
            npm_env: values
                .npm_env
                .iter()
                .map(|name| EnvRow {
                    name: name.to_string(),
                    value: String::new(),
                })
                .collect(),
            builtin_key: values.builtin_key.unwrap_or_default().to_string(),
            builtin_permissions: values
                .builtin_permissions
                .iter()
                .map(|permission| permission.to_string())
                .collect(),
            auth_type: values.auth_type,
            ..Self::default()
        }
    }

    /// The form of a saved MCP. Its secrets stay where they are.
    pub fn from_mcp(mcp: &McpView) -> Self {
        Self {
            name: mcp.name.clone(),
            description: mcp.description.clone().unwrap_or_default(),
            transport: mcp.transport,
            http_url: mcp.http_url.clone().unwrap_or_default(),
            tailnet_id: mcp.tailnet_id.map(|id| id.to_string()).unwrap_or_default(),
            npm_package: mcp.npm_package.clone().unwrap_or_default(),
            npm_version: mcp.npm_version.clone().unwrap_or_default(),
            npm_args: mcp.npm_args.clone(),
            npm_env: mcp
                .npm_env
                .iter()
                .map(|name| EnvRow {
                    name: name.clone(),
                    value: String::new(),
                })
                .collect(),
            tool_timeout_seconds: mcp
                .tool_timeout_seconds
                .map(|seconds| seconds.to_string())
                .unwrap_or_default(),
            builtin_key: mcp.builtin_key.clone().unwrap_or_default(),
            oauth_client_id: mcp.oauth_client_id.clone().unwrap_or_default(),
            oauth_scopes: mcp.oauth_requested_scopes.clone().unwrap_or_default(),
            oauth_credential_id: mcp
                .provider_credential_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            http_credential_id: mcp
                .provider_credential_id
                .map(|id| id.to_string())
                .unwrap_or_default(),
            builtin_username: mcp.builtin_username.clone().unwrap_or_default(),
            builtin_aliases: mcp.builtin_aliases.join(", "),
            builtin_permissions: mcp.builtin_permissions.clone(),
            builtin_settings: mcp.builtin_settings.clone(),
            builtin_write_enabled: mcp.builtin_write_enabled,
            auth_type: mcp.auth_type,
            auth_header_name: mcp.auth_header_name.clone().unwrap_or_default(),
            enabled: mcp.enabled,
            ..Self::default()
        }
    }
}

/// The origin of a URL as typed, `None` while it is not one yet.
pub fn url_origin(value: &str) -> Option<String> {
    Url::parse(value.trim())
        .ok()
        .map(|url| url.origin().ascii_serialization())
}

/// Whether saving these values keeps the saved token, header value and
/// environment values. The server drops them when the MCP moves to another
/// origin, network, transport or package, so the form must not offer to keep
/// them.
pub fn keeps_saved_credentials(saved: &McpView, values: &FormValues) -> bool {
    if saved.transport != values.transport {
        return false;
    }
    match values.transport {
        McpTransport::Npm => {
            saved.npm_package.as_deref().unwrap_or_default() == values.npm_package.trim()
        }
        McpTransport::Http => {
            let saved_origin = saved.http_url.as_deref().and_then(url_origin);
            let next_origin = url_origin(&values.http_url);
            // A URL still being typed is not a decision yet.
            let same_origin =
                saved_origin.is_none() || next_origin.is_none() || saved_origin == next_origin;
            same_origin && saved_network(saved) == values.tailnet_id
        }
        McpTransport::Builtin => true,
    }
}

/// The network of a saved MCP as the Network field names it: the id of its
/// tailnet, or nothing for the internet.
pub fn saved_network(saved: &McpView) -> String {
    saved
        .tailnet_id
        .map(|id| id.to_string())
        .unwrap_or_default()
}
