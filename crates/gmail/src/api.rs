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

use crate::validators::{FAILURE_VALIDATOR, is_attachment_id, is_id};

/// Every path is one of the connected account's.
const ACCOUNT_URL: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
/// Where a message with files is sent, as Google takes large ones: the
/// same paths, below the account.
const UPLOAD_URL: &str = "https://gmail.googleapis.com/upload/gmail/v1/users/me";
/// No line of a message MyMCPs writes starts with two dashes and this.
const UPLOAD_BOUNDARY: &str = "mymcps_upload_boundary";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// A message with files takes longer to send or download.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
/// A thread comes with the text of all its messages, and none of their attachments.
const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// The statuses and reasons of Google that are passed on. Anything else in a
/// refusal is left out: Google can repeat in it what the request held, its
/// credentials included.
const KNOWN_REASONS: [&str; 48] = [
    // google.rpc.Code
    "ABORTED",
    "ALREADY_EXISTS",
    "CANCELLED",
    "DATA_LOSS",
    "DEADLINE_EXCEEDED",
    "FAILED_PRECONDITION",
    "INTERNAL",
    "INVALID_ARGUMENT",
    "NOT_FOUND",
    "OUT_OF_RANGE",
    "PERMISSION_DENIED",
    "RESOURCE_EXHAUSTED",
    "UNAUTHENTICATED",
    "UNAVAILABLE",
    "UNIMPLEMENTED",
    "UNKNOWN",
    // google.api.ErrorReason
    "ACCESS_TOKEN_SCOPE_INSUFFICIENT",
    "BILLING_DISABLED",
    "CONSUMER_INVALID",
    "CONSUMER_SUSPENDED",
    "RATE_LIMIT_EXCEEDED",
    "SERVICE_DISABLED",
    // The reasons of the Gmail API
    "accessNotConfigured",
    "authError",
    "backendError",
    "badRequest",
    "conflict",
    "dailyLimitExceeded",
    "delegationDenied",
    "domainPolicy",
    "duplicate",
    "failedPrecondition",
    "forbidden",
    "insufficientPermissions",
    "internalError",
    "invalid",
    "invalidArgument",
    "invalidParameter",
    "limitExceeded",
    "notFound",
    "parseError",
    "quotaExceeded",
    "rateLimitExceeded",
    "required",
    "uploadTooLarge",
    "userRateLimitExceeded",
    "unknownError",
    "unsupportedMediaType",
];

/// `/<collection>/<id>`. Every ID in a path goes through here, those Google
/// returned like those agents pass: one that could change where the request
/// goes is refused.
pub fn resource_path(collection: &str, id: &str) -> BuiltinResult<String> {
    if !is_id(id) {
        return Err(BuiltinError::tool(
            "Gmail returned an ID that MyMCPs does not accept in a request",
        ));
    }
    Ok(format!("/{collection}/{id}"))
}

/// `/messages/<message_id>/attachments/<attachment_id>`. Both IDs are checked
/// so that nothing Gmail returned can change where the request goes.
pub fn attachment_path(message_id: &str, attachment_id: &str) -> BuiltinResult<String> {
    let message = resource_path("messages", message_id)?;
    if !is_attachment_id(attachment_id) {
        return Err(BuiltinError::tool(
            "Gmail returned an ID that MyMCPs does not accept in a request",
        ));
    }
    Ok(format!("{message}/attachments/{attachment_id}"))
}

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
    /// The status, then the reasons.
    fn reasons(&self) -> impl Iterator<Item = &str> {
        let status = self.status.as_deref();
        let reasons = self
            .errors
            .iter()
            .chain(&self.details)
            .filter_map(|reason| reason.reason.as_deref());
        status.into_iter().chain(reasons)
    }

    fn has(&self, wanted: &[&str]) -> bool {
        self.reasons().any(|reason| wanted.contains(&reason))
    }

    /// Those of [`KNOWN_REASONS`] it gives, each once.
    fn known_reasons(&self) -> Vec<&'static str> {
        let mut known = Vec::new();
        for reason in self.reasons() {
            let listed = KNOWN_REASONS.iter().find(|known| **known == reason);
            if let Some(reason) = listed.filter(|reason| !known.contains(*reason)) {
                known.push(*reason);
            }
        }
        known
    }
}

