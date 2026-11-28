//! Authentication workflows (`mymcp auth login`, refresh, logout, status).

use std::collections::HashMap;
use std::process::Command;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use mymcps_mcp_auth::{
    AuthorizationServerMetadata, ExchangeAuthorizationOptions, OAuthClientInformationMixed,
    OAuthMetadata, OAuthTokens, RefreshAuthorizationOptions, RegisterClientOptions,
    ServerInfoOptions, StartAuthorizationOptions, discover_oauth_server_info,
    exchange_authorization, refresh_authorization, register_client, start_authorization,
};
use rand::RngExt;
use serde_json::json;
use thiserror::Error;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use url::Url;

use crate::config::{
    ConfigError, CredentialsStore, Profile, ProfileAuth, default_profile_name, normalize_server_url,
};
use crate::http::ReqwestHttp;

const CALLBACK_PATH: &str = "/callback";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);
const REFRESH_SKEW_SECONDS: i64 = 60;

#[derive(Debug, Error)]
pub enum AuthError {
    #[error(transparent)]
    Config(#[from] ConfigError),

    #[error("HTTP client error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("OAuth failed: {0}")]
    OAuth(String),

    #[error("cannot start local callback server on 127.0.0.1:{port}: {source}")]
    CallbackBind {
        port: u16,
        #[source]
        source: std::io::Error,
    },

    #[error("timed out waiting for browser authorization after {} seconds", LOGIN_TIMEOUT.as_secs())]
    CallbackTimeout,

    #[error("authorization callback failed: {0}")]
    Callback(String),

    #[error("profile `{0}` does not exist")]
    ProfileNotFound(String),

    #[error("not logged in: run `mymcp auth login <url>` first")]
    NotLoggedIn,

    #[error("refresh token is missing or expired; run `mymcp auth login` again")]
    RefreshUnavailable,
}

#[derive(Debug, Clone)]
pub struct OAuthLoginOptions {
    pub server_url: String,
    pub profile: Option<String>,
    pub manage_mcps: bool,
    pub open_browser: bool,
    pub port: u16,
}

#[derive(Debug, Clone)]
pub struct TokenLoginOptions {
    pub server_url: String,
    pub profile: Option<String>,
    pub token: String,
}

#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub profile: String,
    pub server_url: String,
    pub auth_kind: &'static str,
    pub expires_at: Option<DateTime<Utc>>,
    pub scope: Option<String>,
}

