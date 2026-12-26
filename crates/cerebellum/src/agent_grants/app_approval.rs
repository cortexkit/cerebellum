//! The setting `computer_use.app_approval`. With `signed_apps`, a signed app is used
//! without a card. The row that is saved for it shows the person what each agent has
//! used. It is no permission of its own: it counts only while the setting stands.

use std::sync::atomic::{AtomicU8, Ordering};

use super::{AgentGrant, AgentGrants};

/// What the settings that are in force now say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum AppApproval {
    /// Nobody knows: no settings have arrived yet, or the last ones can't be read.
    /// No such row counts, but none is deleted for it either.
    Unread,
    EachApp,
    SignedApps,
}

/// An atomic, because the last check before a launch reads it and mustn't wait.
pub(super) struct CurrentAppApproval(AtomicU8);

impl Default for CurrentAppApproval {
    fn default() -> Self {
        Self(AtomicU8::new(AppApproval::Unread as u8))
    }
}

impl CurrentAppApproval {
    fn is(&self, setting: AppApproval) -> bool {
        self.0.load(Ordering::Acquire) == setting as u8
    }
}

impl AgentGrants {
    /// Put the setting in force. Calls that are running check their permissions
    /// again at once, as after a removal.
    pub(crate) fn apply_app_approval(&self, setting: AppApproval) {
        if self.app_approval.0.swap(setting as u8, Ordering::AcqRel) != setting as u8 {
            self.wake_running_uses();
        }
    }

    pub(super) fn signed_apps_need_no_card(&self) -> bool {
        self.app_approval.is(AppApproval::SignedApps)
    }

    /// Whether the setting lets this row count. It says nothing about a row that the
    /// person gave on a card.
    pub(super) fn setting_allows(&self, row: &AgentGrant) -> bool {
        !row.setting_issued() || self.signed_apps_need_no_card()
    }

    /// Whether the row is one of this computer that the setting has ended. An older
    /// version would still use it, so it leaves the file at the next write.
    pub(super) fn ended_by_setting(&self, row: &AgentGrant) -> bool {
        row.setting_issued()
            && self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
            && self.app_approval.is(AppApproval::EachApp)
    }
}
