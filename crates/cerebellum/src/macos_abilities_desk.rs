//! Run the attended abilities probe with a fresh call gate for each operation.

use std::sync::Arc;

use subc_protocol::{Frame, FrameType};

pub(crate) fn gate() -> Arc<dyn crate::ability::call::AbilityCall> {
    crate::terminal_arbiter::ability_call::unowned_ability_call(
        Frame::build(
            FrameType::Request,
            crate::control_flags(),
            1,
            1,
            1,
            b"{}".to_vec(),
        )
        .expect("fixed desk request frame"),
    )
}

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub fn run() -> std::process::ExitCode {
    crate::ability::desk::run(gate)
}
