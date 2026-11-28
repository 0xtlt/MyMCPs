//! Startup update notifications and self-upgrade (`mymcp upgrade`).
//!
//! Startup checks are strictly skipped in CI, non-interactive terminals,
//! `--json` mode, or when `MYMCP_NO_UPDATE_CHECK` is set, and never fail or
//! block a command on network errors.

use std::fs;
use std::io::{self, IsTerminal};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::http::ReqwestHttp;

const DEFAULT_RELEASES_API_URL: &str = "https://api.github.com/repos/0xtlt/MyMCPs/releases/latest";
const DEFAULT_RELEASES_DOWNLOAD_BASE: &str = "https://github.com/0xtlt/MyMCPs/releases/download";
const UPDATE_CHECK_FILE: &str = "update-check.json";
const UPDATE_CHECK_TTL_HOURS: i64 = 24;
const STARTUP_CHECK_TIMEOUT: Duration = Duration::from_secs(2);

const CI_ENV_VARS: [&str; 7] = [
    "CI",
    "GITHUB_ACTIONS",
    "GITLAB_CI",
    "BUILDKITE",
    "JENKINS_URL",
    "CIRCLECI",
    "TF_BUILD",
];

#[derive(Debug, Error)]
pub enum UpdateError {
    #[error(
        "unsupported platform for self-upgrade; download a binary from GitHub Releases or build with `cargo install`"
    )]
    UnsupportedPlatform,

    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("unexpected GitHub Releases response: {0}")]
    BadResponse(String),

    #[error("checksum verification failed: {0}")]
    Checksum(String),

    #[error("failed to extract release archive: {0}")]
    Extract(String),

    #[error("failed to replace executable at {path}: {source}")]
    Replace {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdateCache {
    pub checked_at: DateTime<Utc>,
    pub latest_tag: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradeOptions {
    pub target_version: Option<String>,
    pub check_only: bool,
    pub force: bool,
    pub api_url: String,
    pub download_base_url: String,
}

impl Default for UpgradeOptions {
    fn default() -> Self {
        Self {
            target_version: None,
            check_only: false,
            force: false,
            api_url: std::env::var("MYMCP_RELEASES_API_URL")
                .ok()
                .filter(|val| !val.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_RELEASES_API_URL.to_owned()),
            download_base_url: std::env::var("MYMCP_RELEASES_DOWNLOAD_URL")
                .ok()
                .filter(|val| !val.trim().is_empty())
                .unwrap_or_else(|| DEFAULT_RELEASES_DOWNLOAD_BASE.to_owned()),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UpgradeOutcome {
    pub current_version: String,
    pub latest_version: String,
    pub update_available: bool,
    pub updated: bool,
    pub binary_path: PathBuf,
}

/// Returns `true` when running inside a known CI environment.
pub fn is_ci_env<F>(get_env: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    CI_ENV_VARS.iter().any(|var| {
        get_env(var).is_some_and(|val| {
            let trimmed = val.trim();
            !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("false") && trimmed != "0"
        })
    })
}

/// Returns `true` when `MYMCP_NO_UPDATE_CHECK` disables update notifications.
pub fn is_update_check_disabled<F>(get_env: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    get_env("MYMCP_NO_UPDATE_CHECK").is_some_and(|val| {
        let trimmed = val.trim();
        !trimmed.is_empty() && !trimmed.eq_ignore_ascii_case("false") && trimmed != "0"
    })
}

/// Decide whether the CLI should perform a startup update check and print a
/// notice to stderr. Strictly off in CI, non-TTY environments, `--json` mode,
/// `upgrade`, or when `MYMCP_NO_UPDATE_CHECK` is set.
pub fn should_check_for_updates(json_mode: bool, is_upgrade_cmd: bool) -> bool {
    if json_mode || is_upgrade_cmd {
        return false;
    }
    if !io::stderr().is_terminal() || !io::stdout().is_terminal() {
        return false;
    }
    if std::env::var("TERM")
        .ok()
        .is_some_and(|term| term.eq_ignore_ascii_case("dumb"))
    {
        return false;
    }
    let env_lookup = |key: &str| std::env::var(key).ok();
    if is_ci_env(env_lookup) || is_update_check_disabled(env_lookup) {
        return false;
    }
    true
}

/// Parse a `vX.Y.Z` or `X.Y.Z` version (ignoring any `-prerelease` suffix for
/// the numeric tuple, while recording whether it is a prerelease).
pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64, bool)> {
    let trimmed = raw.trim().trim_start_matches('v');
    let (core, is_pre) = match trimmed.split_once('-') {
        Some((core, _)) => (core, true),
        None => (trimmed, false),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, is_pre))
}

/// Returns `true` when `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    let (Some((cmaj, cmin, cpat, cpre)), Some((lmaj, lmin, lpat, lpre))) =
        (parse_semver(current), parse_semver(candidate))
    else {
        return false;
    };
    match (lmaj, lmin, lpat).cmp(&(cmaj, cmin, cpat)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        // Stable release `0.5.0` is newer than prerelease `0.5.0-nightly...`.
        std::cmp::Ordering::Equal => cpre && !lpre,
    }
}

/// Current compile-time target triple and archive extension supported by
/// GitHub Releases (`publish-cli.yml`).
pub fn current_platform_target() -> Option<(&'static str, &'static str)> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        Some(("aarch64-apple-darwin", "tar.gz"))
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        Some(("x86_64-apple-darwin", "tar.gz"))
    }
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        Some(("x86_64-unknown-linux-gnu", "tar.gz"))
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        Some(("aarch64-unknown-linux-gnu", "tar.gz"))
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        Some(("x86_64-pc-windows-msvc", "zip"))
    }
    #[cfg(not(any(
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        None
    }
}

