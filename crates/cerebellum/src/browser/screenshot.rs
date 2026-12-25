use super::screenshot_frame::{fits_model, CaptureRegion, PixelRegion};
use super::*;
use crate::agent_grants::RefusedAddress;

/// Whether the page embeds one that is known to come from this computer or its
/// network.
pub(super) fn shows_local_page(frames: &[snapshot_store::FrameDocument]) -> bool {
    frames.iter().any(|frame| {
        let site = document_network::frame_site(&frame.origin, &frame.url);
        frame.parent_id.is_some() && frame.network.is_local(&site)
    })
}

/// How many pictures one call takes at most while new embedded frames keep appearing. A
/// page with many advertisements adds frames all the time while it loads, so new ones
/// during two pictures in a row are ordinary, and a refusal costs the caller more than a
/// third picture does.
const PICTURES: usize = 3;

impl BrowserPlane {
    /// The refusal of a picture that would show an embedded page of the local network.
    /// A text snapshot leaves such a page out, but a picture is whole or not taken.
    /// Chrome itself refuses to embed one in a public page unless a policy or an
    /// earlier answer in Chrome allows it, so this is rare.
    async fn refuse_local_page(
        &self,
        identity: &RouteIdentity,
        document: &CommittedDocument,
    ) -> Result<BrowserError, BrowserError> {
        let origin = origin_from_url(&document.url);
        self.grants.lock().await.note_address_refusal(
            &identity.conversation_key,
            &origin,
            RefusedAddress::EmbeddedPage,
        );
        self.record_snapshot_refusal(identity, &document.url, SnapshotRefusalReason::NoGrant)
            .await?;
        Ok(BrowserError::EmbeddedLocalPage {
            attempted_origin: origin,
            required: Severity::new(crate::authorization::OBSERVE, false, false),
        })
    }

