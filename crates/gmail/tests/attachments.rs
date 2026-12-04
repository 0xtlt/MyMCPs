//! Files attached to the messages the MCP drafts and sends: uploaded through
//! create_upload_link, then named in `attachments`.

mod support;

use std::sync::Arc;

use http::Method;
use mymcps_builtin::{BuiltinToolContext, BuiltinUploadTarget};
use mymcps_gmail::testing::{FakeGmail, GmailTestRequest, gmail_context, gmail_context_with};
use mymcps_gmail::{COMPOSE_SCOPE, READ_SCOPE, SEND_SCOPE};
use serde_json::{Value, json};
use support::{Gmail, provider};

/// The first bytes of a PNG, which no text decoding would keep whole.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89";

fn mail(attachments: Value) -> Value {
    let mut mail = json!({
        "to": ["bob@example.com"],
        "subject": "Photos",
        "text": "Here they are.",
        "html": "<p>Here they are.</p>",
    });
    if !attachments.is_null() {
        mail["attachments"] = attachments;
    }
    mail
}

fn only_request(gmail: &Gmail) -> GmailTestRequest {
    let requests = gmail.fake.requests();
    assert_eq!(requests.len(), 1);
    requests[0].clone()
}

fn not_uploaded(id: &str) -> String {
    format!(
        "No file is uploaded as \"{id}\". Send the file to the link create_upload_link returned with this upload_id, then try again. An uploaded file can be attached for 60 minutes."
    )
}

#[tokio::test]
async fn sends_an_image_with_the_text_and_its_html() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let photo = gmail.upload_file("pixel.png", PNG, Some("image/png")).await;

    let answer = gmail
        .call("send_message", mail(json!([photo])))
        .await
        .unwrap();
    assert_eq!(
        answer,
        json!({
            "sent": true,
            "id": "18sent",
            "thread_id": "18thread",
            "label_ids": ["SENT"],
            "attachments": [{ "filename": "pixel.png", "size": PNG.len() }],
        })
    );

    // Handed over through the upload path, as a message of its own.
    let request = only_request(&gmail);
    assert_eq!(request.method, Method::POST);
    assert!(request.is_upload());
    assert_eq!(
        request.url.as_str(),
        "https://gmail.googleapis.com/upload/gmail/v1/users/me/messages/send?uploadType=multipart"
    );
    assert_eq!(
        request.header("content-type").as_deref(),
        Some("multipart/related; boundary=mymcps_upload_boundary")
    );
    assert_eq!(request.metadata(), json!({}));
    assert!(
        request
            .body
            .contains("\r\nContent-Type: message/rfc822\r\n\r\n")
    );

    let sent = request.mail();
    assert_eq!(sent.header("To").as_deref(), Some("bob@example.com"));
    assert_eq!(
        sent.header("Content-Type").as_deref(),
        Some("multipart/mixed; boundary=\"=_mymcps_mixed\"")
    );
    assert_eq!(sent.texts("text/plain"), ["Here they are."]);
    assert_eq!(sent.texts("text/html"), ["<p>Here they are.</p>"]);
    assert!(sent.0.contains("Content-Type: multipart/alternative;"));
    assert!(sent.0.ends_with("\r\n--=_mymcps_mixed--\r\n"), "{}", sent.0);

    let attachments = sent.attachments();
    assert_eq!(attachments.len(), 1);
    let (headers, content) = &attachments[0];
    assert_eq!(
        headers,
        "Content-Type: image/png; name=\"pixel.png\"\r\nContent-Disposition: attachment; filename=\"pixel.png\"\r\nContent-Transfer-Encoding: base64"
    );
    assert_eq!(content, PNG);
    assert!(sent.0.split("\r\n").all(|line| line.len() <= 78));
}

#[tokio::test]
async fn sends_several_files_each_once_and_types_them_by_their_name() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let first = gmail.upload_file("one.png", PNG, None).await;
    let second = gmail
        .upload_file("Café menu.pdf", b"%PDF-1.4\n%%EOF\n".to_vec(), None)
        .await;
    let notes = gmail
        .upload_file("notes.txt", "Call back on Monday.\n", Some("text/plain"))
        .await;

    // Naming a file twice attaches it once.
    let answer = gmail
        .call(
            "send_message",
            mail(json!([first, second, notes, first.to_uppercase()])),
        )
        .await
        .unwrap();
    assert_eq!(
        answer["attachments"],
        json!([
            { "filename": "one.png", "size": PNG.len() },
            { "filename": "Café menu.pdf", "size": 15 },
            { "filename": "notes.txt", "size": 21 },
        ])
    );

    let attachments = only_request(&gmail).mail().attachments();
    assert_eq!(attachments.len(), 3);
    assert!(
        attachments[0]
            .0
            .starts_with("Content-Type: image/png; name=\"one.png\"")
    );
    assert_eq!(attachments[0].1, PNG);
    assert!(
        attachments[1].0.starts_with(
            "Content-Type: application/pdf; name*=UTF-8''Caf%C3%A9%20menu.pdf\r\nContent-Disposition: attachment; filename*=UTF-8''Caf%C3%A9%20menu.pdf"
        ),
        "{}",
        attachments[1].0
    );
    assert!(
        attachments[2]
            .0
            .starts_with("Content-Type: text/plain; name=\"notes.txt\"")
    );
    assert_eq!(attachments[2].1, b"Call back on Monday.\n");
}

