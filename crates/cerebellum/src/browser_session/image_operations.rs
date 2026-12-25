use super::{NavigationDriveError, OperationGuard};
use crate::browser::{navigation::BrowserImageFrame, screenshot_frame::CaptureRegion};

impl OperationGuard {
    pub(crate) fn settle_read(
        &mut self,
        context: &str,
        deadline: u64,
    ) -> Result<bool, NavigationDriveError> {
        self.drive(
            |error| error,
            |process| process.settle_read(context, deadline),
        )
    }

    #[cfg(test)]
    pub(crate) fn screenshot(
        &mut self,
        context: &str,
        epoch: u64,
        deadline: u64,
        full: bool,
        max_bytes: usize,
    ) -> Result<crate::browser::navigation::BrowserScreenshotObservation, NavigationDriveError>
    {
        self.drive(
            |error| error,
            |process| process.screenshot(context, epoch, deadline, full, max_bytes),
        )
    }

    pub(crate) fn capture_image_frame(
        &mut self,
        context: &str,
        epoch: u64,
        deadline: u64,
        options: (bool, Option<usize>),
        region: Option<CaptureRegion>,
    ) -> Result<BrowserImageFrame, NavigationDriveError> {
        self.drive(
            |error| error,
            |process| process.capture_image_frame(context, epoch, deadline, options, region),
        )
    }
}
