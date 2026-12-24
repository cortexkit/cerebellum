//! Whether the provider that received an email proved its sender, read from the
//! `Authentication-Results` headers (RFC 8601).
//!
//! A sender can put such a header into the email too, with any text in it, and a
//! provider doesn't always write or remove one. So the provider's name has to
//! stand on exactly one header, and anything that could be a second one means
//! that nothing is proven.
//!
//! This can't tell a forged header from a real one where the provider wrote none
//! at all: a sender's header then stands there alone and counts. So a proven
//! sender only leaves a warning off the card on which the person decides. It must
//! never let an answer go out without that card.

use crate::{caps, mime};

use super::named;

/// How a provider writes the results of its checks.
#[derive(Debug, Eq, PartialEq)]
struct Provider {
    /// The name on the header with its DMARC result.
    dmarc: &'static str,
    /// The names on the headers of the checks it makes before that one. A server
    /// adds its headers on top, so these stand below. One that a sender wrote is
    /// below all of them.
    earlier: &'static [&'static str],
}

/// The provider of an account. None for every one whose headers aren't known: a
/// header with another name could come from the sender.
fn provider(server: &str) -> Option<Provider> {
    let server = server.to_ascii_lowercase();
    // Emails received by Gmail, exported by Google, with this name:
    // `samples/google-takeout/takeout.mbox` in
    // https://github.com/GAM-team/got-your-back
    if server == "imap.gmail.com" {
        return Some(Provider {
            dmarc: "mx.google.com",
            earlier: &[],
        });
    }
    // Apple documents `imap.mail.me.com` (https://support.apple.com/102525).
    // Mail names the part of iCloud that holds the account, such as
    // `p42-imap.mail.me.com`. iCloud writes one header for each kind of check,
    // each with a name of its own. Received emails with these headers are in
    // the tests of Thunderbird for iOS (`mime-body-976C6A94.eml`):
    // https://github.com/thunderbird/thunderbird-ios
    if server == "imap.mail.me.com" || server.ends_with("-imap.mail.me.com") {
        return Some(Provider {
            dmarc: "dmarc.icloud.com",
            earlier: &["dkim-verifier.icloud.com", "spf.icloud.com"],
        });
    }
    None
}

/// Whether the provider behind `server` wrote that a DMARC check passed for
/// `domain`.
pub(super) fn proven(headers: &[mime::Header], server: &str, domain: &str) -> bool {
    let Some(provider) = provider(server) else {
        return false;
    };
    let mut dmarc = None;
    let mut earlier = Vec::new();
    for value in named(headers, "Authentication-Results") {
        let (tokens, complete) = read(value);
        let name = match tokens.iter().find(|token| **token != Token::Space) {
            Some(Token::Text(name) | Token::Quoted(name)) => name.to_ascii_lowercase(),
            // This could be one of the provider's own headers.
            _ => return false,
        };
        if name == provider.dmarc {
            if dmarc.is_some() {
                return false;
            }
            dmarc = Some(complete && passed(&tokens, domain));
        } else if provider.earlier.contains(&name.as_str()) {
            if dmarc.is_none() || earlier.contains(&name) {
                return false;
            }
            earlier.push(name);
        }
    }
    dmarc == Some(true) && earlier.len() == provider.earlier.len()
}

/// Whether a header says exactly once that DMARC passed, for this domain.
/// Anything in it that isn't understood counts as no.
fn passed(tokens: &[Token], domain: &str) -> bool {
    let mut parts = tokens.split(|token| *token == Token::Semicolon);
    let mut start = parts
        .next()
        .unwrap_or_default()
        .iter()
        .filter(|token| **token != Token::Space);
    // The name, then possibly the version of the header's format.
    let version = start.nth(1);
    if version.is_some_and(|version| *version != Token::Text("1".into())) || start.next().is_some()
    {
        return false;
    }
    let mut dmarc = None;
    for part in parts {
        let Some(check) = Check::read(part) else {
            return false;
        };
        let (method, version) = check.method.split_once('/').unwrap_or((check.method, "1"));
        if !method.eq_ignore_ascii_case("dmarc") {
            continue;
        }
        if version != "1" || dmarc.is_some() {
            return false;
        }
        dmarc = Some(check);
    }
    dmarc.is_some_and(|check| {
        check.result.eq_ignore_ascii_case("pass")
            && match check.properties.as_slice() {
                [] => true,
                [(name, value)] => {
                    name.eq_ignore_ascii_case("header.from") && value.eq_ignore_ascii_case(domain)
                }
                _ => false,
            }
    })
}

/// One check in the header, such as `dmarc=pass header.from=example.com`.
struct Check<'a> {
    method: &'a str,
    result: &'a str,
    properties: Vec<(&'a str, String)>,
}

