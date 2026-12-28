use super::*;
use crate::test_support::cause_samples;
use crate::{call_context::CALL_DEADLINE, run_arbitrated_route, HealthState};
use std::time::Duration;
use subc_protocol::{BindIdentity, FrameType, RouteTarget};

const SUBJECT: Subject<'_> = Subject {
    agent_id: "confirmed-agent",
    abilities: &["@cortexkit/ability-calendar"],
};
const SUMMARY: &str = "Turn on Calendar for this Fonso";

struct Fixture {
    planes: Planes,
    request: Frame,
    facts: AcceptedBindFacts,
}

impl Fixture {
    fn new() -> Self {
        let planes = Planes::new(Arc::new(HealthState::default()));
        let request = frame(
            FrameType::Request,
            (7, 9),
            42,
            json!({"method": "ability_access.grant", "params": {}}),
        );
        let facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "operator"),
            None,
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        );
        planes.routes.insert(7, 9, facts.clone());
        Self {
            planes,
            request,
            facts,
        }
    }

    async fn confirm(
        &self,
        writer: &mpsc::Sender<Frame>,
        summary: &str,
        budget: Duration,
    ) -> Check {
        let check = TerminalArbiter::scope_for_test(
            self.request.clone(),
            CALL_DEADLINE.scope(
                Instant::now() + budget,
                confirm(
                    &self.request,
                    writer,
                    &self.facts,
                    &self.planes,
                    SUBJECT,
                    summary,
                ),
            ),
        )
        .await;
        without_causes(check)
    }

    async fn audit(&self) -> Vec<Value> {
        let export = self.planes.activity_lines_for_test();
        assert!(!export.contains(SUMMARY));
        export
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .map(|row| {
                assert_eq!(row["do"], "note");
                assert_eq!(row["what"], "operator.confirm");
                assert_eq!(row["agent"], SUBJECT.agent_id);
                let [ability] = SUBJECT.abilities else {
                    panic!("expected one ability")
                };
                assert_eq!(row["where"], *ability);
                row
            })
            .collect()
    }
}

