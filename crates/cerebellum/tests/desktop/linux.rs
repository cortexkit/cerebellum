use cerebellum::computer_capability::linux::{plane, LinuxDriver};
use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::platform::linux::input::{keyboard, Seat};
use cerebellum_computer::platform::linux::{self as semantic, picture, pointer, Source};
use cerebellum_computer::platform::ImmutableReleaseInputs as ComputerReleaseInputs;
use cerebellum_computer::platform::{
    DispatchResult, DriverError, FrontingRestoreHost, InputObserverLiveness,
    PermissionLivenessReport, PermissionProbeResult, PermissionService, ProcessGrant,
    SyntheticDispatchRequest,
};
use cerebellum_computer::platform::{PermissionLiveness, PlatformDriver, SyntheticAction};
use cerebellum_desktop::computer_capability::*;
use cerebellum_desktop::for_tests::fronting::FrontingLockFixture;
pub(super) use cerebellum_desktop::for_tests::linux::*;
use cerebellum_desktop::for_tests::quarantine::{QuarantineFixture, WorkerFixture};
use cerebellum_desktop::for_tests::serialize::{entered_positions, queued_positions};
use cerebellum_desktop::for_tests::{self, root::*};
use cerebellum_linux::desktop_entry::{self, DesktopName, LaunchRefusal};
use cerebellum_linux::identity::{
    IdentityReader, PidNamespace, Refusal as IdentityRefusal, VerifiedApp,
};
use cerebellum_linux::session::{self, AccessibilityBus, DesktopSession, Environment, SessionKind};
use cerebellum_linux::{atspi, x11, DesktopExit};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

#[path = "linux_launch_tests.rs"]
mod launch_tests;
#[path = "linux_semantic_tests.rs"]
mod semantic_tests;

mod tests {
    use super::*;
    use cerebellum_computer::platform::vocabulary::validate_capability_result;
    use cerebellum_core::journal::{ComputerOrderRecord, ComputerOrdering};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use subc_protocol::{Frame, FrameType};

    pub(super) fn bind_fixture(planes: &cerebellum::Planes) {
        planes.routes.insert_for_test(7, 1, cerebellum::AcceptedBindFacts::from_bind(
            &subc_protocol::BindIdentity::new("test", "session".to_string()),
            cerebellum::session_caller_principal_for_test(),
            Some(&json!({"agentProjectId":"test-project", "sessionKind":"primary", "effectiveCapabilityScope":["*"]})),
            Some(&["elicitation".to_string()]),
            &subc_protocol::RouteTarget::ToolProvider { module_id: "cerebellum".into() },
        ));
    }

