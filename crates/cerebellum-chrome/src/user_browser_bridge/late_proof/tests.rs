use super::*;
use serde_json::json;

const OWNER: Route = Route {
    channel: 1,
    epoch: 1,
};
const OTHER: Route = Route {
    channel: 2,
    epoch: 1,
};

fn launch(
    bridge: &UserBrowserBridge,
    route: Route,
    name: &str,
) -> tokio::task::JoinHandle<ActionOutcome> {
    let bridge = bridge.clone();
    let command = json!({ "action": name });
    tokio::spawn(async move { bridge.invoke(route, command, CancelHandle::pending()).await })
}

/// Let every task run as far as it can at the present time.
async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

async fn pass(time: Duration) {
    settle().await;
    tokio::time::advance(time).await;
    settle().await;
}

/// A click that reached the page, ran out of time and was answered without the
/// extension's proof, [`CANCEL_DEADLINE`] after its Cancel.
struct Unproven {
    bridge: UserBrowserBridge,
    gauges: &'static ConnectionGauges,
    outgoing: outgoing::Outgoing,
    epoch: u64,
    attach: Message,
    dispatch: Message,
}

impl Unproven {
    async fn new() -> Self {
        let gauges = Box::leak(Box::new(ConnectionGauges::new()));
        let bridge = UserBrowserBridge::with_gauges(
            Arc::new(
                cerebellum_permissions::browser_standing_grants::StandingBrowserGrants::in_memory(),
            ),
            gauges,
        );
        let (epoch, mut outgoing, _) = bridge.connect().unwrap();
        let task = launch(&bridge, OWNER, "click");
        let attach = outgoing.recv().await.unwrap();
        assert!(bridge.should_send(&attach));
        let reply = |body| {
            bridge.receive(Message {
                id: attach.id,
                epoch,
                body,
            });
        };
        reply(MessageBody::Attached {
            extension_revision: Some(EXTENSION_REVISION),
        });
        let dispatch = outgoing.recv().await.unwrap();
        assert_eq!(dispatch.body, MessageBody::Dispatch);
        reply(MessageBody::Dispatched {
            input_dispatched: true,
        });
        pass(REPLY_DEADLINE).await;
        assert_eq!(outgoing.recv().await.unwrap().body, MessageBody::Cancel);
        pass(CANCEL_DEADLINE).await;
        assert!(task.is_finished(), "the caller waited for the proof");
        let answer = task.await.unwrap();
        assert_eq!(answer.terminal, Terminal::OutcomeUnknown);
        assert_eq!(answer.reason, Some(Reason::CancelDeadline));
        assert_eq!(answer.input_dispatched, Some(true));
        Self {
            bridge,
            gauges,
            outgoing,
            epoch,
            attach,
            dispatch,
        }
    }

    fn send(&self, id: u64, body: MessageBody) {
        self.bridge.receive(Message {
            id,
            epoch: self.epoch,
            body,
        });
    }

    fn prove(&self) {
        self.send(
            self.attach.id,
            MessageBody::Cancelled {
                input_dispatched: true,
                detached: true,
            },
        );
    }

    /// The word health gives for the end of the connection, `null` before it.
    fn ended(&self) -> Value {
        let mut metrics = serde_json::Map::new();
        self.gauges.insert_into(&mut metrics);
        metrics["userBrowserLastDisconnectReason"].clone()
    }

    fn assert_waits(&mut self) {
        assert_eq!(self.bridge.connected_epoch(), Some(self.epoch));
        assert!(self.outgoing.try_recv().is_none(), "an action was sent");
        assert!(!self.bridge.should_send(&self.attach));
        assert!(!self.bridge.should_send(&self.dispatch));
    }

