//! Apple Mail's decimal byte-count framing around an RFC 5322 message.

use crate::mime;

pub const MAX_EMLX_BYTES: usize = mime::MAX_MESSAGE_BYTES + 1024 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseError {
    InputTooLarge,
    InvalidFrame,
    Mime(mime::ParseError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Frame<'a> {
    pub message: &'a [u8],
    /// Opaque trailing Mail metadata, never passed to the MIME decoder.
    pub metadata: &'a [u8],
}

pub fn frame(input: &[u8]) -> Result<Frame<'_>, ParseError> {
    if input.len() > MAX_EMLX_BYTES {
        return Err(ParseError::InputTooLarge);
    }
    // The length line is decimal digits, then optional ASCII space padding
    // (Mail can pad the count so it can rewrite it in place), then an
    // optional CR, then LF. Nothing may come before the digits.
    let newline = input
        .iter()
        .take(32)
        .position(|b| *b == b'\n')
        .ok_or(ParseError::InvalidFrame)?;
    let line = input[..newline]
        .strip_suffix(b"\r")
        .unwrap_or(&input[..newline]);
    let count = line
        .iter()
        .rposition(|b| *b != b' ')
        .map_or(&line[..0], |last| &line[..=last]);
    if count.is_empty() || !count.iter().all(u8::is_ascii_digit) {
        return Err(ParseError::InvalidFrame);
    }
    let mut length = 0usize;
    for digit in count {
        length = length
            .checked_mul(10)
            .and_then(|n| n.checked_add(usize::from(digit - b'0')))
            .ok_or(ParseError::InvalidFrame)?;
    }
    if length > mime::MAX_MESSAGE_BYTES {
        return Err(ParseError::InputTooLarge);
    }
    if length == 0 {
        return Err(ParseError::InvalidFrame);
    }
    let content = &input[newline + 1..];
    let message = content.get(..length).ok_or(ParseError::InvalidFrame)?;
    Ok(Frame {
        message,
        metadata: &content[length..],
    })
}

