use super::{Coordinator, CursorEvent, CursorLine, DesktopCall, Identity, SessionScope};
use std::sync::Arc;

pub fn cursor_identity(
    badge: &str,
    call: Option<Arc<dyn DesktopCall>>,
    scope: Option<SessionScope>,
) -> Identity {
    Identity::for_test(badge, call, scope)
}

pub fn with_route_session(identity: Identity, session: &str) -> Identity {
    identity.with_route_session_for_test(session)
}

pub trait CursorFixture {
    fn piped_for_test(deliver: impl FnMut(&CursorLine) -> bool + Send + 'static) -> Self;
    fn counting_frames_in(self, gauges: &'static super::PreviewGauges) -> Self;
    fn draw_for_test(&self, identity: &Identity);
    fn send_scheduled_for_test(&self, event: CursorEvent);
    fn show_preview_for_test(&self, identity: &Identity) -> impl Fn() -> bool + use<Self>;
    fn confirm_write_for_test(&self, line: &CursorLine);
}

impl CursorFixture for Coordinator {
    fn piped_for_test(deliver: impl FnMut(&CursorLine) -> bool + Send + 'static) -> Self {
        Self::piped_for_test(deliver)
    }

    fn counting_frames_in(self, gauges: &'static super::PreviewGauges) -> Self {
        self.counting_frames_in(gauges)
    }
    fn draw_for_test(&self, identity: &Identity) {
        self.draw_for_test(identity);
    }

    fn send_scheduled_for_test(&self, event: CursorEvent) {
        self.send_scheduled_for_test(event);
    }

    fn show_preview_for_test(&self, identity: &Identity) -> impl Fn() -> bool + use<> {
        self.show_preview_for_test(identity)
    }

    fn confirm_write_for_test(&self, line: &CursorLine) {
        self.confirm_write_for_test(line);
    }
}
