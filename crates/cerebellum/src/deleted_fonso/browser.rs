//! End what a Fonso has running, then delete its own browser.

use std::{collections::BTreeSet, path::Path, sync::Arc};

use super::Counts;
use crate::{
    management::ManagementPlane,
    profile::deleted::DurableDeletion,
    profile_custody::{ProfileCustodyAcquisition, ProfileCustodyKey, ProfileCustodyLocks},
    scope_watch::ScopeKey,
    user_browser_bridge::{ClaimRelease, Route},
    Planes,
};

/// The routes on which this Fonso itself acts.
fn routes_of(planes: &Planes, agent: &str) -> Vec<((u16, u32), crate::AcceptedBindFacts)> {
    planes
        .routes
        .inner
        .read()
        .expect("route bindings lock poisoned")
        .iter()
        .filter(|(_, facts)| {
            facts.admits_session_calls()
                && facts.agent_project_id_attested
                && facts.identity.agent_project_id == agent
        })
        .map(|(route, facts)| (*route, facts.clone()))
        .collect()
}

/// Whether another Fonso acts in the conversation. The key is only a label, and
/// what is ended by it must not be another Fonso's.
fn has_other_agent(planes: &Planes, agent: &str, conversation: &str) -> bool {
    planes
        .routes
        .inner
        .read()
        .expect("route bindings lock poisoned")
        .values()
        .any(|facts| {
            facts.admits_session_calls()
                && facts.identity.conversation_key == conversation
                && facts.identity.agent_project_id != agent
        })
}

/// Withdraw its cards, give back its tabs in the person's Chrome and close its
/// browsers, each as at the end of a session.
pub(super) async fn end_live_work(
    planes: &Planes,
    agent: &str,
    launched: BTreeSet<String>,
    counts: &mut Counts,
) {
    if let Ok(cards) = planes.consent.forget_agent(agent) {
        counts.add("open_cards", cards);
    }
    let mut conversations = launched;
    for ((channel, epoch), facts) in routes_of(planes, agent) {
        if let Some(stamp) = &facts.scope {
            let key = ScopeKey::from_stamp(stamp);
            if let Some(route) = planes.user_browser.target().end_session(&key) {
                planes
                    .user_browser
                    .goodbye(route, ClaimRelease::SessionEnded);
            }
        }
        planes
            .user_browser
            .goodbye(Route { channel, epoch }, ClaimRelease::SessionEnded);
        conversations.insert(facts.identity.conversation_key);
    }
    conversations.retain(|conversation| !has_other_agent(planes, agent, conversation));
    for conversation in &conversations {
        planes.image_handles.end_conversation(conversation);
    }
    crate::revoke_scope(planes, &conversations).await;
}

pub(super) async fn known_agents(planes: &Planes) -> BTreeSet<String> {
    on_profiles(planes, |management| {
        let profiles = management.existing_profiles().ok()??;
        profiles.registry().durable_projects().ok()
    })
    .await
    .unwrap_or_default()
}

/// Delete the folders of a deletion that was interrupted after its Fonso was
/// proven gone.
pub(super) async fn finish_deletions(planes: &Planes) {
    on_profiles(planes, |management| {
        let profiles = management.existing_profiles().ok()??;
        profiles.registry().finish_deletions().ok()
    })
    .await;
}

/// Whether the Fonso has no browser profile here any more.
pub(super) async fn delete_profile(planes: &Planes, agent: &str, counts: &mut Counts) -> bool {
    let owned = agent.to_owned();
    let executable = planes
        .browser_config
        .as_ref()
        .and_then(|config| config.executable_path.clone());
    let deleted = on_profiles(planes, move |management| {
        delete(management, &owned, executable.as_deref())
    })
    .await;
    match deleted {
        Some(DurableDeletion::Deleted) => counts.add("browser_profiles", 1),
        Some(DurableDeletion::FolderLeft) => counts.add("browser_profiles_unfinished", 1),
        Some(DurableDeletion::NoProfile) => {}
        None => return false,
    }
    true
}

/// `None` when anything about the profile is in doubt. It is then unchanged, or
/// at a step from which the next attempt goes on.
fn delete(
    management: &ManagementPlane,
    agent: &str,
    executable: Option<&Path>,
) -> Option<DurableDeletion> {
    let Some(profiles) = management.existing_profiles().ok()? else {
        return Some(DurableDeletion::NoProfile);
    };
    let registry = profiles.registry();
    if !registry.durable_projects().ok()?.contains(agent) {
        return Some(DurableDeletion::NoProfile);
    }
    // A launch takes the same custody first. While a browser of this profile
    // runs, or couldn't be proven to have ended, it is taken.
    let mut locks = ProfileCustodyLocks::open_filesystem(registry.root().canonical_path()).ok()?;
    let holder = locks.mint_holder().ok()?;
    let Ok(ProfileCustodyAcquisition::Acquired(claim)) =
        locks.acquire(ProfileCustodyKey::durable(agent), holder)
    else {
        return None;
    };
    let deleted =
        registry.delete_durable_for_good(agent, |folder| is_unused(folder, executable), |_| Ok(()));
    let _ = locks.release_exact(&claim);
    deleted.ok()
}

#[cfg(unix)]
fn is_unused(folder: &Path, executable: Option<&Path>) -> bool {
    use crate::launch_recovery::{read_profile_evidence, SystemProcessTable};
    read_profile_evidence(folder, executable, &SystemProcessTable)
        .permits_clear()
        .is_ok()
}

/// A browser keeps files in its profile open, and Windows moves no folder while
/// anything in it is open. So the move itself is the proof.
#[cfg(windows)]
fn is_unused(_folder: &Path, _executable: Option<&Path>) -> bool {
    true
}

async fn on_profiles<T: Send + 'static>(
    planes: &Planes,
    work: impl FnOnce(&ManagementPlane) -> Option<T> + Send + 'static,
) -> Option<T> {
    let management = Arc::clone(&planes.management);
    tokio::task::spawn_blocking(move || work(&management))
        .await
        .ok()
        .flatten()
}
