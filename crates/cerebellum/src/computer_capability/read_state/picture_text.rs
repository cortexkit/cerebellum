//! Optional recognition after the ordinary read has released an eligible picture.

#[cfg(test)]
use std::cell::RefCell;
use std::future::pending;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use cerebellum_computer::app_state::image::ReleasedImage;
#[cfg(test)]
use cerebellum_computer::app_state::image::WindowImageCapture;
use cerebellum_computer::app_state::picture_text::{
    read_picture_text, DecodedPicture, PictureTextFacts, PictureTextInput, PictureTextRows,
};
#[cfg(test)]
use cerebellum_computer::app_state::picture_text::{read_picture_text_with, PictureTextPasses};
use cerebellum_computer::app_state::source::{
    AppStateSource, RawAppState, RereadTiming, ShellReread,
};
use cerebellum_computer::dispatch::RestoreStatus;
use cerebellum_computer::platform::ProcessGrant;
use tokio::sync::Semaphore;

use super::{fronting, quarantine::CallWork, ParsedReadState};
use crate::computer_capability::call::DesktopCall;
use crate::computer_capability::picture_slot::{set_picture_text, PICTURE_TEXT};
#[cfg(test)]
use crate::TerminalArbiter;
use cerebellum_core::reply_notes::RESULT_BIND;
use cerebellum_permissions::cancel_handle::CancelHandle;

const MAX_RECOGNITION_TIME: Duration = Duration::from_millis(500);
const PUBLICATION_MARGIN: Duration = Duration::from_millis(50);
static PICTURE_TEXT_PERMIT: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(1)));

#[cfg(test)]
#[derive(Default)]
pub(crate) struct PictureTextWorkerTest {
    pub(crate) job: PictureTextJobTest,
    pub(crate) now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    pub(crate) sleep: Option<Arc<dyn Fn(Duration) + Send + Sync>>,
    pub(crate) capture: RefCell<Option<WindowImageCapture>>,
    pub(crate) prepare_background: bool,
    /// Mark the read's fronting hooks so a restore that is not a picture
    /// read's is decided inline on the bracket thread, as on Windows.
    pub(crate) restore_inline: bool,
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct PictureTextJobTest {
    pub(crate) permit: Arc<Semaphore>,
    pub(crate) passes: Option<Arc<dyn PictureTextPasses>>,
    pub(crate) recorder: Arc<PictureTextTestRecorder>,
}

#[cfg(test)]
impl Default for PictureTextJobTest {
    fn default() -> Self {
        Self {
            permit: Arc::new(Semaphore::new(1)),
            passes: None,
            recorder: Arc::default(),
        }
    }
}

#[cfg(test)]
pub(super) struct SyntheticCapture(pub WindowImageCapture, pub Arc<PictureTextTestRecorder>);

#[cfg(test)]
type ObserveFacts = dyn Fn(&PictureTextFacts) + Send + Sync;

#[cfg(test)]
#[derive(Default)]
pub(crate) struct PictureTextTestRecorder {
    pub(crate) submitted: AtomicUsize,
    pub(crate) captures: AtomicUsize,
    pub(crate) observe: Option<Box<ObserveFacts>>,
    timing: RecognitionTimingTest,
}

#[cfg(test)]
#[derive(Default)]
struct RecognitionTimingTest {
    now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    admitted: std::sync::Mutex<Vec<String>>,
    submitted_at: std::sync::Mutex<Vec<(Instant, Instant)>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    published_at: std::sync::Mutex<Vec<Instant>>,
    before_publication: std::sync::Mutex<Option<PublicationPause>>,
}

#[cfg(test)]
struct PublicationPause {
    ready: tokio::sync::oneshot::Sender<()>,
    resume: tokio::sync::oneshot::Receiver<()>,
}

pub(super) fn route_allows_picture_text(
    parsed: &ParsedReadState,
    linux_read: bool,
    image_permission_live: bool,
) -> bool {
    !linux_read
        && image_permission_live
        && parsed.include_image
        && parsed.zoom.is_none()
        && parsed.role_filter.is_empty()
        && parsed.text_filter.is_none()
        && PICTURE_TEXT.try_with(|_| ()).is_ok()
        && RESULT_BIND
            .try_with(|bind| {
                bind.as_ref().is_some_and(|(tool, facts)| {
                    tool == cerebellum_core::reply_notes::COMPUTER_USE
                        && cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                            facts.consumer_capabilities(),
                        )
                })
            })
            .unwrap_or(false)
}

