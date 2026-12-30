//! "Send, and always allow … to email …" and "Don't allow" that a person gave once for
//! all of their computers.
//!
//! They travel as signed records, and `fleet_permissions` decides which of them
//! count here. This file holds what comes out of that, in types of its own:
//! `email-rules.json` is written from a list of [`Rule`], and nothing turns
//! anything in here into one. An older version of this program reads that file,
//! and it would keep such a permission after the person has removed it everywhere.
//!
//! Everything in here is part of the rule store's [`State`], under its lock. So
//! every check of a send sees both kinds of rules at one moment, and a send that
//! holds the lock until Mail has the email is known to whoever changes a rule next.

use std::sync::Arc;

use cortexkit_fleet_guard::cingulate_grant::{
    covers, AccessRequest, Covers, DenyComputers, DenyHolder, DenyInput, DenyPayload, DenyRow,
    DenyRowInput, RequestedResource, RequestedSubject, ResourceKind, SubjectKind,
};
use cortexkit_fleet_guard::{DenyInForce, InEffect};
use tokio::sync::{Mutex, MutexGuard};

use super::matching::{SendHandoff, SendScope};
use super::storage::Storage;
use super::{settle, Effect, Error, RecipientScope, Removal, State, Store};
use crate::agent_grants::shared_rows::{row_id, RecordOf, ID_PREFIX};
use crate::mail_handoffs::{Drain, Registry};
use crate::mail_leftovers::Leftovers;

/// The subject of every "Don't allow" for Apple Mail. It names no account,
/// because it stands for all of them, and for replies, too.
pub(crate) const ABILITY: &str = "apple-mail";

/// How the subject of a permission begins. The address that the emails are sent
/// from follows, in lower case.
pub(crate) const ACCOUNT_PREFIX: &str = "apple-mail:";

/// The record that the row with this id belongs to. `None` for a rule of this computer.
pub(crate) fn record_of(id: &str) -> Option<&str> {
    let (record, _) = id.strip_prefix(ID_PREFIX)?.rsplit_once(':')?;
    Some(record)
}

/// Whether this is the key of a permission to send emails.
pub(crate) fn is_about_mail(row_key: &str) -> bool {
    // A key separates its parts with `|`, and writes one inside a part differently.
    row_key.contains(&format!("|connection:{ACCOUNT_PREFIX}"))
}

/// The one action of Apple Mail that records can allow or refuse.
pub(crate) const SEND: &str = "send";

/// One sending address of a permission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedAllow {
    pub(crate) id: String,
    pub(crate) agent_id: String,
    /// In lower case. Mail's own number of an account is different on every
    /// computer, so the address stands for the account.
    pub(crate) sender: String,
    pub(crate) recipients: RecipientScope,
    pub(crate) granted_at_ms: u64,
    pub(crate) record: RecordOf,
    /// A removal may be missing here, so it allows nothing and the Fonso asks.
    pub(crate) paused: bool,
}

impl SharedAllow {
    /// Whether every recipient is one that the person named, and the email leaves
    /// from the address that they named. The account checks of a send prove that
    /// no other switched-on account here has that address.
    fn covers(&self, scope: SendScope<'_>) -> bool {
        !self.paused && self.matches(scope)
    }

    fn matches(&self, scope: SendScope<'_>) -> bool {
        self.agent_id == scope.agent_id
            && self.sender.eq_ignore_ascii_case(scope.sender)
            && !scope.recipients.is_empty()
            && scope
                .recipients
                .iter()
                .all(|to| self.recipients.covers(Effect::Allow, to))
    }
}

/// One row of a "Don't allow", as the Permissions page shows it. What it refuses is
/// decided from the whole record, in [`Shared::denied`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedDeny {
    pub(crate) id: String,
    pub(crate) deny_id: String,
    pub(crate) record_digest: String,
    /// When the person said it. `None` if that can't be read. Then it counts and can't be
    /// listed.
    pub(crate) denied_at_ms: Option<u64>,
    /// A refusal with this row alone.
    alone: DenyPayload,
}

impl SharedDeny {
    #[cfg(test)]
    pub(crate) fn for_test(input: DenyInput, denied_at_ms: u64) -> Self {
        let alone = DenyPayload::encode(input).unwrap();
        let deny_id = alone.deny_id().to_owned();
        Self {
            id: row_id(&deny_id, 0),
            deny_id,
            record_digest: cortexkit_fleet_guard::cortexkit_fleet_records::fingerprint(
                alone.canonical_bytes(),
            ),
            denied_at_ms: Some(denied_at_ms),
            alone,
        }
    }

