//! One way to list, call and test an MCP, whatever it runs on.

use std::collections::HashMap;

use mymcps_core::models::{Mcp, McpAuthType, McpOauthSupport, McpTransport, ProbeOutcome};
use mymcps_core::redaction::{sanitize_mcp_diagnostic, url_carries_credentials};
use mymcps_mcp::client::ClientError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

use crate::Upstream;
use crate::approvals::with_approval_notes;
use crate::error::UpstreamError;
use crate::http_client::UpstreamTool;
use crate::http_sessions::SessionOwner;
use crate::validators::NAMESPACED_TOOL_VALIDATOR;

/// A tool of the eager gateway: an upstream tool with the MCP it belongs to.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespacedTool {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub input_schema: Value,
    pub mcp_id: i64,
    pub mcp_slug: String,
    pub namespaced_name: String,
}

/// The two halves of a tool name of the eager gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NamespacedToolName {
    pub slug: String,
    pub tool_name: String,
}

pub fn namespace_tool(slug: &str, tool_name: &str) -> String {
    format!("{slug}__{tool_name}")
}

/// Split `<slug>__<tool>` at its first separator. `None` for a name that has
/// no separator, or no slug before it.
pub fn parse_namespaced_tool(namespaced: &str) -> Option<NamespacedToolName> {
    NAMESPACED_TOOL_VALIDATOR
        .validate_as(&Value::from(namespaced))
        .ok()
}

impl Upstream {
    fn diagnostic(&self, error: &dyn std::fmt::Display, mcp: &Mcp) -> String {
        sanitize_mcp_diagnostic(&self.core.encryption, &error.to_string(), mcp)
    }

    /// The tools an MCP has right now. Connects to it, unless it is built in.
    ///
    /// `mcp` is read again when its OAuth access token had to be renewed.
    pub async fn probe(&self, mcp: &mut Mcp) -> Result<Vec<UpstreamTool>, UpstreamError> {
        let turn = self.tool_counts().start();
        let listed = self.list_tools(mcp).await;
        // What it listed before says nothing about it now when it fails.
        let count = listed.as_ref().ok().map(Vec::len);
        self.tool_counts().finish(mcp.id, turn, count);
        listed
    }

    fn tool_counts(&self) -> std::sync::MutexGuard<'_, ToolCounts> {
        self.known_tool_counts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Forget what an MCP that was deleted listed, and the sessions its
    /// server opened.
    pub fn forget_mcp(&self, mcp_id: i64) {
        self.tool_counts().counts.remove(&mcp_id);
        self.http_sessions.forget_mcp(mcp_id);
    }

    async fn list_tools(&self, mcp: &mut Mcp) -> Result<Vec<UpstreamTool>, UpstreamError> {
        match mcp.transport {
            McpTransport::Http => self.list_http_tools(mcp).await,
            McpTransport::Npm => Ok(self
                .node
                .list_tools(mcp)
                .await?
                .iter()
                .map(UpstreamTool::from)
                .collect()),
            McpTransport::Builtin => Ok(self.list_builtin_tools(mcp)?),
        }
    }

    /// How many tools each MCP had the last time it was asked for them since
    /// the server started, by MCP id. Nothing is stored: an MCP that was not
    /// asked yet, or that could not answer the last time, is absent.
    pub fn known_tool_counts(&self) -> HashMap<i64, usize> {
        self.tool_counts().known()
    }

    /// Every tool of these MCPs, under its name in the eager gateway. An MCP
    /// that cannot be listed is left out.
    pub async fn list_namespaced_tools(&self, mcps: &mut [Mcp]) -> Vec<NamespacedTool> {
        let mut tools = Vec::new();

        for mcp in mcps {
            match self.probe(mcp).await {
                Ok(listed) => {
                    for tool in with_approval_notes(&self.builtins, mcp, listed) {
                        tools.push(NamespacedTool {
                            namespaced_name: namespace_tool(&mcp.slug, &tool.name),
                            name: tool.name,
                            description: tool.description,
                            input_schema: tool.input_schema,
                            mcp_id: mcp.id,
                            mcp_slug: mcp.slug.clone(),
                        });
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        error = %self.diagnostic(&error, mcp),
                        mcp_id = mcp.id,
                        slug = %mcp.slug,
                        "Skipping unhealthy upstream while listing gateway tools"
                    );
                }
            }
        }

        tools
    }

