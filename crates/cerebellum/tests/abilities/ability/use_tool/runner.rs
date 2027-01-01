use cerebellum::for_tests::abilities::use_tool::{principal, Fixture, AGENT, CALENDAR, CHANNEL};
use serde_json::json;
use subc_protocol::call_mode::CallMode;
use subc_protocol::scope::{ParentState, ScopeParent};
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
use subc_protocol::session::{ModuleControlRequest, ModuleControlResponse};
use subc_protocol::{BindIdentity, Frame, FrameType, RouteTarget};
use tokio::sync::mpsc;

const HEAD: &str = "runner-ability-head";

pub(super) async fn bind_tool(
    fixture: &Fixture,
    channel: u16,
    module: &str,
    stamp: ScopeStamp,
    mode: CallMode,
) {
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: Some(mode),
        route_channel: channel,
        epoch: 1,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new("test", "unattested-runner-session"),
        principal: principal(module),
        consumer_capabilities: None,
        admission_facts: None,
        scope: Some(stamp),
    };
    let request = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        0,
        0,
        9,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    cerebellum::handle_frame_for_test(request, &writer, &fixture.planes)
        .await
        .unwrap();
    let ack = outgoing.recv().await.unwrap();
    assert_eq!(
        ack.header.ty,
        FrameType::Response,
        "{}",
        String::from_utf8_lossy(&ack.body)
    );
    assert!(matches!(
        serde_json::from_slice::<ModuleControlResponse>(&ack.body).unwrap(),
        ModuleControlResponse::RouteBindAck {}
    ));
}

pub(super) fn head_stamp() -> ScopeStamp {
    ScopeStamp::new(principal("prefrontal").unwrap(), HEAD, 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(AGENT.into()))
                .with_delegates(true),
        )
}

/// A program the agent of [`head_stamp`] runs.
pub(super) fn linked_run_stamp() -> ScopeStamp {
    let owner = principal("prefrontal").unwrap();
    ScopeStamp::new(owner.clone(), "runner-ability-run", 1, ScopeKind::Ephemeral)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(AGENT.into()))
                .with_run_id(Some("ability-run".into())),
        )
        .with_parent(Some(ScopeParent::new(owner, HEAD, 1)))
        .with_parent_state(Some(ParentState::Linked))
}

async fn assert_calendar_read(fixture: &Fixture, channel: u16) {
    let (ty, reply) = fixture
        .call(
            channel,
            CALENDAR,
            "calendars.list",
            json!({}),
            Some("runner-calendar-read"),
        )
        .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(
        reply,
        json!({"ability": CALENDAR, "version": "1.0.0", "action": "calendars.list", "result": {"items": []}})
    );
    let seen = fixture.source.scopes.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0.as_json(), json!({"calendar":["second"]}));
}

#[tokio::test]
async fn broca_head_reads_its_granted_ability() {
    let fixture = Fixture::new(None);
    fixture.seed(AGENT);
    bind_tool(&fixture, CHANNEL, "broca", head_stamp(), CallMode::Classic).await;
    assert_calendar_read(&fixture, CHANNEL).await;
}

#[tokio::test]
async fn thalamus_harness_head_reads_its_granted_ability() {
    let fixture = Fixture::new(None);
    fixture.seed(AGENT);
    bind_tool(
        &fixture,
        CHANNEL,
        "thalamus-harness",
        head_stamp(),
        CallMode::Classic,
    )
    .await;
    assert_calendar_read(&fixture, CHANNEL).await;
}

#[tokio::test]
async fn linked_run_reads_the_runner_heads_granted_ability() {
    let fixture = Fixture::new(None);
    fixture.seed(AGENT);
    bind_head_and_linked_run(&fixture).await;
    assert_calendar_read(&fixture, CHANNEL + 1).await;
}

/// A harness head on `CHANNEL`, and a program it runs on the next channel.
async fn bind_head_and_linked_run(fixture: &Fixture) {
    bind_tool(
        fixture,
        CHANNEL,
        "thalamus-harness",
        head_stamp(),
        CallMode::Classic,
    )
    .await;
    bind_tool(
        fixture,
        CHANNEL + 1,
        "basal",
        linked_run_stamp(),
        CallMode::Codemode,
    )
    .await;
}

#[tokio::test]
async fn runner_identity_without_delegation_cannot_use_an_ability_grant() {
    let fixture = Fixture::new(None);
    fixture.seed(AGENT);
    let mut stamp = head_stamp();
    stamp.attributes.delegates = false;
    bind_tool(&fixture, CHANNEL, "broca", stamp, CallMode::Classic).await;
    let (ty, reply) = fixture
        .call(
            CHANNEL,
            CALENDAR,
            "calendars.list",
            json!({}),
            Some("runner-calendar-read"),
        )
        .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply["outcome"], "ability_agent_required");
    assert!(fixture.source.steps.lock().unwrap().is_empty());
}

