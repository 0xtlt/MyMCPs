//! The Gmail API, called as the connected Google sign-in: requests, and what
//! a refusal says.

use std::time::Duration;

use http::Method;
use mymcps_builtin::{BuiltinError, BuiltinResult, BuiltinToolContext};
use mymcps_net::{FetchError, FetchRequest, FetchResponse, UpstreamResponseLimits};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use url::Url;

use crate::validators::FAILURE_VALIDATOR;

/// Every path is one of the connected account's.
const ACCOUNT_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A thread comes with the text of all its messages, and none of their attachments.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Most of Google's own explanation that is passed on, in characters.
const MAX_MESSAGE_CHARS: usize = 500;

/// `path`, with these parameters as its query.
pub fn with_query(path: &str, parameters: &[(&str, &str)]) -> String {
    if parameters.is_empty() {
        return path.to_owned();
    }
    let query = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(parameters)
        .finish();
    format!("{path}?{query}")
}

/// The `error` of a refusal, as `FAILURE_VALIDATOR` leaves it.
#[derive(Debug, Default, Deserialize)]
struct Failure {
    message: Option<String>,
    status: Option<String>,
    #[serde(default)]
    errors: Vec<Reason>,
    #[serde(default)]
    details: Vec<Reason>,
}

#[derive(Debug, Deserialize)]
struct FailureBody {
    error: Failure,
}

#[derive(Debug, Deserialize)]
struct Reason {
    reason: Option<String>,
}

impl Failure {
    fn has(&self, wanted: &[&str]) -> bool {
        let status = self.status.as_deref();
        let reasons = self
            .errors
            .iter()
            .chain(&self.details)
            .filter_map(|reason| reason.reason.as_deref());
        status
            .into_iter()
            .chain(reasons)
            .any(|reason| wanted.contains(&reason))
    }
}

/// What to do about a refusal, when Google's own words do not say.
fn hint(failure: &Failure, status: u16) -> Option<&'static str> {
    if failure.has(&["SERVICE_DISABLED", "accessNotConfigured"]) {
        return Some(
            "The Gmail API is not enabled in the Google Cloud project of the OAuth client. Enable it in the Google Cloud console, then try again in a few minutes.",
        );
    }
    if failure.has(&["ACCESS_TOKEN_SCOPE_INSUFFICIENT", "insufficientPermissions"]) {
        return Some(
            "The saved authorization does not allow this. For a tool that drafts, files, or sends, an administrator must turn on write access from the MCPs page in MyMCPs, then re-authorize the MCP and keep every permission checked.",
        );
    }
    if failure.has(&[
        "RESOURCE_EXHAUSTED",
        "rateLimitExceeded",
        "quotaExceeded",
        "userRateLimitExceeded",
        "dailyLimitExceeded",
    ]) || status == 429
    {
        return Some(
            "Gmail quota reached for now. Wait a few minutes before trying again; Gmail also limits how many messages an account sends a day.",
        );
    }
    if failure.has(&["domainPolicy"]) {
        return Some(
            "The administrators of this Google Workspace do not allow this application. They can allow its Client ID under API controls in the Google Admin console.",
        );
    }
    if failure.has(&["FAILED_PRECONDITION", "failedPrecondition"]) {
        return Some("Check that Gmail is turned on for the connected Google account.");
    }
    if failure.has(&["NOT_FOUND", "notFound"]) || status == 404 {
        return Some(
            "Use an ID the list tools return now: one changes or disappears when a draft is sent, or a message or a label deleted.",
        );
    }
    None
}