    /// Call a tool of an MCP and return its result as the MCP gave it: a
    /// result with `isError` is a result, not an error.
    ///
    /// An HTTP or npm MCP has [`Mcp::tool_timeout`] to answer the call, after
    /// it connected or started. Without an answer by then the call fails with
    /// [`UpstreamError::ToolTimeout`].
    ///
    /// A server that answers HTTP 401 fails it with
    /// [`UpstreamError::Unauthorized`], and the MCP then waits for an OAuth
    /// sign-in when it signs in by itself: a server may list its tools to
    /// anyone and only ask for an account when one is called, which no test
    /// of the connection shows.
    ///
    /// An HTTP MCP is called in a session of its own. See
    /// [`call_tool_as`](Self::call_tool_as) for calls that share one.
    pub async fn call_tool(
        &self,
        mcp: &mut Mcp,
        tool_name: &str,
        arguments: Option<Map<String, Value>>,
    ) -> Result<Value, UpstreamError> {
        self.call_tool_in(mcp, tool_name, arguments, None).await
    }

    /// [`call_tool`](Self::call_tool) for an access token: when the server of
    /// an HTTP MCP opens a session, the next call of the same token goes on
    /// with it, see `http_sessions`. The caller checks first, at
    /// every call, that the token may make it.
    ///
    /// The call is sent once. When the server ended the session just before
    /// it arrived, it fails with [`UpstreamError::SessionEnded`]. It is not
    /// sent at all, and fails with [`UpstreamError::SessionUnconfirmed`],
    /// when the server is too busy to say whether it knows the session.
    pub async fn call_tool_as(
        &self,
        owner: &SessionOwner,
        mcp: &mut Mcp,
        tool_name: &str,
        arguments: Option<Map<String, Value>>,
    ) -> Result<Value, UpstreamError> {
        self.call_tool_in(mcp, tool_name, arguments, Some(owner))
            .await
    }

    async fn call_tool_in(
        &self,
        mcp: &mut Mcp,
        tool_name: &str,
        arguments: Option<Map<String, Value>>,
        owner: Option<&SessionOwner>,
    ) -> Result<Value, UpstreamError> {
        let timeout = mcp.tool_timeout();
        let timed_out = |transport| UpstreamError::ToolTimeout { transport, timeout };
        match mcp.transport {
            McpTransport::Builtin => Ok(self.call_builtin_tool(mcp, tool_name, arguments).await?),
            McpTransport::Http => {
                let connection = match self.connect_for_call(mcp, owner).await {
                    Ok(connection) => connection,
                    Err(error) => {
                        self.note_refused_call(mcp, &error, None).await;
                        return Err(error);
                    }
                };
                let connected = &connection.connected;
                let result = connected
                    .client
                    .call_tool_within(tool_name, Some(arguments.unwrap_or_default()), timeout)
                    .await;
                connection.settle(&result);
                connected.close().await;
                match result {
                    Ok(result) => {
                        if result.get("isError") != Some(&Value::Bool(true)) {
                            self.note_accepted_call(mcp, tool_name).await;
                        }
                        Ok(result)
                    }
                    Err(ClientError::Mcp(answer)) if answer.is_timeout_after(timeout) => {
                        Err(timed_out(McpTransport::Http))
                    }
                    Err(error) if error.is_unauthorized() => {
                        let (error, resource_metadata_url) = self.unauthorized_call(connected, mcp);
                        let challenge = ToolChallenge {
                            tool_name,
                            resource_metadata_url,
                        };
                        self.note_refused_call(mcp, &error, Some(challenge)).await;
                        Err(error)
                    }
                    Err(error) => Err(connection.failure(&self.core.encryption, mcp, error)),
                }
            }
            McpTransport::Npm => self
                .node
                .call_tool(mcp, tool_name, arguments.unwrap_or_default())
                .await
                .map_err(|error| match error.mcp_error() {
                    Some(answer) if answer.is_timeout_after(timeout) => {
                        timed_out(McpTransport::Npm)
                    }
                    _ => error.into(),
                }),
        }
    }

    fn holds_access_token(&self, mcp: &Mcp) -> bool {
        self.core
            .decrypt_secret(mcp.oauth_access_token.as_deref())
            .is_some()
    }

