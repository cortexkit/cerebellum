//! Writable Windows installs can be approved in memory for one running process.

use super::{
    lock, AnsweredQuestion, AppCode, AppIdentityUnreadable, ComputerGrants, GrantCaller, GrantNeed,
    Subject,
};
use crate::agent_grants::GrantHolder;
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

pub(super) fn revoke_conversation(state: &mut super::GrantState, conversation_key: &str) {
    state
        .process_approvals
        .retain(|(conversation, _), approval| {
            if conversation != conversation_key {
                return true;
            }
            approval.revoke();
            false
        });
}

#[derive(Debug)]
pub(super) struct ProcessApproval {
    active: AtomicBool,
    process: ProcessScope,
    holder: GrantHolder,
    card_ref: String,
}

impl ProcessApproval {
    pub(super) fn revoke(&self) {
        self.active.store(false, Ordering::Release);
    }
}

#[derive(Clone)]
pub(crate) struct ProcessApprovalUse {
    approval: Arc<ProcessApproval>,
    code: Arc<dyn AppCode>,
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
        Arc::ptr_eq(&self.approval, &other.approval) && Arc::ptr_eq(&self.code, &other.code)
    }
}

impl Eq for ProcessApprovalUse {}

impl ProcessApprovalUse {
    pub(crate) fn is_live(&self) -> bool {
        self.approval.active.load(Ordering::Acquire)
            && self
                .code
                .approved_process_alive(&(&self.approval.process).into())
            && self.approval.active.load(Ordering::Acquire)
    }

    pub(super) fn card_ref(&self) -> &str {
        &self.approval.card_ref
    }
}

impl ComputerGrants {
    pub(super) fn remember_process_approval(&self, open: &AnsweredQuestion) -> bool {
        let (
            Subject::AppProcess {
                conversation_key,
                process,
            },
            Some(holder),
        ) = (&open.subject, &open.holder)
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
        });
        if let Some(previous) = state
            .process_approvals
            .insert((conversation_key.clone(), process.bundle.clone()), approval)
        {
            previous.revoke();
        }
        true
    }

    pub(super) fn process_approval(
        &self,
        caller: &GrantCaller,
        need: &GrantNeed,
        process: &ProcessScope,
    ) -> Option<ProcessApprovalUse> {
        let GrantNeed::App { code, .. } = need else {
            return None;
        };
        let state = lock(&self.state);
        let approval = state
            .process_approvals
            .get(&(caller.conversation_key.clone(), process.bundle.clone()))?;
        if caller.holder.as_ref() != Some(&approval.holder) || *process != approval.process {
            return None;
        }
        Some(ProcessApprovalUse {
            approval: approval.clone(),
            code: code.clone(),
        })
    }
}
