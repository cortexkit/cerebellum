//! Service-side computer permission tests driven by the real handlers.

#[cfg(all(test, target_os = "linux"))]
mod accessibility_switch;
#[cfg(test)]
mod apps;
#[cfg(test)]
mod browser;
#[cfg(test)]
mod deleted_fonso;
#[cfg(all(test, unix))]
mod health;
#[cfg(test)]
mod holders;
#[cfg(test)]
pub(crate) mod process;
#[cfg(test)]
mod recovery;
#[cfg(test)]
mod revoke_drain;
#[cfg(test)]
mod terminal_apps;
#[cfg(test)]
mod windows_package_signer;
#[cfg(test)]
mod worker;

use crate::computer_grants::tests::{stamp, CardService};
#[cfg(test)]
use crate::computer_grants::{AppCode, SignedByFixtureTeam};
#[cfg(test)]
use crate::test_support::HANG_GUARD;
use crate::Planes;
#[cfg(any(test, all(module_fixtures, target_os = "macos")))]
use crate::{Frame, FrameType};
#[cfg(any(test, all(module_fixtures, target_os = "macos")))]
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(any(test, all(module_fixtures, target_os = "macos")))]
use subc_protocol::{Flags, Priority, PROTOCOL_VERSION};

pub fn install_cards(planes: Planes, channel: u16, epoch: u32) -> Planes {
    install_cards_in(planes, channel, epoch, std::env::temp_dir())
}

pub(crate) fn install_cards_in(
    planes: Planes,
    channel: u16,
    epoch: u32,
    parent: PathBuf,
) -> Planes {
    let service = CardService::new_in(parent);
    let mut planes = planes.with_cingulate(
        Arc::new(service.clone()),
        Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
            service.scratch().join("registry.json"),
        )),
    );
    if let Some(facts) = planes.routes.get(channel, epoch) {
        if facts.flow_id.is_none() {
            let stamp = stamp(&facts.identity.agent_project_id);
            planes
                .routes
                .insert(channel, epoch, facts.with_scope(Some(stamp)));
        }
    }
    service.bind_answer_clock(Arc::clone(planes.management.agent_grants()));
    planes.consent_test = Some(service);
    planes
}

/// Trigger the production next-call drain without taking a login approval.
#[cfg(test)]
pub(crate) async fn drain_call(planes: &Planes, channel: u16, epoch: u32) {
    let mut facts = planes.routes.get(channel, epoch).unwrap();
    facts.surface = cerebellum_core::identity::RouteSurface::Management;
    let drain_channel = channel + 100;
    planes.routes.insert(drain_channel, epoch, facts);
    let request = Frame::build_with_version(
        PROTOCOL_VERSION,
        FrameType::Request,
        Flags::new(false, Priority::Interactive, false),
        drain_channel,
        epoch,
        9876,
        serde_json::to_vec(&json!({"method":"test.unknown","params":{}})).unwrap(),
    )
    .unwrap();
    let (writer, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(request, &writer, planes).await.unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reply.header.ty, FrameType::Error);
    let body: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(body["code"], "unknown_method");
    assert_eq!(reply.header.corr, 9876);
    assert!(rx.try_recv().is_err(), "a drain sent a reverse-lane frame");
    planes.routes.remove(drain_channel, epoch);
}

#[cfg(test)]
pub(crate) struct Running;
#[cfg(test)]
impl crate::computer_capability::apps::TargetResolver for Running {
    fn resolve(&self, bundle: &str) -> cerebellum_computer::platform::TargetResolution {
        cerebellum_computer::platform::TargetResolution::Resolved(
            cerebellum_computer::platform::ProcessGrant {
                pid: 4242,
                bundle_identity: bundle.into(),
                process_generation_evidence: "fixture-generation".into(),
            },
        )
    }
    fn app_code(&self, _: &cerebellum_computer::platform::ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(SignedByFixtureTeam)
    }
}

#[cfg(test)]
pub(crate) fn app_planes() -> Planes {
    let mut planes = crate::tests::management_bound_planes_with_admission_facts(
        1,
        1,
        Some(&json!({"agentProjectId": "test-project", "sessionKind": "primary"})),
    );
    planes.management = Arc::new(crate::management::ManagementPlane::new(Arc::new(Running)));
    install_cards(planes, 1, 1)
}

#[cfg(test)]
pub(crate) fn app_request(corr: u64) -> Frame {
    Frame::build_with_version(PROTOCOL_VERSION, FrameType::Request, Flags::new(false, Priority::Interactive, false), 1, 1, corr, serde_json::to_vec(&json!({"method":"computer.open_target","params":{"bundle_identity":"com.example.Editor"}})).unwrap()).unwrap()
}

#[cfg(test)]
pub(crate) async fn wire_reply(rx: &mut tokio::sync::mpsc::Receiver<Frame>) -> Value {
    let frame = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .expect("the holder replies")
        .unwrap();
    assert_eq!(
        frame.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&frame.body)
    );
    serde_json::from_slice(&frame.body).unwrap()
}

/// A scoped test route may ask whether its session remains live after unbinding.
/// Answer that control request separately from the computer call's reply.
// Its callers are macOS-only computer tests, so other hosts never use it.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[cfg(any(test, all(module_fixtures, target_os = "macos")))]
pub fn scope_reply(question: &Frame) -> Option<Frame> {
    let body: Value = serde_json::from_slice(&question.body).ok()?;
    if question.header.ty != FrameType::Request
        || question.header.channel != 0
        || body["op"] != "scope.describe"
    {
        return None;
    }
    Some(Frame::build_with_version(PROTOCOL_VERSION, FrameType::Response, Flags::new(false, Priority::Interactive, false), 0, 0, question.header.corr, serde_json::to_vec(&json!({"op":"scope.describe","status":"live","scope_epoch":1,"daemon_incarnation":"card-tests","owner_synced":true,"owner_configured":true})).unwrap()).unwrap())
}
