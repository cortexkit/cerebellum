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
use tokio::sync::Semaphore;

use crate::tool_result::{set_picture_text, PICTURE_TEXT};
use crate::{CancelHandle, TerminalArbiter};

const MAX_RECOGNITION_TIME: Duration = Duration::from_millis(500);
const PUBLICATION_MARGIN: Duration = Duration::from_millis(50);
static PICTURE_TEXT_PERMIT: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(1)));

#[cfg(test)]
pub(crate) struct PictureTextWorkerTest {
    pub(crate) permit: Arc<Semaphore>,
    pub(crate) passes: Option<Arc<dyn PictureTextPasses>>,
    pub(crate) recorder: Arc<PictureTextTestRecorder>,
    pub(crate) now: Option<Arc<dyn Fn() -> Instant + Send + Sync>>,
    pub(crate) sleep: Option<Arc<dyn Fn(Duration) + Send + Sync>>,
    pub(crate) capture: RefCell<Option<WindowImageCapture>>,
}

#[cfg(test)]
impl Default for PictureTextWorkerTest {
    fn default() -> Self {
        Self {
            permit: Arc::new(Semaphore::new(1)),
            passes: None,
            recorder: Arc::default(),
            now: None,
            sleep: None,
            capture: RefCell::default(),
        }
    }
}

#[cfg(test)]
type ObserveFacts = dyn Fn(&PictureTextFacts) + Send + Sync;

#[cfg(test)]
#[derive(Default)]
pub(crate) struct PictureTextTestRecorder {
    pub(crate) submitted: AtomicUsize,
    pub(crate) observe: Option<Box<ObserveFacts>>,
}

#[derive(Clone)]
struct StopContext {
    terminal: Option<Weak<TerminalArbiter>>,
    cancel: CancelHandle,
    deadline: Instant,
    latch: Arc<AtomicBool>,
}

impl StopContext {
    fn keep_going(&self) -> bool {
        !self.latch.load(Ordering::Acquire)
            && Instant::now() < self.deadline
            && !request_stopped(self.terminal.as_ref(), &self.cancel)
    }
}

fn request_stopped(terminal: Option<&Weak<TerminalArbiter>>, cancel: &CancelHandle) -> bool {
    cancel.is_cancelled()
        || terminal.is_some_and(|terminal| terminal.upgrade().is_none_or(|t| t.gate.stopped()))
}

struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Try to publish rows for the already authorized, registered picture. Before
/// calling, prove the picture eligible and finish any temporary foreground switch
/// and required restoration.
pub(super) async fn supplement_released_picture(
    image: &ReleasedImage,
    image_id: String,
    dispatch_deadline: Instant,
    terminal: Option<&Arc<TerminalArbiter>>,
    cancel: &CancelHandle,
    #[cfg(test)] fixture: Option<PictureTextWorkerTest>,
) {
    let Some(publication_end) = dispatch_deadline.checked_sub(PUBLICATION_MARGIN) else {
        return;
    };
    let weak_terminal = terminal.map(Arc::downgrade);
    if Instant::now() >= publication_end
        || request_stopped(weak_terminal.as_ref(), cancel)
        || PICTURE_TEXT.try_with(|_| ()).is_err()
    {
        return;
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
    let (passes, recorder) = fixture.map_or((None, None), |fixture| {
        (fixture.passes, Some(fixture.recorder))
    });
    let watch = terminal.map(|terminal| terminal.watch_reply());
    let deadline = publication_end.min(Instant::now() + MAX_RECOGNITION_TIME);
    let stop = StopContext {
        terminal: weak_terminal,
        cancel: cancel.clone(),
        deadline,
        latch: Arc::default(),
    };
    if !stop.keep_going() {
        return;
    }
    let _stop_on_drop = StopOnDrop(stop.latch.clone());
    let worker_stop = stop.clone();
    #[cfg(test)]
    if let Some(recorder) = &recorder {
        recorder.submitted.fetch_add(1, Ordering::Relaxed);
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
            recorder.as_deref(),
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
        if stop.keep_going() {
            set_picture_text(image_id, rows);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tool_result::{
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

    const IMAGE_ID: &str = "fixture-picture";

    fn released_picture() -> ReleasedImage {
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
    struct Passes {
        held: Mutex<Option<HeldText>>,
        text_calls: AtomicUsize,
        outline_calls: AtomicUsize,
        panic_in_text: bool,
    }

    impl PictureTextPasses for Passes {
        fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass> {
            assert!(PICTURE_TEXT.try_with(|_| ()).is_err());
            assert_eq!((width, height, bgra.len()), (8, 8, 256));
            self.text_calls.fetch_add(1, Ordering::Relaxed);
            assert!(!self.panic_in_text, "fixture pass panic");
            let held = self.held.lock().unwrap().take();
            if let Some(HeldText { entered, resume }) = held {
                let _ = entered.send(());
                let _ = resume.recv();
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

        async fn run(&self, end: Instant, terminal: Option<&Arc<TerminalArbiter>>) {
            supplement_released_picture(
                &self.image,
                IMAGE_ID.into(),
                end,
                terminal,
                &self.cancel,
                Some(PictureTextWorkerTest {
                    permit: self.permit.clone(),
                    passes: Some(self.passes.clone()),
                    recorder: self.recorder.clone(),
                    ..Default::default()
                }),
            )
            .await;
        }
    }

    fn dispatch_end() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    fn assert_slot_empty() {
        PICTURE_TEXT.with(|slot| {
            assert!(slot.supplement.borrow().is_none());
            assert!(slot.receipt.get().is_none());
        });
    }

    fn returns_now(future: impl Future<Output = ()>) -> bool {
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
            .set(PictureTextReceipt {
                original_len: 7,
                image_id: IMAGE_ID.into(),
                state_text_sha256: [11; 32],
                delivery: PictureTextDelivery::Direct {
                    part_id: "part".into(),
                    data_sha256: [17; 32],
                },
            })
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
        let Err(refused) = slot.receipt.set(PictureTextReceipt {
            original_len: 7,
            image_id: IMAGE_ID.into(),
            state_text_sha256: [11; 32],
            delivery: PictureTextDelivery::Program {
                handle_sha256: [23; 32],
            },
        }) else {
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
        assert_eq!(fixture.permit.available_permits(), 1);
    }

    enum EndWait {
        Cancel,
        TerminalChoice,
        Expiry,
        Drop,
    }

    async fn end_wait_while_text_is_held(end: EndWait) {
        let (entered, entry) = oneshot::channel();
        let (release, resume) = mpsc::channel();
        let fixture = Fixture::new(Passes {
            held: Mutex::new(Some(HeldText { entered, resume })),
            ..Passes::default()
        });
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
                let mut waiting = Box::pin(fixture.run(dispatch_end(), terminal.as_ref()));
                tokio::select! {
                    result = entry => result.unwrap(),
                    () = &mut waiting => panic!("caller returned before the pass started"),
                }
                assert_slot_empty();
                assert_eq!(fixture.permit.available_permits(), 0);
                assert!(returns_now(fixture.run(dispatch_end(), None)));
                assert_eq!(fixture.passes.text_calls.load(Ordering::Relaxed), 1);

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