    fn new(
        deny: &DenyInForce,
        index: usize,
        row: &DenyRow,
        denied_at_ms: Option<u64>,
    ) -> Option<Self> {
        let alone = DenyPayload::encode(DenyInput {
            deny_id: deny.id.clone(),
            issuer: deny.payload.issuer().to_owned(),
            computers: deny.payload.computers().clone(),
            rows: vec![DenyRowInput {
                holder: row.holder().clone(),
                subject: row.subject().clone(),
                resource: row.resource().cloned(),
                actions: row.actions().map(<[_]>::to_vec),
            }],
        })
        .ok()?;
        Some(Self {
            id: row_id(&deny.id, index),
            deny_id: deny.id.clone(),
            record_digest: deny.digest.clone(),
            denied_at_ms,
            alone,
        })
    }

    fn row(&self) -> &DenyRow {
        &self.alone.rows()[0]
    }

    pub(crate) fn row_key(&self) -> &str {
        self.row().row_key()
    }

    pub(crate) fn holder(&self) -> &DenyHolder {
        self.row().holder()
    }

    pub(crate) fn computers(&self) -> &DenyComputers {
        self.alone.computers()
    }

    /// Whom it names, for people. `None` when it refuses every email.
    pub(crate) fn recipients(&self) -> Option<&str> {
        self.email().map(|resource| resource.label.as_str())
    }

    fn email(&self) -> Option<&cortexkit_fleet_guard::cingulate_grant::Resource> {
        self.row()
            .resource()
            .filter(|resource| resource.kind == ResourceKind::Email)
    }

    /// Whether every email that an Allow for these recipients covers is refused for
    /// this agent.
    fn stops(&self, agent: &str, allowed: &RecipientScope) -> bool {
        let key = self.email().map(|resource| resource.key.as_str());
        let names_one = key.is_some_and(|key| key.starts_with("exact:"));
        let names_domain = key.is_some_and(|key| key.starts_with("domain:"));
        // The library answers for one address. Unless the refusal names one address
        // itself, what holds for one of a domain holds for each of them.
        let recipient = match allowed {
            RecipientScope::Exact { value } => value.clone(),
            RecipientScope::Domain { value } if !names_one => format!("anybody@{value}"),
            RecipientScope::Anyone {} if !names_one && !names_domain => {
                "anybody@example.com".to_owned()
            }
            _ => return false,
        };
        // "Can't tell" refuses an email, so it counts here as well: no call says in
        // which project its agent works, and a refusal for one stops all of them.
        with_request(agent, &recipient, |request| covers(&self.alone, request)) != Covers::No
    }

    /// The one that says the most exactly what is refused comes last.
    fn exactness(&self) -> (u8, usize, bool) {
        let (kind, length) = match self.email().map(|resource| resource.key.as_str()) {
            Some(key) if key.starts_with("exact:") => (3, 0),
            Some(key) if key.starts_with("domain:") => (2, key.len()),
            Some(_) => (1, 0),
            None => (0, 0),
        };
        let one_agent = matches!(self.holder(), DenyHolder::Agent { .. });
        (kind, length, one_agent)
    }
}

/// Whether anything here enforces this row.
pub(crate) fn enforced(row: &DenyRow) -> bool {
    row.subject().kind == SubjectKind::Ability
        && row.subject().id == ABILITY
        && row
            .actions()
            .is_none_or(|actions| actions.iter().any(|action| action.id == SEND))
}

