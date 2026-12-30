//! Removal of one listed permission, used by both Approvals and the removal feed.

use cerebellum_core::clock::MonotonicClock;
use cortexkit_causes::Cause;

use crate::agent_grants::{shared_rows, AgentGrants};
use crate::causes::{before_any_change, Code};
use crate::cingulate_client::desk::ConsentDesk;
use crate::computer_grants::ComputerGrants;
use crate::email_rules::{self, DenialCheck};
use crate::fleet_permissions::{sentence_of, Problem};

#[cfg(any(test, permission_fixtures))]
pub struct StandInPause {
    pub looked: std::sync::Arc<tokio::sync::Notify>,
    pub resume: std::sync::Arc<tokio::sync::Notify>,
}

#[cfg(any(test, permission_fixtures))]
tokio::task_local! {
    pub static AFTER_STAND_IN_LOOK: std::cell::Cell<Option<StandInPause>>;
}

/// What `permissions.revoke` answers.
///
/// Earlier versions could also answer `kept_regranted`. The word stays reserved for
/// that meaning, because readers of the reply may still know it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RevokeOutcome {
    NotFound,
    Revoked,
    /// A "Don't allow" rule was kept because the revoke carried no device
    /// check. The person can remove it again from Permissions.
    CheckRequired,
}

#[derive(Debug)]
pub enum StoreError {
    Agent(crate::agent_grants::AgentGrantStoreError),
    EmailRules,
    /// The records behind the permissions that count on several computers.
    Shared(Problem),
    /// The rule is gone, but a Send it allowed is still being handed to Apple
    /// Mail, or that call has just timed out. A durable revoke request must
    /// stay outstanding.
    HandoffOutstanding,
    #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
    StandingRules,
    #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
    ChangeOutstanding,
}

impl StoreError {
    /// A person can do something about a "Don't allow" that needs a signature. In
    /// every other case the permissions can't be read or changed now.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Shared(problem @ Problem::LiftRequired) => problem.code(),
            _ => "permissions_unavailable",
        }
    }

    /// What is wrong. Where health says the same, it's the same code.
    pub fn trouble(&self, store: &crate::agent_grants::AgentGrants) -> Code {
        use crate::agent_grants::AgentGrantStoreError as Error;
        match self {
            Self::Agent(_) if store.change_interrupted() => Code::PermissionChangeInterrupted,
            Self::Agent(
                Error::Unreadable { .. }
                | Error::Corrupt { .. }
                | Error::UnknownVersion { .. }
                | Error::Legacy { .. },
            ) => Code::PermissionsUnreadable,
            Self::Agent(Error::WriteFailed { .. }) => Code::PermissionNotRemoved,
            Self::Agent(Error::NoMachineIdentity) => Code::ComputerIdMissing,
            Self::Agent(Error::RemovalsUnread) => Code::RemovalsStillChecked,
            Self::EmailRules => Code::EmailPermissionsUnavailable,
            Self::HandoffOutstanding => Code::MailMayStillFinish,
            #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
            Self::StandingRules => Code::PermissionsUnreadable,
            #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
            Self::ChangeOutstanding => Code::PermissionChangeInterrupted,
            Self::Shared(problem) => match problem {
                Problem::ConnectedDevicesSilent => Code::ConnectedDevicesSilent,
                Problem::CatchingUp => Code::SharedPermissionsPaused,
                Problem::LiftRequired => Code::DenyNeedsYourDevice,
                Problem::Refused(_) => Code::SharedPermissionUnusable,
                Problem::SendOutstanding => Code::MailMayStillFinish,
                Problem::Unusable(_)
                | Problem::NotOpened
                | Problem::NotSaved
                | Problem::NotRemoved(_)
                | Problem::StillCounts => sentence_of(problem).code(),
            },
        }
    }

    /// Why the permission wasn't removed. Some of these are found before anything is tried.
    /// A failed write or a part of a removal says nothing about what has changed.
    pub fn cause_of_removal(&self, store: &crate::agent_grants::AgentGrants) -> Cause {
        let cause = self.trouble(store).cause();
        match self {
            Self::Shared(
                Problem::Unusable(_)
                | Problem::NotOpened
                | Problem::ConnectedDevicesSilent
                | Problem::LiftRequired,
            ) => before_any_change(cause),
            _ => cause,
        }
    }

    pub fn message(&self, store: &crate::agent_grants::AgentGrants) -> String {
        match self {
            Self::Agent(error) => format!(
                "the agent grant store is unavailable: {}",
                store.store_error_detail(error)
            ),
            Self::Shared(problem) => problem.message().into(),
            Self::EmailRules => "the email rule store is unavailable".into(),
            Self::HandoffOutstanding => {
                "a withdrawn send is still being handed to Apple Mail".into()
            }
            #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
            Self::StandingRules => "the standing approval store is unavailable".into(),
            #[cfg(any(test, permission_fixtures, organizer_changes_reviewed))]
            Self::ChangeOutstanding => "a withdrawn change is still being handed over".into(),
        }
    }
}

