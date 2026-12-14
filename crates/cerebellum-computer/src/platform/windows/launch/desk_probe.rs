//! One-shot observation immediately before the launcher resumes the child.

use cerebellum_windows::{process::retain_process_for_termination, RetainedProcessHandle};
use std::sync::Mutex;

pub struct Child {
    pub process: RetainedProcessHandle,
    pub in_job: Option<bool>,
}

struct Arm {
    refuse: bool,
    on_suspended: Box<dyn FnOnce() + Send>,
}

#[derive(Default)]
struct State {
    next: Option<Arm>,
    child: Option<Child>,
}

static STATE: Mutex<State> = Mutex::new(State {
    next: None,
    child: None,
});

/// A refusal makes the launcher reject the child as an image mismatch. It
/// cannot authorize a child that failed a real check.
pub fn arm(refuse: bool, on_suspended: impl FnOnce() + Send + 'static) {
    *STATE.lock().unwrap() = State {
        next: Some(Arm {
            refuse,
            on_suspended: Box::new(on_suspended),
        }),
        child: None,
    };
}

pub fn take_child() -> Option<Child> {
    let mut state = STATE.lock().unwrap();
    state.next = None;
    state.child.take()
}

pub(super) fn observe(process: &RetainedProcessHandle) -> bool {
    let mut state = STATE.lock().unwrap();
    let Some(arm) = state.next.take() else {
        return false;
    };
    if let Ok(retained) = cerebellum_windows::desk_step!(
        "launch.observer.retain_process_for_termination",
        retain_process_for_termination(process.pid())
    ) {
        state.child = Some(Child {
            process: retained,
            in_job: process.in_job().ok(),
        });
    }
    drop(state);
    (arm.on_suspended)();
    arm.refuse
}