/// Sign in to a MyMCPs server via OAuth 2.1 + PKCE with a loopback callback.
pub async fn login_oauth<F>(
    store: &CredentialsStore,
    http: &ReqwestHttp,
    options: OAuthLoginOptions,
    on_authorize_url: F,
) -> Result<LoginOutcome, AuthError>
where
    F: FnOnce(&Url),
{
    let server_url = normalize_server_url(&options.server_url)?;
    let profile_name = options
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| default_profile_name(&server_url));

    let listener = TcpListener::bind(("127.0.0.1", options.port))
        .await
        .map_err(|source| AuthError::CallbackBind {
            port: options.port,
            source,
        })?;
    let bound_port = listener
        .local_addr()
        .map_err(|source| AuthError::CallbackBind {
            port: options.port,
            source,
        })?
        .port();
    let redirect_uri = format!("http://127.0.0.1:{bound_port}{CALLBACK_PATH}");

    let info = discover_oauth_server_info(http, &server_url, ServerInfoOptions::default())
        .await
        .map_err(|error| {
            let hint = if server_url.scheme() == "http" {
                " (MyMCPs disables OAuth when APP_URL is not HTTPS; use `mymcp auth login <url> --token-stdin` for local HTTP servers)"
            } else {
                ""
            };
            AuthError::OAuth(format!("{error}{hint}"))
        })?;

    let issuer = Url::parse(&info.authorization_server_url)
        .map_err(|error| AuthError::OAuth(format!("invalid issuer URL: {error}")))?;
    let metadata = info.authorization_server_metadata.as_ref();
    let resource = info
        .resource_metadata
        .as_ref()
        .and_then(|meta| Url::parse(&meta.resource).ok())
        .or_else(|| Some(server_url.clone()));

    let scope = if options.manage_mcps {
        "mcp:tools mcps:manage"
    } else {
        "mcp:tools"
    };

    let registered = register_client(
        http,
        &issuer,
        RegisterClientOptions {
            metadata,
            client_metadata: &json!({
                "client_name": "mymcp CLI",
                "redirect_uris": [redirect_uri],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }),
            scope: Some(scope),
        },
    )
    .await
    .map_err(|error| AuthError::OAuth(format!("client registration failed: {error}")))?;

    let client = OAuthClientInformationMixed::from(&registered);
    let state = random_state();
    let start = start_authorization(
        &issuer,
        StartAuthorizationOptions {
            metadata,
            client_information: &client,
            redirect_url: &redirect_uri,
            scope: Some(scope),
            state: Some(&state),
            resource: resource.as_ref(),
        },
    )
    .map_err(|error| AuthError::OAuth(format!("could not build authorization URL: {error}")))?;

    on_authorize_url(&start.authorization_url);
    if options.open_browser {
        let _ = open_in_browser(start.authorization_url.as_str());
    }

    let code = wait_for_callback(listener, &state).await?;

    let tokens = exchange_authorization(
        http,
        &issuer,
        ExchangeAuthorizationOptions {
            metadata,
            client_information: &client,
            authorization_code: &code,
            code_verifier: &start.code_verifier,
            redirect_uri: &redirect_uri,
            resource: resource.as_ref(),
        },
    )
    .await
    .map_err(|error| AuthError::OAuth(format!("token exchange failed: {error}")))?;

    let now = Utc::now();
    let expires_at = compute_expires_at(now, tokens.expires_in);
    let token_endpoint = metadata.map(|meta| meta.token_endpoint().to_owned());
    let revocation_endpoint = metadata.and_then(|meta| match meta {
        AuthorizationServerMetadata::OAuth(oauth) => oauth.revocation_endpoint.clone(),
        AuthorizationServerMetadata::OpenId(_) => None,
    });

    let profile = Profile {
        server_url: server_url.to_string(),
        auth: ProfileAuth::OAuth {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at,
            scope: tokens.scope.clone(),
            client_id: registered.client_id,
            client_secret: registered.client_secret,
            issuer: issuer.to_string(),
            token_endpoint,
            revocation_endpoint,
            resource: resource.map(|url| url.to_string()),
        },
        created_at: now,
        updated_at: now,
    };

    let mut file = store.load()?;
    file.profiles.insert(profile_name.clone(), profile);
    file.active_profile = Some(profile_name.clone());
    store.save(&file)?;

    Ok(LoginOutcome {
        profile: profile_name,
        server_url: server_url.to_string(),
        auth_kind: "oauth",
        expires_at,
        scope: tokens.scope,
    })
}

/// Sign in using a manually created MyMCPs access token.
pub fn login_token(
    store: &CredentialsStore,
    options: TokenLoginOptions,
) -> Result<LoginOutcome, AuthError> {
    let server_url = normalize_server_url(&options.server_url)?;
    let token = options.token.trim();
    if token.is_empty() {
        return Err(AuthError::OAuth("access token cannot be empty".to_owned()));
    }
    let profile_name = options
        .profile
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| default_profile_name(&server_url));

    let now = Utc::now();
    let profile = Profile {
        server_url: server_url.to_string(),
        auth: ProfileAuth::Token {
            access_token: token.to_owned(),
        },
        created_at: now,
        updated_at: now,
    };

    let mut file = store.load()?;
    file.profiles.insert(profile_name.clone(), profile);
    file.active_profile = Some(profile_name.clone());
    store.save(&file)?;

    Ok(LoginOutcome {
        profile: profile_name,
        server_url: server_url.to_string(),
        auth_kind: "token",
        expires_at: None,
        scope: None,
    })
}

