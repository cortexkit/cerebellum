use crate::coordinate::{TransformInputs, ViewportObservation};
use serde_json::{json, Value};

const MAX_PIXELS: u64 = 1_150_000;

#[doc(hidden)]
pub fn fits_model(width: u32, height: u32) -> bool {
    use cerebellum_core::vision::{vision_tokens, VISION_LONG_EDGE_PX, VISION_TOKEN_CAP};
    width <= VISION_LONG_EDGE_PX
        && height <= VISION_LONG_EDGE_PX
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
        && vision_tokens(width, height) <= u64::from(VISION_TOKEN_CAP)
}

pub(crate) fn model_width(width: f64, height: f64) -> f64 {
    cerebellum_core::vision::max_vision_width_px(width, height)
        .min((MAX_PIXELS as f64 * (width / height)).sqrt())
}

/// A selection in the bytes actually delivered to the model, not native or CSS pixels.
#[doc(hidden)]
pub struct PixelRegion {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl PixelRegion {
    #[doc(hidden)]
    pub fn parse(value: &Value) -> Option<Self> {
        if value.as_object()?.len() != 4 {
            return None;
        }
        let pixel = |field: &str| u32::try_from(value[field].as_u64()?).ok();
        let region = Self {
            x: pixel("x")?,
            y: pixel("y")?,
            width: pixel("width")?,
            height: pixel("height")?,
        };
        (region.width != 0 && region.height != 0).then_some(region)
    }

    #[doc(hidden)]
    pub fn in_frame(
        &self,
        transform: TransformInputs,
        width: u32,
        height: u32,
    ) -> Option<TransformInputs> {
        if self.x.checked_add(self.width)? > width || self.y.checked_add(self.height)? > height {
            return None;
        }
        let px_to_css_x = transform.width_input_css / f64::from(width);
        let px_to_css_y = transform.height_input_css / f64::from(height);
        Some(TransformInputs {
            x_input_css: transform.x_input_css + f64::from(self.x) * px_to_css_x,
            y_input_css: transform.y_input_css + f64::from(self.y) * px_to_css_y,
            width_input_css: f64::from(self.width) * px_to_css_x,
            height_input_css: f64::from(self.height) * px_to_css_y,
            ..transform
        })
    }
}

#[derive(Debug, Clone, Copy)]
pub struct CaptureRegion {
    pub viewport: ViewportObservation,
    pub page_origin: Option<(f64, f64)>,
    pub frame: TransformInputs,
}

pub type ImageViewport = (ViewportObservation, Option<(f64, f64)>);

/// CDP's clip is in document CSS pixels, whereas input uses viewport CSS pixels.
#[doc(hidden)]
pub fn clip_params(
    page_origin: (f64, f64),
    viewport: TransformInputs,
    frame: TransformInputs,
    scale: f64,
) -> Value {
    json!({
        "x": page_origin.0 + (frame.x_input_css - viewport.x_input_css),
        "y": page_origin.1 + (frame.y_input_css - viewport.y_input_css),
        "width": frame.width_input_css,
        "height": frame.height_input_css,
        "scale": scale,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_region_of_a_scaled_frame_maps_back_to_the_intended_control() {
        let viewport = TransformInputs::from_values(10.0, 20.0, 1600.0, 800.0, 2.0, 1.0);
        let region = PixelRegion::parse(&json!({"x":300,"y":100,"width":64,"height":32})).unwrap();
        let frame = region.in_frame(viewport, 800, 400).unwrap();
        assert_eq!(
            clip_params((100.0, 200.0), viewport, frame, 1.0),
            json!({"x":700.0,"y":400.0,"width":128.0,"height":64.0,"scale":1.0})
        );
        let point = crate::coordinate::map_pixel_center(frame, 256, 128, 24, 16).unwrap();
        assert_eq!(point.tuple(), (622.25, 228.25));
        assert!(region.in_frame(viewport, 363, 400).is_none());
    }
}
