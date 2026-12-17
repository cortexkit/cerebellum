//! Bounded readings from public Vision requests over an in-memory image.

use std::panic::UnwindSafe;

use objc2::rc::{autoreleasepool, Allocated, Retained};
use objc2::runtime::AnyObject;
use objc2::{exception, extern_class, extern_methods, AnyThread};
use objc2_core_foundation::CGPoint;
use objc2_core_graphics::CGImage;
use objc2_foundation::{NSArray, NSDictionary, NSError, NSObject, NSString, NSUTF8StringEncoding};

use crate::macos::bgra_image;

const MAX_AXIS: u32 = 4096;
const MAX_PIXELS: usize = 4_194_304;
const MAX_OBSERVATIONS: usize = 128;
const MAX_LABEL_BYTES: usize = 512;
// Vision documents at most ten candidates, in decreasing confidence order.
const MAX_CANDIDATES: usize = 10;
const TEXT_RECOGNITION_LEVEL_FAST: isize = 1;

/// Vision's named corners, normalized with a bottom-left origin.
pub struct VisionQuad {
    pub top_left: (f64, f64),
    pub top_right: (f64, f64),
    pub bottom_right: (f64, f64),
    pub bottom_left: (f64, f64),
}

pub struct VisionTextLine {
    pub label: String,
    pub quad: VisionQuad,
}

pub struct VisionTextPass {
    pub lines: Vec<VisionTextLine>,
    pub offered_over_cap: bool,
    pub oversized_labels_skipped: u32,
}

// Public Vision SDK types. objc2's typed message sends allow Objective-C
// exceptions to unwind to the per-pass catch boundary.
#[link(name = "Vision", kind = "framework")]
extern "C" {}

extern_class!(
    #[unsafe(super(NSObject))]
    struct VNImageRequestHandler;
);
extern_class!(
    #[unsafe(super(NSObject))]
    struct VNRequest;
);
extern_class!(
    #[unsafe(super(VNRequest, NSObject))]
    struct VNImageBasedRequest;
);
extern_class!(
    #[unsafe(super(VNImageBasedRequest, VNRequest, NSObject))]
    struct VNRecognizeTextRequest;
);
extern_class!(
    #[unsafe(super(VNImageBasedRequest, VNRequest, NSObject))]
    struct VNDetectRectanglesRequest;
);
extern_class!(
    #[unsafe(super(NSObject))]
    struct VNObservation;
);
extern_class!(
    #[unsafe(super(VNObservation, NSObject))]
    struct VNDetectedObjectObservation;
);
extern_class!(
    #[unsafe(super(VNDetectedObjectObservation, VNObservation, NSObject))]
    struct VNRectangleObservation;
);
extern_class!(
    #[unsafe(super(
        VNRectangleObservation,
        VNDetectedObjectObservation,
        VNObservation,
        NSObject
    ))]
    struct VNRecognizedTextObservation;
);
extern_class!(
    #[unsafe(super(NSObject))]
    struct VNRecognizedText;
);

impl VNImageRequestHandler {
    extern_methods!(
        #[unsafe(method(initWithCGImage:options:))]
        #[unsafe(method_family = init)]
        fn init_with_cg_image(
            this: Allocated<Self>,
            image: &CGImage,
            options: &NSDictionary<NSString, AnyObject>,
        ) -> Option<Retained<Self>>;

        #[unsafe(method(performRequests:error:))]
        #[unsafe(method_family = none)]
        unsafe fn perform_requests(
            &self,
            requests: &NSArray<VNRequest>,
            error: *mut *mut NSError,
        ) -> bool;
    );
}

impl VNRecognizeTextRequest {
    extern_methods!(
        #[unsafe(method(new))]
        #[unsafe(method_family = new)]
        fn new() -> Option<Retained<Self>>;

        #[unsafe(method(setRecognitionLevel:))]
        #[unsafe(method_family = none)]
        fn set_recognition_level(&self, level: isize);

        #[unsafe(method(setUsesLanguageCorrection:))]
        #[unsafe(method_family = none)]
        fn set_uses_language_correction(&self, enabled: bool);

        #[unsafe(method(results))]
        #[unsafe(method_family = none)]
        fn results(&self) -> Option<Retained<NSArray<VNRecognizedTextObservation>>>;
    );
}

impl VNDetectRectanglesRequest {
    extern_methods!(
        #[unsafe(method(new))]
        #[unsafe(method_family = new)]
        fn new() -> Option<Retained<Self>>;

        #[unsafe(method(setMaximumObservations:))]
        #[unsafe(method_family = none)]
        fn set_maximum_observations(&self, count: usize);

        #[unsafe(method(setMinimumAspectRatio:))]
        #[unsafe(method_family = none)]
        fn set_minimum_aspect_ratio(&self, ratio: f32);

        #[unsafe(method(setMaximumAspectRatio:))]
        #[unsafe(method_family = none)]
        fn set_maximum_aspect_ratio(&self, ratio: f32);

        #[unsafe(method(setMinimumSize:))]
        #[unsafe(method_family = none)]
        fn set_minimum_size(&self, fraction: f32);

        #[unsafe(method(setQuadratureTolerance:))]
        #[unsafe(method_family = none)]
        fn set_quadrature_tolerance(&self, degrees: f32);

        #[unsafe(method(results))]
        #[unsafe(method_family = none)]
        fn results(&self) -> Option<Retained<NSArray<VNRectangleObservation>>>;
    );
}

