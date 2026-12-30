//! Opt-in acceptance of the native readers on generated, offscreen pictures.

use super::{
    supplement_released_picture, CancelHandle, PictureTextJobTest, PictureTextTestRecorder,
    ReleasedImage, MAX_RECOGNITION_TIME,
};
use crate::computer_capability::picture_slot::{
    PictureTextSlot, PictureTextSupplement, PICTURE_TEXT,
};
use cerebellum_computer::app_state::image::ImageMapping;
use cerebellum_computer::app_state::picture_text::{render_picture_text_suffix, OutlinePass, Pass};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::{runtime::Runtime, sync::Semaphore};

const WIDTH: u16 = 800;
const HEIGHT: u16 = 400;
const IMAGE_ID: &str = "fixture-picture";
const BASE: &str = "The window has no accessible content.";
const OUTER_BUDGET: Duration = Duration::from_secs(5);
const PERMIT_WAIT_LIMIT: Duration = Duration::from_secs(10);
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(1);

fn encode_picture(pixels: &[u8], color: jpeg_encoder::ColorType) -> ReleasedImage {
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 90)
        .encode(pixels, WIDTH, HEIGHT, color)
        .expect("encode the synthetic picture at JPEG quality 90");
    released_fixture(jpeg, u32::from(WIDTH), u32::from(HEIGHT))
}

fn released_fixture(jpeg: Vec<u8>, width: u32, height: u32) -> ReleasedImage {
    let captured = (u32::from(WIDTH), u32::from(HEIGHT));
    let (w, h) = (f64::from(WIDTH), f64::from(HEIGHT));
    ReleasedImage {
        window_id: "42".into(),
        window_frame: [0.0, 0.0, w, h],
        jpeg,
        width_px: width,
        height_px: height,
        mapping: ImageMapping::for_window((0.0, 0.0), (w, h), captured, (width, height)).unwrap(),
    }
}

#[cfg(target_os = "macos")]
fn save_copy_picture(outlined: bool) -> ReleasedImage {
    use resvg::{tiny_skia, usvg};

    let outline = if outlined {
        // The two-pixel stroke straddles the path; its outer edge is 240×58.
        r#"<rect x="421" y="161" width="238" height="56" stroke="black" stroke-width="2" fill="none"/>"#
    } else {
        ""
    };
    let svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH}" height="{HEIGHT}">
        <rect width="100%" height="100%" fill="white"/>{outline}
        <text x="540" y="189" text-anchor="middle" dominant-baseline="central"
            font-family="sans-serif" font-size="32" fill="black">Save copy</text>
        </svg>"#
    );
    // Load only a system face, not the operator's fonts or font configuration.
    let mut options = usvg::Options::default();
    let fonts = options.fontdb_mut();
    fonts
        .load_font_file("/System/Library/Fonts/Helvetica.ttc")
        .expect("load the macOS system Helvetica font");
    fonts.set_sans_serif_family("Helvetica");
    let tree = usvg::Tree::from_str(&svg, &options).expect("parse the synthetic SVG");
    let mut pixmap = tiny_skia::Pixmap::new(WIDTH.into(), HEIGHT.into()).unwrap();
    resvg::render(
        &tree,
        tiny_skia::Transform::identity(),
        &mut pixmap.as_mut(),
    );
    encode_picture(pixmap.data(), jpeg_encoder::ColorType::Rgba)
}

#[cfg(target_os = "windows")]
fn outlined_picture() -> ReleasedImage {
    let bgra =
        cerebellum_windows::picture_text_fixture_bgra().expect("draw the GDI memory fixture");
    encode_picture(&bgra, jpeg_encoder::ColorType::Bgra)
}

fn blank_picture() -> ReleasedImage {
    let white = vec![255; usize::from(WIDTH) * usize::from(HEIGHT) * 3];
    encode_picture(&white, jpeg_encoder::ColorType::Rgb)
}

#[cfg(target_os = "windows")]
#[test]
fn wic_picture_text_jpegs_satisfy_the_production_decoder() {
    use cerebellum_computer::app_state::picture_text::check_released_jpeg;

    let [full, half] = cerebellum_windows::picture_text_fixture_wic_jpegs()
        .expect("encode the synthetic fixture with the capture path's WIC encoder");
    for (jpeg, width, height) in [(full, 800, 400), (half, 400, 200)] {
        // Checks the first end-of-image marker, the 32-scan limit, strict decode and the dimensions.
        assert!(
            check_released_jpeg(&jpeg, width, height),
            "capture-path JPEG at {width}×{height} did not satisfy the production decoder"
        );
    }
}

