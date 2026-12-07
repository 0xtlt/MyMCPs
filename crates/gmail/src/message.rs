//! A message as Gmail returns it, and what the tools say of it: its headers,
//! its text, and its attachments, none of them longer than an agent can read.

use std::sync::LazyLock;

use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use chrono::DateTime;
use mymcps_builtin::BuiltinToolContext;
use mymcps_builtin::arguments::to_iso;
use mymcps_icloud_mail::HtmlConversion;
use mymcps_icloud_mail::html::HtmlConverter;
use mymcps_icloud_mail::message::{decode_part_text, tidy_text};
use mymcps_vine::js;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::validators::{is_part_id, limits};

/// Longest header to return, and longest name of a file.
const MAX_HEADER_CHARS: usize = 998;
const MAX_FILENAME_CHARS: usize = 255;
const MAX_SNIPPET_CHARS: usize = 300;
pub const MAX_LISTED_ATTACHMENTS: usize = 100;
const MAX_LISTED_LABELS: usize = 100;
/// HTML is several times larger than the text it renders to.
const MAX_HTML_BYTES: usize = 1_000_000;

const NOT_CONVERTED: &str =
    "This message is written in HTML that could not be converted to text, so its text is missing.";
const NOT_INLINE: &str =
    "Gmail does not return the text of this message with it, so its text is missing.";

const HEADERS_ONLY: &str = "Only the headers of this message were read: its thread is too large. Use get_message for its text and attachments.";
const TOO_LARGE: &str =
    "This message is larger than MyMCPs reads at once, so its text and attachments are missing.";

/// What a summary of a message needs, as Gmail names the headers.
pub const SUMMARY_HEADERS: [&str; 4] = ["From", "To", "Cc", "Subject"];

/// The headers a reply needs besides, and the fields they are returned in.
const REPLY_HEADERS: [(&str, &str); 4] = [
    ("Bcc", "bcc"),
    ("Reply-To", "reply_to"),
    ("Message-ID", "rfc822_message_id"),
    ("In-Reply-To", "in_reply_to"),
];

/// Every header the tools read.
pub fn all_headers() -> impl Iterator<Item = &'static str> {
    SUMMARY_HEADERS
        .into_iter()
        .chain(REPLY_HEADERS.map(|(header, _)| header))
        .chain(["References"])
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub id: String,
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub label_ids: Vec<String>,
    #[serde(default)]
    pub snippet: String,
    /// Milliseconds since 1970, as text.
    #[serde(default)]
    pub internal_date: Option<String>,
    #[serde(default)]
    pub payload: Part,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Part {
    pub part_id: String,
    pub mime_type: String,
    pub filename: String,
    pub headers: Vec<Header>,
    pub body: PartBody,
    pub parts: Vec<Part>,
}

#[derive(Debug, Deserialize)]
pub struct Header {
    pub name: String,
    #[serde(default)]
    pub value: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PartBody {
    /// Set when the content has to be asked for on its own.
    pub attachment_id: Option<String>,
    pub size: u64,
    pub data: Option<String>,
}

impl Part {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|header| header.name.eq_ignore_ascii_case(name))
            .map(|header| header.value.as_str())
    }

    fn is_attachment(&self) -> bool {
        !self.filename.is_empty()
            || (!self.mime_type.is_empty()
                && !self.mime_type.to_ascii_lowercase().starts_with("text/"))
            || self.header("Content-Disposition").is_some_and(|value| {
                js::trim(value)
                    .to_ascii_lowercase()
                    .starts_with("attachment")
            })
    }

    /// Text of the message itself, as far as the tools read it.
    fn is_body(&self) -> bool {
        !self.is_attachment()
            && ["text/plain", "text/html"]
                .iter()
                .any(|kind| self.mime_type.eq_ignore_ascii_case(kind))
    }

    /// What the part holds, when it came with the message, can be decoded,
    /// and is not blank.
    fn content(&self) -> Option<String> {
        let bytes = decode_base64url(self.body.data.as_deref()?)?;
        let text = decode_part_text(&bytes, self.header("Content-Type").unwrap_or_default());
        (!js::trim(&text).is_empty()).then_some(text)
    }

    /// The first body of this kind that has content, with that content.
    fn find_body(&self, kind: &str) -> Option<(&Part, String)> {
        if self.is_multipart() {
            return self.parts.iter().find_map(|part| part.find_body(kind));
        }
        if !self.is_body() || !self.mime_type.eq_ignore_ascii_case(kind) {
            return None;
        }
        Some((self, self.content()?))
    }

    /// The body to read. Of alternatives, the plain text unless it is missing:
    /// some senders leave it empty, and Gmail stores a large one separately.
    fn body(&self) -> Option<(&Part, String)> {
        if self.is_multipart() && !self.mime_type.eq_ignore_ascii_case("multipart/alternative") {
            return self.parts.iter().find_map(Part::body);
        }
        self.find_body("text/plain")
            .or_else(|| self.find_body("text/html"))
    }

    fn is_multipart(&self) -> bool {
        self.mime_type
            .to_ascii_lowercase()
            .starts_with("multipart/")
    }

    /// Every part that carries content of its own, paired with its part ID.
    /// An attached message counts as one part: its inner parts are not this
    /// message's body.
    fn leaves(&self) -> Vec<(String, &Part)> {
        let mut collected = Vec::new();
        self.collect_leaves(None, &mut collected);
        collected
    }

    fn collect_leaves<'a>(&'a self, fallback: Option<String>, into: &mut Vec<(String, &'a Part)>) {
        if self.is_multipart() {
            for (index, part) in self.parts.iter().enumerate() {
                let child = match &fallback {
                    Some(prefix) => format!("{prefix}.{index}"),
                    None => index.to_string(),
                };
                part.collect_leaves(Some(child), into);
            }
            return;
        }
        let part_id = if is_part_id(&self.part_id) {
            self.part_id.clone()
        } else {
            fallback.unwrap_or_else(|| "0".to_owned())
        };
        into.push((part_id, self));
    }
}

