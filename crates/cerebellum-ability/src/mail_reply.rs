//! What a reply takes from the headers of the email it answers: the address it
//! goes to, its subject, and what the person is told about the email.
//!
//! Everything here is written by a stranger, and the headers of one email can
//! mean different things to different programs. A header that isn't clear never
//! leads to a guess: the email can't be answered, or the person is warned.

mod checked;

use crate::{
    app_command::{address_eq, address_parts, clean_subject, MAX_SUBJECT_SCALARS},
    mail_address::same_mail_address,
    mime::{self, Header},
};
use checked::{read, Token};

/// Why the original names no one to answer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Unclear {
    /// There isn't exactly one `From` header with exactly one address.
    NotOneAddress,
    /// The email comes from the address it came to.
    OwnAddress,
    /// Mail shows another sender than the header names.
    NotWhatMailShows,
    /// The headers or the `From` header can't be read with certainty, or the
    /// address is none that an email can be sent to from here.
    Unreadable,
}

/// The one address a reply goes to.
///
/// `headers` are the email's headers as received, `shown` is what Mail shows as
/// the sender (`Ada <ada@example.com>` or only the address), `own` the address
/// the email came to. `Reply-To` and `Sender` are never used, because Mail
/// doesn't show them as the sender.
pub fn recipient(headers: &str, shown: &str, own: &str) -> Result<String, Unclear> {
    let headers = mime::raw_headers(headers).map_err(|_| Unclear::Unreadable)?;
    let mut from = named(&headers, "From");
    let (Some(from), None) = (from.next(), from.next()) else {
        return Err(Unclear::NotOneAddress);
    };
    let address = mime::sole_address(from)
        .map_err(|_| Unclear::Unreadable)?
        .ok_or(Unclear::NotOneAddress)?;
    if address_parts(&address).is_none() {
        return Err(Unclear::Unreadable);
    }
    if same_mail_address(&address, own) {
        return Err(Unclear::OwnAddress);
    }
    // A name can contain a `<`, so the last one begins the address.
    let shown = shown.trim();
    let shown = shown
        .strip_suffix('>')
        .and_then(|text| text.rsplit_once('<'))
        .map_or(shown, |(_, address)| address.trim());
    if !address_eq(shown, &address) {
        return Err(Unclear::NotWhatMailShows);
    }
    Ok(address)
}

/// The subject of the reply, always one that the check for an email's subject
/// accepts. `original` is the subject as Mail shows it, already decoded.
///
/// It never begins or ends with a space, so that a mail program that trims a
/// subject doesn't change the one the person approved.
pub fn subject(original: &str) -> String {
    let text = clean_subject(original);
    let text = text.trim();
    let is_reply = text
        .get(..3)
        .is_some_and(|start| start.eq_ignore_ascii_case("re:"));
    let start = if is_reply { "" } else { "Re: " };
    let subject: String = start
        .chars()
        .chain(text.chars())
        .take(MAX_SUBJECT_SCALARS)
        .collect();
    // The cut can fall behind a joiner, which then joins nothing.
    clean_subject(&subject).trim_end().to_owned()
}

/// Something the card says about the original. One email can call for several.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Sign {
    /// It couldn't be checked: the headers can't be read, or it isn't known
    /// whether the email was answered already.
    Unchecked,
    /// The provider's check for the sender didn't pass.
    NotProven,
    /// A header or the sender's name says a program sent it.
    Automatic,
    /// It is known to be answered already.
    Answered,
}

