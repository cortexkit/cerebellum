//! Emails made to keep the parser busy, and real ones that come close to its
//! limits.

use std::{
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use mailparse::MailHeaderMap;

use super::{fields, parse_uncut, Budget, Message, ParseError};
use crate::items::BodyState;

/// The size up to which a whole email is read for a Fonso.
const LARGEST: usize = 4 * 1024 * 1024;
/// Each email here takes far less than a second, also on a busy computer without
/// optimization. Without the limits they take minutes to days.
const PATIENCE: Duration = Duration::from_secs(10);

/// Fails instead of waiting for a parser that doesn't come back.
fn read(email: impl Into<Vec<u8>>) -> Result<Message, ParseError> {
    let email = email.into();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        // Nobody listens any more once the test gave up waiting.
        let _ = done.send(parse_uncut(&email, None));
    });
    result.recv_timeout(PATIENCE).expect("the parser hangs")
}

/// Every `=?` makes the parser look at every `?=`, and none of them ends a word.
fn words_without_an_end(bytes: usize) -> String {
    let count = bytes / 6;
    format!("{}{}", " =?".repeat(count), "?=x".repeat(count))
}

fn folded(piece: &str, bytes: usize) -> String {
    let line = piece.repeat(900 / piece.len());
    format!("{line}\r\n ").repeat(bytes / (line.len() + 3))
}

/// As the header of the email itself, and as the header of a part.
fn both_places(header: &str) -> [String; 2] {
    [
        format!("{header}\r\n\r\ntext"),
        format!(
            "Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n{header}\r\n\r\ntext\r\n--b--"
        ),
    ]
}

#[test]
fn a_field_that_nobody_needs_costs_nothing_and_changes_nothing() {
    for field in ["X-Long", "References", "Content-Description"] {
        for value in [
            words_without_an_end(LARGEST),
            folded(" =?", LARGEST / 2) + &folded("?=x", LARGEST / 2),
            folded(";aaaaa*0*=", LARGEST),
        ] {
            for email in both_places(&format!("{field}: {value}")) {
                let message = read(email).unwrap();
                assert_eq!(message.body.as_deref(), Some("text"));
                assert_eq!(message.body_state, BodyState::Ok);
            }
        }
    }
}

#[test]
fn a_needed_field_far_beyond_real_mail_is_refused_at_once() {
    for value in [
        words_without_an_end(LARGEST),
        // The largest that one line, and then one whole field, may be.
        words_without_an_end(31 * 1024),
        folded(" =?", LARGEST / 2) + &folded("?=x", LARGEST / 2),
        format!("{}x", "=?utf-8?Q?a?=\r\n ".repeat(2_001)),
        "x".repeat(33 * 1024),
        folded("x", 129 * 1024),
    ] {
        for email in both_places(&format!("Content-Type: {value}")) {
            assert_eq!(read(email), Err(ParseError::Malformed));
        }
        for field in ["Subject", "From", "To", "Cc"] {
            let email = format!("{field}: {value}\r\n\r\ntext");
            assert_eq!(read(email), Err(ParseError::Malformed), "{field}");
        }
    }
    let encoded_semicolons = "=?utf-8?Q?=3Ba*0*=3D=3Ba*0*=3D=3Ba*0*=3D=3Ba*0*=3D?=\r\n ";
    for value in [
        folded(";aaaaa*0*=", LARGEST),
        "text/plain".to_owned() + &";a=b".repeat(101),
        encoded_semicolons.repeat(26),
    ] {
        for field in ["Content-Type", "Content-Disposition"] {
            for email in both_places(&format!("{field}: {value}")) {
                assert_eq!(read(email), Err(ParseError::Malformed), "{field}");
            }
        }
    }
}

/// Each field stays below every limit of its own.
#[test]
fn many_large_fields_together_end_soon_too() {
    let repeated = |field: &str| field.repeat(LARGEST / field.len()) + "\r\ntext";
    let words = |starts: usize, ends: usize| {
        let filler = "x".repeat(32 * 1024 - 100 - 3 * (starts + ends));
        let (starts, ends) = (" =?".repeat(starts), "?=x".repeat(ends));
        repeated(&format!("To: {filler}{starts}{ends}\r\n"))
    };
    for (starts, ends) in [(100, 200), (10, 10_000), (2_000, 0), (1, 1)] {
        let _ = read(words(starts, ends));
    }
    // The parser misjudges where a word ends behind longer characters.
    let shifted = format!(
        "To: {}{}\r\n",
        "\u{e4}".repeat(9_000),
        "=?a?= ".repeat(1_500)
    );
    assert_eq!(read(repeated(&shifted)), Err(ParseError::Malformed));

    let parameters: String = (0..100).map(|n| format!(";a{n}*0*=")).collect();
    let part =
        format!("--b\r\nContent-Type: a{parameters}\r\nContent-Disposition: a{parameters}\r\n\r\n");
    let parts = part.repeat(2_000);
    let email = format!("Content-Type: multipart/mixed; boundary=b\r\n\r\n{parts}--b--");
    assert_eq!(read(email).unwrap().parts.len(), 2_001);
}

