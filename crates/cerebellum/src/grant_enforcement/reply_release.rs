//! Grant evidence for delivering a retained Your Chrome reply, not dispatching it.

use super::{ClassificationUse, GrantUse, TrackedGrant};
use crate::agent_grants::WebsiteReleaseUse;
use std::sync::{Arc, Mutex};

const MAX_SELECTIONS: usize = 128;

/// A producer must explicitly classify its reply before a cache reader may
/// use it. A missing mark is not evidence that a reply contains no page data.
#[derive(Clone, Default)]
pub(crate) enum Release {
    #[default]
    Unproven,
    ProviderMetadata,
    StaticRefusal,
    Page(PageProof),
    /// A picture that required covering an unreadable embedded page may be
    /// sent on its original call, but the provider must not save its body.
    CoveredPicture,
}

#[derive(Clone)]
pub(crate) struct PageProof(Arc<[WebsiteReleaseUse]>);

impl PageProof {
    pub(crate) fn is_live(&self) -> bool {
        WebsiteReleaseUse::all_live(&self.0)
    }

    pub(crate) fn with_live_check<T>(
        store: &crate::agent_grants::AgentGrants,
        check: impl FnOnce(&dyn Fn(&Self) -> bool) -> T,
    ) -> T {
        WebsiteReleaseUse::with_live_check(store, |live| check(&|proof| live(&proof.0)))
    }
}

impl std::fmt::Debug for Release {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplyRelease { .. }")
    }
}

impl Release {
    pub(crate) fn permits_disclosure(&self) -> bool {
        match self {
            Self::ProviderMetadata | Self::StaticRefusal => true,
            Self::Page(proof) => proof.is_live(),
            Self::Unproven | Self::CoveredPicture => false,
        }
    }

    pub(crate) fn retain_body(&self) -> bool {
        !matches!(self, Self::CoveredPicture)
    }
}

#[derive(Default)]
pub(crate) struct Collector(Mutex<State>);

#[derive(Default)]
struct State {
    incomplete: bool,
    selected: Vec<TrackedGrant>,
    reply: Release,
}

tokio::task_local! {
    pub(crate) static COLLECTOR: Arc<Collector>;
}

impl Collector {
    pub(crate) fn release(&self) -> Release {
        self.0.lock().unwrap().reply.clone()
    }
}

pub(crate) fn current_page_proof() -> Option<PageProof> {
    match COLLECTOR.try_with(|collector| collector.release()).ok() {
        Some(Release::Page(proof)) => Some(proof),
        _ => None,
    }
}

fn with_state(update: impl FnOnce(&mut State)) {
    let _ = COLLECTOR.try_with(|collector| update(&mut collector.0.lock().unwrap()));
}

pub(super) fn track(row: &GrantUse, classification: Option<&Arc<ClassificationUse>>) {
    with_state(|state| {
        if state.incomplete
            || state.selected.iter().any(|tracked| {
                match (classification, tracked.classification.as_ref()) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => row.same_website_selection(&tracked.row),
                    _ => false,
                }
            })
        {
            return;
        }
        if state.selected.len() == MAX_SELECTIONS {
            state.incomplete = true;
            state.selected.clear();
        } else {
            state.selected.push(TrackedGrant {
                row: row.clone(),
                classification: classification.cloned(),
            });
        }
    });
}

pub(crate) fn untracked_permission() {
    with_state(|state| state.incomplete = true);
}

pub(crate) fn covered_picture() {
    with_state(|state| {
        state.selected.clear();
        state.reply = Release::CoveredPicture;
    });
}

pub(crate) fn mark_page() -> Option<PageProof> {
    with_state(|state| {
        let selected = std::mem::take(&mut state.selected);
        if !matches!(state.reply, Release::Unproven) || state.incomplete {
            return;
        }
        let mut uses = Vec::<WebsiteReleaseUse>::new();
        for tracked in selected {
            let Some(used) = tracked
                .row
                .website_release_use(tracked.classification.as_deref())
            else {
                return;
            };
            if !uses.iter().any(|prior| prior.same_selection(&used)) {
                uses.push(used);
            }
        }
        if !uses.is_empty() {
            state.reply = Release::Page(PageProof(uses.into()));
        }
    });
    current_page_proof()
}

pub(crate) fn provider_metadata() {
    with_state(|state| state.reply = Release::ProviderMetadata);
}

pub(crate) fn static_refusal() {
    with_state(|state| state.reply = Release::StaticRefusal);
}