/// Everything that applies to the original, in a fixed order: `Answered`, then
/// `Unchecked` or `NotProven` (never both), then `Automatic`.
///
/// `Automatic` needs readable headers, even when it comes from the sender's
/// name. `NotProven` is left out whenever `Unchecked` is given: one says the
/// check couldn't be made, the other that it was made and didn't pass.
///
/// `headers` are the email's headers as received (None if they can't be read),
/// `server` is the server name of the account that holds the email,
/// `recipient` the address from [`recipient`], and `answered` whether the email
/// is known to be answered already (None if that can't be found out).
pub fn signs(
    headers: Option<&str>,
    server: &str,
    recipient: &str,
    answered: Option<bool>,
) -> Vec<Sign> {
    let mut signs = Vec::new();
    if answered == Some(true) {
        signs.push(Sign::Answered);
    }
    let headers = headers.map(mime::raw_headers).and_then(Result::ok);
    let parts = address_parts(recipient);
    if headers.is_none() || answered.is_none() || parts.is_none() {
        signs.push(Sign::Unchecked);
    }
    if let Some(headers) = &headers {
        let proven = parts
            .filter(|_| answered.is_some())
            .is_some_and(|(_, domain)| checked::proven(headers, server, domain));
        if !signs.contains(&Sign::Unchecked) && !proven {
            signs.push(Sign::NotProven);
        }
        if automatic(headers) || parts.is_some_and(|(local, _)| automatic_name(local)) {
            signs.push(Sign::Automatic);
        }
    }
    signs
}

/// The values of all headers with this name, the topmost first.
fn named<'a>(headers: &'a [Header], name: &'a str) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |header| header.name.eq_ignore_ascii_case(name))
        .map(|header| header.value.as_str())
}

/// Whether a header says that a program or a mailing list sent the email.
fn automatic(headers: &[Header]) -> bool {
    let has = |name| named(headers, name).next().is_some();
    // Something may follow the word, as in `auto-replied; owner=ada`. A value
    // that can't be read has no word and so isn't `no`.
    let word = |value: &str| match read(value) {
        (tokens, true) => match tokens.into_iter().find(|token| *token != Token::Space) {
            Some(Token::Text(word)) => word.to_ascii_lowercase(),
            _ => String::new(),
        },
        _ => String::new(),
    };
    named(headers, "Auto-Submitted").any(|value| word(value) != "no")
        || named(headers, "Precedence").any(|value| {
            matches!(
                word(value).as_str(),
                "bulk" | "list" | "junk" | "auto_reply"
            )
        })
        || ["List-Id", "List-Post", "List-Unsubscribe"]
            .into_iter()
            .any(has)
        || named(headers, "Return-Path").any(no_return)
}

/// Whether a `Return-Path` is empty: no one is told when the email can't be
/// delivered, because a program sent it.
fn no_return(value: &str) -> bool {
    let (tokens, complete) = read(value);
    let mut text = String::new();
    for token in tokens {
        match token {
            Token::Space => {}
            Token::Text(part) => text.push_str(&part),
            _ => return false,
        }
    }
    complete && (text.is_empty() || text == "<>")
}

