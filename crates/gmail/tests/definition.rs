//! The definition of the MCP: its sign-in, and the tools it lists.

mod support;

use std::collections::BTreeSet;
use std::sync::LazyLock;

use mymcps_builtin::BuiltinMcpDefinition;
use mymcps_builtin::oauth::{builtin_authorization_url, requested_builtin_scopes};
use mymcps_core::models::Mcp;
use mymcps_gmail::testing::{FakeGmail, gmail_context};
use mymcps_gmail::{COMPOSE_SCOPE, MODIFY_SCOPE, READ_SCOPE, SEND_SCOPE};
use serde_json::{Value, json};
use support::{Gmail, provider};

static DEFINITION: LazyLock<BuiltinMcpDefinition> = LazyLock::new(mymcps_gmail::definition);

#[test]
fn signs_in_with_the_google_cloud_oauth_client_of_the_team() {
    assert_eq!(DEFINITION.key(), "gmail");
    assert_eq!(DEFINITION.name(), "Gmail");
    assert!(DEFINITION.has_download());
    assert!(DEFINITION.has_upload());
    assert!(DEFINITION.settings().is_empty());
    let oauth = DEFINITION.oauth().unwrap();
    assert_eq!(
        oauth.authorize_url,
        "https://accounts.google.com/o/oauth2/v2/auth"
    );
    assert_eq!(oauth.token_url, "https://oauth2.googleapis.com/token");
    assert_eq!(
        oauth.authorize_params,
        [("access_type", "offline"), ("prompt", "consent")]
    );
    assert!(oauth.sends_redirect_uri_with_code);
    assert_eq!(oauth.credential_provider, Some("google"));
    let client_id = oauth.client_id_pattern.as_ref().unwrap();
    assert!(client_id.is_match("1234567890-abc.apps.googleusercontent.com"));
    assert!(!client_id.is_match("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-field"));
}

#[test]
fn asks_google_for_no_more_than_the_admin_allowed() {
    let oauth = DEFINITION.oauth().unwrap();
    let read_only = Mcp::default();
    let writable = Mcp {
        builtin_write_enabled: true,
        ..Mcp::default()
    };
    assert_eq!(
        requested_builtin_scopes(oauth, &read_only),
        ["https://www.googleapis.com/auth/gmail.readonly"]
    );
    assert_eq!(
        requested_builtin_scopes(oauth, &writable),
        [
            "https://www.googleapis.com/auth/gmail.readonly",
            "https://www.googleapis.com/auth/gmail.compose",
            "https://www.googleapis.com/auth/gmail.modify",
            "https://www.googleapis.com/auth/gmail.send",
        ]
    );
    let url = builtin_authorization_url(
        oauth,
        "client",
        "https://mcp.example.com/mcps/oauth/callback",
        "state",
        &requested_builtin_scopes(oauth, &read_only),
    )
    .unwrap();
    assert!(url.contains("access_type=offline"), "{url}");
    assert!(url.contains("prompt=consent"), "{url}");
    assert!(
        url.contains("redirect_uri=https%3A%2F%2Fmcp.example.com%2Fmcps%2Foauth%2Fcallback"),
        "{url}"
    );
}

#[test]
fn needs_one_permission_for_each_kind_of_tool() {
    let expected: [(&str, &[&str], bool); 21] = [
        ("get_profile", &[READ_SCOPE, MODIFY_SCOPE], false),
        ("list_labels", &[READ_SCOPE, MODIFY_SCOPE], false),
        ("list_messages", &[READ_SCOPE, MODIFY_SCOPE], false),
        ("get_message", &[READ_SCOPE, MODIFY_SCOPE], false),
        ("get_attachment_link", &[READ_SCOPE, MODIFY_SCOPE], false),
        ("list_threads", &[READ_SCOPE, MODIFY_SCOPE], false),
        ("get_thread", &[READ_SCOPE, MODIFY_SCOPE], false),
        ("list_drafts", &[COMPOSE_SCOPE], false),
        ("get_draft", &[COMPOSE_SCOPE], false),
        ("create_upload_link", &[COMPOSE_SCOPE, SEND_SCOPE], true),
        ("create_draft", &[COMPOSE_SCOPE], true),
        ("update_draft", &[COMPOSE_SCOPE], true),
        ("delete_draft", &[COMPOSE_SCOPE], true),
        ("modify_message_labels", &[MODIFY_SCOPE], true),
        ("modify_thread_labels", &[MODIFY_SCOPE], true),
        ("trash_message", &[MODIFY_SCOPE], true),
        ("untrash_message", &[MODIFY_SCOPE], true),
        ("create_label", &[MODIFY_SCOPE], true),
        ("delete_label", &[MODIFY_SCOPE], true),
        ("send_message", &[SEND_SCOPE], true),
        ("send_draft", &[SEND_SCOPE], true),
    ];
    let tools = DEFINITION.tools();
    assert_eq!(tools.len(), expected.len());
    for (tool, (name, scopes, write)) in tools.iter().zip(expected) {
        assert_eq!(tool.name, name);
        assert_eq!(tool.requires_any_scope, scopes, "{name}");
        assert_eq!(tool.write, write, "{name}");
        assert!(!tool.asks_approval, "{name}");
    }
}