#[tokio::test]
async fn replies_with_files_in_the_thread_of_the_message() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let photo = gmail.upload_file("pixel.png", PNG, None).await;

    gmail
        .call(
            "send_message",
            json!({
                "to": ["bob@example.com"],
                "subject": "Re: Déjeuner",
                "text": "Voici la photo.",
                "thread_id": "18thread",
                "in_reply_to": "<m2@mail.example.com>",
                "references": ["<m0@mail.example.com>", "<m1@mail.example.com>"],
                "attachments": photo,
            }),
        )
        .await
        .unwrap();

    let request = only_request(&gmail);
    assert!(request.is_upload());
    assert_eq!(request.path(), "messages/send");
    assert_eq!(request.metadata(), json!({ "threadId": "18thread" }));
    let sent = request.mail();
    assert_eq!(
        sent.header("In-Reply-To").as_deref(),
        Some("<m2@mail.example.com>")
    );
    assert_eq!(
        sent.header("References").as_deref(),
        Some("<m0@mail.example.com> <m1@mail.example.com> <m2@mail.example.com>")
    );
    assert_eq!(sent.texts("text/plain"), ["Voici la photo."]);
    assert_eq!(sent.attachments()[0].1, PNG);
}

#[tokio::test]
async fn drafts_with_files_and_replaces_a_draft_with_them() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let photo = gmail.upload_file("pixel.png", PNG, None).await;

    let mut reply = mail(json!([photo]));
    reply["thread_id"] = json!("18thread");
    let created = gmail.call("create_draft", reply).await.unwrap();
    assert_eq!(
        created,
        json!({
            "draft_id": "r-13",
            "id": "18new",
            "thread_id": "18thread",
            "attachments": [{ "filename": "pixel.png", "size": PNG.len() }],
        })
    );

    let mut replaced = mail(json!([photo]));
    replaced["draft_id"] = json!("r-12");
    let updated = gmail.call("update_draft", replaced).await.unwrap();
    assert_eq!(updated["draft_id"], "r-12");
    assert_eq!(updated["attachments"][0]["filename"], "pixel.png");

    let requests = gmail.fake.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, Method::POST);
    assert_eq!(
        requests[0].url.as_str(),
        "https://gmail.googleapis.com/upload/gmail/v1/users/me/drafts?uploadType=multipart"
    );
    assert_eq!(
        requests[0].metadata(),
        json!({ "message": { "threadId": "18thread" } })
    );
    assert_eq!(requests[1].method, Method::PUT);
    assert!(requests[1].is_upload());
    assert_eq!(requests[1].path(), "drafts/r-12");
    assert_eq!(requests[1].metadata(), json!({ "message": {} }));
    for request in &requests {
        assert_eq!(request.mail().attachments()[0].1, PNG);
    }
}

#[tokio::test]
async fn without_files_a_message_is_handed_over_in_raw_as_before() {
    for attachments in [None, Some(json!([])), Some(json!("")), Some(Value::Null)] {
        let gmail = Gmail::new(FakeGmail::new()).await;
        let mut arguments = mail(Value::Null);
        if let Some(attachments) = &attachments {
            arguments["attachments"] = attachments.clone();
        }
        let answer = gmail.call("send_message", arguments).await.unwrap();
        assert_eq!(
            answer,
            json!({ "sent": true, "id": "18sent", "thread_id": "18thread", "label_ids": ["SENT"] }),
            "{attachments:?}"
        );
        let request = only_request(&gmail);
        assert!(!request.is_upload());
        assert_eq!(
            request.url.as_str(),
            "https://gmail.googleapis.com/gmail/v1/users/me/messages/send"
        );
        assert_eq!(
            request.header("content-type").as_deref(),
            Some("application/json")
        );
        let json = request.json.clone().unwrap();
        assert_eq!(json.as_object().unwrap().len(), 1, "{json}");
        let sent = request.mail();
        assert!(!sent.0.contains("multipart/mixed"));
        assert_eq!(sent.texts("text/plain"), ["Here they are."]);
    }

    let gmail = Gmail::new(FakeGmail::new()).await;
    let created = gmail.call("create_draft", mail(json!([]))).await.unwrap();
    assert_eq!(
        created,
        json!({ "draft_id": "r-13", "id": "18new", "thread_id": "18thread" })
    );
    let request = only_request(&gmail);
    assert!(!request.is_upload());
    assert!(request.json.unwrap()["message"]["raw"].is_string());
}