impl VNRectangleObservation {
    extern_methods!(
        #[unsafe(method(topLeft))]
        #[unsafe(method_family = none)]
        fn top_left(&self) -> CGPoint;

        #[unsafe(method(topRight))]
        #[unsafe(method_family = none)]
        fn top_right(&self) -> CGPoint;

        #[unsafe(method(bottomRight))]
        #[unsafe(method_family = none)]
        fn bottom_right(&self) -> CGPoint;

        #[unsafe(method(bottomLeft))]
        #[unsafe(method_family = none)]
        fn bottom_left(&self) -> CGPoint;
    );
}

impl VNRecognizedTextObservation {
    extern_methods!(
        #[unsafe(method(topCandidates:))]
        #[unsafe(method_family = none)]
        fn top_candidates(&self, count: usize) -> Retained<NSArray<VNRecognizedText>>;
    );
}

impl VNRecognizedText {
    extern_methods!(
        #[unsafe(method(string))]
        #[unsafe(method_family = none)]
        fn string(&self) -> Retained<NSString>;
    );
}

/// Read recognized text and named corners from tightly packed top-down BGRA8.
/// An empty result is a completed pass; `None` means no reading was available.
pub fn recognize_picture_text(bgra: &[u8], width: u32, height: u32) -> Option<VisionTextPass> {
    with_image_handler(bgra, width, height, |handler| {
        let request = VNRecognizeTextRequest::new()?;
        request.set_recognition_level(TEXT_RECOGNITION_LEVEL_FAST);
        request.set_uses_language_correction(false);
        perform_request(handler, &request)?;

        let observations = request.results()?;
        let mut pass = VisionTextPass {
            lines: Vec::with_capacity(observations.len().min(MAX_OBSERVATIONS)),
            offered_over_cap: observations.len() > MAX_OBSERVATIONS,
            oversized_labels_skipped: 0,
        };
        for observation in observations.iter().take(MAX_OBSERVATIONS) {
            let candidates = observation.top_candidates(MAX_CANDIDATES);
            for candidate in candidates.iter().take(MAX_CANDIDATES) {
                let string = candidate.string();
                if string.length() == 0 {
                    continue;
                }
                // Count UTF-8 bytes before copying or trimming. Once there is a
                // nonempty candidate, a lower-ranked one cannot replace it.
                if string.lengthOfBytesUsingEncoding(NSUTF8StringEncoding) > MAX_LABEL_BYTES {
                    pass.oversized_labels_skipped += 1;
                    break;
                }
                let data = string.dataUsingEncoding(NSUTF8StringEncoding)?;
                let label = String::from_utf8(data.to_vec()).ok()?;
                pass.lines.push(VisionTextLine {
                    label,
                    quad: named_corners(&observation),
                });
                break;
            }
        }
        Some(pass)
    })
}

/// Read independent rectangle observations from tightly packed top-down BGRA8.
pub fn detect_picture_rectangles(bgra: &[u8], width: u32, height: u32) -> Option<Vec<VisionQuad>> {
    with_image_handler(bgra, width, height, |handler| {
        let request = VNDetectRectanglesRequest::new()?;
        request.set_maximum_observations(MAX_OBSERVATIONS);
        request.set_minimum_aspect_ratio(0.1);
        request.set_maximum_aspect_ratio(1.0);
        request.set_minimum_size(0.01);
        request.set_quadrature_tolerance(2.0);
        perform_request(handler, &request)?;

        let observations = request.results()?;
        Some(
            observations
                .iter()
                .take(MAX_OBSERVATIONS)
                .map(|observation| named_corners(&observation))
                .collect(),
        )
    })
}

fn named_corners(observation: &VNRectangleObservation) -> VisionQuad {
    fn xy(point: CGPoint) -> (f64, f64) {
        (point.x, point.y)
    }
    VisionQuad {
        top_left: xy(observation.top_left()),
        top_right: xy(observation.top_right()),
        bottom_right: xy(observation.bottom_right()),
        bottom_left: xy(observation.bottom_left()),
    }
}

fn perform_request(handler: &VNImageRequestHandler, request: &VNRequest) -> Option<()> {
    let requests = NSArray::from_slice(&[request]);
    // SAFETY: the array contains a live Vision request and the error out
    // parameter is optional. This call finishes before the array is released.
    unsafe { handler.perform_requests(&requests, std::ptr::null_mut()) }.then_some(())
}

fn with_image_handler<T>(
    bgra: &[u8],
    width: u32,
    height: u32,
    read: impl FnOnce(&VNImageRequestHandler) -> Option<T> + UnwindSafe,
) -> Option<T> {
    if !(1..=MAX_AXIS).contains(&width) || !(1..=MAX_AXIS).contains(&height) {
        return None;
    }
    let (width, height) = (width as usize, height as usize);
    let pixels = width * height;
    if pixels > MAX_PIXELS || bgra.len() != pixels * 4 {
        return None;
    }

    autoreleasepool(|_| {
        exception::catch(|| {
            let image = bgra_image(bgra, width, height).ok()?;
            let options = NSDictionary::new();
            let handler = VNImageRequestHandler::init_with_cg_image(
                VNImageRequestHandler::alloc(),
                &image,
                &options,
            )?;
            read(&handler)
        })
        .ok()
        .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_vision_passes_reject_invalid_bgra() {
        for (width, height, bgra) in [
            (0, 1, &[][..]),
            (1, 0, &[][..]),
            (4097, 1, &[][..]),
            (4096, 4096, &[][..]),
            (2, 1, &[0; 4][..]),
            (1, 1, &[0; 8][..]),
        ] {
            assert!(recognize_picture_text(bgra, width, height).is_none());
            assert!(detect_picture_rectangles(bgra, width, height).is_none());
        }
    }
}
