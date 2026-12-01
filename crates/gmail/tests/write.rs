//! The tools that draft, file, and send.

mod support;

use http::Method;
use mymcps_gmail::testing::{FakeGmail, GmailTestRequest};
use mymcps_gmail::{COMPOSE_SCOPE, MODIFY_SCOPE, SEND_SCOPE};
use serde_json::{Value, json};
use support::Gmail;

/// The answer of a call, and the one request it took.
async fn one_request(tool: &str, arguments: Value) -> (Value, GmailTestRequest) {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let answer = gmail.call(tool, arguments).await.unwrap();
    let requests = gmail.fake.requests();
    assert_eq!(requests.len(), 1, "{tool}");
    (answer, requests[0].clone())
}

#[tokio::test]
async fn lists_and_reads_drafts() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let listed = gmail
        .call("list_drafts", json!({ "query": "to:ada" }))
        .await
        .unwrap();
    assert_eq!(listed["drafts"][0]["draft_id"], "r-12");
    assert_eq!(listed["drafts"][0]["id"], "18draft");
    assert_eq!(listed["drafts"][0]["subject"], "Déjeuner");
    let requests = gmail.fake.requests();
    assert_eq!(requests[0].query("q"), ["to:ada"]);
    assert_eq!(requests[1].path(), "drafts/r-12");
    assert_eq!(requests[1].query("format"), ["metadata"]);

    let draft = gmail
        .call("get_draft", json!({ "draft_id": "r-12" }))
        .await
        .unwrap();
    assert_eq!(draft["draft_id"], "r-12");
    assert_eq!(draft["text"], "On déjeune ?\n\nBob");
}

#[tokio::test]
async fn drafts_a_reply_in_its_thread() {
    let (answer, request) = one_request(
        "create_draft",
        json!({
            "to": ["bob@example.com", "BOB@example.com"],
            "cc": "eve@example.com",
            "bcc": ["zoe@example.com"],
            "subject": "Re: Déjeuner",
            "text": "Oui !\nAda",
            "html": "<p>Oui !</p>",
            "thread_id": "18thread",
            "in_reply_to": "<m2@mail.example.com>",
            "references": "<m0@mail.example.com>\r\n <m1@mail.example.com>",
        }),
    )
    .await;
    assert_eq!(
        answer,
        json!({ "draft_id": "r-13", "id": "18new", "thread_id": "18thread" })
    );
    assert_eq!(
        (request.method.clone(), request.path()),
        (Method::POST, "drafts")
    );
    assert_eq!(
        request.json.as_ref().unwrap()["message"]["threadId"],
        "18thread"
    );
    let mail = request.mail();
    assert_eq!(mail.header("To").as_deref(), Some("bob@example.com"));
    assert_eq!(mail.header("Cc").as_deref(), Some("eve@example.com"));
    assert_eq!(mail.header("Bcc").as_deref(), Some("zoe@example.com"));
    assert_eq!(
        mail.header("Subject").as_deref(),
        Some("=?UTF-8?B?UmU6IETDqWpldW5lcg==?=")
    );
    assert_eq!(
        mail.header("In-Reply-To").as_deref(),
        Some("<m2@mail.example.com>")
    );
    assert_eq!(
        mail.header("References").as_deref(),
        Some("<m0@mail.example.com> <m1@mail.example.com> <m2@mail.example.com>")
    );
    assert_eq!(mail.texts("text/plain"), ["Oui !\r\nAda"]);
    assert_eq!(mail.texts("text/html"), ["<p>Oui !</p>"]);
}

#[tokio::test]
async fn saves_a_draft_without_recipients_and_replaces_it() {
    let (_, request) =
        one_request("create_draft", json!({ "subject": "Later", "text": "…" })).await;
    let names: Vec<String> = request
        .mail()
        .headers()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(
        names,
        [
            "Subject",
            "MIME-Version",
            "Content-Type",
            "Content-Transfer-Encoding"
        ]
    );
    assert_eq!(
        request.json.as_ref().unwrap()["message"].get("threadId"),
        None
    );

    let (answer, request) = one_request(
        "update_draft",
        json!({ "draft_id": "r-12", "to": "bob@example.com", "subject": "Now", "text": "Hi" }),
    )
    .await;
    assert_eq!(answer["draft_id"], "r-12");
    assert_eq!(
        (request.method.clone(), request.path()),
        (Method::PUT, "drafts/r-12")
    );
    assert_eq!(request.mail().header("Subject").as_deref(), Some("Now"));
}

