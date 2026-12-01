//! The tools that read: what they ask Google for, and what they make of mail.

mod support;

use mymcps_gmail::testing::{FakeGmail, fixtures, google_json};
use serde_json::{Value, json};
use support::Gmail;

/// A Gmail whose every message has these parts.
async fn holding(parts: Vec<Value>) -> Gmail {
    Gmail::new(FakeGmail::responding(move |request| {
        request
            .path()
            .strip_prefix("messages/")
            .map(|id| google_json(&fixtures::message_of(id, parts.clone()), 200))
    }))
    .await
}

async fn read(gmail: &Gmail, max_chars: usize) -> Value {
    gmail
        .call(
            "get_message",
            json!({ "message_id": "18a", "max_chars": max_chars }),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn reads_the_profile_and_the_labels() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    assert_eq!(
        gmail.call("get_profile", json!({})).await.unwrap(),
        json!({ "email_address": "ada@example.com", "messages_total": 1200, "threads_total": 800 })
    );
    assert_eq!(
        gmail.call("list_labels", json!({})).await.unwrap(),
        json!({ "labels": [
            { "id": "INBOX", "name": "INBOX", "type": "system", "label_list_visibility": "labelShow", "message_list_visibility": "hide" },
            { "id": "Label_12", "name": "Clients/Acme", "type": "user" },
        ] })
    );
}

#[tokio::test]
async fn lists_messages_with_a_summary_of_each() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let listed = gmail
        .call(
            "list_messages",
            json!({
                "query": "from:bob@example.com subject:\"a & b\"",
                "label_ids": ["INBOX", "Label_12"],
                "include_spam_trash": "true",
                "max_results": "2",
                "page_token": "42",
            }),
        )
        .await
        .unwrap();

    let requests = gmail.fake.requests();
    assert_eq!(requests[0].path(), "messages");
    assert_eq!(
        requests[0].query("q"),
        ["from:bob@example.com subject:\"a & b\""]
    );
    assert_eq!(requests[0].query("labelIds"), ["INBOX", "Label_12"]);
    assert_eq!(requests[0].query("includeSpamTrash"), ["true"]);
    assert_eq!(requests[0].query("maxResults"), ["2"]);
    assert_eq!(requests[0].query("pageToken"), ["42"]);
    assert_eq!(requests.len(), 3);
    for request in &requests[1..] {
        assert_eq!(request.query("format"), ["metadata"]);
        assert_eq!(
            request.query("metadataHeaders"),
            ["From", "To", "Cc", "Subject"]
        );
    }

    assert_eq!(listed["next_page_token"], "0987");
    assert_eq!(listed["messages"][1]["id"], "18b");
    assert_eq!(
        listed["messages"][0],
        json!({
            "id": "18a",
            "thread_id": "18thread",
            "date": "2025-12-01T10:00:00.000Z",
            "from": "Bob <bob@example.com>",
            "to": "ada@example.com",
            "subject": "Déjeuner",
            "snippet": "Tom & I can't wait",
            "label_ids": ["INBOX", "UNREAD"],
        })
    );
}

#[tokio::test]
async fn an_empty_search_is_an_empty_list() {
    let gmail = Gmail::new(FakeGmail::responding(|_| {
        Some(google_json(&json!({ "resultSizeEstimate": 0 }), 200))
    }))
    .await;
    for (tool, list) in [
        ("list_messages", "messages"),
        ("list_threads", "threads"),
        ("list_drafts", "drafts"),
    ] {
        let listed = gmail.call(tool, json!({ "query": "" })).await.unwrap();
        assert_eq!(listed, json!({ list: [] }), "{tool}");
    }
    assert_eq!(gmail.fake.requests()[0].query("maxResults"), ["20"]);
    assert_eq!(gmail.fake.requests()[0].query("q"), [""; 0]);
}

