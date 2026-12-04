//! A message as it is handed to Gmail: RFC 5322 headers and a MIME body, in
//! base64url. Gmail adds the sender, the date, and the Message-ID itself.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use mymcps_icloud_mail::mime::detect_media_type;

/// No line of base64 holds an underscore, so no part can contain it.
const BOUNDARY: &str = "=_mymcps_alternative";
/// Around the text and the files, when there are files.
const MIXED_BOUNDARY: &str = "=_mymcps_mixed";
const BASE64_LINE: usize = 76;
/// Bytes of a subject in one encoded word. With `Subject: ` before the first
/// and the 12 characters around each, a line keeps below the 76 allowed.
const ENCODED_WORD_BYTES: usize = 39;
/// Characters of a parameter value on one line, such as a file name.
const PARAMETER_LINE: usize = 60;

/// A file to attach, as it was uploaded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attachment {
    /// What the recipient sees the file as.
    pub filename: String,
    /// Left out, or not a media type, the type follows from the extension of
    /// the file name.
    pub content_type: Option<String>,
    pub content: Vec<u8>,
}

/// A message to draft or to send, once its arguments passed the validator:
/// addresses and message IDs are ASCII, and no header holds a line break.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mail {
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub html: Option<String>,
    /// The Message-ID of the message this one answers, in angle brackets or not.
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub attachments: Vec<Attachment>,
}

fn in_angle_brackets(id: &str) -> String {
    format!("<{}>", id.trim_start_matches('<').trim_end_matches('>'))
}

/// RFC 2047 encoded words, for a subject plain ASCII cannot carry, or that
/// would be taken for encoded words itself. One word to a line.
fn unstructured(value: &str) -> Vec<String> {
    if value.is_ascii() && !value.contains("=?") {
        return vec![value.to_owned()];
    }
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    for character in value.chars() {
        if word.len() + character.len_utf8() > ENCODED_WORD_BYTES {
            words.push(std::mem::take(&mut word));
        }
        word.push(character);
    }
    words.push(word);
    words
        .iter()
        .map(|word| format!("=?UTF-8?B?{}?=", STANDARD.encode(word)))
        .collect()
}

/// The one place a header is written. The validators already refuse line
/// breaks; a value that still holds one never starts a header of its own.
fn push_header(message: &mut String, name: &str, lines: &[String]) {
    message.push_str(name);
    message.push(':');
    for (index, line) in lines.iter().enumerate() {
        message.push_str(if index > 0 { "\r\n " } else { " " });
        message.extend(line.chars().filter(|character| !character.is_control()));
    }
    message.push_str("\r\n");
}

/// Addresses one to a line, so that no line is too long.
fn push_addresses(message: &mut String, name: &str, addresses: &[String]) {
    if addresses.is_empty() {
        return;
    }
    let last = addresses.len() - 1;
    let lines: Vec<String> = addresses
        .iter()
        .enumerate()
        .map(|(index, address)| format!("{address}{}", if index < last { "," } else { "" }))
        .collect();
    push_header(message, name, &lines);
}

/// `content` in base64, in lines of 76 characters, each ended by a line break.
fn push_base64(message: &mut String, content: &[u8]) {
    for chunk in content.chunks(BASE64_LINE / 4 * 3) {
        STANDARD.encode_string(chunk, message);
        message.push_str("\r\n");
    }
}

/// A text part: its headers, then its text with the line endings of mail, in base64.
fn push_text_part(message: &mut String, subtype: &str, text: &str) {
    message.push_str(&format!(
        "Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    ));
    let text = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n");
    push_base64(message, text.as_bytes());
}

/// What a header may name as a media type: `type/subtype`, of the
/// characters create_upload_link accepts.
fn is_media_type(value: &str) -> bool {
    let is_token = |token: &str| {
        (1..=100).contains(&token.len())
            && token.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'+' | b'-')
            })
    };
    value
        .split_once('/')
        .is_some_and(|(kind, subtype)| is_token(kind) && is_token(subtype))
}

/// The type a file is attached as. A message or a multipart would be read as
/// part of the structure of the mail, and neither may be in base64: such a
/// file is attached as bytes.
fn media_type_of(attachment: &Attachment, filename: &str) -> String {
    let media_type = attachment
        .content_type
        .as_deref()
        .filter(|media_type| is_media_type(media_type))
        .unwrap_or_else(|| detect_media_type(filename))
        .to_ascii_lowercase();
    if media_type.starts_with("message/") || media_type.starts_with("multipart/") {
        return "application/octet-stream".to_owned();
    }
    media_type
}

