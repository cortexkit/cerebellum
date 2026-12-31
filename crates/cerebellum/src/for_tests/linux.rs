use super::TerminalFixture;
use crate::{Frame, ModuleError, Planes, TerminalArbiter};
use cerebellum_core::activity::ActivityLog;
use cerebellum_core::call_queue::ConversationPosition;
use cerebellum_permissions::cancel_handle::CancelHandle;
use std::sync::Arc;
use tokio::sync::mpsc;

pub fn arrive(frame: &Frame, planes: &Planes) -> Option<ConversationPosition> {
    crate::computer_order::arrive(frame, &planes.computer_arrival_inputs())
}

pub async fn handle_route_request(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    crate::handle_route_request(frame, writer, planes).await
}

pub struct RegisteredRequest {
    _guard: crate::request_cancellations::RequestCancellationGuard,
}

pub fn register_request(planes: &Planes, key: (u16, u32, u64)) -> RegisteredRequest {
    RegisteredRequest {
        _guard: planes.cancellations.register(key),
    }
}

pub fn cancellation(planes: &Planes, key: (u16, u32, u64)) -> Option<CancelHandle> {
    planes.cancellations.get(key)
}

pub fn cancel_route(planes: &Planes, channel: u16, epoch: u32) -> impl FnOnce() + Send + 'static {
    let cancellations = planes.cancellations.clone();
    move || cancellations.cancel_route(channel, epoch)
}

pub fn activity(planes: &Planes) -> &ActivityLog {
    &planes.activity
}

pub fn route_terminal_in_fronting_domain(frame: Frame, domain: usize) -> Arc<TerminalArbiter> {
    let terminal = super::route_terminal(frame);
    terminal.attach_fronting_domain(domain);
    terminal
}