pub(super) fn reread_numbered_shell(
    raw: &mut RawAppState,
    source: &dyn AppStateSource,
    grant: &ProcessGrant,
    timing: RereadTiming<'_>,
    work: &CallWork,
    cancel: &CancelHandle,
    sleep: impl FnOnce(Duration),
) -> Option<u32> {
    let now = timing.now;
    let call_end = timing.call_end;
    let mut number = None;
    let reports = raw.reread_shell_windows_reporting(source, grant, timing, |delay, root| {
        if work.stopped() {
            return false;
        }
        let wait_end = now() + delay;
        if wait_end >= call_end {
            return false;
        }
        if let Some(root) = root {
            let bound = wait_end.min(call_end).min(work.dispatch_deadline());
            number = observe_during_wait(wait_end, bound, now, sleep, || {
                if work.stopped() || cancel.is_cancelled() {
                    return None;
                }
                source.element_window_number_until(grant, &root.handle, bound)
            });
        } else {
            sleep(delay);
        }
        !work.stopped()
    });
    match reports.as_slice() {
        [ShellReread {
            complete: true,
            same_element: true,
            still_shell: true,
            before_cutoff: true,
            ..
        }] => number,
        _ => None,
    }
}

fn observe_during_wait(
    wait_end: Instant,
    bound: Instant,
    now: &dyn Fn() -> Instant,
    sleep: impl FnOnce(Duration),
    observe: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    let mut observed_at = now();
    let mut number = None;
    if observed_at < bound {
        number = observe();
        observed_at = now();
    }
    // The number query spends the existing retry wait; it does not start a new one.
    let left = wait_end.saturating_duration_since(observed_at);
    if !left.is_zero() {
        sleep(left);
    }
    number.filter(|&number| number != 0 && observed_at < bound)
}

pub(in crate::computer_capability) fn released_picture_is_eligible(
    image: &ReleasedImage,
    retained_window_number: u32,
    end: Option<&fronting::HookedEnd>,
    background_fronting: Option<fronting::Fronting>,
) -> bool {
    if retained_window_number == 0 || image.window_id.parse::<u32>() != Ok(retained_window_number) {
        return false;
    }
    // The fallback's report can describe restoration before cleanup is done.
    // Only the background picture taken without a fallback qualifies.
    if background_fronting.is_some() {
        return false;
    }
    let bad_restore = |restore| {
        matches!(
            restore,
            RestoreStatus::Failed { .. } | RestoreStatus::SkippedPerson { .. }
        )
    };
    end.is_none_or(|end| {
        end.refusal.is_none()
            && end
                .report
                .as_ref()
                .is_none_or(|report| !bad_restore(report.restore))
            && end.decided.is_none_or(|decision| {
                !bad_restore(decision.restore) && !decision.person_input_during_fronting
            })
            && matches!(end.finished, None | Some((None, false)))
            && end
                .cell
                .as_ref()
                .is_none_or(|cell| cell.picture_restore_is_quiescent())
    })
}

#[derive(Clone)]
struct StopContext {
    terminal: Option<Weak<dyn DesktopCall>>,
    cancel: CancelHandle,
    deadline: Instant,
    latch: Arc<AtomicBool>,
    #[cfg(test)]
    now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
}

impl StopContext {
    fn keep_going(&self) -> bool {
        if self.latch.load(Ordering::Acquire) {
            return false;
        }
        #[cfg(test)]
        let now = self.now.as_deref().map_or_else(Instant::now, |now| now());
        #[cfg(not(test))]
        let now = Instant::now();
        now < self.deadline && !request_stopped(self.terminal.as_ref(), &self.cancel)
    }
}

