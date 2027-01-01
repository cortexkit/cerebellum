use super::DriverWatch;
use cerebellum_core::call::{Call, CURRENT_CALL};

pub(super) fn current_call() -> Option<Arc<dyn Call>> {
    CURRENT_CALL.try_with(Arc::clone).ok()
}
use std::{cell::RefCell, sync::Arc};

/// The context of one CDP driver call. `terminal` is the terminal decision of
/// the call it serves, if any; every mutating command must pass that
/// decision's dispatch gate. `watch` is the session's `DriverWatch`.
#[derive(Clone)]
pub(crate) struct DriveContext {
    pub(crate) terminal: Option<Arc<dyn Call>>,
    pub(crate) watch: Arc<DriverWatch>,
    pub(crate) activity: std::sync::Weak<crate::browser::activity::Call>,
    pub(crate) grants: Option<Arc<cerebellum_permissions::grant_enforcement::CallGrants>>,
    pub(crate) witness: cerebellum_core::dispatch_witness::DispatchWitness,
}

impl DriveContext {
    pub(crate) fn admit(
        &self,
    ) -> Result<cerebellum_computer::dispatch::MayAct, cerebellum_computer::dispatch::MayNotAct>
    {
        crate::browser::activity::admit(
            self.terminal.as_deref(),
            self.grants.as_deref(),
            &self.witness,
            || true,
        )
    }

    pub(super) fn capture(terminal: Option<Arc<dyn Call>>, watch: &Arc<DriverWatch>) -> Self {
        let witness = crate::browser::activity::current_witness()
            .or_else(|| terminal.as_ref().map(|terminal| terminal.witness().clone()))
            .unwrap_or_else(cerebellum_core::dispatch_witness::DispatchWitness::outside_tool_calls);
        Self {
            terminal,
            watch: Arc::clone(watch),
            activity: crate::browser::activity::current(),
            grants: cerebellum_permissions::grant_enforcement::current_grants(),
            witness,
        }
    }
}

thread_local! {
    static DRIVE_CONTEXT: RefCell<Option<DriveContext>> = const { RefCell::new(None) };
}

/// The context of the driver call running on this thread, if any. The CDP
/// driver reads it here because the process adapters between the session and
/// the driver carry only each capability's own arguments.
pub(crate) fn drive_context() -> Option<DriveContext> {
    DRIVE_CONTEXT.with(|context| context.borrow().clone())
}

/// What the real driver does right before it sends a command that changes something. The
/// stand-in browsers of the integration tests call it, so that a stopped call is answered
/// there as with a real browser.
#[doc(hidden)]
#[cfg(any(test, browser_fixtures))]
pub fn pass_effect_gate_for_test() -> bool {
    drive_context().is_some_and(|context| context.admit().is_ok())
}

/// Installs a drive context for one driver call and restores the previous
/// one when dropped.
pub(crate) struct DriveScope(Option<DriveContext>);

impl DriveScope {
    pub(crate) fn enter(terminal: Option<Arc<dyn Call>>, watch: &Arc<DriverWatch>) -> Self {
        Self::install(DriveContext::capture(terminal, watch))
    }

    pub(super) fn install(context: DriveContext) -> Self {
        Self(DRIVE_CONTEXT.with(|slot| slot.borrow_mut().replace(context)))
    }
}

impl Drop for DriveScope {
    fn drop(&mut self) {
        let previous = self.0.take();
        DRIVE_CONTEXT.with(|slot| *slot.borrow_mut() = previous);
    }
}
