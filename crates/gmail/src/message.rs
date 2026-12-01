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
use mymcps_icloud_mail::message::tidy_text;
use mymcps_vine::js;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::validators::limits;

/// Longest header to return, and longest name of a file.
const MAX_HEADER_CHARS: usize = 998;
const MAX_FILENAME_CHARS: usize = 255;
const MAX_SNIPPET_CHARS: usize = 300;
const MAX_LISTED_ATTACHMENTS: usize = 100;
const MAX_LISTED_LABELS: usize = 100;
/// HTML is several times larger than the text it renders to.
const MAX_HTML_BYTES: usize = 1_000_000;

const NOT_CONVERTED: &str =
    "This message is written in HTML that could not be converted to text, so its text is missing.";
const NOT_INLINE: &str =
    "Gmail does not return the text of this message with it, so its text is missing.";

/// What a summary of a message needs, as Gmail names the headers.
pub const SUMMARY_HEADERS: [&str; 4] = ["From", "To", "Cc", "Subject"];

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
            || !self.mime_type.to_ascii_lowercase().starts_with("text/")
            || self.header("Content-Disposition").is_some_and(|value| {
                js::trim(value)
                    .to_ascii_lowercase()
                    .starts_with("attachment")
            })
    }

    /// Every part that carries content of its own. An attached message counts
    /// as one part: its inner parts are not this message's body.
    fn leaves(&self) -> Vec<&Part> {
        if self
            .mime_type
            .to_ascii_lowercase()
            .starts_with("multipart/")
        {
            return self.parts.iter().flat_map(Part::leaves).collect();
        }
        vec![self]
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
fn decode(data: &str) -> Option<Vec<u8>> {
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
    for (header, field) in [
        ("Bcc", "bcc"),
        ("Reply-To", "reply_to"),
        ("Message-ID", "rfc822_message_id"),
        ("In-Reply-To", "in_reply_to"),
    ] {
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

fn insert_attachments(leaves: &[&Part], into: &mut Map<String, Value>) {
    let attachments: Vec<Value> = leaves
        .iter()
        .filter(|part| part.is_attachment())
        .map(|part| {
            json!({
                "filename": cut(&part.filename, MAX_FILENAME_CHARS).0,
                "content_type": cut(&part.mime_type, MAX_FILENAME_CHARS).0,
                "size": part.body.size,
            })
        })
        .collect();
    let listed = attachments.len().min(MAX_LISTED_ATTACHMENTS);
    into.insert("attachments".into(), json!(attachments[..listed]));
    if attachments.len() > listed {
        into.insert("attachments_truncated".into(), json!(true));
    }
}

/// The text of the part, and whether the converter already cut it. `Err` says
/// why there is none.
async fn part_text(
    context: &BuiltinToolContext,
    part: &Part,
    max_chars: usize,
) -> Result<(String, bool), &'static str> {
    // One at a time, whatever the MCP: a conversion takes a thread.
    static CONVERTER: LazyLock<HtmlConverter> = LazyLock::new(HtmlConverter::default);

    let Some(data) = &part.body.data else {
        return if part.body.attachment_id.is_some() {
            Err(NOT_INLINE)
        } else {
            Ok((String::new(), false))
        };
    };
    let bytes = decode(data).ok_or(NOT_INLINE)?;
    if !part.mime_type.eq_ignore_ascii_case("text/html") {
        return Ok((String::from_utf8_lossy(&bytes).into_owned(), false));
    }

    let is_cut = bytes.len() > MAX_HTML_BYTES;
    let html = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_HTML_BYTES)]).into_owned();
    let conversion = context
        .env
        .extension::<HtmlConversion>()
        .map_or_else(HtmlConversion::default, |conversion| *conversion);
    // Converted text is tidied below: keep more of it than is returned.
    let converted = CONVERTER
        .html_to_text(html, max_chars * 4, conversion)
        .await
        .ok_or(NOT_CONVERTED)?;
    Ok((converted.text, is_cut || converted.is_truncated))
}

/// A whole message: its summary, the headers a reply needs, at most
/// `max_chars` of its text, and its attachments.
pub async fn message_details(
    context: &BuiltinToolContext,
    message: &Message,
    max_chars: usize,
) -> Map<String, Value> {
    let mut details = message_summary(message);
    // The text says the same, and more.
    details.remove("snippet");
    insert_threading(message, &mut details);

    let leaves = message.payload.leaves();
    let text_part = |kind: &str| {
        leaves.iter().copied().find(|part| {
            // Some senders leave the plain text of an HTML message empty.
            part.body.size > 0 && !part.is_attachment() && part.mime_type.eq_ignore_ascii_case(kind)
        })
    };
    let body = text_part("text/plain").or_else(|| text_part("text/html"));
    let text = match body {
        Some(part) => part_text(context, part, max_chars).await,
        None => Ok((String::new(), false)),
    };
    match text {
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
