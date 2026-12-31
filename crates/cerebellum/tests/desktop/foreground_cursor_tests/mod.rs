//! Cursor behavior on fake desks in approved foreground mode.

mod computer_cursor_arrival;
mod computer_element_actions;
mod computer_synthetic;

mod support {
    #[allow(dead_code)]
    pub(super) mod computer {
        include!("../../it/support/computer.rs");
    }

    mod hang_guard {
        include!("../../../tests/it/support/hang_guard.rs");
    }
    pub(super) use hang_guard::HANG_GUARD;
}
