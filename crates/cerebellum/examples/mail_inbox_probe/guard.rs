//! Decides whether the probe may send. It says yes only when Mail itself has
//! just confirmed that everything is made up and stays on this computer.

use std::time::Duration;

use crate::decode::{self, shape, Value};

/// The only address Mail may have. It is fixed here rather than an argument,
/// so that no command line can point the probe at a real account.
pub const ADDRESS: &str = "billing@example.com";
/// Where `mail_lab.py` takes outgoing mail.
pub const SMTP_HOST: &str = "127.0.0.1";
pub const SMTP_PORT: i64 = 11025;

/// Restart Mail before a step would bring the count to 40 messages. This
/// leaves room before Mail starts refusing commands from other programs.
pub fn has_room(messages: u32, more: u32) -> bool {
    messages.saturating_add(more) < 40
}

/// What was read directly before the decision. `None` stands for a question
/// that Mail didn't answer.
pub struct Facts {
    pub virtual_machine: bool,
    /// The ids of all accounts, and the addresses of the first.
    pub account_ids: Option<Value>,
    pub account_addresses: Option<Value>,
    /// The outgoing server that the account uses.
    pub account_host: Option<Value>,
    pub account_port: Option<Value>,
    /// Every outgoing server Mail knows, because it may try another one.
    pub every_host: Option<Value>,
    pub every_port: Option<Value>,
}

/// Who one outgoing message comes from and goes to.
pub struct Envelope {
    pub sender: Option<Value>,
    pub to: Option<Value>,
    pub cc: Option<Value>,
    pub bcc: Option<Value>,
}

/// Proof that the checks passed for one message. Only [`may_send`] makes one,
/// and sending uses it up.
pub struct Permit(());

pub fn only_the_made_up_account(ids: &Value, addresses: Option<&Value>) -> bool {
    let addresses = addresses.and_then(decode::addresses).unwrap_or_default();
    decode::texts(ids, 1).is_ok()
        && matches!(&addresses[..], [only] if only.eq_ignore_ascii_case(ADDRESS))
}

/// Whether macOS holds an event back until a person answers its question about
/// the permission. Mail then never gets the event, so nothing answers it and
/// Mail does next to nothing, while a Mail that is only slow works all the time.
pub fn held_back(unanswered_for: Duration, mail_worked: Option<Duration>) -> bool {
    mail_worked.is_some_and(|worked| worked < unanswered_for / 20)
}

/// Everything except the message's own addresses. A refusal never quotes an address or a
/// server it didn't expect, since that could be a person's own.
pub fn surroundings(facts: &Facts) -> Result<(), String> {
    if !facts.virtual_machine {
        return Err("this is not a virtual machine".into());
    }
    let ids = known(&facts.account_ids, "the accounts")?;
    if !only_the_made_up_account(ids, facts.account_addresses.as_ref()) {
        return Err(format!("{ADDRESS} is not the only account"));
    }
    let host = known(&facts.account_host, "the account's outgoing server")?;
    if !ours(host) {
        return Err("the account's outgoing server is not the made-up one".into());
    }
    let port = known(&facts.account_port, "the port of the outgoing server")?;
    if !our_port(port) {
        return Err(format!(
            "the port of the outgoing server is not {SMTP_PORT}"
        ));
    }
    let hosts = known(&facts.every_host, "the list of outgoing servers")?;
    let ports = known(&facts.every_port, "the ports of the outgoing servers")?;
    match (hosts, ports) {
        (Value::List(hosts), Value::List(ports))
            if !hosts.is_empty()
                && hosts.len() == ports.len()
                && hosts.iter().all(ours)
                && ports.iter().all(our_port) =>
        {
            Ok(())
        }
        _ => Err("Mail knows another outgoing server than the made-up one".into()),
    }
}

pub fn may_send(facts: &Facts, envelope: &Envelope) -> Result<Permit, String> {
    surroundings(facts)?;
    let sender = known(&envelope.sender, "the sender")?;
    let address = decode::text(sender).ok_or_else(|| format!("the sender is {}", shape(sender)))?;
    if !made_up(plain_address(&address)) {
        return Err("the sender is outside example.com".into());
    }
    let mut to_count = 0;
    for (field, list) in [
        ("To", &envelope.to),
        ("Cc", &envelope.cc),
        ("Bcc", &envelope.bcc),
    ] {
        let list = known(list, &format!("the {field} recipients"))?;
        let addresses = decode::addresses(list)
            .ok_or_else(|| format!("the {field} recipients are {}", shape(list)))?;
        if !addresses.iter().all(|address| made_up(address)) {
            return Err(format!("a {field} recipient is outside example.com"));
        }
        if field == "To" {
            to_count = addresses.len();
        }
    }
    if to_count == 0 {
        return Err("the message has no To recipient".into());
    }
    Ok(Permit(()))
}