/// What to do about a refusal.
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
        "RATE_LIMIT_EXCEEDED",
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
    if status == 409 || failure.has(&["ABORTED", "ALREADY_EXISTS"]) {
        return Some(
            "It conflicts with what the account holds now: a label needs a name that neither another label nor Gmail uses.",
        );
    }
    if status == 413 || failure.has(&["uploadTooLarge"]) {
        return Some(
            "The message is larger than Gmail takes. Attach fewer or smaller files, or send them in several messages.",
        );
    }
    if status == 400 || failure.has(&["INVALID_ARGUMENT", "invalidArgument"]) {
        return Some(
            "Google does not accept an argument: check the IDs, the labels with list_labels, the query, the page_token, and the addresses.",
        );
    }
    if status >= 500 {
        return Some(
            "Gmail failed for now. Try again in a moment; for a change or a send, check first whether it was applied.",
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

    let mut answered = format!("HTTP {status}");
    let reasons = failure.known_reasons();
    if !reasons.is_empty() {
        answered.push_str(&format!(" ({})", reasons.join(", ")));
    }
    if status == 401 || failure.status.as_deref() == Some("UNAUTHENTICATED") {
        return BuiltinError::authorization(format!(
            "Google rejected the saved authorization: {answered}. Re-authorize this MCP in MyMCPs."
        ));
    }

    let mut said = format!("Gmail refused the request: {answered}");
    if let Some(hint) = hint(&failure, status) {
        said.push_str(&format!(". {hint}"));
    }
    BuiltinError::tool(said)
}

/// What a request carries.
#[derive(Debug, Clone)]
enum Body {
    None,
    Json(Value),
    /// A message, with what Google takes in JSON beside it, such as its
    /// `threadId`: a multipart upload.
    Upload {
        metadata: Value,
        message: String,
    },
}

/// How to call the Gmail API.
#[derive(Debug, Clone)]
pub struct GmailRequest {
    method: Method,
    body: Body,
}

impl GmailRequest {
    pub fn get() -> Self {
        Self {
            method: Method::GET,
            body: Body::None,
        }
    }

    pub fn post(body: Value) -> Self {
        Self {
            method: Method::POST,
            body: Body::Json(body),
        }
    }

    /// A `POST` without a body.
    pub fn action() -> Self {
        Self {
            method: Method::POST,
            body: Body::None,
        }
    }

    pub fn put(body: Value) -> Self {
        Self {
            method: Method::PUT,
            body: Body::Json(body),
        }
    }

    pub fn delete() -> Self {
        Self {
            method: Method::DELETE,
            body: Body::None,
        }
    }

    /// Hand over `message` as it travels, through the upload path of the
    /// same resource, which takes messages up to 35 MB where `raw` in JSON
    /// takes far less. `metadata` is the resource without its `raw`.
    pub fn upload(method: Method, metadata: Value, message: String) -> Self {
        Self {
            method,
            body: Body::Upload { metadata, message },
        }
    }
}

/// A `multipart/related` upload: the JSON, then the message.
fn upload_body(metadata: &Value, message: &str) -> BuiltinResult<String> {
    let metadata = serde_json::to_string(metadata).map_err(BuiltinError::from)?;
    Ok(format!(
        "--{UPLOAD_BOUNDARY}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n{metadata}\r\n--{UPLOAD_BOUNDARY}\r\nContent-Type: message/rfc822\r\n\r\n{message}\r\n--{UPLOAD_BOUNDARY}--\r\n"
    ))
}

/// Why there is no answer.
enum Failed {
    /// It is larger than [`MAX_RESPONSE_BYTES`].
    TooLarge,
    Other(BuiltinError),
}

impl From<BuiltinError> for Failed {
    fn from(error: BuiltinError) -> Self {
        Self::Other(error)
    }
}

impl From<Failed> for BuiltinError {
    fn from(failed: Failed) -> Self {
        match failed {
            Failed::TooLarge => BuiltinError::tool(
                "Gmail answered with more text than MyMCPs reads at once. Ask for fewer results.",
            ),
            Failed::Other(error) => error,
        }
    }
}

fn fetch_failure(error: FetchError, changes: bool) -> Failed {
    let error = match error {
        FetchError::Timeout if changes => BuiltinError::tool(
            "Gmail did not respond in time. The change may still have been applied, and a message sent: check before retrying.",
        ),
        FetchError::Timeout => BuiltinError::tool(
            "Gmail did not respond in time. Try again, or ask for fewer results.",
        ),
        FetchError::ResponseTooLarge { .. } => return Failed::TooLarge,
        error => error.into(),
    };
    Failed::Other(error)
}

async fn fetch(
    context: &BuiltinToolContext,
    path: &str,
    request: GmailRequest,
) -> Result<Value, Failed> {
    let timeout = if matches!(request.body, Body::Upload { .. }) {
        UPLOAD_TIMEOUT
    } else {
        REQUEST_TIMEOUT
    };
    fetch_with(context, path, request, MAX_RESPONSE_BYTES, timeout).await
}

async fn fetch_with(
    context: &BuiltinToolContext,
    path: &str,
    request: GmailRequest,
    max_response_bytes: usize,
    timeout: Duration,
) -> Result<Value, Failed> {
    let GmailRequest { method, body } = request;
    let changes = method != Method::GET;
    let is_post = method == Method::POST;
    let is_upload = matches!(body, Body::Upload { .. });
    let url = if is_upload {
        let path = with_query(path, &[("uploadType", "multipart")]);
        Url::parse(&format!("{UPLOAD_URL}{path}"))
    } else {
        Url::parse(&format!("{ACCOUNT_URL}{path}"))
    }
    .map_err(BuiltinError::internal)?;

    let mut fetch = FetchRequest::new(method, url)
        .header("Accept", "application/json")
        .and_then(|fetch| {
            fetch.header("Authorization", &format!("Bearer {}", context.access_token))
        })
        .map_err(BuiltinError::from)?;
    match &body {
        Body::Json(body) => {
            fetch = fetch
                .header("Content-Type", "application/json")
                .map_err(BuiltinError::from)?
                .body(serde_json::to_string(body).map_err(BuiltinError::from)?);
        }
        Body::Upload { metadata, message } => {
            fetch = fetch
                .header(
                    "Content-Type",
                    &format!("multipart/related; boundary={UPLOAD_BOUNDARY}"),
                )
                .map_err(BuiltinError::from)?
                .body(upload_body(metadata, message)?);
        }
        // Google answers 411 to a POST that does not say how long it is.
        Body::None if is_post => {
            fetch = fetch
                .header("Content-Length", "0")
                .map_err(BuiltinError::from)?;
        }
        Body::None => {}
    }
    drop(body);

    let limits = UpstreamResponseLimits {
        max_response_bytes: Some(max_response_bytes),
        ..UpstreamResponseLimits::default()
    };
    let mut response = context
        .env
        .fetcher
        .fetch_with_same_origin_redirects(fetch.timeout(timeout), "Gmail API", limits)
        .await
        .map_err(|error| fetch_failure(error, changes))?;

    if !response.ok() {
        return Err(gmail_failure(&mut response).await.into());
    }
    let text = response
        .text()
        .await
        .map_err(|error| fetch_failure(error, changes))?;
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    Ok(serde_json::from_str(&text).map_err(BuiltinError::from)?)
}

/// Call the Gmail API as the connected Google sign-in. `path` starts with a
/// slash, below the account, and may hold a query. An empty answer is `null`.
pub async fn gmail_request(
    context: &BuiltinToolContext,
    path: &str,
    request: GmailRequest,
) -> BuiltinResult<Value> {
    Ok(fetch(context, path, request).await?)
}

/// [`gmail_request`], with the answer as `T`. `what` names it when it is not one.
pub async fn gmail_answer<T: DeserializeOwned>(
    context: &BuiltinToolContext,
    path: &str,
    request: GmailRequest,
    what: &str,
) -> BuiltinResult<T> {
    let answer = gmail_request(context, path, request).await?;
    read_answer(answer, what)
}

/// [`gmail_answer`] to a `GET`, or `None` when it is too large to read.
pub async fn gmail_answer_within_limit<T: DeserializeOwned>(
    context: &BuiltinToolContext,
    path: &str,
    what: &str,
) -> BuiltinResult<Option<T>> {
    match fetch(context, path, GmailRequest::get()).await {
        Ok(answer) => read_answer(answer, what).map(Some),
        Err(Failed::TooLarge) => Ok(None),
        Err(Failed::Other(error)) => Err(error),
    }
}

/// [`gmail_answer`] to a `GET` for a file download, with its own size limit
/// and timeout, or `None` when the response exceeds `max_response_bytes`.
pub async fn gmail_download_within_limit<T: DeserializeOwned>(
    context: &BuiltinToolContext,
    path: &str,
    max_response_bytes: usize,
    what: &str,
) -> BuiltinResult<Option<T>> {
    match fetch_with(
        context,
        path,
        GmailRequest::get(),
        max_response_bytes,
        DOWNLOAD_TIMEOUT,
    )
    .await
    {
        Ok(answer) => read_answer(answer, what).map(Some),
        Err(Failed::TooLarge) => Ok(None),
        Err(Failed::Other(error)) => Err(error),
    }
}

fn read_answer<T: DeserializeOwned>(answer: Value, what: &str) -> BuiltinResult<T> {
    serde_json::from_value(answer)
        .map_err(|_| BuiltinError::tool(format!("Gmail did not return {what}")))
}
