//! The one email address a permission can be limited to.
//!
//! The saved permission, the card that asks for it and the mail command all
//! have to agree on what an address is, so the rule and the comparison live
//! here. This rule only keeps out text that a mail header, a list of recipients
//! or a script could read as something other than one address. The mail
//! commands' recipient grammar (`app_command::address_parts`) allows fewer
//! characters, so not every address valid here can be mailed through them.

pub mod incoming;
mod reply;

pub use reply::{Content, FullMailItem, Mail, MailItem};

/// The longest address a permission can name, in bytes.
pub const MAX_MAIL_ADDRESS_BYTES: usize = 100;

/// Whether `text` is one bare email address: at most
/// [`MAX_MAIL_ADDRESS_BYTES`] of printable ASCII with exactly one `@`,
/// something on both sides of it, and none of the characters that quote,
/// separate or wrap addresses. An apostrophe is an ordinary character of an
/// address: people have it in their name.
///
/// `*`, `%` and `?` are refused because a search or a script can read them as
/// a pattern that matches other addresses. `:`, `[` and `]` are refused
/// because they make a link (`mailto:`), a group or an address literal.
pub fn valid_mail_address(text: &str) -> bool {
    text.len() <= MAX_MAIL_ADDRESS_BYTES
        && text.bytes().all(|byte| {
            byte.is_ascii_graphic()
                && !matches!(byte, b'"' | b',' | b';' | b'<' | b'>' | b'(' | b')' | b'\\')
                && !matches!(byte, b'*' | b'%' | b'?' | b':' | b'[' | b']')
        })
        && text.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
}

/// Whether two addresses are the same one: equal without ASCII case. Nothing
/// else is normalised, so `a.b@` and `ab@`, or an address with a `+tag` and
/// one without, are different.
pub fn same_mail_address(first: &str, second: &str) -> bool {
    first.eq_ignore_ascii_case(second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_bare_address_of_at_most_100_bytes_is_valid() {
        let domain = "@example.com";
        let longest = format!("{}{domain}", "a".repeat(100 - domain.len()));
        assert_eq!(longest.len(), 100);
        for valid in [
            "a@b",
            "Ada.Lovelace+notes@Example.com",
            "x_y-z=!#$&/^`{|}~@example.com",
            // People have addresses with an apostrophe in their name.
            "grace.o'neil@example.com",
            "o'brien@example.com",
            &longest,
        ] {
            assert!(valid_mail_address(valid), "{valid}");
        }
        assert!(!valid_mail_address(&format!("a{longest}")));
    }

    #[test]
    fn anything_but_one_bare_address_is_refused() {
        for refused in [
            "",
            "@",
            "ada",
            "ada@",
            "@example.com",
            "ada@@example.com",
            "ada@home@example.com",
            " ada@example.com",
            "ada@example.com ",
            "ada@example.com\n",
            "ada\t@example.com",
            "ada\0@example.com",
            "ada\u{7f}@example.com",
            "ad\u{e4}@example.com",
            "ada@ex\u{e4}mple.com",
            "ada\u{a0}@example.com",
            // Patterns that could match other addresses.
            "*@example.com",
            "%@example.com",
            "?@example.com",
            "ada@*",
            // A link, a group, a relayed address and an address literal.
            "mailto:ada@example.com",
            "team:ada@example.com",
            "ada%evil.example@example.com",
            "ada@[192.0.2.1]",
        ] {
            assert!(!valid_mail_address(refused), "{refused:?}");
        }
        for character in [
            '"', ',', ';', '<', '>', '(', ')', '\\', '*', '%', '?', ':', '[', ']',
        ] {
            for refused in [
                format!("a{character}b@example.com"),
                format!("ab@example{character}.com"),
            ] {
                assert!(!valid_mail_address(&refused), "{refused}");
            }
        }
    }

    #[test]
    fn only_ascii_case_is_ignored_when_comparing() {
        assert!(same_mail_address("Ada@Example.com", "aDA@example.COM"));
        for other in [
            "ada+notes@example.com",
            "a.da@example.com",
            "ada@example.com.",
            "ada@example.com ",
            "ada@example.org",
        ] {
            assert!(!same_mail_address("ada@example.com", other), "{other}");
        }
    }
}
