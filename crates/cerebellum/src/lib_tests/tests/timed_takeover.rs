use super::*;
use crate::agent_grants::GrantHolder;
use crate::computer_grants::tests::{
    cards::timed_takeover::{approve, holder_context_at_epoch},
    stamp, CardService,
};
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::clock::MonotonicClock;
use subc_protocol::scope::{ScopeKind, ScopeStamp, ScopeStatus};

const SCOPE_REF: &str = "scope:takeover-worker";

struct Fixture {
    planes: Planes,
    tx: mpsc::Sender<Frame>,
    rx: mpsc::Receiver<Frame>,
    service: Arc<CardService>,
}

impl Fixture {
    async fn new() -> Self {
        let mut planes = open_grant_planes();
        planes.scopes = Arc::new(scope_watch::ScopeRevocation::with_intervals(
            Duration::from_millis(5),
            HANG_GUARD,
        ));
        planes
            .management
            .apps
            .computer_grants()
            .set_takeover_timed(true);
        let (tx, rx) = mpsc::channel(8);
        let mut fixture = Self {
            planes,
            tx,
            rx,
            service: CardService::new(),
        };
        fixture.bind(5, 1).await;
        fixture.approve(5).await;
        assert_eq!(fixture.approvals(), 1);
        fixture
    }

    fn stamp(epoch: u64) -> ScopeStamp {
        let mut stamp = stamp("test-project");
        stamp.scope_ref = SCOPE_REF.into();
        stamp.scope_epoch = epoch;
        stamp.kind = ScopeKind::Worker;
        stamp
    }

    async fn send(&self, ty: FrameType, channel: u16, epoch: u32, corr: u64, body: Value) {
        let frame = Frame::build_with_version(
            subc_protocol::PROTOCOL_VERSION,
            ty,
            control_flags(),
            channel,
            epoch,
            corr,
            if ty == FrameType::Goodbye {
                Vec::new()
            } else {
                serde_json::to_vec(&body).unwrap()
            },
        )
        .unwrap();
        assert!(handle_frame(frame, &self.tx, &self.planes).await.unwrap());
    }

    async fn bind(&mut self, channel: u16, epoch: u64) {
        let bind = ModuleControlRequest::RouteBind {
            role_versions: None,
            call_mode: None,
            route_channel: channel,
            epoch: 1,
            target: subc_protocol::RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
            identity: subc_protocol::BindIdentity::new("test", format!("worker-{epoch}")),
            principal: session_caller_principal_for_test(),
            consumer_capabilities: Some(vec!["elicitation".into()]),
            admission_facts: Some(json!({
                "agentProjectId":"test-project", "sessionKind":"subagent",
                "effectiveCapabilityScope":["*"]
            })),
            scope: Some(Self::stamp(epoch)),
        };
        self.send(FrameType::Request, 0, 0, channel.into(), json!(bind))
            .await;
        let reply = next_frame(&mut self.rx).await;
        assert_eq!(
            reply.header.ty,
            FrameType::Response,
            "{}",
            String::from_utf8_lossy(&reply.body)
        );
    }

    async fn close(&self) {
        self.send(FrameType::Goodbye, 5, 1, 0, json!({})).await;
    }

    async fn answer_live(&mut self, epoch: u64) {
        let corr = self.describe_request().await;
        self.answer_describe(corr, "live", epoch).await;
    }

    async fn describe_request(&mut self) -> u64 {
        let question = next_frame(&mut self.rx).await;
        assert_eq!(question.header.ty, FrameType::Request);
        let body: Value = serde_json::from_slice(&question.body).unwrap();
        assert_eq!(body["op"], "scope.describe");
        assert_eq!(body["ref"], SCOPE_REF);
        question.header.corr
    }

    async fn answer_describe(&self, corr: u64, status: &str, epoch: u64) {
        self.send(
            FrameType::Response,
            0,
            0,
            corr,
            json!({"op":"scope.describe", "status":status, "scope_epoch":epoch,
                "daemon_incarnation":"test-incarnation", "owner_synced":true,
                "owner_configured":true}),
        )
        .await;
    }

