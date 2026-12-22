//! The page that replaced the one an action was sent to.
//!
//! A new page has no interaction observer until the extension has put one into
//! it, so the first look after the action can find none. The action itself did
//! not fail then: wait for the observer, and let the caller check the page as
//! if the observer had been there at once.

use super::*;

/// What the caller knows about the page when the wait starts.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Seen {
    /// The top page was replaced, and its observer did not answer yet.
    Unobserved,
    /// The extension refused the action's own plan after sending its input,
    /// because observation broke off. That is also how it answers when only
    /// an embedded page was replaced.
    Nothing,
}

/// The page that replaced `before`, once its observer answers. `None` if the
/// top page is still the same, the observer did not come in time, the person
/// used the tab, or `acted_frame` is gone: the action then stays unconfirmed.
///
/// The interaction epoch is compared as strictly as for a page that kept its
/// observer. The extension counts pages the person opened meanwhile, and input
/// on the new page from the moment the observer is in it. Input in the short
/// time before that is seen by nobody. So the caller may only say that the
/// action was sent and that this page came after it, not that the page shows
/// nothing but the action's effect. The refs of the page are read under the
/// new observer, which checks the next action as usual.
pub(super) async fn replaced(
    context: &Context<'_>,
    tab: &str,
    before: &Document,
    acted_frame: &str,
    seen: Seen,
) -> Option<Document> {
    let execution = EXECUTION.try_with(Arc::clone).ok()?;
    let end = (tokio::time::Instant::now() + OBSERVER_WAIT + unconfirmed_read::DETACH)
        .min(execution.deadline() - unconfirmed_read::RESERVED);
    let (reader, cancel) = unconfirmed_read::separate(context);
    let look = async {
        if seen == Seen::Nothing {
            let now = reader.document(tab).await.ok()?;
            if now.committed.loader_id == before.committed.loader_id {
                return None;
            }
            if now.observer_available || now.error_page.is_some() {
                return Some(now);
            }
        }
        reader.observed_document(tab).await.ok()
    };
    let landed = unconfirmed_read::stop_at(context, &execution, cancel, end, look).await??;
    (landed.check_observer(None).is_ok()
        && landed.interaction == before.interaction
        && landed
            .frames
            .iter()
            .any(|frame| frame.frame_id == acted_frame))
    .then_some(landed)
}
