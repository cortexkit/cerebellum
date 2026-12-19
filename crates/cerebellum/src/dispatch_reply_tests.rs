//! A frame handler that waits for the daemon's answer to a control request gets
//! it while the handler is still running.
//!
//! The daemon sends that answer on the module connection, the same connection
//! whose frames the dispatch loop hands to handlers one at a time. Dispatch
//! ordering tests run the whole connection against a scripted daemon. Broker
//! probe tests feed channel-0 frames through the production frame handler.

use super::*;
use crate::scope_watch::{BrokerScopeFailure, ControlAnswer, ScopeKey, SCOPE_DESCRIBE_TIMEOUT};
use crate::test_support::HANG_GUARD;
use subc_protocol::scope::{ScopeKind, ScopeStamp};
use subc_transport::{read_frame, write_frame};
use tokio::time::Instant;

/// A display catalog whose read asks the daemon one control question on the
/// module connection, the way a claim mint does on a channel launch, and
/// records the answer it got (`None` when the question went unanswered).
struct AskingDisplay {
    scopes: Arc<scope_watch::ScopeRevocation>,
    answers: Arc<std::sync::Mutex<Vec<Option<ControlAnswer>>>>,
}

impl tool_display::Backend for AskingDisplay {
    fn declarers(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<Vec<String>>> + Send + '_>> {
        Box::pin(async move {
            let answer = self
                .scopes
                .control
                .request_connected(&json!({"op":"test.question"}), Duration::from_secs(2))
                .await;
            self.answers.lock().unwrap().push(answer);
            // The binding principal is the one display module, so the bind is
            // admitted as a view reader whatever the answer was.
            Some(vec!["display-reader".into()])
        })
    }
}

fn control_frame(ty: FrameType, corr: u64, body: Value) -> Frame {
    raw_control_frame(ty, corr, serde_json::to_vec(&body).unwrap())
}

fn raw_control_frame(ty: FrameType, corr: u64, body: Vec<u8>) -> Frame {
    Frame::build(ty, control_flags(), 0, 0, corr, body).unwrap()
}

/// A bind the module must check against the display catalog: a reserved
/// principal binding to cerebellum's tools may be a display module reading views.
fn view_reader_bind(corr: u64) -> Frame {
    control_frame(
        FrameType::Request,
        corr,
        json!({"op":"route.bind", "route_channel":9, "epoch":1,
            "principal":subc_protocol::Principal::Reserved { module_id: "display-reader".into() },
            "identity":subc_protocol::BindIdentity::new("test", "display"),
            "target":subc_protocol::RouteTarget::ToolProvider { module_id: "cerebellum".into() }}),
    )
}

async fn next(peer: &mut tokio::io::DuplexStream) -> Frame {
    tokio::time::timeout(HANG_GUARD, read_frame(peer))
        .await
        .expect("the module writes a frame")
        .unwrap()
        .expect("module connection open")
}

