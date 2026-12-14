//! Desk-only inspection of retained Windows element identities.

use super::ComputerPlane;
use cerebellum_core::journal::{JournalStorage, Redactor, SeverityTaxonomy};

impl<B, R: Redactor, T: SeverityTaxonomy, S: JournalStorage, D> ComputerPlane<B, R, T, S, D> {
    pub(crate) fn windows_desk_element_window(
        &self,
        handle: &cerebellum_computer::app_state::source::ElementHandle,
    ) -> Option<u32> {
        self.app_state_source.element_window_number(handle)
    }
}
