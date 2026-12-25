//! "Always allow emails to …" on the Permissions page, as a permission for all of the
//! person's computers: what their device can sign, and what becomes of it.
//!
//! No email waits for the answer here. So a permission that can't count at this moment is
//! written nowhere, and the page tries again.

use std::collections::BTreeMap;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cingulate_grant::{permission_lines, render, Name, Names};
use cortexkit_fleet_guard::Refusal;
use serde_json::{json, Map, Value};

use super::email_card::MailChoice;
use super::offer::Said;
use super::rules::AGENT_DELETED;
use super::{Problem, Work};
use crate::agent_grants::AgentGrants;
use crate::email_rules::shared::{Listed, SharedAllow};

/// Why a signed permission wasn't taken in. Nothing of it was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NotTaken {
    /// It says something else than what is asked for now, or it can never count here. The
    /// person has to read and sign a new one.
    Changed,
    /// Nobody can read it, it isn't for this computer or its group, or its signature isn't
    /// one that such a permission needs.
    Invalid,
    /// The Fonso was deleted.
    NoSuchFonso,
    /// The keys that could check it aren't here yet.
    SignerUnknown,
    /// Removals or a "Don't allow" may still be on their way here, so nothing shared counts.
    CatchingUp,
    Full(&'static str),
    /// The records can't be read or saved now.
    StoreUnavailable(&'static str),
    /// The request has ended.
    Stopped,
}

/// A container for this page, read and compared with what the page asks for. Nobody has
/// checked the signature yet.
pub(crate) struct Signed {
    id: String,
    issued_at_ms: Option<u64>,
    container: Vec<u8>,
}

impl Signed {
    /// `choice` is what the request asks for, or `None` if no record can say it.
    pub(crate) fn read(
        container_b64url: &str,
        choice: Option<&MailChoice>,
    ) -> Result<Self, NotTaken> {
        let container = URL_SAFE_NO_PAD
            .decode(container_b64url)
            .map_err(|_| NotTaken::Invalid)?;
        let said = Said::read(&container).ok_or(NotTaken::Invalid)?;
        if !choice.is_some_and(|choice| choice.is_said_by(&said.payload)) {
            return Err(NotTaken::Changed);
        }
        Ok(Self {
            id: said.id,
            issued_at_ms: u64::try_from(said.issued_at_ms).ok(),
            container,
        })
    }

    /// Whether the person certainly signed this after `at_ms`.
    pub(crate) fn is_newer_than(&self, at_ms: u64) -> bool {
        self.issued_at_ms.is_some_and(|issued| issued > at_ms)
    }
}

/// What a step made of a container.
enum Tried {
    Counts,
    Not(NotTaken),
}

impl Tried {
    fn deliver(
        work: &mut Work<'_>,
        signed: &Signed,
        choice: &MailChoice,
        live: impl Fn() -> bool,
    ) -> Result<Self, Refusal> {
        if !live() {
            return Ok(Self::Not(NotTaken::Stopped));
        }
        if work.guard.paused(&work.state, &work.env) {
            return Ok(Self::Not(NotTaken::CatchingUp));
        }
        let step = work
            .guard
            .record_deliver(&work.state, &signed.container, &work.env)?;
        let rows = step.in_effect.iter().flat_map(|in_effect| &in_effect.rows);
        let counting = rows.filter(|row| {
            row.grants.iter().any(|grant| grant.id == signed.id)
                && !work.withholds(&signed.id, &row.row_key)
        });
        if counting.count() == choice.senders().count() {
            work.take(step);
            return Ok(Self::Counts);
        }
        // The step isn't taken, so nothing of it is saved, answered or repeated by itself.
        let mut answers = step.answers.iter();
        let answer = answers.find(|answer| answer.record_id == signed.id);
        let reason = answer.and_then(|answer| answer.reason.as_deref());
        Ok(Self::Not(match reason {
            Some("signer_unknown") => NotTaken::SignerUnknown,
            Some("guard_unavailable") if work.env.keys.is_none() => NotTaken::SignerUnknown,
            // With the keys at hand, this is a permission that a mere tap has signed.
            Some("guard_unavailable") => NotTaken::Invalid,
            Some(AGENT_DELETED) => NotTaken::NoSuchFonso,
            _ => NotTaken::Changed,
        }))
    }
}

impl From<Problem> for NotTaken {
    fn from(problem: Problem) -> Self {
        let message = problem.message();
        match problem {
            Problem::Refused(refusal) => match refusal {
                Refusal::StateFull => Self::Full(message),
                // Neither of two records with the same id can be checked.
                Refusal::RecordUnsettled => Self::SignerUnknown,
                Refusal::GrantInvalid { .. } | Refusal::VocabularyUnknown => Self::Changed,
                _ => Self::Invalid,
            },
            _ => Self::StoreUnavailable(message),
        }
    }
}

impl AgentGrants {
    /// What the person can sign for this choice, with everything that a page shows about
    /// it. `None` when it can't be a record now. `agent_name` is what the person calls the
    /// Fonso.
    pub(crate) async fn prepare_emails(
        &self,
        choice: &MailChoice,
        agent_name: Option<String>,
    ) -> Option<Value> {
        if self.has_ended(choice.agent_id()) {
            return None;
        }
        let computers = self.named_computers_to_offer().await?;
        let ids: Vec<_> = computers.keys().cloned().collect();
        let draft = self.draft_of(choice, &ids).await;
        let prepared = self.prepared(vec![draft], &ids)?.pop()?;
        let record: Value = serde_json::from_slice(&prepared.record).ok()?;
        let said = Said::of(&record, &prepared.payload)?;

        let subject_names = choice.subject_names();
        let names = names(choice, agent_name.as_deref(), &computers, &subject_names);
        let agents = names.agents.iter();
        let agents = agents.map(|(id, name)| (id.clone(), json!(name.name)));
        Some(json!({
            "records": [{
                "record_b64url": URL_SAFE_NO_PAD.encode(&prepared.record),
                "payload_b64url": URL_SAFE_NO_PAD.encode(&prepared.payload),
                "card": render(&said.payload, &names),
                "lines": permission_lines(&said.payload, &names),
                // A tap is never enough for emails.
                "signing": "check",
            }],
            "names": agents.collect::<Map<_, _>>(),
            "subject_names": subject_names,
            "computers": described(&computers),
            "publish_accepts": ["subject_names"],
        }))
    }

    /// Take in a permission that the person's device signed for exactly this choice, if it
    /// counts at once. `live` is asked right before that, in the same step. Afterwards every
    /// address of the choice has a permission in the list that is returned.
    pub(crate) async fn take_in_emails(
        &self,
        signed: &Signed,
        choice: &MailChoice,
        live: impl Fn() -> bool,
    ) -> Result<(), NotTaken> {
        // Whether a tap is enough on this computer doesn't matter for emails, so Approvals
        // isn't asked.
        let step = self.fleet_step(|work| Tried::deliver(work, signed, choice, live));
        match step.await?.reply {
            Tried::Counts => {
                self.fleet.work.notify_one();
                Ok(())
            }
            Tried::Not(why) => Err(why),
        }
    }

    /// The permissions that this container gives, one for each address of the choice and in
    /// its order. `None` unless all of them count now.
    pub(crate) async fn given_by(
        &self,
        signed: &Signed,
        choice: &MailChoice,
    ) -> Option<(Vec<SharedAllow>, Listed)> {
        let listed = self.fleet.mail().listed().await;
        let of = |sender: &str| {
            let mut allows = listed.allows.iter();
            allows.find(|allow| {
                allow.record.grant_id == signed.id && allow.sender == sender && !allow.paused
            })
        };
        let allows = choice.senders().map(|sender| of(sender).cloned());
        Some((allows.collect::<Option<_>>()?, listed))
    }
}

fn names(
    choice: &MailChoice,
    agent_name: Option<&str>,
    computers: &BTreeMap<String, Option<String>>,
    subject_names: &Value,
) -> Names {
    let from = |source: &str, id: &str, name: &str| {
        let name = Name {
            name: name.into(),
            source: source.into(),
        };
        (id.to_owned(), name)
    };
    let agent = agent_name.map(|name| from("directory", choice.agent_id(), name));
    let computers = computers.iter();
    let computers = computers.filter_map(|(id, name)| Some(from("paired", id, name.as_deref()?)));
    let subjects = subject_names.as_object().into_iter().flatten();
    let subjects = subjects.filter_map(|(id, name)| Some(from("guard", id, name.as_str()?)));
    Names {
        agents: agent.into_iter().collect(),
        computers: computers.collect(),
        subjects: subjects.collect(),
        ..Names::default()
    }
}

/// The computers for the page, which has its own words for one without a name.
fn described(computers: &BTreeMap<String, Option<String>>) -> Value {
    let described = computers.iter().map(|(id, name)| {
        let computer = match name {
            Some(name) => json!({"name": name, "name_source": "paired"}),
            None => json!({"name_source": "unknown"}),
        };
        (id.clone(), computer)
    });
    Value::Object(described.collect())
}
