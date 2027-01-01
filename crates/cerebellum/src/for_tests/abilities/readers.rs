//! Scripted reader wire exchange used by EDS, Outlook and the module tests.

pub mod helper;

use crate::{AcceptedBindFacts, Planes, TerminalArbiter};
use cerebellum_ability_service::ability::{AbilityPlane, Refusal};
use cerebellum_browser::browser::BrowserPlane;
use serde_json::{Map, Value};
use std::sync::Arc;
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};

pub use super::reader_planes as fixture;
pub use crate::manifest::build as build_manifest;
use cerebellum_ability_service::for_tests::ability::reader;

pub fn unit_in(
    planes: &Planes,
    token: cerebellum_ability::Token,
) -> Option<&cerebellum_ability_service::ability_source::SourceUnit> {
    cerebellum_ability_service::for_tests::ability::unit(
        &planes.management.abilities.abilities,
        token,
    )
}

pub fn pick_source(
    planes: &Planes,
) -> cerebellum_ability_service::ability::choices::PickSource<'_> {
    planes.ability_pick_source()
}

pub fn stop(terminal: &TerminalArbiter, cause: crate::TerminalCause) -> bool {
    terminal.stop(cause)
}

pub fn browser(planes: &Planes) -> &BrowserPlane {
    &planes.browser
}

pub fn reader_terminal(frame: Frame) -> TerminalArbiter {
    TerminalArbiter::new(frame)
}

pub fn principal(name: &str) -> Option<Principal> {
    Some(Principal::Reserved {
        module_id: name.into(),
    })
}

pub fn facts(name: &str) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("ability-test", "session"),
        principal(name),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

fn stamp(kind: ScopeKind, attrs: ScopeAttributes) -> ScopeStamp {
    ScopeStamp::new(principal("prefrontal").unwrap(), "ability-test", 1, kind)
        .with_owner_authorized(true)
        .with_attributes(attrs)
}

pub fn flow() -> AcceptedBindFacts {
    facts("basal").with_scope(Some(stamp(
        ScopeKind::Ephemeral,
        ScopeAttributes::new().with_flow_id(Some("flow-test".into())),
    )))
}

pub fn request(body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        1,
        7,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub async fn dispatch(
    plane: &AbilityPlane,
    _browser: &BrowserPlane,
    _facts: &AcceptedBindFacts,
    method: &str,
    request: &Map<String, Value>,
    gate: Arc<TerminalArbiter>,
) -> Result<Option<Value>, Refusal> {
    reader::dispatch(plane, method, request, gate).await
}

pub async fn exchange(planes: &Planes, facts: &AcceptedBindFacts, inputs: Value) -> Frame {
    let frame = request(inputs.clone());
    let gate = Arc::new(TerminalArbiter::new(frame.clone()));
    let result = dispatch(
        &planes.management.abilities.abilities,
        &planes.browser,
        facts,
        inputs["method"].as_str().unwrap(),
        inputs.as_object().unwrap(),
        gate,
    )
    .await;
    let (writer, mut reader) = tokio::sync::mpsc::channel(1);
    respond(&frame, &writer, result).await;
    reader.recv().await.unwrap()
}

async fn respond(
    frame: &Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
    result: Result<Option<Value>, Refusal>,
) {
    let (ver, channel, epoch, corr) = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    match result {
        Ok(Some(reply)) => crate::send_tool_response(writer, ver, channel, epoch, corr, reply)
            .await
            .unwrap(),
        Err(refusal) => {
            let (code, message) = refusal.wire();
            crate::send_route_error(writer, ver, channel, epoch, corr, code, message)
                .await
                .unwrap();
        }
        Ok(None) => (),
    }
}

pub fn body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}
pub fn assert_refusal(frame: &Frame, code: &str) {
    assert_eq!(frame.header.ty, FrameType::Error, "{}", body(frame));
    let body = body(frame);
    assert_eq!(body["code"], code);
    assert_eq!(body.as_object().unwrap().len(), 2);
    assert!(body["message"].is_string());
}

pub async fn reserved(planes: &Planes, request_body: Value) -> Frame {
    let method = request_body["method"].as_str().unwrap();
    let route = if method == reader::CALL {
        flow()
    } else {
        facts("prefrontal")
    };
    exchange(planes, &route, request_body).await
}