#[tokio::test]
async fn deletes_a_draft_and_a_label() {
    for (tool, argument, id, path) in [
        ("delete_draft", "draft_id", "r-12", "drafts/r-12"),
        ("delete_label", "label_id", "Label_12", "labels/Label_12"),
    ] {
        let (answer, request) = one_request(tool, json!({ argument: id })).await;
        assert_eq!(answer, json!({ "deleted": id }));
        assert_eq!(
            (request.method.clone(), request.path()),
            (Method::DELETE, path)
        );
    }
}

#[tokio::test]
async fn changes_labels() {
    let (answer, request) = one_request(
        "modify_message_labels",
        json!({ "message_id": "18a", "add_label_ids": "STARRED", "remove_label_ids": ["UNREAD", "INBOX"] }),
    )
    .await;
    assert_eq!(
        answer,
        json!({ "id": "18a", "thread_id": "18thread", "label_ids": ["STARRED"] })
    );
    assert_eq!(request.path(), "messages/18a/modify");
    assert_eq!(
        request.json.unwrap(),
        json!({ "addLabelIds": ["STARRED"], "removeLabelIds": ["UNREAD", "INBOX"] })
    );

    let (answer, request) = one_request(
        "modify_thread_labels",
        json!({ "thread_id": "18thread", "remove_label_ids": ["INBOX"] }),
    )
    .await;
    assert_eq!(
        answer,
        json!({ "id": "18thread", "added_label_ids": [], "removed_label_ids": ["INBOX"] })
    );
    assert_eq!(request.path(), "threads/18thread/modify");

    let gmail = Gmail::new(FakeGmail::new()).await;
    for (tool, arguments) in [
        ("modify_message_labels", json!({ "message_id": "18a" })),
        (
            "modify_thread_labels",
            json!({ "thread_id": "18a", "add_label_ids": [] }),
        ),
    ] {
        assert_eq!(
            gmail.refusal(tool, arguments).await,
            "Set add_label_ids, remove_label_ids, or both"
        );
    }
    assert!(gmail.fake.requests().is_empty());
}

#[tokio::test]
async fn moves_a_message_to_the_trash_and_back() {
    for (tool, path) in [
        ("trash_message", "messages/18a/trash"),
        ("untrash_message", "messages/18a/untrash"),
    ] {
        let (answer, request) = one_request(tool, json!({ "message_id": "18a" })).await;
        assert_eq!(answer["id"], "18a");
        assert_eq!(
            (request.method.clone(), request.path()),
            (Method::POST, path)
        );
    }
}

#[tokio::test]
async fn creates_a_label() {
    let (answer, request) = one_request("create_label", json!({ "name": "Clients/Acme" })).await;
    assert_eq!(
        request.json.unwrap(),
        json!({ "name": "Clients/Acme", "labelListVisibility": "labelShow", "messageListVisibility": "show" })
    );
    assert_eq!(answer["id"], "Label_13");
    assert_eq!(answer["name"], "Clients/Acme");
}

#[tokio::test]
async fn sends_a_message_and_a_draft() {
    let sent =
        json!({ "sent": true, "id": "18sent", "thread_id": "18thread", "label_ids": ["SENT"] });
    let (answer, request) = one_request(
        "send_message",
        json!({ "bcc": "bob@example.com", "subject": "Hello", "text": "日本語 🎉", "thread_id": "18thread" }),
    )
    .await;
    assert_eq!(answer, sent);
    assert_eq!(request.path(), "messages/send");
    assert_eq!(request.json.as_ref().unwrap()["threadId"], "18thread");
    assert_eq!(request.mail().texts("text/plain"), ["日本語 🎉"]);

    let (answer, request) = one_request("send_draft", json!({ "draft_id": "r-12" })).await;
    assert_eq!(answer, sent);
    assert_eq!(request.path(), "drafts/send");
    assert_eq!(request.json.unwrap(), json!({ "id": "r-12" }));
}