/// Characters an RFC 2231 value keeps as they are.
fn is_attribute_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&byte)
}

/// `; name="value"` on a line of its own. A value that is not short
/// printable ASCII is written as RFC 2231 says, percent-encoded in UTF-8,
/// in sections that each fit on a line. Either way, nothing of it can end
/// the header or the quotes.
fn push_parameter(header: &mut String, name: &str, value: &str) {
    let value: String = value
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let is_plain = value.len() <= PARAMETER_LINE
        && value
            .bytes()
            .all(|byte| (b' '..=b'~').contains(&byte) && byte != b'"' && byte != b'\\');
    if is_plain {
        header.push_str(&format!(";\r\n {name}=\"{value}\""));
        return;
    }

    let mut sections: Vec<String> = vec!["UTF-8''".to_owned()];
    for byte in value.bytes() {
        let encoded = if is_attribute_char(byte) {
            (byte as char).to_string()
        } else {
            format!("%{byte:02X}")
        };
        if sections
            .last()
            .is_some_and(|section| section.len() + encoded.len() > PARAMETER_LINE)
        {
            sections.push(String::new());
        }
        if let Some(section) = sections.last_mut() {
            section.push_str(&encoded);
        }
    }
    if let [only] = sections.as_slice() {
        header.push_str(&format!(";\r\n {name}*={only}"));
        return;
    }
    for (index, section) in sections.iter().enumerate() {
        header.push_str(&format!(";\r\n {name}*{index}*={section}"));
    }
}

/// One file, in base64, offered as an attachment. `index` counts the files.
fn push_attachment(message: &mut String, attachment: &Attachment, index: usize) {
    let named: String = attachment
        .filename
        .chars()
        .filter(|character| !character.is_control())
        .collect();
    let filename = if named.trim().is_empty() {
        format!("attachment-{}.bin", index + 1)
    } else {
        named
    };

    let mut content_type = format!("Content-Type: {}", media_type_of(attachment, &filename));
    push_parameter(&mut content_type, "name", &filename);
    let mut disposition = "Content-Disposition: attachment".to_owned();
    push_parameter(&mut disposition, "filename", &filename);

    message.push_str(&content_type);
    message.push_str("\r\n");
    message.push_str(&disposition);
    message.push_str("\r\nContent-Transfer-Encoding: base64\r\n\r\n");
    push_base64(message, &attachment.content);
}

