use super::*;
use crate::mail_address::{
    fake::{FakeMail, FakePermission, Message},
    MailWorker, State,
};

mod release;

/// A real incoming ability call and a synthetic local Mail source. The caller
/// supplies the store so the registry, not the unrestricted fixture, can own
/// Mail authority in these tests.
pub(crate) struct IncomingMail {
    fixture: Fixture,
    pub(crate) source: FakeMail,
    pub(crate) permission: Arc<FakePermission>,
    pub(crate) answer: std::sync::mpsc::Sender<State>,
}

impl IncomingMail {
    pub(crate) const OWNER: &str = AGENT;
    pub(crate) const ADDRESS: &str = mail_address::ADDRESS;

    pub(crate) fn save_existing(store: &AbilityGrants) {
        mail_address::save_address(store, Self::ADDRESS);
    }

    pub(crate) fn plane() -> AbilityPlane {
        AbilityPlane::new(Platform::MacOs, Arc::new(FakeStore::default()), true)
    }

    pub(crate) fn new(store: Arc<AbilityGrants>) -> Self {
        let mut fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
        let source = FakeMail::new(vec![Message::new(
            "test-inbox",
            1,
            21,
            mail_address::ADDRESS,
        )]);
        let (permission, answer) = FakePermission::new(&source);
        let worker = Arc::new(
            MailWorker::start(source.clone())
                .unwrap()
                .asking_with(permission.clone()),
        );
        fixture.planes.mail_address = Some(worker.clone());
        Arc::get_mut(&mut fixture.planes.management)
            .unwrap()
            .abilities
            .ability_grants = Some(store);
        fixture.head();
        Self {
            fixture,
            source,
            permission,
            answer,
        }
    }

    pub(crate) async fn list(&self) -> Value {
        let (ty, reply) = self
            .fixture
            .call(CHANNEL, MAIL_ADDRESS, "messages.list", json!({}), None)
            .await;
        assert_eq!(ty, FrameType::Response);
        reply
    }

    pub(crate) fn card_requests(&self) -> usize {
        self.fixture.service.opens()
    }

    /// Let the next `count` cards be filed and refused at once.
    #[cfg(all(feature = "test-support", app_commands_reviewed))]
    pub(crate) fn refuse_cards(&self, count: usize) {
        for _ in 0..count {
            self.fixture.service.then(
                crate::cingulate_client::wire::CONSENT_REQUEST,
                crate::cingulate_client::Reply::Refused("not_put_to_anyone"),
            );
        }
    }

    #[cfg(all(feature = "test-support", app_commands_reviewed))]
    pub(crate) fn cards_filed(&self) -> usize {
        self.fixture
            .service
            .methods()
            .iter()
            .filter(|method| *method == crate::cingulate_client::wire::CONSENT_REQUEST)
            .count()
    }

    pub(crate) async fn notice(&self) -> Value {
        mail_address::incoming_notice(&self.fixture).await
    }

    pub(crate) async fn keyed_notice(&self, key: &str, deadline: tokio::time::Instant) -> Value {
        mail_address::incoming_notice_with_key(&self.fixture, key, deadline).await
    }

    pub(crate) fn pause_release_after_answer(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<crate::ability_grants::mail_limit::RecordedMail>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        release::pause_after_answer(self)
    }

    #[cfg(all(feature = "test-support", app_commands_reviewed))]
    pub(crate) async fn settings_choices(&self) -> Value {
        let channel = CHANNEL + 10;
        let mut facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("settings-fixture", "settings"),
            Some(Principal::Direct),
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        );
        facts.operator_app = Some(subc_protocol::peer::OperatorApp::new("alfonso-desktop", 42));
        self.fixture.planes.routes.insert(channel, 1, facts);
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            channel,
            1,
            7,
            serde_json::to_vec(&json!({"method": "ability_access.choices", "params": {
                "ability":MAIL_ADDRESS,"agent_id":AGENT,
            }}))
            .unwrap(),
        )
        .unwrap();
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(frame, &writer, &self.fixture.planes)
            .await
            .unwrap();
        let reply = tokio::time::timeout(crate::test_support::HANG_GUARD, outgoing.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.header.ty, FrameType::Response);
        serde_json::from_slice(&reply.body).unwrap()
    }

    #[cfg(all(feature = "test-support", app_commands_reviewed))]
    pub(crate) async fn package_calls(&mut self) -> Vec<Value> {
        use super::packaged::{write_package, MANIFEST, VALID_WASM};
        use cortexkit_test_support::ScratchDir;

        let folder = ScratchDir::new("incoming-mail-reach");
        let stanza = |name, reach| {
            let mut manifest: Value = serde_json::from_str(MANIFEST).unwrap();
            manifest["name"] = json!(name);
            manifest["platforms"] = json!(["macos"]);
            manifest["reach"] = reach;
            serde_json::to_vec(&manifest).unwrap()
        };
        let packages = [
            (
                "@acme/ability-mail-store",
                "echo",
                json!({"from_ms":0,"to_ms":10}),
            ),
            (
                "@acme/ability-mail-app",
                "echo",
                json!({"from_ms":0,"to_ms":10}),
            ),
            (
                "@acme/ability-mixed-mail",
                "echo",
                json!({"from_ms":0,"to_ms":10}),
            ),
        ];
        for ((name, _, _), reach) in packages.iter().zip([
            json!({"stores":[Token::Mail.as_str()],"apps":[],"sites":[]}),
            json!({"stores":[],"apps":[{"title":"Example", "macos":{"bundle_id":"COM.apple.MAIL"}}],"sites":[]}),
            json!({"stores":[Token::Calendar.as_str(),Token::Mail.as_str()],"apps":[],"sites":[]}),
        ]) {
            write_package(folder.path(), name, &stanza(name, reach), VALID_WASM);
        }
        let abilities = &mut Arc::get_mut(&mut self.fixture.planes.management)
            .unwrap()
            .abilities;
        abilities.ability_package_folder = Some(folder.path().into());
        let mut replies = Vec::new();
        for (name, action, input) in packages {
            let (ty, reply) = self.fixture.call(CHANNEL, name, action, input, None).await;
            assert_eq!(ty, FrameType::Response);
            replies.push(reply);
        }
        // The ordinary package loader does not admit app-command declarations.
        // Use the real built-in that owns this reach instead.
        let (ty, reply) = self
            .fixture
            .call(
                CHANNEL,
                crate::ability::MAIL_DRAFTS,
                "create_draft",
                json!({}),
                None,
            )
            .await;
        assert_eq!(ty, FrameType::Response);
        replies.push(reply);
        Arc::get_mut(&mut self.fixture.planes.management)
            .unwrap()
            .abilities
            .ability_package_folder = None;
        replies
    }

    pub(crate) async fn calendar_and_withdraw(&self) {
        self.fixture.seed(AGENT);
        let calendar = self.fixture.calendar(None).await;
        assert!(calendar.get("result").is_some(), "{calendar}");
        self.fixture
            .store()
            .revoke(AGENT, CALENDAR)
            .unwrap()
            .unwrap();
        assert!(self
            .fixture
            .store()
            .snapshot(AGENT, CALENDAR)
            .unwrap()
            .row
            .is_none());
    }
}
