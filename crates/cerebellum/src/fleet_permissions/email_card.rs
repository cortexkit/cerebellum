//! "Always allow emails to …" as a permission for all of the person's computers: how the
//! choice is written into a record and read again, and what the card about one email makes
//! of it. [`super::email_page`] does the rest for the Permissions page.

use std::collections::BTreeMap;

use cingulate_grant::{Decision, GrantPayload, Holder, Resource, RowInput, Subject, SubjectKind};
use cortexkit_fleet_guard::Draft;
use serde_json::{json, Value};

use super::mail::{read_row, recipients_in, resource_for, sender_in, MailRow, SENDING};
use super::offer::{chosen, TakenIn};
use super::rules::{agent_of, MAX_ROWS};
use crate::agent_grants::AgentGrants;
use crate::email_rules::shared::{SharedAllow, ACCOUNT_PREFIX};
use crate::email_rules::RecipientScope;
use crate::permissions::mail_account_name;

/// One lasting choice about emails: this Fonso, from each of these addresses, to these
/// recipients. A card about one email has one address. The Permissions page can name
/// several.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MailChoice {
    agent_id: String,
    /// Each sending address once, in the order in which it was named.
    rows: Vec<MailRow>,
    email: Resource,
}

impl MailChoice {
    /// See [`Self::from_each`].
    pub(crate) fn new(agent_id: &str, sender: &str, recipient: &str) -> Option<Self> {
        let recipient = RecipientScope::parse("exact", Some(recipient)).ok()?;
        Self::from_each(agent_id, [sender], &recipient)
    }

    /// `None` when a computer would refuse one of the rows or all of them together, so
    /// nothing is offered that no computer would take in. That includes two addresses that
    /// differ only in capitals: a record has one spelling for both.
    pub(crate) fn from_each<'a>(
        agent_id: &str,
        senders: impl IntoIterator<Item = &'a str>,
        recipients: &RecipientScope,
    ) -> Option<Self> {
        let email = resource_for(recipients)?;
        let recipients = recipients_in(&email.key)?;
        let mut rows = Vec::new();
        for sender in senders {
            let row = MailRow {
                sender: sender.to_ascii_lowercase(),
                recipients: recipients.clone(),
            };
            sender_in(&row.subject_id())?;
            if rows.contains(&row) {
                return None;
            }
            rows.push(row);
        }
        (1..=MAX_ROWS).contains(&rows.len()).then(|| Self {
            agent_id: agent_id.to_owned(),
            rows,
            email,
        })
    }

    pub(super) fn agent_id(&self) -> &str {
        &self.agent_id
    }

    pub(super) fn senders(&self) -> impl Iterator<Item = &str> {
        self.rows.iter().map(|row| row.sender.as_str())
    }

    /// The choice as the rows of a record.
    pub(super) fn as_rows(&self) -> Vec<RowInput> {
        let rows = self.rows.iter().map(|row| RowInput {
            holder: Holder::Agent {
                agent_id: self.agent_id.clone(),
                workers: None,
            },
            subject: Subject {
                kind: SubjectKind::Connection,
                id: row.subject_id(),
                destination: None,
            },
            resource: Some(self.email.clone()),
            actions: vec![SENDING.action()],
            groups: Vec::new(),
            methods: None,
        });
        rows.collect()
    }

    /// What a person reads for each id in the rows.
    pub(super) fn subject_names(&self) -> Value {
        let names = self.rows.iter();
        let names = names.map(|row| (row.subject_id(), json!(mail_account_name(&row.sender))));
        Value::Object(names.collect())
    }

    /// Whether the choice allows everything that this row of a signed permission does.
    fn has(&self, allow: &SharedAllow) -> bool {
        self.agent_id == allow.agent_id
            && (self.rows.iter())
                .any(|row| row.sender == allow.sender && row.recipients == allow.recipients)
    }

    /// Whether a signed permission says exactly this and nothing else.
    pub(super) fn is_said_by(&self, payload: &GrantPayload) -> bool {
        // A payload has each row once, so the same number means the same rows.
        payload.decision() == Decision::Use
            && payload.expires_at_ms().is_none()
            && payload.rows().len() == self.rows.len()
            && payload.rows().iter().all(|row| {
                agent_of(row) == Ok(&self.agent_id)
                    && read_row(row).is_ok_and(|row| self.rows.contains(&row))
            })
    }
}

impl MailRow {
    fn subject_id(&self) -> String {
        format!("{ACCOUNT_PREFIX}{}", self.sender)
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
        let draft = self.draft_of(choice, computers).await;
        let mut offers = self.to_sign(vec![(draft, choice.subject_names())], computers)?;
        offers.pop()
    }

    /// The record for this choice, in place of each one that allows nothing more.
    pub(super) async fn draft_of(&self, choice: &MailChoice, computers: &[String]) -> Draft {
        // For a card there is normally none: an email that is allowed already needs none.
        let mut same = BTreeMap::new();
        for allow in self.fleet.mail().allows().await {
            let has = choice.has(&allow);
            // A record is replaced as a whole, also what else it allows.
            *same.entry(allow.record.grant_id).or_insert(true) &= has;
        }
        Draft::new(choice.as_rows(), computers.to_vec(), chosen(same))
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
