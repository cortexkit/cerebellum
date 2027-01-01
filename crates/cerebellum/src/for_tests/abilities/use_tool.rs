//! Ability frames from an attended Fonso or an automation flow, with scripted stores.

pub mod withdrawal;

pub use crate::flat_tools::{ABILITY_USE, ABILITY_USE_CAPABILITY};
use crate::{AcceptedBindFacts, Planes};
use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin},
    tokens::{Platform, Token},
};
use cerebellum_ability_service::for_tests::ability::stores::FakeStore;
use cerebellum_permissions::{
    ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, Picks},
    cingulate_client::{desk::ConsentDesk, features::CingulateFeatures, wire, ScriptedCingulate},
};
use serde_json::{json, Value};
use std::sync::Arc;
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::sync::mpsc;

pub fn principal(module: &str) -> Option<Principal> {
    Some(Principal::Reserved {
        module_id: module.into(),
    })
}

pub const AGENT: &str = "fixture-alfonso";
pub const CALENDAR: &str = "@cortexkit/ability-calendar";
pub const ASK: &str = "el_ability_test";
pub const CHANNEL: u16 = 51;

pub fn native_event(id: &str, calendar: &str, start_ms: i64) -> cerebellum_ability::items::Event {
    cerebellum_ability::items::Event {
        id: id.into(),
        calendar: calendar.into(),
        title: Some(format!("Fixture {id}")),
        start_ms: Some(start_ms),
        end_ms: Some(start_ms + 5),
        ..Default::default()
    }
}

pub fn answer(service: &ScriptedCingulate, decision: &str) -> Value {
    let calls = service.calls();
    let (_, request) = calls
        .iter()
        .find(|(method, _)| method == wire::CONSENT_REQUEST)
        .expect("card request");
    assert_eq!(request["require_presence"], true);
    assert_eq!(request["title"], "Allow Calendar?");
    json!({"elicitation_id": ASK, "state": "answered", "answered_choice_id": decision,
        "picks_digest": request["picks_digest"], "presence": "verified",
        "selections": {"calendar": [request["card_picks"]["sections"][0]["options"][1]["id"]]}})
}

pub struct Fixture {
    pub planes: Planes,
    pub source: Arc<FakeStore>,
    pub service: Arc<ScriptedCingulate>,
}

impl Fixture {
    pub fn new(availability: Option<&'static str>) -> Self {
        Self::with_source(
            Platform::Linux,
            FakeStore {
                availability,
                ..Default::default()
            },
        )
    }

    pub fn with_source(platform: Platform, source: FakeStore) -> Self {
        let source = Arc::new(source);
        Self::with_planes(super::reader_planes(source.clone(), platform), source)
    }