/// Ask about an email to this recipient. The question names no folder, because no
/// call says which project its agent works in. A refusal for a project therefore
/// counts for every agent.
fn with_request<T>(agent: &str, recipient: &str, ask: impl FnOnce(&AccessRequest<'_>) -> T) -> T {
    let key = format!("exact:{recipient}");
    ask(&AccessRequest {
        agent_id: agent,
        project_root: None,
        subject: RequestedSubject {
            kind: SubjectKind::Ability,
            id: ABILITY,
        },
        resource: Some(RequestedResource {
            kind: ResourceKind::Email,
            key: &key,
        }),
        action_id: SEND,
    })
}

/// Everything that records allow and refuse for Apple Mail on this computer.
#[derive(Clone, Default)]
pub(crate) struct Shared {
    allows: Vec<SharedAllow>,
    /// Holds only the denies, for the library's own question about them.
    denies: InEffect,
    /// The same denies, row by row.
    deny_rows: Vec<SharedDeny>,
    /// A "Don't allow" may be missing. Whoever would let an email go without a card
    /// can't know whether the person has refused it since, so every email asks.
    paused: bool,
    /// There are records that nobody could read yet, and a "Don't allow" may be
    /// among them. No email leaves then. The text is what the Fonso is told: why, and
    /// what helps.
    unavailable: Option<&'static str>,
}

impl Shared {
    /// `said_at` answers for the id of a "Don't allow" when the person said it.
    pub(crate) fn new(
        allows: Vec<SharedAllow>,
        in_force: &InEffect,
        said_at: impl Fn(&str) -> Option<u64>,
        paused: bool,
    ) -> Self {
        let mut denies = InEffect::default();
        denies.denies.clone_from(&in_force.denies);
        let rows = |deny: &DenyInForce| {
            let denied_at_ms = said_at(&deny.id);
            let rows = deny.payload.rows().iter().enumerate();
            rows.filter(|(_, row)| enforced(row))
                .filter_map(|(index, row)| SharedDeny::new(deny, index, row, denied_at_ms))
                .collect::<Vec<_>>()
        };
        Self {
            deny_rows: denies.denies.iter().flat_map(rows).collect(),
            paused,
            allows,
            denies,
            unavailable: None,
        }
    }

    pub(super) fn unavailable(&self) -> Option<&'static str> {
        self.unavailable
    }

    pub(super) fn paused(&self) -> bool {
        self.paused
    }

    /// Whether a "Don't allow" stands against an email of this agent to one of
    /// these recipients. A pause doesn't matter, because it only stops permissions.
    /// If it isn't certain whether the email is meant, it is.
    pub(super) fn denied(&self, agent: &str, recipients: &[String]) -> bool {
        recipients
            .iter()
            .any(|to| with_request(agent, to, |request| self.denies.denied(request).is_some()))
    }

    /// The permissions that let this email go.
    pub(super) fn allows<'a>(
        &'a self,
        scope: SendScope<'a>,
    ) -> impl Iterator<Item = &'a SharedAllow> {
        self.allows.iter().filter(move |allow| allow.covers(scope))
    }

    fn counts(&self, id: &str) -> bool {
        let mut allows = self.allows.iter();
        allows.any(|allow| allow.id == id && !allow.paused)
    }

    /// Whether a send that went ahead earlier would be refused now, because of
    /// what the records say now.
    fn withdraws(&self, send: &SendHandoff) -> bool {
        send.shared_allows().any(|id| !self.counts(id))
            || self.denied(send.agent_id(), send.recipients())
    }
}

/// What the Permissions page is made from.
#[derive(Clone, Default)]
pub(crate) struct Listed {
    pub(crate) allows: Vec<SharedAllow>,
    /// Every one that is in force here, also one that the page can't show.
    pub(crate) denies: Vec<SharedDeny>,
    /// No permission to send emails counts now, not even one of this computer.
    pub(crate) paused: bool,
}

impl Listed {
    /// The "Don't allow" that covers an Allow for these recipients completely. Of
    /// several, the most exact one.
    pub(crate) fn stopped_by(&self, agent: &str, allowed: &RecipientScope) -> Option<&str> {
        self.denies
            .iter()
            .filter(|deny| deny.stops(agent, allowed))
            .max_by_key(|deny| deny.exactness())
            .map(|deny| deny.id.as_str())
    }
}

/// The rule store as the signed records see it.
#[derive(Clone, Default)]
pub(crate) struct SharedRules {
    storage: Arc<Storage>,
    state: Arc<Mutex<State>>,
    handoffs: Arc<Registry>,
    leftovers: Arc<Leftovers>,
}

impl SharedRules {
    #[cfg(any(mail_command_worker, test))]
    pub(crate) async fn waiting_for_book(&self, scope: SendScope<'_>) -> bool {
        let state = self.state.lock().await;
        let shared = &state.shared;
        !shared.denied(scope.agent_id, scope.recipients)
            && shared
                .allows
                .iter()
                .any(|row| row.paused && row.matches(scope))
    }

    pub(crate) async fn lock(&self) -> Publisher<'_> {
        Publisher {
            state: self.state.lock().await,
            rules: self,
        }
    }

    /// Only for a start, when no other task can have the store yet.
    pub(crate) fn lock_at_start(&self) -> Option<Publisher<'_>> {
        Some(Publisher {
            state: self.state.try_lock().ok()?,
            rules: self,
        })
    }

    /// Everything of agents that still exist, also what is paused.
    pub(crate) async fn listed(&self) -> Listed {
        let state = self.state.lock().await;
        let mut allows = state.shared.allows.clone();
        for removed in self.handoffs.removed_shared() {
            // Its removal isn't confirmed while an email that it let go is still
            // on its way to Mail. It allows nothing more, but it stays on the page.
            if allows.iter().all(|allow| allow.id != removed.id) {
                allows.push(removed);
            }
        }
        allows.retain(|allow| !state.ended.contains(&allow.agent_id));
        Listed {
            allows,
            denies: state.shared.deny_rows.clone(),
            paused: state.shared.paused,
        }
    }

    /// The emails that this permission let go and that are still being handed to
    /// Mail.
    pub(crate) fn sends_under(&self, id: &str) -> Drain {
        self.handoffs.for_allow(id)
    }

    /// The permissions that count or pause, without those that are gone.
    pub(crate) async fn allows(&self) -> Vec<SharedAllow> {
        self.state.lock().await.shared.allows.clone()
    }
}

