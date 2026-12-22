use subc_control::PERMISSION_SETUP_MACOS_ROWS;
use subc_protocol::FrameType;

use super::*;

const SHOW: &str = "permission.setup_show";
const WITHDRAW: &str = "permission.setup_withdraw";

/// One line, counted from 1, of the sample subc-control 0.52.7 publishes.
fn published(line: usize) -> &'static str {
    include_str!("../../../tests/vectors/permission-setup-v1/permission_setup.jsonl")
        .lines()
        .nth(line - 1)
        .unwrap()
}

fn ack(ops: &[&str]) -> ModuleHelloAckBody {
    ModuleHelloAckBody {
        negotiated_ver: subc_protocol::PROTOCOL_VERSION,
        subc_ops: ops.iter().map(|op| (*op).into()).collect(),
        subc_capabilities: Vec::new(),
        storage: None,
        machine_id: None,
        resume_token: None,
    }
}

struct Connection {
    signals: Arc<Signals>,
    writer: mpsc::Sender<Frame>,
    wire: mpsc::Receiver<Frame>,
}

/// Signals connected as on a Mac, whatever computer runs the test.
fn connected(ops: &[&str]) -> Connection {
    let (writer, wire) = mpsc::channel(8);
    let signals = Arc::new(Signals::default());
    signals.connect_on(true, &writer, &ack(ops));
    Connection {
        signals,
        writer,
        wire,
    }
}

impl Connection {
    fn backend(&self) -> Arc<dyn Backend> {
        Arc::clone(self.signals.backend.get().expect("the daemon shows guides"))
    }

    fn observe(&self, event: Observation) {
        self.signals
            .observe(&head(), Feature::ComputerUse, || Some(event));
    }

    async fn sent(&mut self) -> Frame {
        let frame = tokio::time::timeout(crate::test_support::HANG_GUARD, self.wire.recv())
            .await
            .expect("a guide request")
            .unwrap();
        assert_eq!(
            (frame.header.ty, frame.header.channel, frame.header.epoch),
            (FrameType::Request, 0, 0)
        );
        // Only then can no other requester take the answer for its own.
        assert!(crate::scope_watch::CorrelationRange::PermissionSetup.contains(frame.header.corr));
        frame
    }

    fn answer(&self, request: &Frame, ty: FrameType, body: &str) {
        assert!(self.signals.deliver(&answer(request, ty, body)));
    }

