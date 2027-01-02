//! A module with saved Mail rules and a scripted Apple Mail behind it.

use super::{command, raw, receive, seed_owner_with, wire_call, with_adapter};
use crate::for_tests::abilities::use_tool::{Fixture, ABILITY_USE_CAPABILITY, AGENT, CHANNEL};
use crate::journal::call_records::CallRecords;
use cerebellum_ability::{package::builtin_mail_drafts_manifest, tokens::Platform};
use cerebellum_ability_service::for_tests::{ability::stores::FakeStore, mail_commands::Fake};
use cerebellum_permissions::{
    ability_grants::{mail_limit::RecordedMail, AbilityGrants},
    cingulate_client::features::CingulateFeatures,
    email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount},
};
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

pub(crate) fn seed_owner(store: &AbilityGrants, owner: &str) {
    seed_owner_with(store, owner, builtin_mail_drafts_manifest());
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
