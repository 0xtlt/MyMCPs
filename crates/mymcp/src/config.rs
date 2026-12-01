//! Local configuration and credential storage for the `mymcp` CLI.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

const CREDENTIALS_FILE: &str = "credentials.json";

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot determine configuration directory: set MYMCP_CONFIG_DIR or HOME")]
    NoConfigDir,

    #[error("invalid server URL `{url}`: {reason}")]
    InvalidServerUrl { url: String, reason: String },

    #[error("cannot read credentials at {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("cannot parse credentials at {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error("cannot write credentials at {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Normalize a user-provided MyMCPs URL into the gateway `/mcp` endpoint URL.
///
/// Accepts `https://mcp.example.com`, `https://mcp.example.com/`, or
/// `https://mcp.example.com/mcp` (as well as `http://localhost:3333` for local dev).
pub fn normalize_server_url(raw: &str) -> Result<Url, ConfigError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ConfigError::InvalidServerUrl {
            url: raw.to_owned(),
            reason: "URL is empty".to_owned(),
        });
    }

    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else if trimmed.starts_with("localhost")
        || trimmed.starts_with("127.0.0.1")
        || trimmed.starts_with("[::1]")
    {
        format!("http://{trimmed}")
    } else {
        format!("https://{trimmed}")
    };

    let mut url = Url::parse(&with_scheme).map_err(|error| ConfigError::InvalidServerUrl {
        url: raw.to_owned(),
        reason: error.to_string(),
    })?;

    if !matches!(url.scheme(), "http" | "https") {
        return Err(ConfigError::InvalidServerUrl {
            url: raw.to_owned(),
            reason: format!(
                "unsupported scheme `{}` (expected http or https)",
                url.scheme()
            ),
        });
    }
    if url.host_str().is_none() {
        return Err(ConfigError::InvalidServerUrl {
            url: raw.to_owned(),
            reason: "URL must include a host".to_owned(),
        });
    }

    url.set_fragment(None);
    url.set_query(None);

    let path = url.path().trim_end_matches('/').to_owned();
    if path.is_empty() {
        url.set_path("/mcp");
    } else {
        url.set_path(&path);
    }

    Ok(url)
}

/// Derive a clean default profile name from a server URL.
pub fn default_profile_name(server_url: &Url) -> String {
    let host = server_url.host_str().unwrap_or("default");
    let base = host
        .trim_matches(|ch| ch == '[' || ch == ']')
        .replace(':', "-");
    match server_url.port() {
        Some(port) => format!("{base}-{port}"),
        None => base,
    }
}

/// Resolve the directory where `mymcp` stores `credentials.json`.
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    if let Ok(explicit) = std::env::var("MYMCP_CONFIG_DIR")
        && !explicit.trim().is_empty()
    {
        return Ok(PathBuf::from(explicit));
    }

    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA")
            && !appdata.trim().is_empty()
        {
            return Ok(PathBuf::from(appdata).join("mymcp"));
        }
        if let Ok(profile) = std::env::var("USERPROFILE")
            && !profile.trim().is_empty()
        {
            return Ok(PathBuf::from(profile).join(".config").join("mymcp"));
        }
        Err(ConfigError::NoConfigDir)
    }

    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
            && !xdg.trim().is_empty()
        {
            return Ok(PathBuf::from(xdg).join("mymcp"));
        }
        if let Ok(home) = std::env::var("HOME")
            && !home.trim().is_empty()
        {
            return Ok(PathBuf::from(home).join(".config").join("mymcp"));
        }
        Err(ConfigError::NoConfigDir)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ProfileAuth {
    OAuth {
        access_token: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refresh_token: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_at: Option<DateTime<Utc>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scope: Option<String>,
        client_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_secret: Option<String>,
        issuer: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_endpoint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        revocation_endpoint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resource: Option<String>,
    },
    Token {
        access_token: String,
    },
}

impl ProfileAuth {
    pub fn access_token(&self) -> &str {
        match self {
            Self::OAuth { access_token, .. } | Self::Token { access_token } => access_token,
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::OAuth { .. } => "oauth",
            Self::Token { .. } => "token",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Profile {
    pub server_url: String,
    pub auth: ProfileAuth,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct CredentialsFile {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile: Option<String>,
    #[serde(default)]
    pub profiles: BTreeMap<String, Profile>,
}

fn default_version() -> u32 {
    1
}

#[derive(Debug, Clone)]
pub struct CredentialsStore {
    path: PathBuf,
}

impl CredentialsStore {
    pub fn default_location() -> Result<Self, ConfigError> {
        Ok(Self::in_dir(config_dir()?))
    }

    pub fn in_dir(dir: PathBuf) -> Self {
        Self {
            path: dir.join(CREDENTIALS_FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<CredentialsFile, ConfigError> {
        match fs::read_to_string(&self.path) {
            Ok(content) => serde_json::from_str(&content).map_err(|source| ConfigError::Parse {
                path: self.path.clone(),
                source,
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(CredentialsFile {
                version: 1,
                active_profile: None,
                profiles: BTreeMap::new(),
            }),
            Err(source) => Err(ConfigError::Read {
                path: self.path.clone(),
                source,
            }),
        }
    }

    pub fn save(&self, data: &CredentialsFile) -> Result<(), ConfigError> {
        let dir = self.path.parent().ok_or_else(|| ConfigError::Write {
            path: self.path.clone(),
            source: std::io::Error::other("credentials path has no parent directory"),
        })?;

        fs::create_dir_all(dir).map_err(|source| ConfigError::Write {
            path: dir.to_path_buf(),
            source,
        })?;
        set_dir_private(dir).map_err(|source| ConfigError::Write {
            path: dir.to_path_buf(),
            source,
        })?;

        let serialized =
            serde_json::to_string_pretty(data).map_err(|source| ConfigError::Write {
                path: self.path.clone(),
                source: std::io::Error::other(source),
            })? + "\n";

        let tmp_path = dir.join(format!(".{CREDENTIALS_FILE}.{}.tmp", std::process::id()));
        write_private_file(&tmp_path, serialized.as_bytes()).map_err(|source| {
            ConfigError::Write {
                path: tmp_path.clone(),
                source,
            }
        })?;

        if let Err(source) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(ConfigError::Write {
                path: self.path.clone(),
                source,
            });
        }
        Ok(())
    }
}

#[cfg(unix)]
fn set_dir_private(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
}

#[cfg(not(unix))]
fn set_dir_private(_dir: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn write_private_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}
