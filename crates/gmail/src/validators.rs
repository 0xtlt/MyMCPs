//! Vine schemas for the built-in Gmail MCP: the arguments of its tools, then
//! what Google answers when it refuses. A schema lists the arguments in the
//! order they are checked: of several wrong ones, the agent is told about the
//! first.

use std::sync::LazyLock;

use mymcps_builtin::arguments::{
    TOOL_VINE, VineArgument, argument, blank_as_missing, boolean, choice, integer, line,
    list_length, media_type, pattern, text, uploaded_file_name,
};
use mymcps_builtin::upload_store::is_builtin_upload_id;
use mymcps_icloud_mail::message::is_address;
use mymcps_vine as vine;
use serde::Deserialize;
use serde_json::{Value, json};
use vine::js::JsRegex;
use vine::{Rule, Schema, Validator, VineArray};

/// The bounds the tools advertise, and the schemas below enforce.
pub mod limits {
    pub const PAGE_SIZE: i64 = 50;
    pub const QUERY_LENGTH: usize = 1000;
    pub const PAGE_TOKEN_LENGTH: usize = 512;
    pub const TEXT_CHARS: usize = 100_000;
    /// Longest text of one message of a thread.
    pub const THREAD_MESSAGE_CHARS: i64 = 20_000;
    pub const THREAD_MESSAGES: i64 = 50;
    pub const MIN_CHARS: i64 = 500;
    pub const RECIPIENTS: usize = 50;
    pub const SUBJECT_LENGTH: usize = 255;
    pub const HTML_CHARS: usize = 200_000;
    pub const REFERENCES: usize = 50;
    pub const FILTER_LABELS: usize = 10;
    /// Google takes at most 100 labels in one change.
    pub const CHANGED_LABELS: usize = 100;
    pub const LABEL_NAME_LENGTH: usize = 225;
    pub const LINK_MINUTES: i64 = 60;
    pub const ATTACHMENTS: usize = 10;
    /// Gmail sends messages of up to 25 MB, counted as they travel. Files
    /// take a third more in base64, so 18 MB of them leave room for the text.
    pub const ATTACHMENT_BYTES: u64 = 18_000_000;
    /// Gmail delivers messages of up to 25 MB; 30 MB covers every attachment
    /// it carries, matching iCloud Mail.
    pub const DOWNLOAD_BYTES: u64 = 30_000_000;
    pub const FILENAME_LENGTH: usize = 255;
}

pub const LABEL_LIST_VISIBILITIES: [&str; 3] = ["labelShow", "labelShowIfUnread", "labelHide"];
pub const MESSAGE_LIST_VISIBILITIES: [&str; 2] = ["show", "hide"];

/// What Gmail names a message, a thread, a draft, or a label. It ends up in a
/// request path.
const ID_PATTERN: &str = r"^[A-Za-z0-9_-]{1,128}$";
/// What Gmail names a MIME part within a message (`0`, `1`, `0.1`, ...).
const PART_PATTERN: &str = r"^\d{1,3}(\.\d{1,3}){0,9}$";
/// What Gmail names an attachment body fetched separately: base64url.
const ATTACHMENT_ID_PATTERN: &str = r"^[A-Za-z0-9_-]{1,2048}={0,2}$";

/// Whether `id` may be part of a request path, wherever it comes from.
pub fn is_id(id: &str) -> bool {
    static ID: LazyLock<JsRegex> =
        LazyLock::new(|| vine::js::regex(ID_PATTERN, "").expect("static regex"));
    ID.test(id)
}

/// Whether `part` names a MIME part within a message.
pub fn is_part_id(part: &str) -> bool {
    static PART: LazyLock<JsRegex> =
        LazyLock::new(|| vine::js::regex(PART_PATTERN, "").expect("static regex"));
    PART.test(part)
}

/// Whether `id` may be used as a Gmail attachment ID in a request path.
pub fn is_attachment_id(id: &str) -> bool {
    static ATTACHMENT_ID: LazyLock<JsRegex> =
        LazyLock::new(|| vine::js::regex(ATTACHMENT_ID_PATTERN, "").expect("static regex"));
    ATTACHMENT_ID.test(id)
}

fn id(tool: &str) -> VineArgument {
    pattern(ID_PATTERN, &format!("an ID, as returned by {tool}"))
}

fn part() -> VineArgument {
    pattern(
        PART_PATTERN,
        "the part of an attachment, such as 1, as returned by get_message",
    )
}

fn message_id() -> VineArgument {
    id("list_messages")
}

fn thread_id() -> VineArgument {
    id("list_threads")
}

fn draft_id() -> VineArgument {
    id("list_drafts")
}

fn label_id() -> VineArgument {
    pattern(
        ID_PATTERN,
        "a label ID such as INBOX or Label_12, as returned by list_labels",
    )
}

