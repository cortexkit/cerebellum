use super::{letter, rig, Fake, Letter, ADDRESS};
#[cfg(test)]
use crate::mail_address::assigned::accounts::{Binding, Inventory, Loopback};
use crate::mail_address::{
    assigned::accounts::{Account, AccountKind, Property},
    MailWorker,
};
use std::sync::Arc;

const HEADERS: &str = "From: ada@example.com\r\nTo: billing@example.com\r\nSubject: Hello";

pub struct Trial {
    pub raw: Arc<Fake>,
    pub worker: MailWorker,
    #[cfg(test)]
    pub(in crate::mail_address) binding: Binding,
}

pub fn trial_with(letters: Vec<Letter>) -> Trial {
    let rig = rig(letters);
    rig.change(|mail| {
        mail.assigned_accounts = vec![account("a", ADDRESS), account("b", "receipts@example.com")];
        mail.assigned_places = Some(vec![None, Some("a"), Some("b")]);
    });
    Trial {
        raw: rig.raw,
        #[cfg(test)]
        binding: binding(),
        worker: MailWorker::start(rig.source).unwrap().counting(rig.pauses),
    }
}

#[cfg(test)]
fn binding() -> Binding {
    Inventory::new(vec![account("a", ADDRESS)], Loopback::Refuse)
        .unwrap()
        .rows()[0]
        .select()
        .unwrap()
}

#[cfg(test)]
pub(in crate::mail_address) fn trial() -> Trial {
    trial_with(vec![sample("a", 1, 10), sample("b", 2, 20)])
}

pub(crate) fn account(id: &str, address: &str) -> Account {
    Account {
        id: id.into(),
        name: Property::Value(id.into()),
        enabled: Property::Value(true),
        addresses: Property::Value(vec![Some(address.into())]),
        incoming_server: Property::Value(Some("imap.example.com".into())),
        kind: Property::Value(AccountKind::Imap),
    }
}

pub fn sample(account: &'static str, number: u64, date: i64) -> Letter {
    Letter {
        headers: HEADERS,
        ..letter(account, number, date)
    }
}
