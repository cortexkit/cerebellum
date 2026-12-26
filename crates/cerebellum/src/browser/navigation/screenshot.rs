use super::*;
use crate::browser::screenshot_frame::{clip_params, fits_model, model_width, CaptureRegion};
use crate::coordinate::validate_png_base64_dimensions;

/// Scale Chrome should apply to a visual-viewport clip so the returned bitmap
/// is the largest aspect-preserving size that fits both standard-tier vision
/// limits: the long-edge cap and the token cap.
///
/// Chrome multiplies `clip.scale` by the device scale factor, so this value is
/// `target / (css * device_scale_factor)` for either dimension. `None` means
/// the unclipped capture already fits both limits, or the caller asked for
/// `full`.
pub fn screenshot_clip_scale(
    width_css: f64,
    height_css: f64,
    device_scale_factor: f64,
    full: bool,
) -> Option<f64> {
    if full {
        return None;
    }
    if !width_css.is_finite()
        || width_css <= 0.0
        || !height_css.is_finite()
        || height_css <= 0.0
        || !device_scale_factor.is_finite()
        || device_scale_factor <= 0.0
    {
        return None;
    }
    let native_width = width_css * device_scale_factor;
    let native_height = height_css * device_scale_factor;
    let target_width = model_width(native_width, native_height);
    if target_width <= 0.0 || target_width >= native_width {
        None
    } else {
        Some(target_width / native_width)
    }
}

/// Retry the same viewport at successively smaller bitmap sizes, without
/// cropping away content. The last attempt is 1/16 of the initial linear size.
pub(crate) const SCREENSHOT_SCALE_STEPS: [f64; 5] = [1.0, 0.5, 0.25, 0.125, 0.0625];

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    pub(super) fn screenshot_with_clock<C: NavigationClock>(
        &mut self,
        context_key: &str,
        document_epoch: u64,
        deadline_ms: u64,
        full: bool,
        max_bytes: usize,
        clock: &mut C,
    ) -> Result<BrowserScreenshotObservation, NavigationDriveError> {
        self.capture_image(
            context_key,
            document_epoch,
            deadline_ms,
            (full, max_bytes),
            None,
            clock,
        )
        .map(|(image, _)| image)
    }

    pub fn capture_image_frame(
        &mut self,
        context_key: &str,
        document_epoch: u64,
        deadline_ms: u64,
        options: (bool, usize),
        region: Option<CaptureRegion>,
    ) -> Result<BrowserImageFrame, NavigationDriveError> {
        self.capture_image(
            context_key,
            document_epoch,
            deadline_ms,
            options,
            region,
            &mut SystemNavigationClock,
        )
    }

    fn capture_image<C: NavigationClock>(
        &mut self,
        context_key: &str,
        document_epoch: u64,
        deadline_ms: u64,
        (full, max_bytes): (bool, usize),
        region: Option<CaptureRegion>,
        clock: &mut C,
    ) -> Result<BrowserImageFrame, NavigationDriveError> {
        let deadline = clock
            .now()
            .checked_add(Duration::from_millis(deadline_ms))
            .ok_or(NavigationDriveError::CdpFailure)?;
        self.ensure_attached(context_key, deadline, clock)?;
        let session_id = self
            .attachment
            .as_ref()
            .filter(|attachment| attachment.context_key == context_key)
            .map(|attachment| attachment.session_id.clone())
            .ok_or(NavigationDriveError::CdpFailure)?;

        let (before, page_origin) =
            self.read_viewport_observation(document_epoch, &session_id, deadline, clock)?;
        if region.is_some_and(|region| {
            !before.coherent_with(region.viewport, false) || region.page_origin != page_origin
        }) {
            return Err(NavigationDriveError::NodeUnavailable {
                method: "screenshot.region_viewport".into(),
            });
        }
        let frame = region.map_or(before.transform, |region| region.frame);
        let initial_scale = screenshot_clip_scale(
            frame.width_input_css,
            frame.height_input_css,
            frame.device_scale_factor,
            full,
        );
        for step in SCREENSHOT_SCALE_STEPS {
            let scale = initial_scale.unwrap_or(1.0) * step;
            let mut params = Map::new();
            params.insert("format".into(), Value::String("png".into()));
            params.insert("fromSurface".into(), Value::Bool(true));
            params.insert("captureBeyondViewport".into(), Value::Bool(false));
            // Without a clip the bitmap also holds the page's scrollbars, which
            // the CSS viewport leaves out, and every point in it maps too far to
            // the left. Chrome multiplies scale by deviceScaleFactor; only the
            // bitmap's sampling density shrinks when a capture exceeds max_bytes.
            if let Some(page_origin) = page_origin {
                params.insert(
                    "clip".into(),
                    clip_params(page_origin, before.transform, frame, scale),
                );
            } else if region.is_some() || initial_scale.is_some() || step < 1.0 {
                return Err(NavigationDriveError::CdpFailure);
            }
            let captured = self.command(
                "Page.captureScreenshot",
                Some(params),
                Some(session_id.clone()),
                deadline,
                None,
                clock,
            )?;
            let image_png_b64 = required_result_string(&captured, "data")?;
            let (after, after_page_origin) =
                self.read_viewport_observation(document_epoch, &session_id, deadline, clock)?;
            let invalidation_observed = page_origin != after_page_origin;
            let coherent = before.coherent_with(after, invalidation_observed);
            let fits = full
                || validate_png_base64_dimensions(&image_png_b64)
                    .map_or(true, |png| fits_model(png.width_px(), png.height_px()));
            if (fits && image_png_b64.len() <= max_bytes) || step == 0.0625 || !coherent {
                return Ok((
                    BrowserScreenshotObservation {
                        image_png_b64,
                        before: ViewportObservation {
                            transform: frame,
                            ..before
                        },
                        after: if region.is_some() {
                            ViewportObservation {
                                transform: frame,
                                ..after
                            }
                        } else {
                            after
                        },
                        invalidation_observed: invalidation_observed
                            || (region.is_some() && !coherent),
                    },
                    (before, page_origin),
                ));
            }
        }
        unreachable!("the last screenshot scale always returns its observation")
    }

    fn read_viewport_observation<C: NavigationClock>(
        &mut self,
        document_epoch: u64,
        session_id: &str,
        deadline: Instant,
        clock: &mut C,
    ) -> Result<(ViewportObservation, Option<(f64, f64)>), NavigationDriveError> {
        let visual = self.read_css_visual_viewport(session_id, deadline, clock)?;
        let viewport = visual.rect;
        let visual_viewport_scale = visual.scale;

        let mut params = Map::new();
        params.insert(
            "expression".into(),
            Value::String("window.devicePixelRatio".into()),
        );
        params.insert("returnByValue".into(), Value::Bool(true));
        let evaluated = self.command(
            "Runtime.evaluate",
            Some(params),
            Some(session_id.to_string()),
            deadline,
            None,
            clock,
        )?;
        let remote_object = evaluated
            .get("result")
            .and_then(Value::as_object)
            .ok_or(NavigationDriveError::CdpFailure)?;
        let device_scale_factor = required_result_number(remote_object, "value")?;

        let page_origin = match (visual.page_x, visual.page_y) {
            (Some(page_x), Some(page_y)) => Some((page_x, page_y)),
            _ => None,
        };
        Ok((
            ViewportObservation::new(
                document_epoch,
                TransformInputs::from_values(
                    viewport.x_input_css,
                    viewport.y_input_css,
                    viewport.width_input_css,
                    viewport.height_input_css,
                    device_scale_factor,
                    visual_viewport_scale,
                ),
            ),
            page_origin,
        ))
    }
}