/// Refresh an OAuth profile if its token is expired (or `force` is true) and
/// persist the rotated credentials back to disk.
pub async fn ensure_fresh_profile(
    store: &CredentialsStore,
    http: &ReqwestHttp,
    profile_name: &str,
    force: bool,
) -> Result<Profile, AuthError> {
    let mut file = store.load()?;
    let Some(profile) = file.profiles.get(profile_name).cloned() else {
        return Err(AuthError::ProfileNotFound(profile_name.to_owned()));
    };

    let ProfileAuth::OAuth {
        refresh_token,
        expires_at,
        client_id,
        client_secret,
        issuer,
        token_endpoint,
        revocation_endpoint,
        resource,
        scope: existing_scope,
        ..
    } = &profile.auth
    else {
        return Ok(profile);
    };

    let needs_refresh = force
        || expires_at
            .is_some_and(|exp| exp <= Utc::now() + chrono::Duration::seconds(REFRESH_SKEW_SECONDS));

    if !needs_refresh {
        return Ok(profile);
    }

    let Some(refresh_token_value) = refresh_token.as_deref() else {
        if force {
            return Err(AuthError::RefreshUnavailable);
        }
        return Ok(profile);
    };

    let issuer_url = Url::parse(issuer)
        .map_err(|error| AuthError::OAuth(format!("invalid stored issuer URL: {error}")))?;
    let resource_url = resource.as_deref().and_then(|url| Url::parse(url).ok());
    let metadata = token_endpoint
        .as_deref()
        .map(|endpoint| minimal_metadata(issuer, endpoint));
    let client = OAuthClientInformationMixed {
        client_id: client_id.clone(),
        client_secret: client_secret.clone(),
        token_endpoint_auth_method: None,
    };

    let tokens: OAuthTokens = refresh_authorization(
        http,
        &issuer_url,
        RefreshAuthorizationOptions {
            metadata: metadata.as_ref(),
            client_information: &client,
            refresh_token: refresh_token_value,
            resource: resource_url.as_ref(),
        },
    )
    .await
    .map_err(|error| AuthError::OAuth(format!("token refresh failed: {error}")))?;

    let now = Utc::now();
    let new_expires_at = compute_expires_at(now, tokens.expires_in);
    let updated = Profile {
        server_url: profile.server_url.clone(),
        auth: ProfileAuth::OAuth {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token.or_else(|| refresh_token.clone()),
            expires_at: new_expires_at,
            scope: tokens.scope.or_else(|| existing_scope.clone()),
            client_id: client_id.clone(),
            client_secret: client_secret.clone(),
            issuer: issuer.clone(),
            token_endpoint: token_endpoint.clone(),
            revocation_endpoint: revocation_endpoint.clone(),
            resource: resource.clone(),
        },
        created_at: profile.created_at,
        updated_at: now,
    };

    file.profiles
        .insert(profile_name.to_owned(), updated.clone());
    store.save(&file)?;
    Ok(updated)
}

/// Remove one profile (or all profiles) and best-effort revoke OAuth tokens.
pub async fn logout(
    store: &CredentialsStore,
    http: &ReqwestHttp,
    profile_name: Option<&str>,
    all: bool,
) -> Result<Vec<String>, AuthError> {
    let mut file = store.load()?;
    let removed_names: Vec<String> = if all {
        file.profiles.keys().cloned().collect()
    } else {
        let target = profile_name
            .map(str::to_owned)
            .or_else(|| file.active_profile.clone())
            .ok_or(AuthError::NotLoggedIn)?;
        if !file.profiles.contains_key(&target) {
            return Err(AuthError::ProfileNotFound(target));
        }
        vec![target]
    };

    for name in &removed_names {
        if let Some(profile) = file.profiles.remove(name) {
            revoke_best_effort(http, &profile).await;
        }
        if file.active_profile.as_deref() == Some(name.as_str()) {
            file.active_profile = None;
        }
    }

    if file.active_profile.is_none() {
        file.active_profile = file.profiles.keys().next().cloned();
    }

    store.save(&file)?;
    Ok(removed_names)
}

/// Switch the active default profile.
pub fn switch_profile(store: &CredentialsStore, profile_name: &str) -> Result<Profile, AuthError> {
    let mut file = store.load()?;
    let Some(profile) = file.profiles.get(profile_name).cloned() else {
        return Err(AuthError::ProfileNotFound(profile_name.to_owned()));
    };
    file.active_profile = Some(profile_name.to_owned());
    store.save(&file)?;
    Ok(profile)
}

