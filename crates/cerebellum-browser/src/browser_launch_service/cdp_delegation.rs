//! Shared route operations for the Unix and Windows CDP transports.

macro_rules! delegate_cdp_operations {
    () => {
        fn present(&mut self, context_key: &str, deadline_ms: u64) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .present(context_key, deadline_ms)
        }

        $crate::browser_launch_shared::cdp_delegation::delegate_cdp_operations!(@without_present);
    };
    (@without_present) => {
        fn connection_quiet_epoch(&self) -> u64 {
            self.cdp_driver()
                .map_or(0, |driver| driver.connection_quiet_epoch())
        }
        fn enable_connection_service(&mut self) {
            if let Some(driver) = self.cdp_driver_mut() {
                driver.enable_connection_service();
            }
        }

        #[cfg(any(test, browser_fixtures))]
        fn connection_metadata(&mut self) -> crate::browser::navigation::ConnectionMetadata {
            self.cdp_driver()
                .map(|driver| driver.connection_metadata())
                .unwrap_or_default()
        }
        fn service_connection(&mut self) -> Result<bool, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .service_connection()
        }
        fn release_held_input(&mut self, deadline_ms: u64) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .release_held_input(deadline_ms)
        }

        fn cookie_names_for_origin(
            &mut self,
            context_key: &str,
            origin: &str,
            deadline_ms: u64,
        ) -> Result<std::collections::BTreeSet<String>, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .cookie_names_for_origin(context_key, origin, deadline_ms)
        }

        fn begin_handoff_evidence(&mut self, route: &str, deadline: std::time::Instant) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut().ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .begin_handoff_evidence(route, deadline)
        }

        fn sample_handoff_evidence(&mut self, deadline: std::time::Instant) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut().ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .sample_handoff_evidence(deadline)
        }

        fn finish_handoff_evidence(&mut self, deadline: std::time::Instant) -> Result<std::collections::BTreeSet<String>, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut().ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .finish_handoff_evidence(deadline)
        }

        fn main_frame_url(
            &mut self,
            context_key: &str,
            deadline_ms: u64,
        ) -> Result<String, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .main_frame_url(context_key, deadline_ms)
        }

        fn committed_document(
            &mut self,
            context_key: &str,
            deadline_ms: u64,
        ) -> Result<crate::snapshot_store::CommittedDocument, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .committed_document(context_key, deadline_ms)
        }

        fn has_credential_field(
            &mut self,
            context_key: &str,
            deadline_ms: u64,
        ) -> Result<bool, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .has_credential_field(context_key, deadline_ms)
        }

        fn navigate(
            &mut self,
            context_key: &str,
            url: &str,
            wait: crate::browser_session::NavigationWait,
            deadline_ms: u64,
            tracker: &mut crate::browser::Tracker,
        ) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .navigate(context_key, url, wait, deadline_ms, tracker)
        }

        fn snapshot(
            &mut self,
            context_key: &str,
            mode: crate::snapshot_store::SnapshotKind,
            deadline_ms: u64,
        ) -> Result<crate::browser::navigation::BrowserSnapshotObservation, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .snapshot(context_key, mode, deadline_ms)
        }

        fn snapshot_subtree_classified(
            &mut self,
            context_key: &str,
            mode: crate::snapshot_store::SnapshotKind,
            reference: &crate::snapshot_store::RefRecord,
            document_epoch: u64,
            current_origin: &str,
            deadline_ms: u64,
        ) -> Result<crate::browser::navigation::BrowserSnapshotObservation, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .snapshot_subtree_classified(
                    context_key,
                    mode,
                    reference,
                    document_epoch,
                    current_origin,
                    deadline_ms,
                )
        }

        fn frame_documents(
            &mut self,
            context: &str,
            deadline_ms: u64,
        ) -> Result<Vec<crate::snapshot_store::FrameDocument>, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .frame_documents(context, deadline_ms)
        }
        fn local_frames_seen(
            &mut self,
        ) -> Result<u64, crate::browser_session::NavigationDriveError> {
            Ok(self
                .cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .local_frames_seen())
        }
        fn unheard_frames(
            &mut self,
        ) -> Result<u64, crate::browser_session::NavigationDriveError> {
            Ok(self
                .cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .unheard_frames())
        }
        fn set_read_frames(
            &mut self,
            frames: Vec<crate::snapshot_store::FrameDocument>,
        ) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .set_read_frames(frames);
            Ok(())
        }
        fn prepare_frame(
            &mut self,
            context: &str,
            frame: &crate::snapshot_store::FrameDocument,
            deadline_ms: u64,
        ) -> Result<bool, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .prepare_frame(context, frame, deadline_ms)
        }
        fn point_frame_document(&mut self) -> Option<crate::snapshot_store::FrameDocument> {
            self.cdp_driver()
                .and_then(|driver| driver.point_frame_document())
        }

        fn snapshot_protected(
            &mut self,
            context: &str,
            mode: crate::snapshot_store::SnapshotKind,
            reference: Option<&crate::snapshot_store::RefRecord>,
            epoch: u64,
            origin: &str,
            filled: &[crate::snapshot_store::BackendNodeIdentity],
            deadline_ms: u64,
        ) -> Result<crate::browser::navigation::BrowserSnapshotObservation, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .snapshot_protected(context, mode, reference, epoch, origin, filled, deadline_ms)
        }

        fn snapshot_classified(
            &mut self,
            context_key: &str,
            mode: crate::snapshot_store::SnapshotKind,
            document_epoch: u64,
            current_origin: &str,
            deadline_ms: u64,
        ) -> Result<crate::browser::navigation::BrowserSnapshotObservation, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .snapshot_classified(
                    context_key,
                    mode,
                    document_epoch,
                    current_origin,
                    deadline_ms,
                )
        }

        fn scroll(
            &mut self,
            context_key: &str,
            target: &crate::browser_session::BrowserScrollTarget,
            deadline_ms: u64,
        ) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .scroll(context_key, target, deadline_ms)
        }

        fn screenshot(
            &mut self,
            context_key: &str,
            document_epoch: u64,
            deadline_ms: u64,
            full: bool,
            max_bytes: usize,
        ) -> Result<crate::browser::navigation::BrowserScreenshotObservation, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .screenshot(context_key, document_epoch, deadline_ms, full, max_bytes)
        }

        fn capture_image_frame(
            &mut self,
            context: &str,
            epoch: u64,
            deadline: u64,
            options: (bool, Option<usize>),
            region: Option<crate::browser::screenshot_frame::CaptureRegion>,
        ) -> Result<crate::browser::navigation::BrowserImageFrame, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .capture_image_frame(context, epoch, deadline, options, region)
        }

        fn settle_read(&mut self, context: &str, deadline: u64) -> Result<bool, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .settle_read(context, deadline)
        }

        fn expect_point_viewport(
            &mut self,
            viewport: Option<crate::browser::screenshot_frame::ImageViewport>,
        ) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .expect_point_viewport(viewport);
            Ok(())
        }

        fn classify_point(
            &mut self,
            context_key: &str,
            position: crate::browser_session::BrowserClickPosition,
            document_epoch: u64,
            document_url: &str,
            deadline_ms: u64,
        ) -> Result<
            Result<
                cerebellum_permissions::classification::NonTypeClassificationRecord,
                cerebellum_permissions::classification::ClassificationUnavailable,
            >,
            crate::browser_session::NavigationDriveError,
        > {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .classify_point(
                    context_key,
                    position,
                    document_epoch,
                    document_url,
                    deadline_ms,
                )
        }

        fn click_point_classified(
            &mut self,
            context_key: &str,
            position: crate::browser_session::BrowserClickPosition,
            document_epoch: u64,
            document_url: &str,
            expected: &cerebellum_permissions::classification::NonTypeClassificationRecord,
            deadline_ms: u64,
            input_dispatched: &mut dyn FnMut(crate::browser_session::BrowserInputEvent),
        ) -> Result<crate::browser_session::BrowserClickOutcome, crate::browser_session::ClickDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::ClickDriveError::Navigation(
                    crate::browser_session::NavigationDriveError::Unavailable,
                ))?
                .click_point_classified(
                    context_key,
                    position,
                    document_epoch,
                    document_url,
                    expected,
                    deadline_ms,
                    input_dispatched,
                )
        }

        fn click_point(
            &mut self,
            context_key: &str,
            position: crate::browser_session::BrowserClickPosition,
            deadline_ms: u64,
            input_dispatched: &mut dyn FnMut(crate::browser_session::BrowserInputEvent),
        ) -> Result<crate::browser_session::BrowserClickOutcome, crate::browser_session::ClickPointDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::ClickPointDriveError::Navigation(
                    crate::browser_session::NavigationDriveError::Unavailable,
                ))?
                .click_point(context_key, position, deadline_ms, input_dispatched)
        }

        fn click_classified(
            &mut self,
            context_key: &str,
            identity: &crate::snapshot_store::BackendNodeIdentity,
            document_epoch: u64,
            current_origin: &str,
            expected: crate::browser_session::ClickExpectation<'_>,
            deadline_ms: u64,
            input_dispatched: &mut dyn FnMut(crate::browser_session::BrowserInputEvent),
        ) -> Result<crate::browser_session::BrowserClickOutcome, crate::browser_session::ClickDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::ClickDriveError::Navigation(
                    crate::browser_session::NavigationDriveError::Unavailable,
                ))?
                .click_classified(
                    context_key,
                    identity,
                    document_epoch,
                    current_origin,
                    expected,
                    deadline_ms,
                    input_dispatched,
                )
        }

        fn press_key_classified(
            &mut self,
            context: &str,
            target: &crate::browser::keys::KeyTarget,
            deadline_ms: u64,
            input_dispatched: &mut dyn FnMut(crate::browser_session::BrowserInputEvent),
        ) -> Result<crate::browser_session::BrowserClickOutcome, crate::browser_session::ClickDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::ClickDriveError::Navigation(
                    crate::browser_session::NavigationDriveError::Unavailable,
                ))?
                .press_key_classified(context, target, deadline_ms, input_dispatched)
        }

        fn type_classified(
            &mut self,
            context_key: &str,
            target: &crate::browser_type::TypeDispatch,
            text: &str,
            clear_first: bool,
            deadline_ms: u64,
        ) -> Result<crate::browser_type::BrowserTypeResult, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .type_classified(context_key, target, text, clear_first, deadline_ms)
        }

        fn check_fill_login(
            &mut self,
            context_key: &str,
            dispatch: &crate::browser::fill::FillDispatch,
            deadline_ms: u64,
        ) -> Result<Option<&'static str>, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .check_fill_login(context_key, dispatch, deadline_ms)
        }

        fn fill_login(
            &mut self,
            context_key: &str,
            dispatch: &crate::browser::fill::FillDispatch,
            deadline_ms: u64,
        ) -> Result<crate::browser::fill::FillOutcome, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .fill_login(context_key, dispatch, deadline_ms)
        }

        fn clear_filled(
            &mut self,
            context_key: &str,
            fields: &[crate::browser::fill::FilledField],
            deadline_ms: u64,
        ) -> Result<(), crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .clear_filled(context_key, fields, deadline_ms)
        }

        fn filled_fields_state(
            &mut self,
            context_key: &str,
            fields: &[crate::browser::fill::FilledField],
            deadline_ms: u64,
        ) -> Result<crate::browser::fill::FilledFieldsState, crate::browser_session::NavigationDriveError> {
            self.cdp_driver_mut()
                .ok_or(crate::browser_session::NavigationDriveError::Unavailable)?
                .filled_fields_state(context_key, fields, deadline_ms)
        }

    };
}

pub(crate) use delegate_cdp_operations;