fn frame(kind: FrameType, route: (u16, u32), corr: u64, body: Value) -> Frame {
    Frame::build(
        kind,
        crate::control_flags(),
        route.0,
        route.1,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

async fn recv(receiver: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .expect("frame receive deadline")
        .expect("fixture writer remains open")
}

/// Every refusal says what went wrong. The recorded samples of the settings check with which
/// code, so the tests here compare the rest.
fn without_causes(check: Check) -> Check {
    match check {
        Check::Refused(reply) => {
            assert!(reply["causes"][0]["code"].is_string(), "{reply}");
            Check::Refused(cause_samples::without_causes(reply))
        }
        other => other,
    }
}

fn unavailable(reason: &str) -> Check {
    Check::Refused(
        json!({"outcome": "operator_confirmation_unavailable", "detail": {"reason": reason}}),
    )
}

#[tokio::test(start_paused = true)]
async fn daemon_outcomes_are_refused_or_confirmed_and_audited_once_each() {
    let f = Fixture::new();
    let (writer, mut outgoing) = mpsc::channel(8);
    let cases = [
        (
            FrameType::Response,
            json!({"op":"operator.confirm","outcome":"confirmed"}),
            "confirmed",
            None,
        ),
        (
            FrameType::Response,
            json!({"op":"operator.confirm","outcome":"other"}),
            "operator_confirmation_unavailable",
            Some("not_confirmed"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_declined","message":"refused"}),
            "operator_confirmation_declined",
            None,
        ),
        (
            FrameType::Error,
            json!({"code":"operator_declined","message":"refused","detail":{"reason":"backoff","retry_after_ms":1234}}),
            "operator_confirmation_declined",
            None,
        ),
        (
            FrameType::Error,
            json!({"code":"operator_declined","message":"refused","detail":{"reason":"caller_cancelled"}}),
            "operator_confirmation_unavailable",
            Some("cancelled"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_presence_unavailable","message":"refused"}),
            "operator_confirmation_unavailable",
            Some("presence_unavailable"),
        ),
        (
            FrameType::Error,
            json!({"code":"unsupported_control_frame","message":"refused"}),
            "operator_confirmation_unavailable",
            Some("unsupported"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_request_not_permitted","message":"refused"}),
            "operator_confirmation_unavailable",
            Some("not_permitted"),
        ),
        (
            FrameType::Error,
            json!({"code":"operator_summary_invalid","message":"refused"}),
            "operator_confirmation_unavailable",
            Some("summary_invalid"),
        ),
    ];
    for (index, (kind, body, outcome, reason)) in cases.into_iter().enumerate() {
        let daemon = async {
            let request = recv(&mut outgoing).await;
            assert_eq!(request.header.ty, FrameType::Request);
            assert_eq!((request.header.channel, request.header.epoch), (0, 0));
            let request_body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(
                request_body,
                json!({"op":"operator.confirm","summary": SUMMARY,"route_channel":7,"route_epoch":9})
            );
            let reply = frame(kind, (0, 0), request.header.corr, body);
            assert!(crate::deliver_control_reply(&reply, &f.planes));
        };
        let (result, ()) = tokio::join!(f.confirm(&writer, SUMMARY, CONFIRM_LIMIT), daemon);
        let expected = match (outcome, reason) {
            ("confirmed", _) => Check::Confirmed,
            (_, Some(reason)) => unavailable(reason),
            _ => Check::Refused(json!({"outcome": "operator_confirmation_declined"})),
        };
        assert_eq!(result, expected);
        let audit = f.audit().await;
        assert_eq!(audit.len(), index + 1);
        assert_eq!(audit[index]["how"], outcome);
        assert_eq!(audit[index]["with"]["reason"].as_str(), reason);
    }
}

#[tokio::test(start_paused = true)]
async fn local_refusals_are_audited_and_do_not_send_requests() {
    let f = Fixture::new();
    let (writer, mut outgoing) = mpsc::channel(8);
    assert_eq!(
        without_causes(confirm(&f.request, &writer, &f.facts, &f.planes, SUBJECT, SUMMARY).await),
        unavailable("no_channel")
    );
    assert_eq!(
        f.confirm(&writer, SUMMARY, CONFIRM_LIMIT - Duration::from_millis(1))
            .await,
        unavailable("deadline_too_short")
    );
    for summary in ["x".repeat(201), "title\nname".to_owned()] {
        assert_eq!(
            f.confirm(&writer, &summary, CONFIRM_LIMIT).await,
            unavailable("summary_invalid")
        );
    }
    assert!(matches!(
        outgoing.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    drop(outgoing);
    assert_eq!(
        f.confirm(&writer, SUMMARY, CONFIRM_LIMIT).await,
        unavailable("route_closed")
    );
    let audit = f.audit().await;
    let reasons: Vec<_> = audit
        .iter()
        .map(|row| row["with"]["reason"].as_str().unwrap())
        .collect();
    assert_eq!(
        reasons,
        [
            "no_channel",
            "deadline_too_short",
            "summary_invalid",
            "summary_invalid",
            "route_closed"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn management_timeout_refuses_and_withdraws_at_295_seconds() {
    let f = Fixture::new();
    let (writer, mut outgoing) = mpsc::channel(8);
    let start = Instant::now();
    assert_eq!(
        f.confirm(&writer, SUMMARY, Duration::from_secs(300)).await,
        unavailable("timeout")
    );
    assert_eq!(start.elapsed(), Duration::from_secs(295));
    let request = outgoing.try_recv().unwrap();
    let cancel = outgoing.try_recv().unwrap();
    assert_eq!(request.header.ty, FrameType::Request);
    assert_eq!(cancel.header.ty, FrameType::Cancel);
    assert_eq!(cancel.header.corr, request.header.corr);
    let audit = f.audit().await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["with"]["reason"], "timeout");
}

#[tokio::test(start_paused = true)]
async fn management_cancel_withdraws_on_the_open_route_and_discards_a_late_reply() {
    assert_withdrawal(
        frame(FrameType::Cancel, (7, 9), 42, Value::Null),
        Some("cancelled"),
        "cancelled",
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn ending_the_management_route_withdraws_confirmation() {
    assert_withdrawal(
        frame(FrameType::Goodbye, (7, 9), 0, Value::Null),
        None,
        "route_closed",
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn draining_the_module_withdraws_management_confirmation() {
    assert_withdrawal(
        frame(
            FrameType::Push,
            (0, 0),
            7,
            json!({"op":"module.draining", "reason":"restart", "deadline_ms":123}),
        ),
        Some("module_draining"),
        "cancelled",
    )
    .await;
}

async fn assert_withdrawal(stop: Frame, terminal_outcome: Option<&str>, audit_reason: &str) {
    let f = Fixture::new();
    let terminal = Arc::new(TerminalArbiter::new(f.request.clone()));
    let cancellation = f.planes.cancellations.register((7, 9, 42));
    *cancellation.handle.0.terminal.lock().unwrap() = Some(Arc::downgrade(&terminal));
    let guard = Arc::new(f.planes.health.enter_request());
    let (writer, mut incoming) = mpsc::channel(8);
    let (proxy, outgoing) = mpsc::channel(8);
    let (request, planes, facts) = (f.request.clone(), f.planes.clone(), f.facts.clone());
    let worker = async move {
        assert_eq!(
            confirm(&request, &proxy, &facts, &planes, SUBJECT, SUMMARY).await,
            Check::Stopped
        );
        Ok(())
    };
    let now = Instant::now();
    let route = run_arbitrated_route(
        worker,
        outgoing,
        writer.clone(),
        f.planes.clone(),
        cancellation,
        guard,
        terminal,
        now + Duration::from_secs(300),
        now + Duration::from_secs(310),
    );
    let daemon = async {
        let control_request = recv(&mut incoming).await;
        assert_eq!(control_request.header.ty, FrameType::Request);
        crate::handle_frame(stop, &writer, &f.planes).await.unwrap();
        let cancel = recv(&mut incoming).await;
        assert_eq!(cancel.header.ty, FrameType::Cancel);
        assert_eq!((cancel.header.channel, cancel.header.epoch), (0, 0));
        assert_eq!(cancel.header.corr, control_request.header.corr);
        let late = frame(
            FrameType::Response,
            (0, 0),
            cancel.header.corr,
            json!({"op":"operator.confirm","outcome":"confirmed"}),
        );
        assert!(!crate::deliver_control_reply(&late, &f.planes));

        if let Some(outcome) = terminal_outcome {
            let reply = recv(&mut incoming).await;
            assert_eq!(reply.header.ty, FrameType::Response);
            assert_eq!(
                (reply.header.channel, reply.header.epoch, reply.header.corr),
                (7, 9, 42)
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&reply.body).unwrap(),
                json!({"outcome": outcome})
            );
        }
    };
    tokio::join!(route, daemon);
    assert_eq!(
        f.planes.routes.get(7, 9).is_some(),
        terminal_outcome.is_some()
    );
    assert!(matches!(
        incoming.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    let audit = f.audit().await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["with"]["reason"], audit_reason);
}
