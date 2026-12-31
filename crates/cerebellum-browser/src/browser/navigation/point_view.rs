use super::*;
use crate::browser::screenshot_frame::ImageViewport;

/// The step named when the page no longer lies as the picture shows it.
const POINT_VIEWPORT_STEP: &str = "click_point.viewport";

/// Whether a point click was refused because the page moved since its picture.
#[doc(hidden)]
pub fn page_moved_since_picture(error: &NavigationDriveError) -> bool {
    matches!(error, NavigationDriveError::NodeUnavailable { method } if method == POINT_VIEWPORT_STEP)
}

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    /// The page position of the picture whose point is classified and clicked next.
    /// `None` clicks without a picture to compare.
    pub fn expect_point_viewport(&mut self, viewport: Option<ImageViewport>) {
        self.point_viewport = viewport;
    }

    /// A scroll keeps the document, so nothing else shows that another element now
    /// lies under the point. This notices a scroll or zoom of the whole page. It
    /// doesn't notice one inside a list or an embedded page: the call then classifies,
    /// asks about and names the element that is there now.
    pub(super) fn check_point_viewport(
        &self,
        live: &CssVisualViewport,
    ) -> Result<(), NavigationDriveError> {
        let Some((pictured, page_origin)) = self.point_viewport else {
            return Ok(());
        };
        if pictured.transform.input_rect() == live.rect
            && pictured.transform.visual_viewport_scale == live.scale
            && page_origin == live.page_x.zip(live.page_y)
        {
            return Ok(());
        }
        Err(NavigationDriveError::NodeUnavailable {
            method: POINT_VIEWPORT_STEP.into(),
        })
    }
}