struct FactRecord {
    recorded_at: Instant,
    text_lines: Option<usize>,
    outlines_completed: bool,
}

struct Attempt {
    name: &'static str,
    image_size: (u32, u32),
    facts: Option<FactRecord>,
    published: Option<PictureTextSupplement>,
    suffix: Option<String>,
    rendered_in: Option<Duration>,
}

impl Attempt {
    fn completed_facts(&self) -> &FactRecord {
        self.facts
            .as_ref()
            .filter(|facts| facts.text_lines.is_some())
            .unwrap_or_else(|| {
                panic!(
                    "{}: NOT VERIFIED: native text pass did not complete",
                    self.name
                )
            })
    }

    fn save_copy_rendered_in(&self, enclosed: bool) -> Option<Duration> {
        let Some(published) = &self.published else {
            assert!(self.rendered_in.is_none());
            return None;
        };
        assert_eq!(published.image_id, IMAGE_ID);
        let row = published
            .rows
            .rows()
            .iter()
            .find(|row| row.label() == "Save copy")
            .unwrap_or_else(|| panic!("{}: published rows lack the fixture label", self.name));
        let (top, left, bottom, right) = row.bounds();
        // The label box is in the delivered JPEG, not the original window.
        let (min_x, min_y, max_x, max_y) = match self.image_size {
            (800, 400) => (420, 160, 660, 218),
            (400, 200) => (210, 80, 330, 109),
            size => panic!("unexpected fixture size {size:?}"),
        };
        assert!(
            left >= min_x && top >= min_y && right <= max_x && bottom <= max_y,
            "{}: label ({left}, {top}) to ({right}, {bottom}) is outside its expected box",
            self.name
        );
        assert_eq!(row.inside_rectangle(), enclosed, "{}", self.name);

        let kind = if enclosed {
            "text inside a rectangle"
        } else {
            "text"
        };
        let expected = format!("“Save copy” · {kind}");
        assert!(
            self.suffix.as_deref().is_some_and(|suffix| {
                suffix.lines().any(|line| {
                    line.split_once(" · ")
                        .is_some_and(|(ordinal, body)| ordinal.starts_with('r') && body == expected)
                })
            }),
            "{}: renderer did not emit the required fixture row",
            self.name
        );
        self.rendered_in
    }
}

async fn run_attempt(
    name: &'static str,
    image: &ReleasedImage,
    permit: &Arc<Semaphore>,
) -> Attempt {
    let facts = Arc::new(Mutex::new(None));
    let observed = facts.clone();
    let recorder = Arc::new(PictureTextTestRecorder {
        observe: Some(Box::new(move |facts| {
            let record = FactRecord {
                recorded_at: Instant::now(),
                text_lines: match &facts.text {
                    Pass::Completed(text) => Some(text.lines.len()),
                    Pass::Unavailable => None,
                },
                outlines_completed: matches!(facts.outlines, OutlinePass::Completed(_)),
            };
            *observed.lock().unwrap() = Some(record);
        })),
        ..Default::default()
    });
    let (published, suffix, rendered_at) = PICTURE_TEXT
        .scope(PictureTextSlot::default(), async {
            supplement_released_picture(
                image,
                IMAGE_ID.into(),
                Instant::now() + OUTER_BUDGET,
                None,
                &CancelHandle::pending(),
                Some(PictureTextJobTest {
                    permit: permit.clone(),
                    passes: None,
                    recorder: recorder.clone(),
                }),
            )
            .await;
            let published = PICTURE_TEXT.with(|slot| slot.supplement.borrow_mut().take());
            let suffix = published
                .as_ref()
                .and_then(|rows| render_picture_text_suffix(BASE, &rows.image_id, &rows.rows));
            (published, suffix, Instant::now())
        })
        .await;

    let [(submitted_at, deadline)] = recorder.timing.submitted_at.lock().unwrap()[..] else {
        panic!("{name}: expected exactly one submitted job");
    };
    assert_eq!(deadline - submitted_at, MAX_RECOGNITION_TIME);
    let published_in = match recorder.timing.published_at.lock().unwrap()[..] {
        [] => None,
        [at] => Some(at - submitted_at),
        _ => panic!("{name}: published more than once"),
    };
    assert_eq!(published.is_some(), published_in.is_some(), "{name}");
    let rendered_in = suffix.as_ref().map(|_| rendered_at - submitted_at);
    println!("{name}: slot publication {published_in:?}, renderer completion {rendered_in:?}");

    // Do not wait for the worker until timing is over. The next call must not
    // race a still-running job, even if the caller's deadline already passed.
    let released = tokio::time::timeout(PERMIT_WAIT_LIMIT, permit.acquire())
        .await
        .unwrap_or_else(|_| panic!("{name}: native worker did not release its permit"))
        .expect("the test never closes its permit pool");
    let facts = facts.lock().unwrap().take();
    if let Some(record) = &facts {
        println!(
            "{name}: facts after {:?}: text lines {:?}, outlines completed {}",
            record.recorded_at - submitted_at,
            record.text_lines,
            record.outlines_completed
        );
    }
    drop(released);
    Attempt {
        name,
        image_size: (image.width_px, image.height_px),
        facts,
        published,
        suffix,
        rendered_in,
    }
}

