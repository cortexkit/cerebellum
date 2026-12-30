//! Bounded, host-neutral MIME decoding. Attachment ancestry is never body text.

mod fields;
#[cfg(test)]
mod hostile_tests;

use std::time::Instant;

use encoding_rs::Encoding;
use mailparse::{body::Body, DispositionType, MailAddr, MailHeaderMap, ParsedContentType};

use fields::Budget;

use crate::{caps, html_text, items::Address, items::BodyState};

pub const MAX_MESSAGE_BYTES: usize = 32 * 1024 * 1024;
pub const MAX_MIME_DEPTH: usize = 32;
pub const MAX_MIME_PARTS: usize = 4096;
/// The most bytes and encoded words of a `From` that names one sender. A name of
/// 150 characters of three bytes each takes 10 words.
const MAX_SENDER_BYTES: usize = 2 * 1024;
const MAX_SENDER_WORDS: usize = 10;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    InputTooLarge,
    NestingTooDeep,
    TooManyParts,
    Malformed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Header {
    pub name: String,
    pub value: String,
}

/// Parts are in document order; `parent` indexes an earlier part in this list.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Part {
    pub parent: Option<usize>,
    pub mime_type: String,
    pub excluded: bool,
    /// The file name the part gives itself, decoded.
    pub file_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub parts: Vec<Part>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub body_state: BodyState,
    pub truncated: Vec<String>,
    /// Why the selected body part could not be decoded, when `body_state` is
    /// `Undecodable`. It holds fixed names only, never message content.
    pub body_failure: Option<TextFailure>,
}

/// The body part whose decoding failed: the first text/plain part, or the
/// first text/html part of a message with no text/plain part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextPart {
    Plain,
    Html,
}

/// The decoding step at which a body part was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextFailureStep {
    /// The Content-Transfer-Encoding is not 7bit, 8bit, binary, base64 or
    /// quoted-printable.
    TransferUnknown,
    /// The base64 or quoted-printable content could not be decoded.
    TransferDecode,
    /// The charset label names no encoding this reader knows.
    CharsetUnknown,
    /// The bytes are not valid in the declared charset, but are valid UTF-8.
    CharsetMismatchUtf8,
    /// The bytes are valid neither in the declared charset nor as UTF-8.
    CharsetMismatch,
}

impl TextFailureStep {
    pub const ALL: [Self; 5] = [
        Self::TransferUnknown,
        Self::TransferDecode,
        Self::CharsetUnknown,
        Self::CharsetMismatchUtf8,
        Self::CharsetMismatch,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::TransferUnknown => "transfer_unknown",
            Self::TransferDecode => "transfer_decode",
            Self::CharsetUnknown => "charset_unknown",
            Self::CharsetMismatchUtf8 => "charset_mismatch_utf8",
            Self::CharsetMismatch => "charset_mismatch",
        }
    }
}

/// Why one body part could not be decoded, as fixed names: `charset` is one
/// of `CHARSET_NAMES` and `transfer` one of `TRANSFER_NAMES`, so a label
/// from the message itself is never repeated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextFailure {
    pub part: TextPart,
    pub step: TextFailureStep,
    pub charset: &'static str,
    pub transfer: &'static str,
}

/// The names `TextFailure::transfer` takes. `absent` means the part has no
/// Content-Transfer-Encoding header, which reads as 7bit.
pub const TRANSFER_NAMES: &[&str] = &[
    "7bit",
    "8bit",
    "binary",
    "base64",
    "quoted_printable",
    "absent",
    "other",
];

/// Charset labels mail uses that name no encoding this reader decodes, with
/// the name a failure reports for them.
const UNSUPPORTED_CHARSETS: [(&[&str], &str); 6] = [
    (
        &[
            "utf-7",
            "utf7",
            "unicode-1-1-utf-7",
            "csunicode11utf7",
            "x-unicode20utf7",
        ],
        "utf_7",
    ),
    (&["utf-32", "utf-32le", "utf-32be", "ucs-4"], "utf_32"),
    (&["ucs-2", "iso-10646-ucs-2"], "ucs_2"),
    (&["ibm437", "cp437", "437"], "ibm437"),
    (&["ibm850", "cp850", "850"], "ibm850"),
    (&["unknown-8bit", "x-unknown", "unknown"], "unknown_8bit"),
];

/// The names `TextFailure::charset` takes: `us_ascii` for a declared ASCII
/// charset, `absent` when the part declares none (which reads as ASCII),
/// each encoding this reader decodes (encoding_rs's canonical names, in
/// lowercase with `_` for `-`), each known undecodable charset, then `other`.
pub const CHARSET_NAMES: &[&str] = &[
    "us_ascii",
    "absent",
    "utf_8",
    "ibm866",
    "iso_8859_2",
    "iso_8859_3",
    "iso_8859_4",
    "iso_8859_5",
    "iso_8859_6",
    "iso_8859_7",
    "iso_8859_8",
    "iso_8859_8_i",
    "iso_8859_10",
    "iso_8859_13",
    "iso_8859_14",
    "iso_8859_15",
    "iso_8859_16",
    "koi8_r",
    "koi8_u",
    "macintosh",
    "windows_874",
    "windows_1250",
    "windows_1251",
    "windows_1252",
    "windows_1253",
    "windows_1254",
    "windows_1255",
    "windows_1256",
    "windows_1257",
    "windows_1258",
    "x_mac_cyrillic",
    "gbk",
    "gb18030",
    "big5",
    "euc_jp",
    "iso_2022_jp",
    "shift_jis",
    "euc_kr",
    "replacement",
    "utf_16be",
    "utf_16le",
    "x_user_defined",
    "utf_7",
    "utf_32",
    "ucs_2",
    "ibm437",
    "ibm850",
    "unknown_8bit",
    "other",
];

