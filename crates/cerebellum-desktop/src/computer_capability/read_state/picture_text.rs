//! Optional recognition after the ordinary read has released an eligible picture.

#[cfg(any(test, desktop_fixtures))]
use std::cell::RefCell;
use std::future::pending;
#[cfg(any(test, desktop_fixtures))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use cerebellum_computer::app_state::image::ReleasedImage;
#[cfg(any(test, desktop_fixtures))]
use cerebellum_computer::app_state::image::WindowImageCapture;
use cerebellum_computer::app_state::picture_text::{
    read_picture_text, DecodedPicture, PictureTextFacts, PictureTextInput, PictureTextRows,
};
#[cfg(any(test, desktop_fixtures))]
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
use cerebellum_core::reply_notes::RESULT_BIND;
use cerebellum_permissions::cancel_handle::CancelHandle;

pub const MAX_RECOGNITION_TIME: Duration = Duration::from_millis(500);
const PUBLICATION_MARGIN: Duration = Duration::from_millis(50);
static PICTURE_TEXT_PERMIT: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(1)));

#[cfg(any(test, desktop_fixtures))]
#[derive(Default)]
pub struct PictureTextWorkerTest {
    pub job: PictureTextJobTest,
    pub now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    pub sleep: Option<Arc<dyn Fn(Duration) + Send + Sync>>,
    pub capture: RefCell<Option<WindowImageCapture>>,
    pub prepare_background: bool,
    /// Mark the read's fronting hooks so a restore that is not a picture
    /// read's is decided inline on the bracket thread, as on Windows.
    pub restore_inline: bool,
}

#[cfg(any(test, desktop_fixtures))]
#[derive(Clone)]
pub struct PictureTextJobTest {
    pub permit: Arc<Semaphore>,
    pub passes: Option<Arc<dyn PictureTextPasses>>,
    pub recorder: Arc<PictureTextTestRecorder>,
}

#[cfg(any(test, desktop_fixtures))]
impl Default for PictureTextJobTest {
    fn default() -> Self {
        Self {
            permit: Arc::new(Semaphore::new(1)),
            passes: None,
            recorder: Arc::default(),
        }
    }
}

#[cfg(any(test, desktop_fixtures))]
pub struct SyntheticCapture(pub WindowImageCapture, pub Arc<PictureTextTestRecorder>);

#[cfg(any(test, desktop_fixtures))]
type ObserveFacts = dyn Fn(&PictureTextFacts) + Send + Sync;

#[cfg(any(test, desktop_fixtures))]
#[derive(Default)]
pub struct PictureTextTestRecorder {
    pub submitted: AtomicUsize,
    pub captures: AtomicUsize,
    pub observe: Option<Box<ObserveFacts>>,
    pub timing: RecognitionTimingTest,
}

#[cfg(any(test, desktop_fixtures))]
#[derive(Default)]
pub struct RecognitionTimingTest {
    pub now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    pub admitted: std::sync::Mutex<Vec<String>>,
    pub submitted_at: std::sync::Mutex<Vec<(Instant, Instant)>>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    pub published_at: std::sync::Mutex<Vec<Instant>>,
    pub before_publication: std::sync::Mutex<Option<PublicationPause>>,
}

#[cfg(any(test, desktop_fixtures))]
pub struct PublicationPause {
    pub ready: tokio::sync::oneshot::Sender<()>,
    pub resume: tokio::sync::oneshot::Receiver<()>,
}