#[tokio::test]
async fn sends_to_no_one_neither_a_message_nor_a_draft_it_may_not_write() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    assert_eq!(
        gmail
            .refusal(
                "send_message",
                json!({ "to": [], "subject": "Hi", "text": "Hi" })
            )
            .await,
        "Add at least one recipient in to, cc, or bcc"
    );
    let error = gmail
        .call_with(&[SEND_SCOPE], "send_draft", json!({ "draft_id": "r-12" }))
        .await
        .unwrap_err();
    assert!(error.is_tool_error());
    assert!(error.to_string().contains(COMPOSE_SCOPE), "{error}");
    assert!(gmail.fake.requests().is_empty());

    gmail
        .call_with(
            &[SEND_SCOPE, MODIFY_SCOPE],
            "send_draft",
            json!({ "draft_id": "r-12" }),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn no_argument_adds_a_header() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let injected = "\r\nBcc: evil@example.com";
    for tool in ["create_draft", "update_draft", "send_message"] {
        for (argument, value) in [
            ("to", json!(format!("bob@example.com{injected}"))),
            ("cc", json!([format!("bob@example.com{injected}")])),
            (
                "bcc",
                json!(["bob@example.com", format!("a@example.com{injected}")]),
            ),
            ("subject", json!(format!("Hi{injected}"))),
            ("subject", json!("Hi\nBcc: evil@example.com")),
            ("subject", json!("Hi\rBcc: evil@example.com")),
            ("subject", json!("Hi\u{85}there")),
            ("in_reply_to", json!(format!("<a@example.com>{injected}"))),
            ("references", json!([format!("<a@example.com>{injected}")])),
            ("thread_id", json!(format!("18a{injected}"))),
            // Each of these is more than one address.
            ("to", json!("bob@example.com, evil@example.com")),
            ("to", json!("Bob <bob@example.com>")),
            ("to", json!("bob@example.com;evil@example.com")),
            ("to", json!("bob\u{0}@example.com")),
            ("to", json!("bob\u{7f}@example.com")),
            ("to", json!("bøb@example.com")),
            ("to", json!(42)),
        ] {
            let mut arguments = json!({
                "draft_id": "r-12",
                "to": "bob@example.com",
                "subject": "Hi",
                "text": "Hi",
            });
            arguments[argument] = value.clone();
            let said = gmail.refusal(tool, arguments).await;
            assert!(
                said.starts_with(&format!("{argument} must be")),
                "{tool} {argument} {value}: {said}"
            );
        }
    }
    assert!(gmail.fake.requests().is_empty());

    // In the text, the same words are text.
    let (_, request) = one_request(
        "send_message",
        json!({ "to": "bob@example.com", "subject": "Hi", "text": format!("Hi{injected}") }),
    )
    .await;
    assert_eq!(request.mail().header("Bcc"), None);
    assert_eq!(
        request.mail().texts("text/plain"),
        [format!("Hi{injected}")]
    );
}

#[tokio::test]
async fn refuses_what_is_missing_or_too_long() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let many: Vec<String> = (0..51)
        .map(|index| format!("a{index}@example.com"))
        .collect();
    let ids = vec!["<a@example.com>"; 51];
    for (tool, arguments, message) in [
        (
            "send_message",
            json!({ "to": "a@example.com", "text": "Hi" }),
            "subject is required",
        ),
        (
            "send_message",
            json!({ "to": "a@example.com", "subject": "Hi", "text": "" }),
            "text is required",
        ),
        (
            "create_draft",
            json!({ "subject": "Hi", "text": "x".repeat(100_001) }),
            "text must be text of at most 100000 characters",
        ),
        (
            "create_draft",
            json!({ "subject": "s".repeat(256), "text": "Hi" }),
            "subject must be text of at most 255 characters",
        ),
        (
            "create_draft",
            json!({ "subject": "Hi", "text": "Hi", "html": "x".repeat(200_001) }),
            "html must be text of at most 200000 characters",
        ),
        (
            "create_draft",
            json!({ "to": many, "subject": "Hi", "text": "Hi" }),
            "to must be a list of at most 50 email addresses such as name@example.com, without display names",
        ),
        (
            "create_draft",
            json!({ "subject": "Hi", "text": "Hi", "references": ids }),
            "references must be a list of at most 50 Message-IDs, as returned by get_message",
        ),
        (
            "update_draft",
            json!({ "subject": "Hi", "text": "Hi" }),
            "draft_id is required",
        ),
        ("create_label", json!({}), "name is required"),
        (
            "create_label",
            json!({ "name": "x", "label_list_visibility": "shown" }),
            "label_list_visibility must be one of: labelShow, labelShowIfUnread, labelHide",
        ),
        (
            "delete_label",
            json!({ "label_id": "Label 12" }),
            "label_id must be a label ID such as INBOX or Label_12, as returned by list_labels",
        ),
        ("trash_message", json!({}), "message_id is required"),
    ] {
        assert_eq!(gmail.refusal(tool, arguments).await, message, "{tool}");
    }
    assert!(gmail.fake.requests().is_empty());
}
