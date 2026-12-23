//! Turns error text into a short diagnostic that is safe to persist or show
//! in the UI. Upstreams control their error text, so it is treated as
//! untrusted: common credential shapes are redacted before it crosses a
//! logging or presentation boundary.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;
use url::Url;

use crate::crypto::Encryption;
use crate::models::Mcp;
use crate::secrets::{decrypt_environment, decrypt_secret};

const REDACTED: &str = "[REDACTED]";

/// The length of a diagnostic unless the caller asks for another.
pub const DEFAULT_DIAGNOSTIC_LIMIT: usize = 500;

/// Upstreams choose the size of their error text, so pattern redaction only
/// ever scans this many characters of it.
const PATTERN_SCAN_CHARS: usize = 8 * 1024;

const CREDENTIAL_KEYS: &[&str] = &[
    "authorization",
    "csrftoken",
    "googleaccessid",
    "jsessionid",
    "passphrase",
    "sessionid",
    "sig",
    "xsrftoken",
];

const CREDENTIAL_KEY_SUFFIXES: &[&str] = &[
    "accesskey",
    "accountkey",
    "apikey",
    "credential",
    "password",
    "privatekey",
    "secret",
    "sessionkey",
    "signature",
    "subscriptionkey",
    "token",
];

fn static_regex(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid static pattern")
}

fn static_fancy_regex(pattern: &str) -> fancy_regex::Regex {
    fancy_regex::Regex::new(pattern).expect("a valid static pattern")
}