/// Parse a complete RFC 5322 message, not an emlx length line or metadata plist.
/// Structural failures refuse the message. A bad first eligible plain-text body
/// is `undecodable`, rather than a reason to substitute a later MIME part.
pub fn parse(input: &[u8]) -> Result<Message, ParseError> {
    let mut message = parse_uncut(input, None)?;
    normalize(&mut message);
    Ok(message)
}

/// Like `parse`, but without the limits on the length of the decoded texts, for
/// a caller that applies them itself. `truncated` is empty.
///
/// The time grows only with the size of `input`, whatever it holds. Behind
/// `until` it gives up as if the email were malformed.
pub fn parse_uncut(input: &[u8], until: Option<Instant>) -> Result<Message, ParseError> {
    if input.len() > MAX_MESSAGE_BYTES {
        return Err(ParseError::InputTooLarge);
    }
    let mut result = Message {
        parts: Vec::new(),
        from: None,
        to: Vec::new(),
        cc: Vec::new(),
        subject: None,
        body: None,
        body_state: BodyState::NoText,
        truncated: Vec::new(),
        body_failure: None,
    };
    let mut pending = vec![(input, None, false, 0, false)];
    let mut selected = false;
    // The first eligible text/html part, read only when the message turns
    // out to have no text/plain part.
    let mut html = None;
    let mut budget = Budget::new(until);
    while let Some((raw, parent, inherited_exclusion, depth, digest_child)) = pending.pop() {
        if depth > MAX_MIME_DEPTH {
            return Err(ParseError::NestingTooDeep);
        }
        if result.parts.len() == MAX_MIME_PARTS {
            return Err(ParseError::TooManyParts);
        }
        budget.check_time()?;
        // Only header parsing is used on containers. mailparse's recursive
        // multipart parser never sees attacker-controlled nesting.
        let needed = if parent.is_none() {
            fields::ALL
        } else {
            fields::OF_A_PART
        };
        let (headers, body_start) = fields::read(raw, needed, &mut budget)?;
        let content_type = headers.get_first_value("Content-Type");
        let content_disposition = headers.get_first_value("Content-Disposition");
        for value in [&content_type, &content_disposition].into_iter().flatten() {
            fields::check_parameters(value.as_bytes())?;
        }
        let ctype =
            mailparse::parse_content_type(content_type.as_deref().unwrap_or(if digest_child {
                "message/rfc822"
            } else {
                "text/plain"
            }));
        let disposition = mailparse::parse_content_disposition(
            content_disposition.as_deref().unwrap_or_default(),
        );
        let named = |params: &std::collections::BTreeMap<String, String>| {
            params.keys().any(|key| {
                let key = key.split('*').next().unwrap_or(key);
                key.eq_ignore_ascii_case("filename") || key.eq_ignore_ascii_case("name")
            })
        };
        let excluded = inherited_exclusion
            || disposition.disposition == DispositionType::Attachment
            || named(&disposition.params)
            || named(&ctype.params)
            || ctype.mimetype.eq_ignore_ascii_case("message/rfc822");
        let index = result.parts.len();
        result.parts.push(Part {
            parent,
            mime_type: ctype.mimetype.clone(),
            excluded,
            file_name: disposition
                .params
                .get("filename")
                .or_else(|| ctype.params.get("name"))
                .cloned(),
        });
        if parent.is_none() {
            result.from = addresses(&headers, "From", &budget)?.into_iter().next();
            result.to = addresses(&headers, "To", &budget)?;
            result.cc = addresses(&headers, "Cc", &budget)?;
            result.subject = headers.get_first_value("Subject");
        }
        let text = |ctype| Text {
            bytes: &raw[body_start..],
            declares_charset: content_type
                .is_some_and(|value| value.to_ascii_lowercase().contains("charset")),
            transfer: headers.get_first_value("Content-Transfer-Encoding"),
            ctype,
        };
        if ctype.mimetype.starts_with("multipart/") {
            let boundary = ctype.params.get("boundary").ok_or(ParseError::Malformed)?;
            let children = split_multipart(&raw[body_start..], boundary)?;
            if children.len() + pending.len() + result.parts.len() > MAX_MIME_PARTS {
                return Err(ParseError::TooManyParts);
            }
            for child in children.into_iter().rev() {
                pending.push((
                    child,
                    Some(index),
                    excluded,
                    depth + 1,
                    ctype.mimetype == "multipart/digest",
                ));
            }
        } else if !excluded && !selected && ctype.mimetype == "text/plain" {
            selected = true;
            match text(ctype).decode(TextPart::Plain) {
                Ok(text) => {
                    result.body = Some(text);
                    result.body_state = BodyState::Ok;
                }
                Err(failure) => {
                    result.body_state = BodyState::Undecodable;
                    result.body_failure = Some(failure);
                }
            }
        } else if !excluded && html.is_none() && ctype.mimetype == "text/html" {
            html = Some(text(ctype));
        }
    }
    if let (false, Some(html)) = (selected, html) {
        match html.decode(TextPart::Html) {
            Ok(text) => {
                result.body = Some(html_text::to_text(&text));
                result.body_state = BodyState::Html;
            }
            Err(failure) => {
                result.body_state = BodyState::Undecodable;
                result.body_failure = Some(failure);
            }
        }
    }
    Ok(result)
}

/// The media type that the headers of an email give it, such as `text/html`. Every
/// other header is passed over unread. `until` is the same as for
/// [`parse_uncut`].
pub fn media_type(headers: &str, until: Option<Instant>) -> Result<String, ParseError> {
    let budget = &mut Budget::new(until);
    let (headers, _) = fields::read(headers.as_bytes(), fields::CONTENT_TYPE, budget)?;
    let value = headers
        .get_first_value("Content-Type")
        .unwrap_or_else(|| "text/plain".into());
    fields::check_parameters(value.as_bytes())?;
    Ok(mailparse::parse_content_type(&value).mimetype)
}