    /// Why an MCP that signs in by itself was refused, as its dialog says it.
    fn refused_sign_in_reason(&self, mcp: &Mcp, error: &UpstreamError) -> String {
        match error {
            UpstreamError::Unauthorized(details) => {
                self.diagnostic(&format!("OAuth token rejected. {details}"), mcp)
            }
            error if error.is_refused_refresh() => self.diagnostic(
                &format!("The OAuth provider refused to renew the sign-in (invalid_grant). Re-authorize this MCP. {error}"),
                mcp,
            ),
            _ => "OAuth token was rejected by the MCP server (HTTP 401). Re-authorize this MCP."
                .to_owned(),
        }
    }

    /// Whether a failure is of the sign-in that is saved now. A renewal can
    /// fail once another sign-in took the place of the one it renews: `mcp`
    /// is then read again, and what failed says nothing of it.
    async fn fails_saved_sign_in(&self, mcp: &mut Mcp, error: &UpstreamError) -> bool {
        let UpstreamError::Renewal { basis, .. } = error else {
            return true;
        };
        // A caller that waited for the renewal of another can hold a row
        // older than the one that was renewed.
        mcp.oauth_basis() == **basis
            || (self.reload(mcp).await.is_ok() && mcp.oauth_basis() == **basis)
    }

    /// Save that a tool call was refused for want of an OAuth sign-in.
    /// `challenge`: the server had answered the handshake, so that a test
    /// of the connection would not find it.
    async fn note_refused_call(
        &self,
        mcp: &mut Mcp,
        error: &UpstreamError,
        challenge: Option<ToolChallenge<'_>>,
    ) {
        if mcp.auth_type != McpAuthType::Auto
            || !error.is_sign_in_refused()
            || !self.fails_saved_sign_in(mcp, error).await
        {
            return;
        }
        let basis = mcp.probe_basis();
        let known = |mcp: &Mcp| {
            (
                mcp.health(),
                mcp.oauth_support,
                mcp.oauth_challenged_tool.clone(),
                mcp.oauth_resource_metadata_url.clone(),
            )
        };
        let before = known(mcp);
        mcp.mark_probed(ProbeOutcome::SignInRefused {
            held_token: self.holds_access_token(mcp),
            reason: self.refused_sign_in_reason(mcp, error),
        });
        let challenged_tool = challenge.as_ref().map(|challenge| challenge.tool_name);
        if let Some(tool_name) = challenged_tool {
            mcp.challenge_oauth(tool_name);
        }
        let metadata_url = challenge
            .and_then(|challenge| challenge.resource_metadata_url)
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .filter(|url| !url_carries_credentials(&self.core.encryption, url, mcp))
            .map(String::from)
            .filter(|url| url.len() <= MAX_RESOURCE_METADATA_URL_BYTES);
        if metadata_url.is_some() {
            mcp.oauth_resource_metadata_url = metadata_url;
        }
        // Every call of an MCP nobody connected yet ends here.
        if known(mcp) != before {
            let saved = mcp
                .save_refused_call(&*self.core.db, &basis, challenged_tool.is_some())
                .await;
            // The refusal is of a sign-in that is no longer the saved one.
            if matches!(saved, Ok(false)) {
                let _ = self.reload(mcp).await;
            }
            log_call_outcome(mcp.id, saved);
        }
    }

    /// Save that the tool whose call was refused is accepted after all. A
    /// call of another tool says nothing of it: a server may serve some of
    /// its tools to anyone.
    async fn note_accepted_call(&self, mcp: &mut Mcp, tool_name: &str) {
        if mcp.auth_type != McpAuthType::Auto
            || mcp.oauth_support != Some(McpOauthSupport::Challenged)
            || mcp.oauth_challenged_tool.as_deref() != Some(tool_name)
        {
            return;
        }
        let basis = mcp.probe_basis();
        mcp.forget_oauth_challenge();
        mcp.mark_probed(ProbeOutcome::Reached);
        let saved = mcp.save_probe_result(&*self.core.db, &basis).await;
        log_call_outcome(mcp.id, saved);
    }

