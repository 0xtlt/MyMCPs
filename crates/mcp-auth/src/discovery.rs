//! Finding the authorization server of an MCP server: RFC 9728 protected
//! resource metadata, then RFC 8414 or OpenID Connect Discovery metadata of
//! the authorization server it names (`client/auth.js`).

use bytes::Bytes;
use http::header::{ACCEPT, HeaderName, WWW_AUTHENTICATE};
use http::{HeaderMap, HeaderValue, Method};
use url::Url;

use crate::errors::{Error, MetadataDocument};
use crate::http::{
    HttpFetch, HttpFetchError, HttpRequest, HttpResponse, fetch_within_origin, header_fields,
    resolve,
};
use crate::json;
use crate::types::{
    AuthorizationServerMetadata, OAuthMetadata, OAuthProtectedResourceMetadata,
    OpenIdProviderDiscoveryMetadata,
};

/// `LATEST_PROTOCOL_VERSION` of the SDK, sent as `MCP-Protocol-Version` with
/// every discovery request.
pub const LATEST_PROTOCOL_VERSION: &str = "2025-11-25";

const MCP_PROTOCOL_VERSION: HeaderName = HeaderName::from_static("mcp-protocol-version");

fn protocol_version(requested: Option<HeaderValue>) -> HeaderValue {
    requested.unwrap_or(HeaderValue::from_static(LATEST_PROTOCOL_VERSION))
}

/// What a 401 response says about the authorization it wants.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WwwAuthenticateParams {
    /// Where the protected resource metadata is, when the server says so.
    pub resource_metadata_url: Option<Url>,
    pub scope: Option<String>,
    pub error: Option<String>,
}

/// Extract `resource_metadata`, `scope`, and `error` from the `Bearer`
/// challenge of the `WWW-Authenticate` header of a response.
///
/// The SDK only reads a header that starts with that challenge. A server may
/// name other schemes before it, in the same field or in one of its own.
pub fn extract_www_authenticate_params(headers: &HeaderMap) -> WwwAuthenticateParams {
    let challenge = bearer_challenge(headers);
    WwwAuthenticateParams {
        // An invalid URL is ignored.
        resource_metadata_url: www_authenticate_field(&challenge, "resource_metadata")
            .and_then(|url| Url::parse(&url).ok()),
        scope: www_authenticate_field(&challenge, "scope"),
        error: www_authenticate_field(&challenge, "error"),
    }
}

/// Every `resource_metadata` the `WWW-Authenticate` fields name, in the
/// challenges of any scheme, as it is written. It is for looking at what a
/// response says: discovery only follows the one of
/// [`extract_www_authenticate_params`].
pub fn advertised_resource_metadata(headers: &HeaderMap) -> Vec<String> {
    const NAME: &str = "resource_metadata";
    let mut advertised = Vec::new();
    for field in header_fields(headers, WWW_AUTHENTICATE) {
        // ASCII only, so the offsets are those of the field.
        let lowercased = field.to_ascii_lowercase();
        for (start, _) in lowercased.match_indices(NAME) {
            let rest = field[start + NAME.len()..].trim_start_matches([' ', '\t']);
            let Some(value) = rest.strip_prefix('=') else {
                continue;
            };
            let value = value.trim_start_matches([' ', '\t']);
            let value = match value.strip_prefix('"') {
                Some(quoted) => unquoted(quoted),
                None => value
                    .chars()
                    .take_while(|&character| character != ',' && !is_regexp_space(character))
                    .collect(),
            };
            if !value.is_empty() {
                advertised.push(value);
            }
        }
    }
    advertised
}

/// What a quoted string says, from after its opening quote: to the closing
/// one, or to the end when there is none.
fn unquoted(quoted: &str) -> String {
    let mut value = String::new();
    let mut characters = quoted.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => break,
            '\\' => value.extend(characters.next()),
            _ => value.push(character),
        }
    }
    value
}

