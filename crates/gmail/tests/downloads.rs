//! Incoming attachments: links made by get_attachment_link, and the files
//! downloaded behind them.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use base64::Engine;
use base64::engine::general_purpose::{URL_SAFE, URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use mymcps_builtin::file_link::{
    BUILTIN_FILE_PURPOSE, BUILTIN_UPLOAD_PURPOSE, decode_file_reference, has_valid_signature,
};
use mymcps_builtin::{BuiltinEnv, BuiltinFile, BuiltinResult, BuiltinToolContext};
use mymcps_core::TestCore;
use mymcps_gmail::testing::{
    ATTACHMENT, FakeGmail, fixtures, gmail_context, gmail_context_with, google_failure, google_json,
};
use mymcps_gmail::{COMPOSE_SCOPE, MODIFY_SCOPE, READ_SCOPE, SEND_SCOPE};
use serde_json::{Value, json};
use support::{Gmail, provider};

/// A PNG header followed by all 256 byte values, so URL-safe base64 exercises
/// `-`, `_`, NUL bytes, and padding.
fn binary_png() -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR".to_vec();
    bytes.extend(0u8..=255u8);
    bytes
}

struct Link {
    path: String,
    reference: Value,
    signature: String,
}

fn parse_link(url: &str, mcp_id: i64) -> Link {
    let path_and_query = url
        .strip_prefix("http://localhost:3333")
        .unwrap_or_else(|| panic!("{url} is not on the instance"));
    let (path, query) = path_and_query.split_once('?').unwrap();
    let signature = query.strip_prefix("signature=").unwrap();
    assert!(!signature.contains('&'), "{query}");
    let encoded = path
        .strip_prefix(&format!("/files/{mcp_id}/"))
        .unwrap_or_else(|| panic!("{path} is not a file link of this MCP"));
    assert!(
        encoded
            .chars()
            .all(|character| character.is_ascii_alphanumeric()
                || character == '-'
                || character == '_'),
        "{encoded}"
    );
    Link {
        path: path.to_owned(),
        reference: decode_file_reference(encoded).unwrap(),
        signature: signature.to_owned(),
    }
}

fn minutes_left(expires_at: &Value) -> f64 {
    let expires_at = DateTime::parse_from_rfc3339(expires_at.as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    (expires_at - Utc::now()).num_milliseconds() as f64 / 60_000.0
}

fn download(
    gmail: &Gmail,
    reference: Value,
    context: Arc<BuiltinToolContext>,
) -> impl Future<Output = BuiltinResult<BuiltinFile>> + '_ {
    provider(&gmail.definition).download_file(reference, context)
}

#[tokio::test]
async fn hands_out_a_temporary_link_and_downloads_the_attachment() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let result = gmail
        .call(
            "get_attachment_link",
            json!({ "message_id": "18a", "part": "1" }),
        )
        .await
        .unwrap();

    assert_eq!(result["filename"], "menu.pdf");
    assert_eq!(result["content_type"], "application/pdf");
    assert_eq!(result["size"], 2048);
    let left = minutes_left(&result["expires_at"]);
    assert!(left > 14.0 && left <= 15.0, "{left}");

    let link = parse_link(result["url"].as_str().unwrap(), 1);
    assert_eq!(link.reference, json!({ "message_id": "18a", "part": "1" }));
    assert!(has_valid_signature(
        &gmail.core,
        &link.path,
        BUILTIN_FILE_PURPOSE,
        Some(&link.signature)
    ));
    assert!(!has_valid_signature(
        &gmail.core,
        &link.path,
        BUILTIN_UPLOAD_PURPOSE,
        Some(&link.signature)
    ));

    let file = download(&gmail, link.reference, gmail_context(gmail.env.clone()))
        .await
        .unwrap();
    assert_eq!(file.filename, "menu.pdf");
    assert_eq!(file.content_type, "application/pdf");
    assert_eq!(file.content.concat(), ATTACHMENT);

    let requests = gmail.fake.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].path(), "messages/18a");
    assert_eq!(requests[0].query("format"), ["full"]);
    assert_eq!(requests[1].path(), "messages/18a");
    assert_eq!(requests[2].path(), "messages/18a/attachments/ANGjdJ8");

    let hour = gmail
        .call(
            "get_attachment_link",
            json!({ "message_id": "18a", "part": "1", "expires_in_minutes": 60 }),
        )
        .await
        .unwrap();
    let left = minutes_left(&hour["expires_at"]);
    assert!(left > 59.0 && left <= 60.0, "{left}");
}