/// The headers of an email in the order they stand, the topmost first. A header
/// that is repeated is listed each time.
///
/// Folded lines are joined, but encoded words and comments stay as they are,
/// so that decoded text can't be mistaken for the structure of a header.
///
/// `block` may stop after the headers or go on with the body. A line that is no
/// header, a line break that only some programs take for one, and a NUL refuse
/// the whole block, because two programs could then read different headers. So
/// does a block above 1 MiB.
pub fn raw_headers(block: &str) -> Result<Vec<Header>, ParseError> {
    if block.len() > MAX_MESSAGE_BYTES {
        return Err(ParseError::InputTooLarge);
    }
    let mut rest = block.as_bytes();
    let mut headers = Vec::new();
    while !rest.is_empty() && !rest.starts_with(b"\n") && !rest.starts_with(b"\r\n") {
        let (header, length) = mailparse::parse_header(rest).map_err(|_| ParseError::Malformed)?;
        let name = header.get_key_raw();
        // The parser also returns a line without a colon, as a name.
        let has_colon = rest.get(name.len()) == Some(&b':');
        // Old mail may have spaces between the name and the colon.
        let name = name.trim_ascii_end();
        if !has_colon || name.is_empty() || !name.iter().all(u8::is_ascii_graphic) {
            return Err(ParseError::Malformed);
        }
        let value = std::str::from_utf8(header.get_value_raw())
            .map_err(|_| ParseError::Malformed)?
            .replace("\r\n", "\n")
            .replace('\n', "");
        if value.contains(['\r', '\0']) {
            return Err(ParseError::Malformed);
        }
        headers.push(Header {
            name: String::from_utf8_lossy(name).into_owned(),
            value,
        });
        rest = &rest[length..];
        if block.len() - rest.len() > fields::MAX_BLOCK_BYTES {
            return Err(ParseError::InputTooLarge);
        }
    }
    if headers.is_empty() {
        return Err(ParseError::Malformed);
    }
    Ok(headers)
}

/// The address in the value of a header from [`raw_headers`], if it names
/// exactly one. None for no address, several, or a group, even a group of one.
///
/// The address is what the header holds there and may still be invalid.
pub fn sole_address(value: &str) -> Result<Option<String>, ParseError> {
    // The address parser's time can grow with the cube of the length.
    if value.len() > MAX_SENDER_BYTES || value.matches("=?").count() > MAX_SENDER_WORDS {
        return Err(ParseError::InputTooLarge);
    }
    if value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(ParseError::Malformed);
    }
    // The address parser takes some comments for a part of the name, and the
    // text before a comma for a name when an encoded word or a quoted name
    // stands in front. So comments are taken out and separators found here.
    let mut bare = String::from("From: ");
    let mut separated = false;
    let mut brackets = 0;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '(' => {
                if !skip_comment(&mut chars) {
                    return Err(ParseError::Malformed);
                }
                bare.push(' ');
                continue;
            }
            '"' => {
                let quoted = skip_quoted(&mut chars).ok_or(ParseError::Malformed)?;
                bare.push(c);
                bare.push_str(quoted);
                continue;
            }
            // Some programs write a name with a comma as an encoded word.
            '=' => {
                let word = encoded_word(chars.as_str());
                bare.push(c);
                bare.push_str(word);
                chars = chars.as_str()[word.len()..].chars();
                continue;
            }
            ',' | ';' | ':' => separated = true,
            '<' => brackets += 1,
            _ => {}
        }
        bare.push(c);
    }
    if separated || brackets > 1 {
        return Ok(None);
    }
    let (header, _) =
        mailparse::parse_header(bare.as_bytes()).map_err(|_| ParseError::Malformed)?;
    let addresses = mailparse::addrparse_header(&header).map_err(|_| ParseError::Malformed)?;
    Ok(addresses
        .extract_single_info()
        .map(|single| single.addr.trim().to_owned()))
}

/// Goes behind a comment whose `(` was just read. False if it doesn't end.
///
/// A quotation mark opened in the comment has to be closed in it. Providers
/// repeat the sender's own address in their comments, and a quoted address can
/// hold a `)` that would end the comment early and turn the rest of the address
/// into structure.
pub(crate) fn skip_comment(chars: &mut std::str::Chars<'_>) -> bool {
    let mut depth = 1;
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                chars.next();
            }
            '"' => quoted = !quoted,
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return !quoted;
        }
    }
    false
}

/// Goes behind a quoted string whose first `"` was just read. Returns the rest
/// of it as written, with the closing `"`, or None if it doesn't end.
pub(crate) fn skip_quoted<'a>(chars: &mut std::str::Chars<'a>) -> Option<&'a str> {
    let text = chars.as_str();
    loop {
        match chars.next()? {
            '\\' => {
                chars.next();
            }
            '"' => return Some(&text[..text.len() - chars.as_str().len()]),
            _ => {}
        }
    }
}

/// The rest of an encoded word (`=?utf-8?Q?Ada?=`) whose first `=` was just
/// read, or an empty text if this is none.
pub(crate) fn encoded_word(text: &str) -> &str {
    let word = text.split([' ', '\t']).next().unwrap_or_default();
    let mut marks = word.match_indices('?').map(|(at, _)| at);
    let (Some(0), Some(_), Some(content)) = (marks.next(), marks.next(), marks.next()) else {
        return "";
    };
    word[content + 1..]
        .find("?=")
        .map_or("", |length| &word[..content + 1 + length + 2])
}

/// Estimated encoded-word decoding work for an already bounded address entry.
pub(crate) fn address_encoded_word_steps(entry: &str) -> usize {
    fields::encoded_words(entry.as_bytes()).steps
}

