use super::super::image_freshness::{ImageFreshnessSource, WindowVisibility};
use super::*;
use cerebellum_computer::app_state::image::{ImageUnavailable, WindowImageCapture};
use cerebellum_computer::app_state::picture_text::{
    OutlinePass, Pass, PictureTextPasses, RawLine, RawLineGeometry, RawRect, TextPass,
};
use cerebellum_computer::app_state::source::{
    AppStateReadError, AppStateSource, ElementHandle, ElementReadError, RawAppState, ReadBounds,
};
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
    OneWayJpeg,
    TemporaryJpeg,
    /// The backend reports pixels it attributes to the granted process, but
    /// the window belonged to another pid when they were taken.
    OtherOwnerJpeg,
    /// The application read is already the one in front.
    AlreadyFrontJpeg,
    FallbackJpeg {
        scoped: bool,
    },
    AdministratorForeground,
    Withheld,
}

impl Reading {
    fn exercises_recognition(self) -> bool {
        matches!(
            self,
            Self::Jpeg
                | Self::OneWayJpeg
                | Self::TemporaryJpeg
                | Self::OtherOwnerJpeg
                | Self::AlreadyFrontJpeg
                | Self::FallbackJpeg { .. }
                | Self::AdministratorForeground
                | Self::Withheld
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

struct PictureBackend<const BACKGROUND: bool>(Reading, Arc<AtomicUsize>);

impl<const BACKGROUND: bool> CaptureBackend for PictureBackend<BACKGROUND> {
    const BACKGROUND_WINDOW_PICTURE: bool = BACKGROUND;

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
            Reading::Jpeg
            | Reading::OneWayJpeg
            | Reading::FallbackJpeg { .. }
            | Reading::Withheld => {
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
            Reading::AdministratorForeground => {
                assert_eq!(
                    earlier_attempts, 0,
                    "preflight must prevent the fronted capture"
                );
                return Err(ImageUnavailable::CaptureFailed);
            }
            Reading::TemporaryJpeg | Reading::OtherOwnerJpeg | Reading::AlreadyFrontJpeg => {
                panic!("expected the legacy capture")
            }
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
        assert!(!BACKGROUND);
        PermissionLiveness::Live
    }
    fn enumerate_windows(
        &mut self,
        grant: &ProcessGrant,
    ) -> Result<Vec<EnumeratedWindow>, BackendError> {
        assert!(!BACKGROUND);
        assert_eq!(grant, &support::grant());
        Ok(vec![EnumeratedWindow {
            window_id: "77".into(),
            owner_identity: grant.clone(),
            owner_identity_verified: true,
            frame: WindowFrame {
                x: 0,
                y: 0,
                width: 8,
                height: 8,
            },
            accessibility_root: None,
        }])
    }
    fn frontmost_window_id(&mut self, _: &ProcessGrant) -> Result<Option<String>, BackendError> {
        assert!(!BACKGROUND);
        Ok(Some("77".into()))
    }
    fn capture_window_unencoded_for_vision(
        &mut self,
        request: &WindowCaptureRequest,
    ) -> Result<PendingVisionWindowFrame, BackendError> {
        assert!(!BACKGROUND);
        assert_eq!(request.target, support::grant());
        assert_eq!(request.filter, DesktopIndependentWindowFilter::new("77"));
        self.1.fetch_add(1, Ordering::SeqCst);
        Ok(PendingVisionWindowFrame {
            frame: VisionWindowFrame {
                owner_identity: request.target.clone(),
                owner_identity_verified: true,
                owner_pid_at_capture: match self.0 {
                    Reading::OtherOwnerJpeg => request.target.pid + 1,
                    _ => request.target.pid,
                },
                captured_width_px: 8,
                captured_height_px: 8,
                jpeg: small_jpeg(),
                captured_at_ms: request.captured_at_ms,
            },
            bgra: None,
        })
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

struct VisibleWindow;

impl ImageFreshnessSource for VisibleWindow {
    fn inspect(&self, _: &ProcessGrant, _: Option<&str>) -> (bool, WindowVisibility) {
        (false, WindowVisibility::FullyVisible)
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
        Pass::Completed(TextPass {
            lines: vec![RawLine {
                label: "Save copy".into(),
                geometry: RawLineGeometry::WindowsWords(vec![RawRect {
                    x: 1.0,
                    y: 1.0,
                    width: 2.0,
                    height: 2.0,
                }]),
            }],
            offered_over_cap: false,
            oversized_labels_skipped: 0,
            text_angle_deg: None,
        })
    }

    fn outlines(&self, _: &[u8], _: u32, _: u32) -> OutlinePass {
        OutlinePass::NotRun
    }
}

struct Served {
    reply: Value,
    constructions: usize,
    attempts: usize,
    management: Arc<cerebellum::management::ManagementPlane>,
    observed_numbers: usize,
    jobs: usize,
    supplemented: bool,
    restore: Option<cerebellum::computer_capability::restore::RestoreDecided>,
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
        fronting: Default::default(),
        withholding: Default::default(),
        fronting_bound_ms: Default::default(),
        background_fronting: Default::default(),
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        capture(
            PictureBackend::<true>(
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
                typed_text_guard: None,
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

async fn read(reading: Reading, argument: Option<bool>, recording: bool, bracket: bool) -> Served {
    read_with_backend::<true>(reading, argument, recording, bracket).await
}

async fn read_with_backend<const BACKGROUND: bool>(
    reading: Reading,
    argument: Option<bool>,
    recording: bool,
    bracket: bool,
) -> Served {
    let desk = mail_desk();
    let screen = Screen::new(&desk);
    if matches!(reading, Reading::Withheld) {
        screen.state().panic_in_restore_focus = true;
    }
    if matches!(reading, Reading::AdministratorForeground) {
        screen.state().administrator_in_front = true;
    }
    if matches!(reading, Reading::AlreadyFrontJpeg) {
        desk.state().frontmost = Some(TARGET);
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
        ResultSchemaEnforcement::Withhold,
        move || FakeDriver {
            screen: driver_screen.clone(),
            hooks: None,
            pointer_guard: None,
            typed_text_guard: None,
        },
    )
    .with_permission_liveness(permissions)
    .with_app_state_source(source)
    .with_image_freshness_source(Arc::new(VisibleWindow))
    .with_app_use(super::super::app_use::LiveAppUse::approved_for_test(
        if matches!(reading, Reading::OneWayJpeg) {
            AppUse::Foreground
        } else {
            AppUse::Background
        },
    ))
    .with_fronting_bracket_admitted(bracket);
    if reading.exercises_recognition() {
        plane = plane.with_app_use_fronting_admitted(true);
        pretend_screen_lock_reads(&mut plane, Arc::new(|| Some(false)));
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
            cancel: cerebellum_permissions::cancel_handle::CancelHandle::pending(),
            grantee: support::GRANTEE,
            identity: who.identity.clone(),
            apps: &management.apps,
            consent: who.consent(),
            clock: &clock,
            now_ms: 10,
        },
        |_| {
            constructions.fetch_add(1, Ordering::SeqCst);
            PictureBackend::<BACKGROUND>(reading, Arc::clone(&attempts))
        },
    ));
    let (reply, jobs, supplemented, restore) = if reading.exercises_recognition() {
        recognize_in_read_scope(
            serve,
            !matches!(reading, Reading::FallbackJpeg { scoped: false }),
        )
        .await
    } else {
        (serve.await, 0, false, None)
    };
    let reply = reply.expect("reply passes Withhold-mode validation");
    if matches!(
        reading,
        Reading::TemporaryJpeg | Reading::OtherOwnerJpeg | Reading::FallbackJpeg { .. }
    ) {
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
    } else if matches!(reading, Reading::OneWayJpeg) {
        assert_eq!(screen.state().log, ["front:4242"], "{reply}");
    } else if matches!(reading, Reading::AlreadyFrontJpeg) {
        // Only the capture ran: no application was fronted or put back.
        assert_eq!(screen.state().log, ["read"], "{reply}");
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
        supplemented,
        restore,
    }
}

async fn recognize_in_read_scope<T>(
    serve: impl std::future::Future<Output = T>,
    scoped: bool,
) -> (
    T,
    usize,
    bool,
    Option<cerebellum::computer_capability::restore::RestoreDecided>,
) {
    use cerebellum::computer_capability::picture_slot::{
        PictureTextSlot, PICTURE_TEXT, PICTURE_TEXT_TEST,
    };
    use cerebellum_core::reply_notes::RESULT_BIND;
    use subc_protocol::{BindIdentity, Frame, FrameType, RouteTarget};

    let request = Frame::build(
        FrameType::Request,
        cerebellum::wire::control_flags(),
        1,
        1,
        1,
        br#"{"name":"computer_use","arguments":{"action":"read_state"}}"#.to_vec(),
    )
    .unwrap();
    let bind = cerebellum::AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "background-picture"),
        cerebellum::session_caller_principal_for_test(),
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
        // Decide restores that are not a picture read's inline, as Windows
        // does, so a picture read here must still record a failed restore
        // through the restore worker rather than unwind the read.
        restore_inline: true,
        ..Default::default()
    };
    fixture.job.passes = Some(passes.clone());
    let recorder = fixture.job.recorder.clone();
    let (reply, supplemented, restore) = Box::pin(RESULT_BIND.scope(
        Some((cerebellum::flat_tools::COMPUTER_USE.into(), bind)),
        PICTURE_TEXT_TEST.scope(fixture, async {
            Box::pin(cerebellum::TerminalArbiter::scope_for_test(
                request,
                async {
                    let (reply, supplemented) = if scoped {
                        PICTURE_TEXT
                            .scope(PictureTextSlot::default(), async {
                                let reply = serve.await;
                                let supplemented =
                                    PICTURE_TEXT.with(for_tests::picture_slot::supplement_pending);
                                (reply, supplemented)
                            })
                            .await
                    } else {
                        (serve.await, false)
                    };
                    let restore = cerebellum::TerminalArbiter::current()
                        .unwrap()
                        .registered_restore_decision()
                        .map(|decided| {
                            decided.expect("registered picture must finish its restore decision")
                        });
                    (reply, supplemented, restore)
                },
            ))
            .await
        }),
    ))
    .await;
    let submitted = recorder.submitted.load(Ordering::SeqCst);
    assert_eq!(passes.0.load(Ordering::SeqCst), submitted);
    (reply, submitted, supplemented, restore)
}

#[tokio::test]
async fn recognition_never_recaptures_or_uses_a_background_fallback() {
    use cerebellum_computer::dispatch::RestoreStatus;

    let mut scoped_fallback = None;
    for (reading, observations, attempts, jobs) in [
        (Reading::Jpeg, 1, 1, 1),
        (Reading::FallbackJpeg { scoped: true }, 1, 2, 0),
        (Reading::FallbackJpeg { scoped: false }, 0, 2, 0),
    ] {
        let served = read(reading, Some(true), true, true).await;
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
        assert_eq!(served.supplemented, jobs == 1);
        let image = &served.reply["image"];
        assert_eq!(
            image["data_b64"],
            cerebellum_core::serde_base64::encode(&small_jpeg())
        );
        assert_eq!(
            served.management.apps.app_state_sessions().image_window(
                &Who::fixture().identity.conversation_key,
                image["image_id"].as_str().unwrap(),
            ),
            Some(77)
        );
        assert_eq!(
            served.reply.get("fronting").is_some(),
            matches!(reading, Reading::FallbackJpeg { .. })
        );
        match reading {
            Reading::FallbackJpeg { scoped } => {
                assert_eq!(served.reply["fronting"]["restore"], "restored");
                assert_eq!(served.restore.unwrap().restore, RestoreStatus::Restored);
                let mut reply = served.reply;
                // The two isolated sessions mint different image and window IDs.
                reply["image"].as_object_mut().unwrap().remove("image_id");
                let mut text = reply["state_text"].as_str().unwrap().to_owned();
                let row_start = text.find('\n').unwrap() + 1;
                let (window_id, row) = text[row_start..].split_once(' ').unwrap();
                assert!(row.starts_with("window Mail\n"));
                text.replace_range(row_start..row_start + window_id.len(), "fixture-window");
                reply["state_text"] = json!(text);
                if scoped {
                    scoped_fallback = Some(reply);
                } else {
                    assert_eq!(scoped_fallback.take().unwrap(), reply);
                }
            }
            _ => assert!(served.restore.is_none()),
        }
    }
}

#[tokio::test]
async fn a_withheld_background_picture_has_no_image_or_recognition_job() {
    let served = read(Reading::Withheld, Some(true), true, true).await;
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
    assert!(!served.supplemented);
    assert_eq!(
        served.restore.unwrap().restore,
        cerebellum_computer::dispatch::RestoreStatus::Failed {
            left_in_front: Some(TARGET)
        }
    );
}

#[tokio::test]
async fn a_one_way_foreground_picture_needs_no_restore() {
    let served = read(Reading::OneWayJpeg, Some(true), true, true).await;
    assert_eq!(
        (served.observed_numbers, served.attempts, served.jobs),
        (1, 1, 1)
    );
    assert_eq!(served.reply["fronting"]["restore"], "left_in_front");
    assert_eq!(
        served.reply["image"]["data_b64"],
        cerebellum_core::serde_base64::encode(&small_jpeg())
    );
    assert!(served.restore.is_none());
    assert!(served.supplemented);
}

#[tokio::test]
async fn legacy_capture_keeps_a_restored_picture_and_withholds_a_failed_restore() {
    use cerebellum_computer::dispatch::RestoreStatus;

    let read = |reading| read_with_backend::<false>(reading, Some(true), true, true);
    let restored = read(Reading::TemporaryJpeg).await;
    assert_eq!(
        (restored.observed_numbers, restored.attempts, restored.jobs),
        (1, 1, 1)
    );
    assert_eq!(restored.restore.unwrap().restore, RestoreStatus::Restored);
    assert_eq!(restored.reply["fronting"]["restore"], "restored");
    assert_eq!(
        restored.reply["image"]["data_b64"],
        cerebellum_core::serde_base64::encode(&small_jpeg())
    );
    assert!(restored.supplemented);

    let failed = read(Reading::Withheld).await;
    assert_eq!(
        (failed.observed_numbers, failed.attempts, failed.jobs),
        (1, 1, 0)
    );
    assert_eq!(
        failed.restore.unwrap().restore,
        RestoreStatus::Failed {
            left_in_front: Some(TARGET)
        }
    );
    assert!(!failed.supplemented);
    missing(&failed, "restore_failed");
}

/// The owner the capture reported travels with the pixels, so a picture taken
/// from a window another process owned gets no recognized text.
#[tokio::test]
async fn a_picture_whose_window_had_another_owner_at_capture_gets_no_text() {
    let served = read_with_backend::<false>(Reading::OtherOwnerJpeg, Some(true), true, true).await;
    assert_eq!(served.reply["outcome"], "completed", "{}", served.reply);
    assert_eq!((served.attempts, served.jobs), (1, 0));
    assert!(!served.supplemented);
}

/// A background read whose application is already in front switches nothing.
/// Its picture is delivered and the reply gives no reason for not fronting.
/// The plane withholds replies that don't match their published schema, so
/// this also shows that the reason is optional there.
#[tokio::test]
async fn an_already_frontmost_picture_is_delivered_without_a_not_fronted_reason() {
    let served =
        read_with_backend::<false>(Reading::AlreadyFrontJpeg, Some(true), true, true).await;
    assert_eq!(served.reply["outcome"], "completed", "{}", served.reply);
    assert_eq!(
        served.reply["fronting"],
        json!({"mode":"background", "fronted":false, "purpose":"needs_front", "restore":"not_needed"})
    );
    assert_eq!(
        served.reply["image"]["data_b64"],
        cerebellum_core::serde_base64::encode(&small_jpeg())
    );
}

#[tokio::test]
async fn each_restore_veto_skips_recognition_without_waiting() {
    use super::super::{
        fronting::HookedEnd,
        read_image::ImageReadTrace,
        read_image_background::{capture, PicturePlan},
        PictureTextWorkerTest,
    };
    use cerebellum::computer_capability::picture_slot::{PictureTextSlot, PICTURE_TEXT};
    use cerebellum_computer::app_state::image::{ImageMapping, ReleasedImage};
    use cerebellum_computer::dispatch::{DeferredRestore, FrontingStop, RestoreStatus};
    use cerebellum_desktop::for_tests::picture_text::{
        released_picture_is_eligible, supplement_released_picture,
    };
    use std::future::Future;

    let screen = Screen::new(&mail_desk());
    let lock = FrontingLock::isolated();
    let attempts = Arc::new(AtomicUsize::new(0));
    let mut plan = PicturePlan::new(Instant::now() + Duration::from_secs(2), Some(Ok(())));
    plan.prepare(Ok(restore_parts(&lock).await));
    let trace = ImageReadTrace {
        fronting: Default::default(),
        withholding: Default::default(),
        fronting_bound_ms: Default::default(),
        background_fronting: Default::default(),
    };
    let capture = capture(
        PictureBackend::<true>(Reading::FallbackJpeg { scoped: true }, attempts.clone()),
        &support::grant(),
        &plan,
        None,
        None,
        &trace,
        &|| FakeDriver {
            screen: screen.clone(),
            hooks: None,
            pointer_guard: None,
            typed_text_guard: None,
        },
    )
    .expect("successful fallback captured a real JPEG fixture");
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    let background = trace.background_fronting.get();
    assert!(background.is_some());
    let end = plan.hooks_for_test().end();
    let cell = recorded_restore(&end).expect("fallback registered a restore");
    assert_eq!(cell.decided().unwrap().restore, RestoreStatus::Restored);
    assert_eq!(
        decided_fronting(&end).unwrap().restore,
        RestoreStatus::Restored
    );
    assert_eq!(
        fronting_report(&end).unwrap().restore,
        RestoreStatus::Restored
    );
    assert_eq!(bracket_finished(&end), Some((None, false)));
    assert!(!lock.held());

    let image = ReleasedImage {
        window_id: capture.window_id,
        window_frame: [0.0, 0.0, 8.0, 8.0],
        jpeg: capture.jpeg,
        width_px: 8,
        height_px: 8,
        mapping: ImageMapping::for_window((0.0, 0.0), (8.0, 8.0), (8, 8), (8, 8)).unwrap(),
    };
    let mut fixture = PictureTextWorkerTest::default();
    fixture.job.passes = Some(Arc::new(CountDecodedPicture::default()));
    let cancel = cerebellum_permissions::cancel_handle::CancelHandle::pending();
    let recognize = async |end: Option<&HookedEnd>, background| {
        if released_picture_is_eligible(&image, 77, end, background) {
            supplement_released_picture(
                &image,
                "picture-fixture".into(),
                Instant::now() + Duration::from_secs(5),
                None,
                &cancel,
                Some(fixture.job.clone()),
            )
            .await;
        }
        PICTURE_TEXT.with(for_tests::picture_slot::supplement_pending)
    };
    let skips_now = |name, end: &HookedEnd, background| {
        let mut check = std::pin::pin!(
            PICTURE_TEXT.scope(PictureTextSlot::default(), recognize(Some(end), background))
        );
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert_eq!(
            check.as_mut().poll(&mut context),
            std::task::Poll::Ready(false),
            "{name}"
        );
        assert_eq!(
            fixture.job.recorder.submitted.load(Ordering::SeqCst),
            0,
            "{name}"
        );
    };
    skips_now("background fallback", &end, background);
    cell.with_each_picture_restore_blocker(|name| skips_now(name, &end, None));
    let changed = |observation| pretend_front_observation(&end, observation);
    for (name, status) in [
        (
            "failed restore",
            RestoreStatus::Failed {
                left_in_front: Some(TARGET),
            },
        ),
        (
            "person-skipped restore",
            RestoreStatus::SkippedPerson {
                now_front: Some(THIRD),
            },
        ),
    ] {
        let bad = changed(ObservedFront::ReportedRestore(status));
        skips_now(name, &bad, None);
        let bad = changed(ObservedFront::DecidedRestore(status));
        skips_now(name, &bad, None);
    }
    let bad = changed(ObservedFront::PersonAtDecision);
    skips_now("person input in decision", &bad, None);
    let bad = changed(ObservedFront::Finished(None, true));
    skips_now("person input at bracket finish", &bad, None);
    let bad = changed(ObservedFront::Finished(
        Some(DeferredRestore {
            previous: PREVIOUS,
            target: TARGET,
            front_instant_ms: 0,
        }),
        false,
    ));
    skips_now("deferred restore", &bad, None);
    let bad = changed(ObservedFront::Refused(FrontingStop::ObserverUnavailable));
    skips_now("fronting refused", &bad, None);

    // Without a background fallback, the same registered and fully restored
    // end is sufficient. The clean finished tuple differs from the input veto
    // only in the person-input bit.
    assert!(
        PICTURE_TEXT
            .scope(PictureTextSlot::default(), recognize(Some(&end), None))
            .await
    );
    assert_eq!(fixture.job.recorder.submitted.load(Ordering::SeqCst), 1);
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
async fn administrator_foreground_picture_reply_names_the_refusal_and_keeps_the_tree() {
    let served = read(Reading::AdministratorForeground, Some(true), true, true).await;
    missing(&served, "administrator_window_in_front");
    assert_eq!(served.attempts, 1);
    assert_eq!(served.reply["fronting"]["fronted"], false);
    assert_eq!(
        served.reply["fronting"]["not_fronted_reason"],
        "administrator_window_in_front"
    );
    let encoded: Value =
        serde_json::from_slice(&cerebellum::for_tests::encode_tool_result(served.reply).unwrap())
            .unwrap();
    let remedy = "A window with administrator rights is in front, for example Task Manager. Windows hides what the person types there, so nothing was sent and no app was brought forward. Ask the person to minimize it or click another window, then try again.";
    assert!(
        encoded["content"]
            .as_array()
            .unwrap()
            .iter()
            .any(|part| part["text"]
                .as_str()
                .is_some_and(|text| text.contains(remedy))),
        "{encoded}"
    );
}

#[tokio::test]
async fn unbound_recording_does_not_construct_the_picture_backend_or_attempt_fronting() {
    let served = read(Reading::Picture, Some(true), false, true).await;
    missing(&served, "screen_recording_not_live");
    assert_eq!((served.constructions, served.attempts), (0, 0));
    assert!(served.reply.get("fronting").is_none());
}

#[tokio::test]
async fn successful_picture_registers_the_exact_window_and_rounds_axes_independently() {
    let served = read(Reading::Picture, Some(true), true, true).await;
    assert_eq!(served.reply["outcome"], "completed", "{}", served.reply);
    assert!(served.reply.get("fronting").is_none());
    let image = &served.reply["image"];
    assert_eq!(image["width_px"], 1001);
    assert_eq!(image["height_px"], 537);
    let id = image["image_id"].as_str().unwrap();
    let sessions = served.management.apps.app_state_sessions();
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
    let served = read(Reading::Missing(reason), Some(true), true, true).await;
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
    )
    .await;
    missing(&served, "fronting_unavailable");
    assert_eq!(
        served.reply["fronting"]["not_fronted_reason"],
        "fronting_unavailable"
    );
}

#[tokio::test]
async fn a_picture_without_an_observer_explains_the_stop_without_guessing_a_permission() {
    let served = read(
        Reading::Missing(ImageUnavailable::CaptureFailed),
        Some(true),
        true,
        true,
    )
    .await;
    missing(&served, "fronting_unavailable");
    assert_eq!(
        served.reply["fronting"]["not_fronted_reason"],
        "observer_unavailable"
    );
    let encoded: Value =
        serde_json::from_slice(&cerebellum::for_tests::encode_tool_result(served.reply).unwrap())
            .unwrap();
    let text = encoded["content"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("window Mail"), "{text}");
    assert!(text.contains("could not check for user input"), "{text}");
    assert!(text.contains("read_state"), "{text}");
    assert!(!text.contains("Input Monitoring"), "{text}");
}

#[tokio::test]
async fn a_picture_arriving_after_its_share_has_no_id_even_if_fronting_is_reviewed() {
    let served = read(Reading::Late, Some(true), true, true).await;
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