    /// Wait until the job for computer use has handled every event.
    async fn settled(&self) {
        tokio::time::timeout(crate::test_support::HANG_GUARD, async {
            while self.signals.slots[Feature::ComputerUse as usize]
                .lock()
                .unwrap()
                .running
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the setup job ends");
    }

    fn assert_nothing_sent(&mut self) {
        assert!(matches!(
            self.wire.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    }
}

fn answer(request: &Frame, ty: FrameType, body: &str) -> Frame {
    Frame::build(
        ty,
        crate::control_flags(),
        0,
        0,
        request.header.corr,
        body.as_bytes().to_vec(),
    )
    .unwrap()
}

fn text(frame: &Frame) -> &str {
    std::str::from_utf8(&frame.body).unwrap()
}

fn show_body(permissions: &str) -> String {
    format!(r#"{{"op":"{SHOW}","feature":"computer-use","permissions":[{permissions}]}}"#)
}

async fn show(backend: Arc<dyn Backend>) -> Result<(RequestId, u64), Error> {
    backend
        .setup_show(
            Feature::ComputerUse,
            vec![Permission::Accessibility, Permission::ScreenRecording],
        )
        .await
}

#[test]
fn features_and_permissions_are_exactly_the_published_table() {
    let ours: Vec<_> = Feature::ALL
        .into_iter()
        .flat_map(|f| f.permissions().iter().map(move |p| (f.name(), p.name())))
        .collect();
    let published: Vec<_> = PERMISSION_SETUP_MACOS_ROWS
        .iter()
        .map(|row| (row.feature.as_str(), row.permission.as_str()))
        .collect();
    assert_eq!(ours, published);
}

#[tokio::test]
async fn permission_setup_requests_and_replies_match_the_published_bytes() {
    let mut daemon = connected(&[SHOW, WITHDRAW]);
    let call = tokio::spawn(show(daemon.backend()));
    let request = daemon.sent().await;
    assert_eq!(text(&request), published(1));
    daemon.answer(&request, FrameType::Response, published(2));
    let (id, remaining_ms) = call.await.unwrap().unwrap();
    assert_eq!((id.0.as_str(), remaining_ms), ("r1", 300_000));

    let backend = daemon.backend();
    let call = tokio::spawn(async move { backend.setup_withdraw(id).await });
    let request = daemon.sent().await;
    assert_eq!(text(&request), published(3));
    daemon.answer(&request, FrameType::Response, published(4));
    assert_eq!(call.await.unwrap(), Ok(()));
}

#[tokio::test]
async fn permission_setup_sends_nothing_unless_a_macos_daemon_advertises_it() {
    // Without a backend the action returns before it looks at its own reply.
    let unused = |signals: &Arc<Signals>| {
        assert!(signals.backend.get().is_none());
        signals.observe(&head(), Feature::ComputerUse, || {
            panic!("no guide can be shown, so the reply must not be examined")
        });
    };
    let mut older = connected(&[WITHDRAW, "claim.mint"]);
    unused(&older.signals);
    older.assert_nothing_sent();

    let (writer, _wire) = mpsc::channel(1);
    let elsewhere = Arc::new(Signals::default());
    elsewhere.connect_on(false, &writer, &ack(&[SHOW, WITHDRAW]));
    unused(&elsewhere);

    let here = Signals::default();
    here.connect(&writer, &ack(&[SHOW, WITHDRAW]));
    assert_eq!(here.backend.get().is_some(), cfg!(target_os = "macos"));

    // Each operation needs its own advertisement.
    let mut show_only = connected(&[SHOW]);
    let withdrawn = show_only
        .backend()
        .setup_withdraw(RequestId("r1".into()))
        .await;
    assert_eq!(withdrawn, Err(Error::Unsupported));
    show_only.assert_nothing_sent();
}

#[tokio::test]
async fn permission_setup_refusals_keep_only_the_code() {
    let mut daemon = connected(&[SHOW]);
    for (body, expected) in [
        (
            r#"{"code":"desktop_unavailable","message":"/private/path","detail":{"app":"x"}}"#,
            Error::Refused {
                code: "desktop_unavailable".into(),
            },
        ),
        (
            r#"{"code":"Not a code","message":"/private/path"}"#,
            Error::Protocol,
        ),
        ("not json", Error::Protocol),
    ] {
        let call = tokio::spawn(show(daemon.backend()));
        let request = daemon.sent().await;
        daemon.answer(&request, FrameType::Error, body);
        assert_eq!(call.await.unwrap(), Err(expected));
    }
}

#[tokio::test]
async fn permission_setup_refuses_replies_the_published_types_refuse() {
    let mut daemon = connected(&[SHOW]);
    for body in [
        published(4),
        r#"{"op":"permission.setup_show","request_id":"r1","remaining_ms":1,"more":1}"#,
        r#"{"op":"permission.setup_show","request_id":"r1","request_id":"r2","remaining_ms":1}"#,
    ] {
        let call = tokio::spawn(show(daemon.backend()));
        let request = daemon.sent().await;
        daemon.answer(&request, FrameType::Response, body);
        assert_eq!(call.await.unwrap(), Err(Error::Protocol), "{body}");
    }
}

#[tokio::test(start_paused = true)]
async fn permission_setup_unanswered_request_is_outcome_unknown_and_not_repeated() {
    let mut daemon = connected(&[SHOW, WITHDRAW]);
    let call = tokio::spawn(show(daemon.backend()));
    let request = daemon.sent().await;
    assert_eq!(call.await.unwrap(), Err(Error::OutcomeUnknown));
    daemon.assert_nothing_sent();
    let late = answer(&request, FrameType::Response, published(2));
    assert!(!daemon.signals.deliver(&late), "nobody waits for it now");
}

#[tokio::test]
async fn permission_setup_never_moves_to_another_connection() {
    let mut daemon = connected(&[SHOW, WITHDRAW]);
    let (writer, mut second) = mpsc::channel(1);
    daemon
        .signals
        .connect_on(true, &writer, &ack(&[SHOW, WITHDRAW]));
    let call = tokio::spawn(show(daemon.backend()));
    let request = daemon.sent().await;
    daemon.answer(&request, FrameType::Response, published(2));
    call.await.unwrap().unwrap();

    // The backend itself doesn't keep the first connection's writer alive.
    let Connection {
        signals,
        writer: first,
        wire,
    } = daemon;
    drop((first, wire));
    let backend = Arc::clone(signals.backend.get().unwrap());
    assert_eq!(show(backend).await, Err(Error::NotSent));
    assert!(matches!(
        second.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn permission_setup_keeps_one_guide_until_every_listed_permission_works() {
    use Observation::{Missing, Succeeded};
    use Permission::{Accessibility, ScreenRecording};

    let mut daemon = connected(&[SHOW, WITHDRAW]);
    let shown =
        |id: &str| format!(r#"{{"op":"{SHOW}","request_id":"{id}","remaining_ms":300000}}"#);

    // The daemon answers an identical request with the guide it already shows,
    // so a repeated failure must send identical permissions.
    daemon.observe(Missing(Accessibility));
    daemon.observe(Missing(Accessibility));
    for _ in 0..2 {
        let request = daemon.sent().await;
        assert_eq!(text(&request), show_body(r#""accessibility""#));
        daemon.answer(&request, FrameType::Response, &shown("first"));
    }

    // A second missing permission joins the guide instead of replacing it, and
    // from then on either failure names both.
    for permission in [ScreenRecording, Accessibility] {
        daemon.observe(Missing(permission));
        let request = daemon.sent().await;
        assert_eq!(
            text(&request),
            show_body(r#""accessibility","screen-recording""#)
        );
        daemon.answer(&request, FrameType::Response, &shown("second"));
    }

    daemon.observe(Succeeded(vec![Accessibility]));
    daemon.settled().await;
    daemon.assert_nothing_sent();
    daemon.observe(Succeeded(vec![Accessibility, ScreenRecording]));
    let request = daemon.sent().await;
    assert_eq!(
        text(&request),
        format!(r#"{{"op":"{WITHDRAW}","request_id":"second"}}"#)
    );
    daemon.answer(&request, FrameType::Response, published(4));
    daemon.settled().await;

    // The guide is gone, so another success has nothing to withdraw.
    daemon.observe(Succeeded(vec![Accessibility, ScreenRecording]));
    daemon.settled().await;
    daemon.assert_nothing_sent();
}

#[tokio::test]
async fn permission_setup_answers_arrive_through_the_module_connection() {
    let planes = crate::Planes::new(Arc::new(crate::HealthState::default()));
    let (writer, mut wire) = mpsc::channel(1);
    planes
        .permission_setup
        .connect_on(true, &writer, &ack(&[SHOW]));
    let backend = Arc::clone(planes.permission_setup.backend.get().unwrap());
    let call = tokio::spawn(show(backend));
    let request = tokio::time::timeout(crate::test_support::HANG_GUARD, wire.recv())
        .await
        .unwrap()
        .unwrap();
    // The settings session claims every answer in its own id range first.
    let settings = crate::settings::Session::new(request.header.ver);
    let reply = answer(&request, FrameType::Response, published(2));
    assert!(!settings.take(&reply));
    assert!(crate::deliver_control_reply(&reply, &planes));
    assert_eq!(call.await.unwrap().unwrap().0, RequestId("r1".into()));
}

/// The whole path of a refused action. The daemon never answers, and the
/// caller's reply is the same as with no daemon support at all.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn permission_setup_silent_daemon_leaves_the_computer_reply_unchanged() {
    let baseline = computer_refusal(head(), Arc::new(Signals::default())).await;
    let mut older = connected(&[]);
    let reply = computer_refusal(head(), Arc::clone(&older.signals)).await;
    assert_eq!(
        (reply.header, reply.body),
        (baseline.header, baseline.body.clone())
    );
    older.assert_nothing_sent();

    let mut daemon = connected(&[SHOW, WITHDRAW]);
    let reply = computer_refusal(head(), Arc::clone(&daemon.signals)).await;
    assert_eq!((reply.header, reply.body), (baseline.header, baseline.body));
    // The application the action named is not in the request.
    let request = daemon.sent().await;
    assert_eq!(text(&request), show_body(r#""accessibility""#));
    daemon.assert_nothing_sent();
}

#[test]
fn permission_status_samples_decode_as_the_published_types() {
    use subc_control::{PermissionStatusReply, PermissionStatusRequest};

    for request in [
        include_str!("../../../tests/vectors/permission-status-v1/desktop-all-eight-request.json"),
        include_str!("../../../tests/vectors/permission-status-v1/desktop-granted-request.json"),
    ] {
        serde_json::from_str::<PermissionStatusRequest>(request).unwrap();
    }
    for reply in [
        include_str!("../../../tests/vectors/permission-status-v1/desktop-all-eight-response.json"),
        include_str!("../../../tests/vectors/permission-status-v1/desktop-granted-response.json"),
    ] {
        serde_json::from_str::<PermissionStatusReply>(reply).unwrap();
    }
}