fn request_stopped(terminal: Option<&Weak<dyn DesktopCall>>, cancel: &CancelHandle) -> bool {
    cancel.is_cancelled()
        || terminal.is_some_and(|terminal| terminal.upgrade().is_none_or(|t| t.stopped()))
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn recognition_deadline(now: Instant, dispatch_deadline: Instant) -> Option<Instant> {
    let publication_end = dispatch_deadline.checked_sub(PUBLICATION_MARGIN)?;
    (now < publication_end).then(|| publication_end.min(now + MAX_RECOGNITION_TIME))
}

/// Try to publish rows for the already authorized, registered picture. Before
/// calling, prove the picture eligible and finish any temporary foreground switch
/// and required restoration.
pub(in crate::computer_capability) async fn supplement_released_picture(
    image: &ReleasedImage,
    image_id: String,
    dispatch_deadline: Instant,
    terminal: Option<&Arc<dyn DesktopCall>>,
    cancel: &CancelHandle,
    #[cfg(test)] fixture: Option<PictureTextJobTest>,
) {
    #[cfg(test)]
    let recorder = fixture
        .as_ref()
        .map(|fixture| Arc::clone(&fixture.recorder));
    #[cfg(test)]
    let clock = recorder
        .as_ref()
        .and_then(|recorder| recorder.timing.now.clone());
    #[cfg(test)]
    let now = || clock.as_deref().map_or_else(Instant::now, |now| now());
    #[cfg(not(test))]
    let now = Instant::now;
    let weak_terminal = terminal.map(Arc::downgrade);
    if recognition_deadline(now(), dispatch_deadline).is_none()
        || request_stopped(weak_terminal.as_ref(), cancel)
        || PICTURE_TEXT.try_with(|_| ()).is_err()
    {
        return;
    }
    #[cfg(test)]
    if let Some(recorder) = &recorder {
        recorder
            .timing
            .admitted
            .lock()
            .unwrap()
            .push(image_id.clone());
    }
    #[cfg(test)]
    let permit_pool = fixture
        .as_ref()
        .map_or_else(|| &*PICTURE_TEXT_PERMIT, |fixture| &fixture.permit);
    #[cfg(not(test))]
    let permit_pool = &*PICTURE_TEXT_PERMIT;
    let Ok(permit) = Arc::clone(permit_pool).try_acquire_owned() else {
        return;
    };
    let Some(input) = PictureTextInput::from_released(image) else {
        return;
    };
    #[cfg(test)]
    let passes = fixture.and_then(|fixture| fixture.passes);
    let watch = terminal.map(|terminal| terminal.watch_reply());
    let submitted_at = now();
    let Some(deadline) = recognition_deadline(submitted_at, dispatch_deadline) else {
        return;
    };
    let stop = StopContext {
        terminal: weak_terminal,
        cancel: cancel.clone(),
        deadline,
        latch: Arc::default(),
        #[cfg(test)]
        now: clock,
    };
    if !stop.keep_going() {
        return;
    }
    let _stop_on_drop = StopOnDrop(stop.latch.clone());
    let worker_stop = stop.clone();
    #[cfg(test)]
    let worker_recorder = recorder.clone();
    #[cfg(test)]
    if let Some(recorder) = &worker_recorder {
        recorder.submitted.fetch_add(1, Ordering::Relaxed);
        recorder
            .timing
            .submitted_at
            .lock()
            .unwrap()
            .push((submitted_at, deadline));
    }
    let job = tokio::task::spawn_blocking(move || {
        // The permit follows the blocking job, not the optional wait for it.
        let _permit = permit;
        recognize(
            input,
            || worker_stop.keep_going(),
            #[cfg(test)]
            passes.as_deref(),
            #[cfg(test)]
            worker_recorder.as_deref(),
        )
    });
    let terminal_chosen = async {
        match watch {
            Some(watch) => {
                let _ = watch.await;
            }
            None => pending().await,
        }
    };
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        _ = terminal_chosen => return,
        _ = tokio::time::sleep_until(deadline.into()) => return,
        result = job => result,
    };
    if let Ok(Some(rows)) = result {
        #[cfg(test)]
        {
            let pause = recorder
                .as_ref()
                .and_then(|recorder| recorder.timing.before_publication.lock().unwrap().take());
            if let Some(PublicationPause { ready, resume }) = pause {
                let _ = ready.send(());
                let _ = resume.await;
            }
        }
        if stop.keep_going() {
            set_picture_text(image_id, rows);
            #[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
            if let Some(recorder) = &recorder {
                let published_at = Instant::now();
                recorder
                    .timing
                    .published_at
                    .lock()
                    .unwrap()
                    .push(published_at);
            }
        }
    }
}

fn recognize(
    input: PictureTextInput,
    keep_going: impl Fn() -> bool,
    #[cfg(test)] passes: Option<&dyn PictureTextPasses>,
    #[cfg(test)] recorder: Option<&PictureTextTestRecorder>,
) -> Option<PictureTextRows> {
    if !keep_going() {
        return None;
    }
    let picture = input.decode()?;
    if !keep_going() {
        return None;
    }
    let facts = read_facts(
        &picture,
        &keep_going,
        #[cfg(test)]
        passes,
    );
    #[cfg(test)]
    if let Some(observe) = recorder.and_then(|recorder| recorder.observe.as_deref()) {
        observe(&facts);
    }
    let rows = PictureTextRows::from_facts(facts, picture.width, picture.height);
    (!rows.rows().is_empty()).then_some(rows)
}