#[tokio::test]
async fn a_bind_awaiting_a_control_answer_gets_it_while_a_later_request_waits_its_turn() {
    let planes = crate::tests::management_bound_planes(1, 1);
    let answers = Arc::new(std::sync::Mutex::new(Vec::new()));
    planes.routes.display.connect(Arc::new(AskingDisplay {
        scopes: Arc::clone(&planes.scopes),
        answers: Arc::clone(&answers),
    }));
    let config = ModuleConfig {
        connection_file_path: PathBuf::new(),
        module_id: "cerebellum".into(),
        health: HealthConfig::DEFAULT,
        agent_cursor: false,
        browser: crate::browser_choice::BrowserSettings::default(),
    };
    let (module_side, mut peer) = tokio::io::duplex(1 << 20);
    let (mut reader, writer) = tokio::io::split(module_side);

    let daemon = async move {
        let hello = next(&mut peer).await;
        assert_eq!(hello.header.ty, FrameType::Hello);
        write_frame(
            &mut peer,
            &control_frame(
                FrameType::HelloAck,
                HELLO_CORR,
                json!({"negotiated_ver":PROTOCOL_VERSION,"subc_ops":[],"subc_capabilities":[]}),
            ),
        )
        .await
        .unwrap();
        write_frame(&mut peer, &view_reader_bind(10)).await.unwrap();
        // The bind's catalog read asks its question before the bind is answered.
        let question = loop {
            let frame = next(&mut peer).await;
            let body: Value = serde_json::from_slice(&frame.body).unwrap_or_default();
            if (frame.header.ty, frame.header.channel) == (FrameType::Request, 0)
                && body["op"] == "test.question"
            {
                break frame;
            }
        };
        // A later request arrives ahead of the answer, as a health probe or
        // another agent's bind does on a busy connection.
        write_frame(
            &mut peer,
            &control_frame(FrameType::Request, 11, json!({"op":"health.check"})),
        )
        .await
        .unwrap();
        write_frame(
            &mut peer,
            &control_frame(
                FrameType::Response,
                question.header.corr,
                json!({"op":"test.question", "answered":true}),
            ),
        )
        .await
        .unwrap();
        // The bind is answered first, then the request that arrived after it.
        let mut order = Vec::new();
        while order.len() < 2 {
            let frame = next(&mut peer).await;
            if frame.header.channel == 0 && matches!(frame.header.corr, 10 | 11) {
                assert_eq!(
                    frame.header.ty,
                    FrameType::Response,
                    "{}",
                    String::from_utf8_lossy(&frame.body)
                );
                order.push(frame.header.corr);
            }
        }
        assert_eq!(order, [10, 11]);
        // Closing the connection ends the module's loop.
    };
    let (ended, ()) = tokio::join!(run_connection(&mut reader, writer, &config, planes), daemon);
    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(
        *answers.lock().unwrap(),
        [Some(ControlAnswer::Response(
            json!({"op":"test.question", "answered":true})
        ))],
        "the bind's catalog read never received the daemon's answer"
    );
}

#[tokio::test]
async fn an_answer_nobody_awaits_waits_its_turn_and_is_dropped() {
    let planes = crate::tests::management_bound_planes(1, 1);
    let config = ModuleConfig {
        connection_file_path: PathBuf::new(),
        module_id: "cerebellum".into(),
        health: HealthConfig::DEFAULT,
        agent_cursor: false,
        browser: crate::browser_choice::BrowserSettings::default(),
    };
    let (module_side, mut peer) = tokio::io::duplex(1 << 20);
    let (mut reader, writer) = tokio::io::split(module_side);
    let daemon = async move {
        assert_eq!(next(&mut peer).await.header.ty, FrameType::Hello);
        write_frame(
            &mut peer,
            &control_frame(
                FrameType::HelloAck,
                HELLO_CORR,
                json!({"negotiated_ver":PROTOCOL_VERSION,"subc_ops":[],"subc_capabilities":[]}),
            ),
        )
        .await
        .unwrap();
        // A stray answer between two requests is neither answered nor allowed to
        // disturb the order of the requests around it.
        for frame in [
            control_frame(FrameType::Request, 20, json!({"op":"health.check"})),
            control_frame(FrameType::Response, 1 << 48, json!({"op":"claim.mint"})),
            control_frame(FrameType::Request, 21, json!({"op":"health.check"})),
        ] {
            write_frame(&mut peer, &frame).await.unwrap();
        }
        let mut order = Vec::new();
        while order.len() < 2 {
            let frame = next(&mut peer).await;
            if frame.header.channel == 0 {
                assert_eq!(frame.header.ty, FrameType::Response);
                order.push(frame.header.corr);
            }
        }
        assert_eq!(order, [20, 21]);
    };
    let (ended, ()) = tokio::join!(run_connection(&mut reader, writer, &config, planes), daemon);
    assert!(ended.is_ok(), "{ended:?}");
}

fn broker_probe_connection() -> (Planes, mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
    let planes = crate::tests::management_bound_planes(1, 1);
    let (writer, sent) = mpsc::channel(1);
    assert!(planes.scopes.control.connect(&writer));
    (planes, writer, sent)
}

fn broker_stamp() -> ScopeStamp {
    ScopeStamp::new(
        subc_protocol::Principal::Reserved {
            module_id: "prefrontal".into(),
        },
        "head",
        7,
        ScopeKind::Head,
    )
    .with_owner_authorized(true)
}