impl Mail {
    /// The message as it travels.
    pub fn build(&self) -> String {
        let mut message = String::new();
        push_addresses(&mut message, "To", &self.to);
        push_addresses(&mut message, "Cc", &self.cc);
        // Gmail delivers to these and leaves the header out of what it sends.
        push_addresses(&mut message, "Bcc", &self.bcc);
        push_header(&mut message, "Subject", &unstructured(&self.subject));

        let mut references: Vec<String> = Vec::new();
        for id in self.references.iter().chain(&self.in_reply_to) {
            let id = in_angle_brackets(id);
            if !references.contains(&id) {
                references.push(id);
            }
        }
        if let Some(id) = &self.in_reply_to {
            push_header(&mut message, "In-Reply-To", &[in_angle_brackets(id)]);
        }
        if !references.is_empty() {
            push_header(&mut message, "References", &references);
        }

        message.push_str("MIME-Version: 1.0\r\n");
        if self.attachments.is_empty() {
            self.push_body(&mut message);
            return message;
        }
        message.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=\"{MIXED_BOUNDARY}\"\r\n\r\n"
        ));
        message.push_str(&format!("--{MIXED_BOUNDARY}\r\n"));
        self.push_body(&mut message);
        for (index, attachment) in self.attachments.iter().enumerate() {
            message.push_str(&format!("--{MIXED_BOUNDARY}\r\n"));
            push_attachment(&mut message, attachment, index);
        }
        message.push_str(&format!("--{MIXED_BOUNDARY}--\r\n"));
        message
    }

    /// The text, and its HTML as an alternative when there is one.
    fn push_body(&self, message: &mut String) {
        let Some(html) = &self.html else {
            push_text_part(message, "plain", &self.text);
            return;
        };
        message.push_str(&format!(
            "Content-Type: multipart/alternative; boundary=\"{BOUNDARY}\"\r\n\r\n"
        ));
        for (subtype, text) in [("plain", &self.text), ("html", html)] {
            message.push_str(&format!("--{BOUNDARY}\r\n"));
            push_text_part(message, subtype, text);
        }
        message.push_str(&format!("--{BOUNDARY}--\r\n"));
    }

    /// What Gmail takes as the `raw` of a message.
    pub fn raw(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.build())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail() -> Mail {
        Mail {
            to: vec!["ada@example.com".into(), "bob@example.com".into()],
            subject: "Hello".into(),
            text: "One\nTwo".into(),
            ..Mail::default()
        }
    }

    #[test]
    fn builds_a_plain_text_message() {
        assert_eq!(
            mail().build(),
            "To: ada@example.com,\r\n bob@example.com\r\nSubject: Hello\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\nT25lDQpUd28=\r\n"
        );
    }

    #[test]
    fn offers_html_as_an_alternative() {
        let built = Mail {
            html: Some("<p>One</p>".into()),
            ..mail()
        }
        .build();
        let (headers, body) = built.split_once("\r\n\r\n").unwrap();
        assert!(
            headers.ends_with(
                "Content-Type: multipart/alternative; boundary=\"=_mymcps_alternative\""
            )
        );
        assert_eq!(body.matches("--=_mymcps_alternative\r\n").count(), 2);
        assert!(body.ends_with("\r\n--=_mymcps_alternative--\r\n"));
        assert!(body.contains("Content-Type: text/html; charset=utf-8"));
        assert!(body.contains(&STANDARD.encode("<p>One</p>")));
    }

    #[test]
    fn encodes_a_subject_in_words_that_split_no_character() {
        let subject = "Réunion déplacée à demain 🎉 ".repeat(8);
        let built = Mail {
            subject: subject.clone(),
            ..mail()
        }
        .build();
        let start = built.find("Subject: ").unwrap();
        let header = &built[start..built.find("\r\nMIME").unwrap()];
        assert!(header.lines().count() > 1);
        assert!(header.lines().all(|line| line.len() <= 76), "{header}");
        let decoded: String = header["Subject: ".len()..]
            .split("\r\n ")
            .map(|word| {
                let data = word
                    .strip_prefix("=?UTF-8?B?")
                    .and_then(|word| word.strip_suffix("?="))
                    .unwrap();
                String::from_utf8(STANDARD.decode(data).unwrap()).unwrap()
            })
            .collect();
        assert_eq!(decoded, subject);
        // A subject that reads as an encoded word is sent as written.
        assert_eq!(unstructured("=?x?="), ["=?UTF-8?B?PT94Pz0=?="]);
    }

    #[test]
    fn keeps_the_thread_of_a_reply() {
        let built = Mail {
            in_reply_to: Some("b@example.com".into()),
            references: vec!["<a@example.com>".into(), "<b@example.com>".into()],
            ..mail()
        }
        .build();
        assert!(built.contains("\r\nIn-Reply-To: <b@example.com>\r\n"));
        assert!(built.contains("\r\nReferences: <a@example.com>\r\n <b@example.com>\r\n"));
    }

    #[test]
    fn never_lets_a_value_start_a_header() {
        let built = Mail {
            to: vec!["a@example.com\r\nBcc: evil@example.com".into()],
            subject: "Hi\r\nBcc: evil@example.com".into(),
            in_reply_to: Some("<a@example.com>\r\n Bcc: evil@example.com".into()),
            ..mail()
        }
        .build();
        assert!(!built.contains("\r\nBcc:"), "{built}");
        assert!(!built.contains("\nBcc:"), "{built}");
    }

    #[test]
    fn wraps_long_text_and_keeps_it_whole() {
        let text = "déjà vu ".repeat(500);
        let raw = URL_SAFE_NO_PAD
            .decode(
                Mail {
                    text: text.clone(),
                    ..mail()
                }
                .raw(),
            )
            .unwrap();
        let built = String::from_utf8(raw).unwrap();
        assert!(built.split("\r\n").all(|line| line.len() <= 76));
        let body = built.split_once("\r\n\r\n").unwrap().1.replace("\r\n", "");
        assert_eq!(STANDARD.decode(body).unwrap(), text.as_bytes());
    }

    fn attachment(filename: &str, content_type: Option<&str>) -> Attachment {
        Attachment {
            filename: filename.into(),
            content_type: content_type.map(str::to_owned),
            content: b"data".to_vec(),
        }
    }

    /// The headers of each attached file, unfolded.
    fn attachment_headers(files: Vec<Attachment>) -> Vec<String> {
        let built = Mail {
            attachments: files,
            ..mail()
        }
        .build();
        assert!(built.split("\r\n").all(|line| line.len() <= 78), "{built}");
        built
            .split("--=_mymcps_mixed\r\n")
            .skip(2)
            .map(|part| part.split("\r\n\r\n").next().unwrap().replace("\r\n ", " "))
            .collect()
    }

    #[test]
    fn mixes_the_text_and_the_files() {
        let built = Mail {
            attachments: vec![attachment("a.png", None)],
            ..mail()
        }
        .build();
        let (headers, body) = built.split_once("\r\n\r\n").unwrap();
        assert!(headers.ends_with("Content-Type: multipart/mixed; boundary=\"=_mymcps_mixed\""));
        assert!(body.starts_with(
            "--=_mymcps_mixed\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\nT25lDQpUd28=\r\n--=_mymcps_mixed\r\nContent-Type: image/png;\r\n name=\"a.png\"\r\n"
        ));
        assert!(body.ends_with("\r\n\r\nZGF0YQ==\r\n--=_mymcps_mixed--\r\n"));
    }

    #[test]
    fn names_a_file_without_letting_it_write_a_header() {
        let headers = attachment_headers(vec![
            attachment("a\r\nBcc: eve@example.com.pdf", None),
            attachment("say \"hi\".txt", None),
            attachment("été.pdf", None),
            attachment("\r\n", None),
        ]);
        assert_eq!(
            headers[0],
            "Content-Type: application/pdf; name=\"aBcc: eve@example.com.pdf\"\r\nContent-Disposition: attachment; filename=\"aBcc: eve@example.com.pdf\"\r\nContent-Transfer-Encoding: base64"
        );
        assert!(
            headers[1].contains("; filename*=UTF-8''say%20%22hi%22.txt\r\n"),
            "{}",
            headers[1]
        );
        assert!(
            headers[2].contains("; name*=UTF-8''%C3%A9t%C3%A9.pdf\r\n"),
            "{}",
            headers[2]
        );
        assert!(
            headers[3].contains("; filename=\"attachment-4.bin\""),
            "{}",
            headers[3]
        );
    }

    #[test]
    fn splits_a_long_file_name_in_sections() {
        let filename = format!("{}.pdf", "é".repeat(120));
        let headers = attachment_headers(vec![attachment(&filename, None)]);
        let disposition = headers[0].lines().nth(1).unwrap();
        let value: String = disposition
            .split("; filename*")
            .skip(1)
            .enumerate()
            .map(|(index, section)| {
                let section = section.trim_end_matches(';').trim();
                let prefix = format!("{index}*=");
                let section = section.strip_prefix(&prefix).unwrap();
                section
                    .strip_prefix("UTF-8''")
                    .unwrap_or(section)
                    .to_owned()
            })
            .collect();
        let decoded = url::form_urlencoded::parse(format!("x={value}").as_bytes())
            .next()
            .unwrap()
            .1
            .into_owned();
        assert_eq!(decoded, filename);
    }

    #[test]
    fn types_a_file_by_its_name_when_its_type_cannot_be_written() {
        let headers = attachment_headers(vec![
            attachment("photo.JPG", None),
            attachment("photo.jpg", Some("text/plain\r\nBcc: eve@example.com")),
            attachment("data", Some("Application/JSON")),
            attachment("mail.eml", None),
            attachment("mail.eml", Some("message/rfc822")),
            attachment("parts", Some("multipart/mixed")),
        ]);
        let types: Vec<&str> = headers
            .iter()
            .map(|headers| headers.split(';').next().unwrap())
            .collect();
        assert_eq!(
            types,
            [
                "Content-Type: image/jpeg",
                "Content-Type: image/jpeg",
                "Content-Type: application/json",
                "Content-Type: application/octet-stream",
                "Content-Type: application/octet-stream",
                "Content-Type: application/octet-stream",
            ]
        );
    }
}
