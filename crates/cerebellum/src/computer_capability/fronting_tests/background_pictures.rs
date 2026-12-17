use super::*;
use cerebellum_computer::app_state::image::{ImageUnavailable, WindowImageCapture};
use cerebellum_computer::app_state::picture_text::{
    OutlinePass, Pass, PictureTextPasses, TextPass,
};
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementHandle, ElementReadError, RawAppState, ReadBounds,
};
use cerebellum_computer::audit::ComputerAudit;
use cerebellum_computer::capture::*;
use cerebellum_computer::platform::PermissionLiveness;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
enum Reading {
    Picture,
    Missing(ImageUnavailable),
    Late,
    Jpeg,
    FallbackJpeg { scoped: bool },
    Withheld,
}

impl Reading {
    fn exercises_recognition(self) -> bool {
        matches!(
            self,
            Self::Jpeg | Self::FallbackJpeg { .. } | Self::Withheld
        )
    }
}

fn small_jpeg() -> Vec<u8> {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(&[255; 8 * 8 * 3], 8, 8, jpeg_encoder::ColorType::Rgb)
        .unwrap();
    jpeg
}

struct PictureBackend(Reading, Arc<AtomicUsize>);

impl CaptureBackend for PictureBackend {
    const BACKGROUND_WINDOW_PICTURE: bool = true;

    fn capture_background_picture(
        &mut self,
        grant: &ProcessGrant,
        cutoff: Instant,
        fence: &AcquisitionFence,
    ) -> Result<WindowImageCapture, ImageUnavailable> {
        let earlier_attempts = self.1.fetch_add(1, Ordering::SeqCst);
        assert_eq!(grant, &support::grant());
        assert!(fence());
        match self.0 {
            Reading::Picture => (),
            Reading::FallbackJpeg { .. } | Reading::Withheld if earlier_attempts == 0 => {
                return Err(ImageUnavailable::CaptureFailed);
            }
            Reading::Jpeg | Reading::FallbackJpeg { .. } | Reading::Withheld => {
                return Ok(WindowImageCapture {
                    window_id: "77".into(),
                    owning_pid: grant.pid,
                    window_origin: (0.0, 0.0),
                    window_points: (8.0, 8.0),
                    captured_px: (8, 8),
                    exact_axes: true,
                    jpeg: small_jpeg(),
                });
            }
            Reading::Missing(reason) => return Err(reason),
            Reading::Late => std::thread::sleep(
                cutoff.saturating_duration_since(Instant::now()) + Duration::from_millis(1),
            ),
        }
        Ok(WindowImageCapture {
            window_id: "77".into(),
            owning_pid: grant.pid,
            window_origin: (-321.0, 79.0),
            window_points: (2273.0, 1217.0),
            captured_px: (2273, 1217),
            exact_axes: true,
            // A JPEG frame header declares a 1001 by 537 image.
            jpeg: vec![
                0xff, 0xd8, 0xff, 0xc0, 0, 8, 8, 2, 25, 3, 233, 1, 0xff, 0xd9,
            ],
        })
    }

    fn screen_recording_liveness(&self) -> PermissionLiveness {
        panic!("legacy capture")
    }
    fn enumerate_windows(
        &mut self,
        _: &ProcessGrant,
    ) -> Result<Vec<EnumeratedWindow>, BackendError> {
        panic!("legacy capture")
    }
    fn poll_window_change(
        &mut self,
        _: &ProcessGrant,
    ) -> Result<Option<WindowChange>, BackendError> {
        panic!("legacy capture")
    }
    fn capture_window(
        &mut self,
        _: &WindowCaptureRequest,
    ) -> Result<WindowCaptureFrame, BackendError> {
        panic!("legacy capture")
    }
    fn capture_display(
        &mut self,
        _: &BroadDisplayCaptureRequest,
    ) -> Result<CaptureArtifact, BackendError> {
        panic!("display capture")
    }
    fn begin_teardown(&mut self) -> Result<BackendTeardownProgress, BackendError> {
        panic!("legacy capture")
    }
    fn poll_teardown(&mut self, _: u64) -> Result<BackendTeardownProgress, BackendError> {
        panic!("legacy capture")
    }
}

