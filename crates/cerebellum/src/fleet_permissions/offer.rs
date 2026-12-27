//! Offers a lasting choice of a card about websites as a permission for all of a person's
//! computers, and takes in what their device signed for it. [`super::email_card`] does the
//! same for a card about an email, with the parts from here that both need.
//!
//! Nothing is saved when a card is filed. Approvals may keep the records of an earlier
//! filing, so an answer is compared with the choice on the card and never with the
//! bytes that were filed.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cingulate_grant::{GrantPayload, RecordFacts};
use cortexkit_fleet_guard::{Class, Draft};
use serde_json::{json, Value};

use super::operations::{is_permission, Taken};
use super::rules::{sites_of, WebsiteChoice, BROWSER, BROWSER_NAME};
use super::store::is_computer_id;
use super::*;
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantHolder};

pub(super) const COMPUTERS: &str = "callosum.computers_read";
/// A card waits for the answer, once.
const COMPUTERS_LIMIT: Duration = Duration::from_millis(crate::budgets::SHARED_COMPUTERS_MS);

/// The library refuses a record that replaces more. The others stay beside it.
const MAX_REPLACED: usize = 16;

/// What became of the container in an answer, before anybody has looked for its rows.
pub(super) enum TakenIn {
    /// It's saved under this id and counts, unless something pauses it.
    Saved(String),
    Later,
    /// The person has removed it meanwhile, or something that it's a part of.
    Removed,
    Refused,
}

/// What became of the signed permission that came with an answer about websites.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Enclosed {
    /// It counts, and these are its rows.
    InForce(Vec<AgentGrant>),
    /// It's the right one, but it can't count yet, and a call waits. The person has
    /// allowed that call's action, so the choice counts for 30 minutes here, in the place
    /// of this permission.
    ThirtyMinutes(Arc<SignedPermission>),
    /// The same, but nothing waits. Connected Devices brings the permission again.
    Later,
    /// The person removed a permission for one of the sites after the card was filed. That
    /// takes away what was given before it, and a permission is as old as its card.
    RemovedSince,
    /// It says something else than the choice, or it can never count here.
    Refused,
}

impl Records {
    /// Whether this computer is in a group, can read what the group shares, and hears from
    /// Connected Devices. A computer that never held a record can read all of it.
    pub(super) fn connected(&self) -> bool {
        let keys = |computer: Computer| self.book.env(&computer.id, 0).keys.is_some();
        self.unusable.is_none()
            && !self.unopened()
            && self.group().is_some()
            && self.computer().is_some_and(keys)
    }

    /// Whether a permission that is signed now would count here at once, as far as
    /// that can be known before.
    fn can_offer(&self) -> bool {
        self.connected() && !self.paused
    }

    fn group(&self) -> Option<String> {
        self.computer()?.fleet_id
    }
}

impl AgentGrants {
    /// Whether this computer shares permissions with others, so that a card has to say
    /// where a choice counts.
    pub(crate) fn in_a_group(&self) -> bool {
        self.fleet.records().group().is_some()
    }

    /// The computers that a new permission is for: this one and every paired one.
    /// `None` when it can't be offered now, or when Connected Devices doesn't name them.
    pub(crate) async fn computers_to_offer(&self) -> Option<Vec<String>> {
        if self.machine_uuid().is_none() || !self.fleet.records().can_offer() {
            return None;
        }
        let asked = self.fleet.carrier.get()?.call(COMPUTERS, json!({}));
        let reply = tokio::time::timeout(COMPUTERS_LIMIT, asked).await.ok()?;
        let reply = reply.ok()?;
        let others = reply["computers"].as_array()?.iter();
        others
            .chain([&reply["self"]])
            .map(|computer| {
                let id = computer["machine_id"].as_str();
                id.filter(|id| is_computer_id(id)).map(str::to_owned)
            })
            .collect::<Option<BTreeSet<_>>>()
            .map(|ids| ids.into_iter().collect())
    }