    /// What a test that reached an MCP that signs in by itself says of its
    /// sign-in: listing the tools does not show whether calling them is
    /// refused. Looks for the provider of one that holds no sign-in, and
    /// keeps what a tool call showed.
    async fn reached_by_itself(&self, mcp: &mut Mcp, held_token: bool) -> ProbeOutcome {
        if !held_token {
            match self.offers_oauth(mcp).await {
                Some(true) => {
                    mcp.oauth_support.get_or_insert(McpOauthSupport::Offered);
                }
                // A server that stopped offering a sign-in. One that refused
                // a call need not publish the metadata where it is looked for.
                Some(false) if mcp.oauth_support == Some(McpOauthSupport::Offered) => {
                    mcp.oauth_support = None;
                }
                Some(false) | None => {}
            }
        }
        if mcp.oauth_support != Some(McpOauthSupport::Challenged) {
            return ProbeOutcome::Reached;
        }
        let health = mcp.health();
        ProbeOutcome::SignInRefused {
            held_token,
            reason: health
                .reason()
                .filter(|_| health.awaits_sign_in())
                .unwrap_or("The MCP server lists its tools, but refused a tool call with the saved sign-in (HTTP 401). Re-authorize this MCP.")
                .to_owned(),
        }
    }

    /// Listing built-in tools is local, so health comes from one authenticated
    /// provider request instead. `None` as for
    /// [`probe_connection`](Self::probe_connection).
    async fn probe_builtin(&self, mcp: &mut Mcp, held_token: bool) -> Option<ProbeOutcome> {
        Some(match self.verify_builtin(mcp).await {
            Ok(()) => ProbeOutcome::Reached,
            Err(error) if error.is_superseded() => return None,
            Err(error) if !self.fails_saved_sign_in(mcp, &error).await => return None,
            // Connect only repairs an OAuth sign-in. A rejected password is
            // an error to fix in the form.
            Err(error)
                if error.is_builtin_authorization_error()
                    && self
                        .builtin_mcp(mcp.builtin_key.as_deref())
                        .is_some_and(|definition| definition.oauth().is_some()) =>
            {
                ProbeOutcome::SignInRefused {
                    held_token,
                    reason: self.diagnostic(&error, mcp),
                }
            }
            Err(error) => ProbeOutcome::Failed(self.diagnostic(&error, mcp)),
        })
    }

    /// What connecting to an HTTP or npm MCP found. `None`: a renewal of its
    /// sign-in was dropped or failed and the MCP changed meanwhile, which
    /// says nothing of the MCP as it is now.
    async fn probe_connection(&self, mcp: &mut Mcp, held_token: bool) -> Option<ProbeOutcome> {
        Some(match self.probe(mcp).await {
            Err(error) if error.is_superseded() => return None,
            Err(error) if !self.fails_saved_sign_in(mcp, &error).await => return None,
            Ok(_) if mcp.transport == McpTransport::Http && mcp.auth_type == McpAuthType::Auto => {
                self.reached_by_itself(mcp, held_token).await
            }
            Ok(_) => ProbeOutcome::Reached,
            // Only an MCP that signs in by itself can be given a sign-in by
            // Connect. A static credential that is refused is an error to
            // fix in the form.
            Err(error)
                if mcp.transport == McpTransport::Http
                    && mcp.auth_type == McpAuthType::Auto
                    && error.is_sign_in_refused() =>
            {
                ProbeOutcome::SignInRefused {
                    held_token,
                    reason: self.refused_sign_in_reason(mcp, &error),
                }
            }
            Err(error) => ProbeOutcome::Failed(self.diagnostic(&error, mcp)),
        })
    }

    /// Test the connection to an MCP and save what was found
    /// ([`Mcp::mark_probed`]): its status, the reason when it cannot be used,
    /// and whether it waits for an OAuth authorization.
    ///
    /// The result is saved only if the MCP is still what the test started
    /// from ([`Mcp::save_probe_result`]): one that was edited, signed in
    /// again or signed out while the test ran is read again instead, and
    /// keeps what that change left. A test of a stale copy is dropped the
    /// same way.
    ///
    /// Fails only when the row cannot be saved.
    pub async fn test_and_update_status(&self, mcp: &mut Mcp) -> Result<(), UpstreamError> {
        let basis = mcp.probe_basis();
        let held_token = self.holds_access_token(mcp);
        let outcome = if mcp.transport == McpTransport::Builtin {
            self.probe_builtin(mcp, held_token).await
        } else {
            self.probe_connection(mcp, held_token).await
        };
        let Some(outcome) = outcome else {
            return Ok(());
        };
        mcp.mark_probed(outcome);
        let basis = basis.after_renewal(mcp);
        if !mcp.save_probe_result(&*self.core.db, &basis).await? {
            tracing::debug!(
                mcp_id = mcp.id,
                "Dropped the result of a test of an MCP that changed while it ran"
            );
            // Gone meanwhile: nothing is left to report on.
            let _ = self.reload(mcp).await;
        }
        Ok(())
    }
}

