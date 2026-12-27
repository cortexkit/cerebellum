//! Records about Apple Mail that a made-up phone or computer really signed, for the
//! tests here and for those that send an email from end to end.

use cingulate_grant::{
    canonicalize, resource_label, Action, DenyComputers, DenyHolder, DenyInput, DenyPayload,
    DenyRowInput, DenySubject, Holder, Resource, ResourceKind, RowInput, Subject, SubjectKind,
};
use cortexkit_fleet_guard::cortexkit_fleet_records::{
    fingerprint, signing_input, Computers, Deny, DenyLift, LiftedDeny, Record, Signer,
};
use ed25519_dalek::Signer as _;

use super::super::mail::SENDING;
use super::*;

pub(crate) const APPLE_MAIL: &str = "apple-mail";

pub(crate) fn email(key: &str) -> Resource {
    Resource {
        kind: ResourceKind::Email,
        key: key.into(),
        label: resource_label(ResourceKind::Email, key).unwrap(),
    }
}

/// "Send, and always allow this Fonso to email …" from this address.
pub(crate) fn sending(agent: &str, sender: &str, to: &str) -> RowInput {
    RowInput {
        holder: Holder::Agent {
            agent_id: agent.into(),
            workers: None,
        },
        subject: Subject {
            kind: SubjectKind::Connection,
            id: format!("apple-mail:{sender}"),
            destination: None,
        },
        resource: Some(email(to)),
        actions: vec![Action {
            id: "send".into(),
            definition_digest: SENDING.digest.into(),
            label: SENDING.label.into(),
            effect: cingulate_grant::Effect::Send,
        }],
        groups: Vec::new(),
        methods: None,
    }
}

/// "Don't allow emails to …" with Apple Mail.
pub(crate) fn no_email(holder: DenyHolder, to: Option<&str>) -> DenyRowInput {
    DenyRowInput {
        holder,
        subject: DenySubject {
            kind: SubjectKind::Ability,
            id: APPLE_MAIL.into(),
        },
        resource: to.map(email),
        actions: None,
    }
}

pub(crate) fn one(agent: &str) -> DenyHolder {
    DenyHolder::Agent {
        agent_id: agent.into(),
    }
}

/// A "Don't allow" before it's signed. A test changes what it needs first.
pub(crate) struct No {
    pub(crate) number: u64,
    pub(crate) rows: Vec<DenyRowInput>,
    pub(crate) computers: Option<Vec<String>>,
    pub(crate) issued_at_ms: u64,
}

impl No {
    pub(crate) fn new(number: u64, rows: Vec<DenyRowInput>) -> Self {
        Self {
            number,
            rows,
            computers: None,
            issued_at_ms: NOW - 1_000 + number,
        }
    }

    fn payload(&self) -> DenyPayload {
        DenyPayload::encode(DenyInput {
            deny_id: id(self.number),
            issuer: "cerebellum".into(),
            computers: match &self.computers {
                Some(computers) => DenyComputers::Listed(computers.clone()),
                None => DenyComputers::Fleet,
            },
            rows: self.rows.clone(),
        })
        .unwrap()
    }

    fn record(&self, payload_digest: String) -> Record {
        Record::Deny(Deny {
            id: id(self.number),
            fleet_id: FLEET.into(),
            issuer: "cerebellum".into(),
            computers: match &self.computers {
                Some(computers) => Computers::Listed(computers.clone()),
                None => Computers::Fleet,
            },
            payload_digest,
            issued_at_ms: self.issued_at_ms,
        })
    }

    pub(crate) fn sign(&self) -> Vec<u8> {
        let payload = self.payload();
        let record = self.record(payload.payload_digest());
        by_device(&record, &phone(), Some(payload.canonical_bytes()))
    }

    /// The same, said on this computer and signed by it.
    pub(crate) fn sign_here(&self) -> Vec<u8> {
        let payload = self.payload();
        let record = self.record(payload.payload_digest());
        by_computer(&record, Some(payload.canonical_bytes()))
    }

    /// In a form that only a later version can read.
    pub(crate) fn sign_in_a_later_form(&self) -> Vec<u8> {
        let payload = self.payload();
        let mut later: Value = serde_json::from_slice(payload.canonical_bytes()).unwrap();
        later["kind"] = json!("deny-payload/v2");
        let bytes = canonicalize(later.to_string().as_bytes()).unwrap();
        by_device(&self.record(fingerprint(&bytes)), &phone(), Some(&bytes))
    }

    pub(crate) fn digest(&self) -> String {
        let record = self.record(self.payload().payload_digest());
        record.canonical_digest().unwrap()
    }

    fn lifting(&self, number: u64) -> Record {
        Record::DenyLift(DenyLift {
            id: id(number),
            fleet_id: FLEET.into(),
            issuer: "cerebellum".into(),
            computers: match &self.computers {
                Some(computers) => Computers::Listed(computers.clone()),
                None => Computers::Fleet,
            },
            lifts: vec![LiftedDeny {
                deny_id: id(self.number),
                deny_digest: self.digest(),
            }],
            issued_at_ms: self.issued_at_ms + 1,
        })
    }

    /// "Allow again", signed by the phone.
    pub(crate) fn lift(&self, number: u64) -> Vec<u8> {
        by_device(&self.lifting(number), &phone(), None)
    }