async fn gmail_failure(response: &mut FetchResponse) -> BuiltinError {
    let status = response.status().as_u16();
    // A body that is not JSON, or that was cut at its limit, explains nothing.
    let body: Option<Value> = response.json().await.ok();
    let failure = FAILURE_VALIDATOR
        .validate_as::<FailureBody>(body.as_ref())
        .map(|failure| failure.error)
        .unwrap_or_default();

    if status == 401 || failure.status.as_deref() == Some("UNAUTHENTICATED") {
        return BuiltinError::authorization(
            "Google rejected the saved authorization. Re-authorize this MCP in MyMCPs.",
        );
    }

    let message = failure
        .message
        .as_deref()
        .filter(|message| !message.is_empty())
        .map(|message| message.chars().take(MAX_MESSAGE_CHARS).collect::<String>())
        .unwrap_or_else(|| format!("HTTP {status}"));
    let hint = hint(&failure, status)
        .map(|hint| format!(" {hint}"))
        .unwrap_or_default();
    BuiltinError::tool(format!("Gmail refused the request: {message}{hint}"))
}

/// How to call the Gmail API.
#[derive(Debug, Clone)]
pub struct GmailRequest {
    method: Method,
    /// Sent as JSON.
    body: Option<Value>,
}

impl GmailRequest {
    pub fn get() -> Self {
        Self {
            method: Method::GET,
            body: None,
        }
    }

    pub fn post(body: Value) -> Self {
        Self {
            method: Method::POST,
            body: Some(body),
        }
    }

    pub fn put(body: Value) -> Self {
        Self {
            method: Method::PUT,
            body: Some(body),
        }
    }

    pub fn delete() -> Self {
        Self {
            method: Method::DELETE,
            body: None,
        }
    }
}

fn fetch_failure(error: FetchError, changes: bool) -> BuiltinError {
    match error {
        FetchError::Timeout if changes => BuiltinError::tool(
            "Gmail did not respond in time. The change may still have been applied, and a message sent: check before retrying.",
        ),
        FetchError::Timeout => BuiltinError::tool(
            "Gmail did not respond in time. Try again, or ask for fewer results.",
        ),
        FetchError::ResponseTooLarge { .. } => BuiltinError::tool(
            "Gmail answered with more text than MyMCPs reads at once. Read the messages of a long thread one by one with get_message.",
        ),
        error => error.into(),
    }
}

/// Call the Gmail API as the connected Google sign-in. `path` starts with a
/// slash, below the account, and may hold a query. An empty answer is `null`.
pub async fn gmail_request(
    context: &BuiltinToolContext,
    path: &str,
    request: GmailRequest,
) -> BuiltinResult<Value> {
    let GmailRequest { method, body } = request;
    let changes = method != Method::GET;
    let url = Url::parse(&format!("{ACCOUNT_URL}{path}")).map_err(BuiltinError::internal)?;

    let mut fetch = FetchRequest::new(method, url)
        .header("Accept", "application/json")?
        .header("Authorization", &format!("Bearer {}", context.access_token))?;
    if let Some(body) = &body {
        fetch = fetch
            .header("Content-Type", "application/json")?
            .body(serde_json::to_string(body)?);
    }

    let limits = UpstreamResponseLimits {
        max_response_bytes: Some(MAX_RESPONSE_BYTES),
        ..UpstreamResponseLimits::default()
    };
    let mut response = context
        .env
        .fetcher
        .fetch_with_same_origin_redirects(fetch.timeout(REQUEST_TIMEOUT), "Gmail API", limits)
        .await
        .map_err(|error| fetch_failure(error, changes))?;

    if !response.ok() {
        return Err(gmail_failure(&mut response).await);
    }
    let text = response
        .text()
        .await
        .map_err(|error| fetch_failure(error, changes))?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_str(&text)?)
}

/// [`gmail_request`], with the answer as `T`. `what` names it when it is not one.
pub async fn gmail_answer<T: DeserializeOwned>(
    context: &BuiltinToolContext,
    path: &str,
    request: GmailRequest,
    what: &str,
) -> BuiltinResult<T> {
    let answer = gmail_request(context, path, request).await?;
    serde_json::from_value(answer)
        .map_err(|_| BuiltinError::tool(format!("Gmail did not return {what}")))
}
