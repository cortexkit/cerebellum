//! Mail commands with call keys run through the module with scripted desktop events.

use crate::for_tests::abilities::use_tool::{Fixture, CHANNEL};
use crate::test_support::HANG_GUARD;
#[cfg(mail_reviewed)]
use crate::{
    for_tests::abilities::use_tool::{ABILITY_USE_CAPABILITY, AGENT},
    journal::call_records::CallRecords,
};
use cerebellum_ability::package::parse_builtin;
#[cfg(mail_reviewed)]
use cerebellum_ability::{package::builtin_mail_drafts_manifest, tokens::Platform};
#[cfg(mail_reviewed)]
use cerebellum_ability_service::for_tests::{ability::stores::FakeStore, mail_commands::Fake};
use cerebellum_ability_service::{ability::MAIL_DRAFTS, ability_use::host_command::TestAdapter};
use cerebellum_permissions::ability_grants::{
    turn_on::AbilityVersion, AbilityGrants, GrantRow, Picks,
};
#[cfg(mail_reviewed)]
use cerebellum_permissions::{
    ability_grants::mail_limit::RecordedMail,
    cingulate_client::features::CingulateFeatures,
    email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount},
};
use serde_json::Value;
#[cfg(mail_reviewed)]
use std::sync::{Arc, OnceLock};
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

pub(crate) fn with_adapter(f: &mut Fixture, adapter: TestAdapter) {
    cerebellum_ability_service::for_tests::ability::set_invoke_app_command(
        &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
        Some(adapter),
    );
}

#[cfg(mail_reviewed)]
pub(crate) fn seed_owner(store: &AbilityGrants, owner: &str) {
    seed_owner_with(store, owner, builtin_mail_drafts_manifest());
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

pub(crate) const SEND: &str = r#"{"from":"From@example.net","to":["test@example.com","other@example.com"],"subject":"private-message-marker","body":"private-body-marker\n日本語\n"}"#;
pub(crate) const MACHINE: &str = "11223344556677889900aabbccddeeff";

pub(crate) fn with_store(fake: &Fake, store: Arc<AbilityGrants>, owner: &str) -> Fixture {
    let mut f = Fixture::with_source(Platform::MacOs, FakeStore::default());
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(store);
    f.bind(
        CHANNEL,
        "command-test-head",
        false,
        Some(owner),
        true,
        ABILITY_USE_CAPABILITY,
    );
    prepare_rig(f, fake, false)
}

#[cfg(mail_reviewed)]
async fn allow_for_commands(f: &Fixture) {
    add(f, Effect::Allow).await;
}

pub(crate) fn prepare_rig(mut f: Fixture, fake: &Fake, preview_once: bool) -> Fixture {
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .set_mail_computer_fixture(ComputerId::from_connected_devices_self(MACHINE.into()));
    f.service.report_features(Some(CingulateFeatures {
        transient_preview_once: preview_once,
        ..Default::default()
    }));
    with_adapter(&mut f, fake.driver());
    let leftovers = &f.planes.management.abilities.email_rules.leftovers;
    leftovers.connect(fake.remover());
    f
}

pub(crate) async fn add(f: &Fixture, effect: Effect) -> String {
    add_for(f, effect, &RecipientScope::Anyone {}).await
}

pub(crate) async fn add_for(f: &Fixture, effect: Effect, recipients: &RecipientScope) -> String {
    f.planes
        .management
        .abilities
        .email_rules
        .add(
            Add {
                agent_id: AGENT,
                computer: &ComputerId::from_connected_devices_self(MACHINE.into()).unwrap(),
                accounts: &[ReviewedAccount {
                    mail_account_id: "private-account-id".into(),
                    addresses: vec!["From@EXAMPLE.net".into()],
                }],
                recipients,
                effect,
            },
            || true,
        )
        .await
        .unwrap()
        .pop()
        .unwrap()
        .rule_id
}

pub(crate) async fn cancel(f: &Fixture, writer: &mpsc::Sender<Frame>) {
    let frame = Frame::build(
        FrameType::Cancel,
        crate::control_flags(),
        CHANNEL,
        1,
        7,
        Vec::new(),
    )
    .unwrap();
    crate::handle_frame_for_test(frame, writer, &f.planes)
        .await
        .unwrap();
}

/// Send a Mail ability request with a call key so it leaves a real journal
/// record. The scripted adapter never opens Mail or shows a permission prompt.
pub struct CommandHarness {
    fixture: Fixture,
    admitted: Arc<OnceLock<RecordedMail>>,
}

impl CommandHarness {
    pub const OWNER: &str = AGENT;

    pub fn save_existing(store: &AbilityGrants, owner: &str) {
        store.enable_unrestricted_mail_fixture(owner);
        seed_owner(store, owner);
    }

    pub fn new(store: Arc<AbilityGrants>, fake: &Fake, owner: &str) -> Self {
        let mut fixture = with_store(fake, store, owner);
        let admitted = Arc::new(OnceLock::new());
        let capture = Arc::clone(&admitted);
        with_adapter(
            &mut fixture,
            fake.driver_with(move |context| {
                let _ = capture.set(
                    context
                        .guard()
                        .mail_call()
                        .expect("admitted Mail")
                        .recorded(),
                );
            }),
        );
        Self { fixture, admitted }
    }

    pub async fn allow_send(&self) {
        allow_for_commands(&self.fixture).await;
    }

    pub async fn call(&self, action: &str, key: Option<&str>) -> Value {
        wire_call(&self.fixture, command(action, SEND, "", key))
            .await
            .1
    }

    pub async fn start(
        &self,
        action: &str,
        key: Option<&str>,
    ) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
        let (writer, outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(
            raw(CHANNEL, 7, command(action, SEND, "", key)),
            &writer,
            &self.fixture.planes,
        )
        .await
        .unwrap();
        (writer, outgoing)
    }

    pub async fn cancel(&self, writer: &mpsc::Sender<Frame>) {
        cancel(&self.fixture, writer).await;
    }

    pub async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> Value {
        receive(outgoing).await.1
    }

    pub fn use_records(&mut self, records: CallRecords) {
        self.fixture.planes.calls = Arc::new(records);
    }

    pub fn in_flight(&self) -> usize {
        self.admitted().flights_for_test()
    }

    pub fn command_write(&self) -> Option<bool> {
        self.admitted().command_write_for_test()
    }

    fn admitted(&self) -> &RecordedMail {
        self.admitted.get().expect("command reached the adapter")
    }
}
