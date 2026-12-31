//! A call whose action in the extension was left unproven: the caller has its
//! answer, but the extension has not yet said that it let go of the tab (see
//! `user_browser_bridge::late_proof`). Until it does, the tab refuses the next
//! call, and a key or button the action pressed still counts as held.

use super::*;

/// The refusal of a call that names a tab which an earlier action hasn't let go
/// of. If the extension doesn't confirm the end within `DETACH_PROOF_DEADLINE`
/// (20 seconds), the bridge closes the connection, and the extension needs half
/// a minute to come back. So a longer wait means that the tab isn't coming back.
pub(crate) const TAB_BUSY_REMEDY: &str = "An earlier action in this tab is still running, so this call wasn't started. Wait a few seconds, then call again. If it stays busy for more than half a minute, work in another tab.";
/// The refusal of a call without a tab, such as `status`, while an earlier call
/// of the same agent that named no tab either hasn't ended.
pub(crate) const CHROME_BUSY_REMEDY: &str = "An earlier call in the person's Chrome is still running, so this call wasn't started. Wait a few seconds, then call again.";

impl UserExecution {
    /// The action goes on without its caller. Everyone who waits for the call's
    /// work learns now what is known of it, as if the action had failed; only
    /// [`UserExecution::finish`] can say later that it has ended.
    pub(crate) fn leave_unproven(&self) {
        let mut state = self.state.lock().unwrap();
        state.in_flight = false;
        state.quarantined = true;
        state.unproven = true;
        self.done.notify_waiters();
    }

    /// Wait until an action of this call is left unproven.
    pub(crate) async fn left_unproven(&self) {
        loop {
            let done = self.done.notified();
            if self.state.lock().unwrap().unproven {
                return;
            }
            done.await;
        }
    }
}
