use super::*;
use crate::browser_choice::BrowserProduct;
use cerebellum_browser::for_tests::resolution::{
    DetectionHooks, ResolutionBudget, ResolutionFailure, ResolutionWorkers,
};
use std::sync::Arc;
use subc_protocol::{peer::OperatorApp, BindIdentity, FrameType, Principal, RouteTarget};

pub const CHANNEL: u16 = 19;
pub const METHOD: &str = "browser.detect";

pub fn target() -> RouteTarget {
    RouteTarget::ManagementSurface {
        module_id: "cerebellum".into(),
    }
}

#[cfg(test)]
pub(super) fn reserved(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

pub(super) fn facts(principal: Principal, target: &RouteTarget) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("", ""),
        Some(principal),
        None,
        None,
        target,
    )
}

pub fn desktop() -> AcceptedBindFacts {
    let mut facts = facts(Principal::Direct, &target());
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    facts
}

pub fn inject(
    planes: &mut Planes,
    supported: bool,
    resolve: impl Fn(BrowserProduct, ResolutionBudget) -> Result<(), ResolutionFailure>
        + Send
        + Sync
        + 'static,
) {
    planes.browser_detection_for_test = Some(TestDetector {
        hooks: DetectionHooks {
            supported,
            workers: ResolutionWorkers::shared(),
        },
        resolve: Arc::new(resolve),
    });
}

pub fn request(corr: u64, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        CHANNEL,
        1,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub fn query(corr: u64) -> Frame {
    request(corr, json!({"method": METHOD, "params": {}}))
}

pub(super) async fn exchange(planes: &Planes, frame: Frame) -> Frame {
    let header = frame.header;
    let (writer, mut outgoing) = mpsc::channel(8);
    Box::pin(crate::handle_route_request(frame, &writer, planes))
        .await
        .unwrap();
    let reply = outgoing
        .try_recv()
        .expect("one terminal reply on the route");
    assert_eq!(reply.header.corr, header.corr);
    assert_eq!(reply.header.channel, header.channel);
    assert_eq!(reply.header.epoch, header.epoch);
    assert!(outgoing.try_recv().is_err());
    reply
}

pub fn body(frame: &Frame) -> Value {
    serde_json::from_slice(&frame.body).unwrap()
}

pub async fn query_reply(planes: &Planes) -> Frame {
    let reply = exchange(planes, query(7)).await;
    assert_eq!(reply.header.ty, FrameType::Response, "{}", body(&reply));
    reply
}

pub fn status(status: &str) -> Value {
    if status == "detected" {
        json!({"result":{"status":"detected","product":"Google Chrome"}})
    } else {
        json!({"result":{"status":status}})
    }
}
