//! Serve reads of the assigned Inbox with the module's admission and delivery services.

mod memory;
mod read;
mod send;

use std::{path::PathBuf, sync::Arc};

use cerebellum_core::{activity::ActivityLog, runtime::error::ModuleError};
use cerebellum_permissions::ability_grants::{mail_limit::AssignedMail, AbilityGrants};
use cortexkit_role_tool_provider::result::ToolResult;
use tokio::time::Instant;

use crate::ability::call::AbilityCall;
use crate::ability_use::release::{
    BuildReply, DeliveryCheck, ReplyAddress, SendFrame, SendStored, StoredDelivery,
};

use super::super::{
    assigned_tool::{self, Action, Refusal},
    MailWorker,
};

pub(in crate::mail_address) use memory::{Learned, Memory, NonMatch, Slot};
pub(crate) use read::{Call, Question, Reading};
pub(in crate::mail_address) use read::{Proof, Query};
pub(crate) use send::{activity, deliver, refuse, Delivery};

#[derive(Clone)]
pub(crate) struct Config {
    pub(crate) machine: subc_protocol::MachineId,
    pub(crate) data_home: PathBuf,
    #[cfg(test)]
    pub(crate) clock: Option<u64>,
}

pub(crate) struct Services<'a> {
    pub(crate) store: Option<&'a Arc<AbilityGrants>>,
    pub(crate) worker: Option<&'a MailWorker>,
    pub(crate) activity: &'a ActivityLog,
    pub(crate) build_reply: BuildReply,
    pub(crate) send_frame: &'a SendFrame<'a>,
    pub(crate) send_stored: &'a SendStored<'a>,
}

pub(crate) struct Answer {
    result: ToolResult,
    count: usize,
    store: Arc<AbilityGrants>,
    before: Arc<AssignedMail>,
    after: AssignedMail,
    assignment: String,
    end: Instant,
    references: memory::Pending,
}

impl Answer {
    pub(crate) fn count(&self) -> usize {
        self.count
    }
}