fn addresses(
    headers: &[mailparse::MailHeader<'_>],
    field: &str,
    budget: &Budget,
) -> Result<Vec<Address>, ParseError> {
    let mut result = Vec::new();
    for header in headers.get_all_headers(field) {
        budget.check_time()?;
        let Ok(addresses) = mailparse::addrparse_header(header) else {
            continue;
        };
        for address in addresses.iter() {
            let singles = match address {
                MailAddr::Single(single) => std::slice::from_ref(single),
                MailAddr::Group(group) => group.addrs.as_slice(),
            };
            result.extend(singles.iter().map(|single| Address {
                name: single.display_name.clone(),
                address: single.addr.clone(),
            }));
        }
    }
    Ok(result)
}

/// The one part of an email that its text is taken from. It isn't a multipart.
struct Text<'a> {
    bytes: &'a [u8],
    ctype: ParsedContentType,
    declares_charset: bool,
    transfer: Option<String>,
}

impl Text<'_> {
    fn decode(&self, part: TextPart) -> Result<String, TextFailure> {
        let charset = self.ctype.charset.as_str();
        let transfer = self
            .transfer
            .as_deref()
            .map(|value| value.trim().to_ascii_lowercase());
        let fail = |step| TextFailure {
            part,
            step,
            charset: charset_name(charset, self.declares_charset),
            transfer: match transfer.as_deref() {
                None => "absent",
                Some("7bit") => "7bit",
                Some("8bit") => "8bit",
                Some("binary") => "binary",
                Some("base64") => "base64",
                Some("quoted-printable") => "quoted_printable",
                Some(_) => "other",
            },
        };
        if !matches!(
            transfer.as_deref(),
            None | Some("7bit" | "8bit" | "binary" | "base64" | "quoted-printable")
        ) {
            return Err(fail(TextFailureStep::TransferUnknown));
        }
        let encoding = self.transfer.as_ref().map(|value| value.to_lowercase());
        let bytes = match Body::new(self.bytes, &self.ctype, &encoding) {
            Body::Base64(body) | Body::QuotedPrintable(body) => body
                .get_decoded()
                .map_err(|_| fail(TextFailureStep::TransferDecode))?,
            Body::SevenBit(body) | Body::EightBit(body) => body.get_raw().to_vec(),
            Body::Binary(body) => body.get_raw().to_vec(),
        };
        let mismatch = |bytes: &[u8]| {
            fail(if std::str::from_utf8(bytes).is_ok() {
                TextFailureStep::CharsetMismatchUtf8
            } else {
                TextFailureStep::CharsetMismatch
            })
        };
        if charset.eq_ignore_ascii_case("us-ascii") || charset.eq_ignore_ascii_case("ascii") {
            // Many senders label 8-bit text as US-ASCII, and a part without a
            // charset defaults to it. Mail and browsers still show such text, so
            // read it as UTF-8 when the bytes are valid UTF-8 and otherwise as
            // windows-1252, the encoding the WHATWG Encoding Standard maps the
            // `us-ascii` label to. Every byte sequence is valid windows-1252.
            return Ok(match String::from_utf8(bytes) {
                Ok(text) => text,
                Err(error) => encoding_rs::WINDOWS_1252
                    .decode_without_bom_handling(error.as_bytes())
                    .0
                    .into_owned(),
            });
        }
        let encoding = Encoding::for_label(charset.as_bytes())
            .ok_or_else(|| fail(TextFailureStep::CharsetUnknown))?;
        encoding
            .decode_without_bom_handling_and_without_replacement(&bytes)
            .map(|text| text.into_owned())
            .ok_or_else(|| mismatch(&bytes))
    }
}

/// The fixed name a failure reports for a charset label. `declared` is false
/// when the part names no charset, so the ASCII default applies.
fn charset_name(label: &str, declared: bool) -> &'static str {
    let label = label.trim().to_ascii_lowercase();
    if label == "us-ascii" || label == "ascii" {
        return if declared { "us_ascii" } else { "absent" };
    }
    if let Some(encoding) = Encoding::for_label(label.as_bytes()) {
        // An encoding's canonical name, such as `ISO-8859-2`, in the form
        // `CHARSET_NAMES` lists it.
        let name = encoding.name().to_ascii_lowercase().replace('-', "_");
        return CHARSET_NAMES
            .iter()
            .find(|known| **known == name)
            .copied()
            .unwrap_or("other");
    }
    UNSUPPORTED_CHARSETS
        .iter()
        .find(|(labels, _)| labels.contains(&label.as_str()))
        .map_or("other", |(_, name)| name)
}

/// Split without recursion, accepting only delimiter lines (never substrings
/// inside a payload). Preamble and epilogue are not MIME parts.
fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Result<Vec<&'a [u8]>, ParseError> {
    if boundary.is_empty() || boundary.len() > 70 || boundary.bytes().any(|b| b < 32 || b == 127) {
        return Err(ParseError::Malformed);
    }
    let delimiter = format!("--{boundary}");
    let mut parts = Vec::new();
    let mut start = None;
    let mut offset = 0;
    for line in body.split_inclusive(|b| *b == b'\n') {
        let end = offset + line.len();
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let line = line.trim_ascii_end();
        if let Some(suffix) = line.strip_prefix(delimiter.as_bytes()) {
            if suffix.is_empty() || suffix == b"--" {
                if let Some(begin) = start {
                    let mut part = &body[begin..offset];
                    part = part.strip_suffix(b"\n").unwrap_or(part);
                    part = part.strip_suffix(b"\r").unwrap_or(part);
                    parts.push(part);
                    if parts.len() > MAX_MIME_PARTS {
                        return Err(ParseError::TooManyParts);
                    }
                }
                if suffix == b"--" {
                    return Ok(parts);
                }
                start = Some(end);
            }
        }
        offset = end;
    }
    Err(ParseError::Malformed)
}

