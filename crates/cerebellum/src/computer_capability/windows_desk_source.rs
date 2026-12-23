//! What the Windows desk check asks of the plane beyond the served calls.

use super::held_input::HeldPress;
use super::ComputerPlane;
use cerebellum_computer::platform::{
    synthetic::{SyntheticKey, SyntheticKeyModifiers},
    windows::fronting::desk_leave_down,
    HeldStateDisposition, ProcessGrant, SyntheticAction,
};
use cerebellum_core::journal::{JournalStorage, Redactor, SeverityTaxonomy};

/// F20 does nothing on an ordinary desktop or sign-in screen, so it can stay
/// down across a lock without changing what anybody types.
fn harmless_key() -> SyntheticAction {
    SyntheticAction::key_combination(SyntheticKey::F20, SyntheticKeyModifiers::NONE)
}

impl<B, R: Redactor, T: SeverityTaxonomy, S: JournalStorage, D> ComputerPlane<B, R, T, S, D> {
    pub(crate) fn windows_desk_element_window(
        &self,
        handle: &cerebellum_computer::app_state::source::ElementHandle,
    ) -> Option<u32> {
        self.app_state_source.element_window_number(handle)
    }

    /// Press F20 and leave it down. No call is interrupted: a served call can't
    /// be stopped between a press and its release from outside.
    pub(crate) fn windows_desk_leave_key_down(&self) -> bool {
        desk_leave_down(&harmless_key())
    }

    /// Book that key the way a call does whose release wasn't confirmed. The
    /// module's own clean-up takes over from here.
    pub(crate) fn windows_desk_book_key(&self, grant: &ProcessGrant) {
        let press = HeldPress::for_session(grant, &harmless_key()).expect("a shortcut has a press");
        self.held_input
            .begin_send(press, None)
            .settle(HeldStateDisposition::Unknown, |_| false);
    }

    pub(crate) fn windows_desk_key_is_booked(&self) -> bool {
        !matches!(self.held_input.pending_release(), Ok(None))
    }
}