/// Remove one row after the module has authenticated the Approvals route.
pub async fn revoke_direct(
    store: &AgentGrants,
    rules: &email_rules::Store,
    grants: &ComputerGrants,
    lease_clock: &impl MonotonicClock,
    desk: &ConsentDesk,
    id: &str,
) -> Result<(RevokeOutcome, bool), StoreError> {
    // Approvals promises to send a direct revoke of a denial only after a
    // device check. Read that promise when the revoke arrives, not when it
    // was sent. An old and a new process may overlap during an update, but
    // the daemon identifies both as reserved:cingulate, so the module cannot
    // tell which one sent the request.
    let check = if email_rules::is_rule_id(id)
        && desk
            .peer_features()
            .await
            .is_some_and(|features| features.deny_revoke_check)
    {
        DenialCheck::Device
    } else {
        DenialCheck::Absent
    };
    revoke(store, rules, grants, lease_clock, id, None, check).await
}

/// Service tests may model a missing device check, never assert a successful one.
#[cfg(any(test, permission_fixtures))]
pub async fn revoke_without_device_check(
    store: &AgentGrants,
    rules: &email_rules::Store,
    grants: &ComputerGrants,
    lease_clock: &impl MonotonicClock,
    id: &str,
    requested_at_ms: Option<u64>,
) -> Result<(RevokeOutcome, bool), StoreError> {
    revoke(
        store,
        rules,
        grants,
        lease_clock,
        id,
        requested_at_ms,
        DenialCheck::Absent,
    )
    .await
}

/// Revoke one listed row. `check` says whether the person passed the device
/// check; only a "Don't allow" rule for emails depends on it. The request time
/// also lets the removal account for older answers that installed related rows.
pub(crate) async fn revoke(
    store: &AgentGrants,
    rules: &email_rules::Store,
    _grants: &ComputerGrants,
    _lease_clock: &impl MonotonicClock,
    id: &str,
    requested_at_ms: Option<u64>,
    check: DenialCheck,
) -> Result<(RevokeOutcome, bool), StoreError> {
    if email_rules::is_rule_id(id) {
        // A rule id is never regranted; even an older request removes that
        // exact row. A paired device's clock can lag this computer's clock.
        let removal = rules
            .revoke_checked(id, check)
            .await
            .map_err(|error| match error {
                email_rules::Error::HandoffOutstanding => StoreError::HandoffOutstanding,
                _ => StoreError::EmailRules,
            })?;
        return Ok((rule_outcome(removal, requested_at_ms), false));
    }
    if id.starts_with(shared_rows::ID_PREFIX) {
        let unconfirmed = |problem| match problem {
            Problem::SendOutstanding => StoreError::HandoffOutstanding,
            problem => StoreError::Shared(problem),
        };
        if let Some(at_ms) = requested_at_ms {
            let older = store.remove_answers_older_than_shared(id, None, at_ms);
            older.map_err(StoreError::Agent)?;
        }
        let removed = store.remove_shared_row(id).await.map_err(unconfirmed)?;
        if removed.count != 0 {
            return Ok((RevokeOutcome::Revoked, removed.stopping));
        }
        let absent = rules.shared_absent(id).await;
        let absent = absent.map_err(|_| StoreError::HandoffOutstanding)?;
        return Ok((rule_outcome(absent, requested_at_ms), false));
    }
    let now = store.now_ms();
    #[cfg(takeover_timed_approval_reviewed)]
    {
        let timed = _grants.revoke_timed_takeover(id, _lease_clock.suspend_inclusive_now());
        if timed != RevokeOutcome::NotFound {
            return Ok((timed, false));
        }
    }
    loop {
        if let Some(at_ms) = requested_at_ms {
            // Finds something only for a row that goes with a signed permission.
            let older = store.remove_answers_older_than_shared(id, None, at_ms);
            older.map_err(StoreError::Agent)?;
        }
        let with_signed = store.remove_stand_ins(|row| row.id == id).await;
        let with_signed = with_signed.map_err(StoreError::Shared)?;
        if with_signed.count != 0 {
            return Ok((RevokeOutcome::Revoked, with_signed.stopping));
        }
        #[cfg(any(test, permission_fixtures))]
        if let Ok(Some(pause)) = AFTER_STAND_IN_LOOK.try_with(std::cell::Cell::take) {
            pause.looked.notify_one();
            pause.resume.notified().await;
        }
        let removed = store
            .revoke_with_stopping(id, now, requested_at_ms, |_agent| {
                // Withdrawing whole-computer permission also withdraws all timed
                // approvals for that agent, even when the durable revoke had to be
                // recovered and is still reported as failed.
                #[cfg(takeover_timed_approval_reviewed)]
                _grants.revoke_timed_takeover_for_agent(_agent);
            })
            .map_err(StoreError::Agent)?;
        // An answer can have written the row as one that goes only together with a signed
        // permission, just after the first look.
        let written_since = removed.0 == RevokeOutcome::NotFound
            && store.stand_ins().iter().any(|(row, _)| row.id == id);
        if !written_since {
            return Ok(removed);
        }
    }
}

fn rule_outcome(removal: email_rules::Removal, requested_at_ms: Option<u64>) -> RevokeOutcome {
    match removal {
        email_rules::Removal::Removed => RevokeOutcome::Revoked,
        // Only the revoke feed passes a request time. It delivers a request
        // again until it is confirmed, so it is told what the request did.
        email_rules::Removal::RemovedEarlier if requested_at_ms.is_some() => RevokeOutcome::Revoked,
        email_rules::Removal::RemovedEarlier | email_rules::Removal::NotFound => {
            RevokeOutcome::NotFound
        }
        email_rules::Removal::KeptDenial => RevokeOutcome::CheckRequired,
    }
}
