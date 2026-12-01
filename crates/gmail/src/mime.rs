//! A message as it is handed to Gmail: RFC 5322 headers and a MIME body, in
//! base64url. Gmail adds the sender, the date, and the Message-ID itself.

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};

/// No line of base64 holds an underscore, so no part can contain it.
const BOUNDARY: &str = "=_mymcps_alternative";
const BASE64_LINE: usize = 76;
/// Bytes of a subject in one encoded word. With `Subject: ` before the first
/// and the 12 characters around each, a line keeps below the 76 allowed.
const ENCODED_WORD_BYTES: usize = 39;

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

/// A text part: its headers, then its text with the line endings of mail, in base64.
fn push_text_part(message: &mut String, subtype: &str, text: &str) {
    message.push_str(&format!(
        "Content-Type: text/{subtype}; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n"
    ));
    let text = text
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n");
    let encoded = STANDARD.encode(text);
    let mut rest = encoded.as_str();
    while !rest.is_empty() {
        let (line, after) = rest.split_at(rest.len().min(BASE64_LINE));
        message.push_str(line);
        message.push_str("\r\n");
        rest = after;
    }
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
        let Some(html) = &self.html else {
            push_text_part(&mut message, "plain", &self.text);
            return message;
        };
        message.push_str(&format!(
            "Content-Type: multipart/alternative; boundary=\"{BOUNDARY}\"\r\n\r\n"
        ));
        for (subtype, text) in [("plain", &self.text), ("html", html)] {
            message.push_str(&format!("--{BOUNDARY}\r\n"));
            push_text_part(&mut message, subtype, text);
        }
        message.push_str(&format!("--{BOUNDARY}--\r\n"));
        message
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
}