#[tokio::test]
async fn reads_a_message_with_what_a_reply_needs() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let message = gmail
        .call("get_message", json!({ "message_id": "18a" }))
        .await
        .unwrap();
    assert_eq!(gmail.fake.requests()[0].path(), "messages/18a");
    assert_eq!(gmail.fake.requests()[0].query("format"), ["full"]);
    assert_eq!(
        message,
        json!({
            "id": "18a",
            "thread_id": "18thread",
            "date": "2025-12-01T10:00:00.000Z",
            "from": "Bob <bob@example.com>",
            "to": "ada@example.com",
            "subject": "Déjeuner",
            "label_ids": ["INBOX", "UNREAD"],
            "rfc822_message_id": "<m2@mail.example.com>",
            "in_reply_to": "<m1@mail.example.com>",
            "references": ["<m0@mail.example.com>", "<m1@mail.example.com>"],
            "text": "On déjeune ?\n\nBob",
            "attachments": [{ "filename": "menu.pdf", "content_type": "application/pdf", "size": 2048 }],
        })
    );
}

#[tokio::test]
async fn converts_a_message_written_in_html_only() {
    let html = fixtures::text_part(
        "text/html",
        "<style>p { color: red }</style><p>Réunion <b>demain</b></p>",
    );
    let gmail = holding(vec![fixtures::text_part("text/plain", ""), html]).await;
    let message = read(&gmail, 1000).await;
    assert_eq!(message["text"], "Réunion demain");
    assert_eq!(message.get("warning"), None);
}

#[tokio::test]
async fn cuts_long_text_between_characters() {
    let gmail = holding(vec![fixtures::text_part("text/plain", &"é".repeat(5000))]).await;
    let message = read(&gmail, 500).await;
    assert_eq!(message["text"], "é".repeat(500));
    assert_eq!(message["text_truncated"], true);

    let gmail = holding(vec![fixtures::text_part(
        "text/html",
        &format!("<p>{}</p>", "é".repeat(5000)),
    )])
    .await;
    let message = read(&gmail, 500).await;
    assert_eq!(message["text"].as_str().unwrap().chars().count(), 500);
    assert_eq!(message["text_truncated"], true);
}

#[tokio::test]
async fn bounds_what_the_sender_wrote() {
    let files: Vec<Value> = (0..150)
        .map(|index| fixtures::file_part(&format!("{index}-{}", "x".repeat(400)), "image/png", 1))
        .collect();
    let gmail = Gmail::new(FakeGmail::responding(move |request| {
        let mut message = fixtures::message_of("18a", files.clone());
        let references = (0..80)
            .map(|index| format!("<{index}@example.com>"))
            .collect::<Vec<_>>()
            .join(" ");
        message["payload"]["headers"] = json!([
            { "name": "Subject", "value": "s".repeat(5000) },
            { "name": "References", "value": references },
        ]);
        (request.path() == "messages/18a").then(|| google_json(&message, 200))
    }))
    .await;
    let message = read(&gmail, 500).await;
    assert_eq!(message["subject"].as_str().unwrap().len(), 998);
    assert_eq!(message["subject_truncated"], true);
    assert_eq!(message["attachments"].as_array().unwrap().len(), 100);
    assert_eq!(message["attachments_truncated"], true);
    assert_eq!(
        message["attachments"][0]["filename"]
            .as_str()
            .unwrap()
            .len(),
        255
    );
    // The closest ones are kept, with a place left for the message itself.
    let references = message["references"].as_array().unwrap();
    assert_eq!(references.len(), 49);
    assert_eq!(references[48], "<79@example.com>");
}

