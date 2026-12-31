//! Isolated planes with the real Mail worker and fake Apple Events.

pub mod address;

use std::{path::PathBuf, sync::Arc};

use cerebellum_ability::package::{builtin_mail_drafts_manifest, parse_builtin};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Principal, RouteTarget,
};

use crate::{
    ability::{AbilityPlane, MAIL_DRAFTS},
    ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, Picks},
    ability_use::host_command::mail::tests::{Fake, Step::*},
    cingulate_client::{desk::ConsentDesk, features::CingulateFeatures, ScriptedCingulate},
    email_rules::{self, Add, ComputerId, Effect, RecipientScope, ReviewedAccount},
    journal::call_records::{CallRecords, InMemoryCallRecordStorage},
    AcceptedBindFacts, HealthState, Planes,
};

pub use super::mail_vectors::{excludes, recording, ACCOUNT, MESSAGE, SCOPE};

const AGENT: &str = "fixture-alfonso";
const MACHINE: &str = "11223344556677889900aabbccddeeff";
pub const CHANNEL: u16 = 51;

pub struct Fixture {
    pub planes: Planes,
    pub service: Arc<ScriptedCingulate>,
    pub call_file: InMemoryCallRecordStorage,
    fake: Fake,
}

impl Fixture {
    /// `blocking_control` runs on the Mail construction worker at Make, not on the async caller.
    pub async fn new(
        rules_file: PathBuf,
        blocking_control: impl Fn() + std::marker::Send + Sync + 'static,
    ) -> Self {
        let mut fake = Fake::default();
        fake.hook = Some(Arc::new(move |step| {
            if step == Make {
                blocking_control();
            }
            None
        }));

        let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
        let service = ScriptedCingulate::new().accept_execution_reports();
        service.report_features(Some(CingulateFeatures {
            transient_preview_once: true,
            ..Default::default()
        }));
        planes.consent = Arc::new(ConsentDesk::new(Arc::new(service.clone())));
        let call_file = InMemoryCallRecordStorage::new();
        planes.calls = Arc::new(CallRecords::open(
            Box::new(call_file.clone()),
            crate::wall_clock_ms(),
        ));

        let management = Arc::get_mut(&mut planes.management).unwrap();
        management.abilities.abilities = AbilityPlane::for_mail_privacy_test();
        let grants = Arc::new(AbilityGrants::in_memory());
        grants.enable_unrestricted_mail_fixture(AGENT);
        seed(&grants);
        management.abilities.ability_grants = Some(grants);
        management
            .abilities
            .ability_access_fixture
            .invoke_app_command = Some(fake.driver());
        let computer = ComputerId::from_connected_devices_self(MACHINE.into()).unwrap();
        management
            .abilities
            .set_mail_computer_fixture(Some(computer.clone()));
        management.abilities.email_rules = Arc::new(email_rules::Store::isolated_disk(rules_file));
        management
            .abilities
            .email_rules
            .add(
                Add {
                    agent_id: AGENT,
                    computer: &computer,
                    accounts: &[ReviewedAccount {
                        mail_account_id: ACCOUNT[0].into(),
                        addresses: vec!["From@EXAMPLE.net".into()],
                    }],
                    recipients: &RecipientScope::parse("exact", Some(SCOPE)).unwrap(),
                    effect: Effect::Allow,
                },
                || true,
            )
            .await
            .unwrap();

        bind(&planes);
        Self {
            planes,
            service,
            call_file,
            fake,
        }
    }

    pub fn record_count(&self) -> usize {
        self.planes.calls.record_count()
    }

    pub fn assert_waiting_for_approval(&self) {
        assert_eq!(self.fake.steps(), [Accounts]);
    }

    pub fn assert_only_one_send(&self) {
        let events = self.fake.events();
        assert_eq!(events.iter().filter(|(step, _)| *step == Send).count(), 1);
        assert!(!events.iter().any(|(step, _)| matches!(step, Save | Id)));
        for (event, target) in events {
            let expected = event.names_the_message().then_some(0);
            assert_eq!(target, expected, "{event:?}");
        }
    }
}

fn seed(grants: &AbilityGrants) {
    let version =
        AbilityVersion::from_package(&parse_builtin(builtin_mail_drafts_manifest()).unwrap());
    let stamp = grants.snapshot(AGENT, MAIL_DRAFTS).unwrap().stamp;
    grants
        .compare_and_write(
            GrantRow {
                agent_id: AGENT.into(),
                ability: version.ability,
                reach: version.reach,
                reach_digest: version.reach_digest,
                acts_allowed: version.acts,
                picks: Picks {
                    mail_address: None,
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

fn bind(planes: &Planes) {
    let principal = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("ability-use-fixture", "session"),
        Some(principal.clone()),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(principal, "ability-head", 1, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_delegates(true)
                    .with_agent_id(Some(AGENT.into())),
            ),
    ));
    facts.effective_capability_scope = Some(vec![crate::flat_tools::ABILITY_USE_CAPABILITY.into()]);
    planes.routes.insert(CHANNEL, 1, facts);
}