    pub(super) fn request(corr: u64, name: &str, arguments: Value) -> Frame {
        Frame::build(
            FrameType::Request,
            subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, true),
            7,
            1,
            corr,
            serde_json::to_vec(&json!({"name":name, "arguments":arguments})).unwrap(),
        )
        .unwrap()
    }

    fn planes_with(session: LinuxSession) -> cerebellum::Planes {
        planes_with_driver(session, |_| {
            panic!("early refusal reached the dispatch driver")
        })
    }

    fn planes_with_driver(
        session: LinuxSession,
        driver: impl Fn(&Arc<LinuxSession>) -> LinuxDriver + Send + Sync + 'static,
    ) -> cerebellum::Planes {
        let mut planes = cerebellum::for_tests::desktop_planes(Arc::default(), None);
        planes.computer_admitted = linux_admissions(&session).clone();
        let session = Arc::new(session);
        let refusing_plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
            ResultSchemaEnforcement::Withhold,
            {
                let session = session.clone();
                move || driver(&session)
            },
        );
        planes.computer = Ok(Arc::new(with_scripted_linux_session(
            refusing_plane,
            session,
        )));
        bind_fixture(&planes);
        planes
    }

    async fn assert_xorg_proof_order(ready_at_first_check: bool, proof_succeeds: bool) {
        use std::os::unix::fs::DirBuilderExt;
        use std::task::Poll;

        tokio::task_local! { static REQUEST: u64; }

        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = Scratch(std::path::PathBuf::from(format!(
            "/tmp/ck-x11-arrival-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory.0)
            .unwrap();
        let _listener = std::os::unix::net::UnixListener::bind(directory.0.join("X1")).unwrap();
        let server = x11::ProvenX11Server::for_fixture_at(&directory.0, ":1", None).unwrap();
        let ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let attempts = Arc::new(AtomicUsize::new(0));
        let (release, gate) = tokio::sync::watch::channel(false);
        let mut session = linux_session(
            false,
            Arc::new(BTreeSet::from(["computer.open_app".into()])),
        );
        pretend_session_reads(
            &mut session,
            Box::new(|| {
                let reading = read_with(
                    SessionKind::X11,
                    "fixture",
                    "",
                    PermissionLivenessReport::default(),
                );
                Box::pin(std::future::ready(Ok(without_accessibility(reading))))
            }),
        );
        pretend_window_authority(
            &mut session,
            X11ProofForTest {
                cached: Box::new({
                    let (ready, server) = (ready.clone(), server.clone());
                    let readings = AtomicUsize::new(0);
                    move || {
                        // Each of the two calls reads the proof once at its first
                        // check, before either of them checks in its turn.
                        let first_check = readings.fetch_add(1, Ordering::Relaxed) < 2;
                        (first_check && ready_at_first_check || ready.load(Ordering::Acquire))
                            .then(|| server.clone())
                    }
                }),
                finish: Box::new({
                    let (ready, attempts) = (ready.clone(), attempts.clone());
                    move || {
                        attempts.fetch_add(1, Ordering::Relaxed);
                        let (mut gate, ready, server) =
                            (gate.clone(), ready.clone(), server.clone());
                        Box::pin(async move {
                            gate.wait_for(|open| *open).await.unwrap();
                            if proof_succeeds {
                                ready.store(true, Ordering::Release);
                                Ok(server)
                            } else {
                                Err(session::NoSupportedSession)
                            }
                        })
                    }
                }),
            },
        );

        let dispatches = Arc::new(std::sync::Mutex::new(Vec::new()));
        let planes = planes_with_driver(session, {
            let dispatches = dispatches.clone();
            move |session| {
                dispatches.lock().unwrap().push(REQUEST.get());
                scripted_linux_driver(session)
            }
        });
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let first = request(42, "computer.open_app", json!({"target":"fixture"}));
        let second = request(43, "computer.open_app", json!({"target":"fixture"}));
        let _first_cancel = cerebellum::for_tests::linux::register_request(&planes, (7, 1, 42));
        let _second_cancel = cerebellum::for_tests::linux::register_request(&planes, (7, 1, 43));
        let a = cerebellum::for_tests::linux::arrive(&first, &planes);
        let b = cerebellum::for_tests::linux::arrive(&second, &planes);
        assert!(
            a.is_some() && b.is_some(),
            "both eligible arrivals take a ticket"
        );
        assert_eq!(
            attempts.load(Ordering::Relaxed),
            0,
            "arrival never starts the proof"
        );
        let mut first = Box::pin(REQUEST.scope(
            42,
            serialized_call(
                a,
                cerebellum::for_tests::linux::handle_route_request(first, &tx, &planes),
            ),
        ));
        let mut second = Box::pin(REQUEST.scope(
            43,
            serialized_call(
                b,
                cerebellum::for_tests::linux::handle_route_request(second, &tx, &planes),
            ),
        ));

        let later = std::future::poll_fn(|cx| Poll::Ready(second.as_mut().poll(cx))).await;
        assert!(
            later.is_pending(),
            "later request resolved before its turn: {:?}",
            rx.try_recv()
                .map(|frame| String::from_utf8_lossy(&frame.body).into_owned())
        );
        assert_eq!(
            attempts.load(Ordering::Relaxed),
            0,
            "the second call's first check cannot start the proof before the first call"
        );
        let earlier = std::future::poll_fn(|cx| Poll::Ready(first.as_mut().poll(cx))).await;
        assert!(earlier.is_pending());
        assert_eq!(attempts.load(Ordering::Relaxed), 1);
        assert!(
            rx.try_recv().is_err(),
            "no call has completed while proof is parked"
        );

        release.send(true).unwrap();
        let (first, second) =
            tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, async {
                tokio::join!(first, second)
            })
            .await
            .unwrap();
        first.unwrap();
        second.unwrap();
        let mut replies = Vec::new();
        for _ in 0..2 {
            let response = rx.try_recv().unwrap();
            replies.push(response.header.corr);
            let reply: Value = serde_json::from_slice(&response.body).unwrap();
            // After a successful Xorg proof the fixture reaches the launch
            // path, where this build refuses because it cannot identify the app.
            assert_eq!(
                reply["reason"],
                if proof_succeeds {
                    "route_not_reviewed"
                } else {
                    "no_supported_session"
                },
                "{reply}"
            );
        }
        if proof_succeeds {
            assert_eq!(*dispatches.lock().unwrap(), [42, 43]);
            replies.sort_unstable();
        } else {
            assert!(dispatches.lock().unwrap().is_empty());
        }
        assert_eq!(replies, [42, 43]);
        assert_eq!(
            attempts.load(Ordering::Relaxed),
            if proof_succeeds { 1 } else { 2 }
        );
    }

    #[tokio::test]
    async fn cold_xorg_proof_success_preserves_arrival_order() {
        assert_xorg_proof_order(false, true).await;
    }

    #[tokio::test]
    async fn cold_xorg_proof_failure_refuses_in_arrival_order() {
        assert_xorg_proof_order(false, false).await;
    }

    #[tokio::test]
    async fn xorg_proof_that_goes_cold_after_the_first_check_refuses_in_order() {
        assert_xorg_proof_order(true, false).await;
    }

    #[tokio::test]
    async fn arrival_and_serve_apply_linux_refusal_order_before_permissions() {
        for (admitted, kind, capability, missing, reason) in [
            (
                true,
                SessionKind::Wayland,
                "type",
                true,
                "no_supported_session",
            ),
            (
                false,
                SessionKind::Wayland,
                "type",
                false,
                "route_not_reviewed",
            ),
            (
                true,
                SessionKind::Wayland,
                "type",
                false,
                "wayland_seat_input_unverifiable",
            ),
            (
                false,
                SessionKind::X11,
                "press_point",
                true,
                "no_supported_session",
            ),
            (
                false,
                SessionKind::X11,
                "press_point",
                false,
                "point_hit_test_unsupported",
            ),
            (true, SessionKind::X11, "type", false, "permission_missing"),
        ] {
            let name = format!("computer.{capability}");
            let names = if admitted {
                BTreeSet::from([name.clone()])
            } else {
                BTreeSet::new()
            };
            let mut session = linux_session(true, Arc::new(names));
            let queries = Arc::new(AtomicUsize::new(0));
            let probe_count = Arc::clone(&queries);
            pretend_session_reads(
                &mut session,
                Box::new(move || {
                    probe_count.fetch_add(1, Ordering::Relaxed);
                    Box::pin(std::future::ready(if missing {
                        Err(session::NoSupportedSession)
                    } else {
                        Ok(read_with(
                            kind,
                            "fixture",
                            "bus",
                            PermissionLivenessReport::default(),
                        ))
                    }))
                }),
            );
            let planes = planes_with(session);
            let (tx, mut rx) = tokio::sync::mpsc::channel(8);
            let arguments = if capability == "type" {
                json!({"target":"fixture","text":"x"})
            } else {
                json!({"image_id":"previous-image","x":1,"y":1})
            };
            cerebellum::for_tests::handle_frame(request(42, &name, arguments), &tx, &planes)
                .await
                .unwrap();
            let response =
                tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
            let reply: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(response.header.ty, FrameType::Response, "{reply}");
            if reason == "permission_missing" {
                assert_eq!(reply["outcome"], reason);
                assert!(reply["remedy"]
                    .as_str()
                    .unwrap()
                    .contains("Linux desktop session"));
            } else {
                assert_eq!(reply["reason"], reason, "{reply}");
            }
            validate_capability_result(&name, &reply).unwrap();
            assert_eq!(
                queries.load(Ordering::Relaxed),
                2,
                "the first check and the unqueued one, without constructing a dispatch driver"
            );
        }
    }

    #[tokio::test]
    async fn a_session_read_that_never_answers_is_tried_twice_and_holds_up_no_other_tool() {
        let mut session = linux_session(true, Arc::new(BTreeSet::from(["computer.type".into()])));
        let queries = Arc::new(AtomicUsize::new(0));
        let probe_count = Arc::clone(&queries);
        pretend_session_reads(
            &mut session,
            Box::new(move || {
                probe_count.fetch_add(1, Ordering::Relaxed);
                Box::pin(std::future::pending())
            }),
        );
        let planes = planes_with(session);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let next_frame = async {
            cerebellum::for_tests::handle_frame(
                request(42, "computer.type", json!({"target":"fixture","text":"x"})),
                &tx,
                &planes,
            )
            .await
            .unwrap();
            cerebellum::for_tests::handle_frame(
                request(43, "browser_use", json!({"action":"status"})),
                &tx,
                &planes,
            )
            .await
            .unwrap();
            let other = rx.recv().await.unwrap();
            assert_eq!(
                other.header.corr, 43,
                "browser route need not wait for serve's session timeout"
            );
        };
        tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, next_frame)
            .await
            .unwrap();
        let refusal =
            tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, rx.recv())
                .await
                .unwrap()
                .unwrap();
        let reply: Value = serde_json::from_slice(&refusal.body).unwrap();
        assert_eq!(refusal.header.corr, 42);
        // A session read that never answers is a timed-out backend, not proof
        // that the desktop session is unsupported.
        assert_eq!(reply["reason"], "backend_unavailable");
        assert_eq!(queries.load(Ordering::Relaxed), 2);
    }

    /// How long a slow but healthy desktop takes to answer one session read.
    /// Two such reads fit in the limit of a check, three do not.
    const SLOW_READ: Duration = Duration::from_millis(100);

    fn admitting(capabilities: &[&str]) -> Arc<BTreeSet<String>> {
        Arc::new(capabilities.iter().map(|id| id.to_string()).collect())
    }

    /// A readable Wayland session: `computer.open_app` passes its check and
    /// `computer.type` is refused.
    fn wayland_session() -> SessionReading {
        without_accessibility(read_with(
            SessionKind::Wayland,
            "fixture",
            "",
            PermissionLivenessReport::default(),
        ))
    }

    fn type_text(corr: u64) -> Frame {
        request(
            corr,
            "computer.type",
            json!({"target":"fixture","text":"x"}),
        )
    }

    fn open_app(corr: u64) -> Frame {
        request(corr, "computer.open_app", json!({"target":"fixture"}))
    }

    /// The same call as `frame`, as call number `index` of one message.
    fn positioned(frame: Frame, index: u32) -> Frame {
        let mut body: Value = serde_json::from_slice(&frame.body).unwrap();
        body["origin"] = json!({
            "carrier": {"kind": "direct"},
            "call_key": format!("call-{index}"),
            "message_position": {"message_id": "message", "index": index},
        });
        Frame::build(
            FrameType::Request,
            subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, true),
            7,
            1,
            frame.header.corr,
            serde_json::to_vec(&body).unwrap(),
        )
        .unwrap()
    }

    fn cancel(corr: u64) -> Frame {
        Frame::build(
            FrameType::Cancel,
            subc_protocol::Flags::new(false, subc_protocol::Priority::Interactive, true),
            7,
            1,
            corr,
            Vec::new(),
        )
        .unwrap()
    }

    /// Hand one frame to the reader. The clock of these tests is paused, so any
    /// wait inside the reader shows as passed time.
    async fn deliver(
        frame: Frame,
        tx: &tokio::sync::mpsc::Sender<Frame>,
        planes: &cerebellum::Planes,
    ) {
        let before = Instant::now();
        cerebellum::for_tests::handle_frame(frame, tx, planes)
            .await
            .unwrap();
        assert_eq!(before.elapsed(), Duration::ZERO, "the frame reader waited");
    }

    async fn next_reply(rx: &mut tokio::sync::mpsc::Receiver<Frame>) -> (u64, Value) {
        let frame =
            tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, rx.recv())
                .await
                .unwrap()
                .unwrap();
        let reply: Value = serde_json::from_slice(&frame.body).unwrap();
        assert_eq!(frame.header.ty, FrameType::Response, "{reply}");
        (frame.header.corr, reply)
    }

    fn serializer(
        planes: &cerebellum::Planes,
    ) -> &cerebellum_desktop::for_tests::serialize::Serializer {
        serializer_for(planes.computer.as_ref().unwrap())
    }

    #[tokio::test(start_paused = true)]
    async fn a_desktop_that_never_answers_delays_no_frame_and_no_stop() {
        let mut session = linux_session(true, admitting(&["computer.type"]));
        let reading = Arc::new(tokio::sync::Notify::new());
        let read_started = Arc::clone(&reading);
        pretend_session_reads(
            &mut session,
            Box::new(move || {
                read_started.notify_one();
                Box::pin(std::future::pending())
            }),
        );
        let mut planes = planes_with(session);
        let running = Arc::new(tokio::sync::Notify::new());
        let park = Arc::clone(&running);
        let first = std::sync::atomic::AtomicBool::new(true);
        cerebellum::for_tests::script_desktop_route(
            &mut planes,
            Arc::new(move || {
                let park = first
                    .swap(false, Ordering::SeqCst)
                    .then(|| Arc::clone(&park));
                Box::pin(async move {
                    if let Some(park) = park {
                        park.notify_one();
                        std::future::pending::<()>().await;
                    }
                })
            }),
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);

        deliver(type_text(41), &tx, &planes).await;
        running.notified().await;
        deliver(type_text(42), &tx, &planes).await;
        reading.notified().await;
        let checking = Instant::now();
        // The desktop is stuck in the check of call 42 from here on.
        deliver(type_text(43), &tx, &planes).await;
        deliver(type_text(44), &tx, &planes).await;
        assert!(
            queued_positions(serializer(&planes), 4),
            "each call takes its position when it arrives"
        );
        let stopped = cerebellum::for_tests::linux::cancellation(&planes, (7, 1, 41)).unwrap();
        assert!(!stopped.is_cancelled());
        deliver(cancel(41), &tx, &planes).await;
        assert!(stopped.is_cancelled(), "the stop waited for the desktop");

        let mut refused = Vec::new();
        while refused.len() < 3 {
            let (corr, reply) = next_reply(&mut rx).await;
            if corr == 41 {
                assert_eq!(reply["outcome"], "cancelled", "{reply}");
                continue;
            }
            assert_eq!(reply["reason"], "backend_unavailable", "{reply}");
            // First checks run one after the other, and each refused call then
            // checks once more. Answers therefore come one limit apart.
            let due = SESSION_READ_LIMIT * (refused.len() as u32 + 2);
            let after = checking.elapsed();
            assert!(
                after >= due && after < due + SESSION_READ_LIMIT / 2,
                "call {corr} was answered after {after:?}, not {due:?}"
            );
            refused.push(corr);
        }
        refused.sort_unstable();
        assert_eq!(refused, [42, 43, 44]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_stopped_before_its_first_check_never_makes_it() {
        let mut session = linux_session(true, admitting(&["computer.type"]));
        let reading = Arc::new(tokio::sync::Notify::new());
        let read_started = Arc::clone(&reading);
        let reads = Arc::new(AtomicUsize::new(0));
        let read_count = Arc::clone(&reads);
        pretend_session_reads(
            &mut session,
            Box::new(move || {
                read_count.fetch_add(1, Ordering::SeqCst);
                read_started.notify_one();
                Box::pin(std::future::pending())
            }),
        );
        let planes = planes_with(session);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        deliver(type_text(42), &tx, &planes).await;
        reading.notified().await;
        deliver(type_text(43), &tx, &planes).await;
        // The paused clock only moves once every task waits, so call 43 waits
        // for its first check when this returns.
        tokio::time::sleep(SESSION_READ_LIMIT / 5).await;

        let stopped = Instant::now();
        deliver(cancel(43), &tx, &planes).await;
        let (corr, reply) = next_reply(&mut rx).await;
        assert_eq!(corr, 43, "{reply}");
        assert_eq!(reply["outcome"], "cancelled", "{reply}");
        assert!(stopped.elapsed() < SESSION_READ_LIMIT / 5);
        assert!(
            queued_positions(serializer(&planes), 1),
            "the stopped call kept its position"
        );

        let (corr, reply) = next_reply(&mut rx).await;
        assert_eq!(corr, 42, "{reply}");
        assert_eq!(reply["reason"], "backend_unavailable", "{reply}");
        assert_eq!(
            reads.load(Ordering::SeqCst),
            2,
            "only call 42 read the session"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_cannot_run_is_answered_while_an_earlier_one_holds_the_lane() {
        let mut session = linux_session(false, admitting(&["computer.type"]));
        pretend_session_reads(
            &mut session,
            Box::new(|| Box::pin(std::future::ready(Ok(wayland_session())))),
        );
        let planes = planes_with(session);
        let earlier = cerebellum::for_tests::linux::arrive(&type_text(41), &planes).unwrap();
        let (lane, _) = earlier.acquire().await;

        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        deliver(type_text(42), &tx, &planes).await;
        let (corr, reply) = next_reply(&mut rx).await;
        assert_eq!(corr, 42, "{reply}");
        assert_eq!(
            reply["reason"], "wayland_seat_input_unverifiable",
            "{reply}"
        );
        assert!(queued_positions(serializer(&planes), 1));
        assert!(entered_positions(serializer(&planes)).is_empty());
        drop(lane);
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_refused_at_its_first_check_gives_up_its_position_before_the_second() {
        let mut session = linux_session(false, admitting(&["computer.open_app"]));
        let second_check = Arc::new(tokio::sync::Notify::new());
        let answer = Arc::new(tokio::sync::Notify::new());
        pretend_session_reads(
            &mut session,
            Box::new({
                let (second_check, answer) = (second_check.clone(), answer.clone());
                let reads = AtomicUsize::new(0);
                move || {
                    let earlier = reads.fetch_add(1, Ordering::SeqCst);
                    let (second_check, answer) = (second_check.clone(), answer.clone());
                    Box::pin(async move {
                        if earlier == 0 {
                            return Err(session::NoSupportedSession);
                        }
                        if earlier == 1 {
                            second_check.notify_one();
                            answer.notified().await;
                        }
                        Ok(wayland_session())
                    })
                }
            }),
        );
        let planes = planes_with_driver(session, scripted_linux_driver);
        let earlier = cerebellum::for_tests::linux::arrive(&open_app(41), &planes).unwrap();
        let (lane, _) = earlier.acquire().await;

        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        deliver(positioned(open_app(42), 0), &tx, &planes).await;
        assert!(queued_positions(serializer(&planes), 2));
        second_check.notified().await;
        assert!(
            queued_positions(serializer(&planes), 1),
            "the refused call kept its position during its second check"
        );

        // The session answers after all, so the call goes on in arrival order.
        answer.notify_one();
        // The paused clock only moves once the call waits for the lane.
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(queued_positions(serializer(&planes), 2));
        assert!(rx.try_recv().is_err());
        drop(lane);
        let (corr, reply) = next_reply(&mut rx).await;
        assert_eq!(corr, 42, "{reply}");
        assert_eq!(reply["reason"], "route_not_reviewed", "{reply}");
        assert_eq!(
            entered_positions(serializer(&planes)),
            [ComputerOrderRecord {
                message_index: None,
                ordering: ComputerOrdering::Arrival,
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_message_index_behind_a_refused_one_waits_only_its_own_gap() {
        use cerebellum_core::call_queue::GAP_LIMIT;

        let mut session = linux_session(false, admitting(&["computer.open_app", "computer.type"]));
        pretend_session_reads(
            &mut session,
            Box::new(|| {
                Box::pin(async {
                    tokio::time::sleep(SLOW_READ).await;
                    Ok(wayland_session())
                })
            }),
        );
        let planes = planes_with_driver(session, scripted_linux_driver);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        deliver(positioned(type_text(42), 0), &tx, &planes).await;
        tokio::time::sleep(SLOW_READ / 2).await;
        let arrived = Instant::now();
        deliver(positioned(open_app(43), 1), &tx, &planes).await;

        let (corr, reply) = next_reply(&mut rx).await;
        assert_eq!(corr, 42, "{reply}");
        assert_eq!(
            reply["reason"], "wayland_seat_input_unverifiable",
            "{reply}"
        );
        let (corr, reply) = next_reply(&mut rx).await;
        assert_eq!(corr, 43, "{reply}");
        assert_eq!(reply["reason"], "route_not_reviewed", "{reply}");
        // After its gap the call reads the session twice: at the check in its
        // turn and for the launch. A gap counted from the end of its first
        // check, 250 ms after its arrival, would end later than this allows.
        let waited = arrived.elapsed();
        assert!(
            waited >= GAP_LIMIT && waited < GAP_LIMIT + SLOW_READ * 3,
            "{waited:?}"
        );
        assert_eq!(
            entered_positions(serializer(&planes)),
            [ComputerOrderRecord {
                message_index: Some(1),
                ordering: ComputerOrdering::SkippedGap,
            }]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn calls_that_arrive_together_on_a_slow_desktop_keep_their_order() {
        let mut session = linux_session(false, admitting(&["computer.open_app"]));
        let reads = std::sync::Mutex::new(std::collections::HashMap::<usize, usize>::new());
        pretend_session_reads(
            &mut session,
            Box::new(move || {
                // Both checks of a call are slow. The launch reads the session a
                // third time. That read answers at once, so only the checks compete
                // for the session.
                let earlier = cerebellum::TerminalArbiter::current().map_or(usize::MAX, |call| {
                    let mut reads = reads.lock().unwrap();
                    let count = reads.entry(Arc::as_ptr(&call) as usize).or_default();
                    *count += 1;
                    *count - 1
                });
                Box::pin(async move {
                    if earlier < 2 {
                        tokio::time::sleep(SLOW_READ).await;
                    }
                    Ok(wayland_session())
                })
            }),
        );
        let planes = planes_with_driver(session, scripted_linux_driver);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        for index in 0..5_u32 {
            deliver(
                positioned(open_app(42 + u64::from(index)), index),
                &tx,
                &planes,
            )
            .await;
        }
        let mut answered = Vec::new();
        for _ in 0..5 {
            let (corr, reply) = next_reply(&mut rx).await;
            // Past its checks, a launch ends here because this build cannot
            // identify the app. A failed check says `backend_unavailable`.
            assert_eq!(reply["reason"], "route_not_reviewed", "{corr}: {reply}");
            answered.push(corr);
        }
        answered.sort_unstable();
        assert_eq!(answered, [42, 43, 44, 45, 46]);
        assert_eq!(
            entered_positions(serializer(&planes)),
            [0, 1, 2, 3, 4].map(|index| ComputerOrderRecord {
                message_index: Some(index),
                ordering: ComputerOrdering::Position,
            })
        );
    }

    #[tokio::test]
    async fn unbound_linux_build_refuses_direct_rows_and_empty_sets_disable_flat_tool() {
        let mut inputs = ComputerReleaseInputs {
            app_state_review_revision: Some("non-linux-review".into()),
            element_addressed_review_revision: Some("non-linux-review".into()),
            takeover_dispatch_review_revision: Some("non-linux-review".into()),
            ..Default::default()
        };
        let mut planes = cerebellum::for_tests::desktop_planes(Arc::default(), None);
        bind_fixture(&planes);
        planes.computer_admitted = Arc::default();
        planes.computer = plane(
            &inputs,
            Arc::clone(&planes.computer_admitted),
            cerebellum::for_tests::linux::activity(&planes).clone(),
        );
        assert!(matches!(
            planes.computer,
            Err(ComputerPlaneUnavailable::NoLinuxReviews)
        ));
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        for (index, row) in ComputerCapability::ALL.into_iter().enumerate() {
            let frame = request(
                100 + index as u64,
                row.capability_id(),
                json!({
                    "target": "fixture", "element_id": "old1", "image_id": "old-image"
                }),
            );
            cerebellum::for_tests::handle_frame(frame, &tx, &planes)
                .await
                .unwrap();
            let refusal =
                tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(refusal.header.ty, FrameType::Error);
            let body = String::from_utf8_lossy(&refusal.body);
            assert!(
                body.contains("capability_not_admitted"),
                "{}: {body}",
                row.capability_id()
            );
        }

        inputs.linux.app_identity = Some("identity-review".into());
        for (index, capture) in [None, Some("capture-review".into())]
            .into_iter()
            .enumerate()
        {
            inputs.linux.x11_capture = capture;
            planes.computer = plane(
                &inputs,
                Arc::clone(&planes.computer_admitted),
                cerebellum::for_tests::linux::activity(&planes).clone(),
            );
            assert!(
                planes.computer.is_ok(),
                "a bound review builds the plane, not a tool"
            );
            cerebellum::for_tests::handle_frame(
                request(
                    200 + index as u64,
                    "computer_use",
                    json!({"action":"list_apps"}),
                ),
                &tx,
                &planes,
            )
            .await
            .unwrap();
            let refusal =
                tokio::time::timeout(cerebellum_permissions::test_support::HANG_GUARD, rx.recv())
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(refusal.header.ty, FrameType::Error);
            let body = String::from_utf8_lossy(&refusal.body);
            assert!(body.contains("tool_disabled"), "{body}");
        }
    }
}
