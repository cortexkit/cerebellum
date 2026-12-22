//! What a withdrawal does to the changes that have already started.
//!
//! A change starts as an [`Attempt`] bound to the opt-in it was started under.
//! Until it is handed to the helper, a withdrawal that covers it refuses it for
//! good, even if changes are turned on again at once. From then on the
//! withdrawal can't stop it. The withdrawal is still saved, but it may be
//! confirmed only if the change has ended with a known result.
//!
//! Attempts start, are withdrawn and are handed over only under the store lock,
//! so a withdrawal either refuses an attempt or waits for its handoff. The wait
//! itself, [`Drain::wait`], needs no lock.

use std::{
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};

use cerebellum_ability::changes::target::GrantGeneration;
use serde_json::{json, Value};
use tokio::sync::watch;

use super::{LockedStore, SaveError};
use crate::{
    ability_changes::image::{Rule, StoredAbility},
    ability_grants::GrantRow,
    ability_helper::change_turn::{Handoff, HandoffEnd},
};

/// How long a withdrawal waits. An `apply` can take longer, but Settings must
/// not appear to hang.
const WAIT: Duration = Duration::from_millis(700);

/// The reply for a withdrawal that is saved while a change it covers is still
/// running or ended with an unknown result. The wording is provisional.
pub(crate) fn unconfirmed_withdrawal() -> Value {
    json!({
        "outcome": "save_unconfirmed",
        "message": "The permission is updated, but one change already handed over to Calendar, Contacts or Reminders may still be saved.",
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    Waiting,
    Withdrawn,
    HandedOver,
    Ended(HandoffEnd),
}

struct Entry {
    agent_id: String,
    ability: StoredAbility,
    generation: GrantGeneration,
    /// The id and version of the standing rule that allows the change. `None`
    /// for a change the person is asked about.
    rule: Mutex<Option<(String, u64)>>,
    stage: watch::Sender<Stage>,
}

impl Entry {
    fn rule(&self) -> Option<(String, u64)> {
        self.rule
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn covered_by(&self, scope: Scope<'_>) -> bool {
        match scope {
            // An older generation counts too: a change handed over before
            // changes were turned off and on again may still be running.
            Scope::Pairs(pairs) => pairs.contains(&(self.agent_id.as_str(), self.ability)),
            Scope::Rule(id) => self.rule().is_some_and(|(relied_on, _)| relied_on == id),
            Scope::All => true,
        }
    }

    async fn ended(&self) -> HandoffEnd {
        let mut stage = self.stage.subscribe();
        loop {
            if let Stage::Ended(end) = *stage.borrow_and_update() {
                return end;
            }
            stage.changed().await.expect("the entry owns the sender");
        }
    }
}

/// Which changes a withdrawal covers.
#[derive(Clone, Copy)]
pub(super) enum Scope<'a> {
    /// Everything these Fonsos do with these abilities.
    Pairs(&'a [(&'a str, StoredAbility)]),
    /// Only the changes this standing rule allows.
    Rule(&'a str),
    /// Everything, because the store is being emptied.
    All,
}

/// Every unfinished change of this process. Each is held by its [`Attempt`] or
/// [`ChangeHandoff`], so one that was dropped is no longer found here.
#[derive(Default)]
pub(super) struct Registry(Mutex<Vec<Weak<Entry>>>);

impl Registry {
    fn begin(
        &self,
        agent_id: &str,
        ability: StoredAbility,
        generation: GrantGeneration,
    ) -> Attempt {
        let entry = Arc::new(Entry {
            agent_id: agent_id.into(),
            ability,
            generation,
            rule: Mutex::default(),
            stage: watch::channel(Stage::Waiting).0,
        });
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.strong_count() != 0);
        entries.push(Arc::downgrade(&entry));
        Attempt(entry)
    }

    /// Refuse the waiting attempts the withdrawal covers and capture the
    /// changes already handed over. The caller holds the store lock.
    pub(super) fn withdraw(&self, scope: Scope<'_>, drain: &mut Drain) {
        let entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        for entry in entries.iter().filter_map(Weak::upgrade) {
            if !entry.covered_by(scope) {
                continue;
            }
            entry.stage.send_if_modified(|stage| {
                let waiting = *stage == Stage::Waiting;
                if waiting {
                    *stage = Stage::Withdrawn;
                }
                waiting
            });
            // A change that already ended has nothing left to wait for, even
            // if another withdrawal's wait still holds its entry.
            if *entry.stage.borrow() == Stage::HandedOver {
                drain.0.push(entry);
            }
        }
    }
}

/// Why an attempt may not be handed to the helper. Nothing was changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AttemptRefusal {
    Withdrawn,
    /// The store can't say whether the permission still holds.
    Unavailable,
}

/// One change from its first permission check until it is handed to the helper.
/// It stays bound to the opt-in it started under.
pub(crate) struct Attempt(Arc<Entry>);

impl Attempt {
    pub(crate) fn generation(&self) -> GrantGeneration {
        self.0.generation
    }