// The lookbehind covers every key character so that a key is only tried from
// its first character. Retrying from each "." or "-" made long runs quadratic.
static STRUCTURED_KEY_PATTERN: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
    static_fancy_regex(r#"(?<![A-Za-z0-9_.-])(["']?([A-Za-z0-9_.-]+)["']?\s*[:=]\s*)"#)
});
static STRUCTURED_VALUE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| static_regex(r#"^(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|[^\s,;&#}]+)"#));
static QUOTED_VALUE_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| static_regex(r#"^(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*')"#));
static AUTH_SCHEME_PATTERN: LazyLock<fancy_regex::Regex> = LazyLock::new(|| {
    static_fancy_regex(r#"(?i)(?<![A-Za-z0-9_])(?:Bearer|Basic)\s+(?!error\s*=)[^\s,;"']+"#)
});
static URL_CREDENTIALS_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| static_regex(r"://[^\s/:@]+:[^\s/@]+@"));
static CUT_URL_CREDENTIALS_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| static_regex(r"://[^\s/:@]+:[^\s/@]*$"));

/// `decodeURIComponent`, which fails on a malformed escape or on bytes that
/// are not UTF-8.
fn decode_uri_component(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = bytes.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

fn is_credential_key(value: &str) -> bool {
    // Check the raw key when malformed percent escapes cannot be decoded.
    let decoded =
        decode_uri_component(&value.replace('+', " ")).unwrap_or_else(|| value.to_string());
    let normalized: String = decoded
        .to_lowercase()
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .collect();
    CREDENTIAL_KEYS.contains(&normalized.as_str())
        || CREDENTIAL_KEY_SUFFIXES
            .iter()
            .any(|suffix| normalized.ends_with(suffix))
}

/// `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// A value as `URLSearchParams` serialises it.
fn form_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"*-._".contains(&byte) {
            encoded.push(byte as char);
        } else if byte == b' ' {
            encoded.push('+');
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// Each secret as it may appear in a diagnostic: raw, inside a JSON string,
/// and URL-encoded both ways. Longest first, so that replacing them one after
/// the other does not leave a secret half redacted by a shorter variant of
/// itself.
fn exact_secret_variants<'a>(values: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut variants: Vec<String> = Vec::new();
    let mut add = |variant: String| {
        if !variants.contains(&variant) {
            variants.push(variant);
        }
    };
    for value in values {
        if value.is_empty() {
            continue;
        }
        add(value.to_string());

        let json = serde_json::Value::String(value.to_string()).to_string();
        add(json[1..json.len() - 1].to_string());
        add(encode_uri_component(value));
        add(form_encode(value));
    }
    variants.sort_by_key(|variant| std::cmp::Reverse(variant.encode_utf16().count()));
    variants
}

/// The first `limit` UTF-16 code units of the text, as `String.slice` counts
/// them, without cutting a character in two.
fn truncate(text: &str, limit: usize) -> &str {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > limit {
            return &text[..index];
        }
    }
    text
}

/// Every place `needle` is in the text, one that begins inside another
/// included. Linear in both, whatever they repeat: an upstream can choose
/// both (Knuth, Morris and Pratt).
fn occurrences(text: &str, needle: &str) -> Vec<Range<usize>> {
    if needle.is_empty() || !text.contains(needle) {
        return Vec::new();
    }
    let needle = needle.as_bytes();
    // The longest start of the needle that also ends it, at each length.
    let mut borders = vec![0; needle.len()];
    let mut matched = 0;
    for index in 1..needle.len() {
        while matched > 0 && needle[index] != needle[matched] {
            matched = borders[matched - 1];
        }
        matched += usize::from(needle[index] == needle[matched]);
        borders[index] = matched;
    }
    let mut found = Vec::new();
    matched = 0;
    for (index, byte) in text.bytes().enumerate() {
        while matched > 0 && byte != needle[matched] {
            matched = borders[matched - 1];
        }
        matched += usize::from(byte == needle[matched]);
        if matched == needle.len() {
            found.push(index + 1 - matched..index + 1);
            matched = borders[matched - 1];
        }
    }
    found
}

/// The spans in order, those that overlap as one.
fn merged(mut spans: Vec<Range<usize>>) -> Vec<Range<usize>> {
    spans.sort_unstable_by_key(|span| span.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for span in spans {
        match merged.last_mut() {
            Some(last) if span.start < last.end => last.end = last.end.max(span.end),
            _ => merged.push(span),
        }
    }
    merged
}

/// The text with each of the spans, in order and apart, redacted.
fn redact_spans(text: &str, spans: &[Range<usize>]) -> String {
    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for span in spans {
        output.push_str(&text[cursor..span.start]);
        output.push_str(REDACTED);
        cursor = span.end;
    }
    output.push_str(&text[cursor..]);
    output
}

/// Where the values of credentials are assigned. Scan assignments without
/// consuming values for noncredential wrapper labels. This allows nested
/// forms such as `Response: {"token":"..."}` and `Cookie: session_token=...`
/// to be inspected at their inner key.
fn assigned_credentials(diagnostic: &str, truncated: bool) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut position = 0;

    while let Ok(Some(captures)) = STRUCTURED_KEY_PATTERN.captures_from_pos(diagnostic, position) {
        let (Some(whole), Some(key)) = (captures.get(0), captures.get(2)) else {
            break;
        };
        position = whole.end();
        if !is_credential_key(key.as_str()) {
            continue;
        }

        let value_start = whole.end();
        let rest = &diagnostic[value_start..];
        let Some(value) = STRUCTURED_VALUE_PATTERN.find(rest) else {
            continue;
        };

        // A quoted value that lost its closing quote to the cut runs to the end.
        let unterminated = truncated
            && (rest.starts_with('"') || rest.starts_with('\''))
            && !QUOTED_VALUE_PATTERN.is_match(rest);
        let value_length = if unterminated {
            rest.len()
        } else {
            value.end()
        };

        position = value_start + value_length;
        spans.push(value_start..position);
    }
    spans
}

/// What [`redact_pattern_credentials`] redacts, where it is in the text.
fn pattern_credentials(diagnostic: &str, truncated: bool) -> Vec<Range<usize>> {
    let mut spans = assigned_credentials(diagnostic, truncated);
    for found in AUTH_SCHEME_PATTERN.find_iter(diagnostic).flatten() {
        // The scheme stays: what it is followed by is the credential.
        let credential = found
            .as_str()
            .trim_start_matches(|character: char| !character.is_whitespace())
            .trim_start();
        spans.push(found.end() - credential.len()..found.end());
    }
    for found in URL_CREDENTIALS_PATTERN.find_iter(diagnostic) {
        spans.push(found.start() + "://".len()..found.end() - "@".len());
    }
    if truncated && let Some(found) = CUT_URL_CREDENTIALS_PATTERN.find(diagnostic) {
        spans.push(found.start() + "://".len()..found.end());
    }
    spans
}

/// `truncated` says the text was cut short, so a credential may be missing
/// the closing delimiter that would otherwise identify it.
fn redact_pattern_credentials(diagnostic: &str, truncated: bool) -> String {
    let mut redacted = String::new();
    let mut cursor = 0;
    for found in AUTH_SCHEME_PATTERN.find_iter(diagnostic).flatten() {
        let scheme = found
            .as_str()
            .split(char::is_whitespace)
            .next()
            .unwrap_or("");
        redacted.push_str(&diagnostic[cursor..found.start()]);
        redacted.push_str(scheme);
        redacted.push(' ');
        redacted.push_str(REDACTED);
        cursor = found.end();
    }
    redacted.push_str(&diagnostic[cursor..]);

    let mut redacted = URL_CREDENTIALS_PATTERN
        .replace_all(&redacted, "://[REDACTED]@")
        .into_owned();
    if truncated {
        redacted = CUT_URL_CREDENTIALS_PATTERN
            .replace(&redacted, "://[REDACTED]")
            .into_owned();
    }
    redact_spans(&redacted, &assigned_credentials(&redacted, truncated))
}

/// Redact a diagnostic and cut it to `limit` characters. `sensitive_values`
/// are secrets known to the caller, removed wherever they appear.
///
/// Everything is looked for in the text as it was written, and what overlaps
/// goes as one. Replaced one after the other, a value that is part of another
/// one, or of the word that announces a credential (`token=`), would hide the
/// rest of it from what is looked for next.
pub fn sanitize_diagnostic_with<'a>(
    raw: &str,
    limit: usize,
    sensitive_values: impl IntoIterator<Item = &'a str>,
) -> String {
    let secrets = exact_secret_variants(sensitive_values);
    let scan_length = limit.max(PATTERN_SCAN_CHARS);

    // What follows the part that is scanned is dropped, but a known secret
    // that begins in that part is recognised whole, and goes whole.
    let scanned = truncate(raw, scan_length).len();
    let longest = secrets.iter().map(String::len).max().unwrap_or(0);
    let within = raw.floor_char_boundary(scanned.saturating_add(longest));
    let known = merged(
        secrets
            .iter()
            .flat_map(|secret| occurrences(&raw[..within], secret))
            .collect(),
    );
    let end = known
        .iter()
        .find(|span| span.start < scanned && span.end > scanned)
        .map_or(scanned, |span| span.end);
    let text = &raw[..end];
    let was_cut = text.len() < raw.len();

    let mut spans = pattern_credentials(text, was_cut);
    spans.extend(known.into_iter().filter(|span| span.end <= end));
    let redacted = redact_spans(text, &merged(spans));

    // Again, for a credential whose shape a known secret in it was hiding.
    let scanned = truncate(&redacted, scan_length);
    let was_cut = was_cut || scanned.len() < redacted.len();
    truncate(&redact_pattern_credentials(scanned, was_cut), limit).to_string()
}

