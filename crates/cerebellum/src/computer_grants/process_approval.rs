//! An EXE or its checked directories being writable by the Windows session
//! limits approval to one running process, in memory. The access checks cover
//! those paths, not the app's loaded dependencies. So does a runtime such as
//! `node.exe` that many apps share, because its signature doesn't say which app
//! runs in it.
//!
//! Such an approval ends when the app closes. One for a terminal also ends after
//! 30 minutes: a terminal can stay open for days, and no yes for it lasts longer.

use super::{
    lock, AnsweredQuestion, AppCode, AppIdentityUnreadable, ComputerGrants, GrantCaller, GrantNeed,
    Subject,
};
use crate::agent_grants::GrantHolder;
use crate::scope_watch::ScopeKey;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::clock::MonoInstant;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;

pub(super) const ALLOW_RUNNING_APP: &str = "allow_running_app";
pub(super) const LABEL: &str = "Allow until the app closes";
pub(super) const WARNING: &str = "Other programs can change this app's files";

/// Why an approval counts only for the running process.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ProcessApprovalReason {
    /// Other programs of the person can change the program's files.
    #[default]
    FilesCanChange,
    /// The program runs many different apps.
    SharedRuntime,
}

impl ProcessApprovalReason {
    /// The line under the choice on the card.
    pub(super) fn warning(self) -> &'static str {
        match self {
            Self::FilesCanChange => WARNING,
            Self::SharedRuntime => super::shared_runtimes::WARNING,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct ProcessScope {
    pid: u32,
    bundle: String,
    generation: String,
}

impl ProcessScope {
    pub(super) fn card_target(&self) -> String {
        // Windows process generations are decimal. A process card cannot share
        // an app-scoped card's key or be reused after a relaunch.
        format!("running:{}:{}:{}", self.pid, self.generation, self.bundle)
    }

    pub(super) fn bundle(&self) -> &str {
        &self.bundle
    }
}

impl From<ProcessGrant> for ProcessScope {
    fn from(grant: ProcessGrant) -> Self {
        Self {
            pid: grant.pid,
            bundle: grant.bundle_identity,
            generation: grant.process_generation_evidence,
        }
    }
}

impl From<&ProcessScope> for ProcessGrant {
    fn from(process: &ProcessScope) -> Self {
        Self {
            pid: process.pid,
            bundle_identity: process.bundle.clone(),
            process_generation_evidence: process.generation.clone(),
        }
    }
}

pub(super) fn read(need: &GrantNeed) -> Result<Option<ProcessScope>, AppIdentityUnreadable> {
    let GrantNeed::App {
        bundle_identity,
        code,
        ..
    } = need
    else {
        return Ok(None);
    };
    let Some(process) = code.process_approval()? else {
        return Ok(None);
    };
    if process.bundle_identity != *bundle_identity || process.validate().is_err() {
        return Err(AppIdentityUnreadable::Failed {
            detail: "the approved process does not identify this app".into(),
        });
    }
    Ok(Some(process.into()))
}

/// End every approval that `matches`, by its scope and by whose it is, and
/// every question that could still become one.
pub(super) fn revoke_matching(
    state: &mut super::GrantState,
    matches: impl Fn(&ScopeKey, Option<&GrantHolder>) -> bool,
) {
    let keep = |subject: &Subject| {
        !subject
            .process_asker()
            .is_some_and(|(scope, holder)| matches(scope, holder))
    };
    if state
        .raising_process
        .as_ref()
        .is_some_and(|subject| !keep(subject))
    {
        state.raising_process = None;
    }
    state.process_approvals.retain(|(scope, _, _), approval| {
        if !matches(scope, Some(&approval.holder)) {
            return true;
        }
        approval.revoke();
        false
    });
    state
        .questions
        .retain(|_, question| keep(&question.subject));
    state.applying.retain(|_, question| keep(&question.subject));
    state
        .open_by_subject
        .retain(|(subject, _), _| keep(subject));
}

/// The 30 minutes of a terminal's approval, on the service's elapsed clock.
struct Lease {
    from: MonoInstant,
    until: MonoInstant,
}

impl Lease {
    /// From the person's answer that is being applied. `None` when its 30
    /// minutes have passed, or without a clock to measure them.
    fn for_answer(grants: &crate::agent_grants::AgentGrants) -> Option<Self> {
        let from = grants.elapsed_now()?;
        let left = crate::cingulate_client::answer_time::thirty_minutes_left(
            from.as_nanos() / 1_000_000,
            grants.now_ms(),
        )?;
        Some(Self {
            from,
            until: from.saturating_add(Duration::from_millis(left)),
        })
    }

    /// A clock that went back proves nothing, so it ends the lease as well.
    fn runs(&self, grants: &crate::agent_grants::AgentGrants) -> bool {
        grants
            .elapsed_now()
            .is_some_and(|now| (self.from..self.until).contains(&now))
    }
}

pub(super) struct ProcessApproval {
    active: AtomicBool,
    /// Only for a terminal.
    lease: Option<Lease>,
    process: ProcessScope,
    holder: GrantHolder,
    card_ref: String,
    code: Arc<dyn AppCode>,
    /// Knows which agents no longer exist, and the time.
    agents: Arc<crate::agent_grants::AgentGrants>,
}

impl ProcessApproval {
    pub(super) fn revoke(&self) {
        self.active.store(false, Ordering::Release);
    }

    /// Whether it wasn't revoked, its agent still exists and its 30 minutes, if
    /// it has such a limit, still run. Everything that uses an approval asks
    /// this. It never waits: a launch asks it at its last step.
    fn in_force(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && !self.agents.has_ended(self.holder.agent_id())
            && self
                .lease
                .as_ref()
                .is_none_or(|lease| lease.runs(&self.agents))
    }

    fn is_live(&self) -> bool {
        self.in_force()
            && !self.became_terminal()
            && self.code.approved_process_alive(&(&self.process).into())
            && self.in_force()
    }

    /// Whether the app can be used as a terminal by now, for example because it
    /// opened a console window, and the person was asked about it as an ordinary
    /// app. The next call then asks as for a terminal. This can read the process
    /// and the windows of the desktop, so no lock may be held.
    fn became_terminal(&self) -> bool {
        self.lease.is_none()
            && super::terminal_apps::is_terminal(self.process.bundle(), self.code.as_ref())
    }
}

#[derive(Clone)]
pub(crate) struct ProcessApprovalUse {
    approval: Arc<ProcessApproval>,
}

impl std::fmt::Debug for ProcessApprovalUse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessApprovalUse")
            .field("process", &self.approval.process)
            .finish_non_exhaustive()
    }
}