/// Holds the store's lock while a step works on the records. No send can be
/// checked or handed to Mail meanwhile, and none of them can have passed its last
/// check without being known to [`Self::withdrawn_sends`].
pub(crate) struct Publisher<'a> {
    state: MutexGuard<'a, State>,
    rules: &'a SharedRules,
}

impl Publisher<'_> {
    /// Keep all known refusals when a recovery pause cannot yet be saved.
    pub(crate) fn pause_shared_rows(&mut self) {
        let mut next = self.state.shared.clone();
        next.paused = true;
        for allow in &mut next.allows {
            allow.paused = true;
        }
        self.publish(next);
    }

    /// Ask about each email while a refusal may be missing after a restore.
    pub(crate) fn pause_allows(&mut self) {
        self.state.shared.paused = true;
    }

    /// Let no email leave until the records could be read.
    pub(crate) fn hold_back(&mut self, why: &'static str) {
        self.state.shared.unavailable = Some(why);
    }

    /// See [`Storage::keep_older_versions_out`].
    pub(crate) fn keep_older_versions_out(&mut self) -> Result<(), Error> {
        self.rules.storage.keep_older_versions_out(&mut self.state)
    }

    /// See [`Storage::a_shared_deny_was_there`].
    pub(crate) fn a_shared_deny_was_there(&self) -> bool {
        self.rules.storage.a_shared_deny_was_there()
    }

    /// Put `next` in force in place of everything before. Call it only after the
    /// records behind it were saved.
    pub(crate) fn publish(&mut self, next: Shared) {
        let before = std::mem::take(&mut self.state.shared.allows);
        let gone: Vec<_> = before
            .into_iter()
            .filter(|allow| !allow.paused && !next.counts(&allow.id))
            .collect();
        for allow in &gone {
            let paused = next.allows.iter().any(|now| now.id == allow.id);
            if !paused && self.rules.handoffs.keep_shared_listed(allow) {
                self.state.removed_during_send.insert(allow.id.clone());
            }
        }
        self.state.withdraw_shared(&gone, &next);
        self.state.shared = next;
        if !gone.is_empty() {
            // Perhaps no later call removes the text of an earlier email.
            self.rules.leftovers.try_now();
        }
    }

    /// Close the open cards of this Fonso about emails from this address, because the person
    /// removed a permission for it. An answer on one of them is from before that.
    pub(crate) fn withdraw_reviews_of(&mut self, agent: &str, sender: &str) {
        self.state.withdraw_reviews_of(agent, sender);
    }

    /// The records of the permissions that came with an approved email and that couldn't
    /// count yet.
    pub(crate) fn tied_records(&self) -> Vec<String> {
        let ids = self.state.tied_to();
        ids.filter_map(|id| Some(record_of(id)?.to_owned()))
            .collect()
    }

    /// These records can't count any more, so the emails that were approved with them stop.
    /// Call it only after that was saved.
    pub(crate) fn end_tied(&mut self, records: &[String]) {
        let state = &mut *self.state;
        let gone = |id: &str| {
            let record = record_of(id);
            records.iter().any(|gone| record == Some(gone))
        };
        let ids: Vec<_> = state.tied_to().filter(|id| gone(id)).collect();
        let ids: Vec<_> = ids.into_iter().map(str::to_owned).collect();
        state.end_tied(gone);
        state.taken_back.extend(ids);
    }

    pub(crate) fn count_of(&self, agent: &str) -> usize {
        let allows = self.state.shared.allows.iter();
        allows.filter(|allow| allow.agent_id == agent).count()
    }

    /// The emails that are just being handed to Mail, although what is in force now
    /// would refuse them. It follows from what is in force and not from the last
    /// change, so whoever asks again waits for the same ones.
    pub(crate) fn withdrawn_sends(&self) -> Drain {
        let State {
            shared, taken_back, ..
        } = &*self.state;
        self.rules.handoffs.sends(|send| {
            shared.withdraws(send) || send.tied_to().is_some_and(|id| taken_back.contains(id))
        })
    }
}

impl Store {
    /// The part of this store that the signed records are published to.
    pub(crate) fn shared_rules(&self) -> SharedRules {
        SharedRules {
            storage: Arc::clone(&self.storage),
            state: Arc::clone(&self.state),
            handoffs: Arc::clone(&self.handoffs),
            leftovers: Arc::clone(&self.leftovers),
        }
    }

    /// What to say about a shared permission that isn't there, as for a rule of
    /// this computer: an earlier removal may still wait for an email.
    pub(crate) async fn shared_absent(&self, id: &str) -> Result<Removal, Error> {
        let state = self.state.lock().await;
        let (drain, absent) = self.absent(&state, id);
        drop(state);
        settle(drain).await?;
        Ok(absent)
    }
}