#[tokio::test]
async fn decodes_binary_pngs_across_url_safe_base64_and_rotating_attachment_ids() {
    let first_png = binary_png();
    let second_png = vec![0xff, 0xfb, 0xfe, 0x00, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a];
    // Confirm the encoded payloads actually exercise both URL-safe characters.
    let first_encoded = URL_SAFE_NO_PAD.encode(&first_png);
    let second_encoded = URL_SAFE.encode(&second_png);
    assert!(first_encoded.contains('-') && first_encoded.contains('_'));
    assert!(second_encoded.contains('-') && second_encoded.ends_with('='));

    let message_fetches = Arc::new(AtomicUsize::new(0));
    let fetches = message_fetches.clone();
    let first_len = first_png.len();
    let second_len = second_png.len();
    let first_body = first_encoded.clone();
    let second_body = second_encoded.clone();

    let gmail = Gmail::new(FakeGmail::responding(move |request| {
        if request.path() == "messages/18shots" {
            let generation = fetches.fetch_add(1, Ordering::SeqCst);
            let message = fixtures::message_of(
                "18shots",
                vec![
                    json!({
                        "partId": "0",
                        "mimeType": "multipart/alternative",
                        "parts": [fixtures::text_part("text/plain", "Two screenshots")],
                    }),
                    json!({
                        "partId": "1",
                        "mimeType": "image/png",
                        "filename": "shot-1.png",
                        "body": { "attachmentId": format!("ANGjdJ8_first_gen{generation}"), "size": first_len },
                    }),
                    json!({
                        "partId": "2",
                        "mimeType": "image/png",
                        "filename": "shot-2.png",
                        "body": { "attachmentId": format!("ANGjdJ8_second_gen{generation}="), "size": second_len },
                    }),
                ],
            );
            return Some(google_json(&message, 200));
        }
        if request
            .path()
            .starts_with("messages/18shots/attachments/ANGjdJ8_first_gen")
        {
            return Some(google_json(
                &json!({ "size": first_len, "data": first_body }),
                200,
            ));
        }
        if request
            .path()
            .starts_with("messages/18shots/attachments/ANGjdJ8_second_gen")
        {
            return Some(google_json(
                &json!({ "size": second_len, "data": second_body }),
                200,
            ));
        }
        None
    }))
    .await;

    let msg = gmail
        .call("get_message", json!({ "message_id": "18shots" }))
        .await
        .unwrap();
    assert_eq!(
        msg["attachments"],
        json!([
            { "part": "1", "filename": "shot-1.png", "content_type": "image/png", "size": first_len },
            { "part": "2", "filename": "shot-2.png", "content_type": "image/png", "size": second_len },
        ])
    );

    let link1 = gmail
        .call(
            "get_attachment_link",
            json!({ "message_id": "18shots", "part": "1" }),
        )
        .await
        .unwrap();
    let link2 = gmail
        .call(
            "get_attachment_link",
            json!({ "message_id": "18shots", "part": "2" }),
        )
        .await
        .unwrap();

    let ref1 = parse_link(link1["url"].as_str().unwrap(), 1).reference;
    let ref2 = parse_link(link2["url"].as_str().unwrap(), 1).reference;
    let file1 = download(&gmail, ref1, gmail_context(gmail.env.clone()))
        .await
        .unwrap();
    let file2 = download(&gmail, ref2, gmail_context(gmail.env.clone()))
        .await
        .unwrap();

    assert_eq!(file1.filename, "shot-1.png");
    assert_eq!(file1.content_type, "image/png");
    assert_eq!(file1.content.concat(), first_png);

    assert_eq!(file2.filename, "shot-2.png");
    assert_eq!(file2.content_type, "image/png");
    assert_eq!(file2.content.concat(), second_png);

    // Each download used the freshly fetched attachmentId from its own messages.get call.
    let paths: Vec<String> = gmail
        .fake
        .requests()
        .into_iter()
        .map(|req| req.path().to_owned())
        .collect();
    assert!(
        paths.contains(&"messages/18shots/attachments/ANGjdJ8_first_gen3".to_owned()),
        "{paths:?}"
    );
    assert!(
        paths.contains(&"messages/18shots/attachments/ANGjdJ8_second_gen4=".to_owned()),
        "{paths:?}"
    );
}