    /// What each of these choices carries on the card, for a person's device to sign.
    /// `None` when one of them can't be a record. Then none of them is.
    pub(crate) fn offers(
        &self,
        choices: &[WebsiteChoice],
        computers: &[String],
    ) -> Option<Vec<Value>> {
        let drafts = choices.iter().map(|choice| {
            let replaces = self.made_pointless_by(choice);
            let draft = Draft::new(choice.rows()?, computers.to_vec(), replaces);
            Some((draft, json!({BROWSER: BROWSER_NAME})))
        });
        self.to_sign(drafts.collect::<Option<_>>()?, computers)
    }

    /// Each draft in the form in which a choice of a card carries it, with the names of
    /// what it's about. `None` when one of them can't be a record now, or when it would count
    /// only later: a removal can be dated ahead of this computer's clock, and it takes away
    /// everything given before that date. The person would sign, and the Fonso would ask
    /// again.
    pub(super) fn to_sign(
        &self,
        drafts: Vec<(Draft, Value)>,
        computers: &[String],
    ) -> Option<Vec<Value>> {
        let records = self.fleet.records();
        let computer = records.computer()?;
        if !records.can_offer() || !computers.contains(&computer.id) {
            return None;
        }
        let env = records.book.env(&computer.id, self.now_ms());
        let guard = Guard::new(Known::new(&self.ended));
        let failed = Cell::new(false);
        let offers = drafts
            .into_iter()
            .map(|(draft, names)| {
                let saved = records.saved.as_ref();
                let from = saved.map(|saved| guard.counts_from(&saved.state, &draft, &env));
                if from.is_some_and(|rows| rows.iter().any(Option::is_some)) {
                    return None;
                }
                let prepared = guard.prepare(draft, &env, &mut random(&failed)).ok()?;
                Some(json!({
                    "record_b64url": URL_SAFE_NO_PAD.encode(&prepared.record),
                    "payload_b64url": URL_SAFE_NO_PAD.encode(&prepared.payload),
                    "subject_names": names,
                }))
            })
            .collect::<Option<Vec<_>>>()?;
        (!failed.get()).then_some(offers)
    }

    /// The shared permissions of this Fonso that allow nothing more once this one
    /// counts: each of their sites stands in it, with the same or a higher level.
    fn made_pointless_by(&self, choice: &WebsiteChoice) -> Vec<String> {
        let mut pointless = BTreeMap::new();
        let rows = self.shared_rows().into_iter().chain(self.waiting_rows());
        for row in rows {
            // A record is replaced as a whole, also what it allows another Fonso.
            let covered = choice.covers(row.terms());
            *pointless
                .entry(row.record().grant_id.clone())
                .or_insert(true) &= covered;
        }
        chosen(pointless)
    }

    /// Take in the containers of an approved answer. `choice` is what the person was
    /// shown, or `None` if nothing on the card could be signed. `waits` says whether a
    /// call still waits for the answer.
    pub(crate) async fn take_in_answer(
        &self,
        containers: &[Value],
        choice: Option<&WebsiteChoice>,
        waits: bool,
    ) -> Enclosed {
        let is_said_by = |payload: &_| choice.is_some_and(|choice| choice.is_said_by(payload));
        let id = match self.take_in_choice(containers, is_said_by).await {
            TakenIn::Saved(id) => id,
            TakenIn::Later => return Enclosed::later(containers, waits),
            TakenIn::Removed => return Enclosed::RemovedSince,
            TakenIn::Refused => return Enclosed::Refused,
        };
        let mut rows = self.shared_rows();
        rows.retain(|row| row.record().grant_id == id && !row.is_paused());
        // After a start, no permission is used until the removals from before were
        // looked at, except one that this very answer wrote for the call that waits.
        // A shared one can't be told from an old one there.
        if rows.is_empty() || (waits && !self.revoke_drain.ready()) {
            return Enclosed::later(containers, waits);
        }
        if let Some(choice) = choice {
            self.drop_what_it_replaces_here(choice);
        }
        Enclosed::InForce(rows.iter().map(|row| row.terms().clone()).collect())
    }