impl PartialEq for ProcessApprovalUse {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.approval, &other.approval)
    }
}

impl Eq for ProcessApprovalUse {}

impl ProcessApprovalUse {
    pub(crate) fn is_live(&self) -> bool {
        self.approval.is_live()
    }

    /// For a launch's final admission after `is_live` succeeded: whether the
    /// approval is still in force, without asking the OS about the process.
    #[cfg(any(windows, test))]
    pub(crate) fn still_approved(&self) -> bool {
        self.approval.in_force()
    }

    pub(super) fn card_ref(&self) -> &str {
        &self.approval.card_ref
    }
}

/// Whether the approval that this card asks for ends after 30 minutes.
pub(super) fn ends_by_itself(open: &AnsweredQuestion) -> bool {
    match (&open.subject, &open.process_code) {
        (Subject::AppProcess { process, .. }, Some(code)) => {
            super::terminal_apps::is_terminal(process.bundle(), code.as_ref())
        }
        _ => false,
    }
}

impl ComputerGrants {
    #[cfg(any(windows, test))]
    pub(crate) fn exact_process_approval(
        &self,
        caller: &GrantCaller,
        canonical_identity: &str,
    ) -> Option<ProcessGrant> {
        let scope = caller.scope.as_ref()?;
        let approval = lock(&self.state)
            .process_approvals
            .get(&(
                scope.clone(),
                caller.conversation_key.clone(),
                canonical_identity.to_owned(),
            ))?
            .clone();
        (caller.holder.as_ref() == Some(&approval.holder) && approval.is_live())
            .then(|| (&approval.process).into())
    }

