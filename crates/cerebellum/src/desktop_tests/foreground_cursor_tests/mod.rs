//! Cursor behavior on fake desks in approved foreground mode.

mod computer_cursor_arrival;
mod computer_element_actions;
mod computer_synthetic;

mod support {
    pub(super) use super::super::fronting_tests::support as computer;

    mod hang_guard {
        include!("../../../tests/it/support/hang_guard.rs");
    }
    pub(super) use hang_guard::HANG_GUARD;
}
