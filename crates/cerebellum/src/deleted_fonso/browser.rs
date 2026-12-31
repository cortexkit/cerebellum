//! End what a Fonso has running, then delete its own browser.

use std::{collections::BTreeSet, sync::Arc};

use super::Counts;
use crate::{
    profile::{ProfileRegistry, RegistryError},
    scope_watch::ScopeKey,
    user_browser_bridge::{ClaimRelease, Route},
    Planes,
};
use cerebellum_browser::{delete_durable_profile, DurableDeletion};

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
        delete_durable_profile(registry, &owned, executable.as_deref())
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
