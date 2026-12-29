//! Remove what a person allowed or refused a Fonso, store by store, in the way
//! that a person's removal does it.

use std::collections::BTreeSet;

use super::Counts;
use crate::{
    ability_catalog::reconcile::Reconciler, ability_grants::StoreError,
    blocking_permits::block_in_place_if_supported, mail_handoffs::Drain, Planes,
};

pub(super) async fn known_agents(planes: &Planes) -> BTreeSet<String> {
    let management = &planes.management;
    let mut known = block_in_place_if_supported(|| {
        let mut known = management.agent_grants().agents_with_rows();
        if let Some(Ok(agents)) = management
            .abilities
            .ability_grants
            .as_ref()
            .map(|store| store.agents_with_rows())
        {
            known.extend(agents);
        }
        if let Ok(Some(catalog)) = crate::ability_catalog::installations(planes.catalog.as_deref())
        {
            known.extend(catalog.agents_with_markers().unwrap_or_default());
        }
        known
    });
    known.extend(
        management
            .abilities
            .email_rules
            .agents_with_rules()
            .await
            .unwrap_or_default(),
    );
    let shared = management
        .abilities
        .email_rules
        .shared_rules()
        .allows()
        .await;
    known.extend(shared.into_iter().map(|allow| allow.agent_id));
    known
}

/// Whether every row is durably gone. One store that fails doesn't keep the
/// others from being cleared.
pub(super) async fn remove(planes: &Planes, agent: &str, counts: &mut Counts) -> bool {
    let management = &planes.management;
    let grants = management
        .agent_grants()
        .remove_agent(agent, counts)
        .await
        .is_ok();
    // These two are kept in memory only, for sessions that may still run.
    #[cfg(any(windows, test))]
    management
        .apps
        .computer_grants()
        .revoke_process_approvals_for_agent(agent);
    #[cfg(takeover_timed_approval_reviewed)]
    management
        .apps
        .computer_grants()
        .revoke_timed_takeover_for_agent(agent);

    let abilities = match block_in_place_if_supported(|| remove_abilities(planes, agent, counts)) {
        Ok((drain, complete)) => {
            settle(drain).await;
            complete
        }
        Err(_) => false,
    };
    let rules = match management.abilities.email_rules.remove_agent(agent).await {
        Ok((removed, drain)) => {
            counts.add("email_rules", removed);
            settle(Some(drain)).await;
            true
        }
        Err(_) => false,
    };
    // Perhaps no later call removes the text of an earlier email.
    management.abilities.email_rules.leftovers.try_now();
    grants && abilities && rules
}

/// An email or draft that was already handed to Apple Mail can't be taken back.
/// Wait for it as long as a person's removal does.
async fn settle(drain: Option<Drain>) {
    if let Some(drain) = drain {
        let _ = drain.wait().await;
    }
}

/// The emails to wait for, and whether everything is gone, also the entries that
/// the ability catalog keeps for permissions it withdrew from this Fonso.
fn remove_abilities(
    planes: &Planes,
    agent: &str,
    counts: &mut Counts,
) -> Result<(Option<Drain>, bool), StoreError> {
    let management = &planes.management;
    let Some(store) = &management.abilities.ability_grants else {
        return Ok((None, true));
    };
    // An update of the abilities can be on its way, and then nothing can be
    // removed yet. The Fonso's running calls end all the same.
    store.end_agent(agent)?;
    let catalog = crate::ability_catalog::installations(planes.catalog.as_deref())?;
    let _commit = catalog.map(Reconciler::serving).transpose()?;
    let (changes, drain) = store.remove_agent(agent, || {
        management.abilities.email_rules.handoffs.for_agent(agent)
    })?;
    counts.add("ability_grants", changes.len());
    // An entry that stays is found again at the next attempt. The rows are gone by
    // then, so what became of them is said now.
    let catalog_cleared = catalog.is_none_or(|catalog| {
        catalog
            .agent_removed(agent, changes.iter().map(|change| change.ability.as_str()))
            .is_ok()
    });
    for change in changes {
        planes.calls.events.ability_access_changed(change);
    }
    Ok((Some(drain), catalog_cleared))
}