#[test]
fn sends_a_draft_with_both_the_permission_to_send_and_one_to_write_drafts() {
    let tool = DEFINITION.tool("send_draft").unwrap();
    for (granted, missing) in [
        (vec![SEND_SCOPE, COMPOSE_SCOPE], None),
        (vec![SEND_SCOPE, MODIFY_SCOPE], None),
        (
            vec![SEND_SCOPE, READ_SCOPE],
            Some(&[COMPOSE_SCOPE, MODIFY_SCOPE][..]),
        ),
        (vec![COMPOSE_SCOPE, MODIFY_SCOPE], Some(&[SEND_SCOPE][..])),
        (vec![], Some(&[SEND_SCOPE][..])),
    ] {
        let granted: Vec<String> = granted.into_iter().map(str::to_owned).collect();
        assert_eq!(tool.missing_scopes(Some(&granted)), missing, "{granted:?}");
    }
    assert_eq!(tool.missing_scopes(None), None);
    for tool in DEFINITION.tools() {
        assert_eq!(
            tool.also_requires_any_scope.is_empty(),
            tool.name != "send_draft"
        );
    }
}

fn names(list: Option<&Value>) -> BTreeSet<String> {
    match list {
        Some(Value::Array(names)) => names
            .iter()
            .map(|name| name.as_str().unwrap().to_owned())
            .collect(),
        Some(Value::Object(properties)) => properties.keys().cloned().collect(),
        _ => BTreeSet::new(),
    }
}

/// Vine describes a choice among words by the words alone.
fn type_of(schema: &Value) -> Value {
    match schema.get("type") {
        Some(named) => named.clone(),
        None if schema.get("enum").is_some() => json!("string"),
        None => Value::Null,
    }
}

/// The schema a tool advertises is written by hand, for its descriptions and
/// defaults: it must agree with what its validator enforces.
#[test]
fn checks_the_arguments_it_advertises() {
    for (tool, (name, enforced)) in DEFINITION.tools().iter().zip(DEFINITION.enforced_schemas()) {
        assert_eq!(tool.name, name);
        let advertised = tool.input_schema;
        for list in ["properties", "required"] {
            assert_eq!(
                names(enforced.get(list)),
                names(advertised.get(list)),
                "{list} of {name}"
            );
        }
        for (argument, described) in advertised["properties"].as_object().unwrap() {
            let checked = &enforced["properties"][argument];
            assert_eq!(type_of(checked), described["type"], "{name}.{argument}");
            for bound in ["minimum", "maximum", "maxItems", "maxLength", "enum"] {
                if let Some(said) = described.get(bound) {
                    assert_eq!(
                        checked.get(bound),
                        Some(said),
                        "{bound} of {name}.{argument}"
                    );
                }
            }
            if let Some(items) = described.get("items") {
                assert_eq!(
                    type_of(&checked["items"]),
                    items["type"],
                    "items of {name}.{argument}"
                );
            }
        }
    }
}

#[tokio::test]
async fn verifies_the_sign_in_by_reading_the_profile() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    provider(&gmail.definition)
        .verify(gmail_context(gmail.env.clone()))
        .await
        .unwrap();

    let requests = gmail.fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, http::Method::GET);
    assert_eq!(
        requests[0].url.as_str(),
        "https://gmail.googleapis.com/gmail/v1/users/me/profile"
    );
    assert_eq!(
        requests[0].header("authorization").as_deref(),
        Some("Bearer google-access-token")
    );
}