pub fn route_allows_picture_text(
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

pub fn reread_numbered_shell(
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

pub fn observe_during_wait(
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

pub fn released_picture_is_eligible(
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
pub struct StopContext {
    terminal: Option<Weak<dyn DesktopCall>>,
    cancel: CancelHandle,
    deadline: Instant,
    latch: Arc<AtomicBool>,
    #[cfg(any(test, desktop_fixtures))]
    now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
}

impl StopContext {
    fn keep_going(&self) -> bool {
        if self.latch.load(Ordering::Acquire) {
            return false;
        }
        #[cfg(any(test, desktop_fixtures))]
        let now = self.now.as_deref().map_or_else(Instant::now, |now| now());
        #[cfg(not(any(test, desktop_fixtures)))]
        let now = Instant::now();
        now < self.deadline && !request_stopped(self.terminal.as_ref(), &self.cancel)
    }
}

#[cfg(any(test, desktop_fixtures))]
pub fn stop_is_clear(stop: &StopContext) -> bool {
    stop.keep_going()
}

#[cfg(any(test, desktop_fixtures))]
pub fn observe_stop(
    terminal: &Arc<dyn DesktopCall>,
    cancel: CancelHandle,
    deadline: Instant,
) -> StopContext {
    StopContext {
        terminal: Some(Arc::downgrade(terminal)),
        cancel,
        deadline,
        latch: Arc::default(),
        now: None,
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
pub async fn supplement_released_picture(
    image: &ReleasedImage,
    image_id: String,
    dispatch_deadline: Instant,
    terminal: Option<&Arc<dyn DesktopCall>>,
    cancel: &CancelHandle,
    #[cfg(any(test, desktop_fixtures))] fixture: Option<PictureTextJobTest>,
) {
    #[cfg(any(test, desktop_fixtures))]
    let recorder = fixture
        .as_ref()
        .map(|fixture| Arc::clone(&fixture.recorder));
    #[cfg(any(test, desktop_fixtures))]
    let clock = recorder
        .as_ref()
        .and_then(|recorder| recorder.timing.now.clone());
    #[cfg(any(test, desktop_fixtures))]
    let now = || clock.as_deref().map_or_else(Instant::now, |now| now());
    #[cfg(not(any(test, desktop_fixtures)))]
    let now = Instant::now;
    let weak_terminal = terminal.map(Arc::downgrade);
    if recognition_deadline(now(), dispatch_deadline).is_none()
        || request_stopped(weak_terminal.as_ref(), cancel)
        || PICTURE_TEXT.try_with(|_| ()).is_err()
    {
        return;
    }
    #[cfg(any(test, desktop_fixtures))]
    if let Some(recorder) = &recorder {
        recorder
            .timing
            .admitted
            .lock()
            .unwrap()
            .push(image_id.clone());
    }
    #[cfg(any(test, desktop_fixtures))]
    let permit_pool = fixture
        .as_ref()
        .map_or_else(|| &*PICTURE_TEXT_PERMIT, |fixture| &fixture.permit);
    #[cfg(not(any(test, desktop_fixtures)))]
    let permit_pool = &*PICTURE_TEXT_PERMIT;
    let Ok(permit) = Arc::clone(permit_pool).try_acquire_owned() else {
        return;
    };
    let Some(input) = PictureTextInput::from_released(image) else {
        return;
    };
    #[cfg(any(test, desktop_fixtures))]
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
        #[cfg(any(test, desktop_fixtures))]
        now: clock,
    };
    if !stop.keep_going() {
        return;
    }
    let _stop_on_drop = StopOnDrop(stop.latch.clone());
    let worker_stop = stop.clone();
    #[cfg(any(test, desktop_fixtures))]
    let worker_recorder = recorder.clone();
    #[cfg(any(test, desktop_fixtures))]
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
            #[cfg(any(test, desktop_fixtures))]
            passes.as_deref(),
            #[cfg(any(test, desktop_fixtures))]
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
        #[cfg(any(test, desktop_fixtures))]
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
            #[cfg(all(
                any(test, desktop_fixtures),
                any(target_os = "macos", target_os = "windows")
            ))]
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

pub fn recognize(
    input: PictureTextInput,
    keep_going: impl Fn() -> bool,
    #[cfg(any(test, desktop_fixtures))] passes: Option<&dyn PictureTextPasses>,
    #[cfg(any(test, desktop_fixtures))] recorder: Option<&PictureTextTestRecorder>,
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
        #[cfg(any(test, desktop_fixtures))]
        passes,
    );
    #[cfg(any(test, desktop_fixtures))]
    if let Some(observe) = recorder.and_then(|recorder| recorder.observe.as_deref()) {
        observe(&facts);
    }
    let rows = PictureTextRows::from_facts(facts, picture.width, picture.height);
    (!rows.rows().is_empty()).then_some(rows)
}

fn read_facts(
    picture: &DecodedPicture,
    keep_going: &dyn Fn() -> bool,
    #[cfg(any(test, desktop_fixtures))] passes: Option<&dyn PictureTextPasses>,
) -> PictureTextFacts {
    let DecodedPicture {
        bgra,
        width,
        height,
    } = picture;
    #[cfg(any(test, desktop_fixtures))]
    if let Some(passes) = passes {
        return read_picture_text_with(passes, bgra, *width, *height, keep_going);
    }
    read_picture_text(bgra, *width, *height, keep_going)
}

#[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
#[path = "picture_text/native_tests.rs"]
mod native_tests;

#[cfg(any(test, desktop_fixtures))]
pub(crate) mod tests {
    use super::*;
    #[cfg(test)]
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

    pub const IMAGE_ID: &str = "fixture-picture";

    pub fn released_picture() -> ReleasedImage {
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
    pub struct Passes {
        held: Mutex<Option<HeldText>>,
        text_calls: AtomicUsize,
        pub outline_calls: AtomicUsize,
        panic_in_text: bool,
    }

    impl Passes {
        pub fn held() -> (Self, oneshot::Receiver<()>, mpsc::Sender<()>) {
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

        pub fn calls(&self) -> (usize, usize) {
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

    pub struct Fixture {
        image: ReleasedImage,
        pub permit: Arc<Semaphore>,
        pub passes: Arc<Passes>,
        pub recorder: Arc<PictureTextTestRecorder>,
        #[cfg(test)]
        observed: Arc<AtomicUsize>,
        pub cancel: CancelHandle,
    }

    impl Fixture {
        pub fn new(passes: Passes) -> Self {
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
                #[cfg(test)]
                observed,
                cancel: CancelHandle::pending(),
            }
        }

        pub async fn run(&self, end: Instant, terminal: Option<&Arc<dyn DesktopCall>>) {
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

    pub fn dispatch_end() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    pub fn assert_slot_empty() {
        PICTURE_TEXT.with(|slot| {
            assert!(slot.supplement.borrow().is_none());
            assert!(slot.receipt.get().is_none());
        });
    }

    pub fn returns_now(future: impl Future<Output = ()>) -> bool {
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
}
