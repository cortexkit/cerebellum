//! Which picture to ask Chrome for, and which one after that if it was too big.
//!
//! A chat sends each picture in it again with every step, so the bytes matter,
//! while the width and height are fixed by what the model can see. Chrome's
//! WebP at quality 100 is lossless and the smallest for pages of text. Pages
//! with photos are smaller at quality 90. Only a picture that is still too big
//! then loses pixels.

use serde_json::{json, Value};

/// The most base64 for a lossless picture when the call names no `max_bytes`.
const LOSSLESS_LIMIT_BYTES: usize = 256 * 1024;

/// Sizes to try, as parts of the first one. Each shows the same viewport, so
/// scaling never crops content away.
const SCALE_STEPS: [f64; 5] = [1.0, 0.5, 0.25, 0.125, 0.0625];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    WebpLossless,
    WebpLossy,
    Png,
}

/// The current attempt, and the limits that decide about the next one.
#[derive(Debug)]
#[doc(hidden)]
pub struct CaptureAttempts {
    encoding: Encoding,
    step: usize,
    lossless_limit: usize,
    hard_limit: usize,
}

impl CaptureAttempts {
    /// `default_limit` is this browser's limit for a call without `max_bytes`.
    #[doc(hidden)]
    pub fn new(max_bytes: Option<usize>, default_limit: usize) -> Self {
        Self {
            encoding: Encoding::WebpLossless,
            step: 0,
            lossless_limit: max_bytes.unwrap_or(LOSSLESS_LIMIT_BYTES),
            hard_limit: max_bytes.unwrap_or(default_limit),
        }
    }

    /// The attempts for a picture that is painted over before it leaves. They
    /// are PNG throughout: a lossy one would carry colours of the covered part
    /// over its edge.
    #[doc(hidden)]
    pub fn to_paint_over(max_bytes: Option<usize>, default_limit: usize) -> Self {
        Self {
            encoding: Encoding::Png,
            ..Self::new(max_bytes, default_limit)
        }
    }

    /// The size to ask for, as a part of the first one.
    #[doc(hidden)]
    pub fn scale(&self) -> f64 {
        SCALE_STEPS[self.step]
    }

    /// The parameters of `Page.captureScreenshot`, without a clip.
    #[doc(hidden)]
    pub fn params(&self) -> Value {
        let mut params = json!({"fromSurface":true,"captureBeyondViewport":false});
        let (format, quality) = match self.encoding {
            Encoding::WebpLossless => ("webp", Some(100)),
            Encoding::WebpLossy => ("webp", Some(90)),
            Encoding::Png => ("png", None),
        };
        params["format"] = json!(format);
        if let Some(quality) = quality {
            params["quality"] = json!(quality);
        }
        params
    }

    /// Whether a picture of this attempt with `base64_bytes` may leave.
    #[doc(hidden)]
    pub fn accepts(&self, base64_bytes: usize) -> bool {
        base64_bytes
            <= match self.encoding {
                Encoding::WebpLossless => self.lossless_limit,
                Encoding::WebpLossy | Encoding::Png => self.hard_limit,
            }
    }

    /// Moves on after a picture that weighed too much. False when this was the
    /// last attempt.
    #[doc(hidden)]
    pub fn after_too_heavy(&mut self) -> bool {
        if self.encoding == Encoding::WebpLossless {
            self.encoding = Encoding::WebpLossy;
            return true;
        }
        self.scale_down()
    }

    /// Moves on to the next smaller size after a picture with too many pixels.
    /// That says nothing about its weight, so the quality stays. False when
    /// this was the smallest size.
    #[doc(hidden)]
    pub fn scale_down(&mut self) -> bool {
        let smaller = self.step + 1 < SCALE_STEPS.len();
        self.step += usize::from(smaller);
        smaller
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The format, quality and size of every attempt, when none is accepted.
    fn all(mut attempts: CaptureAttempts) -> Vec<(String, Option<u64>, f64)> {
        let mut seen = Vec::new();
        loop {
            let params = attempts.params();
            seen.push((
                params["format"].as_str().unwrap().to_owned(),
                params["quality"].as_u64(),
                attempts.scale(),
            ));
            if !attempts.after_too_heavy() {
                return seen;
            }
        }
    }

    #[test]
    fn quality_goes_before_size_and_a_picture_to_paint_over_stays_png() {
        let webp = |quality, scale| ("webp".to_owned(), Some(quality), scale);
        assert_eq!(
            all(CaptureAttempts::new(None, 1000)),
            [
                webp(100, 1.0),
                webp(90, 1.0),
                webp(90, 0.5),
                webp(90, 0.25),
                webp(90, 0.125),
                webp(90, 0.0625)
            ]
        );
        assert_eq!(
            all(CaptureAttempts::to_paint_over(None, 1000)),
            [1.0, 0.5, 0.25, 0.125, 0.0625].map(|scale| ("png".to_owned(), None, scale))
        );
    }

    #[test]
    fn the_lossless_limit_is_the_calls_own_or_256_kib() {
        const KIB: usize = 1024;
        for (max_bytes, lossless, lossy) in [
            (None, 256 * KIB, 16 * KIB * KIB),
            (Some(100), 100, 100),
            (Some(KIB * KIB), KIB * KIB, KIB * KIB),
        ] {
            let mut attempts = CaptureAttempts::new(max_bytes, 16 * KIB * KIB);
            assert!(attempts.accepts(lossless), "{max_bytes:?}");
            assert!(!attempts.accepts(lossless + 1), "{max_bytes:?}");
            assert!(attempts.after_too_heavy());
            assert!(attempts.accepts(lossy), "{max_bytes:?}");
            assert!(!attempts.accepts(lossy + 1), "{max_bytes:?}");
        }
    }

    #[test]
    fn too_many_pixels_make_the_next_picture_smaller_but_not_lossy() {
        let mut attempts = CaptureAttempts::new(None, 1000);
        assert!(attempts.scale_down());
        assert_eq!(attempts.scale(), 0.5);
        assert_eq!(attempts.params()["quality"], 100);
        assert!(attempts.after_too_heavy());
        assert_eq!(attempts.scale(), 0.5);
        assert_eq!(attempts.params()["quality"], 90);
    }
}