#[tokio::test]
async fn downloads_inline_data_single_part_and_empty_attachments() {
    let small = binary_png();
    let small_encoded = URL_SAFE_NO_PAD.encode(&small);
    let gmail = Gmail::new(FakeGmail::responding(move |request| match request.path() {
        "messages/18inline" => Some(google_json(
            &fixtures::message_of(
                "18inline",
                vec![
                    fixtures::text_part("text/plain", "Hello"),
                    json!({
                        "partId": "1",
                        "mimeType": "image/png",
                        "filename": "tiny.png",
                        "body": { "size": small.len(), "data": small_encoded },
                    }),
                    json!({
                        "partId": "2",
                        "mimeType": "text/plain",
                        "filename": "empty.txt",
                        "body": { "size": 0 },
                    }),
                    json!({
                        "partId": "3",
                        "mimeType": "text/plain",
                        "filename": "remote-empty.txt",
                        "body": { "attachmentId": "ANGjdJ8empty", "size": 0 },
                    }),
                ],
            ),
            200,
        )),
        "messages/18inline/attachments/ANGjdJ8empty" => {
            Some(google_json(&json!({ "size": 0 }), 200))
        }
        "messages/18single" => Some(google_json(
            &json!({
                "id": "18single",
                "threadId": "18thread",
                "payload": {
                    "partId": "",
                    "mimeType": "application/pdf",
                    "filename": "invoice.pdf",
                    "body": { "attachmentId": "ANGjdJ8single", "size": ATTACHMENT.len() },
                },
            }),
            200,
        )),
        "messages/18single/attachments/ANGjdJ8single" => Some(google_json(
            &json!({ "size": ATTACHMENT.len(), "data": URL_SAFE_NO_PAD.encode(ATTACHMENT) }),
            200,
        )),
        _ => None,
    }))
    .await;

    // Inline data attachment downloads without calling /attachments/...
    let inline = download(
        &gmail,
        json!({ "message_id": "18inline", "part": "1" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap();
    assert_eq!(inline.filename, "tiny.png");
    assert_eq!(inline.content.concat(), binary_png());
    assert_eq!(gmail.fake.requests().len(), 1);

    // Inline empty attachment.
    let empty = download(
        &gmail,
        json!({ "message_id": "18inline", "part": "2" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap();
    assert_eq!(empty.filename, "empty.txt");
    assert!(empty.content.concat().is_empty());

    // Remote empty attachment (size: 0, no data).
    let remote_empty = download(
        &gmail,
        json!({ "message_id": "18inline", "part": "3" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap();
    assert_eq!(remote_empty.filename, "remote-empty.txt");
    assert!(remote_empty.content.concat().is_empty());

    // Single-part message whose root payload is an attachment gets part "0".
    let single_msg = gmail
        .call("get_message", json!({ "message_id": "18single" }))
        .await
        .unwrap();
    assert_eq!(
        single_msg["attachments"],
        json!([{ "part": "0", "filename": "invoice.pdf", "content_type": "application/pdf", "size": ATTACHMENT.len() }])
    );
    let single = download(
        &gmail,
        json!({ "message_id": "18single", "part": "0" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap();
    assert_eq!(single.filename, "invoice.pdf");
    assert_eq!(single.content.concat(), ATTACHMENT);
}

#[tokio::test]
async fn only_links_and_downloads_actual_attachments_with_valid_arguments() {
    let gmail = Gmail::new(FakeGmail::responding(|request| {
        if request.path() == "messages/18noatt" {
            return Some(google_json(
                &fixtures::message_of("18noatt", vec![fixtures::text_part("text/plain", "Plain")]),
                200,
            ));
        }
        None
    }))
    .await;

    // Validation errors never reach Google.
    for (arguments, expected) in [
        (
            json!({ "message_id": "../drafts", "part": "1" }),
            "message_id must be an ID, as returned by list_messages",
        ),
        (
            json!({ "message_id": "18a?format=raw", "part": "1" }),
            "message_id must be an ID, as returned by list_messages",
        ),
        (
            json!({ "message_id": "18a", "part": "../1" }),
            "part must be the part of an attachment, such as 1, as returned by get_message",
        ),
        (
            json!({ "message_id": "18a", "part": "1/2" }),
            "part must be the part of an attachment, such as 1, as returned by get_message",
        ),
        (
            json!({ "message_id": "18a", "part": "1", "expires_in_minutes": 61 }),
            "expires_in_minutes must be an integer between 1 and 60",
        ),
        (
            json!({ "message_id": "18a", "part": "1", "expires_in_minutes": 0 }),
            "expires_in_minutes must be an integer between 1 and 60",
        ),
    ] {
        assert_eq!(
            gmail
                .refusal("get_attachment_link", arguments.clone())
                .await,
            expected,
            "{arguments}"
        );
    }
    assert!(gmail.fake.requests().is_empty());

    // The message body is not an attachment.
    assert_eq!(
        gmail
            .refusal(
                "get_attachment_link",
                json!({ "message_id": "18a", "part": "0" })
            )
            .await,
        "Message 18a has no attachment at part \"0\". Its attachments are at parts: 1."
    );
    assert_eq!(
        gmail
            .refusal(
                "get_attachment_link",
                json!({ "message_id": "18noatt", "part": "0" })
            )
            .await,
        "Message 18noatt has no attachments."
    );

    // download_file enforces the same checks on signed references.
    for bad_ref in [
        json!({ "message_id": "18a", "part": "0" }),
        json!({ "message_id": "../drafts", "part": "1" }),
        json!({ "message_id": "18a", "part": "../1" }),
        json!("not-an-object"),
    ] {
        let error = download(&gmail, bad_ref.clone(), gmail_context(gmail.env.clone()))
            .await
            .unwrap_err();
        assert!(error.is_tool_error(), "{bad_ref}: {error}");
    }
}

#[tokio::test]
async fn rejects_hostile_attachment_ids_returned_by_gmail() {
    for hostile in [
        "../drafts",
        "id/sub",
        "id?format=raw",
        "id#frag",
        "id%2f..",
        "id with space",
        "id\n",
        &"a".repeat(4097),
    ] {
        let id = hostile.to_owned();
        let gmail = Gmail::new(FakeGmail::responding(move |request| {
            if request.path() == "messages/18hostile" {
                let message = fixtures::message_of(
                    "18hostile",
                    vec![json!({
                        "partId": "1",
                        "mimeType": "application/pdf",
                        "filename": "menu.pdf",
                        "body": { "attachmentId": id, "size": 100 },
                    })],
                );
                return Some(google_json(&message, 200));
            }
            None
        }))
        .await;

        let error = download(
            &gmail,
            json!({ "message_id": "18hostile", "part": "1" }),
            gmail_context(gmail.env.clone()),
        )
        .await
        .unwrap_err();
        assert!(error.is_tool_error(), "{hostile:?}: {error}");
        assert_eq!(
            error.to_string(),
            "Gmail returned an ID that MyMCPs does not accept in a request",
            "{hostile:?}"
        );
        // Only messages/18hostile was requested, never /attachments/...
        assert_eq!(gmail.fake.requests().len(), 1, "{hostile:?}");
    }
}

#[tokio::test]
async fn serves_a_download_only_while_reading_is_allowed() {
    let gmail = Gmail::new(FakeGmail::new()).await;
    let reference = json!({ "message_id": "18a", "part": "1" });

    for scope in [READ_SCOPE, MODIFY_SCOPE] {
        let context = gmail_context_with(gmail.env.clone(), &[scope]);
        assert!(download(&gmail, reference.clone(), context).await.is_ok());
    }

    let before = gmail.fake.requests().len();
    for scope in [COMPOSE_SCOPE, SEND_SCOPE] {
        let context = gmail_context_with(gmail.env.clone(), &[scope]);
        let error = download(&gmail, reference.clone(), context)
            .await
            .unwrap_err();
        assert!(error.is_tool_error());
        assert_eq!(
            error.to_string(),
            "Reading mail is no longer allowed for this Gmail MCP"
        );
    }
    assert_eq!(gmail.fake.requests().len(), before);
}

#[tokio::test]
async fn refuses_oversized_or_broken_attachments_and_upstream_errors() {
    let gmail = Gmail::new(FakeGmail::responding(|request| match request.path() {
        "messages/18huge" => Some(google_json(
            &fixtures::message_of(
                "18huge",
                vec![fixtures::file_part(
                    "video.bin",
                    "application/octet-stream",
                    30_000_001,
                )],
            ),
            200,
        )),
        "messages/18lying" => Some(google_json(
            &fixtures::message_of(
                "18lying",
                vec![json!({
                    "partId": "1",
                    "mimeType": "application/octet-stream",
                    "filename": "sneaky.bin",
                    "body": { "attachmentId": "ANGjdJ8sneaky", "size": 10 },
                })],
            ),
            200,
        )),
        "messages/18lying/attachments/ANGjdJ8sneaky" => Some(google_json(
            &json!({ "size": 30_000_001, "data": "A".repeat(40_000_004) }),
            200,
        )),
        "messages/18stream" => Some(google_json(
            &fixtures::message_of(
                "18stream",
                vec![json!({
                    "partId": "1",
                    "mimeType": "application/octet-stream",
                    "filename": "oversized-stream.bin",
                    "body": { "attachmentId": "ANGjdJ8stream", "size": 10 },
                })],
            ),
            200,
        )),
        "messages/18stream/attachments/ANGjdJ8stream" => Some(google_json(
            &json!({ "size": 30_004_000, "data": "A".repeat(40_005_000) }),
            200,
        )),
        "messages/18rfc822" => Some(google_json(
            &fixtures::message_of(
                "18rfc822",
                vec![json!({
                    "partId": "1",
                    "mimeType": "message/rfc822",
                    "filename": "forwarded.eml",
                    "body": { "size": 0 },
                    "parts": [{
                        "partId": "1.0",
                        "mimeType": "application/pdf",
                        "filename": "inner.pdf",
                        "body": { "attachmentId": "ANGjdJ8inner", "size": 1024 },
                    }],
                })],
            ),
            200,
        )),
        "messages/18corrupt" => Some(google_json(
            &fixtures::message_of(
                "18corrupt",
                vec![json!({
                    "partId": "1",
                    "mimeType": "image/png",
                    "filename": "broken.png",
                    "body": { "attachmentId": "ANGjdJ8broken", "size": 10 },
                })],
            ),
            200,
        )),
        "messages/18corrupt/attachments/ANGjdJ8broken" => Some(google_json(
            &json!({ "size": 10, "data": "not valid base64!!!" }),
            200,
        )),
        "messages/18emptyobj" => Some(google_json(
            &fixtures::message_of(
                "18emptyobj",
                vec![json!({
                    "partId": "1",
                    "mimeType": "image/png",
                    "filename": "missing.png",
                    "body": { "attachmentId": "ANGjdJ8emptyobj", "size": 10 },
                })],
            ),
            200,
        )),
        "messages/18emptyobj/attachments/ANGjdJ8emptyobj" => Some(google_json(&json!({}), 200)),
        "messages/18gone" => Some(google_failure(
            404,
            "NOT_FOUND",
            "notFound",
            "Requested entity was not found.",
        )),
        "messages/18unauth" => Some(google_failure(
            401,
            "UNAUTHENTICATED",
            "authError",
            "Invalid Credentials",
        )),
        _ => None,
    }))
    .await;

    // Declared > 30 MB refused at link creation and at download.
    assert_eq!(
        gmail
            .refusal(
                "get_attachment_link",
                json!({ "message_id": "18huge", "part": "1" })
            )
            .await,
        "Attachment \"video.bin\" is larger than the 30 MB MyMCPs downloads."
    );
    let err = download(
        &gmail,
        json!({ "message_id": "18huge", "part": "1" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap_err();
    assert!(err.is_tool_error());
    assert_eq!(
        err.to_string(),
        "Attachment \"video.bin\" cannot be downloaded"
    );

    // Lying size caught by decoded byte cap and by streaming response cap.
    for (id, filename) in [
        ("18lying", "sneaky.bin"),
        ("18stream", "oversized-stream.bin"),
    ] {
        let err = download(
            &gmail,
            json!({ "message_id": id, "part": "1" }),
            gmail_context(gmail.env.clone()),
        )
        .await
        .unwrap_err();
        assert!(err.is_tool_error(), "{id}: {err}");
        assert_eq!(
            err.to_string(),
            format!("Attachment \"{filename}\" cannot be downloaded")
        );
    }

    // Container message/rfc822 with child parts but no data/attachmentId must fail
    // rather than serving a 0-byte file.
    assert_eq!(
        gmail
            .refusal(
                "get_attachment_link",
                json!({ "message_id": "18rfc822", "part": "1" })
            )
            .await,
        "Attachment \"forwarded.eml\" cannot be downloaded"
    );
    let err = download(
        &gmail,
        json!({ "message_id": "18rfc822", "part": "1" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap_err();
    assert!(err.is_tool_error());
    assert_eq!(
        err.to_string(),
        "Attachment \"forwarded.eml\" cannot be downloaded"
    );

    // Corrupt base64 and missing data caught cleanly.
    for (id, filename) in [("18corrupt", "broken.png"), ("18emptyobj", "missing.png")] {
        let err = download(
            &gmail,
            json!({ "message_id": id, "part": "1" }),
            gmail_context(gmail.env.clone()),
        )
        .await
        .unwrap_err();
        assert!(err.is_tool_error(), "{id}: {err}");
        assert_eq!(
            err.to_string(),
            format!("Attachment \"{filename}\" cannot be downloaded")
        );
    }

    // Upstream 404 and 401 surface as tool/authorization errors.
    let err = download(
        &gmail,
        json!({ "message_id": "18gone", "part": "1" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap_err();
    assert!(err.is_tool_error());
    assert!(err.to_string().contains("HTTP 404"), "{err}");

    let err = download(
        &gmail,
        json!({ "message_id": "18unauth", "part": "1" }),
        gmail_context(gmail.env.clone()),
    )
    .await
    .unwrap_err();
    assert!(err.is_authorization_error());
}

#[tokio::test]
async fn links_need_the_public_address_of_the_instance() {
    let fake = FakeGmail::new();
    let core = TestCore::with_config(|config| config.app_url = None).await;
    let env = BuiltinEnv::new(core.core.clone()).with_fetcher(fake.fetcher());
    let definition = mymcps_gmail::definition();
    let tool = provider(&definition).tool("get_attachment_link").unwrap();

    let error = tool
        .run(
            json!({ "message_id": "18a", "part": "1" })
                .as_object()
                .cloned()
                .unwrap(),
            gmail_context(env),
        )
        .await
        .unwrap_err();
    assert!(error.is_tool_error());
    assert_eq!(
        error.to_string(),
        "File links need the public address of this MyMCPs instance. An administrator must set APP_URL."
    );
    assert!(fake.requests().is_empty());
}
