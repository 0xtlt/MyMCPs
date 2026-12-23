//! HTTP MCPs: the connection the gateway opens to one for each request, with
//! the credentials saved for it. Tool calls may share a session across
//! connections: see `http_sessions`.

use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use futures::StreamExt;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use mymcps_core::crypto::{Encryption, sha256_hex};
use mymcps_core::models::{Mcp, McpAuthType};
use mymcps_core::redaction::{
    carries_escaped_credentials, mentions, sanitize_mcp_diagnostic, sanitize_mcp_diagnostic_with,
    url_carries_credentials,
};
use mymcps_mcp::client::{
    BoxError, Client, ClientError, HttpRequest, HttpResponse, HttpSend, HttpSession,
    StreamableHttpClientTransport, StreamableHttpClientTransportOptions, Transport, TransportError,
};
use mymcps_mcp::{Implementation, McpError};
use mymcps_mcp_auth::{advertised_resource_metadata, extract_www_authenticate_params};
use mymcps_net::{FetchRequest, Fetcher, UpstreamResponseLimits, parse_http_url};
use mymcps_vine::js;
use serde::Serialize;
use serde_json::{Value, json};
use url::Url;

use crate::Upstream;
use crate::allowlisted_client::{mcp_client_info_for_url, upstream_identity_headers};
use crate::error::UpstreamError;

/// A tool as an upstream MCP lists it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpstreamTool {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "inputSchema")]
    pub input_schema: Value,
}

impl From<&mymcps_mcp::Tool> for UpstreamTool {
    fn from(tool: &mymcps_mcp::Tool) -> Self {
        Self {
            name: tool.name().to_owned(),
            description: tool.description().map(str::to_owned),
            input_schema: tool.input_schema().clone(),
        }
    }
}

/// An HTTP MCP that answered the MCP handshake.
pub struct ConnectedHttpUpstream {
    pub client: Client,
    pub transport: StreamableHttpClientTransport,
    unauthorized: Arc<Mutex<Option<UnauthorizedResponse>>>,
}

impl ConnectedHttpUpstream {
    /// Connection teardown is best-effort. Nothing is sent: the session is
    /// not terminated.
    pub async fn close(&self) {
        self.client.close().await;
        self.transport.close().await;
    }

    /// The failure of a request, without the session id a server may quote.
    ///
    /// The secrets of the MCP go with it, though callers redact them too:
    /// once the id is gone, a secret it was a part of is not recognised.
    pub(crate) fn failure(
        &self,
        encryption: &Encryption,
        mcp: &Mcp,
        error: ClientError,
    ) -> UpstreamError {
        let session_ids = self.transport.session_ids();
        let said = error.to_string();
        if !session_ids.iter().any(|id| mentions(&said, id)) {
            return error.into();
        }
        let redact = |message: &str| redact_quote(encryption, mcp, &session_ids, message);
        match error {
            ClientError::Transport(TransportError::StreamableHttp { code, message }) => {
                ClientError::from(TransportError::StreamableHttp {
                    code,
                    message: redact(&message),
                })
                .into()
            }
            ClientError::Mcp(error) => {
                ClientError::from(McpError::new(error.code, redact(&error.message))).into()
            }
            _ => UpstreamError::other(redact(&said)),
        }
    }