fn read_facts(
    picture: &DecodedPicture,
    keep_going: &dyn Fn() -> bool,
    #[cfg(test)] passes: Option<&dyn PictureTextPasses>,
) -> PictureTextFacts {
    let DecodedPicture {
        bgra,
        width,
        height,
    } = picture;
    #[cfg(test)]
    if let Some(passes) = passes {
        return read_picture_text_with(passes, bgra, *width, *height, keep_going);
    }
    read_picture_text(bgra, *width, *height, keep_going)
}

#[cfg(all(test, target_os = "linux"))]
#[path = "picture_text/tests.rs"]
mod custody_tests;

#[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
#[path = "picture_text/native_tests.rs"]
mod native_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_capability::picture_slot::{
        PictureTextDelivery, PictureTextReceipt, PictureTextReceiptCell, PictureTextSlot,
    };
    use cerebellum_computer::app_state::image::ImageMapping;
    use cerebellum_computer::app_state::picture_text::{
        OutlinePass, Pass, RawLine, RawLineGeometry, RawRect, TextPass,
    };
    use std::future::Future;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{mpsc, Mutex};
    use tokio::sync::oneshot;

    pub(super) const IMAGE_ID: &str = "fixture-picture";

    pub(super) fn released_picture() -> ReleasedImage {
        let mut jpeg = Vec::new();
        jpeg_encoder::Encoder::new(&mut jpeg, 90)
            .encode(&[255; 8 * 8 * 3], 8, 8, jpeg_encoder::ColorType::Rgb)
            .unwrap();
        ReleasedImage {
            window_id: "42".into(),
            window_frame: [0.0, 0.0, 8.0, 8.0],
            jpeg,
            width_px: 8,
            height_px: 8,
            mapping: ImageMapping::for_window((0.0, 0.0), (8.0, 8.0), (8, 8), (8, 8)).unwrap(),
        }
    }

    struct HeldText {
        entered: oneshot::Sender<()>,
        resume: mpsc::Receiver<()>,
    }

    #[derive(Default)]
    pub(super) struct Passes {
        held: Mutex<Option<HeldText>>,
        text_calls: AtomicUsize,
        outline_calls: AtomicUsize,
        panic_in_text: bool,
    }

    impl Passes {
        pub(super) fn held() -> (Self, oneshot::Receiver<()>, mpsc::Sender<()>) {
            let (entered, entry) = oneshot::channel();
            let (release, resume) = mpsc::channel();
            (
                Self {
                    held: Mutex::new(Some(HeldText { entered, resume })),
                    ..Self::default()
                },
                entry,
                release,
            )
        }

        pub(super) fn calls(&self) -> (usize, usize) {
            (
                self.text_calls.load(Ordering::Relaxed),
                self.outline_calls.load(Ordering::Relaxed),
            )
        }
    }

    impl PictureTextPasses for Passes {
        fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass> {
            assert!(PICTURE_TEXT.try_with(|_| ()).is_err());
            assert_eq!((width, height, bgra.len()), (8, 8, 256));
            assert!(bgra.iter().all(|&byte| byte == 255));
            self.text_calls.fetch_add(1, Ordering::Relaxed);
            assert!(!self.panic_in_text, "fixture pass panic");
            let held = self.held.lock().unwrap().take();
            if let Some(HeldText { entered, resume }) = held {
                let _ = entered.send(());
                let _ = resume.recv_timeout(crate::test_support::HANG_GUARD);
            }
            Pass::Completed(TextPass {
                lines: vec![RawLine {
                    label: "Save copy".into(),
                    geometry: RawLineGeometry::WindowsWords(vec![RawRect {
                        x: 1.0,
                        y: 1.0,
                        width: 3.0,
                        height: 2.0,
                    }]),
                }],
                offered_over_cap: true,
                oversized_labels_skipped: 0,
                text_angle_deg: None,
            })
        }

        fn outlines(&self, _: &[u8], _: u32, _: u32) -> OutlinePass {
            self.outline_calls.fetch_add(1, Ordering::Relaxed);
            OutlinePass::NotRun
        }
    }

    struct Fixture {
        image: ReleasedImage,
        permit: Arc<Semaphore>,
        passes: Arc<Passes>,
        recorder: Arc<PictureTextTestRecorder>,
        observed: Arc<AtomicUsize>,
        cancel: CancelHandle,
    }

    impl Fixture {
        fn new(passes: Passes) -> Self {
            let observed = Arc::new(AtomicUsize::new(0));
            let count = observed.clone();
            Self {
                image: released_picture(),
                permit: Arc::new(Semaphore::new(1)),
                passes: Arc::new(passes),
                recorder: Arc::new(PictureTextTestRecorder {
                    observe: Some(Box::new(move |facts| {
                        if let Pass::Completed(text) = &facts.text {
                            count.store(text.lines.len(), Ordering::Relaxed);
                        }
                    })),
                    ..Default::default()
                }),
                observed,
                cancel: CancelHandle::pending(),
            }
        }

        async fn run(&self, end: Instant, terminal: Option<&Arc<dyn DesktopCall>>) {
            supplement_released_picture(
                &self.image,
                IMAGE_ID.into(),
                end,
                terminal,
                &self.cancel,
                Some(PictureTextJobTest {
                    permit: self.permit.clone(),
                    passes: Some(self.passes.clone()),
                    recorder: self.recorder.clone(),
                }),
            )
            .await;
        }
    }

    fn dispatch_end() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    pub(super) fn assert_slot_empty() {
        PICTURE_TEXT.with(|slot| {
            assert!(slot.supplement.borrow().is_none());
            assert!(slot.receipt.get().is_none());
        });
    }

    pub(super) fn returns_now(future: impl Future<Output = ()>) -> bool {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        std::pin::pin!(future).poll(&mut context).is_ready()
    }

    #[test]
    fn receipt_is_shared_once_within_its_own_result_scope() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<PictureTextReceiptCell>();

        let slot = PictureTextSlot::default();
        let observer = slot.receipt.clone();
        let next = PictureTextSlot::default();
        assert!(observer.get().is_none());
        assert!(slot
            .receipt
            .set(PictureTextReceipt::new(
                7,
                IMAGE_ID.into(),
                [11; 32],
                PictureTextDelivery::Direct {
                    part_id: "part".into(),
                    data_sha256: [17; 32],
                },
            ))
            .is_ok());
        let observed = observer.get().unwrap();
        assert_eq!(observed.original_len, 7);
        assert_eq!(observed.image_id, IMAGE_ID);
        assert_eq!(observed.state_text_sha256, [11; 32]);
        let PictureTextDelivery::Direct {
            part_id,
            data_sha256,
        } = &observed.delivery
        else {
            panic!("expected direct delivery");
        };
        assert_eq!(part_id, "part");
        assert_eq!(*data_sha256, [17; 32]);
        let Err(refused) = slot.receipt.set(PictureTextReceipt::new(
            7,
            IMAGE_ID.into(),
            [11; 32],
            PictureTextDelivery::Program {
                handle_sha256: [23; 32],
            },
        )) else {
            panic!("published receipt was overwritten");
        };
        assert!(
            matches!(refused.delivery, PictureTextDelivery::Program { handle_sha256 } if handle_sha256 == [23; 32])
        );
        assert!(next.receipt.get().is_none());
    }

    #[tokio::test]
    async fn only_the_awaiting_caller_sets_the_picture_rows() {
        let fixture = Fixture::new(Passes::default());
        fixture.run(dispatch_end(), None).await;
        assert_eq!(fixture.passes.text_calls.load(Ordering::Relaxed), 0);
        assert_eq!(fixture.recorder.submitted.load(Ordering::Relaxed), 0);

        PICTURE_TEXT
            .scope(PictureTextSlot::default(), async {
                assert_slot_empty();
                fixture.run(dispatch_end(), None).await;
                PICTURE_TEXT.with(|slot| {
                    let rows = slot.supplement.borrow();
                    let supplement = rows.as_ref().unwrap();
                    assert_eq!(supplement.image_id, IMAGE_ID);
                    assert!(supplement.rows.omitted());
                    let [row] = supplement.rows.rows() else {
                        panic!("expected one picture row");
                    };
                    assert_eq!(row.label(), "Save copy");
                    assert_eq!(row.bounds(), (1, 1, 3, 4));
                    assert!(slot.receipt.get().is_none());
                });
            })
            .await;
        assert_eq!(fixture.passes.text_calls.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.passes.outline_calls.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.recorder.submitted.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.observed.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.permit.available_permits(), 1);
    }

    #[tokio::test]
    async fn invalid_input_exhausted_budget_and_panicking_pass_leave_no_rows() {
        let mut fixture = Fixture::new(Passes {
            panic_in_text: true,
            ..Passes::default()
        });
        let jpeg = fixture.image.jpeg.clone();
        fixture.image.jpeg.truncate(jpeg.len() - 2);
        PICTURE_TEXT
            .scope(PictureTextSlot::default(), async {
                fixture.run(dispatch_end(), None).await;
                assert_slot_empty();
                fixture.image.jpeg = jpeg;
                fixture.run(Instant::now(), None).await;
                assert_slot_empty();
                assert_eq!(fixture.passes.text_calls.load(Ordering::Relaxed), 0);
                fixture.run(dispatch_end(), None).await;
                assert_slot_empty();
            })
            .await;
        assert_eq!(fixture.passes.text_calls.load(Ordering::Relaxed), 1);
        assert_eq!(fixture.passes.outline_calls.load(Ordering::Relaxed), 0);
        // On a slow computer the wait ends at its deadline while the pass still
        // panics; the permit comes back only after that.
        let _permit =
            tokio::time::timeout(crate::test_support::HANG_GUARD, fixture.permit.acquire())
                .await
                .unwrap()
                .unwrap();
    }

    enum EndWait {
        Cancel,
        TerminalChoice,
        Expiry,
        Drop,
    }

    async fn end_wait_while_text_is_held(end: EndWait) {
        let (passes, entry, release) = Passes::held();
        let fixture = Fixture::new(passes);
        let terminal = matches!(end, EndWait::TerminalChoice).then(|| {
            Arc::new(TerminalArbiter::new(
                crate::Frame::build_with_version(
                    crate::PROTOCOL_VERSION,
                    subc_protocol::FrameType::Request,
                    crate::wire::control_flags(),
                    1,
                    1,
                    1,
                    br#"{"name":"computer_use","arguments":{"action":"read_state"}}"#.to_vec(),
                )
                .unwrap(),
            ))
        });
        PICTURE_TEXT
            .scope(PictureTextSlot::default(), async {
                let call = terminal.clone().map(|call| call as Arc<dyn DesktopCall>);
                let mut waiting = Box::pin(fixture.run(dispatch_end(), call.as_ref()));
                tokio::select! {
                    result = entry => result.unwrap(),
                    () = &mut waiting => panic!("caller returned before the pass started"),
                }
                assert_slot_empty();
                assert_eq!(fixture.permit.available_permits(), 0);
                assert!(returns_now(fixture.run(dispatch_end(), None)));
                assert_eq!(fixture.recorder.timing.admitted.lock().unwrap().len(), 2);
                assert_eq!(fixture.recorder.submitted.load(Ordering::Relaxed), 1);
                assert_eq!(fixture.passes.calls(), (1, 0));

                match end {
                    EndWait::Cancel => fixture.cancel.cancel(),
                    EndWait::TerminalChoice => {
                        assert!(terminal
                            .as_ref()
                            .unwrap()
                            .stop(crate::TerminalCause::Draining));
                        assert!(!fixture.cancel.is_cancelled());
                    }
                    EndWait::Expiry => {
                        tokio::time::advance(MAX_RECOGNITION_TIME + Duration::from_secs(1)).await;
                    }
                    EndWait::Drop => {}
                }
                if !matches!(end, EndWait::Drop) {
                    assert!(returns_now(waiting.as_mut()));
                }
                drop(waiting);
                assert_slot_empty();
                assert_eq!(fixture.permit.available_permits(), 0);
                release.send(()).unwrap();
                let _drained = fixture.permit.acquire().await.unwrap();
                assert_eq!(fixture.passes.outline_calls.load(Ordering::Relaxed), 0);
                assert_slot_empty();
            })
            .await;
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_ends_the_wait_but_does_not_release_the_workers_permit() {
        end_wait_while_text_is_held(EndWait::Cancel).await;
    }

    #[tokio::test(start_paused = true)]
    async fn managed_terminal_choice_wakes_the_caller_without_a_cancel_signal() {
        end_wait_while_text_is_held(EndWait::TerminalChoice).await;
    }

    #[tokio::test(start_paused = true)]
    async fn expiry_ends_the_wait_and_latches_out_the_outline_pass() {
        end_wait_while_text_is_held(EndWait::Expiry).await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_future_latches_out_the_outline_pass() {
        end_wait_while_text_is_held(EndWait::Drop).await;
    }
}