/// `text`, cut to `max` characters, and whether it was longer.
fn cut(text: &str, max: usize) -> (&str, bool) {
    match text.char_indices().nth(max) {
        Some((end, _)) => (&text[..end], true),
        None => (text, false),
    }
}

/// `text` as `field`, with `<field>_truncated` when it was cut.
fn insert_cut(into: &mut Map<String, Value>, field: &str, text: &str, max: usize) {
    let (kept, is_cut) = cut(text, max);
    into.insert(field.to_owned(), json!(kept));
    if is_cut {
        into.insert(format!("{field}_truncated"), json!(true));
    }
}

/// The base64url of Gmail, with or without its padding.
pub fn decode_base64url(data: &str) -> Option<Vec<u8>> {
    static BASE64URL: LazyLock<GeneralPurpose> = LazyLock::new(|| {
        GeneralPurpose::new(
            &alphabet::URL_SAFE,
            GeneralPurposeConfig::new()
                .with_decode_padding_mode(DecodePaddingMode::Indifferent)
                .with_decode_allow_trailing_bits(true),
        )
    });
    BASE64URL.decode(data).ok()
}

/// Gmail escapes a snippet for HTML.
fn plain_snippet(snippet: &str) -> String {
    snippet
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// `snippet` as an agent reads it.
pub fn snippet(text: &str) -> String {
    cut(&plain_snippet(text), MAX_SNIPPET_CHARS).0.to_owned()
}

/// One line about a message, for a list of them.
pub fn message_summary(message: &Message) -> Map<String, Value> {
    let mut summary = Map::new();
    summary.insert("id".into(), json!(message.id));
    summary.insert("thread_id".into(), json!(message.thread_id));
    if let Some(date) = message
        .internal_date
        .as_deref()
        .and_then(|date| date.parse().ok())
        .and_then(DateTime::from_timestamp_millis)
    {
        summary.insert("date".into(), json!(to_iso(date)));
    }
    for name in SUMMARY_HEADERS {
        if let Some(value) = message.payload.header(name) {
            insert_cut(
                &mut summary,
                &name.to_ascii_lowercase(),
                value,
                MAX_HEADER_CHARS,
            );
        }
    }
    if !message.snippet.is_empty() {
        summary.insert("snippet".into(), json!(snippet(&message.snippet)));
    }
    let labels: Vec<&String> = message.label_ids.iter().take(MAX_LISTED_LABELS).collect();
    summary.insert("label_ids".into(), json!(labels));
    if message.label_ids.len() > MAX_LISTED_LABELS {
        summary.insert("label_ids_truncated".into(), json!(true));
    }
    summary
}

/// The headers a reply needs, which a list of messages leaves out.
fn insert_threading(message: &Message, into: &mut Map<String, Value>) {
    let payload = &message.payload;
    for (header, field) in REPLY_HEADERS {
        if let Some(value) = payload.header(header) {
            insert_cut(into, field, js::trim(value), MAX_HEADER_CHARS);
        }
    }
    let references: Vec<&str> = payload
        .header("References")
        .unwrap_or_default()
        .split_whitespace()
        .filter(|id| id.len() <= MAX_HEADER_CHARS)
        .collect();
    // The last ones are the closest, and one place is left for the message itself.
    let start = references.len().saturating_sub(limits::REFERENCES - 1);
    if !references.is_empty() {
        into.insert("references".into(), json!(references[start..]));
    }
}

/// An attachment of a message, as `get_message` lists it and
/// `get_attachment_link` resolves it.
#[derive(Debug, Clone)]
pub struct Attachment<'a> {
    pub part: String,
    pub filename: String,
    pub content_type: String,
    pub size: u64,
    pub has_parts: bool,
    pub body: &'a PartBody,
}

impl Attachment<'_> {
    pub fn is_downloadable(&self) -> bool {
        let has_remote = self
            .body
            .attachment_id
            .as_deref()
            .is_some_and(|id| !id.is_empty());
        has_remote || self.body.data.is_some() || (self.body.size == 0 && !self.has_parts)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "part": self.part,
            "filename": self.filename,
            "content_type": self.content_type,
            "size": self.size,
        })
    }
}