    /// Resolves once a withdrawal has refused this attempt, so that an open
    /// card or a queued change can end at once.
    pub(crate) async fn withdrawn(&self) {
        let _ = self
            .0
            .stage
            .subscribe()
            .wait_for(|stage| *stage == Stage::Withdrawn)
            .await;
    }
}

/// A change that was handed to the helper. The change turn ends it when the
/// helper can no longer save, which can be later than the answer to the call.
pub(crate) struct ChangeHandoff(Arc<Entry>);

impl Handoff for ChangeHandoff {
    fn ended(self, end: HandoffEnd) {
        self.0.stage.send_replace(Stage::Ended(end));
    }
}

impl Drop for ChangeHandoff {
    fn drop(&mut self) {
        // The change turn ends every handoff it was given. One dropped without
        // that never reached it, so nothing was sent.
        self.0.stage.send_if_modified(|stage| {
            let running = *stage == Stage::HandedOver;
            if running {
                *stage = Stage::Ended(HandoffEnd::Refused);
            }
            running
        });
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[must_use = "an unsettled withdrawal must not be confirmed"]
pub(crate) enum Settlement {
    /// Every captured change ended as done or refused.
    Settled,
    /// A captured change is still running or ended with an unknown result.
    /// Reply with [`unconfirmed_withdrawal`].
    Unsettled,
}

/// The changes already handed over when a withdrawal was saved.
#[derive(Default)]
#[must_use = "the withdrawal must wait for these changes before it is confirmed"]
pub(crate) struct Drain(Vec<Arc<Entry>>);

impl Drain {
    /// Wait once for all of them. Call this after every write of the save,
    /// with no lock held.
    ///
    /// A change that ends with an unknown result makes each withdrawal waiting
    /// for it unconfirmed. A later withdrawal has nothing left to wait for.
    pub(crate) async fn wait(self) -> Settlement {
        let all_known = async {
            for entry in &self.0 {
                if entry.ended().await == HandoffEnd::Uncertain {
                    return false;
                }
            }
            true
        };
        match tokio::time::timeout(WAIT, all_known).await {
            Ok(true) => Settlement::Settled,
            Ok(false) | Err(_) => Settlement::Unsettled,
        }
    }
}

impl<Live: Fn() -> bool> LockedStore<'_, Live> {
    /// Start a change under the opt-in of this live grant row. `None` when
    /// changes are off.
    pub(crate) fn begin_attempt(&self, grant: &GrantRow) -> Result<Option<Attempt>, SaveError> {
        let Some(generation) = self.live_opt_in(grant)? else {
            return Ok(None);
        };
        let (agent_id, ability) = super::mutations::grant_pair(grant)?;
        Ok(Some(self.registry.begin(agent_id, ability, generation)))
    }

    /// Note that this rule, one of the grant's `live_rules`, allows the change
    /// without asking. Removing the rule then withdraws the attempt.
    pub(crate) fn rely_on_rule(&self, attempt: &Attempt, rule: &Rule) {
        *attempt
            .0
            .rule
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some((rule.id.clone(), rule.rule_version));
    }

    /// Whether the change may still go ahead. `grant` is the row now in the
    /// grant store, which the caller has locked after this one, or `None` if
    /// the grant is gone.
    pub(crate) fn recheck_attempt(
        &self,
        attempt: &Attempt,
        grant: Option<&GrantRow>,
    ) -> Result<(), AttemptRefusal> {
        let entry = &attempt.0;
        if *entry.stage.borrow() == Stage::Withdrawn {
            return Err(AttemptRefusal::Withdrawn);
        }
        let grant = grant.ok_or(AttemptRefusal::Withdrawn)?;
        // Generations are never reused, not even for another Fonso or ability.
        let live = self
            .live_opt_in(grant)
            .map_err(|_| AttemptRefusal::Unavailable)?;
        if live != Some(entry.generation) {
            return Err(AttemptRefusal::Withdrawn);
        }
        let Some((id, version)) = entry.rule() else {
            return Ok(());
        };
        let rules = &self.image().ok_or(AttemptRefusal::Unavailable)?.rules;
        let live = rules.iter().any(|rule| {
            rule.id == id
                && rule.rule_version == version
                && rule.key.generation == entry.generation.0
        });
        live.then_some(()).ok_or(AttemptRefusal::Withdrawn)
    }

    /// Hand the change over. This is the last step under the store locks: end
    /// the commit passed to `ChangeSession::apply` with it and await nothing
    /// afterwards.
    pub(crate) fn hand_over(
        &self,
        attempt: Attempt,
        grant: Option<&GrantRow>,
    ) -> Result<ChangeHandoff, AttemptRefusal> {
        self.recheck_attempt(&attempt, grant)?;
        attempt.0.stage.send_replace(Stage::HandedOver);
        Ok(ChangeHandoff(attempt.0))
    }

    /// Release the lock and return the changes that the withdrawals made under
    /// it have to wait for. Call this once, after every write of the save.
    pub(crate) fn into_drain(self) -> Drain {
        self.drain
    }
}
