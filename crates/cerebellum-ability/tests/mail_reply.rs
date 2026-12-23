//! The examples that every program that answers an email shares, and the
//! subject of a reply against the check for an email's subject.

use cerebellum_ability::{
    app_command::{decode, AppCommand},
    mail_reply::{recipient, signs, subject, Sign, Unclear},
};
use serde::Deserialize;
use serde_json::json;

const EXAMPLES: &str = include_str!("vectors/mail-reply-v1/examples.json");

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Examples {
    format: String,
    version: u32,
    examples: Vec<Example>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Example {
    name: String,
    /// None when the mail source has no readable headers; `recipient` is then
    /// given in the example instead of read from the headers.
    headers: Option<String>,
    shown: String,
    own: String,
    server: String,
    answered: Option<bool>,
    recipient: Option<String>,
    refusal: Option<String>,
    signs: Option<Vec<String>>,
    decided_by: Vec<Option<String>>,
}

fn refusal(unclear: Unclear) -> &'static str {
    match unclear {
        Unclear::NotOneAddress => "not_one_address",
        Unclear::OwnAddress => "own_address",
        Unclear::NotWhatMailShows => "not_what_mail_shows",
        Unclear::Unreadable => "unreadable",
    }
}

fn word(sign: Sign) -> &'static str {
    match sign {
        Sign::Unchecked => "unchecked",
        Sign::NotProven => "not_proven",
        Sign::Automatic => "automatic",
        Sign::Answered => "answered",
    }
}

#[test]
fn every_example_has_its_recipient_and_signs() {
    let file: Examples = serde_json::from_str(EXAMPLES).unwrap();
    assert_eq!(
        (file.format.as_str(), file.version),
        ("mail-reply-examples", 1)
    );
    assert!(file.examples.len() >= 40);
    let mut wrong = Vec::new();
    for example in &file.examples {
        let call = match &example.headers {
            Some(headers) => {
                let found = recipient(headers, &example.shown, &example.own);
                let expected = match (&example.recipient, &example.refusal) {
                    (Some(address), None) => Ok(address.as_str()),
                    (None, Some(refusal)) => Err(refusal.as_str()),
                    _ => panic!("{}: a recipient or a refusal", example.name),
                };
                if found.as_deref().map_err(|unclear| refusal(*unclear)) != expected {
                    wrong.push(format!("{}: {found:?}", example.name));
                }
                let Ok(address) = expected else {
                    assert_eq!(example.signs, None, "{}", example.name);
                    assert!(example.decided_by.len() <= 1, "{}", example.name);
                    continue;
                };
                (Some(headers.as_str()), address)
            }
            None => {
                // Without readable headers the example names the recipient.
                assert!(example.refusal.is_none(), "{}", example.name);
                let address = example
                    .recipient
                    .as_deref()
                    .unwrap_or_else(|| panic!("{}: a recipient", example.name));
                (None, address)
            }
        };
        let (headers, address) = call;
        let found = signs(headers, &example.server, address, example.answered);
        let expected: Vec<&str> = example
            .signs
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(String::as_str)
            .collect();
        assert_eq!(
            example.decided_by.len(),
            expected.len(),
            "decided_by: {}",
            example.name
        );
        if found.iter().map(|sign| word(*sign)).collect::<Vec<_>>() != expected {
            wrong.push(format!(
                "{}: {found:?}, decided by {:?}",
                example.name, example.decided_by
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_subject_of_a_reply_passes_the_check_for_an_email() {
    let every_character: Vec<char> = (0..=0x2100)
        .chain(0xfe00..=0xffff)
        .chain(0x1_3400..=0x1_3460)
        .chain(0xe_0000..=0xe_0080)
        .filter_map(char::from_u32)
        .collect();
    let mut originals: Vec<String> = every_character
        .chunks(190)
        .map(|characters| characters.iter().collect())
        .collect();
    originals.extend(every_character.iter().map(char::to_string));
    originals.extend(["", " \t ", "re:", "\u{200d}", "Re: x"].map(str::to_owned));
    originals.push("\u{1f469}\u{200d}\u{1f4bb}".repeat(100));
    originals.push(format!("RE: {}", "\u{202e} ".repeat(300)));
    for original in originals {
        let subject = subject(&original);
        let request = json!({"to": ["ada@example.com"], "subject": subject, "body": "b"});
        let accepted = decode(AppCommand::MailSend, request.to_string().as_bytes());
        assert!(accepted.is_ok(), "{original:?} became {subject:?}");
    }
}