    pub(super) async fn screenshot(
        &self,
        identity: &RouteIdentity,
        args: &Value,
    ) -> Result<Value, BrowserError> {
        let object = self
            .validate_request(
                args,
                &["max_bytes", "full", "path", "region", "snapshot_id", "wait"],
            )
            .await?;
        if object.contains_key("path") {
            return Err(BrowserError::InvalidRequest {
                field: "path".into(),
                reason_code: "path_abandons_custody",
            });
        }
        let max_bytes = optional_integer(object, "max_bytes", 1, MAX_ENCODED_IMAGE_BYTES as u64)?
            .map(|bytes| bytes as usize);
        let full = optional_bool(object, "full")?.unwrap_or(false);
        let region_request = parse_region_request(object)?;
        let settled = if super::action_readback::requested_settle(object)? {
            Some(
                self.settle_read(identity, BrowserCapability::Screenshot)
                    .await,
            )
        } else {
            None
        };
        let document_epoch = {
            let state = self.state.lock().await;
            state
                .contexts
                .get(&identity.conversation_key)
                .filter(|context| !context.ended)
                .ok_or(BrowserError::NoSession)?
                .epoch
                .value()
        };
        let deadline_ms = self
            .session_gate
            .as_ref()
            .map(|(_, _, deadline_ms)| *deadline_ms)
            .ok_or(BrowserError::NoSession)?;
        let Some(session_operation) =
            self.admit_operation(identity, BrowserCapability::Screenshot)?
        else {
            return Err(BrowserError::NoSession);
        };
        // As for a snapshot: pixels of an authenticated page are a read of it,
        // so the grant consulted is the one for where the page is now.
        let (session_operation, source_document) = self
            .read_live_document(identity, session_operation, deadline_ms)
            .await?;
        let public_frames_only = self
            .authorize_read(identity, BrowserCapability::Screenshot, &source_document)
            .await?;
        let (mut session_operation, _) = self
            .fill_window_gate(
                identity,
                session_operation,
                &source_document,
                deadline_ms,
                fill::WindowRead::Screenshot,
            )
            .await?;
        let route = identity.conversation_key.clone();
        let (operation, seen_before, frames) = tokio::task::spawn_blocking(move || {
            // Counted before the frames are listed: a local page that comes and goes
            // while they are read is then in the list or changes the count.
            let seen = public_frames_only.then(|| session_operation.local_frames_seen());
            let frames = session_operation.frame_documents(&route, deadline_ms);
            (session_operation, seen, frames)
        })
        .await
        .map_err(|_| BrowserError::Internal {
            reason_code: JournalReasonCode::InternalFailure,
        })?;
        session_operation = operation;
        let frames = frames.map_err(map_navigation_drive_error)?;
        let seen_before = seen_before
            .transpose()
            .map_err(map_navigation_drive_error)?;
        if public_frames_only && shows_local_page(&frames) {
            return Err(self.refuse_local_page(identity, &source_document).await?);
        }
        let region = if let Some((id, pixels)) = region_request {
            let state = self.state.lock().await;
            let context = state
                .contexts
                .get(&identity.conversation_key)
                .ok_or(BrowserError::NoSession)?;
            let source = match context.snapshots.get(id) {
                Some(snapshot_store::StoredSnapshot::Screenshot(source)) => source,
                Some(_) => return Err(map_snapshot_error(SnapshotError::WrongKind)),
                None => {
                    return Err(BrowserError::StaleSnapshot {
                        reason_code: "snapshot_evicted",
                    })
                }
            };
            if source.document_epoch != document_epoch
                || source.source_document.as_ref() != Some(&source_document)
                || source.frame_documents != frames
            {
                return Err(BrowserError::StaleSnapshot {
                    reason_code: "document_or_target_changed",
                });
            }
            let Some(&(viewport, page_origin)) = context.image_viewports.get(id) else {
                return Err(BrowserError::StaleSnapshot {
                    reason_code: "snapshot_evicted",
                });
            };
            let transform = TransformInputs::new(
                source.input_rect,
                source.device_scale_factor,
                source.visual_viewport_scale,
            );
            let frame = pixels
                .in_frame(transform, source.image_width_px, source.image_height_px)
                .ok_or(BrowserError::InvalidRequest {
                    field: "region".into(),
                    reason_code: "out_of_range",
                })?;
            Some(CaptureRegion {
                viewport,
                page_origin,
                frame,
            })
        } else {
            None
        };
        self.reserve_journal(identity, BrowserCapability::Screenshot, true)
            .await?;
        self.commit(identity, BrowserCapability::Screenshot).await?;
        {
            let mut state = self.state.lock().await;
            Self::op(
                &mut state,
                &identity.conversation_key,
                Operation::CdpObserve,
            );
        }

        let route_key = identity.conversation_key.clone();
        let expected_document = source_document.clone();
        let driven = tokio::task::spawn_blocking(move || {
            let started = Instant::now();
            let mut limit_ms = deadline_ms;
            let mut taken = 0;
            let mut captured_frames = frames;
            loop {
                let result = session_operation.capture_image_frame(
                    &route_key,
                    document_epoch,
                    limit_ms,
                    (full && region.is_none(), max_bytes),
                    region,
                );
                taken += 1;
                // Read which document the page shows on the same admitted
                // operation right after the capture, so nothing this module issues
                // can sit between the capture and the check that it read the
                // authorized document.
                let live_after = session_operation.committed_document(&route_key, limit_ms);
                let frames_after = public_frames_only.then(|| {
                    // Asked before the list, which listens to the new frames from then on.
                    let unheard = session_operation.unheard_frames()?;
                    let frames = session_operation.frame_documents(&route_key, limit_ms)?;
                    Ok((frames, session_operation.local_frames_seen()?, unheard > 0))
                });
                // Such a frame can have shown a local page that nothing noticed. The list has
                // been listening to it since, so another picture can be judged. No picture
                // starts after the time for the first one is over.
                if let Some(Ok((frames, seen_after, true))) = &frames_after {
                    let left_ms =
                        u128::from(deadline_ms).saturating_sub(started.elapsed().as_millis());
                    if taken < PICTURES
                        && left_ms > 0
                        && result.is_ok()
                        && live_after.as_ref() == Ok(&expected_document)
                        && seen_before == Some(*seen_after)
                        && !shows_local_page(frames)
                    {
                        limit_ms = left_ms as u64;
                        captured_frames = frames.clone();
                        continue;
                    }
                }
                break (
                    session_operation,
                    result,
                    live_after,
                    frames_after,
                    captured_frames,
                );
            }
        })
        .await
        .map_err(|_| BrowserError::Internal {
            reason_code: JournalReasonCode::InternalFailure,
        })?;
        let (session_operation, drive_result, live_after, frames_after, captured_frames) = driven;
        session_operation.finish();
        let (observation, image_viewport) = drive_result.map_err(|error| match error {
            crate::browser_session::NavigationDriveError::NodeUnavailable { method }
                if method == "screenshot.region_viewport" =>
            {
                BrowserError::InvalidCoordinates {
                    reason: InvalidCoordinatesReason::ConversionFailure,
                }
            }
            other => map_navigation_drive_error(other),
        })?;
        self.confirm_read_document(
            identity,
            BrowserCapability::Screenshot,
            &source_document,
            live_after,
        )
        .await?;
        // The page can have embedded one since the first look, and removed it again.
        let frames_after = frames_after
            .transpose()
            .map_err(map_navigation_drive_error)?;
        if frames_after
            .as_ref()
            .is_some_and(|(frames, seen_after, _)| {
                shows_local_page(frames) || seen_before != Some(*seen_after)
            })
        {
            let error = self.refuse_local_page(identity, &source_document).await?;
            self.finalize(
                identity,
                BrowserCapability::Screenshot,
                Outcome::Denied,
                error.detail().unwrap_or(Value::Null),
            )
            .await?;
            return Err(error);
        }
        let unheard = frames_after.is_some_and(|(_, _, unheard)| unheard);
        if unheard
            || !observation
                .before
                .coherent_with(observation.after, observation.invalidation_observed)
        {
            return Err(BrowserError::InvalidCoordinates {
                reason: crate::coordinate::InvalidCoordinatesReason::ConversionFailure,
            });
        }
        let bytes = observation.image_b64.len();
        let bound_bytes = max_bytes.unwrap_or(MAX_ENCODED_IMAGE_BYTES);
        if bytes > bound_bytes {
            return Err(BrowserError::ImageTooLarge { bytes, bound_bytes });
        }
        let image = validate_image_base64_dimensions(&observation.image_b64)
            .map_err(map_coordinate_error)?;
        if (!full || region.is_some()) && !fits_model(image.width_px(), image.height_px()) {
            return Err(BrowserError::InvalidCoordinates {
                reason: InvalidCoordinatesReason::ConversionFailure,
            });
        }
        let native_width = observation.before.transform.width_input_css
            * observation.before.transform.device_scale_factor;
        let scale = f64::from(image.width_px()) / native_width;
        let payload =
            ScreenshotPayload::new(observation.image_b64, image.width_px(), image.height_px());
        let mut result = self
            .retain_screenshot_inner(
                identity,
                payload,
                observation.before,
                observation.after,
                observation.invalidation_observed,
                Some(source_document),
                captured_frames,
            )
            .await?;
        if let Some(context) = self
            .state
            .lock()
            .await
            .contexts
            .get_mut(&identity.conversation_key)
        {
            context
                .image_viewports
                .retain(|id, _| context.snapshots.get(id).is_some());
            if let Some(id) = result["snapshot_id"].as_str() {
                context
                    .image_viewports
                    .insert(id.to_owned(), image_viewport);
            }
        }
        if scale < 1.0 {
            result["remedy"] = json!(format!(
                "Image scaled to {:.2}% of the native linear size ({}×{} pixels).",
                scale * 100.0,
                result["image_width_px"],
                result["image_height_px"]
            ));
        }
        if let Some(settled) = settled {
            state_text::action_report::mark_settlement(&mut result, settled);
        }
        self.finalize(
            identity,
            BrowserCapability::Screenshot,
            Outcome::Success,
            json!({
                "outcome": "ok",
                "snapshot_id": result["snapshot_id"],
                "bytes": bytes,
                "image_width_px": result["image_width_px"],
                "image_height_px": result["image_height_px"],
            }),
        )
        .await?;
        Ok(result)
    }

