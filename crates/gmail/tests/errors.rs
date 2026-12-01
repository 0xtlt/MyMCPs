//! What an agent is told when Google refuses a request.

mod support;

use mymcps_gmail::testing::{ACCESS_TOKEN, FakeGmail, gmail_context, google_failure, google_json};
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
    let cases: [(u16, &str, &str, &str, &str); 10] = [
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
            "Google does not accept an argument",
        ),
        (
            409,
            "ABORTED",
            "aborted",
            "Label name exists or conflicts",
            "a label needs a name that neither another label nor Gmail uses",
        ),
        (
            503,
            "UNAVAILABLE",
            "backendError",
            "Backend Error",
            "check first whether it was applied",
        ),
    ];
    for (status, code, reason, message, hint) in cases {
        let error = refusal_for(move || google_failure(status, code, reason, message)).await;
        assert!(error.is_tool_error(), "{reason}: {error}");
        assert!(!error.is_authorization_error(), "{reason}: {error}");
        let said = error.to_string();
        assert!(
            said.starts_with(&format!("Gmail refused the request: HTTP {status} ({code}")),
            "{said}"
        );
        assert!(!said.contains(message), "{said}");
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
        "Google rejected the saved authorization: HTTP 401 (UNAUTHENTICATED). Re-authorize this MCP in MyMCPs."
    );

    let gmail = Gmail::new(FakeGmail::responding(move |_| Some(answer()))).await;
    let error = provider(&gmail.definition)
        .verify(gmail_context(gmail.env.clone()))
        .await
        .unwrap_err();
    assert!(error.is_authorization_error());
}

#[tokio::test]
async fn a_rejected_sign_in_names_its_status_and_the_known_reasons_only() {
    let echo = format!("Bearer {ACCESS_TOKEN} to: bob@example.com");
    for (answer, answered) in [
        (
            google_failure(401, "UNAUTHENTICATED", "authError", &echo),
            "HTTP 401 (UNAUTHENTICATED, authError)",
        ),
        (
            google_failure(403, "UNAUTHENTICATED", ACCESS_TOKEN, &echo),
            "HTTP 403 (UNAUTHENTICATED)",
        ),
        (google_failure(401, &echo, &echo, &echo), "HTTP 401"),
        (
            CannedResponse::new(http::StatusCode::UNAUTHORIZED).body(echo.clone()),
            "HTTP 401",
        ),
    ] {
        let error = refusal_for(move || answer.clone()).await;
        assert!(error.is_authorization_error(), "{error}");
        assert_eq!(
            error.to_string(),
            format!(
                "Google rejected the saved authorization: {answered}. Re-authorize this MCP in MyMCPs."
            )
        );
    }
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
async fn a_refusal_never_repeats_what_google_wrote() {
    let echo = format!("Bearer {ACCESS_TOKEN} to: bob@example.com");
    for answer in [
        google_failure(400, "INVALID_ARGUMENT", "invalidArgument", &echo),
        google_failure(400, &echo, &echo, &echo),
        google_failure(400, ACCESS_TOKEN, ACCESS_TOKEN, ACCESS_TOKEN),
        CannedResponse::new(http::StatusCode::BAD_REQUEST).body(echo.clone()),
        google_json(&json!({ "error": echo }), 400),
        google_json(&json!({ "error": { "status": { "x": echo } } }), 400),
    ] {
        let body = answer.clone();
        let said = refusal_for(move || body.clone()).await.to_string();
        assert!(
            said.starts_with("Gmail refused the request: HTTP 400"),
            "{said}"
        );
        for private in [ACCESS_TOKEN, "Bearer", "bob@example.com"] {
            assert!(!said.contains(private), "{said}");
        }
    }
}

#[tokio::test]
async fn a_refusal_names_its_status_and_the_known_reasons_once() {
    let error = refusal_for(|| google_failure(403, "PERMISSION_DENIED", "forbidden", "No.")).await;
    assert_eq!(
        error.to_string(),
        "Gmail refused the request: HTTP 403 (PERMISSION_DENIED, forbidden)"
    );
    let error =
        refusal_for(|| CannedResponse::new(http::StatusCode::IM_A_TEAPOT).body("<html>")).await;
    assert_eq!(error.to_string(), "Gmail refused the request: HTTP 418");
}

#[tokio::test]
async fn verifying_needs_a_profile_that_names_an_account() {
    for answer in [
        CannedResponse::new(http::StatusCode::OK),
        google_json(&json!({}), 200),
        google_json(&json!({ "emailAddress": " " }), 200),
        google_json(&json!({ "emailAddress": null }), 200),
    ] {
        let gmail = Gmail::new(FakeGmail::responding(move |_| Some(answer.clone()))).await;
        let error = provider(&gmail.definition)
            .verify(gmail_context(gmail.env.clone()))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "Gmail did not return the profile");
    }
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
    let said = gmail.refusal("list_threads", json!({})).await;
    assert!(
        said.starts_with("Gmail answered with more text than MyMCPs reads at once."),
        "{said}"
    );
}