/// The longest URL of protected resource metadata that is kept.
const MAX_RESOURCE_METADATA_URL_BYTES: usize = 2048;

/// A tool call that a server answered HTTP 401 after the handshake.
struct ToolChallenge<'a> {
    tool_name: &'a str,
    /// Where the answer said the protected resource metadata is.
    resource_metadata_url: Option<Url>,
}

/// What a call showed is not saved when the MCP changed while it ran. The
/// call has its answer either way.
fn log_call_outcome(mcp_id: i64, saved: Result<bool, sqlx::Error>) {
    if let Err(error) = saved {
        tracing::warn!(%error, mcp_id, "Could not save what a tool call showed");
    }
}

/// How many tools each MCP listed the last time it was asked, by MCP id,
/// with the turn of the listing that said so: a listing that started before
/// another, and finished after it, does not replace what it found.
#[derive(Debug, Default)]
pub(crate) struct ToolCounts {
    turns: u64,
    counts: HashMap<i64, (u64, Option<usize>)>,
}

impl ToolCounts {
    fn start(&mut self) -> u64 {
        self.turns += 1;
        self.turns
    }

    fn finish(&mut self, mcp_id: i64, turn: u64, count: Option<usize>) {
        match self.counts.get(&mcp_id) {
            Some((latest, _)) if *latest > turn => {}
            _ => {
                self.counts.insert(mcp_id, (turn, count));
            }
        }
    }

    fn known(&self) -> HashMap<i64, usize> {
        self.counts
            .iter()
            .filter_map(|(id, (_, count))| count.map(|count| (*id, count)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listing_that_started_earlier_does_not_replace_a_later_one() {
        let mut counts = ToolCounts::default();
        let slow = counts.start();
        let fast = counts.start();
        counts.finish(1, fast, Some(3));
        counts.finish(1, slow, Some(9));
        assert_eq!(counts.known().get(&1), Some(&3));
        // A later failure says nothing is known any more.
        let failed = counts.start();
        counts.finish(1, failed, None);
        assert_eq!(counts.known().get(&1), None);
        counts.finish(2, counts.turns, Some(1));
        counts.counts.remove(&2);
        assert!(counts.known().is_empty());
    }

    #[test]
    fn splits_a_name_at_its_first_separator() {
        let long = "x".repeat(4000);
        for (name, slug, tool_name) in [
            ("weather__get_forecast", "weather", "get_forecast"),
            ("weather__get__forecast", "weather", "get__forecast"),
            ("weather___get_forecast", "weather", "_get_forecast"),
            ("_weather__get_forecast", "_weather", "get_forecast"),
            ("weather__", "weather", ""),
            (" __tool", " ", "tool"),
            ("Not A Slug__tool", "Not A Slug", "tool"),
            ("multi\nline__tool\nname", "multi\nline", "tool\nname"),
            (format!("{long}__tool").as_str(), long.as_str(), "tool"),
        ] {
            assert_eq!(
                parse_namespaced_tool(name),
                Some(NamespacedToolName {
                    slug: slug.to_owned(),
                    tool_name: tool_name.to_owned(),
                }),
                "{name:?}"
            );
            assert_eq!(
                NAMESPACED_TOOL_VALIDATOR
                    .validate(&Value::from(name))
                    .unwrap(),
                serde_json::json!({ "slug": slug, "toolName": tool_name })
            );
            assert_eq!(namespace_tool(slug, tool_name), name);
        }
    }

    #[test]
    fn refuses_a_name_without_a_separator_or_without_a_slug_before_it() {
        for name in [
            "",
            " ",
            "_",
            "__",
            "___",
            "__tool",
            "___tool",
            "__weather__tool",
            "weather",
            "weather_tool",
            "weather_",
        ] {
            assert_eq!(parse_namespaced_tool(name), None, "{name:?}");
        }
        // Values that stand where a string is expected without being one.
        use serde_json::json;
        for name in [
            json!(null),
            json!(0),
            json!(1),
            json!(true),
            json!(["issues"]),
            json!([]),
            json!({}),
            json!({ "slug": "issues" }),
        ] {
            assert!(NAMESPACED_TOOL_VALIDATOR.validate(&name).is_err(), "{name}");
        }
        assert!(NAMESPACED_TOOL_VALIDATOR.validate(None::<&Value>).is_err());
    }
}