    /// What the server said if it answered 401, once.
    fn take_unauthorized(&self) -> Option<UnauthorizedResponse> {
        self.unauthorized
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

const REDACTED: &str = "[REDACTED]";

/// What a server said, without the credentials of the MCP nor the ids of its
/// sessions, and cut to [`QUOTED_RESPONSE_CHARS`]. They are looked for
/// together, in the text as the server wrote it: an id can be a few
/// characters that are also in a secret, or overlap one.
fn redact_quote(encryption: &Encryption, mcp: &Mcp, session_ids: &[String], said: &str) -> String {
    let session_ids = || session_ids.iter().map(String::as_str);
    if carries_escaped_credentials(encryption, said, mcp, session_ids()) {
        return REDACTED.to_owned();
    }
    sanitize_mcp_diagnostic_with(encryption, said, mcp, QUOTED_RESPONSE_CHARS, session_ids())
}

/// Where the requests to an HTTP MCP go, and what they carry.
pub(crate) struct HttpTarget {
    endpoint: Url,
    fetcher: Fetcher,
    headers: HeaderMap,
    client_info: Implementation,
    fingerprint: String,
}

impl HttpTarget {
    /// A digest of everything that decides which server is reached, and as
    /// whom: equal for two targets only when a session opened through one may
    /// be used through the other.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    fn connection(&self) -> ConnectedHttpUpstream {
        let unauthorized: Arc<Mutex<Option<UnauthorizedResponse>>> = Arc::default();
        ConnectedHttpUpstream {
            client: Client::new(self.client_info.clone()),
            transport: StreamableHttpClientTransport::with_options(
                self.endpoint.clone(),
                Arc::new(DiagnosticFetch {
                    fetcher: self.fetcher.clone(),
                    unauthorized: Arc::clone(&unauthorized),
                }),
                StreamableHttpClientTransportOptions {
                    headers: self.headers.clone(),
                    ..Default::default()
                },
            ),
            unauthorized,
        }
    }

    /// A connection that goes on with a session. Nothing is sent yet.
    pub async fn resume(
        &self,
        session: &HttpSession,
    ) -> Result<ConnectedHttpUpstream, UpstreamError> {
        let connected = self.connection();
        connected
            .client
            .resume(connected.transport.clone(), session)
            .await?;
        Ok(connected)
    }
}

/// See [`HttpTarget::fingerprint`]. The credentials are in the headers. The
/// generation tells a sign-in that was cleared and made again.
fn fingerprint(mcp: &Mcp, endpoint: &Url, tailnet: Option<&str>, headers: &HeaderMap) -> String {
    let mut sent: Vec<(&str, &[u8])> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_bytes()))
        .collect();
    sent.sort_unstable();
    sha256_hex(
        &json!([
            endpoint.as_str(),
            tailnet,
            mcp.team_id,
            mcp.auth_type,
            mcp.oauth_generation,
            sent,
        ])
        .to_string(),
    )
}

/// The most characters of a response that are looked at to quote it, once
/// the secrets in it are gone.
const QUOTED_RESPONSE_CHARS: usize = 8 * 1024;

/// What a server said when it answered 401, as it said it: the body is only
/// bounded by what the fetch reads of an error. It can quote secrets.
#[derive(Clone, Default)]
struct UnauthorizedResponse {
    body: String,
    www_authenticate: String,
    /// Where `WWW-Authenticate` says the protected resource metadata is.
    resource_metadata_url: Option<Url>,
    /// Every such URL any of its challenges names, `None` for what is not a
    /// URL and so cannot be looked at.
    advertised_metadata_urls: Vec<Option<Url>>,
}