#[derive(Default)]
struct NumberedShell(AtomicUsize);

fn shell() -> RawAppState {
    RawAppState {
        roots: vec![RawElement::fixture(1, "AXWindow").titled("Mail")],
        focused: None,
        unreadable_subtrees: 0,
        limits_hit: Default::default(),
    }
}

impl AppStateSource for NumberedShell {
    fn read_app_state(
        &self,
        _: &ProcessGrant,
        _: ReadBounds,
    ) -> Result<RawAppState, AppStateReadError> {
        Ok(shell())
    }

    fn read_element_state(
        &self,
        _: &ProcessGrant,
        _: &ElementHandle,
        _: ReadBounds,
        _: bool,
    ) -> Result<RawAppState, ElementReadError> {
        Ok(shell())
    }

    fn element_window_number_until(
        &self,
        grant: &ProcessGrant,
        original: &ElementHandle,
        _: Instant,
    ) -> Option<u32> {
        assert_eq!(grant, &support::grant());
        assert!(original.same_element(shell().roots[0].handle.as_ref()));
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(77)
    }
}

#[derive(Default)]
struct CountDecodedPicture(AtomicUsize);

impl PictureTextPasses for CountDecodedPicture {
    fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass> {
        assert_eq!((width, height, bgra.len()), (8, 8, 256));
        assert!(bgra.iter().all(|&byte| byte == 255));
        self.0.fetch_add(1, Ordering::SeqCst);
        Pass::Unavailable
    }

    fn outlines(&self, _: &[u8], _: u32, _: u32) -> OutlinePass {
        OutlinePass::NotRun
    }
}

struct Served {
    reply: Value,
    constructions: usize,
    attempts: usize,
    management: Arc<crate::management::ManagementPlane>,
    observed_numbers: usize,
    jobs: usize,
}

#[tokio::test]
async fn windows_picture_restore_panic_completes_the_claimed_obligation() {
    use super::super::{
        read_image::ImageReadTrace,
        read_image_background::{capture, PicturePlan},
    };
    use cerebellum_computer::dispatch::RestoreStatus;

    let desk = mail_desk();
    let screen = Screen::new(&desk);
    screen.state().panic_in_restore_focus = true;
    let lock = FrontingLock::isolated();
    let mut plan = PicturePlan::new(Instant::now() + Duration::from_secs(2), Some(Ok(())));
    plan.prepare(Ok(restore_parts(&lock).await));
    let hooks = plan.hooks_for_test();
    let attempts = Arc::new(AtomicUsize::new(0));
    let trace = ImageReadTrace {
        evidence: Default::default(),
        withholding: Default::default(),
        fronting_bound_ms: Default::default(),
        background_fronting: Default::default(),
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        capture(
            PictureBackend(
                Reading::Missing(ImageUnavailable::CaptureFailed),
                Arc::clone(&attempts),
            ),
            &support::grant(),
            &plan,
            None,
            None,
            &trace,
            &|| FakeDriver {
                screen: screen.clone(),
                hooks: None,
                pointer_guard: None,
            },
        )
    }));
    assert_eq!(
        screen.state().log,
        ["front:4242", "read", "restore focus read"]
    );
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let cell = hooks.cell().expect("picture registered the restore");
    assert!(
        matches!(
            cell.decided().map(|d| d.restore),
            Some(RestoreStatus::Failed {
                left_in_front: Some(TARGET)
            })
        ),
        "the restore must record a decision after taking the host"
    );
    assert!(!lock.held(), "the live cell must release the fronting lock");
    assert!(matches!(result, Ok(Err(ImageUnavailable::RestoreFailed))));
}

