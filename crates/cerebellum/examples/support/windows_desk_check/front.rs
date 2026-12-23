//! Getting one of the check's own windows to the front the first time.
//!
//! Windows lets only the program in front, or one the person just used, give
//! the front away, so the check can't take it by itself. Once one of our
//! windows has it, the fixtures hand it to each other.

use super::{fixture, front_by_keys, handoff, Result, Run};

/// Get `window` of `child` to the front, and return whether it is there.
/// `sibling` is the fixture's second window, which the prompt hides meanwhile.
pub(super) async fn get_front(
    run: &mut Run,
    child: &mut fixture::Process,
    window: u32,
    sibling: u32,
) -> Result<bool> {
    if handoff::Foreground::observe().matches(window, child.pid()) {
        return Ok(true);
    }
    if run.front_by_keys {
        return front_by_keys::fixture_in_front(run, "I.front", child, window, sibling).await;
    }
    if !run.operator_handoff {
        return Ok(false);
    }
    handoff::operator(run, child, window, sibling).await
}