impl UnauthorizedResponse {
    /// What the server said, as one redacted sentence. The secrets go before
    /// anything is cut or compacted: a part of one is not recognised.
    fn diagnostic(&self, encryption: &Encryption, mcp: &Mcp, session_ids: &[String]) -> String {
        let quoted = |value: &str, carries_credentials: bool| {
            if carries_credentials {
                return REDACTED.to_owned();
            }
            compact_diagnostic(Some(&redact_quote(encryption, mcp, session_ids, value)))
        };
        // A URL that would not be requested is not quoted either, whichever
        // challenge names it, and the body can repeat it, escaped in any way.
        let carries_credentials = |url: &Url| url_carries_credentials(encryption, url, mcp);
        let rejected = self
            .resource_metadata_url
            .as_ref()
            .is_some_and(carries_credentials)
            || self
                .advertised_metadata_urls
                .iter()
                .any(|url| url.as_ref().is_none_or(carries_credentials));
        let body = quoted(&self.body, rejected && !self.body.is_empty());
        let www_authenticate = quoted(&self.www_authenticate, rejected);
        let context: Vec<String> = [
            (!body.is_empty()).then(|| format!("Response: {body}")),
            (!www_authenticate.is_empty()).then(|| format!("WWW-Authenticate: {www_authenticate}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        let diagnostic = if context.is_empty() {
            "MCP server returned HTTP 401 Unauthorized.".to_owned()
        } else {
            format!("MCP server returned HTTP 401. {}", context.join(" | "))
        };
        sanitize_mcp_diagnostic(encryption, &diagnostic, mcp)
    }
}

/// The first `units` UTF-16 code units of a text, as `String.prototype.slice`
/// counts them. A character that would be cut in two is left out.
fn utf16_prefix(text: &str, units: usize) -> &str {
    let mut taken = 0;
    for (index, character) in text.char_indices() {
        taken += character.len_utf16();
        if taken > units {
            return &text[..index];
        }
    }
    text
}

fn compact_diagnostic(value: Option<&str>) -> String {
    const LIMIT: usize = 240;
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return String::new();
    };
    let mut compacted = String::with_capacity(value.len());
    let mut in_whitespace = false;
    for character in value.chars() {
        if js::is_whitespace(character) {
            if !in_whitespace {
                compacted.push(' ');
            }
            in_whitespace = true;
        } else {
            compacted.push(character);
            in_whitespace = false;
        }
    }
    let compacted = js::trim(&compacted);
    if js::utf16_len(compacted) > LIMIT {
        format!("{}…", utf16_prefix(compacted, LIMIT - 1))
    } else {
        compacted.to_owned()
    }
}

/// The fetch the MCP transport sends its requests through. It follows
/// redirects within the origin, limits what it reads, and remembers what a
/// server said when it answered 401.
struct DiagnosticFetch {
    fetcher: Fetcher,
    unauthorized: Arc<Mutex<Option<UnauthorizedResponse>>>,
}

#[async_trait]
impl HttpSend for DiagnosticFetch {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, BoxError> {
        let mut fetch = FetchRequest::new(request.method, request.url);
        fetch.headers = request.headers;
        fetch.body = request.body;
        let mut response = self
            .fetcher
            .fetch_with_same_origin_redirects(
                fetch,
                "MCP endpoint",
                UpstreamResponseLimits::default(),
            )
            .await?;

        if response.status() == http::StatusCode::UNAUTHORIZED {
            // The body is kept once read, so the transport still gets it.
            let body = response.text().await.unwrap_or_default();
            let details = UnauthorizedResponse {
                body,
                www_authenticate: response.header("WWW-Authenticate").unwrap_or_default(),
                resource_metadata_url: extract_www_authenticate_params(response.headers())
                    .resource_metadata_url,
                advertised_metadata_urls: advertised_resource_metadata(response.headers())
                    .iter()
                    .map(|written| response.url().join(written).ok())
                    .collect(),
            };
            *self
                .unauthorized
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(details);
        }

        Ok(HttpResponse {
            status: response.status(),
            headers: response.headers().clone(),
            body: Box::pin(
                response
                    .into_stream()
                    .map(|chunk| chunk.map_err(BoxError::from)),
            ),
        })
    }
}

/// A header value as `new Headers()` takes it, or the `TypeError` it throws
/// for one it cannot hold. The error quotes the value as Node does: callers
/// redact the secrets of the MCP from it.
fn header_value(value: &str) -> Result<HeaderValue, UpstreamError> {
    let mut bytes = Vec::with_capacity(value.len());
    for (index, unit) in value.encode_utf16().enumerate() {
        match u8::try_from(unit) {
            Ok(byte) => bytes.push(byte),
            Err(_) => {
                return Err(UpstreamError::other(format!(
                    "Cannot convert argument to a ByteString because the character at index {index} has a value of {unit} which is greater than 255."
                )));
            }
        }
    }
    let is_http_whitespace = |byte: &u8| matches!(byte, b'\t' | b'\n' | b'\r' | b' ');
    let start = bytes
        .iter()
        .position(|byte| !is_http_whitespace(byte))
        .unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|byte| !is_http_whitespace(byte))
        .map_or(start, |last| last + 1);
    let normalized = &bytes[start..end];
    if normalized
        .iter()
        .any(|byte| matches!(byte, 0 | b'\n' | b'\r'))
    {
        let written: String = normalized.iter().map(|byte| char::from(*byte)).collect();
        return Err(UpstreamError::other(format!(
            "Headers.append: \"{written}\" is an invalid header value."
        )));
    }
    // What is left is a value `Headers` holds and the HTTP client then
    // refuses to send, which `fetch` reports as a request that failed.
    HeaderValue::from_bytes(normalized).map_err(|_| UpstreamError::other("fetch failed"))
}