/// Photoshop export has no caller check of its own: whoever may use another
/// built-in for the Fonso may use this one, and nobody is asked per export.
#[cfg(photoshop_export_reviewed)]
mod photoshop {
    use super::*;
    use cerebellum::for_tests::abilities::{abilities_mut, use_tool::ABILITY_USE_CAPABILITY};
    use cerebellum_ability::package::parse_builtin;
    use cerebellum_ability::tokens::Platform;
    use cerebellum_ability::{app_command::CommandArgs, package::PHOTOSHOP_EXPORT};
    use cerebellum_ability_service::ability::host_builtin;
    use cerebellum_ability_service::ability_use::host_command::Outcome;
    use cerebellum_ability_service::for_tests::ability::stores::FakeStore;
    use cerebellum_permissions::ability_grants::{turn_on::AbilityVersion, GrantRow, Picks};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    /// A Mac with a pretend Photoshop, and the commands that reached it.
    fn rig(turned_on: bool) -> (Fixture, Arc<Mutex<Vec<&'static str>>>) {
        let mut fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
        let reached = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::clone(&reached);
        cerebellum_ability_service::for_tests::ability::set_invoke_app_command(
            abilities_mut(&mut fixture.planes),
            Some(Arc::new(move |_, args| {
                commands.lock().unwrap().push(match args {
                    CommandArgs::PhotoshopDocuments => "documents",
                    CommandArgs::PhotoshopExport(_) => "export",
                    CommandArgs::MailCreateDraft(_) | CommandArgs::MailSend(_) => {
                        panic!("a Photoshop call became a Mail command")
                    }
                });
                Box::pin(async { Outcome::Created })
            })),
        );
        if turned_on {
            let manifest = host_builtin(PHOTOSHOP_EXPORT).unwrap().manifest;
            let version = AbilityVersion::from_package(&parse_builtin(manifest).unwrap());
            let row = GrantRow {
                agent_id: AGENT.into(),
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
            };
            let stamp = fixture
                .store()
                .snapshot(AGENT, PHOTOSHOP_EXPORT)
                .unwrap()
                .stamp;
            fixture
                .store()
                .compare_and_write(row, stamp)
                .unwrap()
                .unwrap();
        }
        (fixture, reached)
    }

    async fn use_photoshop(fixture: &Fixture, channel: u16, action: &str) -> Value {
        let input = match action {
            "documents" => json!({}),
            _ => json!({"document": 1, "format": "png"}),
        };
        let (ty, reply) = fixture
            .call(channel, PHOTOSHOP_EXPORT, action, input, None)
            .await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        reply
    }

    async fn assert_served(fixture: &Fixture, channel: u16, reached: &Mutex<Vec<&'static str>>) {
        for action in ["documents", "export"] {
            let reply = use_photoshop(fixture, channel, action).await;
            assert!(reply.get("outcome").is_none(), "{reply}");
            assert_eq!(reply["ability"], PHOTOSHOP_EXPORT);
            assert_eq!(reply["action"], action);
        }
        assert_eq!(*reached.lock().unwrap(), ["documents", "export"]);
        assert_eq!(fixture.service.opens(), 0, "an export needs no card");
    }

    fn bind_flow(fixture: &Fixture) {
        fixture.bind(
            CHANNEL,
            "photoshop-flow",
            true,
            Some(AGENT),
            true,
            ABILITY_USE_CAPABILITY,
        );
    }

    #[tokio::test]
    async fn an_interactive_fonso_uses_photoshop_without_a_card() {
        let (fixture, reached) = rig(true);
        fixture.head();
        assert_served(&fixture, CHANNEL, &reached).await;
    }

    #[tokio::test]
    async fn a_worker_acting_for_the_fonso_uses_photoshop() {
        for module in ["broca", "thalamus-harness"] {
            let (fixture, reached) = rig(true);
            bind_tool(&fixture, CHANNEL, module, head_stamp(), CallMode::Classic).await;
            assert_served(&fixture, CHANNEL, &reached).await;
        }
    }

    #[tokio::test]
    async fn a_program_the_fonso_runs_uses_photoshop() {
        let (fixture, reached) = rig(true);
        bind_head_and_linked_run(&fixture).await;
        assert_served(&fixture, CHANNEL + 1, &reached).await;
    }

    #[tokio::test]
    async fn an_automation_acting_for_a_fonso_with_photoshop_turned_on_is_served() {
        let (fixture, reached) = rig(true);
        bind_flow(&fixture);
        assert_served(&fixture, CHANNEL, &reached).await;
    }

    #[tokio::test]
    async fn an_automation_without_the_photoshop_permission_is_refused_without_a_card() {
        let (fixture, reached) = rig(false);
        bind_flow(&fixture);
        for action in ["documents", "export"] {
            assert_eq!(
                use_photoshop(&fixture, CHANNEL, action).await,
                json!({"outcome": "ability_grant_required", "remedy": "Turn on this ability in this Fonso's settings."})
            );
        }
        assert!(reached.lock().unwrap().is_empty());
        assert_eq!(fixture.service.opens(), 0);
    }

    #[tokio::test]
    async fn a_caller_that_does_not_act_for_the_fonso_cannot_use_photoshop() {
        let (fixture, reached) = rig(true);
        let mut stamp = head_stamp();
        stamp.attributes.delegates = false;
        bind_tool(&fixture, CHANNEL, "broca", stamp, CallMode::Classic).await;
        let reply = use_photoshop(&fixture, CHANNEL, "export").await;
        assert_eq!(reply["outcome"], "ability_agent_required");
        assert!(reached.lock().unwrap().is_empty());
    }
}
