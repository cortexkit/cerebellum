use super::*;

pub trait PressFixture {
    fn per_process(grant: &ProcessGrant, action: &SyntheticAction) -> Option<HeldPress>;
    fn for_session(grant: &ProcessGrant, action: &SyntheticAction) -> Option<HeldPress>;
    fn global(grant: &ProcessGrant, action: &SyntheticAction) -> Option<HeldPress>;
    fn global_send(grant: &ProcessGrant, action: &SyntheticAction) -> HeldPress;
}

impl PressFixture for HeldPress {
    fn per_process(grant: &ProcessGrant, action: &SyntheticAction) -> Option<HeldPress> {
        Self::per_process(grant, action)
    }

    fn for_session(grant: &ProcessGrant, action: &SyntheticAction) -> Option<HeldPress> {
        Self::for_session(grant, action)
    }

    fn global(grant: &ProcessGrant, action: &SyntheticAction) -> Option<HeldPress> {
        Self::global(grant, action)
    }

    fn global_send(grant: &ProcessGrant, action: &SyntheticAction) -> HeldPress {
        Self::global_send(grant, action)
    }
}

pub trait HeldInputFixture {
    fn unconfirmed(&self) -> bool;
    fn global_send_outstanding(&self) -> bool;
    #[allow(
        clippy::result_unit_err,
        reason = "observe the existing release lookup failure"
    )]
    fn pending_release(&self) -> Result<Option<PendingRelease>, ()>;
    fn is_clear(&self) -> bool;
    fn discharge_exited(&self, alive: impl Fn(u32, &str) -> bool);
}

impl HeldInputFixture for HeldInput {
    fn unconfirmed(&self) -> bool {
        self.unconfirmed()
    }
    fn global_send_outstanding(&self) -> bool {
        self.global_send_outstanding()
    }
    fn pending_release(&self) -> Result<Option<PendingRelease>, ()> {
        self.pending_release()
    }
    fn is_clear(&self) -> bool {
        self.is_clear()
    }
    fn discharge_exited(&self, alive: impl Fn(u32, &str) -> bool) {
        self.discharge_exited(alive);
    }
}

pub fn book_key_for(
    held: &Arc<HeldInput>,
    press: HeldPress,
    call: Option<Arc<dyn DesktopCall>>,
) -> SendTicket {
    held.begin_send(press, call)
}

pub async fn book_global_send_for(
    held: &Arc<HeldInput>,
    press: HeldPress,
    terminal: Option<Arc<dyn DesktopCall>>,
    lock: &super::super::fronting::FrontingLock,
    cancel: &cerebellum_permissions::cancel_handle::CancelHandle,
) -> Result<SendTicket, cerebellum_computer::dispatch::FrontingStop> {
    held.begin_global_send(press, terminal, lock, cancel).await
}

pub trait SendTicketFixture {
    fn outcome(&self) -> impl Future<Output = HeldState> + Send + 'static;
    fn settle(
        self,
        disposition: HeldStateDisposition,
        reaper: impl FnOnce(&HeldPress) -> bool,
    ) -> HeldState;
}

use std::future::Future;

impl SendTicketFixture for SendTicket {
    fn outcome(&self) -> impl Future<Output = HeldState> + Send + 'static {
        self.outcome()
    }
    fn settle(
        self,
        disposition: HeldStateDisposition,
        reaper: impl FnOnce(&HeldPress) -> bool,
    ) -> HeldState {
        self.settle(disposition, reaper)
    }
}

pub fn press_route(press: &HeldPress) -> &HeldRoute {
    &press.route
}

pub fn press_process(press: &HeldPress) -> &ProcessGrant {
    &press.grant
}