async fn read<S: cerebellum_core::journal::JournalStorage + Send + 'static>(
    reading: Reading,
    argument: Option<bool>,
    recording: bool,
    bracket: bool,
    audit: ComputerAudit<support::TestRedactor, ValidatedSeverityTaxonomy, S>,
) -> Served {
    let desk = mail_desk();
    let screen = Screen::new(&desk);
    if matches!(reading, Reading::Withheld) {
        screen.state().panic_in_restore_focus = true;
    }
    let driver_screen = screen.clone();
    let permissions = if recording {
        support::live_permissions()
    } else {
        use cerebellum_computer::platform::{
            PermissionLivenessReport, PermissionProbeResult, PermissionService,
        };
        PermissionLivenessReport::from_results([PermissionProbeResult {
            service: PermissionService::Accessibility,
            liveness: PermissionLiveness::Live,
            responsible_process: "fixture".into(),
            off_main: true,
        }])
    };
    let numbered = Arc::new(NumberedShell::default());
    let source: Arc<dyn AppStateSource> = if reading.exercises_recognition() {
        numbered.clone()
    } else {
        desk.source()
    };
    let mut plane = ComputerPlane::with_synthetic_driver_and_result_schema_enforcement(
        audit,
        ResultSchemaEnforcement::Withhold,
        move || FakeDriver {
            screen: driver_screen.clone(),
            hooks: None,
            pointer_guard: None,
        },
    )
    .with_permission_liveness(permissions)
    .with_app_state_source(source)
    .with_app_use(super::super::app_use::LiveAppUse::approved_for_test(
        AppUse::Background,
    ))
    .with_fronting_bracket_admitted(bracket);
    if reading.exercises_recognition() {
        plane = plane.with_app_use_fronting_admitted(true);
        plane.session_lock_for_test = Some(Some(false));
    }
    let management = support::granted_management().await;
    let who = Who::fixture();
    let mut arguments = json!({"target": support::TARGET_BUNDLE_ID, "include_image": true});
    if let Some(bring_to_front) = argument {
        arguments["bring_to_front"] = json!(bring_to_front);
    }
    let constructions = AtomicUsize::new(0);
    let attempts = Arc::new(AtomicUsize::new(0));
    let clock = cerebellum_core::clock::FakeClock::new();
    let serve = Box::pin(plane.serve(
        servable("computer.read_state").unwrap(),
        &arguments,
        ServeContext {
            cancel: crate::CancelHandle::pending(),
            grantee: support::GRANTEE,
            identity: who.identity.clone(),
            management: &management,
            consent: who.consent(),
            clock: &clock,
            now_ms: 10,
        },
        |_| {
            constructions.fetch_add(1, Ordering::SeqCst);
            PictureBackend(reading, Arc::clone(&attempts))
        },
    ));
    let (reply, jobs) = if reading.exercises_recognition() {
        recognize_in_read_scope(
            serve,
            !matches!(reading, Reading::FallbackJpeg { scoped: false }),
        )
        .await
    } else {
        (serve.await, 0)
    };
    let reply = reply.expect("reply passes Withhold-mode validation");
    if matches!(reading, Reading::FallbackJpeg { .. }) {
        assert_eq!(
            screen.state().log,
            ["front:4242", "read", "restore:100"],
            "{reply}"
        );
    } else if matches!(reading, Reading::Withheld) {
        assert_eq!(
            screen.state().log,
            ["front:4242", "read", "restore focus read"],
            "{reply}"
        );
    } else {
        assert!(
            screen.state().log.is_empty(),
            "picture issued an input or foreground operation"
        );
    }
    Served {
        reply,
        constructions: constructions.load(Ordering::SeqCst),
        attempts: attempts.load(Ordering::SeqCst),
        management,
        observed_numbers: numbered.0.load(Ordering::SeqCst),
        jobs,
    }
}