// Even if an assertion fails while a native pass is stuck, the test must not
// use Tokio's normal unbounded wait for running blocking tasks at shutdown.
struct BoundedRuntime(Option<Runtime>);

impl Drop for BoundedRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_timeout(SHUTDOWN_LIMIT);
        }
    }
}

#[test]
#[ignore = "manual: requires native OCR with an installed language; run explicitly on macOS and Windows"]
fn native_picture_text_renders_within_the_submission_budget() {
    #[cfg(target_os = "macos")]
    let outlined = save_copy_picture(true);
    #[cfg(target_os = "windows")]
    let outlined = outlined_picture();
    #[cfg(target_os = "macos")]
    let text_only = save_copy_picture(false);
    let blank = blank_picture();

    let mut builder = tokio::runtime::Builder::new_multi_thread();
    #[cfg(target_os = "windows")]
    builder.on_thread_start(|| {
        subc_os::protect_current_thread().unwrap_or_else(|_| std::process::abort());
    });
    let runtime = BoundedRuntime(Some(builder.enable_all().build().unwrap()));
    runtime.0.as_ref().unwrap().block_on(async {
        let permit = Arc::new(Semaphore::new(1));
        let cold = run_attempt("cold outlined", &outlined, &permit).await;
        let warm = run_attempt("warm outlined", &outlined, &permit).await;
        let blank = run_attempt("blank", &blank, &permit).await;
        #[cfg(target_os = "macos")]
        let text_only = run_attempt("text only", &text_only, &permit).await;

        cold.completed_facts();
        warm.completed_facts();
        let enclosed = cfg!(target_os = "macos");
        let cold_time = cold.save_copy_rendered_in(enclosed);
        let warm_time = warm.save_copy_rendered_in(enclosed);
        assert!(
            [cold_time, warm_time]
                .into_iter()
                .flatten()
                .any(|elapsed| elapsed < MAX_RECOGNITION_TIME),
            "neither native attempt rendered the published fixture row within 500 ms"
        );

        assert_eq!(blank.completed_facts().text_lines, Some(0));
        assert!(blank.published.is_none());
        assert!(blank.suffix.is_none());

        #[cfg(target_os = "windows")]
        {
            // Exercise the same encoder as real Windows captures. A decoder
            // check alone cannot show whether either size publishes a row.
            let [full, half] = cerebellum_windows::picture_text_fixture_wic_jpegs().unwrap();
            for (name, image) in [
                ("WIC 800x400", released_fixture(full, 800, 400)),
                ("WIC 400x200", released_fixture(half, 400, 200)),
            ] {
                let attempt = run_attempt(name, &image, &permit).await;
                attempt.completed_facts();
                assert!(
                    attempt
                        .save_copy_rendered_in(false)
                        .is_some_and(|elapsed| elapsed < MAX_RECOGNITION_TIME),
                    "{name}: expected the label within 500 ms"
                );
            }
        }

        #[cfg(target_os = "macos")]
        {
            assert!(text_only.completed_facts().outlines_completed);
            assert!(
                text_only.save_copy_rendered_in(false).is_some(),
                "the text-only control did not render a plain row"
            );
        }
    });
}
