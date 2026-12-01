//! What an agent is told when Google refuses a request.

mod support;

use mymcps_gmail::testing::{FakeGmail, gmail_context, google_failure, google_json};
use mymcps_net::CannedResponse;
use serde_json::json;
use support::{Gmail, provider};

async fn refusal_for(
    answer: impl Fn() -> CannedResponse + Send + Sync + 'static,
) -> mymcps_builtin::BuiltinError {
    let gmail = Gmail::new(FakeGmail::responding(move |_| Some(answer()))).await;
    gmail.call("list_labels", json!({})).await.unwrap_err()
}

#[tokio::test]
async fn explains_what_to_do_about_a_refusal() {
    let cases: [(u16, &str, &str, &str, &str); 8] = [
        (
            403,
            "PERMISSION_DENIED",
            "SERVICE_DISABLED",
            "Gmail API has not been used in project 123 before or it is disabled.",
            "The Gmail API is not enabled in the Google Cloud project of the OAuth client.",
        ),
        (
            403,
            "PERMISSION_DENIED",
            "insufficientPermissions",
            "Request had insufficient authentication scopes.",
            "turn on write access from the MCPs page in MyMCPs, then re-authorize the MCP",
        ),
        (
            403,
            "PERMISSION_DENIED",
            "userRateLimitExceeded",
            "User-rate limit exceeded.",
            "Gmail quota reached for now.",
        ),
        (
            429,
            "RESOURCE_EXHAUSTED",
            "rateLimitExceeded",
            "Quota exceeded.",
            "Gmail quota reached for now.",
        ),
        (
            403,
            "PERMISSION_DENIED",
            "domainPolicy",
            "The domain administrators have disabled Gmail apps.",
            "They can allow its Client ID",
        ),
        (
            400,
            "FAILED_PRECONDITION",
            "failedPrecondition",
            "Mail service not enabled",
            "Check that Gmail is turned on",
        ),
        (
            404,
            "NOT_FOUND",
            "notFound",
            "Requested entity was not found.",
            "Use an ID the list tools return now",
        ),
        (
            400,
            "INVALID_ARGUMENT",
            "invalidArgument",
            "Invalid label: Nope",
            "",
        ),
    ];
    for (status, code, reason, message, hint) in cases {
        let error = refusal_for(move || google_failure(status, code, reason, message)).await;
        assert!(error.is_tool_error(), "{reason}: {error}");
        assert!(!error.is_authorization_error(), "{reason}: {error}");
        let said = error.to_string();
        assert!(
            said.starts_with(&format!("Gmail refused the request: {message}")),
            "{said}"
        );
        assert!(said.contains(hint), "{reason}: {said}");
    }
}

#[tokio::test]
async fn a_rejected_sign_in_asks_to_authorize_again() {
    let answer = || {
        google_json(
            &json!({ "error": { "code": 401, "message": "Invalid Credentials", "status": "UNAUTHENTICATED" } }),
            401,
        )
    };
    let error = refusal_for(answer).await;
    assert!(error.is_authorization_error());
    assert_eq!(
        error.to_string(),
        "Google rejected the saved authorization. Re-authorize this MCP in MyMCPs."
    );

    let gmail = Gmail::new(FakeGmail::responding(move |_| Some(answer()))).await;
    let error = provider(&gmail.definition)
        .verify(gmail_context(gmail.env.clone()))
        .await
        .unwrap_err();
    assert!(error.is_authorization_error());
}

#[tokio::test]
async fn verifying_fails_when_the_api_is_not_enabled() {
    let gmail = Gmail::new(FakeGmail::responding(|_| {
        Some(google_failure(
            403,
            "PERMISSION_DENIED",
            "accessNotConfigured",
            "Gmail API is disabled.",
        ))
    }))
    .await;
    let error = provider(&gmail.definition)
        .verify(gmail_context(gmail.env.clone()))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("The Gmail API is not enabled"),
        "{error}"
    );
}

#[tokio::test]
async fn a_refusal_without_json_names_its_status_and_a_long_one_is_cut() {
    let error =
        refusal_for(|| CannedResponse::new(http::StatusCode::BAD_GATEWAY).body("<html>")).await;
    assert_eq!(error.to_string(), "Gmail refused the request: HTTP 502");
    let error =
        refusal_for(|| google_failure(400, "INVALID_ARGUMENT", "x", &"é".repeat(2000))).await;
    assert_eq!(
        error.to_string(),
        format!("Gmail refused the request: {}", "é".repeat(500))
    );
}

#[tokio::test]
async fn says_when_the_answer_is_not_the_one_expected() {
    for (tool, arguments, message) in [
        ("get_profile", json!({}), "Gmail did not return the profile"),
        (
            "get_message",
            json!({ "message_id": "18a" }),
            "Gmail did not return the message",
        ),
        (
            "trash_message",
            json!({ "message_id": "18a" }),
            "Gmail did not return the message it changed",
        ),
        (
            "send_message",
            json!({ "to": "ada@example.com", "subject": "Hi", "text": "Hi" }),
            "Gmail did not return the message it sent. Do not send it again",
        ),
    ] {
        let gmail = Gmail::new(FakeGmail::responding(|_| {
            Some(google_json(&json!({}), 200))
        }))
        .await;
        assert_eq!(gmail.refusal(tool, arguments).await, message, "{tool}");
    }
}

#[tokio::test]
async fn refuses_an_answer_larger_than_it_reads() {
    let gmail = Gmail::new(FakeGmail::responding(|_| {
        Some(google_json(
            &json!({ "id": "18thread", "filler": "x".repeat(17 * 1024 * 1024) }),
            200,
        ))
    }))
    .await;
    let said = gmail
        .refusal("get_thread", json!({ "thread_id": "18thread" }))
        .await;
    assert!(
        said.starts_with("Gmail answered with more text than MyMCPs reads at once."),
        "{said}"
    );
}
