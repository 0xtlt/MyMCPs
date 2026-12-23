use std::sync::Arc;
use std::time::Duration;

use mymcps_builtin::BuiltinError;
use mymcps_core::models::{McpOauthBasis, McpTransport};
use mymcps_core::public_url::PublicUrlError;
use mymcps_mcp::client::ClientError;
use mymcps_mcp_auth::OAuthErrorKind;
use mymcps_net::{HttpUrlError, RestrictedEndpointError};
use mymcps_node::NodeError;

use crate::npm_update::McpNpmUpdateError;

/// Why an upstream MCP could not be listed, called, tested or authorized.
///
/// It reads as the message of the error the Node app threw in its place:
/// callers redact it (`sanitize_mcp_diagnostic`), store it in `last_error`
/// and show it to administrators.
///
/// It is cheap to clone: every caller that waits for the same token refresh
/// is handed the failure of that one refresh.
#[derive(Debug, Clone, thiserror::Error)]
pub enum UpstreamError {
    /// The MCP server answered HTTP 401 while the gateway connected to it
    /// (`UpstreamUnauthorizedError`) or called one of its tools. The message quotes what the server
    /// said, already redacted.
    #[error("{0}")]
    Unauthorized(String),

    /// The MCP client failed: the server could not be reached, answered with
    /// a JSON-RPC error, did not answer in time, or answered something that
    /// is not a result. An HTTP 401 to a listing is in here, see
    /// [`UpstreamError::is_unauthorized`].
    #[error(transparent)]
    Client(Arc<ClientError>),

    /// An npm MCP could not be installed or started in its sandbox, or failed once started.
    #[error(transparent)]
    Node(Arc<NodeError>),

    /// A tool call got no answer within the tool call timeout of its MCP.
    /// The connection is closed, and an npm MCP's process is ended. The
    /// message says which side was waited for, and holds no secret.
    #[error("{}", tool_timeout_message(*.transport, *.timeout))]
    ToolTimeout {
        transport: McpTransport,
        timeout: Duration,
    },

