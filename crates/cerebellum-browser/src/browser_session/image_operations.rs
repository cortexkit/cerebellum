use super::{
    BrowserClickOutcome, BrowserClickPosition, BrowserInputEvent, ClickDriveError,
    NavigationDriveError, OperationGuard,
};
use crate::browser::navigation::BrowserImageFrame;
use crate::browser::screenshot_frame::{CaptureRegion, ImageViewport};
use crate::snapshot_store::FrameDocument;

impl OperationGuard {
    pub(crate) fn frame_documents(
        &mut self,
        context: &str,
        deadline: u64,
    ) -> Result<Vec<FrameDocument>, NavigationDriveError> {
        self.drive(
            |error| error,
            |process| process.frame_documents(context, deadline),
        )
    }

    pub(crate) fn local_frames_seen(&mut self) -> Result<u64, NavigationDriveError> {
        self.drive(|error| error, |process| process.local_frames_seen())
    }

    pub(crate) fn unheard_frames(&mut self) -> Result<u64, NavigationDriveError> {
        self.drive(|error| error, |process| process.unheard_frames())
    }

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

    pub(crate) fn expect_point_viewport(
        &mut self,
        viewport: Option<ImageViewport>,
    ) -> Result<(), NavigationDriveError> {
        self.drive(
            |error| error,
            |process| process.expect_point_viewport(viewport),
        )
    }

    pub(crate) fn classify_point(
        &mut self,
        context_key: &str,
        position: BrowserClickPosition,
        document_epoch: u64,
        document_url: &str,
        deadline_ms: u64,
    ) -> Result<
        Result<
            cerebellum_permissions::classification::NonTypeClassificationRecord,
            cerebellum_permissions::classification::ClassificationUnavailable,
        >,
        NavigationDriveError,
    > {
        self.drive(
            |error| error,
            |process| {
                process.classify_point(
                    context_key,
                    position,
                    document_epoch,
                    document_url,
                    deadline_ms,
                )
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn click_point_classified(
        &mut self,
        context_key: &str,
        position: BrowserClickPosition,
        document_epoch: u64,
        document_url: &str,
        expected: &cerebellum_permissions::classification::NonTypeClassificationRecord,
        deadline_ms: u64,
        input_dispatched: &mut dyn FnMut(BrowserInputEvent),
    ) -> Result<BrowserClickOutcome, ClickDriveError> {
        self.drive(ClickDriveError::Navigation, |process| {
            process.click_point_classified(
                context_key,
                position,
                document_epoch,
                document_url,
                expected,
                deadline_ms,
                input_dispatched,
            )
        })
    }
}