    /// Remove the lasting permissions of this computer that allow nothing more now that this
    /// choice counts on all of them. One that stayed would go on counting here after the
    /// person has removed the choice everywhere. If that fails, both stand.
    ///
    /// Only for an answer that was given on this computer and counts at once. What the
    /// person said here isn't deleted by an answer on another computer. And after an answer
    /// that had to wait first, the older permission stays as well: the person did say it,
    /// and it's listed.
    fn drop_what_it_replaces_here(&self, choice: &WebsiteChoice) {
        let replaced = |row: &AgentGrant| {
            matches!(row.holder, GrantHolder::Head { .. })
                && row.browser_target == Some(BrowserTarget::AgentProfile)
                && row.expires_at_ms.is_none()
                && choice.covers(row)
        };
        // Without one of them there is nothing to write.
        let some = self.live_rows(Some(&choice.agent_id), self.now_ms());
        if some.is_ok_and(|rows| rows.iter().any(|row| !row.is_shared() && replaced(row))) {
            let _ = crate::blocking_permits::block_in_place_if_supported(|| {
                self.drop_replaced(replaced)
            });
        }
    }

    /// Take in the one container of an approved answer if the permission in it is the
    /// choice that the person was shown.
    pub(super) async fn take_in_choice(
        &self,
        containers: &[Value],
        is_said_by: impl Fn(&GrantPayload) -> bool,
    ) -> TakenIn {
        let [enclosed] = containers else {
            return TakenIn::Refused;
        };
        let Some((id, container)) = said_by(enclosed, is_said_by) else {
            return TakenIn::Refused;
        };
        match self.take_in_shared(&container, false).await {
            Ok(Taken::CanCount) => TakenIn::Saved(id),
            Ok(Taken::Removed) => TakenIn::Removed,
            Ok(Taken::Never) => TakenIn::Refused,
            Err(Problem::Refused(refusal)) if refusal.class() == Class::Final => TakenIn::Refused,
            Err(_) => TakenIn::Later,
        }
    }
}

/// The records of which every row was found to be replaceable.
pub(super) fn chosen(records: BTreeMap<String, bool>) -> Vec<String> {
    let ids = records.into_iter().filter(|(_, whole)| *whole);
    ids.map(|(id, _)| id).take(MAX_REPLACED).collect()
}

impl Enclosed {
    /// For containers that were found to be the choice.
    fn later(containers: &[Value], waits: bool) -> Self {
        if !waits {
            return Self::Later;
        }
        let signed = containers.first().and_then(read);
        signed.map_or(Self::Refused, |signed| {
            Self::ThirtyMinutes(Arc::new(SignedPermission {
                grant_id: signed.id,
                fleet_id: signed.fleet_id,
                rows: sites_of(&signed.payload),
                container: signed.container,
            }))
        })
    }
}

/// A permission as it stands in its container. Nobody has checked the signature yet.
struct Read {
    id: String,
    fleet_id: String,
    payload: GrantPayload,
    container: Vec<u8>,
}

/// The id and the container if the permission in it is exactly the choice.
fn said_by(
    enclosed: &Value,
    is_choice: impl Fn(&GrantPayload) -> bool,
) -> Option<(String, Vec<u8>)> {
    let read = read(enclosed)?;
    is_choice(&read.payload).then_some((read.id, read.container))
}

fn read(enclosed: &Value) -> Option<Read> {
    let container = URL_SAFE_NO_PAD
        .decode(enclosed["container_b64url"].as_str()?)
        .ok()?;
    let read: Value = serde_json::from_slice(&container).ok()?;
    let record = &read["record"];
    let id = record["id"].as_str()?;
    if !is_permission(record) || enclosed["grant_id"] != id {
        return None;
    }
    let computers: Vec<String> = serde_json::from_value(record["computers"].clone()).ok()?;
    let facts = RecordFacts {
        id,
        computers: &computers,
        payload_digest: record["payload_digest"].as_str()?,
        issued_at_ms: record["issued_at_ms"].as_i64()?,
    };
    let payload = URL_SAFE_NO_PAD.decode(read["payload"].as_str()?).ok()?;
    let payload = GrantPayload::decode(&payload, facts).ok()?;
    Some(Read {
        id: id.to_owned(),
        fleet_id: record["fleet_id"].as_str()?.to_owned(),
        payload,
        container,
    })
}