/// Check for a newer version using the 24-hour cache in `config_dir`.
/// Returns `Some(latest_tag)` when a newer version is available, or `None` on
/// up-to-date or any error. Never fails or prints errors.
pub async fn check_for_update_notice(config_dir: &Path, current_version: &str) -> Option<String> {
    let cache_path = config_dir.join(UPDATE_CHECK_FILE);
    if let Some(cache) = read_cache(&cache_path)
        && Utc::now().signed_duration_since(cache.checked_at)
            < chrono::Duration::hours(UPDATE_CHECK_TTL_HOURS)
    {
        return is_newer_version(current_version, &cache.latest_tag).then_some(cache.latest_tag);
    }

    let api_url = std::env::var("MYMCP_RELEASES_API_URL")
        .ok()
        .filter(|val| !val.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASES_API_URL.to_owned());

    let http = ReqwestHttp::new(STARTUP_CHECK_TIMEOUT).ok()?;
    let latest_tag = tokio::time::timeout(STARTUP_CHECK_TIMEOUT, fetch_latest_tag(&http, &api_url))
        .await
        .ok()?
        .ok()?;

    let _ = write_cache(
        &cache_path,
        &UpdateCache {
            checked_at: Utc::now(),
            latest_tag: latest_tag.clone(),
        },
    );

    is_newer_version(current_version, &latest_tag).then_some(latest_tag)
}

/// Fetch the latest release tag from the GitHub Releases API.
pub async fn fetch_latest_tag(http: &ReqwestHttp, api_url: &str) -> Result<String, UpdateError> {
    let response = http
        .inner()
        .get(api_url)
        .header(http::header::ACCEPT, "application/vnd.github+json")
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(UpdateError::BadResponse(format!(
            "HTTP {} from {api_url}",
            response.status()
        )));
    }
    let body: serde_json::Value = response.json().await?;
    let tag = body
        .get("tag_name")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|tag| !tag.is_empty())
        .ok_or_else(|| UpdateError::BadResponse("missing `tag_name` field".to_owned()))?;
    Ok(tag.to_owned())
}