    /// A computer may not lift anything.
    pub(crate) fn lift_by_computer(&self, number: u64) -> Vec<u8> {
        by_computer(&self.lifting(number), None)
    }
}

pub(super) fn by_computer(record: &Record, payload: Option<&[u8]>) -> Vec<u8> {
    let signer = Signer::Computer {
        box_id: HERE.into(),
    };
    let signature = computer_key().sign(&signing_input(record, &signer));
    encode_container(record, &signer, &signature.to_bytes(), payload).unwrap()
}

/// Connected Devices for a running module, whose clock is the real one. Only a
/// build that can send emails has tests that need it.
#[cfg(mail_reviewed)]
pub(crate) struct Phone {
    grants: Arc<AgentGrants>,
    devices: Arc<Devices>,
    now_ms: u64,
}

#[cfg(mail_reviewed)]
impl Phone {
    pub(crate) async fn paired_with(management: &crate::management::ManagementPlane) -> Self {
        let phone = Self::first_paired_with(management).await;
        phone.caught_up().await;
        phone
    }

    /// Connected Devices has said which group this computer is in and nothing more. So the
    /// first record that comes begins with a pause.
    pub(crate) async fn first_paired_with(management: &crate::management::ManagementPlane) -> Self {
        let grants = management.agent_grants();
        // The start of the module joins the two. A test may have built its own plane.
        grants
            .fleet
            .publish_mail_to(&management.abilities.email_rules);
        let devices = Arc::new(Devices::new());
        grants
            .fleet
            .set_carrier(Arc::new(Line(Arc::clone(&devices))));
        grants.take_key_book(book().to_string().as_bytes()).await;
        Self {
            now_ms: grants.now_ms(),
            grants: Arc::clone(grants),
            devices,
        }
    }

    /// Everything was delivered, so a pause ends.
    pub(crate) async fn caught_up(&self) {
        self.grants.fleet.ask_for_all().await;
        let name = self.devices.last_question();
        let caught_up = self
            .grants
            .shared_caught_up(1, Some(FLEET), name.as_deref());
        caught_up.await.unwrap();
    }

    /// This computer leaves its group and comes back. It may have missed something, so the
    /// records pause.
    pub(crate) async fn begin_a_pause(&self) {
        let mut away = book();
        away["fleet_id"] = Value::Null;
        for book in [away, book()] {
            let book = book.to_string();
            self.grants.take_key_book(book.as_bytes()).await;
        }
        assert!(self.grants.fleet.list_is_incomplete());
    }

    /// Connected Devices doesn't answer any more, so no signature can be checked.
    pub(crate) fn keys_are_gone(&self) {
        self.grants.fleet.key_book_lost();
    }

    pub(crate) async fn keys_are_back(&self) {
        let book = book().to_string();
        self.grants.take_key_book(book.as_bytes()).await;
    }

    /// What Approvals serves for an answer when the phone signed these containers.
    pub(crate) fn enclosed(&self, containers: &[Vec<u8>]) -> Value {
        containers
            .iter()
            .map(|container| super::cards::enclosed(container))
            .collect()
    }

    /// The phone signs what a choice of a card carries.
    pub(crate) fn signs(&self, grant: &Value) -> Vec<u8> {
        super::cards::signed_by_the_phone(grant)
    }

    /// The phone signs a permission that no card offered.
    pub(crate) fn permission(&self, number: u64, rows: Vec<RowInput>) -> Vec<u8> {
        let mut permission = Permission::new(number, rows);
        permission.issued_at_ms = self.now_ms;
        permission.sign()
    }

    pub(crate) async fn deliver(&self, container: &[u8]) {
        let container = URL_SAFE_NO_PAD.encode(container);
        self.grants.deliver_shared(&container).await.unwrap();
    }

    /// Give the permission, and return the id of its first row.
    pub(crate) async fn allow(&self, number: u64, rows: Vec<RowInput>) -> String {
        self.deliver(&self.permission(number, rows)).await;
        format!("fleet:{}:0", id(number))
    }

    pub(crate) fn no(&self, number: u64, holder: DenyHolder, to: Option<&str>) -> No {
        No {
            issued_at_ms: self.now_ms,
            ..No::new(number, vec![no_email(holder, to)])
        }
    }

    pub(crate) async fn remove_everywhere(&self, number: u64, grant: u64) {
        self.deliver(&removal_at(number, grant, self.now_ms)).await;
    }

    /// The phone removes the permission that this row belongs to, on every computer.
    pub(crate) async fn remove(&self, number: u64, row_id: &str) {
        let grant = row_id.split(':').nth(1).unwrap();
        self.deliver(&removal_of(number, grant, self.now_ms)).await;
    }

    /// Let the outbox run once, and return the ids of the records that it has
    /// reported in this pass, with what it said about each.
    pub(crate) async fn reported(&self) -> Vec<(String, String)> {
        self.devices.calls.lock().unwrap().clear();
        self.grants.clear_fleet_outbox(false).await;
        let text = |value: &Value| value.as_str().unwrap().to_owned();
        self.devices
            .calls_of(carrier::REPORT)
            .iter()
            .map(|report| (text(&report["record_id"]), text(&report["state"])))
            .collect()
    }
}