    /// Answer the next action to reach the extension.
    async fn serve_next(&mut self) {
        let attach = self.outgoing.recv().await.unwrap();
        assert!(matches!(attach.body, MessageBody::Attach { .. }));
        self.send(
            attach.id,
            MessageBody::Attached {
                extension_revision: Some(EXTENSION_REVISION),
            },
        );
        assert_eq!(
            self.outgoing.recv().await.unwrap().body,
            MessageBody::Dispatch
        );
        self.send(
            attach.id,
            MessageBody::Dispatched {
                input_dispatched: false,
            },
        );
        self.send(
            attach.id,
            MessageBody::Completed {
                result: json!({"ok":true}),
                input_dispatched: false,
                detached: true,
            },
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_proof_keeps_the_connection_and_lets_the_waiting_call_run() {
    let mut late = Unproven::new().await;
    let other = launch(&late.bridge, OTHER, "snapshot");
    pass(DETACH_PROOF_DEADLINE - CANCEL_DEADLINE - Duration::from_millis(1)).await;
    late.assert_waits();
    assert!(!other.is_finished(), "a call on another tab was refused");

    late.prove();
    late.serve_next().await;
    assert_eq!(other.await.unwrap().terminal, Terminal::Completed);
    assert_eq!(late.bridge.connected_epoch(), Some(late.epoch));
    assert_eq!(late.ended(), Value::Null);
    assert!(!late.bridge.should_send(&late.dispatch));
    settle().await;
    assert!(late.bridge.state().calls.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_proof_that_never_comes_closes_the_connection_at_the_limit() {
    let mut late = Unproven::new().await;
    let other = launch(&late.bridge, OTHER, "snapshot");
    // The extension goes on talking about the action, which proves nothing.
    late.send(
        late.attach.id,
        MessageBody::Cancelled {
            input_dispatched: true,
            detached: false,
        },
    );
    pass(DETACH_PROOF_DEADLINE - CANCEL_DEADLINE - Duration::from_millis(1)).await;
    late.assert_waits();
    pass(Duration::from_millis(1)).await;
    assert_eq!(late.bridge.connected_epoch(), None);
    assert_eq!(late.ended(), "cancel_deadline");
    let other = other.await.unwrap();
    assert_eq!(other.reason, Some(Reason::ConnectionLost));
    assert_eq!(other.input_dispatched, Some(false));
}

#[tokio::test(start_paused = true)]
async fn a_late_reply_that_denies_the_sent_input_is_no_proof() {
    let late = Unproven::new().await;
    late.send(
        late.attach.id,
        MessageBody::Cancelled {
            input_dispatched: false,
            detached: true,
        },
    );
    settle().await;
    assert_eq!(late.bridge.connected_epoch(), None);
    assert_eq!(late.ended(), "cancel_deadline");
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_or_a_closed_connection_ends_the_wait_at_once() {
    for shutdown in [true, false] {
        let late = Unproven::new().await;
        if shutdown {
            late.bridge.shutdown();
        } else {
            late.bridge
                .disconnect(late.epoch, DisconnectReason::PeerClosed);
        }
        settle().await;
        assert!(late.bridge.state().calls.is_empty());
        assert_eq!(
            late.ended(),
            if shutdown { "shutdown" } else { "peer_closed" }
        );
        assert!(!late.bridge.should_send(&late.dispatch));
    }
}

/// The extension still cleans up after its route is gone, so ending the wait
/// then would send the next action beside it.
#[tokio::test(start_paused = true)]
async fn a_closed_route_leaves_the_others_waiting_for_the_proof() {
    let mut late = Unproven::new().await;
    late.bridge.goodbye(OWNER, ClaimRelease::RouteClosed);
    assert_eq!(
        late.outgoing.recv().await.unwrap().body,
        MessageBody::Goodbye { route: OWNER }
    );
    let other = launch(&late.bridge, OTHER, "snapshot");
    pass(Duration::from_secs(5)).await;
    late.assert_waits();
    late.prove();
    late.serve_next().await;
    assert_eq!(other.await.unwrap().terminal, Terminal::Completed);
}