async fn revoke_best_effort(http: &ReqwestHttp, profile: &Profile) {
    let ProfileAuth::OAuth {
        access_token,
        refresh_token,
        client_id,
        client_secret,
        revocation_endpoint: Some(endpoint),
        ..
    } = &profile.auth
    else {
        return;
    };

    let token_to_revoke = refresh_token.as_deref().unwrap_or(access_token.as_str());
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer
        .append_pair("token", token_to_revoke)
        .append_pair("client_id", client_id.as_str());
    if let Some(secret) = client_secret.as_deref() {
        serializer.append_pair("client_secret", secret);
    }
    let _ = http
        .inner()
        .post(endpoint)
        .header(
            http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .body(serializer.finish())
        .send()
        .await;
}

fn minimal_metadata(issuer: &str, token_endpoint: &str) -> AuthorizationServerMetadata {
    AuthorizationServerMetadata::OAuth(Box::new(OAuthMetadata {
        issuer: issuer.to_owned(),
        authorization_endpoint: format!("{}/authorize", issuer.trim_end_matches('/')),
        token_endpoint: token_endpoint.to_owned(),
        registration_endpoint: None,
        scopes_supported: None,
        response_types_supported: vec!["code".to_owned()],
        response_modes_supported: None,
        grant_types_supported: None,
        token_endpoint_auth_methods_supported: Some(vec!["none".to_owned()]),
        token_endpoint_auth_signing_alg_values_supported: None,
        service_documentation: None,
        revocation_endpoint: None,
        revocation_endpoint_auth_methods_supported: None,
        revocation_endpoint_auth_signing_alg_values_supported: None,
        introspection_endpoint: None,
        introspection_endpoint_auth_methods_supported: None,
        introspection_endpoint_auth_signing_alg_values_supported: None,
        code_challenge_methods_supported: Some(vec!["S256".to_owned()]),
        client_id_metadata_document_supported: None,
        extra: serde_json::Map::new(),
    }))
}

fn compute_expires_at(now: DateTime<Utc>, expires_in: Option<f64>) -> Option<DateTime<Utc>> {
    let seconds = expires_in?;
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    let secs = seconds.floor() as i64;
    Some(now + chrono::Duration::seconds(secs))
}

fn random_state() -> String {
    let mut bytes = [0u8; 24];
    rand::rng().fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

async fn wait_for_callback(
    listener: TcpListener,
    expected_state: &str,
) -> Result<String, AuthError> {
    tokio::time::timeout(LOGIN_TIMEOUT, async move {
        loop {
            let (mut stream, _) = listener.accept().await.map_err(|error| {
                AuthError::Callback(format!("accepting callback connection: {error}"))
            })?;

            let mut buf = vec![0u8; 8192];
            let read = stream.read(&mut buf).await.map_err(|error| {
                AuthError::Callback(format!("reading callback request: {error}"))
            })?;
            if read == 0 {
                continue;
            }
            let request = String::from_utf8_lossy(&buf[..read]);
            let Some(request_line) = request.lines().next() else {
                continue;
            };
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("");
            let target = parts.next().unwrap_or("");

            if method != "GET" {
                let _ = write_http_response(
                    &mut stream,
                    "405 Method Not Allowed",
                    "Method not allowed.",
                )
                .await;
                continue;
            }

            let parsed = Url::parse(&format!("http://127.0.0.1{target}")).map_err(|error| {
                AuthError::Callback(format!("malformed callback request target: {error}"))
            })?;
            if parsed.path() != CALLBACK_PATH {
                let _ = write_http_response(&mut stream, "404 Not Found", "Not found.").await;
                continue;
            }

            let params: HashMap<String, String> = parsed.query_pairs().into_owned().collect();

            if let Some(error) = params.get("error") {
                let description = params
                    .get("error_description")
                    .map(|desc| format!(": {desc}"))
                    .unwrap_or_default();
                let _ = write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "Authorization was declined or failed. You can close this tab.",
                )
                .await;
                return Err(AuthError::OAuth(format!("{error}{description}")));
            }

            let Some(received_state) = params.get("state") else {
                let _ = write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "Missing OAuth state parameter. You can close this tab.",
                )
                .await;
                return Err(AuthError::Callback("missing state parameter".to_owned()));
            };
            if received_state != expected_state {
                let _ = write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "Invalid OAuth state parameter. You can close this tab.",
                )
                .await;
                return Err(AuthError::Callback("state parameter mismatch".to_owned()));
            }

            let Some(code) = params.get("code").filter(|code| !code.is_empty()) else {
                let _ = write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    "Missing authorization code. You can close this tab.",
                )
                .await;
                return Err(AuthError::Callback("missing authorization code".to_owned()));
            };

            let _ = write_http_response(
                &mut stream,
                "200 OK",
                "Signed in to MyMCPs. You can close this tab and return to your terminal.",
            )
            .await;
            return Ok(code.clone());
        }
    })
    .await
    .map_err(|_| AuthError::CallbackTimeout)?
}

async fn write_http_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    message: &str,
) -> std::io::Result<()> {
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>MyMCPs CLI</title></head>\
         <body style=\"font-family:system-ui,sans-serif;max-width:34rem;margin:4rem auto;padding:0 1rem;color:#111\">\
         <h1>MyMCPs CLI</h1><p>{message}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await
}

fn open_in_browser(url: &str) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(url).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        Command::new("xdg-open").arg(url).spawn()?;
        Ok(())
    }
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd").args(["/C", "start", "", url]).spawn()?;
        Ok(())
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = url;
        Ok(())
    }
}