pub fn parse(input: &[u8]) -> Result<mime::Message, ParseError> {
    mime::parse(frame(input)?.message).map_err(ParseError::Mime)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::items::{Address, BodyState};

    #[test]
    fn built_emlx_frames_bytes_and_parses_headers_and_mime_parts() {
        let message = concat!(
            "From: Ada <ada@example.test>\r\n",
            "To: bob@example.test\r\n",
            "Subject: Built fixture\r\n",
            "Content-Type: multipart/alternative; boundary=b\r\n\r\n",
            "--b\r\nContent-Type: text/html\r\n\r\n<p>HTML</p>\r\n",
            "--b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\ncafé 😀\r\n--b--\r\n"
        );
        let input = format!(
            "{}\n{message}<?xml version=\"1.0\"?><plist>not body</plist>",
            message.len()
        );
        let framed = frame(input.as_bytes()).unwrap();
        assert_eq!(framed.message, message.as_bytes());
        assert!(framed.metadata.starts_with(b"<?xml"));
        let decoded = parse(input.as_bytes()).unwrap();
        assert_eq!(decoded.subject.as_deref(), Some("Built fixture"));
        assert_eq!(
            decoded.from,
            Some(Address {
                name: Some("Ada".into()),
                address: "ada@example.test".into()
            })
        );
        assert!(decoded
            .headers
            .iter()
            .any(|h| h.name == "Subject" && h.value == "Built fixture"));
        assert_eq!(
            decoded
                .parts
                .iter()
                .map(|p| (p.parent, p.mime_type.as_str()))
                .collect::<Vec<_>>(),
            vec![
                (None, "multipart/alternative"),
                (Some(0), "text/html"),
                (Some(0), "text/plain")
            ]
        );
        assert_eq!(decoded.body.as_deref(), Some("café 😀"));
        assert_eq!(decoded.body_state, BodyState::Ok);
    }

    #[test]
    fn an_html_only_emlx_returns_text_converted_from_its_html() {
        // Many senders include no text/plain part; Mail's preview shows the
        // text of the HTML part, and so does the reader, marked as `html`.
        let message = concat!(
            "Subject: HTML only fixture\r\n",
            "Content-Type: multipart/related; boundary=r\r\n\r\n",
            "--r\r\nContent-Type: text/html; charset=iso-8859-1\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n\r\n",
            "<html><head><style>td {}</style></head><body><table><tr><td>Gr=FC=DFe</td>",
            "<td>&lt;fixture&gt;</td></tr></table></body></html>\r\n",
            "--r\r\nContent-Type: image/png; name=logo.png\r\n",
            "Content-Transfer-Encoding: base64\r\n\r\niVBORw0KGgo=\r\n--r--\r\n"
        );
        let input = format!("{}\n{message}<plist/>", message.len());
        let decoded = parse(input.as_bytes()).unwrap();
        assert_eq!(decoded.body.as_deref(), Some("Grüße <fixture>"));
        assert_eq!(decoded.body_state, BodyState::Html);
    }

    #[test]
    fn a_partial_message_with_its_attachment_left_out_parses_its_plain_text() {
        // Mail's `.partial.emlx` keeps an attachment part's headers, with the
        // size left on the server, and drops the part's content.
        let message = concat!(
            "Subject: Partial fixture\r\n",
            "Content-Type: multipart/mixed; boundary=\"Apple-Mail=_b\"\r\n\r\n",
            "--Apple-Mail=_b\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n\r\nkept text\r\n",
            "--Apple-Mail=_b\r\n",
            "Content-Disposition: attachment; filename=photo.jpg\r\n",
            "Content-Type: image/jpeg; name=photo.jpg\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "X-Apple-Content-Length: 2048\r\n\r\n\r\n",
            "--Apple-Mail=_b--\r\n"
        );
        let input = format!("{}\n{message}<plist/>", message.len());
        let decoded = parse(input.as_bytes()).unwrap();
        assert_eq!(decoded.body.as_deref(), Some("kept text"));
        assert_eq!(decoded.body_state, BodyState::Ok);
        assert_eq!(
            decoded
                .parts
                .iter()
                .map(|p| (p.mime_type.as_str(), p.excluded))
                .collect::<Vec<_>>(),
            vec![
                ("multipart/mixed", false),
                ("text/plain", false),
                ("image/jpeg", true)
            ]
        );
    }

    #[test]
    fn a_length_line_padded_with_trailing_spaces_frames_the_message() {
        let message = "Subject: x\n\nbody";
        for line in ["16  \n", "16          \n", "16 \r\n"] {
            let input = format!("{line}{message}<plist/>");
            let framed = frame(input.as_bytes()).unwrap();
            assert_eq!(framed.message, message.as_bytes(), "{line:?}");
            assert_eq!(framed.metadata, b"<plist/>", "{line:?}");
            assert_eq!(
                parse(input.as_bytes()).unwrap().body.as_deref(),
                Some("body")
            );
        }
        // Everything else on the line is still refused: leading spaces, signs,
        // tabs, other characters, a CR before the padding, spaces alone, a
        // count that overflows, and a count beyond the file.
        for line in [
            " 16\n",
            "  16  \n",
            "+16 \n",
            "-16 \n",
            "16\t\n",
            "16 \t\n",
            "1 6\n",
            "16 x\n",
            "16\r \n",
            "   \n",
            "18446744073709551616 \n",
            "17  \n",
        ] {
            let input = format!("{line}{message}");
            assert_eq!(
                frame(input.as_bytes()),
                Err(ParseError::InvalidFrame),
                "{line:?}"
            );
        }
    }

    #[test]
    fn truncated_and_garbled_framing_refuses_without_panicking() {
        for input in [
            b"".as_slice(),
            b"1",
            b"0\n",
            b"-1\nx",
            b"+1\nx",
            b"1x\nx",
            b"99\nx",
            b"18446744073709551616\nx",
        ] {
            assert!(frame(input).is_err());
        }
        let valid = b"13\nSubject: x\n\nx";
        for end in 0..valid.len() {
            assert!(frame(&valid[..end]).is_err());
        }
        assert!(frame(valid).is_ok());
        for byte in 0..=255u8 {
            let input = [byte, b'\n', 0xff];
            let _ = frame(&input);
            let _ = parse(&input);
        }
        assert_eq!(
            frame(format!("{}\n", mime::MAX_MESSAGE_BYTES + 1).as_bytes()),
            Err(ParseError::InputTooLarge)
        );
        assert_eq!(frame(b"1\r\nx").unwrap().message, b"x");
    }
}