/// Verify the SHA-256 checksum of `archive_bytes` against the matching entry
/// in `mymcp-<tag>-checksums.txt`.
pub fn verify_sha256_checksum(
    archive_bytes: &[u8],
    archive_name: &str,
    checksums_text: &str,
) -> Result<(), UpdateError> {
    let expected = checksums_text
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let file = parts.next()?;
            if file == archive_name || file.strip_prefix('*') == Some(archive_name) {
                Some(hash.to_ascii_lowercase())
            } else {
                None
            }
        })
        .ok_or_else(|| {
            UpdateError::Checksum(format!("no checksum entry found for `{archive_name}`"))
        })?;

    let actual = hex_lower(&Sha256::digest(archive_bytes));
    if actual != expected {
        return Err(UpdateError::Checksum(format!(
            "SHA-256 mismatch for `{archive_name}`: expected {expected}, got {actual}"
        )));
    }
    Ok(())
}

/// Download, verify, extract, and atomically install the target `mymcp` binary.
pub async fn upgrade_binary(
    http: &ReqwestHttp,
    config_dir: &Path,
    current_exe: &Path,
    current_version: &str,
    options: UpgradeOptions,
) -> Result<UpgradeOutcome, UpdateError> {
    let (target, ext) = current_platform_target().ok_or(UpdateError::UnsupportedPlatform)?;

    let tag = match options.target_version {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.starts_with('v') {
                trimmed.to_owned()
            } else {
                format!("v{trimmed}")
            }
        }
        None => fetch_latest_tag(http, &options.api_url).await?,
    };

    let update_available = is_newer_version(current_version, &tag);
    if options.check_only || (!update_available && !options.force) {
        let _ = write_cache(
            &config_dir.join(UPDATE_CHECK_FILE),
            &UpdateCache {
                checked_at: Utc::now(),
                latest_tag: tag.clone(),
            },
        );
        return Ok(UpgradeOutcome {
            current_version: normalize_version_display(current_version),
            latest_version: normalize_version_display(&tag),
            update_available,
            updated: false,
            binary_path: current_exe.to_path_buf(),
        });
    }

    let archive_name = format!("mymcp-{tag}-{target}.{ext}");
    let checksums_name = format!("mymcp-{tag}-checksums.txt");
    let base = options.download_base_url.trim_end_matches('/');
    let archive_url = format!("{base}/{tag}/{archive_name}");
    let checksums_url = format!("{base}/{tag}/{checksums_name}");

    let checksums_resp = http.inner().get(&checksums_url).send().await?;
    if !checksums_resp.status().is_success() {
        return Err(UpdateError::BadResponse(format!(
            "HTTP {} downloading {checksums_url}",
            checksums_resp.status()
        )));
    }
    let checksums_text = checksums_resp.text().await?;

    let archive_resp = http.inner().get(&archive_url).send().await?;
    if !archive_resp.status().is_success() {
        return Err(UpdateError::BadResponse(format!(
            "HTTP {} downloading {archive_url}",
            archive_resp.status()
        )));
    }
    let archive_bytes = archive_resp.bytes().await?;

    verify_sha256_checksum(&archive_bytes, &archive_name, &checksums_text)?;

    let install_dir = current_exe.parent().ok_or_else(|| UpdateError::Replace {
        path: current_exe.to_path_buf(),
        source: io::Error::other("executable path has no parent directory"),
    })?;
    let staged_path = install_dir.join(format!(".mymcp-upgrade-{}.tmp", std::process::id()));

    let extract_result = if ext == "tar.gz" {
        extract_tar_gz_binary(&archive_bytes, &staged_path)
    } else {
        extract_zip_binary(&archive_bytes, &staged_path)
    };
    if let Err(error) = extract_result {
        let _ = fs::remove_file(&staged_path);
        return Err(error);
    }

    if let Err(source) = replace_executable(&staged_path, current_exe) {
        let _ = fs::remove_file(&staged_path);
        return Err(UpdateError::Replace {
            path: current_exe.to_path_buf(),
            source,
        });
    }

    let _ = write_cache(
        &config_dir.join(UPDATE_CHECK_FILE),
        &UpdateCache {
            checked_at: Utc::now(),
            latest_tag: tag.clone(),
        },
    );

    Ok(UpgradeOutcome {
        current_version: normalize_version_display(current_version),
        latest_version: normalize_version_display(&tag),
        update_available,
        updated: true,
        binary_path: current_exe.to_path_buf(),
    })
}