/// [`sanitize_diagnostic_with`] at the default length, with no known secret.
pub fn sanitize_diagnostic(raw: &str) -> String {
    sanitize_diagnostic_with(raw, DEFAULT_DIAGNOSTIC_LIMIT, [])
}

/// Decrypt the credentials associated with one MCP only long enough to
/// redact their exact values from diagnostics.
pub fn mcp_sensitive_values(encryption: &Encryption, mcp: &Mcp) -> Vec<String> {
    let mut values: Vec<String> = [
        &mcp.auth_bearer,
        &mcp.auth_header_value,
        &mcp.oauth_client_secret,
        &mcp.oauth_access_token,
        &mcp.oauth_refresh_token,
        &mcp.builtin_password,
    ]
    .into_iter()
    .filter_map(|column| decrypt_secret(encryption, column.as_deref()))
    .collect();

    // A corrupt encrypted environment is already reported by the caller. Do
    // not let diagnostic sanitization replace that error with another one.
    if let Ok(environment) = decrypt_environment(encryption, mcp.npm_env.as_deref()) {
        values.extend(environment.into_iter().map(|(_, value)| value));
    }
    values
}

/// Redact a diagnostic about one MCP, including the exact values of its
/// saved credentials.
pub fn sanitize_mcp_diagnostic(encryption: &Encryption, raw: &str, mcp: &Mcp) -> String {
    sanitize_mcp_diagnostic_with(encryption, raw, mcp, DEFAULT_DIAGNOSTIC_LIMIT, [])
}