    /// The server answered a tool call HTTP 404: it ended the session of the
    /// earlier calls, after it said it still knew it. The call was not sent
    /// again: that is for the agent to decide, which also knows what the
    /// session it lost was for. Holds no secret.
    #[error(
        "The remote MCP server ended the session of the earlier calls (HTTP 404). This call was not sent again. Repeat what the session needs, then call again."
    )]
    SessionEnded,

    /// The server did not say whether it still knows the session of the
    /// earlier calls: it was busy, or failed in a way that passes. The call
    /// was not sent, and the session is kept for the next one. `reason` is
    /// written by the gateway, and holds nothing the server said: that is in
    /// `failure`, see [`UpstreamError::log_message`].
    #[error(
        "The remote MCP server could not confirm the session of the earlier calls ({reason}). This call was not sent, and the session is kept: call again in a moment."
    )]
    SessionUnconfirmed {
        reason: String,
        failure: Arc<UpstreamError>,
    },

    /// A document served by the MCP or by its OAuth provider names an
    /// endpoint inside a network the MCP is not part of.
    #[error(transparent)]
    RestrictedEndpoint(#[from] RestrictedEndpointError),

    /// A step of the OAuth flow failed: discovery, client registration, the
    /// exchange of the code or the refresh of the tokens.
    #[error(transparent)]
    OAuth(Arc<mymcps_mcp_auth::Error>),

    /// The access token could not be renewed. `basis` is the sign-in the
    /// renewal used, which may no longer be the one that is saved: `error`
    /// then says nothing of the MCP as it is now.
    #[error("{error}")]
    Renewal {
        error: Arc<UpstreamError>,
        basis: Arc<McpOauthBasis>,
    },

    /// A built-in MCP refused or failed. See
    /// [`UpstreamError::is_builtin_tool_error`] for the failures meant for
    /// the agent.
    #[error(transparent)]
    Builtin(Arc<BuiltinError>),

    /// The MCP is not one that can be updated to the latest version of its package.
    #[error(transparent)]
    NpmUpdate(#[from] McpNpmUpdateError),

    #[error(transparent)]
    HttpUrl(#[from] HttpUrlError),

    #[error(transparent)]
    PublicUrl(#[from] PublicUrlError),

    #[error(transparent)]
    Database(Arc<sqlx::Error>),

    /// The MCP reaches its server through a tailnet that cannot carry the
    /// request: Tailscale is off on this server, the tailnet is gone or not
    /// running, or the host is not one of its devices. The message says which.
    #[error("{0}")]
    Tailnet(String),

    /// An OAuth step was dropped: the MCP was moved, or its sign-in cleared
    /// or made again, since the step began. It says nothing of the MCP as it
    /// is now, so its status is left as it is.
    #[error("{0}")]
    Superseded(String),

    /// Anything else, with the message the Node app gave it.
    #[error("{0}")]
    Other(String),
}

fn tool_timeout_message(transport: McpTransport, timeout: Duration) -> String {
    let seconds = match timeout.as_secs() {
        1 => "1 second".to_owned(),
        seconds => format!("{seconds} seconds"),
    };
    match transport {
        McpTransport::Npm => format!(
            "The npm package did not answer within {seconds}, the tool call timeout of this MCP. Its process on the MyMCPs server was stopped."
        ),
        _ => format!(
            "The remote MCP server did not answer within {seconds}, the tool call timeout of this MCP."
        ),
    }
}

impl UpstreamError {
    pub(crate) fn other(message: impl Into<String>) -> Self {
        Self::Other(message.into())
    }

    /// A tool call got no answer within the tool call timeout of its MCP.
    /// Its message can be shown to the agent that made the call.
    pub fn is_tool_timeout(&self) -> bool {
        matches!(self, Self::ToolTimeout { .. })
    }

    /// The session a tool call went on with was over, see
    /// [`UpstreamError::SessionEnded`]. Its message can be shown to the agent
    /// that made the call.
    pub fn is_session_ended(&self) -> bool {
        matches!(self, Self::SessionEnded)
    }

    /// A tool call was not sent because its session could not be confirmed,
    /// see [`UpstreamError::SessionUnconfirmed`]. Its message can be shown to
    /// the agent that made the call.
    pub fn is_session_unconfirmed(&self) -> bool {
        matches!(self, Self::SessionUnconfirmed { .. })
    }

    /// The message for the logs, which are redacted: with what the server
    /// said, when the message for the agent leaves it out.
    pub fn log_message(&self) -> String {
        match self {
            Self::SessionUnconfirmed { failure, .. } => format!("{self} {failure}"),
            error => error.to_string(),
        }
    }

    /// The upstream wants credentials, or refused the ones it got: what the
    /// Node app recognised as an `UnauthorizedError`, an
    /// `UpstreamUnauthorizedError` or a Streamable HTTP error with code 401.
    pub fn is_unauthorized(&self) -> bool {
        match self.cause() {
            Self::Unauthorized(_) => true,
            Self::Client(error) => error.is_unauthorized(),
            _ => false,
        }
    }

    /// The same failure, of a renewal of the sign-in `basis`.
    pub(crate) fn of_renewal(self, basis: McpOauthBasis) -> Self {
        Self::Renewal {
            error: Arc::new(self),
            basis: Arc::new(basis),
        }
    }

    /// What failed, whether or not it failed a renewal.
    fn cause(&self) -> &Self {
        match self {
            Self::Renewal { error, .. } => error.cause(),
            error => error,
        }
    }

    /// The provider refused the saved refresh token (`invalid_grant`): it
    /// expired or was revoked, and only a new sign-in replaces it.
    pub fn is_refused_refresh(&self) -> bool {
        let Self::Renewal { error, .. } = self else {
            return false;
        };
        matches!(
            error.cause(),
            Self::OAuth(error) if matches!(
                &**error,
                mymcps_mcp_auth::Error::OAuth(answer)
                    if answer.kind() == OAuthErrorKind::InvalidGrant
            )
        )
    }

    /// The saved sign-in, or the want of one, was refused: by the MCP
    /// server ([`Self::is_unauthorized`]) or by its OAuth provider
    /// ([`Self::is_refused_refresh`]).
    pub fn is_sign_in_refused(&self) -> bool {
        self.is_unauthorized() || self.is_refused_refresh()
    }

    /// A discovered endpoint was refused by the address guard
    /// (`RestrictedEndpointError`).
    pub fn is_restricted_endpoint(&self) -> bool {
        matches!(self.cause(), Self::RestrictedEndpoint(_))
    }

    /// The MCP's tailnet could not carry the request, see
    /// [`UpstreamError::Tailnet`].
    pub fn is_tailnet_error(&self) -> bool {
        matches!(self.cause(), Self::Tailnet(_))
    }

    /// An OAuth step was dropped because the MCP changed meanwhile, see
    /// [`UpstreamError::Superseded`].
    pub fn is_superseded(&self) -> bool {
        matches!(self.cause(), Self::Superseded(_))
    }

    /// The error of a built-in MCP, when that is what failed.
    pub fn builtin(&self) -> Option<&BuiltinError> {
        match self.cause() {
            Self::Builtin(error) => Some(error),
            _ => None,
        }
    }

    /// A failure of a built-in MCP whose message is meant for the agent
    /// (`BuiltinToolError`, which a `BuiltinAuthorizationError` is too).
    pub fn is_builtin_tool_error(&self) -> bool {
        self.builtin().is_some_and(BuiltinError::is_tool_error)
    }

    /// The provider of a built-in MCP no longer accepts the saved sign-in
    /// (`BuiltinAuthorizationError`).
    pub fn is_builtin_authorization_error(&self) -> bool {
        self.builtin()
            .is_some_and(BuiltinError::is_authorization_error)
    }

    /// An update was asked for an MCP that cannot be updated
    /// (`McpNpmUpdateError`). Its message is shown as it is.
    pub fn is_npm_update_error(&self) -> bool {
        matches!(self, Self::NpmUpdate(_))
    }

    /// The same failure as the error of a built-in MCP, for the functions
    /// that only fail with one.
    pub(crate) fn into_builtin(self) -> BuiltinError {
        match self.builtin() {
            Some(error) => clone_builtin_error(error),
            None => BuiltinError::internal(self),
        }
    }
}

fn clone_builtin_error(error: &BuiltinError) -> BuiltinError {
    match error {
        BuiltinError::Tool(message) => BuiltinError::Tool(message.clone()),
        BuiltinError::Authorization(message) => BuiltinError::Authorization(message.clone()),
        BuiltinError::Internal(message) => BuiltinError::Internal(message.clone()),
    }
}

impl From<ClientError> for UpstreamError {
    fn from(error: ClientError) -> Self {
        Self::Client(Arc::new(error))
    }
}

impl From<NodeError> for UpstreamError {
    fn from(error: NodeError) -> Self {
        Self::Node(Arc::new(error))
    }
}

impl From<BuiltinError> for UpstreamError {
    fn from(error: BuiltinError) -> Self {
        Self::Builtin(Arc::new(error))
    }
}

impl From<sqlx::Error> for UpstreamError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(Arc::new(error))
    }
}

impl From<mymcps_mcp_auth::Error> for UpstreamError {
    /// An address the guard refused comes back from the OAuth helpers inside
    /// the error of the fetch. It is the same refusal wherever it surfaces.
    fn from(error: mymcps_mcp_auth::Error) -> Self {
        match error.downcast_fetch_error::<RestrictedEndpointError>() {
            Some(restricted) => Self::RestrictedEndpoint(restricted.clone()),
            None => Self::OAuth(Arc::new(error)),
        }
    }
}