#[tokio::test]
async fn an_attached_message_is_an_attachment_and_not_the_text() {
    let forwarded = json!({
        "mimeType": "message/rfc822",
        "filename": "forwarded.eml",
        "body": { "attachmentId": "A", "size": 10 },
        "parts": [fixtures::text_part("text/plain", "Inner")],
    });
    let gmail = holding(vec![
        forwarded,
        json!({ "mimeType": "text/plain", "filename": "notes.txt", "body": { "attachmentId": "B", "size": 3 } }),
        fixtures::text_part("text/plain", "Outer"),
    ])
    .await;
    let message = read(&gmail, 500).await;
    assert_eq!(message["text"], "Outer");
    assert_eq!(message["attachments"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn says_why_there_is_no_text() {
    let missing = json!({ "mimeType": "text/plain", "body": { "attachmentId": "A", "size": 10 } });
    let broken = json!({ "mimeType": "text/plain", "body": { "size": 10, "data": "not base64!" } });
    for part in [missing, broken] {
        let gmail = holding(vec![part]).await;
        let message = read(&gmail, 500).await;
        assert_eq!(message["text"], "");
        assert!(
            message["warning"]
                .as_str()
                .unwrap()
                .contains("its text is missing")
        );
    }
    // Bytes that are not UTF-8 do not lose the rest of the text.
    let latin = json!({ "mimeType": "text/plain", "body": { "size": 4, "data": "Y2Fm6Q" } });
    let gmail = holding(vec![latin]).await;
    assert_eq!(read(&gmail, 500).await["text"], "caf\u{fffd}");
}

#[tokio::test]
async fn lists_and_reads_threads() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    assert_eq!(
        gmail
            .call("list_threads", json!({ "label_ids": "INBOX" }))
            .await
            .unwrap(),
        json!({ "threads": [{ "id": "18thread", "snippet": "Tom & I" }] })
    );
    let thread = gmail
        .call("get_thread", json!({ "thread_id": "18thread" }))
        .await
        .unwrap();
    assert_eq!(thread["id"], "18thread");
    assert_eq!(thread["messages_total"], 2);
    assert_eq!(thread.get("messages_truncated"), None);
    assert_eq!(thread["messages"][0]["id"], "18a");
    assert_eq!(thread["messages"][1]["text"], "On déjeune ?\n\nBob");
}

#[tokio::test]
async fn a_long_thread_keeps_its_newest_messages_and_its_text_bounded() {
    let gmail = Gmail::new(FakeGmail::responding(|request| {
        let messages: Vec<Value> = (0..60)
            .map(|index| {
                fixtures::message_of(
                    &format!("m{index}"),
                    vec![fixtures::text_part("text/plain", &"x".repeat(30_000))],
                )
            })
            .collect();
        (request.path() == "threads/18thread")
            .then(|| google_json(&json!({ "id": "18thread", "messages": messages }), 200))
    }))
    .await;
    let thread = gmail
        .call(
            "get_thread",
            json!({ "thread_id": "18thread", "max_messages": 50, "max_chars": 20_000 }),
        )
        .await
        .unwrap();
    let messages = thread["messages"].as_array().unwrap();
    assert_eq!(thread["messages_total"], 60);
    assert_eq!(thread["messages_truncated"], true);
    assert_eq!(messages.len(), 50);
    assert_eq!(messages[49]["id"], "m59");
    let total: usize = messages
        .iter()
        .map(|message| message["text"].as_str().unwrap().len())
        .sum();
    assert_eq!(total, 100_000);
    assert_eq!(messages[49]["text"].as_str().unwrap().len(), 20_000);
    assert_eq!(messages[0]["text"], "");
    assert_eq!(messages[0]["text_truncated"], true);
}

#[tokio::test]
async fn refuses_wrong_arguments_before_contacting_google() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    for (tool, arguments, message) in [
        ("get_message", json!({}), "message_id is required"),
        (
            "get_message",
            json!({ "message_id": "../drafts" }),
            "message_id must be an ID, as returned by list_messages",
        ),
        (
            "get_message",
            json!({ "message_id": "18a?format=raw" }),
            "message_id must be an ID, as returned by list_messages",
        ),
        (
            "get_message",
            json!({ "message_id": "18a", "max_chars": 1 }),
            "max_chars must be an integer between 500 and 100000",
        ),
        (
            "get_thread",
            json!({ "thread_id": "18a", "max_messages": 51 }),
            "max_messages must be an integer between 1 and 50",
        ),
        (
            "list_messages",
            json!({ "max_results": 51 }),
            "max_results must be an integer between 1 and 50",
        ),
        (
            "list_messages",
            json!({ "query": "a\nb" }),
            "query must be a single line of text",
        ),
        (
            "list_messages",
            json!({ "label_ids": ["IN BOX"] }),
            "label_ids must be a label ID such as INBOX or Label_12, as returned by list_labels",
        ),
        (
            "list_threads",
            json!({ "label_ids": vec!["INBOX"; 11] }),
            "label_ids must be a list of at most 10 label IDs, as returned by list_labels",
        ),
        (
            "get_draft",
            json!({ "draft_id": "r/1" }),
            "draft_id must be an ID, as returned by list_drafts",
        ),
    ] {
        assert_eq!(gmail.refusal(tool, arguments).await, message, "{tool}");
    }
    assert!(gmail.fake.requests().is_empty());
}