pub fn sanitize_mcp_diagnostic_with<'a>(
    encryption: &Encryption,
    raw: &str,
    mcp: &Mcp,
    limit: usize,
    additional_sensitive_values: impl IntoIterator<Item = &'a str>,
) -> String {
    let known = mcp_sensitive_values(encryption, mcp);
    let additional: Vec<&str> = additional_sensitive_values.into_iter().collect();
    let sensitive: Vec<&str> = known
        .iter()
        .map(String::as_str)
        .chain(additional.iter().copied())
        .collect();
    sanitize_diagnostic_with(raw, limit, sensitive)
}

/// Whether a URL an upstream chose carries a credential: a saved one of this
/// MCP, however the URL writes it, or anything shaped like one. It is what
/// [`sanitize_mcp_diagnostic`] would redact, so such a URL is neither saved
/// nor requested.
pub fn url_carries_credentials(encryption: &Encryption, url: &Url, mcp: &Mcp) -> bool {
    let readings = url_readings(url.as_str());
    contain_secret(&readings, &known_secret_variants(encryption, mcp))
        || readings
            .iter()
            .any(|text| redact_pattern_credentials(text, false) != *text)
}

/// Whether a text an upstream sent still carries a saved credential of this
/// MCP, or one of `additional_sensitive_values`, once those
/// [`sanitize_mcp_diagnostic_with`] recognises are gone: one that is escaped
/// in part, which no exact replacement finds.
pub fn carries_escaped_credentials<'a>(
    encryption: &Encryption,
    text: &str,
    mcp: &Mcp,
    additional_sensitive_values: impl IntoIterator<Item = &'a str>,
) -> bool {
    let known = mcp_sensitive_values(encryption, mcp);
    let additional: Vec<&str> = additional_sensitive_values.into_iter().collect();
    let variants = exact_secret_variants(known.iter().map(String::as_str).chain(additional));
    let mut rest = text.to_owned();
    for secret in &variants {
        if rest.contains(secret) {
            rest = rest.replace(secret, "\0");
        }
    }
    contain_secret(&url_readings(&rest), &variants)
}

/// Whether a text carries a value, however it is escaped.
pub fn mentions(text: &str, value: &str) -> bool {
    contain_secret(&url_readings(text), &exact_secret_variants([value]))
}

fn known_secret_variants(encryption: &Encryption, mcp: &Mcp) -> Vec<String> {
    let known = mcp_sensitive_values(encryption, mcp);
    exact_secret_variants(known.iter().map(String::as_str))
}

/// A text as it is written, as its escapes read, and as the form it can be
/// reads: a query (`Url::query_pairs`) writes a space as `+`, which is not
/// what an escaped `+` is.
fn url_readings(written: &str) -> [String; 4] {
    let decoded = percent_decode(written);
    let spaced = decoded.replace('+', " ");
    let form = percent_decode(&written.replace('+', " "));
    [written.to_owned(), decoded, spaced, form]
}

/// In any case: a URL lowercases its host, and writes escapes in either.
fn contain_secret(texts: &[String], secrets: &[String]) -> bool {
    let secrets: Vec<String> = secrets.iter().map(|secret| secret.to_lowercase()).collect();
    texts.iter().any(|text| {
        let lowercased = text.to_lowercase();
        secrets.iter().any(|secret| lowercased.contains(secret))
    })
}