#[test]
fn a_hostile_text_ends_soon_too() {
    for piece in [
        "<", "</", "&#", "&", "<!--", "<script>", "</script", "<a '", "=", "=3D", "\r\n",
    ] {
        for (kind, transfer) in [
            ("html", "quoted-printable"),
            ("html", "8bit"),
            ("plain", "base64"),
        ] {
            let text = piece.repeat(LARGEST / piece.len());
            let header =
                format!("Content-Type: text/{kind}\r\nContent-Transfer-Encoding: {transfer}");
            assert!(read(format!("{header}\r\n\r\n{text}")).is_ok());
        }
    }
}

#[test]
fn behind_its_deadline_the_parser_gives_up() {
    let email = b"Subject: a\r\n\r\ntext";
    let over = Some(Instant::now());
    assert_eq!(parse_uncut(email, over), Err(ParseError::Malformed));
    let later = Some(Instant::now() + PATIENCE);
    assert!(parse_uncut(email, later).is_ok());
}

#[test]
fn large_real_mail_stays_within_the_limits() {
    let name =
        |n: usize| format!("=?utf-8?Q?=C3=84da_{n}?= =?utf-8?Q?=C3=96z?= <r{n}@example.com>");
    let recipients: Vec<_> = (0..600).map(name).collect();
    let on_one_line: Vec<_> = (0..300).map(name).collect();
    let references: String = (0..5_000).map(|n| format!(" <{n}@example.com>")).collect();
    // 255 characters of three bytes each.
    let pieces: String = (0..43)
        .map(|n| {
            format!(
                ";\r\n filename*{n}*={}{}",
                if n == 0 { "utf-8''" } else { "" },
                "%E3%81%82".repeat(6)
            )
        })
        .collect();
    let email = format!(
        "Received: x\r\nReferences:{references}\r\nTo: {}\r\nCc: {}\r\nSubject: Hello\r\n\
         Content-Type: multipart/mixed; boundary=b\r\n\r\n\
         --b\r\n\r\ntext\r\n--b\r\nContent-Disposition: attachment{pieces}\r\n\r\n\r\n--b--",
        recipients.join(",\r\n "),
        on_one_line.join(", "),
    );
    let message = read(email).unwrap();
    assert_eq!((message.to.len(), message.cc.len()), (600, 300));
    let last = &message.to[599];
    assert_eq!(last.name.as_deref(), Some("\u{c4}da 599\u{d6}z"));
    assert_eq!(last.address, "r599@example.com");
    assert_eq!(message.body.as_deref(), Some("text"));
    let file_name = message.parts[2].file_name.as_deref();
    assert_eq!(file_name, Some("\u{3042}".repeat(43 * 6).as_str()));
}

/// What is taken out of a header block is what the parser itself finds in it.
#[test]
fn every_form_of_a_header_block_is_split_as_the_parser_splits_it() {
    let needed = [
        "Content-Type",
        "Content-Disposition",
        "Content-Transfer-Encoding",
        "Subject",
        "From",
        "To",
        "Cc",
    ];
    for block in [
        "",
        "\n",
        "\r\n",
        "\r",
        "\rSubject: a",
        " Subject: a\n",
        "\tSubject: a\nSubject: b\n",
        "Subject",
        "Subject\nTo: a",
        "Subject\n To: a",
        "Subject\r\n\r\nTo: a",
        "Subject:",
        "Subject:\n",
        "Subject:\r\n a\r\n\r\nbody",
        "Subject : a\nSUBJECT:b\nsubject:c\n\n",
        "Subject: a\n b\n\tc\n \n d\nTo: e\n\nCc: f",
        "Subject: a\r\n \r\n\r\nbody",
        "Subject: a\rb\r\nX: Cc: c\r\n To: d\r\n\r\n",
        ": a\nTo: b\nTo: c\nCc: d\nCc: e\nFrom: f\nFrom: g",
        "no field\nContent-Type: a; b=c\nContent-Type: d\n\n",
        "Content-Type: a\n\r\nbody",
        "X: \u{e4}\nSubject: \u{e4}\n\n",
    ] {
        let expected = mailparse::parse_headers(block.as_bytes());
        let found = fields::read(block.as_bytes(), true, &mut Budget::new(None));
        let Ok((expected, body)) = expected else {
            assert_eq!(found.err(), Some(ParseError::Malformed), "{block:?}");
            continue;
        };
        let (found, found_body) = found.unwrap();
        assert_eq!(found_body, body, "{block:?}");
        for field in needed {
            let of = |headers: &Vec<mailparse::MailHeader<'_>>| match field {
                "From" | "To" | "Cc" => headers.get_all_values(field),
                _ => headers.get_first_value(field).into_iter().collect(),
            };
            assert_eq!(of(&found), of(&expected), "{field} of {block:?}");
        }
    }
}