async fn recognize_in_read_scope<T>(
    serve: impl std::future::Future<Output = T>,
    scoped: bool,
) -> (T, usize) {
    use crate::tool_result::{PictureTextSlot, PICTURE_TEXT, PICTURE_TEXT_TEST, RESULT_BIND};
    use subc_protocol::{BindIdentity, Frame, FrameType, RouteTarget};

    let request = Frame::build(
        FrameType::Request,
        crate::wire::control_flags(),
        1,
        1,
        1,
        br#"{"name":"computer_use","arguments":{"action":"read_state"}}"#.to_vec(),
    )
    .unwrap();
    let bind = crate::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "background-picture"),
        crate::session_caller_principal_for_test(),
        None,
        Some(&[cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.into()]),
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    );
    let now = Arc::new(StdMutex::new(Instant::now()));
    let passes = Arc::new(CountDecodedPicture::default());
    let mut fixture = super::super::PictureTextWorkerTest {
        now: Some(Arc::new({
            let now = now.clone();
            move || *now.lock().unwrap()
        })),
        sleep: Some(Arc::new(move |delay| *now.lock().unwrap() += delay)),
        prepare_background: true,
        ..Default::default()
    };
    fixture.job.passes = Some(passes.clone());
    let recorder = fixture.job.recorder.clone();
    let reply = Box::pin(RESULT_BIND.scope(
        Some((crate::flat_tools::COMPUTER_USE.into(), bind)),
        PICTURE_TEXT_TEST.scope(fixture, async {
            let serve = Box::pin(crate::TerminalArbiter::scope_for_test(request, serve));
            if scoped {
                PICTURE_TEXT.scope(PictureTextSlot::default(), serve).await
            } else {
                serve.await
            }
        }),
    ))
    .await;
    let submitted = recorder.submitted.load(Ordering::SeqCst);
    assert_eq!(passes.0.load(Ordering::SeqCst), submitted);
    (reply, submitted)
}

#[tokio::test]
async fn recognition_never_recaptures_or_uses_a_background_fallback() {
    for (reading, observations, attempts, jobs) in [
        (Reading::Jpeg, 1, 1, 1),
        (Reading::FallbackJpeg { scoped: true }, 1, 2, 0),
        (Reading::FallbackJpeg { scoped: false }, 0, 2, 0),
    ] {
        let served = read(reading, Some(true), true, true, support::audit()).await;
        assert_eq!(
            (
                served.constructions,
                served.observed_numbers,
                served.attempts,
                served.jobs
            ),
            (1, observations, attempts, jobs)
        );
        assert_eq!(served.reply["outcome"], "completed", "{}", served.reply);
        let image = &served.reply["image"];
        assert_eq!(
            image["data_b64"],
            cerebellum_core::serde_base64::encode(&small_jpeg())
        );
        assert_eq!(
            served.management.app_state_sessions().image_window(
                &Who::fixture().identity.conversation_key,
                image["image_id"].as_str().unwrap(),
            ),
            Some(77)
        );
        assert_eq!(
            served.reply.get("fronting").is_some(),
            matches!(reading, Reading::FallbackJpeg { .. })
        );
        if matches!(reading, Reading::FallbackJpeg { .. }) {
            assert_eq!(served.reply["fronting"]["restore"], "restored");
        }
    }
}

#[tokio::test]
async fn a_withheld_background_picture_has_no_image_or_recognition_job() {
    let served = read(Reading::Withheld, Some(true), true, true, support::audit()).await;
    assert_eq!(
        (
            served.constructions,
            served.observed_numbers,
            served.attempts,
            served.jobs
        ),
        (1, 1, 2, 0)
    );
    missing(&served, "restore_failed");
    assert_eq!(served.reply["image_fronting"]["restored"], false);
}

fn missing(served: &Served, reason: &str) {
    let reply = &served.reply;
    assert_eq!(reply["outcome"], "completed", "{reply}");
    assert!(
        reply["state_text"]
            .as_str()
            .unwrap()
            .contains("window Mail"),
        "{reply}"
    );
    assert_eq!(reply["image_unavailable"]["reason"], reason, "{reply}");
    assert!(reply.get("image").is_none(), "{reply}");
}

#[tokio::test]
async fn unbound_recording_does_not_construct_the_picture_backend_or_attempt_fronting() {
    let served = read(Reading::Picture, Some(true), false, true, support::audit()).await;
    missing(&served, "screen_recording_not_live");
    assert_eq!((served.constructions, served.attempts), (0, 0));
    assert!(served.reply.get("fronting").is_none());
}

