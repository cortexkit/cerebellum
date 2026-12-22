//! Every way in which the text measurement gets a text into a message, as data.
//! `mail_lab.py text-names` lists the same names in the same order.

use crate::guard::ADDRESS;

/// The made-up person every message goes to. The mails to reply to come from
/// the same address.
pub const RECIPIENT: &str = "ada@example.com";
/// The account's address under a name that the account doesn't have, so that
/// the received mail shows whether changing the sender had an effect.
pub const OTHER_SENDER: &str = "Office Example <billing@example.com>";
/// One character, so that it is the only one, the first and the last.
pub const PLACEHOLDER: &str = "x";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Element {
    Paragraph,
    Word,
    Character,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    /// The product's own functions, from the account reading to the second
    /// reading of the finished message.
    Product,
    /// A new hidden message.
    Make,
    /// A new message that gets its subject and text while it is made.
    MakeWith {
        visible: bool,
    },
    Reply {
        window: bool,
    },
    /// Open a `mailto:` link, with the command of Mail's dictionary or with the
    /// event for a clicked link.
    Link {
        command: bool,
        /// Whether the link names the mail it answers.
        threaded: bool,
    },
    Sender(&'static str),
    Subject,
    To,
    Content,
    /// Set the content to [`PLACEHOLDER`].
    Placeholder,
    InsertFirst(Element),
    InsertLast(Element),
    /// Set the first element of this kind.
    SetFirst(Element),
    /// Set all elements of this kind.
    SetEvery(Element),
    /// Two seconds, in which a window can finish loading its text.
    Pause,
}

impl Act {
    /// Whether the message is of no use when this fails.
    pub fn puts_the_text_in(self) -> bool {
        matches!(
            self,
            Self::Content
                | Self::Placeholder
                | Self::InsertFirst(_)
                | Self::InsertLast(_)
                | Self::SetFirst(_)
                | Self::SetEvery(_)
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Send,
    /// Save it as a draft and send nothing.
    Save,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TextCase {
    pub name: &'static str,
    pub title: &'static str,
    pub acts: &'static [Act],
    pub end: End,
    /// Whether Mail is the app in front when the case starts. The run script
    /// brings either Mail or Finder there.
    pub mail_in_front: bool,
    /// Whether Mail's format for new messages is plain text meanwhile.
    pub plain: bool,
}

impl TextCase {
    /// Whether the case needs a mail in the inbox to answer.
    pub fn answers_a_mail(&self) -> bool {
        self.acts
            .iter()
            .any(|act| matches!(act, Act::Reply { .. } | Act::Link { threaded: true, .. }))
    }
}

const fn send(name: &'static str, title: &'static str, acts: &'static [Act]) -> TextCase {
    TextCase {
        name,
        title,
        acts,
        end: End::Send,
        mail_in_front: false,
        plain: false,
    }
}

const fn save(name: &'static str, title: &'static str, acts: &'static [Act]) -> TextCase {
    TextCase {
        end: End::Save,
        ..send(name, title, acts)
    }
}

use Act::{
    Content, InsertFirst, InsertLast, Link, Make, MakeWith, Pause, Placeholder, Product, Reply,
    Sender, SetEvery, SetFirst, Subject, To,
};
use Element::{Character, Paragraph, Word};

const MAILTO: &[Act] = &[
    Link {
        command: true,
        threaded: false,
    },
    Sender(OTHER_SENDER),
];
const GETURL: &[Act] = &[
    Link {
        command: false,
        threaded: false,
    },
    Sender(OTHER_SENDER),
];
const MAILTO_THREAD: &[Act] = &[
    Link {
        command: true,
        threaded: true,
    },
    Sender(ADDRESS),
];
const GETURL_THREAD: &[Act] = &[
    Link {
        command: false,
        threaded: true,
    },
    Sender(ADDRESS),
];
const MAKE_HIDDEN: &[Act] = &[MakeWith { visible: false }, Sender(ADDRESS), To];
const MAKE_VISIBLE: &[Act] = &[MakeWith { visible: true }, Sender(ADDRESS), To];
const PARAGRAPH: &[Act] = &[Make, Sender(ADDRESS), Subject, InsertLast(Paragraph), To];
const WORD: &[Act] = &[Make, Sender(ADDRESS), Subject, InsertLast(Word), To];
const CHARACTER: &[Act] = &[Make, Sender(ADDRESS), Subject, InsertLast(Character), To];
const REPLACE_PARAGRAPH: &[Act] = &[
    Make,
    Sender(ADDRESS),
    Subject,
    Placeholder,
    SetFirst(Paragraph),
    To,
];
const REPLACE_CHARACTERS: &[Act] = &[
    Make,
    Sender(ADDRESS),
    Subject,
    Placeholder,
    SetEvery(Character),
    To,
];
const REPLACE_CONTENT: &[Act] = &[Make, Sender(ADDRESS), Subject, Placeholder, Content, To];
const HIDDEN: Act = Reply { window: false };
const SHOWN: Act = Reply { window: true };

/// The likeliest answers come first, in case the run ends early. The cases that
/// change a setting of Mail come last.
pub const CASES: &[TextCase] = &[
    send("product", "the product's own sequence", &[Product]),
    save(
        "product-draft",
        "the product's own sequence, saved",
        &[Product],
    ),
    send("mailto", "Mail's command 'mailto' with a link", MAILTO),
    save(
        "mailto-draft",
        "Mail's command 'mailto' with a link, saved",
        MAILTO,
    ),
    send("geturl", "the event of a clicked mailto: link", GETURL),
    save(
        "geturl-draft",
        "the event of a clicked mailto: link, saved",
        GETURL,
    ),
    send(
        "mailto-wait",
        "Mail's command 'mailto' with a link, then wait before the next event",
        &[
            Link {
                command: true,
                threaded: false,
            },
            Pause,
            Sender(OTHER_SENDER),
        ],
    ),
    send(
        "reply-paragraph",
        "reply without a window, make a paragraph at the beginning",
        &[HIDDEN, InsertFirst(Paragraph)],
    ),
    send(
        "reply-window-paragraph",
        "reply with a window, make a paragraph at the beginning",
        &[SHOWN, InsertFirst(Paragraph)],
    ),
    send(
        "reply-wait-paragraph",
        "reply without a window, wait, make a paragraph at the beginning",
        &[HIDDEN, Pause, InsertFirst(Paragraph)],
    ),
    send(
        "reply-window-wait-paragraph",
        "reply with a window, wait, make a paragraph at the beginning",
        &[SHOWN, Pause, InsertFirst(Paragraph)],
    ),
    send(
        "reply-word",
        "reply without a window, make a word at the beginning",
        &[HIDDEN, InsertFirst(Word)],
    ),
    send(
        "reply-window-word",
        "reply with a window, make a word at the beginning",
        &[SHOWN, InsertFirst(Word)],
    ),
    send(
        "reply-character",
        "reply without a window, make a character at the beginning",
        &[HIDDEN, InsertFirst(Character)],
    ),
    send(
        "reply-window-character",
        "reply with a window, make a character at the beginning",
        &[SHOWN, InsertFirst(Character)],
    ),
    send(
        "reply-window-content",
        "reply with a window, set the content",
        &[SHOWN, Content],
    ),
    send("make-hidden", "make with subject and content", MAKE_HIDDEN),
    save(
        "make-hidden-draft",
        "make with subject and content, saved",
        MAKE_HIDDEN,
    ),
    send(
        "make-visible",
        "make with subject and content, visible",
        MAKE_VISIBLE,
    ),
    save(
        "make-visible-draft",
        "make with subject and content, visible, saved",
        MAKE_VISIBLE,
    ),
    send("paragraph", "make a paragraph at the end", PARAGRAPH),
    save(
        "paragraph-draft",
        "make a paragraph at the end, saved",
        PARAGRAPH,
    ),
    send("word", "make a word at the end", WORD),
    save("word-draft", "make a word at the end, saved", WORD),
    send("character", "make a character at the end", CHARACTER),
    save(
        "character-draft",
        "make a character at the end, saved",
        CHARACTER,
    ),
    send(
        "set-paragraph",
        "set paragraph 1 of the empty content",
        &[Make, Sender(ADDRESS), Subject, SetFirst(Paragraph), To],
    ),
    send(
        "set-characters",
        "set every character of the empty content",
        &[Make, Sender(ADDRESS), Subject, SetEvery(Character), To],
    ),
    send(
        "replace-paragraph",
        "set the content to one character, then set paragraph 1",
        REPLACE_PARAGRAPH,
    ),
    save(
        "replace-paragraph-draft",
        "set the content to one character, then set paragraph 1, saved",
        REPLACE_PARAGRAPH,
    ),
    send(
        "replace-characters",
        "set the content to one character, then set every character",
        REPLACE_CHARACTERS,
    ),
    save(
        "replace-characters-draft",
        "set the content to one character, then set every character, saved",
        REPLACE_CHARACTERS,
    ),
    send(
        "replace-content",
        "set the content to one character, then set it again",
        REPLACE_CONTENT,
    ),
    save(
        "replace-content-draft",
        "set the content to one character, then set it again, saved",
        REPLACE_CONTENT,
    ),
    send(
        "mailto-thread",
        "Mail's command 'mailto', the link names the mail it answers",
        MAILTO_THREAD,
    ),
    save(
        "mailto-thread-draft",
        "Mail's command 'mailto', the link names the mail it answers, saved",
        MAILTO_THREAD,
    ),
    send(
        "geturl-thread",
        "the event of a clicked link, the link names the mail it answers",
        GETURL_THREAD,
    ),
    save(
        "geturl-thread-draft",
        "the event of a clicked link, the link names the mail it answers, saved",
        GETURL_THREAD,
    ),
    TextCase {
        mail_in_front: true,
        ..send(
            "front-product",
            "the product's own sequence while Mail is in front",
            &[Product],
        )
    },
    TextCase {
        mail_in_front: true,
        ..send(
            "front-mailto",
            "Mail's command 'mailto' while Mail is in front",
            MAILTO,
        )
    },
    TextCase {
        mail_in_front: true,
        ..send(
            "front-reply",
            "reply without a window, make a paragraph, while Mail is in front",
            &[HIDDEN, InsertFirst(Paragraph)],
        )
    },
    TextCase {
        plain: true,
        ..send(
            "plain-product",
            "the product's own sequence while new messages are plain text",
            &[Product],
        )
    },
    TextCase {
        plain: true,
        ..save(
            "plain-product-draft",
            "the product's own sequence while new messages are plain text, saved",
            &[Product],
        )
    },
];

/// What the product sets after it has made a message, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProductField {
    Sender,
    Subject,
    Content,
    Recipient,
    NoSignature,
}

pub const PRODUCT_FIELDS: [ProductField; 5] = [
    ProductField::Sender,
    ProductField::Subject,
    ProductField::Content,
    ProductField::Recipient,
    ProductField::NoSignature,
];

pub fn find(name: &str) -> Option<&'static TextCase> {
    CASES.iter().find(|case| case.name == name)
}

pub fn subject(name: &str) -> String {
    format!("Invoice for {name}")
}

/// A link that starts a message, as RFC 6068 writes it. `answers` is the
/// message id of the mail it answers.
pub fn link(subject: &str, text: &str, answers: Option<&str>) -> String {
    let text = text.replace('\n', "\r\n");
    let mut link = format!(
        "mailto:{RECIPIENT}?subject={}&body={}",
        encoded(subject),
        encoded(&text)
    );
    if let Some(id) = answers {
        let id = id.trim().trim_start_matches('<').trim_end_matches('>');
        let references = format!("<earlier-1@example.com> <{id}>");
        link += &format!(
            "&In-Reply-To={}&References={}",
            encoded(&format!("<{id}>")),
            encoded(&references)
        );
    }
    link
}

fn encoded(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cases::reply_text;

    const LAB: &str = include_str!("../../../../scripts/desk/mail-speed/mail_lab.py");
    const PRODUCT: &str = include_str!("../../src/ability_use/host_command/mail.rs");

    /// The entries of the lab's table, each with whether it has a mail to answer.
    fn lab_cases() -> Vec<(&'static str, bool)> {
        let table = LAB.split_once("\nTEXT_CASES = {\n").unwrap().1;
        let table = table.split_once("\n}\n").unwrap().0;
        table
            .lines()
            .map(|line| {
                let line = line.strip_prefix("    \"").unwrap();
                let (name, mail) = line.split_once("\": ").unwrap();
                (name, mail != "None,")
            })
            .collect()
    }

    #[test]
    fn the_made_up_server_knows_the_same_cases_in_the_same_order() {
        let ours: Vec<_> = CASES
            .iter()
            .map(|case| (case.name, case.answers_a_mail()))
            .collect();
        assert_eq!(lab_cases(), ours);
        for case in CASES {
            assert_eq!(find(case.name), Some(case));
            assert_eq!(case.name.ends_with("-draft"), case.end == End::Save);
        }
        assert_eq!(find("other"), None);
    }

    #[test]
    fn each_case_makes_one_message_first() {
        let makes = |act: &Act| {
            matches!(
                act,
                Product | Make | MakeWith { .. } | Reply { .. } | Link { .. }
            )
        };
        for case in CASES {
            assert!(makes(&case.acts[0]), "{}", case.name);
            assert!(!case.acts[1..].iter().any(makes), "{}", case.name);
        }
    }

    #[test]
    fn a_reply_gets_its_text_directly_or_after_a_wait_and_not_after_another_event() {
        for case in CASES {
            if let [Reply { .. }, rest @ ..] = case.acts {
                assert!(
                    matches!(rest, [act] | [Pause, act] if act.puts_the_text_in()),
                    "{}",
                    case.name
                );
            }
        }
    }

    #[test]
    fn the_first_case_is_the_products_and_a_changed_setting_comes_last() {
        assert_eq!((CASES[0].name, CASES[0].acts), ("product", &[Product][..]));
        let first_plain = CASES.iter().position(|case| case.plain).unwrap();
        assert!(CASES[first_plain..].iter().all(|case| case.plain));
    }

    /// The probe calls the product's own functions, so the events are the same.
    /// Their order is written down here a second time and can differ.
    #[test]
    fn the_product_still_sets_its_fields_in_this_order() {
        let body = PRODUCT.split_once("fn make_and_set(").unwrap().1;
        let body = body.split_once("\n    fn ").unwrap().0;
        let found: Vec<_> = body
            .split("Set::")
            .skip(1)
            .map(|rest| rest.split(|c: char| !c.is_alphanumeric()).next().unwrap())
            .collect();
        let ours = PRODUCT_FIELDS.map(|field| match field {
            ProductField::Sender => "Sender",
            ProductField::Subject => "Subject",
            ProductField::Content => "Content",
            ProductField::Recipient => "Recipient",
            ProductField::NoSignature => "SignatureNone",
        });
        assert_eq!(found, ours);
        let construct = PRODUCT.split_once("fn construct(").unwrap().1;
        let construct = construct.split_once("\n    fn ").unwrap().0;
        let steps = ["make_and_set(", "read_back(", "reread_accounts("];
        let at = steps.map(|step| construct.find(step).unwrap());
        assert!(at.is_sorted());
    }

    #[test]
    fn a_link_carries_the_text_in_utf_8_with_encoded_line_breaks() {
        assert_eq!(
            link("Für A&B", "ü und €.\nZwei", None),
            "mailto:ada@example.com?subject=F%C3%BCr%20A%26B\
             &body=%C3%BC%20und%20%E2%82%AC.%0D%0AZwei"
        );
        let whole = link("Invoice", &reply_text("mailto"), None);
        assert!(whole.is_ascii());
        assert!(!whole.contains(['\r', '\n', ' ']));
    }

    #[test]
    fn a_link_names_the_mail_it_answers_with_or_without_brackets() {
        for id in ["<reply-1.s7@example.com>", "reply-1.s7@example.com"] {
            assert!(link("Invoice", "Text", Some(id)).ends_with(
                "&In-Reply-To=%3Creply-1.s7%40example.com%3E\
                 &References=%3Cearlier-1%40example.com%3E%20%3Creply-1.s7%40example.com%3E"
            ));
        }
    }
}