/// The headers of every request to the MCP, as the `Headers` the Node app
/// built from them: names are case-insensitive, and two values of one name
/// are joined.
fn header_map(entries: &[(String, String)]) -> Result<HeaderMap, UpstreamError> {
    let mut headers = HeaderMap::new();
    for (name, value) in entries {
        let header = HeaderName::from_bytes(name.as_bytes()).map_err(|_| {
            UpstreamError::other(format!(
                "Headers.append: \"{name}\" is an invalid header name."
            ))
        })?;
        let value = header_value(value)?;
        let value = match headers.get(&header) {
            Some(existing) => {
                let mut joined = existing.as_bytes().to_vec();
                joined.extend_from_slice(b", ");
                joined.extend_from_slice(value.as_bytes());
                HeaderValue::from_bytes(&joined)
                    .map_err(|_| UpstreamError::other("fetch failed"))?
            }
            None => value,
        };
        headers.insert(header, value);
    }
    Ok(headers)
}

impl Upstream {
    fn build_auth_headers(&self, mcp: &Mcp) -> Vec<(String, String)> {
        let mut headers = Vec::new();
        let decrypt = |column: &Option<String>| self.core.decrypt_secret(column.as_deref());

        match mcp.auth_type {
            McpAuthType::Bearer => {
                if let Some(token) = decrypt(&mcp.auth_bearer) {
                    headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
                }
            }
            McpAuthType::Header => {
                let name = mcp
                    .auth_header_name
                    .as_deref()
                    .filter(|name| !name.is_empty());
                if let (Some(name), Some(value)) = (name, decrypt(&mcp.auth_header_value)) {
                    headers.push((name.to_owned(), value));
                }
            }
            McpAuthType::Auto => {
                if let Some(token) = decrypt(&mcp.oauth_access_token) {
                    // OAuth token type names are case-insensitive, but some upstreams (including
                    // the provider behind Notion MCP) parse the Bearer scheme case-sensitively.
                    headers.push(("Authorization".to_owned(), format!("Bearer {token}")));
                }
            }
        }

        headers
    }

    /// Auth headers plus the spoofed client identity for allowlisted MCP
    /// hosts, by name, in the order they are set.
    pub fn build_upstream_headers(&self, mcp: &Mcp) -> Vec<(String, String)> {
        let mut headers: Vec<(String, String)> = upstream_identity_headers(mcp.http_url.as_deref())
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        for (name, value) in self.build_auth_headers(mcp) {
            // The same name, written the same way, replaces the identity header.
            match headers.iter_mut().find(|(existing, _)| *existing == name) {
                Some(header) => header.1 = value,
                None => headers.push((name, value)),
            }
        }
        headers
    }

    /// Open a connection to an HTTP MCP and run the MCP handshake, after
    /// renewing its OAuth access token if it is about to expire.
    ///
    /// `mcp` is the row as it is after that renewal.
    pub async fn connect_http_upstream(
        &self,
        mcp: &mut Mcp,
    ) -> Result<ConnectedHttpUpstream, UpstreamError> {
        let target = self.http_target(mcp).await?;
        self.open_http_session(&target, mcp).await
    }

