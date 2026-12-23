//! What a Fonso gets of one mail sent to its address.
//!
//! The limits and the meaning of `body_state` and `truncated` are those of the
//! Mail ability's items. The members differ: no mailbox and no flag, but the
//! number of attachments and their names.

use serde::Serialize;

use crate::{
    caps,
    items::{Address, BodyState},
};

/// The largest whole number every JSON reader keeps exact.
const MAX_SAFE_INTEGER: i64 = (1 << 53) - 1;

/// The facts of one mail as Mail reports them, before any limit.
pub struct Mail {
    pub id: String,
    pub received_second: i64,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: Option<String>,
    pub read: bool,
    /// Counts every attachment, named or not.
    pub attachments: usize,
}

/// The parts of a mail only `messages.get` returns, before any limit.
pub struct Content {
    pub body: Option<String>,
    pub body_state: BodyState,
    /// Attachments without a name aren't in here.
    pub attachment_names: Vec<String>,
}

/// An item of `messages.list`.
#[derive(Debug, Serialize)]
pub struct MailItem {
    id: String,
    date_ms: Option<i64>,
    from: Option<Address>,
    to: Vec<Address>,
    cc: Vec<Address>,
    subject: Option<String>,
    read: bool,
    attachments: usize,
    truncated: Vec<&'static str>,
}

/// The item of `messages.get`.
#[derive(Debug, Serialize)]
pub struct FullMailItem {
    #[serde(flatten)]
    mail: MailItem,
    body: Option<String>,
    body_state: BodyState,
    attachment_names: Vec<String>,
}

fn mark(truncated: &mut Vec<&'static str>, member: &'static str, cut: bool) {
    if cut {
        truncated.push(member);
    }
}