fn normalize(message: &mut Message) {
    for (field, cut) in [
        ("from", caps::optional_address(&mut message.from)),
        ("to", caps::addresses(&mut message.to)),
        ("cc", caps::addresses(&mut message.cc)),
        ("subject", caps::free_text(&mut message.subject)),
        (
            "body",
            caps::optional_string(&mut message.body, caps::BODY_BYTES),
        ),
    ] {
        if cut {
            message.truncated.push(field.into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn multipart(parts: &[&str]) -> String {
        let mut raw =
            "Content-Type: multipart/mixed; boundary=outer\r\n\r\nPreamble\r\n".to_owned();
        for part in parts {
            raw.push_str(&format!("--outer\r\n{part}\r\n"));
        }
        raw.push_str("--outer--\r\nEpilogue");
        raw
    }

    #[test]
    fn first_plain_part_in_document_order_decodes_transfer_and_charset() {
        let nested = concat!(
            "Content-Type: multipart/alternative; boundary=inner\r\n\r\n",
            "--inner\r\nContent-Type: text/html\r\n\r\n<p>not plain</p>\r\n",
            "--inner\r\nContent-Type: text/plain; charset=iso-8859-1\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n\r\ncaf=E9\r\n--inner--"
        );
        let raw = multipart(&[nested, "Content-Type: text/plain\r\n\r\nsecond"]);
        let decoded = parse(raw.as_bytes()).unwrap();
        assert_eq!(decoded.body.as_deref(), Some("café"));
        assert_eq!(decoded.body_state, BodyState::Ok);
        let base64 = parse(b"Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n5pel5pys6Kqe").unwrap();
        assert_eq!(base64.body.as_deref(), Some("日本語"));
        for transfer in ["7bit", "8bit", "binary"] {
            let raw = format!("Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: {transfer}\n\nnaïve");
            assert_eq!(
                parse(raw.as_bytes()).unwrap().body.as_deref(),
                Some("naïve")
            );
        }
    }

    #[test]
    fn parts_keep_their_file_names_and_uncut_texts_keep_their_length() {
        let long = "x".repeat(caps::BODY_BYTES + 1);
        let raw = multipart(&[
            &format!("Content-Type: text/plain\r\n\r\n{long}"),
            "Content-Type: text/plain; name=b.txt\r\n\r\n",
            "Content-Type: text/plain\r\nContent-Disposition: attachment; filename*=utf-8''%C3%BC.txt\r\n\r\n",
            "Content-Type: text/plain; name=\"=?utf-8?Q?=C3=A4.txt?=\"\r\n\r\n",
        ]);
        let uncut = parse_uncut(raw.as_bytes(), None).unwrap();
        let names: Vec<_> = uncut
            .parts
            .iter()
            .map(|part| part.file_name.as_deref())
            .collect();
        assert_eq!(
            names,
            [None, None, Some("b.txt"), Some("ü.txt"), Some("ä.txt")]
        );
        assert_eq!(uncut.body.as_deref(), Some(long.as_str()));
        assert!(uncut.truncated.is_empty());
        assert_eq!(parse(raw.as_bytes()).unwrap().truncated, ["body"]);
    }

    #[test]
    fn every_attachment_ancestor_never_supplies_body_text() {
        // An HTML part supplies the body only when the message has no
        // text/plain part; text inside an attachment never does.
        let html = "Content-Type: text/html\r\n\r\n<p>HTML</p>";
        let attachments = [
            "Content-Type: text/plain\r\nContent-Disposition: ATTACHMENT\r\n\r\nSECRET",
            "Content-Type: text/plain; name=\"note.txt\"\r\n\r\nSECRET",
            "Content-Type: text/plain\r\nContent-Disposition: inline; filename=note.txt\r\n\r\nSECRET",
            "Content-Type: text/plain\r\nContent-Disposition: inline; filename*=utf-8''note.txt\r\n\r\nSECRET",
            "Content-Type: multipart/mixed; boundary=a\r\nContent-Disposition: attachment\r\n\r\n--a\r\nContent-Type: text/plain\r\n\r\nSECRET\r\n--a--",
            "Content-Type: multipart/mixed; boundary=a; name=attached\r\n\r\n--a\r\nContent-Type: text/plain\r\n\r\nSECRET\r\n--a--",
            "Content-Type: message/rfc822\r\nContent-Disposition: attachment\r\n\r\nSubject: Attached\r\nContent-Type: text/plain\r\n\r\nSECRET",
            "Content-Type: message/rfc822\r\n\r\nContent-Type: text/plain\r\n\r\nSECRET",
            "Content-Type: multipart/digest; boundary=d\r\n\r\n--d\r\n\r\nSubject: Attached\r\n\r\nSECRET\r\n--d--",
            "Content-Type: text/html\r\nContent-Disposition: attachment\r\n\r\n<p>SECRET</p>",
            "Content-Type: text/html; name=\"page.html\"\r\n\r\n<p>SECRET</p>",
            "Content-Type: message/rfc822\r\n\r\nContent-Type: text/html\r\n\r\n<p>SECRET</p>",
        ];
        for attachment in attachments {
            let decoded = parse(multipart(&[attachment, html]).as_bytes()).unwrap();
            assert_eq!(decoded.body_state, BodyState::Html, "{attachment}");
            assert_eq!(decoded.body.as_deref(), Some("HTML"), "{attachment}");
            let alone = parse(multipart(&[attachment]).as_bytes()).unwrap();
            assert_eq!(alone.body_state, BodyState::NoText, "{attachment}");
            assert_eq!(alone.body, None, "{attachment}");
            let plain = "Content-Type: text/plain\r\n\r\nvisible";
            assert_eq!(
                parse(multipart(&[attachment, plain]).as_bytes())
                    .unwrap()
                    .body
                    .as_deref(),
                Some("visible")
            );
        }
    }

    #[test]
    fn a_message_without_plain_text_returns_text_converted_from_its_html() {
        let html = concat!(
            "Content-Type: text/html; charset=utf-8\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
            "<html><head><title>Hidden title</title><style>p {color: red}</style></head>",
            "<body><!-- hidden comment --><script>hidden()</script>",
            "<p>Caf=C3=A9 &amp; <b>friends</b>&nbsp;&mdash; see",
            " <a href=3D\"https://example.test/x\">the   link</a></p>",
            "<img src=3D\"https://example.test/pixel.png\" alt=3D\"hidden\">",
            "<div>Line one<br>Line two</div></body></html>"
        );
        let expected = "Café & friends \u{2014} see the link\n\nLine one\nLine two";
        let parsed = parse(html.as_bytes()).unwrap();
        assert_eq!(parsed.body.as_deref(), Some(expected));
        assert_eq!(parsed.body_state, BodyState::Html);
        assert_eq!(parsed.body_failure, None);
        // HTML allows both `</head>` and `<body>` to be left out.
        let parsed = parse(
            b"Content-Type: text/html\r\n\r\n<!doctype html><html><head><title>T</title><p>42</p></html>",
        )
        .unwrap();
        assert_eq!(parsed.body.as_deref(), Some("42"));
        assert_eq!(parsed.body_state, BodyState::Html);
        // An HTML alternative that comes first still loses to plain text.
        let alternative = format!(
            "Content-Type: multipart/alternative; boundary=a\r\n\r\n--a\r\n{html}\r\n\
             --a\r\nContent-Type: text/plain\r\n\r\nplain\r\n--a--"
        );
        let parsed = parse(alternative.as_bytes()).unwrap();
        assert_eq!(parsed.body.as_deref(), Some("plain"));
        assert_eq!(parsed.body_state, BodyState::Ok);
        // Only the first HTML part is read, and a bad one is not replaced.
        let two = multipart(&[
            "Content-Type: text/html; charset=x-unknown-fixture\r\n\r\n<p>bad</p>",
            "Content-Type: text/html\r\n\r\n<p>not a fallback</p>",
        ]);
        let parsed = parse(two.as_bytes()).unwrap();
        assert_eq!(parsed.body, None);
        assert_eq!(parsed.body_state, BodyState::Undecodable);
        assert_eq!(
            parsed.body_failure,
            Some(TextFailure {
                part: TextPart::Html,
                step: TextFailureStep::CharsetUnknown,
                charset: "other",
                transfer: "absent",
            })
        );
        // Images and other non-text parts are not body text.
        let image = multipart(&["Content-Type: image/png\r\n\r\nnot text"]);
        let parsed = parse(image.as_bytes()).unwrap();
        assert_eq!((parsed.body, parsed.body_state), (None, BodyState::NoText));
    }

    #[test]
    fn an_undecodable_body_names_its_step_charset_and_transfer_only() {
        let failure = |raw: &[u8]| {
            let parsed = parse(raw).unwrap();
            assert_eq!(parsed.body_state, BodyState::Undecodable);
            let failure = parsed.body_failure.unwrap();
            assert_eq!(failure.part, TextPart::Plain);
            assert!(CHARSET_NAMES.contains(&failure.charset), "{failure:?}");
            assert!(TRANSFER_NAMES.contains(&failure.transfer), "{failure:?}");
            (failure.step, failure.charset, failure.transfer)
        };
        use TextFailureStep::*;
        for (raw, expected) in [
            (
                b"Content-Transfer-Encoding: x-uuencode\n\nx".as_slice(),
                (TransferUnknown, "absent", "other"),
            ),
            (
                b"Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: BASE64\n\n!!!!",
                (TransferDecode, "utf_8", "base64"),
            ),
            (
                b"Content-Type: text/plain; charset=utf-7\n\n+ZeVnLIqe-",
                (CharsetUnknown, "utf_7", "absent"),
            ),
            (
                b"Content-Type: text/plain; charset=private-label-text\n\nx",
                (CharsetUnknown, "other", "absent"),
            ),
            // UTF-8 bytes in a part that declares a 7-bit charset other than
            // US-ASCII. A US-ASCII part is read leniently instead; see
            // `us_ascii_parts_read_utf8_or_windows_1252`.
            (
                "Content-Type: text/plain; charset=iso-2022-jp\n\ncafé".as_bytes(),
                (CharsetMismatchUtf8, "iso_2022_jp", "absent"),
            ),
            (
                "Content-Type: text/plain; charset=ISO-2022-JP\nContent-Transfer-Encoding: 8bit\n\ncafé".as_bytes(),
                (CharsetMismatchUtf8, "iso_2022_jp", "8bit"),
            ),
            (
                b"Content-Type: text/plain; charset=utf-8\nContent-Transfer-Encoding: quoted-printable\n\ncaf=E9",
                (CharsetMismatch, "utf_8", "quoted_printable"),
            ),
            (
                b"Content-Type: text/plain; charset=\"UTF-8\"\nContent-Transfer-Encoding: 7bit\n\n\xff",
                (CharsetMismatch, "utf_8", "7bit"),
            ),
            (
                b"Content-Type: text/plain; charset=Shift_JIS\nContent-Transfer-Encoding: binary\n\n\x81",
                (CharsetMismatch, "shift_jis", "binary"),
            ),
        ] {
            assert_eq!(failure(raw), expected);
        }
        for (label, name) in [
            ("ISO-8859-2", "iso_8859_2"),
            ("latin1", "windows_1252"),
            ("x-mac-cyrillic", "x_mac_cyrillic"),
            ("iso-2022-kr", "replacement"),
            ("UTF-16", "utf_16le"),
            ("ascii", "absent"),
            ("cp437", "ibm437"),
            ("ucs-4", "utf_32"),
        ] {
            assert_eq!(charset_name(label, false), name, "{label}");
        }
        assert_eq!(
            TextFailureStep::ALL.map(TextFailureStep::name),
            [
                "transfer_unknown",
                "transfer_decode",
                "charset_unknown",
                "charset_mismatch_utf8",
                "charset_mismatch"
            ]
        );
    }

    #[test]
    fn us_ascii_parts_read_utf8_or_windows_1252() {
        let read = |raw: &[u8]| {
            let parsed = parse(raw).unwrap();
            assert_eq!(parsed.body_failure, None, "{raw:?}");
            (parsed.body_state, parsed.body)
        };
        let ok = |text: &str| (BodyState::Ok, Some(text.to_owned()));
        // Valid UTF-8 under a US-ASCII label, declared or by default, is
        // read as UTF-8.
        assert_eq!(
            read("Content-Type: text/plain; charset=us-ascii\nContent-Transfer-Encoding: 7bit\n\ncafé €".as_bytes()),
            ok("café €")
        );
        assert_eq!(
            read("Content-Type: text/plain; charset=\"ASCII\"\n\nnaïve".as_bytes()),
            ok("naïve")
        );
        assert_eq!(
            read("Content-Transfer-Encoding: 8bit\n\ncafé".as_bytes()),
            ok("café")
        );
        // Bytes that are not valid UTF-8 are read as windows-1252, where
        // 0x80 is the euro sign (Latin-1 has a control character there).
        assert_eq!(
            read(b"Content-Type: text/plain; charset=us-ascii\nContent-Transfer-Encoding: 7bit\n\ncaf\xe9 \x80"),
            ok("café €")
        );
        assert_eq!(
            read(
                b"Content-Type: text/plain\nContent-Transfer-Encoding: quoted-printable\n\ncaf=E9"
            ),
            ok("café")
        );
        // An HTML part goes through the same rule.
        assert_eq!(
            read(b"Content-Type: text/html; charset=us-ascii\n\n<p>caf\xe9</p>"),
            (BodyState::Html, Some("café".to_owned()))
        );
        // Other declared charsets stay strict.
        let strict = parse(b"Content-Type: text/plain; charset=utf-8\n\ncaf\xe9").unwrap();
        assert_eq!(strict.body, None);
        assert_eq!(strict.body_state, BodyState::Undecodable);
        assert_eq!(
            strict.body_failure.map(|failure| failure.step),
            Some(TextFailureStep::CharsetMismatch)
        );
    }

    #[test]
    fn addresses_decode_names_groups_and_absent_headers() {
        let raw = concat!(
            "From: =?UTF-8?B?w4FsaWNl?= <alice@example.test>\r\n",
            "To: bob@example.test, \"Doe, Jane\" <jane@example.test>\r\n",
            "Cc: Friends: Carol <carol@example.test>, dan@example.test;\r\n",
            "To: eve@example.test\r\n\r\nBody"
        );
        let parsed = parse(raw.as_bytes()).unwrap();
        assert_eq!(
            parsed.from,
            Some(Address {
                name: Some("Álice".into()),
                address: "alice@example.test".into()
            })
        );
        assert_eq!(
            parsed.to,
            vec![
                Address {
                    name: None,
                    address: "bob@example.test".into()
                },
                Address {
                    name: Some("Doe, Jane".into()),
                    address: "jane@example.test".into()
                },
                Address {
                    name: None,
                    address: "eve@example.test".into()
                },
            ]
        );
        assert_eq!(
            parsed.cc,
            vec![
                Address {
                    name: Some("Carol".into()),
                    address: "carol@example.test".into()
                },
                Address {
                    name: None,
                    address: "dan@example.test".into()
                },
            ]
        );
        for raw in [
            "Subject: Missing\n\nBody",
            "From: not a valid address\n\nBody",
        ] {
            let parsed = parse(raw.as_bytes()).unwrap();
            assert_eq!(parsed.from, None);
            assert!(parsed.to.is_empty());
            assert!(parsed.cc.is_empty());
        }
        assert_eq!(
            parse(b"From: solo@example.test\n\nBody")
                .unwrap()
                .from
                .unwrap()
                .name,
            None
        );
    }

    #[test]
    fn raw_headers_keep_order_repeats_and_undecoded_text() {
        let headers = raw_headers(concat!(
            "Received: one\r\n",
            "FROM : =?utf-8?Q?Ada?= (x)\r\n",
            "\t<ada@example.com>\r\n",
            "Received:two\r\n",
            "Empty:\r\n",
            "\r\n",
            "From: body\r\n",
        ))
        .unwrap();
        let headers: Vec<_> = headers
            .iter()
            .map(|header| (header.name.as_str(), header.value.as_str()))
            .collect();
        assert_eq!(
            headers,
            [
                ("Received", "one"),
                ("FROM", "=?utf-8?Q?Ada?= (x)\t<ada@example.com>"),
                ("Received", "two"),
                ("Empty", ""),
            ]
        );
        assert_eq!(raw_headers("A: b\nC: d").unwrap().len(), 2);
    }

    #[test]
    fn a_header_block_that_two_programs_could_read_differently_is_refused() {
        for block in [
            "",
            "\r\nFrom: ada@example.com\r\n",
            " From: ada@example.com\r\n",
            "Subject: a\r\nno header\r\nFrom: ada@example.com\r\n",
            "Subject: a\r\nFro",
            ": empty name\r\n",
            "Two words: a\r\n",
            "Subject: a\rFrom: ada@example.com\r\n",
            "Subject: a\0b\r\n",
        ] {
            assert_eq!(raw_headers(block), Err(ParseError::Malformed), "{block:?}");
        }
        assert_eq!(
            raw_headers(&"x".repeat(MAX_MESSAGE_BYTES + 1)),
            Err(ParseError::InputTooLarge)
        );
    }

    #[test]
    fn sole_address_finds_exactly_one_address_outside_names_and_comments() {
        let ada = Ok(Some("ada@example.com".to_owned()));
        for value in [
            "ada@example.com",
            "<ada@example.com>",
            "< ada@example.com >",
            "Ada Lovelace <ada@example.com>",
            "\"Lovelace, Ada <x@example.org>\" <ada@example.com>",
            "\"A \\\" <x@example.org>\" <ada@example.com>",
            "=?utf-8?Q?Lovelace,_Ada?= <ada@example.com>",
            "=?utf-8?Q?=C3=84da?= =?utf-8?B?TA==?= <ada@example.com>",
            "ada@example.com (Ada, <x@example.org>)",
            "\"Ada\" (a (b) <x@example.org>, (c)) <ada@example.com>",
            "(\\) <x@example.org>) ada@example.com",
        ] {
            assert_eq!(sole_address(value), ada, "{value}");
        }
        for value in [
            "",
            "ada@example.com, bob@example.org",
            "ada@example.com,",
            "=?utf-8?Q?Ada?= ada@example.com, Bob <bob@example.org>",
            "\"Ada\" ada@example.com, \"Bob\" <bob@example.org>",
            "Ada <ada@example.com> <bob@example.org>",
            "=?utf-8?q?a <ada@example.com> ?= <bob@example.org>",
            "Team: ada@example.com;",
            "Team:;",
        ] {
            assert_eq!(sole_address(value), Ok(None), "{value}");
        }
        for value in [
            "Ada",
            "Ada <ada@example.com",
            "\"Ada <ada@example.com>",
            "Ada (x <ada@example.com>",
            "ada@example.com (5\")",
            "=?utf-8?Q?ada@example.com?=",
            "Ada\u{1} <ada@example.com>",
        ] {
            assert_eq!(sole_address(value), Err(ParseError::Malformed), "{value}");
        }
        assert_eq!(
            sole_address(&format!("{} <ada@example.com>", "a".repeat(2 * 1024))),
            Err(ParseError::InputTooLarge)
        );
        let words = |count| format!("{}<ada@example.com>", "=?utf-8?Q?a?= ".repeat(count));
        assert_eq!(sole_address(&words(10)), ada);
        assert_eq!(sole_address(&words(11)), Err(ParseError::InputTooLarge));
    }

    #[test]
    fn bad_first_plain_text_is_undecodable_not_replaced_by_later_text() {
        for bad in [
            b"Content-Type: text/plain; charset=unknown-charset\n\nx".as_slice(),
            b"Content-Type: text/plain; charset=utf-8\n\n\xff",
            b"Content-Type: text/plain; charset=shift_jis\n\n\x81",
            b"Content-Transfer-Encoding: x-unknown\n\nx",
            b"Content-Transfer-Encoding: base64\n\n!!!!",
        ] {
            let parsed = parse(bad).unwrap();
            assert_eq!(parsed.body, None);
            assert_eq!(parsed.body_state, BodyState::Undecodable);
        }
        let raw = multipart(&[
            "Content-Type: text/plain; charset=unknown\r\n\nbad",
            "Content-Type: text/plain\r\n\nnot a fallback",
        ]);
        assert_eq!(
            parse(raw.as_bytes()).unwrap().body_state,
            BodyState::Undecodable
        );
    }

    #[test]
    fn body_cap_keeps_utf8_prefix_and_flags_once() {
        let prefix = "x".repeat(caps::BODY_BYTES - 1);
        let raw = format!("Content-Type: text/plain; charset=utf-8\n\n{prefix}😀trailing");
        let parsed = parse(raw.as_bytes()).unwrap();
        assert_eq!(parsed.body.as_deref(), Some(prefix.as_str()));
        assert_eq!(parsed.truncated, vec!["body"]);
        assert_eq!(parsed.body_state, BodyState::Ok);
        let escaped = format!("\n\n{}", "\n".repeat(caps::BODY_BYTES));
        assert_eq!(
            parse(escaped.as_bytes()).unwrap().body.unwrap().len(),
            caps::BODY_BYTES / 2
        );
    }

    #[test]
    fn nesting_and_size_limits_refuse_on_default_test_thread_stack() {
        // No larger thread is spawned: this executes on the harness's normal
        // test-thread stack, even though the input has ten thousand levels.
        let mut nested = String::new();
        for level in 0..10_000 {
            nested.push_str(&format!(
                "Content-Type: multipart/mixed; boundary=b{level}\r\n\r\n--b{level}\r\n"
            ));
        }
        nested.push_str("Content-Type: text/plain\r\n\r\nleaf");
        for level in (0..10_000).rev() {
            nested.push_str(&format!("\r\n--b{level}--\r\n"));
        }
        assert_eq!(parse(nested.as_bytes()), Err(ParseError::NestingTooDeep));
        let oversized = vec![b'x'; MAX_MESSAGE_BYTES + 1];
        assert_eq!(parse(&oversized), Err(ParseError::InputTooLarge));
    }

    #[test]
    fn malformed_multipart_and_part_count_are_bounded() {
        assert_eq!(
            parse(b"Content-Type: multipart/mixed\n\nx"),
            Err(ParseError::Malformed)
        );
        assert_eq!(
            parse(b"Content-Type: multipart/mixed; boundary=b\n\n--b\n\nx"),
            Err(ParseError::Malformed)
        );
        let parts = vec!["\r\nx"; MAX_MIME_PARTS];
        assert_eq!(
            parse(multipart(&parts).as_bytes()),
            Err(ParseError::TooManyParts)
        );
    }
}
