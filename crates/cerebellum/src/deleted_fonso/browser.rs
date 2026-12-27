//! End what a Fonso has running, then delete its own browser.

use std::{collections::BTreeSet, path::Path, sync::Arc};

use super::Counts;
#[cfg(windows)]
use crate::profile_custody::{
    FilesystemProfileCustodyJournal, KernelSupervisorLiveness, ProfileCustodyLockError,
};
use crate::{
    profile::{deleted::DurableDeletion, ProfileRegistry, RegistryError},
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
/// browsers, each as at the end of a session. Whether the cards are durably
/// withdrawn.
pub(super) async fn end_live_work(
    planes: &Planes,
    agent: &str,
    launched: BTreeSet<String>,
    counts: &mut Counts,
) -> bool {
    let cards = planes.consent.forget_agent(agent);
    planes.consent_drain.look();
    counts.add("open_cards", *cards.as_ref().unwrap_or(&0));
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
    cards.is_ok()
}

/// The Fonsos that have a browser here. `None` when that can't be read, which
/// doesn't mean that there is none.
pub(super) async fn known_agents(planes: &Planes) -> Option<BTreeSet<String>> {
    on_profiles(planes, |registry| registry.durable_projects()).await
}

/// Delete the folders of a deletion that was interrupted after its Fonso was
/// proven gone.
pub(super) async fn finish_deletions(planes: &Planes) {
    // Without an answer, what was known about the folders still holds.
    if let Some(left) = on_profiles(planes, |registry| registry.finish_deletions()).await {
        planes.deleted_fonsos.state().folders_left = left > 0;
    }
}

/// Whether the Fonso has no browser profile here any more.
pub(super) async fn delete_profile(planes: &Planes, agent: &str, counts: &mut Counts) -> bool {
    let owned = agent.to_owned();
    let executable = planes
        .browser_config
        .as_ref()
        .and_then(|config| config.executable_path.clone());
    let deleted = on_profiles_or(planes, DurableDeletion::NoProfile, move |registry| {
        delete(registry, &owned, executable.as_deref())
    })
    .await;
    match deleted {
        Some(DurableDeletion::Deleted) => counts.add("browser_profiles", 1),
        Some(DurableDeletion::FolderLeft) => {
            counts.add("browser_profiles_unfinished", 1);
            planes.deleted_fonsos.state().folders_left = true;
        }
        Some(DurableDeletion::NoProfile) => {}
        None => return false,
    }
    true
}

/// An error when anything about the profile is in doubt. It is then unchanged,
/// or at a step from which the next attempt goes on.
fn delete(
    registry: &ProfileRegistry,
    agent: &str,
    executable: Option<&Path>,
) -> Result<DurableDeletion, RegistryError> {
    if !registry.durable_projects()?.contains(agent) {
        return Ok(DurableDeletion::NoProfile);
    }
    let taken = |_| RegistryError::Conflict;
    // A launch takes the same custody first. While a browser of this profile
    // runs, or couldn't be proven to have ended, it is taken.
    let mut locks =
        ProfileCustodyLocks::open_filesystem(registry.root().canonical_path()).map_err(taken)?;
    // A holder that died gives way. macOS and Linux then look at every process
    // before anything is moved.
    #[cfg(not(windows))]
    let acquired = locks
        .mint_holder()
        .and_then(|holder| locks.acquire(ProfileCustodyKey::durable(agent), holder));
    #[cfg(windows)]
    let acquired = acquire_from_dead_holder(registry, &mut locks, agent);
    let ProfileCustodyAcquisition::Acquired(claim) = acquired.map_err(taken)? else {
        return Err(RegistryError::Conflict);
    };
    let deleted =
        registry.delete_durable_for_good(agent, |folder| is_unused(folder, executable), |_| Ok(()));
    let _ = locks.release_exact(&claim);
    deleted
}

/// On Windows only the registry and the launch journal can say that a holder that
/// died has left no browser. A deleted Fonso never starts another one that would
/// clear the lock, so the deletion asks both.
#[cfg(windows)]
fn acquire_from_dead_holder(
    registry: &ProfileRegistry,
    locks: &mut ProfileCustodyLocks<FilesystemProfileCustodyJournal, KernelSupervisorLiveness>,
    agent: &str,
) -> Result<ProfileCustodyAcquisition, ProfileCustodyLockError> {
    let holder = locks.mint_holder()?;
    let acquired = locks.acquire_windows_at_rest(ProfileCustodyKey::durable(agent), holder, || {
        registry.durable_is_at_rest(agent)
    });
    // The record can still name a browser that was never started.
    #[cfg(windows_agent_browser_reviewed)]
    if matches!(
        acquired,
        Err(ProfileCustodyLockError::SupervisorLivenessUnavailable)
    ) {
        let holder = locks.mint_holder()?;
        return crate::browser_launch_service::take_from_holder_without_intent(
            registry, locks, agent, holder,
        );
    }
    acquired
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

async fn on_profiles<T: Default + Send + 'static>(
    planes: &Planes,
    work: impl FnOnce(&ProfileRegistry) -> Result<T, RegistryError> + Send + 'static,
) -> Option<T> {
    on_profiles_or(planes, T::default(), work).await
}

/// `without` when there are no profiles here, `None` when the work failed.
async fn on_profiles_or<T: Send + 'static>(
    planes: &Planes,
    without: T,
    work: impl FnOnce(&ProfileRegistry) -> Result<T, RegistryError> + Send + 'static,
) -> Option<T> {
    let management = Arc::clone(&planes.management);
    tokio::task::spawn_blocking(move || management.profiles.with_existing_profiles(work))
        .await
        .ok()?
        .ok()
        .map(|done| done.unwrap_or(without))
}