/// Every escape of a URL decoded. Anything malformed stays as written.
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let escaped = bytes
            .get(index + 1..index + 3)
            .filter(|_| bytes[index] == b'%')
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        decoded.push(escaped.unwrap_or(bytes[index]));
        index += if escaped.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::config::TEST_APP_KEY;
    use crate::secrets::{EnvironmentInput, encrypt_secret, merge_environment};

    const ONE_MEGABYTE: usize = 1024 * 1024;

    #[test]
    fn sanitizes_a_one_megabyte_hostile_diagnostic_without_blocking_the_process() {
        // Shapes that keep a pattern scanning without ever completing a match.
        let hostile_units = [
            "a.",
            "a-",
            "a ",
            "\"",
            "\"a",
            "Bearer ",
            "Bearer error ",
            "://a:",
            "://a:b",
            "token=\"",
            "token='x ",
            "token=\"a\\\" ",
        ];
        for unit in hostile_units {
            let hostile = unit.repeat(ONE_MEGABYTE.div_ceil(unit.len()));
            let started_at = Instant::now();
            let sanitized = sanitize_diagnostic_with(&hostile, 500, ["configured-secret"]);
            let elapsed = started_at.elapsed();

            assert!(sanitized.encode_utf16().count() <= 500);
            // The Node app allowed 250 ms; a debug build gets more room.
            assert!(
                elapsed.as_millis() < 2_000,
                "sanitizing {unit:?} runs took {elapsed:?}"
            );
        }
    }

    #[test]
    fn redacts_a_known_secret_wherever_it_appears_before_the_text_is_cut() {
        let secret = "opaque-value-without-a-credential-shape";
        let filler = "x".repeat(480);

        let sanitized =
            sanitize_diagnostic_with(&format!("{filler} {secret} trailing text"), 500, [secret]);

        assert!(sanitized.contains("[REDACTED]"));
        assert!(!sanitized.contains(&secret[..8]));
    }

    #[test]
    fn redacts_credentials_that_the_scan_limit_cut_short() {
        // A long redacted value pulls the end of the scanned text into the result.
        let padding = format!("token={}", "t".repeat(8 * 1024 - 60));
        let overflow = "y".repeat(1024);

        let quoted = sanitize_diagnostic(&format!(
            "{padding} \"password\":\"correct horse battery staple and more words {overflow}\""
        ));
        assert!(!quoted.contains("horse"));
        assert!(!quoted.contains("battery"));

        let url = sanitize_diagnostic(&format!(
            "{padding} https://user:url-password-{}{overflow}@example.test/mcp",
            "z".repeat(60)
        ));
        assert!(!url.contains("url-password"));
        assert!(url.contains("https://[REDACTED]"));
    }

    #[test]
    fn keeps_host_and_port_readable_at_the_end_of_an_untruncated_diagnostic() {
        assert_eq!(
            sanitize_diagnostic("connect ECONNREFUSED http://127.0.0.1:9999"),
            "connect ECONNREFUSED http://127.0.0.1:9999"
        );
        assert_eq!(
            sanitize_diagnostic("Unexpected token: \"abc def"),
            "Unexpected token: [REDACTED] def"
        );
    }

    #[test]
    fn redacts_structured_and_header_shaped_credentials_from_diagnostics() {
        let stringified = serde_json::json!({ "client_secret": "stringified-secret" }).to_string();
        let sanitized = sanitize_diagnostic(&format!(
            "Authorization: Bearer abc123 {{\"client_secret\":\"oauth-secret\",\"access_token\":\"access-secret\"}} https://example.test?X-Amz-Signature=aws-secret&code=useful-code session_id=session-secret Set-Cookie: jsessionid=session-cookie Stringified: {stringified} WWW-Authenticate: Bearer error=\"invalid_token\""
        ));
        for secret in [
            "abc123",
            "oauth-secret",
            "access-secret",
            "aws-secret",
            "session-secret",
            "session-cookie",
            "stringified-secret",
        ] {
            assert!(!sanitized.contains(secret), "{secret} in {sanitized}");
        }
        assert!(sanitized.contains("code=useful-code"));
        assert!(sanitized.contains("Bearer error=\"invalid_token\""));
        assert!(sanitized.contains("[REDACTED]"));
    }

    #[test]
    fn redacts_exact_custom_header_and_npm_environment_values() {
        let encryption = Encryption::new(TEST_APP_KEY);
        let header_secret = "p\"ass word";
        let environment_secret = "line\\break\nnext value";
        let mcp = Mcp {
            auth_header_value: encrypt_secret(&encryption, Some(header_secret)),
            npm_env: merge_environment(
                &encryption,
                None,
                &[EnvironmentInput {
                    name: "CUSTOM_CREDENTIAL".into(),
                    value: Some(environment_secret.into()),
                }],
            ),
            ..Default::default()
        };

        let json_diagnostic =
            serde_json::json!({ "arbitrary": header_secret, "another": environment_secret })
                .to_string();
        let form_encoded_header = form_encode(header_secret);
        let form_encoded_environment = form_encode(environment_secret);
        assert_eq!(form_encoded_header, "p%22ass+word");

        let sanitized = sanitize_mcp_diagnostic(
            &encryption,
            &format!(
                "{json_diagnostic} header={form_encoded_header} env={form_encoded_environment}"
            ),
            &mcp,
        );
        for leaked in [
            "p\\\"ass word",
            "line\\\\break\\nnext value",
            header_secret,
            environment_secret,
            form_encoded_header.as_str(),
            form_encoded_environment.as_str(),
        ] {
            assert!(!sanitized.contains(leaked), "{leaked} in {sanitized}");
        }
        assert!(sanitized.contains("[REDACTED]"));
    }

    #[test]
    fn finds_credentials_in_a_url_however_it_writes_them() {
        let encryption = Encryption::new(TEST_APP_KEY);
        let encrypted = |value| encrypt_secret(&encryption, Some(value));
        let mcp = Mcp {
            oauth_access_token: encrypted("Opaque/Access+Value é"),
            oauth_client_secret: encrypted("ClientValue"),
            oauth_refresh_token: encrypted("form one+two&three"),
            ..Default::default()
        };
        let carries =
            |url: &str| url_carries_credentials(&encryption, &Url::parse(url).unwrap(), &mcp);
        for url in [
            "https://meta.example/Opaque/Access+Value%20%C3%A9",
            "https://meta.example/?q=Opaque%2FAccess%2BValue+%C3%A9",
            "https://meta.example/%4fpaque%2faccess%2bvalue%20%c3%a9",
            "https://meta.example/%zz?q=%43lientValue",
            // A form, where `+` is a space and `%2B` is not.
            "https://meta.example/?q=%66orm+one%2Btwo%26three",
            "https://meta.example/?%66orm+one%2btwo%26three=x",
            "https://meta.example/?q=%66orm%20one%2Btwo%26three",
            "https://ClientValue.meta.example/",
            "https://meta.example/#ClientValue",
            // Shaped like one.
            "https://user:pass@meta.example/",
            "https://meta.example/?access_token=anything",
            "https://meta.example/?access%5Ftoken%3Danything",
        ] {
            assert!(carries(url), "{url}");
        }
        for url in [
            "https://meta.example/.well-known/oauth-protected-resource/mcp",
            "https://meta.example:8443/mcp?resource=gmail&version=1",
            "http://[::1]:8080/%zz",
        ] {
            assert!(!carries(url), "{url}");
        }
    }

    #[test]
    fn finds_the_credentials_a_text_escapes_in_part() {
        let encryption = Encryption::new(TEST_APP_KEY);
        let mcp = Mcp {
            oauth_access_token: encrypt_secret(&encryption, Some("opaque value+x")),
            ..Default::default()
        };
        let carries = |text: &str| carries_escaped_credentials(&encryption, text, &mcp, []);
        for text in [
            r#"Bearer error_uri="https://meta.example/%6Fpaque%20value%2Bx""#,
            "see https://meta.example/?q=%6fpaque+value%2bx",
        ] {
            assert!(carries(text), "{text}");
        }
        // An exact one is replaced where it is, and the rest is kept.
        for text in ["said opaque value+x, 100%", "Bearer realm=\"a+b\""] {
            assert!(!carries(text), "{text}");
        }
    }

    #[test]
    fn redacts_long_secrets_before_truncating() {
        let encryption = Encryption::new(TEST_APP_KEY);
        let secret = format!("opaque-{}-tail", "x".repeat(400));
        let mcp = Mcp {
            npm_env: merge_environment(
                &encryption,
                None,
                &[EnvironmentInput {
                    name: "OPAQUE_VALUE".into(),
                    value: Some(secret.clone()),
                }],
            ),
            ..Default::default()
        };

        let sanitized =
            sanitize_mcp_diagnostic(&encryption, &format!("startup echoed {secret}"), &mcp);
        assert!(sanitized.contains("[REDACTED]"));
        assert!(!sanitized.contains(&secret[..300]));
    }

    #[test]
    fn redacts_values_that_overlap_as_one() {
        let redact =
            |text: &str, values: &[&str]| sanitize_diagnostic_with(text, 500, values.to_vec());
        for (text, values, expected) in [
            // One is a part of the other, whichever comes first.
            (
                "key fake-k7-secret.",
                vec!["k7", "fake-k7-secret"],
                "key [REDACTED].",
            ),
            (
                "key fake-k7-secret.",
                vec!["fake-k7-secret", "k7"],
                "key [REDACTED].",
            ),
            // Each begins or ends in the other.
            (
                "a fake-left-mid-right b",
                vec!["fake-left-mid", "mid-right"],
                "a [REDACTED] b",
            ),
            (
                "a fake-left-mid-right b",
                vec!["mid-right", "fake-left-mid"],
                "a [REDACTED] b",
            ),
            // A chain, and a value that overlaps itself.
            ("a 1234567 b", vec!["123", "345", "567"], "a [REDACTED] b"),
            ("a xyxyxyx b", vec!["xyxyx"], "a [REDACTED] b"),
            // Side by side, they are two.
            ("onetwo", vec!["one", "two"], "[REDACTED][REDACTED]"),
            // A part of the mark that takes the place of another.
            ("fake-secret", vec!["fake-secret", "RED"], "[REDACTED]"),
        ] {
            assert_eq!(redact(text, &values), expected, "{text} {values:?}");
        }
    }

    #[test]
    fn a_known_value_does_not_hide_the_shape_of_a_credential() {
        for value in ["token", "Bearer", "e", "=", "://", ":", "@", "\"", "a"] {
            for text in [
                "access_token=pattern-only-1",
                "Authorization: Bearer pattern-only-1",
                "said Bearer pattern-only-1",
                "at https://user:pattern-only-1@example.test/mcp",
                "{\"client_secret\":\"pattern-only-1\"}",
            ] {
                let sanitized = sanitize_diagnostic_with(text, 500, [value]);
                for part in ["pattern", "only", "ttern"] {
                    assert!(!sanitized.contains(part), "{value}: {sanitized}");
                }
            }
        }
    }

    #[test]
    fn a_known_secret_at_the_end_of_the_scanned_text_goes_whole() {
        let secret = "fake-secret-across-the-edge";
        for before in 0..secret.len() {
            let text = format!(
                "{}{secret} and more",
                " ".repeat(PATTERN_SCAN_CHARS - before)
            );
            let sanitized =
                sanitize_diagnostic_with(&text, PATTERN_SCAN_CHARS + 100, [secret, "e"]);
            assert!(!sanitized.contains("fak"), "{before}");
            let sanitized = sanitize_diagnostic_with(&text, PATTERN_SCAN_CHARS, [secret, "e"]);
            assert!(!sanitized.contains("fak"), "{before}");
        }
    }

    /// Both can be the choice of an upstream: its text, and the id of the
    /// session it opened.
    #[test]
    fn redacts_repetitive_values_without_blocking_the_process() {
        let text = "a".repeat(ONE_MEGABYTE);
        for value in [
            "a".to_owned(),
            "a".repeat(32 * 1024),
            format!("{}b", "a".repeat(4096)),
        ] {
            let started_at = Instant::now();
            let sanitized = sanitize_diagnostic_with(&text, 500, [value.as_str()]);
            let elapsed = started_at.elapsed();
            assert!(sanitized.encode_utf16().count() <= 500);
            assert!(elapsed.as_millis() < 2_000, "took {elapsed:?}");
        }
    }

    #[test]
    fn recognises_credential_keys() {
        for key in [
            "Authorization",
            "api_key",
            "X-Amz-Signature",
            "client%5Fsecret",
            "session+token",
            "SIG",
        ] {
            assert!(is_credential_key(key), "{key}");
        }
        for key in ["code", "status", "signal", "%zz"] {
            assert!(!is_credential_key(key), "{key}");
        }
    }
}