/// Whether the part before the `@` is a usual name of an automatic sender.
fn automatic_name(local: &str) -> bool {
    let name = local.replace(['.', '-', '_'], "").to_ascii_lowercase();
    matches!(name.as_str(), "donotreply" | "mailerdaemon" | "postmaster")
        || name.starts_with("noreply")
        || name.starts_with("bounce")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_command::MailDraft;

    const HEADERS: &str = concat!(
        "Authentication-Results: mx.google.com; dmarc=pass header.from=example.com\r\n",
        "From: Ada <ada@example.com>\r\n",
    );
    const GOOGLE: &str = "imap.gmail.com";
    const ADA: &str = "ada@example.com";

    #[test]
    fn a_plain_personal_email_needs_no_note() {
        assert_eq!(signs(Some(HEADERS), GOOGLE, ADA, Some(false)), vec![]);
    }

    #[test]
    fn unchecked_excludes_not_proven_and_automatic_needs_readable_headers() {
        assert_eq!(
            signs(Some(HEADERS), GOOGLE, ADA, None),
            vec![Sign::Unchecked]
        );
        for (headers, recipient, answered) in [
            (None, ADA, Some(false)),
            (Some(""), ADA, Some(false)),
            (Some("no header"), ADA, Some(false)),
            (Some(HEADERS), "ada", Some(false)),
        ] {
            let found = signs(headers, GOOGLE, recipient, answered);
            assert_eq!(found, vec![Sign::Unchecked], "{headers:?} {recipient}");
        }
        assert_eq!(
            signs(Some("no header"), GOOGLE, ADA, Some(true)),
            vec![Sign::Answered, Sign::Unchecked]
        );
        // Neither a sender's name nor an unknown provider adds a note when the
        // headers themselves can't be read.
        assert_eq!(
            signs(None, "imap.example.net", "noreply@example.com", Some(true)),
            vec![Sign::Answered, Sign::Unchecked]
        );
    }

    #[test]
    fn every_sign_that_applies_stands_in_order() {
        use Sign::{Answered, Automatic, NotProven, Unchecked};
        let listed = format!("List-Id: <news.example.com>\r\n{HEADERS}");
        let unknown = "imap.example.net";
        for (headers, server, recipient, answered, expected) in [
            (Some(HEADERS), GOOGLE, ADA, Some(true), vec![Answered]),
            (Some(HEADERS), unknown, ADA, Some(false), vec![NotProven]),
            // An account at an unknown provider whose email was answered.
            (
                Some(HEADERS),
                unknown,
                ADA,
                Some(true),
                vec![Answered, NotProven],
            ),
            (
                Some(listed.as_str()),
                GOOGLE,
                ADA,
                Some(false),
                vec![Automatic],
            ),
            (
                Some(listed.as_str()),
                GOOGLE,
                ADA,
                Some(true),
                vec![Answered, Automatic],
            ),
            (
                Some(listed.as_str()),
                unknown,
                ADA,
                Some(false),
                vec![NotProven, Automatic],
            ),
            (
                Some(listed.as_str()),
                unknown,
                ADA,
                Some(true),
                vec![Answered, NotProven, Automatic],
            ),
            (
                Some(listed.as_str()),
                unknown,
                ADA,
                None,
                vec![Unchecked, Automatic],
            ),
            (
                Some(HEADERS),
                unknown,
                "noreply@example.com",
                Some(false),
                vec![NotProven, Automatic],
            ),
        ] {
            assert_eq!(
                signs(headers, server, recipient, answered),
                expected,
                "{answered:?}"
            );
        }
    }

    #[test]
    fn automatic_names_match_without_separators_and_case() {
        for local in [
            "noreply",
            "No-Reply",
            "no.reply+ticket",
            "do_not_reply",
            "MAILER-DAEMON",
            "postmaster",
            "bounce",
            "bounces",
            "bounce-123",
        ] {
            assert!(automatic_name(local), "{local}");
        }
        for local in ["ada", "reply", "norbert", "postmasters", "a-noreply"] {
            assert!(!automatic_name(local), "{local}");
        }
    }

    #[test]
    fn automatic_headers_are_read_without_comments_and_parameters() {
        let automatic = |line: &str| automatic(&mime::raw_headers(line).unwrap());
        for line in [
            "Auto-Submitted: auto-generated",
            "Auto-Submitted: auto-replied; owner=ada",
            "Auto-Submitted: (no) auto-replied",
            "Auto-Submitted: (no",
            "Auto-Submitted:",
            "Auto-Submitted: no\nAuto-Submitted: auto-replied",
            "Precedence: Bulk",
            "precedence: list (x)",
            "Precedence: junk",
            "Precedence: auto_reply",
            "List-Id: <x.example.org>",
            "List-Post: NO",
            "List-Unsubscribe:",
            "Return-Path: <>",
            "Return-path: < > (x)",
            "Return-Path:",
        ] {
            assert!(automatic(line), "{line}");
        }
        for line in [
            "Auto-Submitted: No (x)",
            "Precedence: first-class",
            "Return-Path: <ada@example.com>",
            "Return-Path: <\"\"@example.com>",
            "X-List-Id: x",
        ] {
            assert!(!automatic(line), "{line}");
        }
    }

    #[test]
    fn a_reply_subject_starts_with_one_re_and_is_cut() {
        for (original, expected) in [
            ("Invoice", "Re: Invoice"),
            ("Re: Invoice", "Re: Invoice"),
            ("RE:Invoice", "RE:Invoice"),
            ("  re: Invoice ", "re: Invoice"),
            ("AW: Invoice", "Re: AW: Invoice"),
            ("Report", "Re: Report"),
            ("", "Re:"),
            ("\r\n", "Re:"),
            ("R\u{e9}: x", "Re: R\u{e9}: x"),
            ("a\r\nBcc: x\u{2028}b\u{202e}c", "Re: a  Bcc: x b c"),
        ] {
            assert_eq!(subject(original), expected, "{original:?}");
        }
        assert_eq!(subject(&"\u{e4}".repeat(300)).chars().count(), 200);
        // The cut falls directly behind a space.
        let cut = subject(&format!("{} b", "a".repeat(195)));
        assert_eq!(cut, format!("Re: {}", "a".repeat(195)));
    }

    /// Otherwise a stranger could write an email that can't be answered.
    #[test]
    fn a_reply_subject_is_always_one_that_can_be_sent() {
        let family = "\u{1f469}\u{200d}\u{1f467}";
        for (original, expected) in [
            (
                format!("{family} \u{2764}\u{fe0f}"),
                format!("Re: {family} \u{2764}\u{fe0f}"),
            ),
            (
                "\u{845b}\u{e0100}\u{fe00} x\u{200d}".into(),
                "Re: \u{845b} x".into(),
            ),
            ("\u{3164}\u{2800}".into(), "Re:".into()),
            // The rest of a row of marks goes, but not from a Burmese word.
            (
                format!("a{} b", "\u{338}".repeat(190)),
                format!("Re: a{} b", "\u{338}".repeat(4)),
            ),
            ("မျှော်လင့်".into(), "Re: မျှော်လင့်".into()),
            // Blanks that nobody can tell from a space become one, and a long row
            // becomes shorter.
            (
                "a\u{2003}b\u{a0}c\u{a0}\u{a0}d \u{3000}e".into(),
                "Re: a b\u{a0}c  d  e".into(),
            ),
            (
                format!("a{}b", " ".repeat(100)),
                format!("Re: a{}b", " ".repeat(40)),
            ),
            // A place for a line break goes where the script needs none.
            (
                "ที่\u{200b}นี่ foo\u{200b}bar".into(),
                "Re: ที่\u{200b}นี่ foobar".into(),
            ),
        ] {
            assert_eq!(subject(&original), expected);
        }
        let parts = [
            family,
            "1\u{fe0f}\u{20e3}",
            "\u{645}\u{200c}\u{631}",
            "\u{fe0f}\u{202e}",
            "🏴\u{e0067}\u{e0062}\u{e0065}\u{e006e}\u{e0067}\u{e007f}",
            "\u{647}\u{200d}.",
            "\u{e35}\u{e48}\u{200b}\u{e19}",
            "\u{a0}\u{2003}x",
            "x\u{a0}",
            "\u{3000}\u{3000}",
            "\u{301}\u{34f}\u{302}",
            "a\u{103b}\u{103e}\u{1031}\u{102c}\u{103a}",
            "a\u{1031}\u{103a}\u{103b}\u{301}\u{200d}\u{103a}",
            "\u{645}\u{64b}\u{200d}\u{ad}\u{645}",
        ];
        for (part, before) in parts
            .iter()
            .flat_map(|part| (0..12).map(move |at| (part, at)))
        {
            let original = format!("{}{}", "x".repeat(before), part.repeat(100));
            let subject = subject(&original);
            let sent = MailDraft::new(None, &["ada@example.com"], &subject, "b");
            assert!(sent.is_ok(), "{subject:?}");
        }
    }
}
