//! What each case of the reply measurement does, as data. The names are also
//! those of the mails that `mail_lab.py load-replies` puts into the inbox.

use crate::guard::ADDRESS;

const SENDER: &str = "ada@example.com";
/// An address that the made-up account doesn't have.
const FOREIGN: &str = "team@example.com";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Mail's `reply` to the mail of this case.
    Reply,
    /// A new message, for comparison.
    Make,
    Subject(&'static str),
    AddTo(&'static str),
    /// Set the reply text as the content.
    Text,
    /// One second.
    Pause,
    Sender(&'static str),
    /// Change the address of the first recipient.
    ChangeTo(&'static str),
    /// Remove all recipients and add this one.
    ReplaceTo(&'static str),
    /// Try to give the message a header.
    Header,
    /// List the properties an outgoing message has.
    Properties,
    ReadBack,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Case {
    pub name: &'static str,
    pub title: &'static str,
    pub steps: &'static [Step],
    /// Whether the app's name is asked all the time meanwhile.
    pub ask_name: bool,
    /// Whether the server is told not to take the message.
    pub undeliverable: bool,
}

const fn case(name: &'static str, title: &'static str, steps: &'static [Step]) -> Case {
    Case {
        name,
        title,
        steps,
        ask_name: false,
        undeliverable: false,
    }
}

use Step::{
    AddTo, ChangeTo, Header, Make, Pause, Properties, ReadBack, ReplaceTo, Reply, Sender, Subject,
    Text,
};

pub const CASES: &[Case] = &[
    case("1", "reply, set the text, send", &[Reply, Text, ReadBack]),
    case(
        "2a",
        "set the text, then wait one second",
        &[Reply, Text, ReadBack, Pause, ReadBack],
    ),
    case(
        "2b",
        "wait one second, then set the text",
        &[Reply, Pause, ReadBack, Text, ReadBack],
    ),
    case(
        "2c",
        "set the text, wait one second, set it again",
        &[Reply, Text, Pause, Text, ReadBack],
    ),
    case(
        "3a",
        "Reply-To differs from From: the recipient Mail chooses",
        &[Reply, ReadBack, Text, ReadBack],
    ),
    case(
        "3b",
        "Reply-To differs from From: change the recipient's address to From",
        &[Reply, ChangeTo(SENDER), Text, ReadBack],
    ),
    case(
        "3c",
        "Reply-To differs from From: remove the recipient and add From",
        &[Reply, ReplaceTo(SENDER), Text, ReadBack],
    ),
    case(
        "4",
        "a mail to two people with a Cc",
        &[Reply, ReadBack, Text, ReadBack],
    ),
    case(
        "5a",
        "set the sender to the account's address",
        &[Reply, Text, Sender(ADDRESS), ReadBack],
    ),
    case(
        "5b",
        "set the sender to an address the account doesn't have",
        &[Reply, Text, Sender(FOREIGN), ReadBack],
    ),
    case(
        "5c",
        "the original was sent to an address the account doesn't have",
        &[Reply, ReadBack, Text, ReadBack],
    ),
    case(
        "6a",
        "a new message instead of a reply",
        &[
            Make,
            Subject("Re: Invoice 1012"),
            AddTo(SENDER),
            Text,
            ReadBack,
            Properties,
            Header,
        ],
    ),
    case(
        "6b",
        "a header on a reply",
        &[Reply, Text, ReadBack, Header],
    ),
    case("7a", "the subject begins with Re:", SUBJECT_STEPS),
    case("7b", "the subject begins with AW:", SUBJECT_STEPS),
    case("7c", "the subject is empty", SUBJECT_STEPS),
    case(
        "7d",
        "the subject has an umlaut and an emoji",
        SUBJECT_STEPS,
    ),
    Case {
        ask_name: true,
        ..case("10", "the app's name asked meanwhile", SUBJECT_STEPS)
    },
    Case {
        undeliverable: true,
        ..case(
            "8a",
            "the outgoing server refuses the recipient",
            SUBJECT_STEPS,
        )
    },
    Case {
        undeliverable: true,
        ..case("8b", "the outgoing server can't be reached", SUBJECT_STEPS)
    },
];
const SUBJECT_STEPS: &[Step] = &[Reply, Text, ReadBack];

pub fn find(name: &str) -> Option<&'static Case> {
    CASES.iter().find(|case| case.name == name)
}

/// The text of the reply. Its last line tells the messages of a run apart.
pub fn reply_text(name: &str) -> String {
    format!("Thank you for the invoice.\nSecond line with ü and €.\n\nAnswer for case {name}.")
}

/// Whether Mail names the mail of this case with `message_id`.
pub fn is_original(name: &str, message_id: &str) -> bool {
    message_id
        .trim()
        .trim_start_matches('<')
        .strip_prefix("reply-")
        .and_then(|rest| rest.strip_prefix(name))
        .is_some_and(|rest| rest.starts_with(".s"))
}

/// What a content that Mail reports holds: exactly the reply text, whether the
/// reply text is somewhere in it, and whether the original's text is.
pub fn content_notes(name: &str, content: &str) -> String {
    let content = content.replace("\r\n", "\n").replace('\r', "\n");
    let text = reply_text(name);
    let yes = |value| if value { "yes" } else { "no" };
    format!(
        "exactly the text that was set: {}; holds it: {}; quotes the original: {}",
        yes(content == text),
        yes(content.contains(&text)),
        yes(content.contains(&format!("Original text for case {name}."))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAB: &str = include_str!("../../../../scripts/desk/mail-speed/mail_lab.py");

    #[test]
    fn the_made_up_server_has_the_mail_of_each_case_in_the_same_order() {
        let table = LAB.split_once("REPLY_MAILS = {\n").unwrap().1;
        let table = table.split_once("\n}\n").unwrap().0;
        let names: Vec<_> = table
            .lines()
            .filter_map(|line| line.strip_prefix("    \"")?.split_once("\": {"))
            .map(|(name, _)| name)
            .collect();
        assert_eq!(
            names,
            CASES.iter().map(|case| case.name).collect::<Vec<_>>()
        );
        for case in CASES {
            assert_eq!(find(case.name), Some(case));
        }
        assert_eq!(find("9"), None);
    }

    #[test]
    fn each_case_makes_one_message_first_and_sets_its_text() {
        for case in CASES {
            assert!(matches!(case.steps[0], Reply | Make), "{}", case.name);
            assert!(!case.steps[1..]
                .iter()
                .any(|step| matches!(step, Reply | Make)));
            assert!(case.steps.contains(&Text), "{}", case.name);
            assert!(case.steps.contains(&ReadBack), "{}", case.name);
        }
    }

    #[test]
    fn both_programs_know_the_same_marks() {
        assert!(LAB.contains("return \"Answer for case %s.\" % name"));
        assert!(LAB.contains("return \"Original text for case %s.\" % name"));
        assert!(LAB.contains("return \"<reply-%s.s%d@example.com>\" % (name, seed)"));
        assert!(is_original("3a", "reply-3a.s7@example.com"));
        assert!(is_original("1", "<reply-1.s7@example.com>"));
        assert!(!is_original("1", "reply-10.s7@example.com"));
        assert!(!is_original("3a", "small.000001.s7@example.com"));
    }

    #[test]
    fn a_content_is_compared_whatever_its_line_breaks_are() {
        let text = reply_text("1").replace('\n', "\r");
        assert!(content_notes("1", &text).starts_with("exactly the text that was set: yes"));
        let quoting = format!("{text}\r\r> Original text for case 1.\r");
        assert_eq!(
            content_notes("1", &quoting),
            "exactly the text that was set: no; holds it: yes; quotes the original: yes"
        );
        assert!(content_notes("1", "").ends_with("holds it: no; quotes the original: no"));
    }
}