/// What the `WWW-Authenticate` fields say in their `Bearer` challenge, as
/// the SDK reads a header that holds nothing else. Empty when there is none.
///
/// Of several it is one, never parts of each: the first that says where the
/// protected resource metadata is, or else the first.
fn bearer_challenge(headers: &HeaderMap) -> String {
    let mut challenges: Vec<String> = Vec::new();
    let mut of_bearer = false;
    for field in header_fields(headers, WWW_AUTHENTICATE) {
        for element in list_elements(&field) {
            if starts_challenge(element) {
                of_bearer = starts_bearer_challenge(element);
                if of_bearer {
                    challenges.push(element.to_owned());
                }
            } else if of_bearer && let Some(challenge) = challenges.last_mut() {
                challenge.push_str(", ");
                challenge.push_str(element);
            }
        }
    }
    let selected = challenges
        .iter()
        .position(|challenge| www_authenticate_field(challenge, "resource_metadata").is_some())
        .unwrap_or(0);
    challenges.into_iter().nth(selected).unwrap_or_default()
}

/// Whether an element of the list starts the challenge of a scheme: a token
/// that no `=` follows, so that it is not the name of a parameter.
fn starts_challenge(element: &str) -> bool {
    let rest = element.trim_start_matches(|character: char| {
        character.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(character)
    });
    rest.len() < element.len() && !rest.trim_start_matches([' ', '\t']).starts_with('=')
}

/// The elements of a comma-separated header. A comma in quotes separates
/// nothing.
fn list_elements(field: &str) -> Vec<&str> {
    let mut quoted = false;
    let mut escaped = false;
    field
        .split(|character| {
            let separates = character == ',' && !quoted;
            if character == '"' && !escaped {
                quoted = !quoted;
            }
            escaped = quoted && !escaped && character == '\\';
            separates
        })
        .map(|element| element.trim_matches([' ', '\t']))
        .collect()
}

/// `Bearer` and its first parameter, one or more spaces apart. A parameter
/// that is named `bearer` is not one.
fn starts_bearer_challenge(element: &str) -> bool {
    starts_challenge(element)
        && element.split_once(' ').is_some_and(|(scheme, parameters)| {
            scheme.eq_ignore_ascii_case("bearer") && !parameters.trim_start_matches(' ').is_empty()
        })
}

/// The first `name="value"` or `name=value` of the header, wherever the name
/// appears: the SDK looks for it with the expression
/// `name=(?:"([^"]+)"|([^\s,]+))`.
fn www_authenticate_field(header: &str, name: &str) -> Option<String> {
    let characters: Vec<char> = header.chars().collect();
    let prefix: Vec<char> = name.chars().chain(['=']).collect();
    for start in 0..characters.len() {
        if !characters[start..].starts_with(&prefix) {
            continue;
        }
        let value = &characters[start + prefix.len()..];
        if value.first() == Some(&'"') {
            let quoted = &value[1..];
            if let Some(end) = quoted.iter().position(|&character| character == '"')
                && end > 0
            {
                return Some(quoted[..end].iter().collect());
            }
        }
        let bare: String = value
            .iter()
            .take_while(|&&character| character != ',' && !is_regexp_space(character))
            .collect();
        if !bare.is_empty() {
            return Some(bare);
        }
    }
    None
}

/// `\s` of a JavaScript regular expression, among the characters a header
/// value can hold.
fn is_regexp_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{000B}' | '\u{000C}' | '\r' | ' ' | '\u{00A0}'
    )
}