async fn next_probe(sent: &mut mpsc::Receiver<Frame>) -> u64 {
    let frame = tokio::time::timeout(HANG_GUARD, sent.recv())
        .await
        .expect("the module sent a probe")
        .expect("writer open");
    assert_eq!(
        (frame.header.channel, frame.header.ty),
        (0, FrameType::Request)
    );
    let body: Value = serde_json::from_slice(&frame.body).unwrap();
    assert_eq!(body["op"], "scope.describe");
    assert_eq!(body["ref"], "head");
    frame.header.corr
}

async fn report_restart(
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    sent: &mut mpsc::Receiver<Frame>,
) {
    let corr = next_probe(sent).await;
    let restart = control_frame(
        FrameType::Response,
        corr,
        json!({"op":"scope.describe", "status":"not_live", "daemon_incarnation":"fixture",
            "owner_synced":false, "owner_configured":true}),
    );
    handle_frame(restart, writer, planes).await.unwrap();
}

async fn broker_probe_rejects_malformed_response(body: &[u8]) {
    let (planes, writer, mut sent) = broker_probe_connection();
    let key = ScopeKey::from_stamp(&broker_stamp());
    let reply = async {
        report_restart(&planes, &writer, &mut sent).await;
        let corr = next_probe(&mut sent).await;
        let at = Instant::now();
        let response = raw_control_frame(FrameType::Response, corr, body.to_vec());
        handle_frame(response, &writer, &planes).await.unwrap();
        at
    };
    let (result, at) = tokio::join!(planes.scopes.describe_broker_scope(&key, None), reply);
    assert_eq!(result, Err(BrokerScopeFailure::NotVerified));
    assert_eq!(
        at.elapsed(),
        Duration::ZERO,
        "malformed reply did not settle the probe"
    );
    assert!(
        sent.try_recv().is_err(),
        "sent another probe after a malformed reply"
    );
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

#[tokio::test(start_paused = true)]
async fn broker_probe_rejects_invalid_json_at_its_correlation() {
    broker_probe_rejects_malformed_response(b"{").await;
}

#[tokio::test(start_paused = true)]
async fn broker_probe_rejects_response_missing_its_operation() {
    broker_probe_rejects_malformed_response(br#"{"status":"live"}"#).await;
}

#[tokio::test(start_paused = true)]
async fn broker_probe_rejects_response_with_wrong_operation() {
    broker_probe_rejects_malformed_response(br#"{"op":"claim.mint"}"#).await;
}

#[tokio::test(start_paused = true)]
async fn broker_probe_stops_when_its_writer_is_gone_before_retry() {
    let (planes, writer, mut sent) = broker_probe_connection();
    let key = ScopeKey::from_stamp(&broker_stamp());
    // Drop the only strong writer outside the lookup. The next probe may not
    // count failure to upgrade the weak writer as another unanswered request.
    let close = async {
        report_restart(&planes, &writer, &mut sent).await;
        drop(writer);
    };
    let start = Instant::now();
    let (result, ()) = tokio::join!(planes.scopes.describe_broker_scope(&key, None), close);
    assert_eq!(result, Err(BrokerScopeFailure::NotVerified));
    assert_eq!(start.elapsed(), Duration::from_millis(100));
    assert!(sent.recv().await.is_none());
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

#[tokio::test(start_paused = true)]
async fn broker_probe_stops_when_its_send_is_refused() {
    let (planes, writer, mut sent) = broker_probe_connection();
    let key = ScopeKey::from_stamp(&broker_stamp());
    let close = async {
        report_restart(&planes, &writer, &mut sent).await;
        sent.close();
    };
    let start = Instant::now();
    let (result, ()) = tokio::join!(planes.scopes.describe_broker_scope(&key, None), close);
    assert_eq!(result, Err(BrokerScopeFailure::NotVerified));
    assert_eq!(start.elapsed(), Duration::from_millis(100));
    assert!(sent.recv().await.is_none());
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

#[tokio::test(start_paused = true)]
async fn broker_probe_stops_when_its_writer_closes_while_waiting() {
    let (planes, writer, mut sent) = broker_probe_connection();
    let key = ScopeKey::from_stamp(&broker_stamp());
    let close = async {
        report_restart(&planes, &writer, &mut sent).await;
        next_probe(&mut sent).await;
        tokio::time::sleep(Duration::from_millis(25)).await;
        sent.close();
        Instant::now()
    };
    let (result, closed_at) = tokio::join!(planes.scopes.describe_broker_scope(&key, None), close);
    assert_eq!(result, Err(BrokerScopeFailure::NotVerified));
    assert_eq!(
        closed_at.elapsed(),
        Duration::ZERO,
        "waited after the channel closed"
    );
    assert!(sent.recv().await.is_none());
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

#[tokio::test(start_paused = true)]
async fn broker_probe_does_not_retry_a_blocked_send() {
    let (planes, writer, mut sent) = broker_probe_connection();
    let key = ScopeKey::from_stamp(&broker_stamp());
    let fill = async {
        report_restart(&planes, &writer, &mut sent).await;
        let unrelated = control_frame(FrameType::Request, 1, json!({"op":"test.filler"}));
        writer.try_send(unrelated).unwrap();
    };
    let start = Instant::now();
    let (result, ()) = tokio::join!(planes.scopes.describe_broker_scope(&key, None), fill);
    assert_eq!(result, Err(BrokerScopeFailure::NotVerified));
    assert_eq!(
        start.elapsed(),
        Duration::from_millis(100) + SCOPE_DESCRIBE_TIMEOUT
    );
    assert_eq!(
        sent.try_recv().unwrap().header.corr,
        1,
        "queue never drained"
    );
    assert!(sent.try_recv().is_err());
    assert_eq!(planes.scopes.control.outstanding(), 0);
}

#[tokio::test(start_paused = true)]
async fn broker_probe_can_recover_after_valid_unavailable_and_sent_silence() {
    let (planes, writer, mut sent) = broker_probe_connection();
    let stamp = broker_stamp();
    let key = ScopeKey::from_stamp(&stamp);
    let start = Instant::now();
    let reply = async {
        report_restart(&planes, &writer, &mut sent).await;
        let corr = next_probe(&mut sent).await;
        assert_eq!(start.elapsed(), Duration::from_millis(100));
        let unavailable = control_frame(
            FrameType::Error,
            corr,
            json!({"code":"unavailable", "message":"try again"}),
        );
        handle_frame(unavailable, &writer, &planes).await.unwrap();

        let silent = next_probe(&mut sent).await;
        let live = json!({"op":"scope.describe", "status":"live", "scope_epoch":7,
            "owner_synced":true, "owner_configured":true, "daemon_incarnation":"fixture",
            "scope":stamp});
        assert_eq!(start.elapsed(), Duration::from_millis(300));
        let stray = control_frame(FrameType::Response, silent + 1_000, live.clone());
        handle_frame(stray, &writer, &planes).await.unwrap();

        let retry = next_probe(&mut sent).await;
        assert_ne!(retry, silent);
        assert_eq!(
            start.elapsed(),
            Duration::from_millis(700) + SCOPE_DESCRIBE_TIMEOUT
        );
        let late = control_frame(FrameType::Response, silent, live.clone());
        handle_frame(late, &writer, &planes).await.unwrap();
        // Distinguish the matching live response from the late live response
        // by the time the lookup actually settles.
        tokio::time::sleep(Duration::from_millis(25)).await;
        let at = Instant::now();
        handle_frame(
            control_frame(FrameType::Response, retry, live),
            &writer,
            &planes,
        )
        .await
        .unwrap();
        at
    };
    let describe = async {
        let result = planes.scopes.describe_broker_scope(&key, None).await;
        (result, Instant::now())
    };
    let ((result, settled_at), replied_at) = tokio::join!(describe, reply);
    assert_eq!(result, Ok(stamp));
    assert_eq!(settled_at, replied_at);
    assert!(sent.try_recv().is_err());
    assert_eq!(planes.scopes.control.outstanding(), 0);
}
