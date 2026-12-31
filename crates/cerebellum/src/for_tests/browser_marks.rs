use crate::test_support::HANG_GUARD;
use crate::*;
use std::future::Future;
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::{Principal, RouteTarget};

const FIXTURE_AGENT: &str = "fixture-agent";

pub(crate) fn bind_tool_scope(stamp: &ScopeStamp) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", &stamp.scope_ref),
        Some(stamp.owner.clone()),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(stamp.clone()))
}

pub(crate) fn principal(module: &str) -> Option<Principal> {
    Some(Principal::Reserved {
        module_id: module.into(),
    })
}

pub(crate) fn facts(module: &str) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("fixture", "conversation"),
        principal(module),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

pub(crate) fn exact_scope(stamp: &ScopeStamp) -> ScopeParent {
    ScopeParent::new(stamp.owner.clone(), &stamp.scope_ref, stamp.scope_epoch)
}

pub(crate) fn head_stamp(scope: &str, agent: &str) -> ScopeStamp {
    ScopeStamp::new(principal("prefrontal").unwrap(), scope, 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent.into())))
}

pub(crate) fn request(channel: u16, body: Value) -> Frame {
    Frame::build(
        FrameType::Request,
        control_flags(),
        channel,
        if channel == 0 { 0 } else { 1 },
        1,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

pub(crate) async fn wire(
    planes: &Planes,
    caller: AcceptedBindFacts,
    body: Value,
) -> (FrameType, Value) {
    let frame = wire_frame(planes, caller, body).await;
    (
        frame.header.ty,
        serde_json::from_slice(&frame.body).unwrap(),
    )
}

pub(crate) async fn wire_frame(planes: &Planes, caller: AcceptedBindFacts, body: Value) -> Frame {
    planes.routes.insert(8, 1, caller);
    let (tx, mut rx) = mpsc::channel(8);
    tokio::time::timeout(HANG_GUARD, async {
        handle_route_request(request(8, body), &tx, planes)
            .await
            .unwrap();
        rx.recv().await.unwrap()
    })
    .await
    .expect("broker route did not reply")
}

pub(crate) fn scope_params(scope: &ScopeParent, parent: Option<&ScopeParent>) -> Value {
    let mut params = json!({"scope":scope});
    if let Some(parent) = parent {
        params["parent_scope"] = json!(parent);
    }
    params
}

pub(crate) struct Supervisor<'a> {
    planes: &'a Planes,
    _tx: mpsc::Sender<Frame>,
    rx: mpsc::Receiver<Frame>,
}

impl<'a> Supervisor<'a> {
    pub(crate) fn connect(planes: &'a Planes) -> Self {
        let (tx, rx) = mpsc::channel(8);
        assert!(planes.scopes.control.connect(&tx));
        Self {
            planes,
            _tx: tx,
            rx,
        }
    }

    pub(crate) async fn describe(&mut self, tuple: &ScopeParent) -> u64 {
        let frame = tokio::time::timeout(HANG_GUARD, self.rx.recv())
            .await
            .expect("broker did not send scope.describe")
            .unwrap();
        assert_eq!(
            (frame.header.ty, frame.header.channel),
            (FrameType::Request, 0)
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&frame.body).unwrap(),
            json!({"op":"scope.describe","owner":tuple.owner,"ref":tuple.scope_ref}),
        );
        frame.header.corr
    }

    pub(crate) fn assert_idle(&mut self) {
        assert!(self.rx.try_recv().is_err(), "unexpected supervisor request");
        assert_eq!(self.planes.scopes.control.outstanding(), 0);
    }

    pub(crate) async fn run<T: std::fmt::Debug>(
        &mut self,
        describes: &[(ScopeParent, Option<&ScopeStamp>)],
        call: impl Future<Output = T>,
    ) -> T {
        let result = tokio::time::timeout(HANG_GUARD, async {
            let answers = async {
                for (tuple, stamp) in describes {
                    let corr = self.describe(tuple).await;
                    let mut answer = json!({
                        "op":"scope.describe", "status":"not_live", "daemon_incarnation":"test-daemon",
                        "owner_synced":true, "owner_configured":true,
                    });
                    if let Some(stamp) = stamp {
                        answer["status"] = json!("live");
                        answer["scope_epoch"] = json!(stamp.scope_epoch);
                        answer["scope"] = json!(stamp);
                    }
                    assert!(self.planes.scopes.control.deliver(
                        corr,
                        scope_watch::ControlAnswer::Response(answer),
                    ));
                }
            };
            tokio::pin!(answers, call);
            tokio::select! {
                biased;
                () = &mut answers => call.await,
                premature = &mut call => panic!("broker replied before describing {describes:?}: {premature:?}"),
            }
        })
        .await
        .expect("broker did not finish its scope lookup");
        self.assert_idle();
        result
    }

    pub(crate) async fn live<T: std::fmt::Debug>(
        &mut self,
        scope: &ScopeStamp,
        parent: Option<&ScopeStamp>,
        call: impl Future<Output = T>,
    ) -> T {
        let describes: Vec<_> = std::iter::once(scope)
            .chain(parent)
            .map(|stamp| (exact_scope(stamp), Some(stamp)))
            .collect();
        self.run(&describes, call).await
    }
}

pub async fn query(planes: &Planes, scope: &str) -> Value {
    // Reply fixtures sometimes bind their head. Script the supervisor with
    // that fixture's agent and epoch rather than inventing a conflicting stamp.
    let mut heads = planes
        .routes
        .scope_stamps_for_test()
        .into_iter()
        .filter(|stamp| {
            stamp.scope_ref == scope
                && stamp.owner == principal("prefrontal").unwrap()
                && stamp.kind == ScopeKind::Head
                && stamp.owner_authorized
                && stamp
                    .attributes
                    .agent_id
                    .as_ref()
                    .is_some_and(|id| !id.is_empty())
        });
    let head = heads
        .next()
        .unwrap_or_else(|| head_stamp(scope, FIXTURE_AGENT));
    assert!(heads.all(|stamp| exact_scope(&stamp) == exact_scope(&head)
        && stamp.attributes.agent_id == head.attributes.agent_id));
    query_scopes(planes, &head, None).await
}

pub(crate) async fn query_scopes(
    planes: &Planes,
    scope: &ScopeStamp,
    parent: Option<&ScopeStamp>,
) -> Value {
    let mut planes = planes.clone();
    planes.scopes = Arc::new(scope_watch::ScopeRevocation::default());
    let tuple = exact_scope(scope);
    let parent_tuple = parent.map(exact_scope);
    // Boxed: a test that asks many times would otherwise hold every call's state in its
    // own frame, and an unoptimized build then needs more stack than a test thread has.
    Box::pin(Supervisor::connect(&planes).live(
        scope,
        parent,
        query_wire(&planes, &tuple, parent_tuple.as_ref()),
    ))
    .await
}

pub(crate) async fn query_wire(
    planes: &Planes,
    scope: &ScopeParent,
    parent: Option<&ScopeParent>,
) -> Value {
    let (ty, reply) = wire(
        planes,
        facts("broca"),
        json!({"method":private_content::QUERY,"params":scope_params(scope, parent)}),
    )
    .await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply
}
