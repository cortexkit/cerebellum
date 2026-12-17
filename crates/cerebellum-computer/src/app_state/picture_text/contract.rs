/// Raw facts from the separate text and outline passes, before validation.
pub struct PictureTextFacts {
    pub text: Pass<TextPass>,
    pub outlines: OutlinePass,
}

pub enum Pass<T> {
    /// A successful pass can return no observations.
    Completed(T),
    Unavailable,
}

pub enum OutlinePass {
    Completed(Vec<RawQuad>),
    Failed,
    NotRun,
}

pub struct TextPass {
    pub lines: Vec<RawLine>,
    pub offered_over_cap: bool,
    pub oversized_labels_skipped: u32,
    /// Windows OCR's clockwise overlay angle in degrees around the image center.
    pub text_angle_deg: Option<f64>,
}

pub struct RawLine {
    pub label: String,
    pub geometry: RawLineGeometry,
}

pub enum RawLineGeometry {
    MacQuad(RawQuad),
    WindowsWords(Vec<RawRect>),
}

/// Vision's named corners as normalized `(x, y)` points with a bottom-left
/// origin. Traverse TL → TR → BR → BL, preserving each corner's identity
/// when converting to top-left pixels.
pub struct RawQuad {
    pub top_left: (f64, f64),
    pub top_right: (f64, f64),
    pub bottom_right: (f64, f64),
    pub bottom_left: (f64, f64),
}

/// An unvalidated Windows word rectangle in top-left pixels.
pub struct RawRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    test,
    feature = "test-support"
))]
pub trait PictureTextPasses: Send + Sync {
    fn text(&self, bgra: &[u8], width: u32, height: u32) -> Pass<TextPass>;
    fn outlines(&self, bgra: &[u8], width: u32, height: u32) -> OutlinePass;
}

#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    test,
    feature = "test-support"
))]
pub fn read_picture_text_with(
    passes: &dyn PictureTextPasses,
    bgra: &[u8],
    width: u32,
    height: u32,
    keep_going: &dyn Fn() -> bool,
) -> PictureTextFacts {
    if !keep_going() {
        return PictureTextFacts {
            text: Pass::Unavailable,
            outlines: OutlinePass::NotRun,
        };
    }

    let text = passes.text(bgra, width, height);
    let outlines = if keep_going() {
        passes.outlines(bgra, width, height)
    } else {
        OutlinePass::NotRun
    };
    PictureTextFacts { text, outlines }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{mpsc, Mutex};
    use std::thread;
    use std::time::Duration;

    use crate::app_state::picture_text::{
        read_picture_text_with, OutlinePass, Pass, PictureTextPasses, TextPass,
    };

    const HARNESS_TIMEOUT: Duration = Duration::from_secs(10);

    struct HeldText {
        entered: mpsc::Sender<()>,
        release: Mutex<mpsc::Receiver<()>>,
        outline_calls: AtomicUsize,
    }

    impl PictureTextPasses for HeldText {
        fn text(&self, _bgra: &[u8], _width: u32, _height: u32) -> Pass<TextPass> {
            self.entered.send(()).expect("report text pass entry");
            self.release
                .lock()
                .unwrap()
                .recv_timeout(HARNESS_TIMEOUT)
                .expect("release held text pass");
            Pass::Completed(TextPass {
                lines: Vec::new(),
                offered_over_cap: false,
                oversized_labels_skipped: 0,
                text_angle_deg: None,
            })
        }

        fn outlines(&self, _bgra: &[u8], _width: u32, _height: u32) -> OutlinePass {
            self.outline_calls.fetch_add(1, Ordering::Relaxed);
            OutlinePass::Completed(Vec::new())
        }
    }

    #[test]
    fn checks_stop_and_expiry_again_after_held_text() {
        const DEADLINE_MS: u64 = 500;
        for (stop, expires) in [(true, false), (false, true), (false, false)] {
            let stopped = AtomicBool::new(false);
            let elapsed_ms = AtomicU64::new(0);
            let (entered, wait_for_text) = mpsc::channel();
            let (release_text, release) = mpsc::channel();
            let passes = HeldText {
                entered,
                release: Mutex::new(release),
                outline_calls: AtomicUsize::new(0),
            };
            let facts = thread::scope(|scope| {
                let worker = scope.spawn(|| {
                    read_picture_text_with(&passes, &[0; 4], 1, 1, &|| {
                        !stopped.load(Ordering::Relaxed)
                            && elapsed_ms.load(Ordering::Relaxed) < DEADLINE_MS
                    })
                });
                wait_for_text
                    .recv_timeout(HARNESS_TIMEOUT)
                    .expect("text pass started before the call changes");
                stopped.store(stop, Ordering::Relaxed);
                if expires {
                    elapsed_ms.store(DEADLINE_MS, Ordering::Relaxed);
                }
                release_text.send(()).expect("text pass still held");
                worker.join().unwrap()
            });

            assert!(matches!(facts.text, Pass::Completed(pass) if pass.lines.is_empty()));
            if stop || expires {
                assert_eq!(passes.outline_calls.load(Ordering::Relaxed), 0);
                assert!(matches!(facts.outlines, OutlinePass::NotRun));
            } else {
                assert_eq!(passes.outline_calls.load(Ordering::Relaxed), 1);
                assert!(
                    matches!(facts.outlines, OutlinePass::Completed(quads) if quads.is_empty())
                );
            }
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    #[test]
    fn without_native_reader_returns_no_facts() {
        let facts = crate::app_state::picture_text::read_picture_text(&[], 1, 1, &|| {
            panic!("no passes to gate")
        });
        assert!(matches!(facts.text, Pass::Unavailable));
        assert!(matches!(facts.outlines, OutlinePass::NotRun));
    }
}
