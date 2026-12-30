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
    collections::HashSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError, Weak},
    time::Duration,
};

use cerebellum_ability::changes::target::GrantGeneration;
use tokio::sync::watch;

use super::{reads::Records, LockedStore, SaveError};
use crate::{
    ability_changes::image::{Rule, StoredAbility},
    ability_grants::GrantRow,
};

/// How long a withdrawal waits. An `apply` can take longer, but Settings must
/// not appear to hang.
const WAIT: Duration = Duration::from_millis(700);

/// How a registered handoff ended. A change that was never sent, or that the
/// helper refused, is `Refused`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HandoffEnd {
    Done,
    Refused,
    Uncertain,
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
    /// The standing rule that allows the change. `None` for a change the person
    /// is asked about.
    rule: Mutex<Option<ReliedOn>>,
    stage: watch::Sender<Stage>,
}

struct ReliedOn {
    rule: Rule,
    /// A withdrawal removed the rule after the change was handed over.
    /// Permissions then lists it from here until the change has ended.
    removed: bool,
}

impl Entry {
    fn relied_on(&self) -> MutexGuard<'_, Option<ReliedOn>> {
        self.rule.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn covered_by(&self, scope: Scope<'_>) -> bool {
        match scope {
            // An older generation counts too: a change handed over before
            // changes were turned off and on again may still be running.
            Scope::Pairs(pairs) => pairs.contains(&(self.agent_id.as_str(), self.ability)),
            Scope::Rule(id) => self
                .relied_on()
                .as_ref()
                .is_some_and(|relied_on| relied_on.rule.id == id),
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
pub(super) struct Registry {
    entries: Mutex<Vec<Weak<Entry>>>,
    /// Ids of the rules this process removed while a change they allowed was
    /// running. That removal may not have been confirmed, so the revoke feed is
    /// told about it later. Rule ids are never reused.
    removed_while_running: Mutex<HashSet<String>>,
    /// What the Fonsos have read while they could make changes.
    reads: Mutex<Records>,
}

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
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.strong_count() != 0);
        entries.push(Arc::downgrade(&entry));
        Attempt(entry)
    }

    pub(super) fn reads(&self) -> MutexGuard<'_, Records> {
        self.reads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Refuse the waiting attempts the withdrawal covers, forget what was read
    /// under the opt-ins it ends, and capture the changes already handed over.
    /// The caller holds the store lock.
    pub(super) fn withdraw(&self, scope: Scope<'_>, drain: &mut Drain) {
        match scope {
            Scope::Pairs(pairs) => self.reads().forget(pairs),
            Scope::All => self.reads().forget_all(),
            Scope::Rule(_) => {}
        }
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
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

    /// Note that the rules which the changes captured after `mark` rely on are
    /// removed.
    pub(super) fn rules_removed(&self, drain: &Drain, mark: usize) {
        let mut removed = self
            .removed_while_running
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for entry in &drain.0[mark..] {
            if let Some(relied_on) = &mut *entry.relied_on() {
                relied_on.removed = true;
                removed.insert(relied_on.rule.id.clone());
            }
        }
    }

    /// The removed rules that a running change still relies on, each once.
    fn removed_rules(&self) -> Vec<Rule> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let mut rules: Vec<Rule> = Vec::new();
        for entry in entries.iter().filter_map(Weak::upgrade) {
            if *entry.stage.borrow() != Stage::HandedOver {
                continue;
            }
            if let Some(relied_on) = entry.relied_on().as_ref().filter(|rule| rule.removed) {
                if rules.iter().all(|rule| rule.id != relied_on.rule.id) {
                    rules.push(relied_on.rule.clone());
                }
            }
        }
        rules
    }
}

