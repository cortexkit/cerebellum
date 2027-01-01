//! Requests shared by installed-ability and catalog tests.

use super::{install_catalog, short_browser_planes};
use crate::control_flags;
use crate::{HealthState, Planes};
use cerebellum_ability_service::ability_catalog::{
    reconcile::{
        tests::{self, NoticeQueue},
        PublishBatch, Reconciler,
    },
    Consumer,
};
use cerebellum_ability_service::for_tests::catalog::consumer;
use cerebellum_permissions::ability_catalog::test_packages::{Catalog, Change, Published};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use subc_protocol::{
    session::ModuleControlRequest, BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::sync::mpsc;

pub use crate::event_publish::Publisher;
pub mod calls;

pub type Home = tests::TestHome<Publisher>;
pub type Loaded = tests::Installation<Publisher>;

impl NoticeQueue for Publisher {
    fn open() -> (Arc<Self>, Arc<PublishBatch>) {
        let queue = Arc::new(Self::in_memory(Arc::default()));
        let sender = Arc::clone(&queue);
        let publish: Arc<PublishBatch> = Arc::new(move |batch| sender.ability_access_batch(batch));
        (queue, publish)
    }
}

pub fn installed_consumer(install: &Arc<Reconciler>) -> Arc<Consumer> {
    Arc::new(
        cerebellum_ability_service::for_tests::catalog::consumer_with(
            tests::empty_route(),
            Some(tests::copy_store(install)),
            Some(Arc::clone(install)),
            Arc::default(),
        ),
    )
}

pub fn installed_planes(install: &Loaded) -> Planes {
    let mut planes = super::isolated_test_planes(&Arc::new(HealthState::new()));
    install_catalog(&mut planes, installed_consumer(install));
    super::abilities_mut(&mut planes).ability_grants =
        Some(Arc::clone(tests::grant_store(install)));
    let mut calls = crate::journal::call_records::CallRecords::in_memory();
    calls.events = install.events.clone();
    planes.calls = Arc::new(calls);
    planes
}

pub const CHANNEL: u16 = 7;
pub const EPOCH: u32 = 1;

pub fn entorhinal() -> Principal {
    Principal::Reserved {
        module_id: "entorhinal".into(),
    }
}

pub fn request(channel: u16, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        control_flags(),
        channel,
        if channel == 0 { 0 } else { EPOCH },
        5,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub fn planes(opener: Arc<Catalog>) -> Planes {
    let mut planes = short_browser_planes(Arc::new(HealthState::default()));
    install_catalog(&mut planes, Arc::new(consumer(opener)));
    planes
}

pub async fn checked_planes(
    packages: Vec<Published>,
    change: Option<Change>,
    seconds: u64,
) -> (Arc<Catalog>, Planes, Vec<Value>) {
    let pins = packages.iter().map(|p| p.pin.clone()).collect();
    let mut catalog = Catalog::new(packages);
    catalog.change = change;
    catalog.delay = Duration::from_secs(seconds);
    let catalog = Arc::new(catalog);
    let planes = planes(catalog.clone());
    let (ty, response) = bind(&planes, Some(entorhinal()), "catalog-consumer").await;
    assert_eq!(ty, FrameType::Response, "{response}");
    (catalog, planes, pins)
}

pub async fn bind(
    planes: &Planes,
    principal: Option<Principal>,
    service_id: &str,
) -> (FrameType, Value) {
    let bind = ModuleControlRequest::RouteBind {
        route_channel: CHANNEL,
        epoch: EPOCH,
        identity: BindIdentity::new("test", "catalog-consumer"),
        principal,
        target: RouteTarget::InternalService {
            module_id: "cerebellum".into(),
            service_id: service_id.into(),
        },
        admission_facts: None,
        consumer_capabilities: None,
        scope: None,
        role_versions: None,
        call_mode: None,
    };
    let frame = request(0, serde_json::to_value(bind).unwrap());
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_frame_for_test(frame, &writer, planes)
        .await
        .unwrap();
    decode(outgoing.try_recv().unwrap())
}

pub fn decode(frame: Frame) -> (FrameType, Value) {
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

pub fn consumer_request(method: &str, packages: &[Value]) -> Frame {
    request(
        CHANNEL,
        json!({"method": method, "params": {
             "plan_id": "plan:fixture", "packages": packages,
             "generation_id": "generation:fixture", "card_id": {"ignored": true},
            "unknown_request_member": {"principal": "reserved:entorhinal"},
        }}),
    )
}

pub async fn call(planes: &Planes, method: &str, packages: &[Value]) -> (FrameType, Value) {
    decode(call_frame(planes, consumer_request(method, packages)).await)
}

pub async fn call_frame(planes: &Planes, frame: Frame) -> Frame {
    let (writer, mut outgoing) = mpsc::channel(1);
    crate::handle_route_request(frame, &writer, planes)
        .await
        .unwrap();
    let reply = outgoing.try_recv().unwrap();
    assert_eq!(
        (reply.header.channel, reply.header.epoch, reply.header.corr),
        (CHANNEL, EPOCH, 5)
    );
    reply
}