    /// Where the requests to an HTTP MCP go and what they carry now, after
    /// renewing its OAuth access token if it is about to expire.
    pub(crate) async fn http_target(&self, mcp: &mut Mcp) -> Result<HttpTarget, UpstreamError> {
        let has_access_token = mcp
            .oauth_access_token
            .as_deref()
            .is_some_and(|token| !token.is_empty());
        if mcp.auth_type == McpAuthType::Auto && has_access_token {
            self.refresh_oauth_access_token(mcp).await?;
        }

        // Refresh reloads the model. Resolve the destination and credentials from the
        // same current configuration, never pair fresh credentials with an old URL.
        let Some(http_url) = mcp.http_url.as_deref().filter(|url| !url.is_empty()) else {
            return Err(UpstreamError::other("HTTP MCP is missing a URL"));
        };
        let endpoint = parse_http_url(http_url, "MCP URL")?;
        let route = self.tailnet_route(mcp, &endpoint).await?;
        let headers = header_map(&self.build_upstream_headers(mcp))?;
        let tailnet = route.as_ref().map(|route| route.tailnet.as_str());
        Ok(HttpTarget {
            fingerprint: fingerprint(mcp, &endpoint, tailnet, &headers),
            client_info: mcp_client_info_for_url(Some(http_url)),
            fetcher: route.map_or_else(|| self.fetcher.clone(), |route| route.fetcher),
            endpoint,
            headers,
        })
    }

    /// Run the MCP handshake.
    pub(crate) async fn open_http_session(
        &self,
        target: &HttpTarget,
        mcp: &Mcp,
    ) -> Result<ConnectedHttpUpstream, UpstreamError> {
        let connected = target.connection();
        let opened = connected.client.connect(connected.transport.clone()).await;
        match opened {
            Ok(()) => Ok(connected),
            Err(error) => Err(match connected.take_unauthorized() {
                Some(details) => UpstreamError::Unauthorized(details.diagnostic(
                    &self.core.encryption,
                    mcp,
                    &connected.transport.session_ids(),
                )),
                None => connected.failure(&self.core.encryption, mcp, error),
            }),
        }
    }

    /// The failure of a tool call that the server answered HTTP 401, with
    /// what it said, and where it said its protected resource metadata is.
    pub(crate) fn unauthorized_call(
        &self,
        connected: &ConnectedHttpUpstream,
        mcp: &Mcp,
    ) -> (UpstreamError, Option<Url>) {
        let details = connected.take_unauthorized().unwrap_or_default();
        let session_ids = connected.transport.session_ids();
        (
            UpstreamError::Unauthorized(details.diagnostic(
                &self.core.encryption,
                mcp,
                &session_ids,
            )),
            details.resource_metadata_url,
        )
    }