    /// Install a coherent screenshot produced by the browser screenshot adapter.
    /// This is the only path that retains clickable image state.
    pub async fn retain_screenshot(
        &self,
        identity: &RouteIdentity,
        payload: ScreenshotPayload,
        before: ViewportObservation,
        after: ViewportObservation,
        invalidation_observed: bool,
        // The document the adapter captured; `None` makes the screenshot
        // unusable for click_point, which requires the page to still show it.
        source_document: Option<CommittedDocument>,
    ) -> Result<Value, BrowserError> {
        let _lane = self.lane(&identity.conversation_key).await;
        self.retain_screenshot_inner(
            identity,
            payload,
            before,
            after,
            invalidation_observed,
            source_document,
            Vec::new(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn retain_screenshot_inner(
        &self,
        identity: &RouteIdentity,
        payload: ScreenshotPayload,
        before: ViewportObservation,
        after: ViewportObservation,
        invalidation_observed: bool,
        // The document the capture was authorized against; its URL becomes
        // the source. `None` falls back to the tracked page, as for text
        // snapshots.
        source_document: Option<CommittedDocument>,
        frame_documents: Vec<crate::snapshot_store::FrameDocument>,
    ) -> Result<Value, BrowserError> {
        let coherent = capture_screenshot(before, payload, after, invalidation_observed)
            .map_err(map_coordinate_error)?;
        let mut state = self.state.lock().await;
        let context = state
            .contexts
            .get_mut(&identity.conversation_key)
            .ok_or(BrowserError::NoSession)?;
        let id = context.snapshot_id(SnapshotKind::Screenshot);
        let source_origin = source_document
            .as_ref()
            .map(|document| document.url.clone())
            .unwrap_or_else(|| {
                context
                    .tracker
                    .url_final
                    .clone()
                    .unwrap_or_else(|| "null".into())
            });
        let mut snapshot = coherent.into_snapshot(id.clone(), source_origin);
        snapshot.source_document = source_document;
        snapshot.frame_documents = frame_documents;
        let result = json!({"outcome":"ok","snapshot_id":snapshot.snapshot_id,"document_epoch":snapshot.document_epoch,"source_origin":snapshot.source_origin,"image":{"mime":snapshot.image_format.mime(),"data_b64":snapshot.image_b64,"width_px":snapshot.image_width_px,"height_px":snapshot.image_height_px},"image_width_px":snapshot.image_width_px,"image_height_px":snapshot.image_height_px,"input_rect":{"x_input_css":snapshot.input_rect.x_input_css,"y_input_css":snapshot.input_rect.y_input_css,"width_input_css":snapshot.input_rect.width_input_css,"height_input_css":snapshot.input_rect.height_input_css},"device_scale_factor":snapshot.device_scale_factor,"visual_viewport_scale":snapshot.visual_viewport_scale});
        context
            .snapshots
            .retain_screenshot(snapshot)
            .map_err(map_snapshot_error)?;
        context.refs.prune_shown(&context.snapshots);
        Ok(result)
    }
}

fn parse_region_request(
    object: &Map<String, Value>,
) -> Result<Option<(&str, PixelRegion)>, BrowserError> {
    match (object.get("snapshot_id"), object.get("region")) {
        (None, None) => Ok(None),
        (_, Some(region)) => {
            let id = required_string(object, "snapshot_id", 32, 32)?;
            if !snapshot_store::valid_snapshot_id(id) {
                return Err(BrowserError::InvalidRequest {
                    field: "snapshot_id".into(),
                    reason_code: "unsupported_value",
                });
            }
            PixelRegion::parse(region)
                .map(|pixels| Some((id, pixels)))
                .ok_or(BrowserError::InvalidRequest {
                    field: "region".into(),
                    reason_code: "wrong_type",
                })
        }
        (Some(_), None) => Err(BrowserError::InvalidRequest {
            field: "region".into(),
            reason_code: "missing_field",
        }),
    }
}
