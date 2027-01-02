//! Card effects publish to the same machine-bound store used by dispatch.

use super::{
    AnsweredQuestion, AppCode, ComputerGrants, ConsentContext, GrantAdmission, GrantCaller,
    GrantNeed,
};
use crate::agent_grants::{
    AgentGrant, AgentGrantStoreError, GrantHolder, GrantSubject, GrantUse, SETTING_APP_APPROVAL,
};

impl ComputerGrants {
    pub(super) async fn admit_signed_app(
        &self,
        context: &ConsentContext,
        need: &GrantNeed,
        cancel: &crate::CancelHandle,
    ) -> Option<GrantAdmission> {
        let pending = self.agent_grants.signed_apps_unconfirmed();
        if pending {
            // Only try the wider setting on a live session where it could replace
            // a card. Failing to confirm leaves the ordinary card path available.
            context.carrier.as_ref()?.live().ok()?;
            let (candidate, code) = self.signed_app_candidate(&context.caller, need)?;
            if !self
                .agent_grants
                .signed_apps_could_spare_card(&candidate, |signer| {
                    code.satisfies(signer).unwrap_or(false)
                })
            {
                return None;
            }
            let _parked = context
                .park_guard
                .as_ref()
                .map(|guard| guard.park_on_consent());
            let _park_clock = cerebellum_core::runtime::clock::park_clock();
            if !self.agent_grants.confirm_signed_apps(cancel).await {
                return None;
            }
        }
        let used = self.grant_signed_app(&context.caller, need)?;
        crate::grant_enforcement::track(&used);
        Some(GrantAdmission {
            row: Some(used),
            waited: pending,
            ..GrantAdmission::default()
        })
    }

    pub(super) fn grant_signed_app(
        &self,
        caller: &GrantCaller,
        need: &GrantNeed,
    ) -> Option<GrantUse> {
        if !self.agent_grants.signed_apps_need_no_card() {
            return None;
        }
        let (candidate, _) = self.signed_app_candidate(caller, need)?;
        let now = candidate.granted_at_ms;
        self.agent_grants
            .issue_from_app_setting(candidate, now)
            .ok()?;
        self.authorizing_row(caller, need)
    }

    fn signed_app_candidate<'a>(
        &self,
        caller: &GrantCaller,
        need: &'a GrantNeed,
    ) -> Option<(AgentGrant, &'a dyn AppCode)> {
        let GrantNeed::App {
            bundle_identity,
            code,
            ..
        } = need
        else {
            return None;
        };
        let holder = caller.holder.as_ref()?;
        let identity = code.identity().ok()?;
        if !self.offers_always(caller, need, Some(&identity))
            || crate::chat_services::of_app(bundle_identity, code.as_ref())
            || !(identity
                .team_id
                .as_ref()
                .is_some_and(|team| !team.is_empty())
                || identity.apple_anchored)
            || identity.designated_requirement.trim().is_empty()
            || !code
                .satisfies(&identity.designated_requirement)
                .unwrap_or(false)
        {
            return None;
        }
        let candidate = AgentGrant {
            id: String::new(),
            holder: holder.clone(),
            subject: GrantSubject::App(bundle_identity.clone()),
            browser_target: None,
            machine_uuid: self.agent_grants.machine_uuid()?.into(),
            granted_at_ms: self.agent_grants.now_ms(),
            expires_at_ms: None,
            card_ref: Some(SETTING_APP_APPROVAL.into()),
            max_level: 4,
            hazards: vec![],
            team_id: identity.team_id,
            designated_requirement: Some(identity.designated_requirement),
        };
        Some((candidate, code.as_ref()))
    }

    pub(super) fn write_agent_answer(
        &self,
        open: &AnsweredQuestion,
        always: bool,
    ) -> Result<(), AgentGrantStoreError> {
        self.write_agent_answer_for(open, always, false)
    }

    pub(super) fn write_agent_answer_for(
        &self,
        open: &AnsweredQuestion,
        always: bool,
        whole: bool,
    ) -> Result<(), AgentGrantStoreError> {
        let holder = open
            .holder
            .clone()
            .ok_or(AgentGrantStoreError::NoMachineIdentity)?;
        if always && !matches!(holder, GrantHolder::Head { .. }) {
            return Err(AgentGrantStoreError::NoMachineIdentity);
        }
        let subject = super::cards::subject(open, whole)?;
        let now = self.agent_grants.now_ms();
        let window = if always {
            None
        } else {
            match crate::cingulate_client::answer_time::thirty_minute_window(now) {
                Some(window) if self.can_be_timed(open) => Some(window),
                // The answer's 30 minutes ran out before it was applied: it
                // settles, and grants nothing.
                _ => return Ok(()),
            }
        };
        self.agent_grants.upsert_app_answer(
            AgentGrant {
                id: String::new(),
                holder,
                subject,
                browser_target: None,
                machine_uuid: self
                    .agent_grants
                    .machine_uuid()
                    .ok_or(AgentGrantStoreError::NoMachineIdentity)?
                    .into(),
                granted_at_ms: window.map_or(now, |(start, _)| start),
                expires_at_ms: window.map(|(_, end)| end),
                card_ref: Some(open.card_ref.clone()),
                max_level: 4,
                hazards: vec![],
                team_id: open
                    .identity
                    .as_ref()
                    .and_then(|identity| identity.team_id.clone()),
                designated_requirement: open
                    .identity
                    .as_ref()
                    .map(|identity| identity.designated_requirement.clone()),
            },
            now,
        )?;
        Ok(())
    }
}