impl From<Mail> for MailItem {
    fn from(mail: Mail) -> Self {
        let mut item = Self {
            id: mail.id,
            date_ms: mail
                .received_second
                .checked_mul(1000)
                .filter(|ms| (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(ms)),
            from: mail.from,
            to: mail.to,
            cc: mail.cc,
            subject: mail.subject,
            read: mail.read,
            attachments: mail.attachments,
            truncated: Vec::new(),
        };
        let cuts = &mut item.truncated;
        mark(cuts, "from", caps::optional_address(&mut item.from));
        mark(cuts, "to", caps::addresses(&mut item.to));
        mark(cuts, "cc", caps::addresses(&mut item.cc));
        mark(cuts, "subject", caps::free_text(&mut item.subject));
        item
    }
}

impl FullMailItem {
    pub fn new(mail: Mail, content: Content) -> Self {
        let mut item = Self {
            mail: mail.into(),
            body: content.body.filter(|_| content.body_state.has_text()),
            body_state: content.body_state,
            attachment_names: content.attachment_names,
        };
        let cuts = &mut item.mail.truncated;
        let body_cut = caps::optional_string(&mut item.body, caps::BODY_BYTES);
        mark(cuts, "body", body_cut);
        let names_cut = caps::entries(&mut item.attachment_names);
        mark(cuts, "attachment_names", names_cut);
        item
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::{
        items::{Item, MailMessage, MailSummary},
        package::{parse_builtin, HOST_BUILTINS, MAIL_ADDRESS},
    };

    fn mail() -> Mail {
        Mail {
            id: "opaque".into(),
            received_second: 1_700_000_000,
            from: Some(address("Ada", "ada@example.com")),
            to: vec![address("Billing", "billing@example.com")],
            cc: vec![],
            subject: Some("Invoice".into()),
            read: false,
            attachments: 0,
        }
    }

    fn content(names: Vec<String>) -> Content {
        Content {
            body: Some("Text".into()),
            body_state: BodyState::Ok,
            attachment_names: names,
        }
    }

    fn address(name: &str, address: &str) -> Address {
        Address {
            name: Some(name.into()),
            address: address.into(),
        }
    }

    /// Checks the reply against the schema the ability declares.
    fn checked(operation: &str, reply: Value) -> Value {
        let builtin = HOST_BUILTINS
            .iter()
            .find(|builtin| builtin.name == MAIL_ADDRESS)
            .unwrap();
        let package = parse_builtin(builtin.manifest).unwrap();
        package
            .operation_schemas(operation)
            .unwrap()
            .output()
            .validate(&reply, None)
            .unwrap_or_else(|error| panic!("{operation}: {error:?}"));
        reply
    }

    fn listed(mail: Mail) -> Value {
        checked("messages.list", json!({"items": [MailItem::from(mail)]}))["items"][0].clone()
    }

    fn read(mail: Mail, content: Content) -> Value {
        let item = FullMailItem::new(mail, content);
        checked("messages.get", json!({"item": item}))["item"].clone()
    }

    #[test]
    fn a_small_mail_is_returned_whole() {
        let summary = json!({
            "id": "opaque", "date_ms": 1_700_000_000_000_i64,
            "from": {"name": "Ada", "address": "ada@example.com"},
            "to": [{"name": "Billing", "address": "billing@example.com"}], "cc": [],
            "subject": "Invoice", "read": false, "attachments": 0, "truncated": [],
        });
        assert_eq!(listed(mail()), summary);
        let mut full = summary;
        full["body"] = json!("Text");
        full["body_state"] = json!("ok");
        full["attachment_names"] = json!([]);
        assert_eq!(read(mail(), content(vec![])), full);
    }

    #[test]
    fn a_received_time_outside_the_safe_integers_is_null() {
        for (received_second, date_ms) in [
            (9_007_199_254_740, json!(9_007_199_254_740_000_i64)),
            (9_007_199_254_741, Value::Null),
            (-9_007_199_254_741, Value::Null),
            (i64::MAX, Value::Null),
        ] {
            let mail = Mail {
                received_second,
                ..mail()
            };
            assert_eq!(listed(mail)["date_ms"], date_ms);
        }
    }

    /// The shared members are compared with what the Mail ability makes of the
    /// same mail, so that its limits and marks can't drift from these.
    #[test]
    fn shared_members_are_cut_and_marked_as_in_the_mail_ability() {
        let long = |text: &str| text.repeat(300_000);
        let entry = address(&long("n"), &long("a"));
        let big = || Mail {
            from: Some(entry.clone()),
            to: vec![address("\"", "b@example.com"); 257],
            cc: vec![entry.clone(); 256],
            subject: Some(long("\n")),
            ..mail()
        };
        let same = |ours: Value, mut item: Item| {
            item.normalize().unwrap();
            let theirs = serde_json::to_value(item).unwrap();
            for (member, value) in theirs.as_object().unwrap() {
                match member.as_str() {
                    "mailbox" | "flagged" => assert!(ours.get(member).is_none()),
                    _ => assert_eq!(&ours[member], value, "{member}"),
                }
            }
            theirs["truncated"].clone()
        };
        let expected = big();
        let truncated = same(
            listed(big()),
            Item::MailSummary(MailSummary {
                id: expected.id.clone(),
                mailbox: "mailbox".into(),
                date_ms: Some(expected.received_second * 1000),
                from: expected.from.clone(),
                to: expected.to.clone(),
                cc: expected.cc.clone(),
                subject: expected.subject.clone(),
                read: Some(false),
                ..Default::default()
            }),
        );
        assert_eq!(truncated, json!(["from", "to", "cc", "subject"]));

        for body_state in [
            BodyState::Ok,
            BodyState::Html,
            BodyState::NoText,
            BodyState::NotDownloaded,
            BodyState::Undecodable,
        ] {
            let content = Content {
                body: Some(long("b")),
                body_state,
                attachment_names: vec![],
            };
            let truncated = same(
                read(big(), content),
                Item::MailMessage(MailMessage {
                    id: expected.id.clone(),
                    mailbox: "mailbox".into(),
                    date_ms: Some(expected.received_second * 1000),
                    from: expected.from.clone(),
                    to: expected.to.clone(),
                    cc: expected.cc.clone(),
                    subject: expected.subject.clone(),
                    read: Some(false),
                    body: Some(long("b")),
                    body_state,
                    ..Default::default()
                }),
            );
            let body_cut = truncated.as_array().unwrap().contains(&json!("body"));
            assert_eq!(body_cut, body_state.has_text());
        }
    }

    #[test]
    fn attachments_are_all_counted_and_at_most_256_are_named() {
        let named = |count: usize, names: Vec<String>| {
            let mail = Mail {
                attachments: count,
                ..mail()
            };
            read(mail, content(names))
        };
        let names: Vec<_> = (0..257).map(|n| format!("file-{n}.pdf")).collect();

        let item = named(257, names.clone());
        assert_eq!(item["attachments"], 257);
        assert_eq!(item["attachment_names"], json!(names[..256]));
        assert_eq!(item["truncated"], json!(["attachment_names"]));

        let item = named(256, names[..256].to_vec());
        assert_eq!(item["attachment_names"], json!(names[..256]));
        assert_eq!(item["truncated"], json!([]));

        // The other 255 have no name. That isn't a cut.
        let item = named(257, vec!["a.pdf".into(), "b.pdf".into()]);
        assert_eq!(item["attachments"], 257);
        assert_eq!(item["attachment_names"], json!(["a.pdf", "b.pdf"]));
        assert_eq!(item["truncated"], json!([]));
    }

    #[test]
    fn an_attachment_name_is_cut_at_256_serialized_bytes() {
        for (name, kept, cut) in [
            ("n".repeat(256), "n".repeat(256), false),
            ("n".repeat(257), "n".repeat(256), true),
            // A quote takes two bytes in JSON.
            ("\"".repeat(129), "\"".repeat(128), true),
            (format!("{}é", "n".repeat(255)), "n".repeat(255), true),
        ] {
            let item = read(
                Mail {
                    attachments: 1,
                    ..mail()
                },
                content(vec![name]),
            );
            assert_eq!(item["attachment_names"], json!([kept]));
            let truncated = if cut {
                json!(["attachment_names"])
            } else {
                json!([])
            };
            assert_eq!(item["truncated"], truncated);
        }
    }
}
