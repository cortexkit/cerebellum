//! In-process ability fixtures that need the module's actual frame handlers.

use super::{browsers::BrowserTestRoutes, guard_desktop};
use crate::{AcceptedBindFacts, HealthState, ModuleError, Planes};
use cerebellum_ability_service::{ability::managed::Abilities, ability_catalog::Consumer};
use cerebellum_permissions::cingulate_client::desk::ConsentDesk;
use std::sync::Arc;
use subc_protocol::Frame;
use tokio::sync::mpsc;

pub mod catalog;
pub mod mail;

pub use crate::test_support::organizer_vectors::check as check_organizer_vectors;

pub mod cause_samples {
    pub use crate::test_support::cause_samples::{sample, without_causes};
}

pub fn short_browser_planes(health: Arc<HealthState>) -> Planes {
    guard_desktop(Planes::new(health))
}

pub fn isolated_test_planes(health: &Arc<HealthState>) -> Planes {
    guard_desktop(super::browsers::isolated_test_planes(health))
}

pub fn routes(planes: &Planes) -> BrowserTestRoutes<'_> {
    BrowserTestRoutes::for_ability_fixture(&planes.routes)
}

pub fn abilities_mut(planes: &mut Planes) -> &mut Abilities {
    &mut Arc::get_mut(&mut planes.management).unwrap().abilities
}

pub fn set_consent(planes: &mut Planes, consent: Arc<ConsentDesk>) {
    planes.consent = consent;
}

pub fn install_catalog(planes: &mut Planes, catalog: Arc<Consumer>) {
    planes.catalog = Some(catalog);
}

pub fn unique_catalog(planes: &mut Planes) -> &mut Consumer {
    Arc::get_mut(planes.catalog.as_mut().unwrap()).unwrap()
}

pub fn unix_now_ms() -> u64 {
    crate::event_publish::unix_now_ms()
}

pub fn health_report(planes: &Planes) -> subc_protocol::session::ModuleControlResponse {
    crate::control::health_report(&planes.health, &planes.routes, Some(planes))
}

pub fn deliver_control_reply(frame: &Frame, planes: &Planes) -> bool {
    crate::deliver_control_reply(frame, planes)
}

pub fn health(planes: &Planes) -> &HealthState {
    &planes.health
}

pub async fn handle_management_request(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
) -> Result<(), ModuleError> {
    crate::management_dispatch::handle_management_request(frame, writer, facts, planes).await
}

/// A failed writer closes its queue. Retries keep the routes but need a new queue.
pub fn fresh_egress(planes: &Planes) -> Planes {
    let mut planes = planes.clone();
    planes.egress_deadlines = Arc::default();
    planes
}

pub fn drain_writer<W: tokio::io::AsyncWrite + Unpin>(
    writer: W,
    queued: mpsc::Receiver<Frame>,
    planes: &Planes,
) -> impl std::future::Future<Output = Result<(), ModuleError>> {
    crate::egress::drain_writer(writer, queued, planes.egress_deadlines.clone())
}

pub fn guest_started(terminal: &crate::TerminalArbiter) -> bool {
    terminal.packaged_invocation()
}

pub async fn handle_ability(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
    arguments: Option<&serde_json::Value>,
    ingress: cerebellum_ability_service::ability_use::Ingress<'_>,
) -> Result<(), ModuleError> {
    crate::tool_dispatch::ability_calls::handle(frame, writer, facts, planes, arguments, ingress)
        .await
}