impl ComputerGrants {
    pub(super) fn list_agent_app_grants(&self) -> serde_json::Value {
        let store = &self.agent_grants;
        let rows = match store.live_rows(None, store.now_ms()) {
            Ok(rows) => rows,
            Err(error) => {
                let detail = store.store_error_detail(&error);
                return serde_json::json!({"grants":[],"other_machine_grants":[],"unbound_grants":[],"store":{"state":"unreadable","reason":"grant_store_unreadable","detail":detail}});
            }
        };
        let mut bound = Vec::new();
        let mut unbound = Vec::new();
        for row in rows {
            if row.expires_at_ms.is_some() || !matches!(row.holder, GrantHolder::Head { .. }) {
                continue;
            }
            let GrantSubject::App(bundle) = &row.subject else {
                continue;
            };
            let mut described = serde_json::json!({"grantee":row.holder.agent_id(),"bundle_identity":bundle,"created_at_ms":row.granted_at_ms});
            if let Some(team) = &row.team_id {
                described["team_id"] = serde_json::json!(team);
            }
            if row
                .designated_requirement
                .as_ref()
                .is_some_and(|requirement| !requirement.is_empty())
            {
                bound.push(described);
            } else {
                unbound.push(described);
            }
        }
        serde_json::json!({"grants":bound,"other_machine_grants":[],"unbound_grants":unbound,"store":{"state":"loaded"}})
    }

    pub(super) fn revoke_agent_app_grants(
        &self,
        grantee: &str,
        bundle: &str,
        dry_run: bool,
    ) -> serde_json::Value {
        let store = &self.agent_grants;
        let now = store.now_ms();
        let matches = |row: &AgentGrant| {
            row.expires_at_ms.is_none()
                && matches!(&row.holder, GrantHolder::Head { agent_id } if agent_id == grantee)
                && row.subject == GrantSubject::App(bundle.into())
        };
        let rows = match store.live_rows(None, now) {
            Ok(rows) => rows,
            Err(_) => {
                let remedy = store
                    .pending_recovery_remedy()
                    .unwrap_or("The file with the saved permissions can't be read. Tell the person to repair or remove it, then to restart Browser and Computer Use with `ck module restart cerebellum`.");
                return serde_json::json!({"outcome":"store_unavailable","reason":"grant_store_unreadable","remedy":remedy});
            }
        };
        let count = rows.iter().filter(|row| matches(row)).count();
        if count == 0 {
            return serde_json::json!({"outcome":"grant_not_found"});
        }
        if dry_run {
            return serde_json::json!({"outcome":"would_revoke","records":count});
        }
        match store.revoke_matching(now, matches) {
            Ok(ids) => serde_json::json!({"outcome":"revoked","records":ids.len()}),
            Err(_) => {
                let remedy = store.pending_recovery_remedy().unwrap_or(
                    "the grant is still in force; check the data directory is writable and retry",
                );
                serde_json::json!({"outcome":"revoke_failed","reason":"grant_store_write_failed","remedy":remedy})
            }
        }
    }
}

#[cfg(test)]
impl ComputerGrants {
    /// Retain an already-held permission only when an action will use it.
    /// Unlike `require`, this never asks a question when authority is absent.
    pub(crate) fn retain_held(&self, caller: &super::GrantCaller, need: &super::GrantNeed) -> bool {
        self.authorizing_row(caller, need).is_some_and(|used| {
            crate::grant_enforcement::track(&used);
            true
        })
    }
}