#[tokio::test]
async fn successful_picture_registers_the_exact_window_and_rounds_axes_independently() {
    let served = read(Reading::Picture, Some(true), true, true, support::audit()).await;
    assert_eq!(served.reply["outcome"], "completed", "{}", served.reply);
    assert!(served.reply.get("fronting").is_none());
    let image = &served.reply["image"];
    assert_eq!(image["width_px"], 1001);
    assert_eq!(image["height_px"], 537);
    let id = image["image_id"].as_str().unwrap();
    let sessions = served.management.app_state_sessions();
    let conversation = Who::fixture().identity.conversation_key;
    assert_eq!(
        sessions.image_window_geometry(&conversation, id),
        Some((77, Some([-321.0, 79.0, 2273.0, 1217.0])))
    );
    let mapping = sessions.resolve_image(&conversation, id).unwrap().mapping;
    let (x, y) = mapping.pixel_to_desktop(500.5, 268.5);
    assert!(
        (x - 815.5).abs() < 0.000001 && (y - 687.5).abs() < 0.000001,
        "{x}, {y}"
    );
}

async fn terminal(reason: ImageUnavailable, wire_reason: &str) {
    let served = read(
        Reading::Missing(reason),
        Some(true),
        true,
        true,
        support::audit(),
    )
    .await;
    missing(&served, wire_reason);
    assert_eq!((served.constructions, served.attempts), (1, 1));
    assert!(served.reply.get("fronting").is_none());
}

#[tokio::test]
async fn display_affinity_exclusion_is_terminal_on_the_wire() {
    terminal(ImageUnavailable::CaptureExcluded, "capture_excluded").await;
}

#[tokio::test]
async fn missing_cursor_control_is_terminal_on_the_wire() {
    terminal(ImageUnavailable::CaptureUnavailable, "capture_unavailable").await;
}

#[tokio::test]
async fn minimized_window_is_terminal_on_the_wire() {
    terminal(ImageUnavailable::NoWindowCaptured, "no_window_captured").await;
}

#[tokio::test]
async fn failed_background_picture_with_opt_out_or_no_opt_in_never_fronts() {
    for argument in [None, Some(false)] {
        let served = read(
            Reading::Missing(ImageUnavailable::CaptureFailed),
            argument,
            true,
            true,
            support::audit(),
        )
        .await;
        missing(&served, "capture_failed");
        assert!(served.reply.get("fronting").is_none());
    }
}

#[tokio::test]
async fn failed_background_picture_returns_the_shared_admission_refusal() {
    let served = read(
        Reading::Missing(ImageUnavailable::CaptureFailed),
        Some(true),
        true,
        false,
        support::audit(),
    )
    .await;
    missing(&served, "fronting_unavailable");
    assert_eq!(
        served.reply["fronting"]["not_fronted_reason"],
        "fronting_unavailable"
    );
}

#[tokio::test]
async fn a_picture_arriving_after_its_share_has_no_id_even_if_fronting_is_reviewed() {
    let served = read(Reading::Late, Some(true), true, true, support::audit()).await;
    assert_eq!((served.constructions, served.attempts), (1, 1));
    assert_eq!(served.reply["outcome"], "completed", "{}", served.reply);
    // Timer overshoot may consume the handoff reserve. Either result must
    // withhold the late frame and make no native foreground calls.
    match served.reply["image_unavailable"]["reason"].as_str() {
        Some("capture_failed") => assert!(served.reply.get("fronting").is_none()),
        Some("fronting_unavailable") => assert_eq!(
            served.reply["fronting"]["not_fronted_reason"],
            "observer_unavailable"
        ),
        _ => panic!("unexpected reply: {}", served.reply),
    }
    assert!(served.reply.get("image").is_none());
}

#[tokio::test]
async fn an_audit_failure_withholds_the_whole_background_read() {
    let served = read(
        Reading::Picture,
        Some(true),
        true,
        true,
        support::failing_audit(),
    )
    .await;
    assert_eq!(
        served.reply["outcome"], "audit_unavailable",
        "{}",
        served.reply
    );
    assert!(
        served.reply.get("state_text").is_none() && served.reply.get("image_unavailable").is_none()
    );
    assert_eq!(served.attempts, 0);
}
