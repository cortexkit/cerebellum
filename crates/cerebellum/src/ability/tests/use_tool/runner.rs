use super::*;
use subc_protocol::call_mode::CallMode;
use subc_protocol::scope::{ParentState, ScopeParent};
use subc_protocol::session::{ModuleControlRequest, ModuleControlResponse};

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
        crate::control_flags(),
        0,
        0,
        9,
        serde_json::to_vec(&bind).unwrap(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(request, &writer, &fixture.planes)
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
    bind_tool(
        &fixture,
        CHANNEL,
        "thalamus-harness",
        head_stamp(),
        CallMode::Classic,
    )
    .await;
    bind_tool(
        &fixture,
        CHANNEL + 1,
        "basal",
        linked_run_stamp(),
        CallMode::Codemode,
    )
    .await;
    assert_calendar_read(&fixture, CHANNEL + 1).await;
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
