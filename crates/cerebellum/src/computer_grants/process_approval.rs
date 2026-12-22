//! An EXE or its checked directories being writable by the Windows session
//! limits approval to one running process, in memory. The access checks cover
//! those paths, not the app's loaded dependencies.

use super::{
    lock, AnsweredQuestion, AppCode, AppIdentityUnreadable, ComputerGrants, GrantCaller, GrantNeed,
    Subject,
};
use crate::agent_grants::GrantHolder;
use crate::scope_watch::ScopeKey;
use cerebellum_computer::platform::ProcessGrant;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub(super) const ALLOW_RUNNING_APP: &str = "allow_running_app";
pub(super) const LABEL: &str = "Allow until the app closes";
pub(super) const WARNING: &str = "Other programs can change this app's files";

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

pub(super) fn revoke_scopes(state: &mut super::GrantState, matches: impl Fn(&ScopeKey) -> bool) {
    if state.raising_process_in.as_ref().is_some_and(&matches) {
        state.raising_process_in = None;
    }
    state.process_approvals.retain(|(scope, _, _), approval| {
        if !matches(scope) {
            return true;
        }
        approval.revoke();
        false
    });
    let keep = |subject: &Subject| !subject.process_scope().is_some_and(&matches);
    state
        .questions
        .retain(|_, question| keep(&question.subject));
    state.applying.retain(|_, question| keep(&question.subject));
    state
        .open_by_subject
        .retain(|(subject, _), _| keep(subject));
}

pub(super) struct ProcessApproval {
    active: AtomicBool,
    process: ProcessScope,
    holder: GrantHolder,
    card_ref: String,
    code: Arc<dyn AppCode>,
}

impl ProcessApproval {
    pub(super) fn revoke(&self) {
        self.active.store(false, Ordering::Release);
    }

    fn is_live(&self) -> bool {
        self.active.load(Ordering::Acquire)
            && self.code.approved_process_alive(&(&self.process).into())
            && self.active.load(Ordering::Acquire)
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
        self.approval.active.load(Ordering::Acquire)
    }

    pub(super) fn card_ref(&self) -> &str {
        &self.approval.card_ref
    }
}

impl ComputerGrants {
    #[cfg(windows)]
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
        let mut state = lock(&self.state);
        if !state.applying.contains_key(&open.card_ref) {
            return false;
        }
        let approval = Arc::new(ProcessApproval {
            active: AtomicBool::new(true),
            process: process.clone(),
            holder: holder.clone(),
            card_ref: open.card_ref.clone(),
            code: code.clone(),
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
        let state = lock(&self.state);
        let approval = state.process_approvals.get(&(
            scope.clone(),
            caller.conversation_key.clone(),
            process.bundle.clone(),
        ))?;
        if caller.holder.as_ref() != Some(&approval.holder) || *process != approval.process {
            return None;
        }
        Some(ProcessApprovalUse {
            approval: approval.clone(),
        })
    }
}