    pub(crate) fn has_live_process_approvals(&self, scope: &ScopeKey) -> bool {
        let approvals: Vec<_> = lock(&self.state)
            .process_approvals
            .iter()
            .filter(|((key, _, _), _)| key == scope)
            .map(|(key, approval)| (key.clone(), Arc::clone(approval)))
            .collect();
        let mut live = false;
        for (key, approval) in approvals {
            if approval.is_live() {
                live = true;
            } else {
                approval.revoke();
                let mut state = lock(&self.state);
                if state
                    .process_approvals
                    .get(&key)
                    .is_some_and(|current| Arc::ptr_eq(current, &approval))
                {
                    state.process_approvals.remove(&key);
                }
            }
        }
        live
    }

    /// End everything that was allowed until the app closes for an agent that no
    /// longer exists, in all of its sessions. Call it after
    /// [`crate::agent_grants::AgentGrants::remove_agent`], which makes
    /// [`Self::remember_process_approval`] refuse an answer that comes later.
    pub(crate) fn revoke_process_approvals_for_agent(&self, agent: &str) {
        revoke_matching(&mut lock(&self.state), |_, holder| {
            holder.is_some_and(|holder| holder.agent_id() == agent)
        });
    }

    /// Every agent that has such an approval or is being asked about one. No
    /// file names it for that.
    pub(crate) fn agents_with_process_approvals(&self) -> std::collections::BTreeSet<String> {
        let state = lock(&self.state);
        // A question stays in `applying` after its answer took effect.
        let applying = state
            .applying
            .values()
            .filter(|question| !*question.completion.borrow());
        let asking = state
            .questions
            .values()
            .chain(applying)
            .map(|question| &question.subject)
            .chain(&state.raising_process)
            .filter_map(|subject| subject.process_asker()?.1);
        state
            .process_approvals
            .values()
            .map(|approval| &approval.holder)
            .chain(asking)
            .map(|holder| holder.agent_id().to_owned())
            .collect()
    }

    pub(super) fn remember_process_approval(&self, open: &AnsweredQuestion) -> bool {
        let (
            Subject::AppProcess {
                conversation_key,
                process,
                scope,
                ..
            },
            Some(holder),
            Some(code),
        ) = (&open.subject, &open.holder, &open.process_code)
        else {
            return false;
        };
        if conversation_key.is_empty() {
            return false;
        }
        let lease = if ends_by_itself(open) {
            match Lease::for_answer(&self.agent_grants) {
                Some(lease) => Some(lease),
                None => return false,
            }
        } else {
            None
        };
        let mut state = lock(&self.state);
        if !state.applying.contains_key(&open.card_ref) {
            return false;
        }
        // Asked with the state locked, which the removal of a deleted agent locks
        // after it marked the agent as ended. So it either finds this approval
        // or is seen here.
        if self.agent_grants.has_ended(holder.agent_id()) {
            return false;
        }
        let approval = Arc::new(ProcessApproval {
            active: AtomicBool::new(true),
            lease,
            process: process.clone(),
            holder: holder.clone(),
            card_ref: open.card_ref.clone(),
            code: code.clone(),
            agents: Arc::clone(&self.agent_grants),
        });
        if let Some(previous) = state.process_approvals.insert(
            (
                scope.clone(),
                conversation_key.clone(),
                process.bundle.clone(),
            ),
            approval,
        ) {
            previous.revoke();
        }
        true
    }

    pub(super) fn process_approval(
        &self,
        caller: &GrantCaller,
        process: &ProcessScope,
    ) -> Option<ProcessApprovalUse> {
        let scope = caller.scope.as_ref()?;
        let approval = Arc::clone(lock(&self.state).process_approvals.get(&(
            scope.clone(),
            caller.conversation_key.clone(),
            process.bundle.clone(),
        ))?);
        (caller.holder.as_ref() == Some(&approval.holder)
            && *process == approval.process
            && approval.in_force()
            && !approval.became_terminal())
        .then_some(ProcessApprovalUse { approval })
    }
}