/// Sends a discovery request, once more without its headers when the first
/// attempt got no response, and reports `None` when the second got none
/// either.
///
/// The SDK does this for browsers, where a request with a header the server
/// does not allow fails in the CORS preflight with a `TypeError`. `fetch`
/// rejects with a `TypeError` for every network failure in Node too, so the
/// retry and the silence are what a server that is down or does not resolve
/// gets there as well.
async fn fetch_with_cors_retry<F: HttpFetch + ?Sized>(
    fetch: &F,
    url: &Url,
    headers: HeaderMap,
) -> Result<Option<HttpResponse>, HttpFetchError> {
    let request = |headers: HeaderMap| HttpRequest {
        method: Method::GET,
        url: url.clone(),
        headers,
        body: Bytes::new(),
    };
    match fetch_within_origin(fetch, request(headers)).await {
        Ok(response) => return Ok(Some(response)),
        Err(HttpFetchError::Network(_)) => {}
        Err(error) => return Err(error),
    }
    match fetch_within_origin(fetch, request(HeaderMap::new())).await {
        Ok(response) => Ok(Some(response)),
        Err(HttpFetchError::Network(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Where and how to look for protected resource metadata.
#[derive(Debug, Clone, Default)]
pub struct ProtectedResourceMetadataOptions {
    /// Defaults to [`LATEST_PROTOCOL_VERSION`].
    pub protocol_version: Option<HeaderValue>,
    /// The URL a `WWW-Authenticate` header gave. It is then the only one
    /// tried.
    pub resource_metadata_url: Option<Url>,
}

/// Looks up RFC 9728 OAuth 2.0 Protected Resource Metadata.
///
/// The well-known URL that carries the path of the server is tried first,
/// then the one at the root when that answered with a 4xx or not at all.
pub async fn discover_oauth_protected_resource_metadata<F: HttpFetch + ?Sized>(
    fetch: &F,
    server_url: &Url,
    options: ProtectedResourceMetadataOptions,
) -> Result<OAuthProtectedResourceMetadata, Error> {
    const WELL_KNOWN: &str = "/.well-known/oauth-protected-resource";
    let mut headers = HeaderMap::new();
    headers.insert(
        MCP_PROTOCOL_VERSION,
        protocol_version(options.protocol_version),
    );

    let url = match &options.resource_metadata_url {
        Some(url) => url.clone(),
        None => {
            // Path-aware discovery first. A trailing slash is dropped to
            // avoid a double one.
            let path = server_url.path();
            let path = path.strip_suffix('/').unwrap_or(path);
            let mut url = server_url
                .join(&format!("{WELL_KNOWN}{path}"))
                .map_err(|_| Error::InvalidUrl)?;
            url.set_query(server_url.query().filter(|query| !query.is_empty()));
            url
        }
    };
    let mut response = fetch_with_cors_retry(fetch, &url, headers.clone())
        .await
        .map_err(Error::Fetch)?;

    // If path-aware discovery fails with a 4xx and we're not already at the
    // root, fall back to root discovery. No response at all falls back even
    // from the root.
    let falls_back = match &response {
        None => true,
        Some(response) => {
            !response.ok() && response.status.as_u16() < 500 && server_url.path() != "/"
        }
    };
    if options.resource_metadata_url.is_none() && falls_back {
        let root_url = server_url.join(WELL_KNOWN).map_err(|_| Error::InvalidUrl)?;
        response = fetch_with_cors_retry(fetch, &root_url, headers)
            .await
            .map_err(Error::Fetch)?;
    }

    let Some(response) = response.filter(|response| response.status.as_u16() != 404) else {
        return Err(Error::ProtectedResourceMetadataNotImplemented);
    };
    if !response.ok() {
        return Err(Error::ProtectedResourceMetadataStatus {
            status: response.status.as_u16(),
        });
    }
    let document = json::parse(&json::decode_body(&response.body))?;
    Ok(OAuthProtectedResourceMetadata::from_json(&document)?)
}

/// One location authorization server metadata may be at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryUrl {
    pub url: Url,
    pub document: MetadataDocument,
}

/// Builds a list of discovery URLs to try for authorization server metadata.
/// URLs are returned in priority order:
/// 1. OAuth metadata at the given URL
/// 2. OIDC metadata endpoints at the given URL
///
/// Only the origin and the path of the URL count. Fails with
/// [`Error::InvalidUrl`] for a URL that has no origin to resolve against.
pub fn build_discovery_urls(authorization_server_url: &Url) -> Result<Vec<DiscoveryUrl>, Error> {
    let origin = authorization_server_url.origin();
    if !origin.is_tuple() {
        return Err(Error::InvalidUrl);
    }
    let origin = Url::parse(&origin.ascii_serialization()).map_err(|_| Error::InvalidUrl)?;
    let location = |path: String, document: MetadataDocument| {
        resolve(&origin, &path)
            .map(|url| DiscoveryUrl { url, document })
            .ok_or(Error::InvalidUrl)
    };

    let path = authorization_server_url.path();
    if path == "/" {
        return Ok(vec![
            // Root path: https://example.com/.well-known/oauth-authorization-server
            location(
                "/.well-known/oauth-authorization-server".to_owned(),
                MetadataDocument::OAuth,
            )?,
            // OIDC: https://example.com/.well-known/openid-configuration
            location(
                "/.well-known/openid-configuration".to_owned(),
                MetadataDocument::OpenId,
            )?,
        ]);
    }

    // Strip trailing slash from pathname to avoid double slashes
    let path = path.strip_suffix('/').unwrap_or(path);
    Ok(vec![
        // 1. OAuth metadata at the given URL. Insert well-known before the
        // path: https://example.com/.well-known/oauth-authorization-server/tenant1
        location(
            format!("/.well-known/oauth-authorization-server{path}"),
            MetadataDocument::OAuth,
        )?,
        // 2. OIDC metadata endpoints. RFC 8414 style: insert
        // /.well-known/openid-configuration before the path
        location(
            format!("/.well-known/openid-configuration{path}"),
            MetadataDocument::OpenId,
        )?,
        // OIDC Discovery 1.0 style: append /.well-known/openid-configuration
        // after the path
        location(
            format!("{path}/.well-known/openid-configuration"),
            MetadataDocument::OpenId,
        )?,
    ])
}

#[derive(Debug, Clone, Default)]
pub struct AuthorizationServerMetadataOptions {
    /// Defaults to [`LATEST_PROTOCOL_VERSION`].
    pub protocol_version: Option<HeaderValue>,
}

/// Discovers authorization server metadata with support for RFC 8414 OAuth
/// 2.0 Authorization Server Metadata and OpenID Connect Discovery 1.0.
///
/// The locations of [`build_discovery_urls`] are tried in order. A location
/// that answers with a 4xx, a redirect that was not followed, or not at all
/// is passed over. A 5xx is an error, and so is a document that is not valid
/// metadata: the next location is not tried after either. `None` means no
/// location had a document.
///
/// The metadata is returned as served: nothing checks that its `issuer` is
/// the URL it was fetched for.
pub async fn discover_authorization_server_metadata<F: HttpFetch + ?Sized>(
    fetch: &F,
    authorization_server_url: &Url,
    options: AuthorizationServerMetadataOptions,
) -> Result<Option<AuthorizationServerMetadata>, Error> {
    let mut headers = HeaderMap::new();
    headers.insert(
        MCP_PROTOCOL_VERSION,
        protocol_version(options.protocol_version),
    );
    headers.insert(ACCEPT, HeaderValue::from_static("application/json"));

    for DiscoveryUrl { url, document } in build_discovery_urls(authorization_server_url)? {
        let response = fetch_with_cors_retry(fetch, &url, headers.clone())
            .await
            .map_err(Error::Fetch)?;
        let Some(response) = response else {
            continue;
        };
        if !response.ok() {
            // Continue looking for any 4xx response code, or a redirect that
            // was not followed.
            if response.status.as_u16() < 500 {
                continue;
            }
            return Err(Error::AuthorizationServerMetadataStatus {
                status: response.status.as_u16(),
                document,
                url,
            });
        }

        let body = json::parse(&json::decode_body(&response.body))?;
        return Ok(Some(match document {
            MetadataDocument::OAuth => OAuthMetadata::from_json(&body)?.into(),
            MetadataDocument::OpenId => OpenIdProviderDiscoveryMetadata::from_json(&body)?.into(),
        }));
    }
    Ok(None)
}

#[derive(Debug, Clone, Default)]
pub struct ServerInfoOptions {
    /// Override URL for the protected resource metadata endpoint.
    pub resource_metadata_url: Option<Url>,
    /// The protected resource metadata, for a caller that already read it:
    /// it is not looked for again.
    pub resource_metadata: Option<OAuthProtectedResourceMetadata>,
}

/// The authorization server of an MCP server, as far as it was discovered.
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthServerInfo {
    /// The first authorization server the protected resource metadata names,
    /// as written there, or else the root of the server URL.
    pub authorization_server_url: String,
    /// `None` when no location of the authorization server had metadata.
    pub authorization_server_metadata: Option<AuthorizationServerMetadata>,
    /// `None` when the server has no usable protected resource metadata.
    pub resource_metadata: Option<OAuthProtectedResourceMetadata>,
}

/// Discovers the authorization server for an MCP server following RFC 9728
/// (OAuth 2.0 Protected Resource Metadata), with fallback to treating the
/// server URL as the authorization server.
///
/// Every failure of the first step falls back, as in the SDK: a missing
/// document, an invalid one, and an error of the fetch alike. Only the second
/// step, the metadata of the authorization server, can fail this call.
pub async fn discover_oauth_server_info<F: HttpFetch + ?Sized>(
    fetch: &F,
    server_url: &Url,
    options: ServerInfoOptions,
) -> Result<OAuthServerInfo, Error> {
    let resource_metadata = match options.resource_metadata {
        Some(metadata) => Some(metadata),
        // RFC 9728 not supported -- fall back to treating the server URL as
        // the authorization server.
        None => discover_oauth_protected_resource_metadata(
            fetch,
            server_url,
            ProtectedResourceMetadataOptions {
                protocol_version: None,
                resource_metadata_url: options.resource_metadata_url,
            },
        )
        .await
        .ok(),
    };

    let advertised = resource_metadata
        .as_ref()
        .and_then(|metadata| metadata.authorization_servers.as_ref())
        .and_then(|servers| servers.first())
        .filter(|server| !server.is_empty());
    let (authorization_server_url, parsed) = match advertised {
        Some(server) => (
            server.clone(),
            Url::parse(server).map_err(|_| Error::InvalidUrl)?,
        ),
        // The legacy MCP spec behavior: the MCP server base URL acts as the
        // authorization server.
        None => {
            let root = server_url.join("/").map_err(|_| Error::InvalidUrl)?;
            (root.to_string(), root)
        }
    };

    let authorization_server_metadata = discover_authorization_server_metadata(
        fetch,
        &parsed,
        AuthorizationServerMetadataOptions::default(),
    )
    .await?;
    Ok(OAuthServerInfo {
        authorization_server_url,
        authorization_server_metadata,
        resource_metadata,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(WWW_AUTHENTICATE, HeaderValue::from_str(value).unwrap());
        headers
    }

    #[test]
    fn reads_the_resource_metadata_url_of_a_401() {
        let params = extract_www_authenticate_params(&header(
            r#"Bearer error="invalid_token", resource_metadata="https://mcp.example/.well-known/oauth-protected-resource", scope="read write""#,
        ));
        assert_eq!(
            params.resource_metadata_url.unwrap().as_str(),
            "https://mcp.example/.well-known/oauth-protected-resource"
        );
        assert_eq!(params.scope.as_deref(), Some("read write"));
        assert_eq!(params.error.as_deref(), Some("invalid_token"));
        assert_eq!(
            extract_www_authenticate_params(&header("Basic realm=\"x\"")),
            WwwAuthenticateParams::default()
        );
    }

    #[test]
    fn reads_the_bearer_challenge_among_those_of_other_schemes() {
        const PRM: &str = "https://mcp.example/prm";
        let bearer = format!(r#"Bearer error="invalid_token", resource_metadata="{PRM}""#);
        let mut fields = HeaderMap::new();
        // A quote left open does not reach the next field.
        for field in [r#"Digest realm="open"#, "Negotiate", bearer.as_str()] {
            fields.append(WWW_AUTHENTICATE, HeaderValue::from_str(field).unwrap());
        }
        for headers in [
            header(&format!(r#"Basic realm="mcp", {bearer}"#)),
            header(&format!(
                r#"Basic realm="a, b \", c", charset="UTF-8",{bearer}"#
            )),
            header(&format!("Negotiate, {bearer}")),
            header(&format!("Negotiate dG9rZW4=, {bearer}")),
            header(&format!(
                r#"DPoP error="of_dpop", scope="of_dpop", resource_metadata="https://dpop.example", {bearer}"#
            )),
            header(&format!(
                r#"Digest bearer ="x", {bearer}, DPoP algs="ES256""#
            )),
            fields,
        ] {
            let params = extract_www_authenticate_params(&headers);
            assert_eq!(
                params.resource_metadata_url.as_ref().map(Url::as_str),
                Some(PRM),
                "{headers:?}"
            );
            assert_eq!(params.error.as_deref(), Some("invalid_token"));
            assert_eq!(params.scope, None, "{headers:?}");
        }
        for spaces in ["  ", "     "] {
            let params = extract_www_authenticate_params(&header(&format!(
                r#"Bearer{spaces}resource_metadata="{PRM}""#
            )));
            assert_eq!(params.resource_metadata_url.unwrap().as_str(), PRM);
        }
        for parameter in ["bearer  = x", "bearer =x", "Bearer \t= x"] {
            assert_eq!(
                extract_www_authenticate_params(&header(&format!(
                    r#"Digest realm="x", {parameter}, resource_metadata="{PRM}""#
                ))),
                WwwAuthenticateParams::default(),
                "{parameter}"
            );
        }
        // Not a challenge: what another scheme quotes.
        assert_eq!(
            extract_www_authenticate_params(&header(&format!(
                r#"Basic realm="x, Bearer resource_metadata={PRM}""#
            ))),
            WwwAuthenticateParams::default()
        );
    }

    #[test]
    fn reads_one_of_several_bearer_challenges() {
        const PRM: &str = r#"resource_metadata="https://mcp.example/prm""#;
        const OTHER: &str = r#"resource_metadata="https://other.example/prm""#;
        let params = |metadata: Option<&str>, scope: Option<&str>, error: Option<&str>| {
            WwwAuthenticateParams {
                resource_metadata_url: metadata.map(|url| Url::parse(url).unwrap()),
                scope: scope.map(str::to_owned),
                error: error.map(str::to_owned),
            }
        };
        let named = Some("https://mcp.example/prm");
        for (challenges, expected) in [
            (
                [
                    format!(r#"Bearer error="first", scope="a", {PRM}"#),
                    format!(r#"Bearer error="second", {OTHER}"#),
                ],
                params(named, Some("a"), Some("first")),
            ),
            (
                [
                    format!("Bearer {PRM}"),
                    r#"Bearer error="second", scope="b""#.to_owned(),
                ],
                params(named, None, None),
            ),
            // The one that names the metadata, without the error of the other.
            (
                [
                    r#"Bearer error="first""#.to_owned(),
                    format!(r#"bearer scope="b", {PRM}"#),
                ],
                params(named, Some("b"), None),
            ),
            (
                [
                    r#"Bearer error="first""#.to_owned(),
                    r#"Bearer scope="b""#.to_owned(),
                ],
                params(None, None, Some("first")),
            ),
        ] {
            let mut fields = HeaderMap::new();
            for field in &challenges {
                fields.append(WWW_AUTHENTICATE, HeaderValue::from_str(field).unwrap());
            }
            for headers in [header(&challenges.join(", ")), fields] {
                assert_eq!(
                    extract_www_authenticate_params(&headers),
                    expected,
                    "{headers:?}"
                );
            }
        }
    }

    #[test]
    fn lists_the_resource_metadata_of_every_challenge() {
        let mut headers = header(
            r#"Bearer resource_metadata="https://a.example/", DPoP Resource_Metadata = "https://b.example/\x\"y""#,
        );
        headers.append(
            WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer resource_metadata=https://c.example/, scope=x"),
        );
        assert_eq!(
            advertised_resource_metadata(&headers),
            [
                "https://a.example/",
                "https://b.example/x\"y",
                "https://c.example/"
            ]
        );
        assert!(advertised_resource_metadata(&header("Basic realm=x")).is_empty());
    }

    #[test]
    fn leaves_the_parameters_of_a_scheme_that_follows_bearer_to_it() {
        const FOLLOWING: &str = r#"resource_metadata="https://other.example/prm", scope="other""#;
        let mut fields = HeaderMap::new();
        for field in [
            r#"Bearer error="invalid_token""#.to_owned(),
            format!("DPoP {FOLLOWING}"),
        ] {
            fields.append(WWW_AUTHENTICATE, HeaderValue::from_str(&field).unwrap());
        }
        for headers in [
            header(&format!(
                r#"Bearer error="invalid_token", DPoP {FOLLOWING}"#
            )),
            header(&format!(
                r#"Bearer error="invalid_token", DPoP   algs = "ES256", {FOLLOWING}"#
            )),
            header(&format!(
                r#"Bearer error="invalid_token", Negotiate dG9rZW4=, {FOLLOWING}"#
            )),
            header(&format!(
                r#"Bearer error="invalid_token", Negotiate, {FOLLOWING}"#
            )),
            fields,
        ] {
            let params = extract_www_authenticate_params(&headers);
            assert_eq!(params.resource_metadata_url, None, "{headers:?}");
            assert_eq!(params.scope, None, "{headers:?}");
            assert_eq!(params.error.as_deref(), Some("invalid_token"));
        }
        // Its own parameters go on, however they are spaced.
        let params = extract_www_authenticate_params(&header(
            r#"Bearer realm = "x, DPoP y", error="invalid_token",scope="read""#,
        ));
        assert_eq!(params.error.as_deref(), Some("invalid_token"));
        assert_eq!(params.scope.as_deref(), Some("read"));
    }
}