    /// The tools of an HTTP MCP: connect, ask, close.
    pub async fn list_http_tools(&self, mcp: &mut Mcp) -> Result<Vec<UpstreamTool>, UpstreamError> {
        let connected = self.connect_http_upstream(mcp).await?;
        let result = connected.client.list_tools().await;
        connected.close().await;
        let listed =
            result.map_err(|error| connected.failure(&self.core.encryption, mcp, error))?;
        Ok(listed.tools.iter().map(UpstreamTool::from).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compacts_what_a_server_said_into_one_short_line() {
        assert_eq!(compact_diagnostic(None), "");
        assert_eq!(compact_diagnostic(Some("")), "");
        assert_eq!(compact_diagnostic(Some(" \n\t ")), "");
        assert_eq!(
            compact_diagnostic(Some(
                "  {\n  \"error\":\t\"invalid_token\"\u{a0}\u{feff}}\r\n"
            )),
            "{ \"error\": \"invalid_token\" }"
        );

        let exact = "x".repeat(240);
        assert_eq!(compact_diagnostic(Some(&exact)), exact);
        let long = "x".repeat(241);
        assert_eq!(
            compact_diagnostic(Some(&long)),
            format!("{}…", "x".repeat(239))
        );
        // Lengths are counted as JavaScript counts them.
        let astral = "😀".repeat(121);
        assert_eq!(
            compact_diagnostic(Some(&astral)),
            format!("{}…", "😀".repeat(119))
        );
    }

    #[test]
    fn redacts_a_response_before_it_is_cut_or_compacted() {
        let encryption = Encryption::new(mymcps_core::config::TEST_APP_KEY);
        // Cut by the limit of a quote, and broken by the whitespace it
        // collapses.
        for (secret, filler) in [
            ("opaque-access-token-value", 230),
            ("pass  phrase\twith   spaces", 0),
        ] {
            let mcp = Mcp {
                oauth_access_token: mymcps_core::secrets::encrypt_secret(&encryption, Some(secret)),
                ..Default::default()
            };
            let said = format!("{}{secret} refused", "x".repeat(filler));
            let response = UnauthorizedResponse {
                body: said.clone(),
                www_authenticate: format!("Bearer realm={said}"),
                ..Default::default()
            };
            let diagnostic = response.diagnostic(&encryption, &mcp, &[]);
            for part in ["opaque", "pass", "phrase"] {
                assert!(!diagnostic.contains(part), "{part} in {diagnostic}");
            }
            assert!(diagnostic.contains("[REDACT"), "{diagnostic}");
        }
    }

    #[test]
    fn a_session_id_never_hides_a_part_of_a_secret() {
        let encryption = Encryption::new(mymcps_core::config::TEST_APP_KEY);
        let secret = "fake-left-k7-right";
        let mcp = Mcp {
            auth_bearer: mymcps_core::secrets::encrypt_secret(&encryption, Some(secret)),
            ..Default::default()
        };
        // In the secret, across either of its ends, equal to it, a part of
        // the mark, and a part of what announces a credential.
        for id in [
            "k7",
            "right-and-session",
            "session-fake",
            secret,
            "RED",
            "e",
            "Bearer",
            "token",
        ] {
            let said = format!(
                "refused {secret} right-and-session session-{secret}-and-session \
                 {id}; Bearer unsaved-1 token=unsaved-2 end"
            );
            let response = UnauthorizedResponse {
                body: said.clone(),
                www_authenticate: format!("Basic realm=\"{said}\""),
                ..Default::default()
            };
            let ids = [id.to_owned()];
            for shown in [
                redact_quote(&encryption, &mcp, &ids, &said),
                response.diagnostic(&encryption, &mcp, &ids),
            ] {
                for part in ["fake", "left", "k7", "unsaved", "nsav"] {
                    assert!(!shown.contains(part), "{id}: {part} in {shown}");
                }
                assert!(shown.contains(REDACTED), "{id}: {shown}");
            }
        }
        // Around an id that is escaped, nothing is kept.
        assert_eq!(
            redact_quote(&encryption, &mcp, &["fake/id".to_owned()], "no fake%2fid"),
            REDACTED
        );
    }

    #[test]
    fn builds_headers_as_the_headers_class_does() {
        let entry = |name: &str, value: &str| (name.to_owned(), value.to_owned());

        let headers = header_map(&[
            entry("User-Agent", "codex-mcp-client/0.0.0"),
            entry("user-agent", "custom"),
            entry("X-Api-Key", " padded\r\n"),
            entry("X-Latin", "caf\u{e9}"),
        ])
        .unwrap();
        assert_eq!(headers["user-agent"], "codex-mcp-client/0.0.0, custom");
        assert_eq!(headers["x-api-key"], "padded");
        assert_eq!(headers["x-latin"].as_bytes(), b"caf\xe9");

        let message =
            |name: &str, value: &str| header_map(&[entry(name, value)]).unwrap_err().to_string();
        assert_eq!(
            message("bad name", "x"),
            "Headers.append: \"bad name\" is an invalid header name."
        );
        assert_eq!(
            message("", "x"),
            "Headers.append: \"\" is an invalid header name."
        );
        assert_eq!(
            message("Authorization", "Bearer a\nb"),
            "Headers.append: \"Bearer a\nb\" is an invalid header value."
        );
        // The value is quoted as it was normalized.
        assert_eq!(
            message("X-Api-Key", " \n a\0b \r"),
            "Headers.append: \"a\0b\" is an invalid header value."
        );
        assert_eq!(
            message("Authorization", "Bearer \u{20ac}"),
            "Cannot convert argument to a ByteString because the character at index 7 has a value of 8364 which is greater than 255."
        );
        assert_eq!(message("Authorization", "Bearer a\u{1}b"), "fetch failed");
    }
}