/// A single item is a list of one.
fn as_list(value: Option<Value>, _: &vine::ParseContext<'_>) -> Option<Value> {
    match value? {
        Value::Null => None,
        Value::String(text) if text.is_empty() => None,
        Value::Array(items) => Some(Value::Array(items)),
        single => Some(Value::Array(vec![single])),
    }
}

fn label_ids(max: usize) -> VineArray {
    vine::array(label_id()).parse(as_list).use_rule(list_length(
        ..=max,
        &format!(
            "{{{{ field }}}} must be a list of at most {max} label IDs, as returned by list_labels"
        ),
    ))
}

fn addresses_sentence() -> String {
    format!(
        "{{{{ field }}}} must be a list of at most {} email addresses such as name@example.com, without display names",
        limits::RECIPIENTS
    )
}

/// Addresses end up in mail headers: ASCII, and nothing a parser could read as
/// a second recipient or as the end of the header.
fn address_rule() -> Rule {
    let sentence = addresses_sentence();
    vine::rule(move |value, field| {
        let accepted = value.as_str().is_some_and(|written| {
            written.bytes().all(|byte| byte.is_ascii_graphic()) && is_address(written)
        });
        if !accepted {
            field.report(&sentence, "address");
        }
    })
    .json_schema(|schema| {
        schema.insert("type".to_owned(), json!("string"));
    })
}

/// One address of a list. What is not text is refused like a wrong address.
fn address() -> VineArgument {
    argument(address_rule()).parse(|value, _| match value {
        Some(Value::String(written)) => Some(Value::String(vine::js::trim(&written).to_owned())),
        _ => Some(Value::String(String::new())),
    })
}

fn addresses() -> VineArray {
    vine::array(address())
        .parse(as_list)
        .use_rule(list_length(..=limits::RECIPIENTS, &addresses_sentence()))
}

/// The Message-ID header of a mail: printable ASCII in angle brackets, which
/// agents may leave out.
fn header_message_id() -> VineArgument {
    pattern(
        r"^(<[!-;=?-~]{1,500}>|[!-;=?-~]{1,500})$",
        "a Message-ID such as <abc@mail.example.com>, as get_message returns it in rfc822_message_id",
    )
}

/// The message IDs of a `References` header, also as the header writes them.
fn references() -> VineArray {
    let max = limits::REFERENCES;
    vine::array(header_message_id())
        .parse(|value, context| match value {
            Some(Value::String(written)) => {
                let ids: Vec<&str> = written.split_whitespace().collect();
                (!ids.is_empty()).then(|| json!(ids))
            }
            value => as_list(value, context),
        })
        .use_rule(list_length(
            ..=max,
            &format!("{{{{ field }}}} must be a list of at most {max} Message-IDs, as returned by get_message"),
        ))
}

fn attachments_sentence() -> String {
    format!(
        "{{{{ field }}}} must be a list of at most {} upload IDs, as returned by create_upload_link",
        limits::ATTACHMENTS
    )
}

fn upload_id_rule() -> Rule {
    let sentence = attachments_sentence();
    vine::rule(move |value, field| {
        if !value.as_str().is_some_and(is_builtin_upload_id) {
            field.report(&sentence, "uploadId");
        }
    })
    .json_schema(|schema| {
        schema.insert("type".to_owned(), json!("string"));
    })
}

/// One uploaded file. What is not text is refused like a wrong ID.
fn upload_id() -> VineArgument {
    argument(upload_id_rule()).parse(|value, _| match value {
        Some(Value::String(written)) => {
            Some(Value::String(vine::js::trim(&written).to_lowercase()))
        }
        _ => Some(Value::String(String::new())),
    })
}

/// The files to attach. A single ID is a list of one.
fn attachments() -> VineArray {
    vine::array(upload_id())
        .parse(as_list)
        .use_rule(list_length(..=limits::ATTACHMENTS, &attachments_sentence()))
}

/// What the recipient sees the file as. It never names a file on the instance.
fn file_name() -> VineArgument {
    uploaded_file_name(limits::FILENAME_LENGTH)
}

fn query() -> VineArgument {
    line(limits::QUERY_LENGTH)
}

/// What every list of mail takes.
fn page() -> Vec<(String, Schema)> {
    vine::properties! {
        "max_results" => integer(1..=limits::PAGE_SIZE).optional(),
        "page_token" => line(limits::PAGE_TOKEN_LENGTH).optional(),
    }
}

pub static SEARCH_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "query" => query().optional(),
        "label_ids" => label_ids(limits::FILTER_LABELS).optional(),
        "include_spam_trash" => boolean().optional(),
        ..page(),
    })
});

pub static LIST_DRAFTS_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "query" => query().optional(),
        ..page(),
    })
});

fn max_chars() -> VineArgument {
    integer(limits::MIN_CHARS..=limits::TEXT_CHARS as i64)
}