fn known<'a>(value: &'a Option<Value>, name: &str) -> Result<&'a Value, String> {
    value
        .as_ref()
        .ok_or_else(|| format!("{name} could not be read"))
}

fn ours(host: &Value) -> bool {
    decode::text(host).as_deref() == Some(SMTP_HOST)
}

fn our_port(port: &Value) -> bool {
    decode::int(port) == Some(SMTP_PORT)
}

/// The address of a sender that Mail shows with a name, as `Name <address>`.
fn plain_address(sender: &str) -> &str {
    let inside = sender.trim().strip_suffix('>');
    let inside = inside.and_then(|rest| rest.rsplit_once('<'));
    inside.map_or(sender.trim(), |(_, address)| address)
}

/// A plain address at example.com or a domain below it.
fn made_up(address: &str) -> bool {
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b".-_+'".contains(&byte);
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    let domain = domain.to_ascii_lowercase();
    !local.is_empty()
        && local.bytes().chain(domain.bytes()).all(plain)
        && (domain == "example.com" || domain.ends_with(".example.com"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::Reply;

    const LAB: &str = include_str!("../../../../scripts/desk/mail-speed/mail_lab.py");

    fn reply(kind: &[u8; 4], bytes: &[u8]) -> Reply {
        Reply {
            kind: *kind,
            bytes: bytes.to_vec(),
            items: Vec::new(),
        }
    }

    fn list(items: Vec<Reply>) -> Option<Value> {
        let kind = *b"list";
        let bytes = Vec::new();
        Some(Reply { kind, bytes, items }.value())
    }

    fn texts(items: &[&str]) -> Option<Value> {
        list(
            items
                .iter()
                .map(|text| reply(b"utf8", text.as_bytes()))
                .collect(),
        )
    }

    fn text(text: &str) -> Option<Value> {
        Some(reply(b"utf8", text.as_bytes()).value())
    }

    fn port(port: i32) -> Reply {
        reply(b"long", &port.to_ne_bytes())
    }

    fn good() -> Facts {
        Facts {
            virtual_machine: true,
            account_ids: texts(&["A-1"]),
            account_addresses: texts(&["Billing@Example.com"]),
            account_host: text("127.0.0.1"),
            account_port: Some(port(11025).value()),
            every_host: texts(&["127.0.0.1"]),
            every_port: list(vec![port(11025)]),
        }
    }

    fn to(addresses: &[&str]) -> Envelope {
        Envelope {
            sender: text("Billing Example <billing@example.com>"),
            to: texts(addresses),
            cc: texts(&[]),
            bcc: texts(&[]),
        }
    }

    fn refusal(change: impl FnOnce(&mut Facts, &mut Envelope)) -> String {
        let (mut facts, mut recipients) = (good(), to(&["ada@example.com"]));
        assert!(may_send(&facts, &recipients).is_ok());
        change(&mut facts, &mut recipients);
        may_send(&facts, &recipients).err().expect("a refusal")
    }

    #[test]
    fn the_guard_expects_the_server_of_the_kit() {
        assert!(LAB.contains(&format!("\nHOST = \"{SMTP_HOST}\"\n")));
        assert!(LAB.contains(&format!("\nSMTP_PORT = {SMTP_PORT}\n")));
        assert!(LAB.contains(&format!("\nADDRESS = \"{ADDRESS}\"\n")));
    }

    #[test]
    fn only_a_mail_that_rests_without_answering_means_that_macos_asks() {
        let waited = Duration::from_secs(20);
        assert!(held_back(waited, Some(Duration::ZERO)));
        assert!(held_back(waited, Some(Duration::from_millis(900))));
        assert!(!held_back(waited, Some(Duration::from_secs(1))));
        assert!(!held_back(waited, Some(Duration::from_secs(19))));
        assert!(!held_back(waited, None));
    }

    #[test]
    fn a_real_computer_is_refused() {
        assert!(refusal(|facts, _| facts.virtual_machine = false).contains("virtual"));
    }

    #[test]
    fn any_other_account_is_refused_without_naming_it() {
        for (ids, addresses) in [
            (texts(&["A-1", "A-2"]), texts(&[ADDRESS])),
            (texts(&[]), texts(&[ADDRESS])),
            (texts(&["A-1"]), texts(&["me@private.test"])),
            (texts(&["A-1"]), texts(&[ADDRESS, "me@private.test"])),
            (texts(&["A-1"]), None),
            (Some(Value::Missing), texts(&[ADDRESS])),
        ] {
            let text = refusal(|facts, _| {
                facts.account_ids = ids;
                facts.account_addresses = addresses;
            });
            assert_eq!(text, "billing@example.com is not the only account");
        }
    }

    #[test]
    fn any_other_outgoing_server_is_refused_without_naming_it() {
        type Change = fn(&mut Facts);
        let changes: [Change; 8] = [
            |facts| facts.account_host = text("smtp.private.test"),
            |facts| facts.account_host = Some(Value::Missing),
            |facts| facts.account_port = Some(port(587).value()),
            |facts| facts.every_host = texts(&["127.0.0.1", "smtp.private.test"]),
            |facts| facts.every_port = list(vec![port(25)]),
            |facts| facts.every_host = texts(&[]),
            |facts| facts.every_port = list(vec![port(11025), port(11025)]),
            |facts| facts.every_host = text("127.0.0.1"),
        ];
        for change in changes {
            let text = refusal(|facts, _| change(facts));
            assert!(text.contains("outgoing server"), "{text}");
            assert!(!text.contains("private"), "{text}");
        }
    }

    #[test]
    fn a_fact_that_cannot_be_read_is_a_refusal() {
        type Change = fn(&mut Facts, &mut Envelope);
        let changes: [Change; 9] = [
            |facts, _| facts.account_ids = None,
            |facts, _| facts.account_host = None,
            |facts, _| facts.account_port = None,
            |facts, _| facts.every_host = None,
            |facts, _| facts.every_port = None,
            |_, envelope| envelope.sender = None,
            |_, recipients| recipients.to = None,
            |_, recipients| recipients.cc = None,
            |_, recipients| recipients.bcc = None,
        ];
        for change in changes {
            let text = refusal(change);
            assert!(text.ends_with("could not be read"), "{text}");
        }
    }

    #[test]
    fn a_recipient_outside_example_com_is_refused_in_every_field() {
        for address in [
            "me@private.test",
            "me@badexample.com",
            "me@example.com.private.test",
            "me@private.test@example.com",
            "me@private.test,ada@example.com",
            "Ada <ada@example.com>",
            "@example.com",
            "example.com",
            "",
        ] {
            type Change = fn(&mut Envelope, Option<Value>);
            let changes: [Change; 3] = [
                |recipients, list| recipients.to = list,
                |recipients, list| recipients.cc = list,
                |recipients, list| recipients.bcc = list,
            ];
            for change in changes {
                let list = texts(&["ada@example.com", address]);
                let text = refusal(|_, recipients| change(recipients, list));
                assert!(text.ends_with("outside example.com"), "{address}: {text}");
            }
        }
        assert!(may_send(&good(), &to(&["a@example.com", "o'b@Sub.Example.com"])).is_ok());
    }

    #[test]
    fn a_sender_outside_example_com_is_refused_with_or_without_a_name() {
        for sender in [
            "me@private.test",
            "Ada <me@private.test>",
            "billing@example.com <me@private.test>",
            "Ada <billing@example.com> x",
            "",
        ] {
            let refused = refusal(|_, envelope| envelope.sender = text(sender));
            assert_eq!(refused, "the sender is outside example.com", "{sender}");
        }
        let missing = refusal(|_, envelope| envelope.sender = Some(Value::Missing));
        assert_eq!(missing, "the sender is a missing value");
        for sender in ["billing@example.com", "Office <team@example.com>"] {
            let mut envelope = to(&["ada@example.com"]);
            envelope.sender = text(sender);
            assert!(may_send(&good(), &envelope).is_ok(), "{sender}");
        }
    }

    /// Mail adds the sender there when it is set to copy every message to them.
    #[test]
    fn a_copy_for_the_sender_may_go_along() {
        let me = || texts(&[ADDRESS]);
        for (cc, bcc) in [
            (me(), texts(&[])),
            (texts(&[]), me()),
            (me(), me()),
            (me(), Some(Value::Missing)),
        ] {
            let mut envelope = to(&["ada@example.com"]);
            (envelope.cc, envelope.bcc) = (cc, bcc);
            assert!(may_send(&good(), &envelope).is_ok());
        }
    }

    #[test]
    fn a_message_without_a_readable_recipient_is_refused() {
        assert!(refusal(|_, recipients| *recipients = to(&[])).contains("no To recipient"));
        let one_text = refusal(|_, recipients| recipients.to = text("ada@example.com"));
        assert_eq!(one_text, "the To recipients are a text");
        let unknown = list(vec![reply(b"null", b"")]);
        assert!(refusal(|_, recipients| recipients.cc = unknown).contains("Cc recipients are"));
        // Mail's own word for "none" is an answer.
        let mut none = to(&["ada@example.com"]);
        none.bcc = Some(Value::Missing);
        assert!(may_send(&good(), &none).is_ok());
    }
}
