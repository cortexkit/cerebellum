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
pub use read::Call;
pub(in crate::mail_address) use read::{Proof, Query};
pub(crate) use read::{Question, Reading};
pub use send::{activity, deliver, refuse, Delivery};

#[derive(Clone)]
pub struct Config {
    pub machine: subc_protocol::MachineId,
    pub data_home: PathBuf,
    #[cfg(any(test, ability_fixtures))]
    clock: Option<u64>,
}

impl Config {
    pub fn new(machine: subc_protocol::MachineId, data_home: PathBuf) -> Self {
        Self {
            machine,
            data_home,
            #[cfg(any(test, ability_fixtures))]
            clock: None,
        }
    }

    #[cfg(any(test, ability_fixtures))]
    pub(crate) fn set_clock(&mut self, now: u64) {
        self.clock = Some(now);
    }
}

pub struct Services<'a> {
    pub store: Option<&'a Arc<AbilityGrants>>,
    pub worker: Option<&'a MailWorker>,
    pub activity: &'a ActivityLog,
    pub build_reply: BuildReply,
    pub send_frame: &'a SendFrame<'a>,
    pub send_stored: &'a SendStored<'a>,
}

pub struct Answer {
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
    pub fn count(&self) -> usize {
        self.count
    }
}