#[tokio::test]
async fn refuses_files_that_are_not_uploaded_or_too_many() {
    let gmail = Gmail::new(FakeGmail::new()).await;

    for wrong in [
        json!(["report.pdf"]),
        json!([12]),
        json!(["../../etc/passwd"]),
    ] {
        let refusal = gmail.refusal("send_message", mail(wrong.clone())).await;
        assert!(
            refusal.contains(
                "must be a list of at most 10 upload IDs, as returned by create_upload_link"
            ),
            "{wrong}: {refusal}"
        );
    }
    let eleven: Vec<String> = (0..11).map(|_| uuid::Uuid::new_v4().to_string()).collect();
    let refusal = gmail.refusal("send_message", mail(json!(eleven))).await;
    assert!(refusal.contains("at most 10 upload IDs"), "{refusal}");

    let missing = uuid::Uuid::new_v4().to_string();
    assert_eq!(
        gmail.refusal("create_draft", mail(json!([missing]))).await,
        not_uploaded(&missing)
    );
    assert!(gmail.fake.requests().is_empty());
}

#[tokio::test]
async fn refuses_files_larger_together_than_a_message_carries() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let first = gmail
        .upload_file("one.bin", vec![0u8; 9_500_000], None)
        .await;
    let second = gmail
        .upload_file("two.bin", vec![1u8; 9_500_000], None)
        .await;

    assert_eq!(
        gmail
            .refusal("send_message", mail(json!([first, second])))
            .await,
        "These attachments take 19.0 MB together, and a message carries at most 18 MB. Attach fewer files, or send them in several messages."
    );
    assert!(gmail.fake.requests().is_empty());
}

#[tokio::test]
async fn hands_out_a_link_to_upload_one_file() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let link = gmail
        .call(
            "create_upload_link",
            json!({ "filename": "report.pdf", "content_type": "application/pdf", "expires_in_minutes": 5 }),
        )
        .await
        .unwrap();
    let upload_id = link["upload_id"].as_str().unwrap();
    assert!(mymcps_builtin::upload_store::is_builtin_upload_id(
        upload_id
    ));
    assert!(link["url"].as_str().unwrap().contains("/upload"), "{link}");
    assert_eq!(link["method"], "PUT");
    assert_eq!(link["filename"], "report.pdf");
    assert_eq!(link["content_type"], "application/pdf");
    assert_eq!(link["max_bytes"], 18_000_000);
    assert!(link["expires_at"].is_string());
    assert!(gmail.fake.requests().is_empty());
}

#[tokio::test]
async fn refuses_a_file_name_or_a_type_that_could_change_a_header() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    for (arguments, said) in [
        (json!({ "filename": "" }), "filename"),
        (json!({ "filename": "   " }), "filename"),
        (
            json!({ "filename": "a.pdf\r\nBcc: eve@example.com" }),
            "filename",
        ),
        (json!({ "filename": "a.pdf\nX: y" }), "filename"),
        (json!({ "filename": "folder/a.pdf" }), "without its folder"),
        (json!({ "filename": "..\\a.pdf" }), "without its folder"),
        (
            json!({ "filename": "a.pdf", "content_type": "text/plain\r\nBcc: eve@example.com" }),
            "media type",
        ),
        (
            json!({ "filename": "a.pdf", "content_type": "text/plain; charset=\"x\"" }),
            "media type",
        ),
        (
            json!({ "filename": "a.pdf", "expires_in_minutes": 61 }),
            "expires_in_minutes",
        ),
    ] {
        let refusal = gmail.refusal("create_upload_link", arguments.clone()).await;
        assert!(refusal.contains(said), "{arguments}: {refusal}");
    }
}

fn upload_target(
    gmail: &Gmail,
    reference: Value,
    context: Arc<BuiltinToolContext>,
) -> impl Future<Output = mymcps_builtin::BuiltinResult<BuiltinUploadTarget>> + '_ {
    provider(&gmail.definition).upload_target(reference, context)
}

#[tokio::test]
async fn takes_a_file_only_while_drafting_or_sending_is_allowed() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let id = uuid::Uuid::new_v4().to_string();
    let reference = json!({ "upload": id, "filename": "pixel.png", "content_type": "image/png" });

    let target = upload_target(&gmail, reference.clone(), gmail_context(gmail.env.clone()))
        .await
        .unwrap();
    assert_eq!(
        target,
        BuiltinUploadTarget {
            id: id.clone(),
            filename: "pixel.png".into(),
            content_type: Some("image/png".into()),
            max_bytes: 18_000_000,
        }
    );
    for scope in [COMPOSE_SCOPE, SEND_SCOPE] {
        let context = gmail_context_with(gmail.env.clone(), &[scope]);
        assert!(
            upload_target(&gmail, reference.clone(), context)
                .await
                .is_ok()
        );
    }

    let read_only = gmail_context_with(gmail.env.clone(), &[READ_SCOPE]);
    let error = upload_target(&gmail, reference, read_only)
        .await
        .unwrap_err();
    assert!(error.is_tool_error());
    assert!(error.to_string().contains("Neither drafting nor sending"));

    let forged = json!({ "upload": "../escape", "filename": "a\r\nb" });
    let error = upload_target(&gmail, forged, gmail_context(gmail.env.clone()))
        .await
        .unwrap_err();
    assert!(error.is_tool_error(), "{error}");
}