impl<'a> Check<'a> {
    fn read(mut tokens: &'a [Token]) -> Option<Self> {
        let (method, result) = pair(&mut tokens)??;
        let [Token::Text(result)] = result else {
            return None;
        };
        let mut properties = Vec::new();
        while let Some(property) = pair(&mut tokens) {
            let (name, value) = property?;
            let named = name
                .split_once('.')
                .is_some_and(|(kind, name)| !kind.is_empty() && !name.is_empty());
            if !named && !name.eq_ignore_ascii_case("reason") {
                return None;
            }
            properties.push((name, text(value)));
        }
        Some(Self {
            method,
            result,
            properties,
        })
    }
}

type Pair<'a> = (&'a str, &'a [Token]);

/// Takes the next `name=value` from the front of `tokens`. None at the end,
/// `Some(None)` if something else stands there.
fn pair<'a>(tokens: &mut &'a [Token]) -> Option<Option<Pair<'a>>> {
    skip_space(tokens);
    let (first, rest) = tokens.split_first()?;
    *tokens = rest;
    let Token::Text(name) = first else {
        return Some(None);
    };
    skip_space(tokens);
    let Some((Token::Equals, rest)) = tokens.split_first() else {
        return Some(None);
    };
    *tokens = rest;
    skip_space(tokens);
    let end = tokens
        .iter()
        .position(|token| *token == Token::Space)
        .unwrap_or(tokens.len());
    let (value, rest) = tokens.split_at(end);
    *tokens = rest;
    Some(match value.first() {
        Some(Token::Text(_) | Token::Quoted(_)) => Some((name, value)),
        _ => None,
    })
}

fn skip_space(tokens: &mut &[Token]) {
    while let [Token::Space, rest @ ..] = tokens {
        *tokens = rest;
    }
}

/// A value as one text. Providers write an address with a `=` in it without
/// quotation marks.
fn text(value: &[Token]) -> String {
    value
        .iter()
        .map(|token| match token {
            Token::Text(text) | Token::Quoted(text) => text.as_str(),
            Token::Equals => "=",
            Token::Space | Token::Semicolon => " ",
        })
        .collect()
}

/// A piece of a header's value. A comment is read as a space.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum Token {
    Space,
    Semicolon,
    Equals,
    Text(String),
    /// Text in quotation marks, kept apart because it's never structure.
    Quoted(String),
}

/// The pieces of a header's value. The bool is false if the value is too long
/// or has a part that can't be read; the pieces before that part are returned.
pub(super) fn read(value: &str) -> (Vec<Token>, bool) {
    let mut tokens = Vec::new();
    if value.len() > caps::FREE_TEXT_BYTES {
        return (tokens, false);
    }
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        let token = match c {
            ' ' | '\t' => Token::Space,
            ';' => Token::Semicolon,
            '=' => Token::Equals,
            '(' if mime::skip_comment(&mut chars) => Token::Space,
            '"' => match mime::skip_quoted(&mut chars) {
                Some(quoted) => Token::Quoted(unquoted(quoted)),
                None => return (tokens, false),
            },
            '(' | ')' | '\\' => return (tokens, false),
            c if c.is_control() => return (tokens, false),
            c => {
                if let Some(Token::Text(text)) = tokens.last_mut() {
                    text.push(c);
                    continue;
                }
                Token::Text(c.into())
            }
        };
        tokens.push(token);
    }
    (tokens, true)
}

