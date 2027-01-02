//! The setting `computer_use.app_approval`. With `signed_apps`, a signed app is used
//! without a card. The row that is saved for it shows the person what each agent has
//! used. It is no permission of its own: it counts only while the setting is confirmed.

use std::sync::atomic::{AtomicU8, Ordering};

use super::app_use_approval::{Approval, DeclineHold};
use super::{lock, AgentGrant, AgentGrants, GrantSubject};

const SUMMARY: &str = "Let Fonsos use signed apps without asking";

/// What the settings that are in force now say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AppApproval {
    /// Nobody knows: no settings have arrived yet, or the last ones can't be read.
    /// No such row counts, but none is deleted for it either.
    Unread,
    EachApp,
    // Like EachApp for admission, but the old rows can count again after confirmation.
    UnconfirmedSignedApps,
    SignedApps,
}

pub(super) struct CurrentAppApproval {
    confirmation: Approval<AppApproval>,
    // The last check before a launch reads the effective setting without waiting.
    effective: AtomicU8,
}

impl Default for CurrentAppApproval {
    fn default() -> Self {
        Self {
            confirmation: Approval::new(DeclineHold::UntilSettingChanges),
            effective: AtomicU8::new(AppApproval::Unread as u8),
        }
    }
}

impl CurrentAppApproval {
    fn is(&self, setting: AppApproval) -> bool {
        self.effective.load(Ordering::Acquire) == setting as u8
    }
}

impl AgentGrants {
    /// Put the setting in force. Calls that are running check their permissions
    /// again at once, as after a removal.
    pub fn apply_app_approval(&self, setting: AppApproval) {
        if self
            .app_approval
            .confirmation
            .observe_with(Some(setting), || {
                self.app_approval
                    .effective
                    .store(setting as u8, Ordering::Release);
            })
        {
            self.wake_running_uses();
        }
    }

    pub(crate) fn signed_apps_need_no_card(&self) -> bool {
        self.app_approval.is(AppApproval::SignedApps)
    }

    pub(crate) fn signed_apps_unconfirmed(&self) -> bool {
        self.app_approval.is(AppApproval::UnconfirmedSignedApps)
    }

    pub(crate) async fn confirm_signed_apps(&self, cancel: &crate::CancelHandle) -> bool {
        self.app_approval
            .confirmation
            .confirm(AppApproval::UnconfirmedSignedApps, SUMMARY, cancel, || {
                self.app_approval
                    .effective
                    .store(AppApproval::SignedApps as u8, Ordering::Release);
            })
            .await
            .is_ok()
    }

    /// Only decides whether confirmation is worth asking for. Dormant rows are
    /// otherwise hidden until confirmation, and this check cannot authorize use.
    pub(crate) fn signed_apps_could_spare_card(
        &self,
        candidate: &AgentGrant,
        satisfies: impl FnOnce(&str) -> bool,
    ) -> bool {
        let GrantSubject::App(app) = &candidate.subject else {
            return false;
        };
        if crate::chat_services::named_app(app) {
            return false;
        }
        let agent = candidate.holder.agent_id();
        if self.has_ended(agent) || !lock(&self.app_approval_exceptions).may_grant(agent, app) {
            return false;
        }
        let dormant_signer = {
            let state = self.state.lock();
            let Ok(stored) = state.stored() else {
                return false;
            };
            stored
                .grants
                .iter()
                .find(|row| {
                    row.setting_issued()
                        && row.same_identity(candidate)
                        && !row.outdated()
                        && row.unexpired(candidate.granted_at_ms)
                })
                .map(|row| row.designated_requirement.clone())
        };
        dormant_signer.is_none_or(|signer| signer.is_some_and(|signer| satisfies(&signer)))
    }

    /// Whether the setting lets this row count. It says nothing about a row that the
    /// person gave on a card.
    pub(super) fn setting_allows(&self, row: &AgentGrant) -> bool {
        !row.setting_issued() || (self.signed_apps_need_no_card() && !names_chat_app(row))
    }

    /// Whether the row is one of this computer that the setting has ended. An older
    /// version would still use it, so it leaves the file at the next write.
    pub(super) fn ended_by_setting(&self, row: &AgentGrant) -> bool {
        row.setting_issued()
            && self.machine_uuid.as_deref() == Some(row.machine_uuid.as_str())
            && (self.app_approval.is(AppApproval::EachApp) || names_chat_app(row))
    }
}

fn names_chat_app(row: &AgentGrant) -> bool {
    matches!(&row.subject, GrantSubject::App(app) if crate::chat_services::named_app(app))
}