/// Why an attempt may not be handed to the helper. Nothing was changed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AttemptRefusal {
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

    pub(crate) fn is_withdrawn(&self) -> bool {
        *self.0.stage.borrow() == Stage::Withdrawn
    }

    pub(crate) fn for_offer(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    pub(crate) fn made_change(&self) -> bool {
        *self.0.stage.borrow() == Stage::Ended(HandoffEnd::Done)
    }

    pub(crate) fn relied_on_rule(&self) -> bool {
        self.0.relied_on().is_some()
    }
}

/// A change that was handed to the helper. The change turn ends it when the
/// helper can no longer save, which can be later than the answer to the call.
pub struct ChangeHandoff(Arc<Entry>);

impl ChangeHandoff {
    pub fn ended(self, end: HandoffEnd) {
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
pub enum Settlement {
    /// Every captured change ended as done or refused.
    Settled,
    /// A captured change is still running or ended with an unknown result.
    /// The caller cannot confirm the withdrawal.
    Unsettled,
}

/// The changes already handed over when a withdrawal was saved.
#[derive(Default)]
#[must_use = "the withdrawal must wait for these changes before it is confirmed"]
pub struct Drain(Vec<Arc<Entry>>);

impl Drain {
    /// Where the changes captured from now on begin, for
    /// [`Registry::rules_removed`].
    pub(super) fn mark(&self) -> usize {
        self.0.len()
    }

    /// Wait once for all of them. Call this after every write of the save,
    /// with no lock held.
    ///
    /// A change that ends with an unknown result makes each withdrawal waiting
    /// for it unconfirmed. A later withdrawal has nothing left to wait for.
    pub async fn wait(self) -> Settlement {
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
        *attempt.0.relied_on() = Some(ReliedOn {
            rule: rule.clone(),
            removed: false,
        });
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
        let relied_on = entry.relied_on();
        let Some(ReliedOn { rule: allowed, .. }) = &*relied_on else {
            return Ok(());
        };
        let rules = &self.image().ok_or(AttemptRefusal::Unavailable)?.rules;
        let live = rules.iter().any(|rule| {
            rule.id == allowed.id
                && rule.rule_version == allowed.rule_version
                && rule.key.generation == entry.generation.0
        });
        live.then_some(()).ok_or(AttemptRefusal::Withdrawn)
    }

    /// Hand the change over. This is the last step under the store locks: end
    /// the commit passed to `ChangeSession::apply` with it and await nothing
    /// afterwards.
    #[cfg(any(test, permission_fixtures))]
    pub(crate) fn hand_over(
        &self,
        attempt: Attempt,
        grant: Option<&GrantRow>,
    ) -> Result<ChangeHandoff, AttemptRefusal> {
        self.recheck_attempt(&attempt, grant)?;
        attempt.0.stage.send_replace(Stage::HandedOver);
        Ok(ChangeHandoff(attempt.0))
    }

    pub(crate) fn hand_over_checked(
        &self,
        attempt: &Attempt,
    ) -> Result<ChangeHandoff, AttemptRefusal> {
        let started = attempt.0.stage.send_if_modified(|stage| {
            if *stage != Stage::Waiting {
                return false;
            }
            *stage = Stage::HandedOver;
            true
        });
        started
            .then(|| ChangeHandoff(Arc::clone(&attempt.0)))
            .ok_or(AttemptRefusal::Withdrawn)
    }

    /// The rules that Permissions still lists although they are removed and
    /// allow nothing: a change they allowed is still running. They are kept only
    /// in memory, because no call is left after a restart.
    pub(crate) fn removed_rules(&self) -> Vec<Rule> {
        self.registry.removed_rules()
    }

    /// Whether this process removed the rule while a change it allowed was
    /// running.
    pub(crate) fn removed_while_running(&self, id: &str) -> bool {
        self.registry
            .removed_while_running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(id)
    }

    /// Release the lock and return the changes that the withdrawals made under
    /// it have to wait for. Call this once, after every write of the save.
    pub(crate) fn into_drain(self) -> Drain {
        self.drain
    }
}
