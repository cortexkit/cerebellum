//! Mail commands with call keys run through the module with scripted desktop events.

use crate::for_tests::abilities::use_tool::{Fixture, CHANNEL};
use crate::test_support::HANG_GUARD;
use cerebellum_ability::package::parse_builtin;
use cerebellum_ability_service::{ability::MAIL_DRAFTS, ability_use::host_command::TestAdapter};
use cerebellum_permissions::ability_grants::{
    turn_on::AbilityVersion, AbilityGrants, GrantRow, Picks,
};
use serde_json::Value;
use std::sync::Arc;
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

// Another app's commands can be reviewed in a build that has none for Mail.
#[cfg(mail_reviewed)]
mod rig;
#[cfg(mail_reviewed)]
pub use rig::CommandHarness;
#[cfg(all(test, mail_reviewed))]
pub(crate) use rig::{add, add_for, cancel, prepare_rig, seed_owner, with_store, MACHINE, SEND};

pub(crate) fn with_adapter(f: &mut Fixture, adapter: TestAdapter) {
    cerebellum_ability_service::for_tests::ability::set_invoke_app_command(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(adapter),
    );
}

pub(crate) fn seed_owner_with(store: &AbilityGrants, owner: &str, manifest: &[u8]) {
    let version = AbilityVersion::from_package(&parse_builtin(manifest).unwrap());
    let stamp = store.snapshot(owner, &version.ability).unwrap().stamp;
    store
        .compare_and_write(
            GrantRow {
                agent_id: owner.into(),
                ability: version.ability,
                reach: version.reach,
                reach_digest: version.reach_digest,
                acts_allowed: version.acts,
                picks: Picks {
                    apps: vec![],
                    sites: vec![],
                    stores: Default::default(),
                },
                granted_at_ms: 1,
                machine_uuid: None,
            },
            stamp,
        )
        .unwrap()
        .unwrap();
}

pub(crate) fn command(action: &str, input: &str, extra: &str, key: Option<&str>) -> String {
    let key = key.map_or_else(String::new, |key| format!(r#", "call_key":"{key}""#));
    format!(
        r#"{{"name":"ability_use","arguments":{{"ability":"{MAIL_DRAFTS}","action":"{action}","input":{input}{extra}}}{key}}}"#
    )
}

pub(crate) fn raw(channel: u16, corr: u64, body: impl Into<Vec<u8>>) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        channel,
        1,
        corr,
        body.into(),
    )
    .unwrap()
}

pub(crate) async fn wire_call(f: &Fixture, body: impl Into<Vec<u8>>) -> (FrameType, Value) {
    exchange(f, raw(CHANNEL, 7, body)).await
}

pub(crate) async fn exchange(f: &Fixture, frame: Frame) -> (FrameType, Value) {
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    let reply = receive(&mut outgoing).await;
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    reply
}

pub(crate) async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> (FrameType, Value) {
    let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}