/// Every attachment of `message`, in order.
pub fn attachments_of(message: &Message) -> Vec<Attachment<'_>> {
    attachments_from_leaves(&message.payload.leaves())
}

fn attachments_from_leaves<'a>(leaves: &[(String, &'a Part)]) -> Vec<Attachment<'a>> {
    leaves
        .iter()
        .filter(|(_, part)| part.is_attachment())
        .map(|(part_id, part)| {
            let filename = if part.filename.trim().is_empty() {
                "untitled"
            } else {
                cut(&part.filename, MAX_FILENAME_CHARS).0
            };
            let content_type = if part.mime_type.trim().is_empty() {
                "application/octet-stream"
            } else {
                cut(&part.mime_type, MAX_FILENAME_CHARS).0
            };
            Attachment {
                part: part_id.clone(),
                filename: filename.to_owned(),
                content_type: content_type.to_owned(),
                size: part.body.size,
                has_parts: !part.parts.is_empty(),
                body: &part.body,
            }
        })
        .collect()
}

fn insert_attachments(leaves: &[(String, &Part)], into: &mut Map<String, Value>) {
    let attachments = attachments_from_leaves(leaves);
    let listed: Vec<Value> = attachments
        .iter()
        .take(MAX_LISTED_ATTACHMENTS)
        .map(Attachment::to_json)
        .collect();
    into.insert("attachments".into(), json!(listed));
    if attachments.len() > listed.len() {
        into.insert("attachments_truncated".into(), json!(true));
    }
}

/// The text of a message, and whether the converter already cut it. `Err` says
/// why there is none.
async fn body_text(
    context: &BuiltinToolContext,
    message: &Message,
    leaves: &[(String, &Part)],
    max_chars: usize,
) -> Result<(String, bool), &'static str> {
    // One at a time, whatever the MCP: a conversion takes a thread.
    static CONVERTER: LazyLock<HtmlConverter> = LazyLock::new(HtmlConverter::default);

    let Some((part, mut text)) = message.payload.body() else {
        // Blank text is no text. Text that is stored separately, or that
        // cannot be decoded, is missing.
        let is_missing = leaves.iter().any(|(_, part)| {
            part.is_body()
                && match part.body.data.as_deref().unwrap_or_default() {
                    "" => part.body.attachment_id.is_some(),
                    data => decode_base64url(data).is_none(),
                }
        });
        return if is_missing {
            Err(NOT_INLINE)
        } else {
            Ok((String::new(), false))
        };
    };
    if !part.mime_type.eq_ignore_ascii_case("text/html") {
        return Ok((text, false));
    }

    let is_cut = text.len() > MAX_HTML_BYTES;
    text.truncate(text.floor_char_boundary(MAX_HTML_BYTES));
    let conversion = context
        .env
        .extension::<HtmlConversion>()
        .map_or_else(HtmlConversion::default, |conversion| *conversion);
    // Converted text is tidied below: keep more of it than is returned.
    let converted = CONVERTER
        .html_to_text(text, max_chars * 4, conversion)
        .await
        .ok_or(NOT_CONVERTED)?;
    Ok((converted.text, is_cut || converted.is_truncated))
}

/// A summary with the headers a reply needs.
fn message_headers(message: &Message) -> Map<String, Value> {
    let mut headers = message_summary(message);
    // The text says the same, and more.
    headers.remove("snippet");
    insert_threading(message, &mut headers);
    headers
}

/// A whole message: its summary, the headers a reply needs, at most
/// `max_chars` of its text, and its attachments. Nothing is decoded for no
/// characters at all.
pub async fn message_details(
    context: &BuiltinToolContext,
    message: &Message,
    max_chars: usize,
) -> Map<String, Value> {
    let mut details = message_headers(message);
    let leaves = message.payload.leaves();
    if max_chars == 0 {
        details.insert("text".into(), json!(""));
        if leaves
            .iter()
            .any(|(_, part)| part.is_body() && part.body.size > 0)
        {
            details.insert("text_truncated".into(), json!(true));
        }
        insert_attachments(&leaves, &mut details);
        return details;
    }
    match body_text(context, message, &leaves, max_chars).await {
        Ok((text, was_cut)) => {
            let text = tidy_text(&text);
            let (kept, is_cut) = cut(&text, max_chars);
            details.insert("text".into(), json!(kept));
            if is_cut || was_cut {
                details.insert("text_truncated".into(), json!(true));
            }
        }
        Err(warning) => {
            details.insert("text".into(), json!(""));
            details.insert("warning".into(), json!(warning));
        }
    }
    insert_attachments(&leaves, &mut details);
    details
}

/// A message of which only the headers are known, because it is too large
/// itself or because its thread is.
pub fn message_without_content(message: &Message, is_too_large: bool) -> Map<String, Value> {
    let mut details = message_headers(message);
    details.insert("text".into(), json!(""));
    details.insert("text_truncated".into(), json!(true));
    let warning = if is_too_large {
        TOO_LARGE
    } else {
        HEADERS_ONLY
    };
    details.insert("warning".into(), json!(warning));
    details
}