    pub fn with_planes(planes: Planes, source: Arc<FakeStore>) -> Self {
        let mut planes = super::super::guard_desktop(planes);
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .ability_grants = Some(Arc::new(AbilityGrants::in_memory()));
        let service = ScriptedCingulate::new().accept_execution_reports();
        service.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            ..Default::default()
        }));
        planes.consent = Arc::new(ConsentDesk::new(Arc::new(service.clone())));
        Self {
            planes,
            source,
            service,
        }
    }

    pub fn store(&self) -> &AbilityGrants {
        self.planes
            .management
            .abilities
            .ability_grants
            .as_ref()
            .unwrap()
    }

    pub fn seed(&self, agent: &str) {
        self.seed_picks(agent, Token::Calendar, &["second"]);
    }

    pub fn seed_picks(&self, agent: &str, token: Token, ids: &[&str]) {
        if token == Token::Mail {
            self.store().enable_unrestricted_mail_fixture(agent);
        }
        let version =
            AbilityVersion::from_package(&parse_builtin(builtin_manifest(token)).unwrap());
        let snapshot = self.store().snapshot(agent, &version.ability).unwrap();
        let row = GrantRow {
            agent_id: agent.into(),
            ability: version.ability.clone(),
            reach_digest: version.reach_digest.clone(),
            acts_allowed: version.acts,
            reach: version.reach.clone(),
            granted_at_ms: 1,
            machine_uuid: None,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                stores: if ids.is_empty() {
                    Default::default()
                } else {
                    [(
                        token.as_str().into(),
                        ids.iter().map(|&id| id.into()).collect(),
                    )]
                    .into()
                },
            },
        };
        if self.store().supports_changes(&row.ability) {
            let change = self
                .store()
                .capture_settings_change(&version, snapshot.row.as_ref(), Some(false), || true)
                .unwrap_or_else(|_| panic!("the fixture can capture a reading-only save"));
            let captured = self
                .store()
                .capture_settings_save([(row, snapshot.stamp, change.as_ref())])
                .unwrap();
            assert!(matches!(
                self.store()
                    .commit_settings_save(captured, None, || true, |_, _| true, None)
                    .unwrap(),
                Some(cerebellum_permissions::ability_grants::settings_save::SettingsSave::Saved(_))
            ));
            return;
        }
        self.store()
            .compare_and_write(row, snapshot.stamp)
            .unwrap()
            .unwrap();
    }

    pub fn bind(
        &self,
        channel: u16,
        scope: &str,
        flow: bool,
        agent: Option<&str>,
        delegates: bool,
        capability: &str,
    ) {
        let mut facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("ability-use-fixture", "session"),
            principal(if flow { "basal" } else { "prefrontal" }),
            None,
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(
            ScopeStamp::new(
                principal("prefrontal").unwrap(),
                scope,
                1,
                if flow {
                    ScopeKind::Ephemeral
                } else {
                    ScopeKind::Head
                },
            )
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_delegates(delegates)
                    .with_agent_id(agent.map(str::to_owned))
                    .with_flow_id(flow.then(|| "fixture-flow".into())),
            ),
        ));
        facts.effective_capability_scope = Some(vec![capability.into()]);
        self.planes.routes.insert(channel, 1, facts);
    }

    pub fn flow(&self) {
        self.bind(
            CHANNEL,
            "native-flow",
            true,
            Some(AGENT),
            true,
            ABILITY_USE_CAPABILITY,
        );
    }

    pub async fn native(&self, ability: &str, action: &str, input: Value) -> Value {
        let (kind, reply) = self.call(CHANNEL, ability, action, input, None).await;
        assert_eq!(kind, FrameType::Response, "{reply}");
        reply
    }

    pub fn head(&self) {
        self.bind(
            CHANNEL,
            "ability-head",
            false,
            Some(AGENT),
            true,
            ABILITY_USE_CAPABILITY,
        );
    }

    pub async fn call(
        &self,
        channel: u16,
        ability: &str,
        action: &str,
        input: Value,
        key: Option<&str>,
    ) -> (FrameType, Value) {
        self.call_with_timeout(
            channel,
            ability,
            action,
            input,
            key,
            std::time::Duration::from_secs(5),
        )
        .await
    }

    pub async fn call_with_timeout(
        &self,
        channel: u16,
        ability: &str,
        action: &str,
        input: Value,
        key: Option<&str>,
        timeout: std::time::Duration,
    ) -> (FrameType, Value) {
        let mut body = json!({"name": ABILITY_USE, "arguments": {"ability": ability, "action": action, "input": input}});
        if let Some(key) = key {
            body["call_key"] = json!(key);
        }
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            channel,
            1,
            7,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap();
        let (writer, mut outgoing) = mpsc::channel(8);
        crate::handle_frame_for_test(frame, &writer, &self.planes)
            .await
            .unwrap();
        let reply = tokio::time::timeout(timeout, outgoing.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(outgoing.try_recv().is_err(), "one terminal reply");
        (
            reply.header.ty,
            serde_json::from_slice(&reply.body).unwrap(),
        )
    }

    pub async fn calendar(&self, key: Option<&str>) -> Value {
        let (ty, reply) = self
            .call(CHANNEL, CALENDAR, "calendars.list", json!({}), key)
            .await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        reply
    }
}