/// The text of a quoted string, given with its closing quotation mark.
fn unquoted(quoted: &str) -> String {
    let mut text = String::new();
    let mut chars = quoted.strip_suffix('"').unwrap_or(quoted).chars();
    while let Some(c) = chars.next() {
        text.extend(if c == '\\' { chars.next() } else { Some(c) });
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_servers_of_known_providers_have_a_name() {
        for (server, name) in [
            ("imap.gmail.com", Some("mx.google.com")),
            ("IMAP.gmail.com", Some("mx.google.com")),
            ("imap.mail.me.com", Some("dmarc.icloud.com")),
            ("p42-imap.mail.me.com", Some("dmarc.icloud.com")),
            ("imap.gmail.com.example.org", None),
            ("ximap.mail.me.com", None),
            ("p42-imap.mail.me.com.example.org", None),
            ("imap.example.com", None),
            ("", None),
        ] {
            assert_eq!(
                provider(server).map(|provider| provider.dmarc),
                name,
                "{server}"
            );
        }
    }

    #[test]
    fn dmarc_counts_only_as_one_plain_result_for_the_domain() {
        let passed = |checks: &str| {
            let value = format!("Authentication-Results: mx.google.com{checks}");
            let headers = mime::raw_headers(&value).unwrap();
            proven(&headers, "imap.gmail.com", "example.com")
        };
        for checks in [
            "; dmarc=pass",
            " 1; dmarc=pass",
            " (x) ; DMARC (x) = (x) Pass (p=NONE) header.from=Example.COM",
            ";dmarc/1=pass header.from=\"example.com\"",
            "; spf=fail smtp.mailfrom=a=b@example.org; dmarc=pass; dkim=none",
            "; dkim=fail reason=\"dmarc=fail; x\" header.b=\"a/b=\"; dmarc=pass",
        ] {
            assert!(passed(checks), "{checks}");
        }
        for checks in [
            "",
            ";",
            "; none",
            " 2; dmarc=pass",
            " x y; dmarc=pass",
            "x; dmarc=pass",
            "\"x\"; dmarc=pass",
            " dmarc=pass",
            "; dmarc=fail",
            "; dmarc=\"pass\"",
            "; \"dmarc\"=pass",
            "; dmarc=pass=fail",
            "; dmarc==pass",
            "; dmarc=passed",
            "; dmarc=pass/fail",
            "; dmarc/2=pass",
            "; dmarc=pass; dmarc=pass",
            "; dmarc=pass; dmarc/2=fail",
            "; dmarc=pass header.from=example.org",
            "; dmarc=pass header.from=sub.example.com",
            "; dmarc=pass header.from=",
            "; dmarc=pass header.from=example.com header.from=example.com",
            "; dmarc=pass smtp.mailfrom=example.com",
            "; dmarc=pass word",
            "; dmarc=pass; word",
            "; dmarc=pass (never closed",
            "; dmarc=pass )",
            "; dmarc=pass \"never closed",
            "; dmarc=pass\u{1}",
            "; spf=pass dmarc=pass",
            "; spf=none (dmarc=pass)",
            "; spf=none reason=\"; dmarc=pass\"",
            "; spf=none smtp.helo=dmarc=pass",
            "; =?utf-8?Q?dmarc=3Dpass?=",
        ] {
            assert!(!passed(checks), "{checks}");
        }
    }

    #[test]
    fn any_header_that_could_be_a_second_one_of_the_provider_proves_nothing() {
        let own = "Authentication-Results: mx.google.com; dmarc=pass";
        for (other, expected) in [
            ("Authentication-Results: mx.example.org; dmarc=fail", true),
            ("Authentication-Results: mx.example.org (x", true),
            ("X: y", true),
            ("Authentication-Results: mx.google.com (x", false),
            ("Authentication-Results: \"mx.google.com", false),
            ("Authentication-Results: MX.google.com; dmarc=pass", false),
            ("Authentication-Results: \"mx.google.com\"; none", false),
            ("Authentication-Results: (mx.google.com", false),
            ("Authentication-Results:", false),
        ] {
            for block in [format!("{other}\r\n{own}"), format!("{own}\r\n{other}")] {
                let headers = mime::raw_headers(&block).unwrap();
                let proven = proven(&headers, "imap.gmail.com", "example.com");
                assert_eq!(proven, expected, "{block}");
            }
        }
        let long = format!("Authentication-Results: {}", "x".repeat(16 * 1024 + 1));
        let headers = mime::raw_headers(&format!("{long}\r\n{own}")).unwrap();
        assert!(!proven(&headers, "imap.gmail.com", "example.com"));
    }

    #[test]
    fn an_icloud_result_counts_only_above_one_header_of_each_earlier_check() {
        let line = |check: &str| match check {
            "dmarc" => "Authentication-Results: dmarc.icloud.com; dmarc=pass".to_owned(),
            "dkim" => "Authentication-Results: dkim-verifier.icloud.com; dkim=none".to_owned(),
            other => format!("Authentication-Results: {other}.icloud.com; {other}=none"),
        };
        for (checks, expected) in [
            ("bimi arc dmarc dkim spf", true),
            ("dmarc spf dkim", true),
            ("dmarc", false),
            ("dmarc dkim", false),
            ("dmarc spf", false),
            // iCloud's own ones, and below them what a sender wrote.
            ("dkim spf dmarc", false),
            ("dkim spf dmarc dkim spf", false),
            ("spf dmarc dkim", false),
            ("dmarc dkim spf dmarc", false),
            ("dmarc dkim spf spf", false),
        ] {
            let lines: Vec<_> = checks.split(' ').map(line).collect();
            let headers = mime::raw_headers(&lines.join("\r\n")).unwrap();
            let proven = proven(&headers, "imap.mail.me.com", "example.com");
            assert_eq!(proven, expected, "{checks}");
        }
    }
}