    async fn approve(&self, channel: u16) {
        let bound = self.planes.routes.get(channel, 1).unwrap();
        let stamp = bound.scope.as_ref().unwrap();
        let mut context = holder_context_at_epoch(
            &self.service,
            GrantHolder::Worker {
                agent_id: "test-project".into(),
                scope_ref: stamp.scope_ref.clone(),
            },
            stamp.scope_epoch,
        );
        assert_eq!(
            context.caller.scope,
            Some(scope_watch::ScopeKey::from_stamp(stamp))
        );
        let conversation_key = bound.identity.conversation_key.clone();
        context.caller.conversation_key = conversation_key.clone();
        context.route = Arc::new(BoundRoute {
            routes: Arc::clone(&self.planes.routes),
            channel,
            epoch: 1,
            conversation_key,
        });
        context.timed_worker_scopes = Some(Arc::clone(&self.planes.scopes));
        approve(
            &self.service,
            self.planes.management.apps.computer_grants(),
            &context,
            &ProcessGrant {
                pid: 70,
                bundle_identity: "com.example.Editor".into(),
                process_generation_evidence: "1000".into(),
            },
            self.planes.lease_clock.as_ref(),
        )
        .await;
    }

    fn approvals(&self) -> usize {
        self.planes
            .management
            .apps
            .computer_grants()
            .timed_takeover_rows(
                None,
                self.planes.lease_clock.suspend_inclusive_now(),
                |_| false,
            )
            .len()
    }
}

#[tokio::test]
async fn close_then_bind_requires_a_new_workers_timed_takeover_approval() {
    let mut fixture = Fixture::new().await;
    fixture.close().await;
    fixture.answer_live(1).await;
    // The approval is the only resource keeping the closed route's watcher
    // alive. The replacement can be published before it binds a route.
    fixture.answer_live(2).await;
    let old = scope_watch::ScopeKey::from_stamp(&Fixture::stamp(1));
    tokio::time::timeout(HANG_GUARD, async {
        while fixture.planes.scopes.is_watching(&old) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("watcher finished the superseded scope");
    assert_eq!(fixture.approvals(), 0);
    fixture.bind(6, 2).await;
    fixture.approve(6).await;
}

#[tokio::test]
async fn bind_then_close_requires_a_new_workers_timed_takeover_approval() {
    let mut fixture = Fixture::new().await;
    fixture.bind(6, 2).await;
    assert_eq!(
        fixture.approvals(),
        0,
        "the bind must purge before the old route closes"
    );
    fixture.close().await;
    fixture.answer_live(2).await;
    fixture.approve(6).await;
}

#[tokio::test]
async fn older_watcher_retires_timed_takeover_approval_at_reported_ended_epoch() {
    let mut fixture = Fixture::new().await;
    let old = scope_watch::ScopeKey::from_stamp(&Fixture::stamp(1));
    fixture.planes.routes.remove(5, 1).unwrap();
    let watcher = tokio::spawn(watch_scope(fixture.planes.clone(), fixture.tx.clone(), old));
    let corr = fixture.describe_request().await;

    // The old watcher's request is still in flight when the next worker binds.
    fixture.bind(6, 2).await;
    fixture.approve(6).await;
    assert_eq!(fixture.approvals(), 1);

    fixture.answer_describe(corr, "ended", 2).await;
    tokio::time::timeout(HANG_GUARD, watcher)
        .await
        .expect("watcher finished after the ended answer")
        .unwrap();
    assert_eq!(fixture.approvals(), 0);
}

#[tokio::test]
async fn ending_timed_takeover_retires_watched_epoch_despite_lower_reported_epoch() {
    let mut fixture = Fixture::new().await;
    fixture.bind(6, 2).await;
    fixture.approve(6).await;
    assert_eq!(fixture.approvals(), 1);

    let watched = scope_watch::ScopeKey::from_stamp(&Fixture::stamp(2));
    let answer = scope_watch::DescribeAnswer {
        status: ScopeStatus::Ended,
        scope_epoch: Some(1),
        owner_synced: true,
        owner_configured: true,
    };
    // The watcher rejects this answer, so call the purge helper directly.
    scope_watch::end_timed_takeover(&fixture.planes, &watched, Some(&answer));

    assert_eq!(fixture.approvals(), 0, "the watched epoch must be purged");
}