pub static GET_MESSAGE_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "message_id" => message_id(),
        "max_chars" => max_chars().optional(),
    })
});

pub static GET_ATTACHMENT_LINK_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "message_id" => message_id(),
        "part" => part(),
        "expires_in_minutes" => integer(1..=limits::LINK_MINUTES).optional(),
    })
});

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct GetAttachmentLink {
    pub message_id: String,
    pub part: String,
    pub expires_in_minutes: Option<u64>,
}

/// What get_attachment_link puts in a link, and gets back when the link is opened.
pub static ATTACHMENT_REFERENCE_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "message_id" => message_id(),
        "part" => part(),
    })
});

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AttachmentReference {
    pub message_id: String,
    pub part: String,
}

pub static GET_THREAD_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "thread_id" => thread_id(),
        "max_messages" => integer(1..=limits::THREAD_MESSAGES).optional(),
        "max_chars" => integer(limits::MIN_CHARS..=limits::THREAD_MESSAGE_CHARS).optional(),
    })
});

pub static GET_DRAFT_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "draft_id" => draft_id(),
        "max_chars" => max_chars().optional(),
    })
});

fn composition() -> Vec<(String, Schema)> {
    vine::properties! {
        "to" => addresses().optional(),
        "cc" => addresses().optional(),
        "bcc" => addresses().optional(),
        "subject" => line(limits::SUBJECT_LENGTH),
        "text" => text(limits::TEXT_CHARS).parse(blank_as_missing),
        "html" => text(limits::HTML_CHARS).parse(blank_as_missing).optional(),
        "thread_id" => thread_id().optional(),
        "in_reply_to" => header_message_id().optional(),
        "references" => references().optional(),
        "attachments" => attachments().optional(),
    }
}

/// A message to draft or to send.
pub static COMPOSITION_VALIDATOR: LazyLock<Validator> =
    LazyLock::new(|| TOOL_VINE.create(vine::object! { ..composition() }));

pub static UPDATE_DRAFT_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "draft_id" => draft_id(),
        ..composition(),
    })
});

pub static CREATE_UPLOAD_LINK_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "filename" => file_name(),
        "content_type" => media_type().optional(),
        "expires_in_minutes" => integer(1..=limits::LINK_MINUTES).optional(),
    })
});

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CreateUploadLink {
    pub filename: String,
    pub content_type: Option<String>,
    pub expires_in_minutes: Option<u64>,
}

/// What create_upload_link puts in a link, and gets back when a file is sent to it.
pub static UPLOAD_REFERENCE_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "upload" => upload_id(),
        "filename" => file_name(),
        "content_type" => media_type().optional(),
    })
});

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UploadReference {
    pub upload: String,
    pub filename: String,
    pub content_type: Option<String>,
}

/// One draft, to delete or to send.
pub static DRAFT_VALIDATOR: LazyLock<Validator> =
    LazyLock::new(|| TOOL_VINE.create(vine::object! { "draft_id" => draft_id() }));

/// One message, to move to the Trash or out of it.
pub static MESSAGE_VALIDATOR: LazyLock<Validator> =
    LazyLock::new(|| TOOL_VINE.create(vine::object! { "message_id" => message_id() }));

fn label_changes() -> Vec<(String, Schema)> {
    vine::properties! {
        "add_label_ids" => label_ids(limits::CHANGED_LABELS).optional(),
        "remove_label_ids" => label_ids(limits::CHANGED_LABELS).optional(),
    }
}

pub static MODIFY_MESSAGE_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "message_id" => message_id(),
        ..label_changes(),
    })
});

pub static MODIFY_THREAD_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "thread_id" => thread_id(),
        ..label_changes(),
    })
});

pub static CREATE_LABEL_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    TOOL_VINE.create(vine::object! {
        "name" => line(limits::LABEL_NAME_LENGTH),
        "label_list_visibility" => choice(LABEL_LIST_VISIBILITIES).optional(),
        "message_list_visibility" => choice(MESSAGE_LIST_VISIBILITIES).optional(),
    })
});

pub static DELETE_LABEL_VALIDATOR: LazyLock<Validator> =
    LazyLock::new(|| TOOL_VINE.create(vine::object! { "label_id" => label_id() }));

/// The body of a response Google sent with an error status. `errors` carries
/// the old reasons, such as `accessNotConfigured`, and `details` the new ones,
/// such as `SERVICE_DISABLED`. Its
/// `message` is left out: it can repeat what the request held.
pub static FAILURE_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    vine::global().create(vine::object! {
        "error" => vine::object! {
            "status" => vine::string().optional(),
            "errors" => vine::array(vine::object! {
                "reason" => vine::string().optional(),
            })
            .optional(),
            "details" => vine::array(vine::object! {
                "reason" => vine::string().optional(),
            })
            .optional(),
        },
    })
});
