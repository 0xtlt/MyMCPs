//! High-level MCP gateway client with automatic OAuth token refresh.

use std::sync::Arc;
use std::time::Duration;

use http::HeaderMap;
use http::header::{AUTHORIZATION, HeaderName, HeaderValue};
use mymcps_mcp::client::{
    Client, ClientError, ClientOptions, StreamableHttpClientTransport,
    StreamableHttpClientTransportOptions, Transport,
};
use mymcps_mcp::{Implementation, Tool};
use serde_json::{Map, Value, json};
use thiserror::Error;
use url::Url;

use crate::auth::{AuthError, ensure_fresh_profile};
use crate::config::{ConfigError, CredentialsStore, normalize_server_url};
use crate::http::ReqwestHttp;

const TOOL_MODE_HEADER: HeaderName = HeaderName::from_static("x-mymcps-tool-mode");

#[derive(Debug, Error)]
pub enum GatewayError {
    #[error(transparent)]
    Auth(#[from] AuthError),

    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error("MCP request failed: {0}")]
    Mcp(#[from] ClientError),

    #[error(
        "unauthorized: credentials were rejected by the server (run `mymcp auth login` to re-authenticate)"
    )]
    Unauthorized,

    #[error("unexpected server response: {0}")]
    UnexpectedResponse(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMode {
    Eager,
    Lazy,
}

impl ToolMode {
    fn header_value(self) -> HeaderValue {
        match self {
            Self::Eager => HeaderValue::from_static("eager"),
            Self::Lazy => HeaderValue::from_static("lazy"),
        }
    }
}

/// Resolved connection target: either backed by a saved profile (supporting
/// automatic OAuth refresh) or ad-hoc `--url` + `--token` overrides.
#[derive(Debug, Clone)]
pub enum ConnectionTarget {
    Profile { name: String },
    AdHoc { server_url: Url, token: String },
}

impl ConnectionTarget {
    pub fn resolve(
        store: &CredentialsStore,
        profile_override: Option<&str>,
        url_override: Option<&str>,
        token_override: Option<&str>,
    ) -> Result<Self, GatewayError> {
        if let (Some(url), Some(token)) = (url_override, token_override) {
            return Ok(Self::AdHoc {
                server_url: normalize_server_url(url)?,
                token: token.trim().to_owned(),
            });
        }

        let file = store.load().map_err(AuthError::from)?;
        let profile_name = profile_override
            .map(str::to_owned)
            .or(file.active_profile.clone());

        if let Some(token) = token_override {
            let server_url = if let Some(url) = url_override {
                normalize_server_url(url)?
            } else if let Some(name) = profile_name.as_deref()
                && let Some(profile) = file.profiles.get(name)
            {
                normalize_server_url(&profile.server_url)?
            } else {
                return Err(AuthError::OAuth(
                    "when passing --token or MYMCP_TOKEN without a saved profile, also pass --url or MYMCP_URL"
                        .to_owned(),
                )
                .into());
            };
            return Ok(Self::AdHoc {
                server_url,
                token: token.trim().to_owned(),
            });
        }

        let Some(name) = profile_name else {
            return Err(AuthError::NotLoggedIn.into());
        };
        if !file.profiles.contains_key(&name) {
            return Err(AuthError::ProfileNotFound(name).into());
        }
        Ok(Self::Profile { name })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolTarget {
    /// `<mcp-slug> <tool-name>` or `<mcp-slug>__<tool-name>`
    Namespaced { mcp: String, tool: String },
    /// A direct gateway tool such as `mcp_registry_list`
    Direct { name: String },
}

impl ToolTarget {
    pub fn parse(first: &str, second: Option<&str>) -> Self {
        if let Some(tool) = second {
            return Self::Namespaced {
                mcp: first.to_owned(),
                tool: tool.to_owned(),
            };
        }
        if let Some((mcp, tool)) = first.split_once("__")
            && !mcp.is_empty()
            && !tool.is_empty()
        {
            return Self::Namespaced {
                mcp: mcp.to_owned(),
                tool: tool.to_owned(),
            };
        }
        Self::Direct {
            name: first.to_owned(),
        }
    }
}

pub struct GatewayClient {
    store: CredentialsStore,
    http: Arc<ReqwestHttp>,
    target: ConnectionTarget,
    timeout: Duration,
}

impl GatewayClient {
    pub fn new(
        store: CredentialsStore,
        http: ReqwestHttp,
        target: ConnectionTarget,
        timeout: Duration,
    ) -> Self {
        Self {
            store,
            http: Arc::new(http),
            target,
            timeout,
        }
    }

    /// Run an MCP operation with automatic OAuth token refresh (proactive and
    /// once on HTTP 401).
    async fn with_client<T, F, Fut>(&self, mode: ToolMode, op: F) -> Result<T, GatewayError>
    where
        F: Fn(Client) -> Fut,
        Fut: std::future::Future<Output = Result<T, ClientError>>,
    {
        let (server_url, token, can_refresh) = self.credentials(false).await?;
        match self.run_once(&server_url, &token, mode, &op).await {
            Ok(value) => Ok(value),
            Err(error) if error.is_unauthorized() && can_refresh => {
                let (server_url, token, _) = self.credentials(true).await?;
                match self.run_once(&server_url, &token, mode, &op).await {
                    Ok(value) => Ok(value),
                    Err(error) if error.is_unauthorized() => Err(GatewayError::Unauthorized),
                    Err(error) => Err(GatewayError::Mcp(error)),
                }
            }
            Err(error) if error.is_unauthorized() => Err(GatewayError::Unauthorized),
            Err(error) => Err(GatewayError::Mcp(error)),
        }
    }

    async fn credentials(&self, force_refresh: bool) -> Result<(Url, String, bool), GatewayError> {
        match &self.target {
            ConnectionTarget::AdHoc { server_url, token } => {
                Ok((server_url.clone(), token.clone(), false))
            }
            ConnectionTarget::Profile { name } => {
                let profile =
                    ensure_fresh_profile(&self.store, &self.http, name, force_refresh).await?;
                let server_url = normalize_server_url(&profile.server_url)?;
                let can_refresh = matches!(
                    &profile.auth,
                    crate::config::ProfileAuth::OAuth {
                        refresh_token: Some(_),
                        ..
                    }
                );
                Ok((
                    server_url,
                    profile.auth.access_token().to_owned(),
                    can_refresh,
                ))
            }
        }
    }

    async fn run_once<T, F, Fut>(
        &self,
        server_url: &Url,
        token: &str,
        mode: ToolMode,
        op: &F,
    ) -> Result<T, ClientError>
    where
        F: Fn(Client) -> Fut,
        Fut: std::future::Future<Output = Result<T, ClientError>>,
    {
        let mut headers = HeaderMap::new();
        if let Ok(value) = HeaderValue::from_str(&format!("Bearer {token}")) {
            headers.insert(AUTHORIZATION, value);
        }
        headers.insert(TOOL_MODE_HEADER, mode.header_value());

        let http_send: Arc<dyn mymcps_mcp::client::HttpSend> = self.http.clone();
        let transport = StreamableHttpClientTransport::with_options(
            server_url.clone(),
            http_send,
            StreamableHttpClientTransportOptions {
                headers,
                ..Default::default()
            },
        );
        let client = Client::with_options(
            Implementation::new("mymcp", env!("CARGO_PKG_VERSION")),
            ClientOptions {
                request_timeout: self.timeout,
                ..Default::default()
            },
        );
        client.connect(transport.clone()).await?;
        let outcome = op(client.clone()).await;
        client.close().await;
        transport.close().await;
        outcome
    }

    pub async fn ping(&self) -> Result<(), GatewayError> {
        self.with_client(ToolMode::Lazy, |client| async move { client.ping().await })
            .await
    }

    /// Call `list_mcps` in lazy mode and return the structured MCP catalog.
    pub async fn list_mcps(&self) -> Result<Value, GatewayError> {
        let result = self
            .with_client(ToolMode::Lazy, |client| async move {
                client.call_tool("list_mcps", Some(Map::new())).await
            })
            .await?;
        extract_structured_or_text_json(&result)
    }

    /// List all tools in eager mode, optionally filtered to one MCP slug.
    pub async fn list_tools(&self, mcp_filter: Option<&str>) -> Result<Vec<Tool>, GatewayError> {
        let result = self
            .with_client(ToolMode::Eager, |client| async move {
                client.list_tools().await
            })
            .await?;
        let tools = match mcp_filter {
            Some(slug) => {
                let prefix = format!("{slug}__");
                result
                    .tools
                    .into_iter()
                    .filter(|tool| tool.name().starts_with(&prefix))
                    .collect()
            }
            None => result.tools,
        };
        Ok(tools)
    }

    /// Search tools inside one MCP via lazy mode's `tool_search`.
    pub async fn search_tools(
        &self,
        mcp: &str,
        query: &str,
        limit: u32,
    ) -> Result<Value, GatewayError> {
        let mcp = mcp.to_owned();
        let query = query.to_owned();
        let result = self
            .with_client(ToolMode::Lazy, move |client| {
                let mut args = Map::new();
                args.insert("mcp".to_owned(), json!(mcp));
                args.insert("query".to_owned(), json!(query));
                args.insert("limit".to_owned(), json!(limit));
                async move { client.call_tool("tool_search", Some(args)).await }
            })
            .await?;
        Ok(result)
    }

    /// Call a tool, using lazy mode `call_tool` for namespaced `{mcp}__{tool}`
    /// calls so the server does not have to list unrelated MCPs.
    pub async fn call_tool(
        &self,
        target: &ToolTarget,
        arguments: Option<Map<String, Value>>,
    ) -> Result<Value, GatewayError> {
        match target {
            ToolTarget::Namespaced { mcp, tool } => {
                let mcp = mcp.clone();
                let tool = tool.clone();
                self.with_client(ToolMode::Lazy, move |client| {
                    let mut args = Map::new();
                    args.insert("mcp".to_owned(), json!(mcp));
                    args.insert("tool".to_owned(), json!(tool));
                    if let Some(ref inner) = arguments {
                        args.insert("arguments".to_owned(), Value::Object(inner.clone()));
                    }
                    async move { client.call_tool("call_tool", Some(args)).await }
                })
                .await
            }
            ToolTarget::Direct { name } => {
                let name = name.clone();
                self.with_client(ToolMode::Eager, move |client| {
                    let name = name.clone();
                    let arguments = arguments.clone();
                    async move { client.call_tool(&name, arguments).await }
                })
                .await
            }
        }
    }
}

fn extract_structured_or_text_json(result: &Value) -> Result<Value, GatewayError> {
    if let Some(structured) = result.get("structuredContent") {
        return Ok(structured.clone());
    }
    if let Some(text) = result
        .get("content")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("text"))
        .and_then(Value::as_str)
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
    {
        return Ok(parsed);
    }
    Err(GatewayError::UnexpectedResponse(result.to_string()))
}
