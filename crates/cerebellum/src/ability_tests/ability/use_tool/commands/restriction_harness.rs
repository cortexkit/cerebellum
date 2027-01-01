use super::*;
use crate::ability_grants::mail_limit::RecordedMail;
use cerebellum_ability_service::for_tests::mail_commands::Fake;
use std::sync::OnceLock;

/// A real keyed ability request with synthetic Mail events and no desk prompt.
pub(crate) struct CommandHarness {
    fixture: Fixture,
    admitted: Arc<OnceLock<RecordedMail>>,
}

impl CommandHarness {
    pub(crate) const OWNER: &str = AGENT;

    pub(crate) fn save_existing(store: &AbilityGrants, owner: &str) {
        store.enable_unrestricted_mail_fixture(owner);
        seed_owner(store, owner);
    }

    pub(crate) fn new(store: Arc<AbilityGrants>, fake: &Fake, owner: &str) -> Self {
        let mut fixture = send::with_store(fake, store, owner);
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

    pub(crate) async fn allow_send(&self) {
        send::allow_for_commands(&self.fixture).await;
    }

    pub(crate) async fn call(&self, action: &str, key: Option<&str>) -> Value {
        wire_call(&self.fixture, command(action, send::SEND, "", key))
            .await
            .1
    }

    pub(crate) async fn start(
        &self,
        action: &str,
        key: Option<&str>,
    ) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
        let (writer, outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(
            raw(CHANNEL, 7, command(action, send::SEND, "", key)),
            &writer,
            &self.fixture.planes,
        )
        .await
        .unwrap();
        (writer, outgoing)
    }

    pub(crate) async fn cancel(&self, writer: &mpsc::Sender<Frame>) {
        send::cancel_command(&self.fixture, writer).await;
    }

    pub(crate) async fn receive(outgoing: &mut mpsc::Receiver<Frame>) -> Value {
        receive(outgoing).await.1
    }

    pub(crate) fn use_records(&mut self, records: crate::journal::call_records::CallRecords) {
        self.fixture.planes.calls = Arc::new(records);
    }

    pub(crate) fn admitted(&self) -> &RecordedMail {
        self.admitted.get().expect("command reached the adapter")
    }
}
