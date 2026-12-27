//! "Send, and always allow this Fonso to email …" on the card about one email, as a permission for all of the
//! person's computers.

use std::collections::BTreeMap;

use cingulate_grant::{Decision, GrantPayload, Holder, Resource, RowInput, Subject, SubjectKind};
use cortexkit_fleet_guard::Draft;
use serde_json::{json, Value};

use super::mail::{read_row, recipients_in, resource_for, sender_in, MailRow, SENDING};
use super::offer::{chosen, TakenIn};
use super::rules::agent_of;
use crate::agent_grants::AgentGrants;
use crate::email_rules::shared::ACCOUNT_PREFIX;
use crate::email_rules::RecipientScope;
use crate::permissions::mail_account_name;

/// The lasting choice of a card about one email: this Fonso, from this address, to this
/// recipient.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MailChoice {
    agent_id: String,
    row: MailRow,
    email: Resource,
}

impl MailChoice {
    /// `None` when [`read_row`] would refuse it, so nothing is offered that no computer
    /// would take in.
    pub(crate) fn new(agent_id: &str, sender: &str, recipient: &str) -> Option<Self> {
        let sender = sender.to_ascii_lowercase();
        sender_in(&format!("{ACCOUNT_PREFIX}{sender}"))?;
        let recipient = RecipientScope::parse("exact", Some(recipient))?;
        let email = resource_for(&recipient)?;
        Some(Self {
            agent_id: agent_id.to_owned(),
            row: MailRow {
                sender,
                recipients: recipients_in(&email.key)?,
            },
            email,
        })
    }

    fn subject_id(&self) -> String {
        format!("{ACCOUNT_PREFIX}{}", self.row.sender)
    }

    /// The choice as the row of a record.
    pub(super) fn as_row(&self) -> RowInput {
        RowInput {
            holder: Holder::Agent {
                agent_id: self.agent_id.clone(),
                workers: None,
            },
            subject: Subject {
                kind: SubjectKind::Connection,
                id: self.subject_id(),
                destination: None,
            },
            resource: Some(self.email.clone()),
            actions: vec![SENDING.action()],
            groups: Vec::new(),
            methods: None,
        }
    }

    /// What a person reads for the id in the row.
    pub(super) fn subject_names(&self) -> Value {
        json!({self.subject_id(): mail_account_name(&self.row.sender)})
    }

    /// Whether this is what one row of a signed permission allows.
    pub(super) fn is(&self, agent_id: &str, sender: &str, recipients: &RecipientScope) -> bool {
        self.agent_id == agent_id && self.row.sender == sender && self.row.recipients == *recipients
    }

    /// Whether a signed permission says exactly this and nothing else.
    pub(super) fn is_said_by(&self, payload: &GrantPayload) -> bool {
        let [row] = payload.rows() else {
            return false;
        };
        payload.decision() == Decision::Use
            && payload.expires_at_ms().is_none()
            && agent_of(row) == Ok(&self.agent_id)
            && read_row(row).as_ref() == Ok(&self.row)
    }
}

/// What became of the signed permission that came with an answer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum EnclosedMail {
    /// It counts, and these are its ids among the permissions of Apple Mail.
    InForce(Vec<String>),
    /// It's the right one, but it can't count yet. Connected Devices brings it again.
    Later,
    /// It says something else than the choice, or it can never count here.
    Refused,
}

impl AgentGrants {
    /// What this choice carries on the card, for a person's device to sign. `None` when it
    /// can't be a record now.
    pub(crate) async fn offer_emails(
        &self,
        choice: &MailChoice,
        computers: &[String],
    ) -> Option<Value> {
        // Normally there is none: an email that is allowed already needs no card.
        let mut same = BTreeMap::new();
        for allow in self.fleet.mail().allows().await {
            let is = choice.is(&allow.agent_id, &allow.sender, &allow.recipients);
            // A record is replaced as a whole, also what else it allows.
            *same.entry(allow.record.grant_id).or_insert(true) &= is;
        }
        let draft = Draft::new(vec![choice.as_row()], computers.to_vec(), chosen(same));
        let mut offers = self.to_sign(vec![(draft, choice.subject_names())], computers)?;
        offers.pop()
    }

    /// Take in the containers of an approved answer. `choice` is what the person was shown,
    /// or `None` if nothing on the card could be signed. The caller must not hold the lock
    /// of the email rules: the step takes it itself.
    pub(crate) async fn take_in_mail_answer(
        &self,
        containers: &[Value],
        choice: Option<&MailChoice>,
    ) -> EnclosedMail {
        let is_said_by = |payload: &_| choice.is_some_and(|choice| choice.is_said_by(payload));
        let id = match self.take_in_choice(containers, is_said_by).await {
            TakenIn::Saved(id) => id,
            TakenIn::Later => return EnclosedMail::Later,
            TakenIn::Removed | TakenIn::Refused => return EnclosedMail::Refused,
        };
        let allows = self.fleet.mail().allows().await.into_iter();
        let ids: Vec<_> = allows
            .filter(|allow| allow.record.grant_id == id && !allow.paused)
            .map(|allow| allow.id)
            .collect();
        if ids.is_empty() {
            EnclosedMail::Later
        } else {
            EnclosedMail::InForce(ids)
        }
    }
}