fn normalize_version_display(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.starts_with('v') {
        trimmed.to_owned()
    } else {
        format!("v{trimmed}")
    }
}

fn extract_tar_gz_binary(archive_bytes: &[u8], dest: &Path) -> Result<(), UpdateError> {
    let decoder = flate2::read::GzDecoder::new(archive_bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| UpdateError::Extract(error.to_string()))?;

    for entry in entries {
        let mut entry = entry.map_err(|error| UpdateError::Extract(error.to_string()))?;
        let path = entry
            .path()
            .map_err(|error| UpdateError::Extract(error.to_string()))?;
        if path.file_name().and_then(|name| name.to_str()) == Some("mymcp") {
            let mut out =
                fs::File::create(dest).map_err(|error| UpdateError::Extract(error.to_string()))?;
            io::copy(&mut entry, &mut out)
                .map_err(|error| UpdateError::Extract(error.to_string()))?;
            out.sync_all()
                .map_err(|error| UpdateError::Extract(error.to_string()))?;
            return Ok(());
        }
    }
    Err(UpdateError::Extract(
        "archive did not contain `mymcp` binary".to_owned(),
    ))
}

#[cfg(windows)]
fn extract_zip_binary(archive_bytes: &[u8], dest: &Path) -> Result<(), UpdateError> {
    let parent = dest
        .parent()
        .ok_or_else(|| UpdateError::Extract("staging path has no parent".to_owned()))?;
    let tmp_dir = parent.join(format!(".mymcp-extract-{}", std::process::id()));
    let zip_path = tmp_dir.join("release.zip");
    fs::create_dir_all(&tmp_dir).map_err(|error| UpdateError::Extract(error.to_string()))?;

    let result = (|| {
        fs::write(&zip_path, archive_bytes)
            .map_err(|error| UpdateError::Extract(error.to_string()))?;
        let status = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "Expand-Archive -Path '{}' -DestinationPath '{}' -Force",
                    zip_path.display(),
                    tmp_dir.display()
                ),
            ])
            .status()
            .map_err(|error| UpdateError::Extract(error.to_string()))?;
        if !status.success() {
            return Err(UpdateError::Extract(format!(
                "Expand-Archive exited with {status}"
            )));
        }
        let extracted = tmp_dir.join("mymcp.exe");
        fs::copy(&extracted, dest).map_err(|error| UpdateError::Extract(error.to_string()))?;
        Ok(())
    })();

    let _ = fs::remove_dir_all(&tmp_dir);
    result
}

#[cfg(not(windows))]
fn extract_zip_binary(_archive_bytes: &[u8], _dest: &Path) -> Result<(), UpdateError> {
    Err(UpdateError::UnsupportedPlatform)
}

#[cfg(unix)]
fn replace_executable(staged: &Path, target: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(staged, fs::Permissions::from_mode(0o755))?;
    fs::rename(staged, target)
}

#[cfg(windows)]
fn replace_executable(staged: &Path, target: &Path) -> io::Result<()> {
    let backup = target.with_extension("exe.old");
    let _ = fs::remove_file(&backup);
    if target.exists() {
        fs::rename(target, &backup)?;
    }
    if let Err(error) = fs::rename(staged, target) {
        let _ = fs::rename(&backup, target);
        return Err(error);
    }
    let _ = fs::remove_file(&backup);
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn read_cache(path: &Path) -> Option<UpdateCache> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

fn write_cache(path: &Path, cache: &UpdateCache) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let content = serde_json::to_string_pretty(cache).map_err(io::Error::other)? + "\n";
    fs::write(path, content)
}
