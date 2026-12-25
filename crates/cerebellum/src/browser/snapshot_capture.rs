use super::*;
use crate::agent_grants::RefusedAddress;
use crate::{ability_grants::invocation::CommitRefused, ability_runtime::CommitRefusals};

impl BrowserPlane {
    pub(super) async fn capture_snapshot(
        &self,
        identity: &RouteIdentity,
        kind: SnapshotKind,
        max_bytes: usize,
        persist_journal: bool,
        zoom: Option<&str>,
        filters: &state_text::Filters,
    ) -> Result<Value, BrowserError> {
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
            self.admit_operation(identity, BrowserCapability::Snapshot)?
        else {
            return Err(BrowserError::NoSession);
        };
        let invocation = crate::grant_enforcement::current_invocation();
        let refusals = CommitRefusals::current();
        let read = self
            .read_live_document(identity, session_operation, deadline_ms)
            .await;
        if let Some(guard) = &invocation {
            let document = read.as_ref().ok().map(|(_, document)| document);
            ability_reach::check_committed_site(guard, document)
                .map_err(|refusal| ability_reach::refuse_site(&refusals, refusal))?;
        }
        let (session_operation, source_document) = read?;
        let public_frames_only = self
            .authorize_read(identity, BrowserCapability::Snapshot, &source_document)
            .await?;
        let (mut session_operation, fill_mask) = self
            .fill_window_gate(
                identity,
                session_operation,
                &source_document,
                deadline_ms,
                fill::WindowRead::Text,
            )
            .await?;
        let route = identity.conversation_key.clone();
        let (operation, frames) = tokio::task::spawn_blocking(move || {
            let frames = session_operation.frame_documents(&route, deadline_ms);
            (session_operation, frames)
        })
        .await
        .map_err(|_| BrowserError::Internal {
            reason_code: JournalReasonCode::InternalFailure,
        })?;
        session_operation = operation;
        if invocation.is_some() && frames.is_err() {
            return Err(ability_reach::refuse_site(
                &refusals,
                CommitRefused::OutOfReach,
            ));
        }
        let frames = frames.map_err(map_navigation_drive_error)?;
        let zoom_reference = if let Some(requested) = zoom {
            let state = self.state.lock().await;
            let context = state
                .contexts
                .get(&identity.conversation_key)
                .ok_or(BrowserError::NoSession)?;
            // Reject refs from another document before looking up their backend
            // node. Before printing, also compare the freshly captured target,
            // frame, backend id, loader, session and origin with the retained ref.
            zoom_target(context, requested, &[], Some(&source_document))?;
            context
                .refs
                .shown(requested)
                .map(|shown| shown.record.clone())
        } else {
            None
        };
        if zoom_reference
            .as_ref()
            .and_then(|reference| reference.frame_document.as_ref())
            .is_some_and(|frame| !frames.iter().any(|live| live.same_document(frame)))
        {
            return Err(BrowserError::StaleSnapshot {
                reason_code: "frame_document_changed",
            });
        }
        // A person's yes for this site on this computer covers the pages it embeds.
        // Implicit public browsing, a grant for all public sites and a grant from
        // another computer are not approval to read embedded local/private content.
        let readable_frames = if public_frames_only {
            public_read_frames(&frames)
        } else {
            frames.clone()
        };
        let frames_omitted = frames.len().saturating_sub(readable_frames.len());
        let local_page_omitted = frames_omitted > 0 && screenshot::shows_local_page(&frames);
        if frames_omitted > 0 {
            // The reply says that they need permission, so asking for it must not end
            // with "granted" by the one that wasn't enough.
            let origin = origin_from_url(&source_document.url);
            self.grants.lock().await.note_address_refusal(
                &identity.conversation_key,
                &origin,
                if local_page_omitted {
                    RefusedAddress::EmbeddedPage
                } else {
                    RefusedAddress::NotKnown
                },
            );
        }
        if !frames.is_empty() {
            let (operation, result) = tokio::task::spawn_blocking(move || {
                let result = session_operation.set_read_frames(readable_frames);
                (session_operation, result)
            })
            .await
            .map_err(|_| BrowserError::Internal {
                reason_code: JournalReasonCode::InternalFailure,
            })?;
            session_operation = operation;
            result.map_err(map_navigation_drive_error)?;
        }
        self.reserve_journal(identity, BrowserCapability::Snapshot, persist_journal)
            .await?;
        self.commit(identity, BrowserCapability::Snapshot).await?;
        {
            let mut state = self.state.lock().await;
            Self::op(
                &mut state,
                &identity.conversation_key,
                Operation::CdpObserve,
            );
        }

        let route_key = identity.conversation_key.clone();
        let authorized_url = source_document.url.clone();
        let capture_mask = fill_mask.clone();
        let driven = tokio::task::spawn_blocking(move || {
            let result = session_operation.snapshot_protected(
                &route_key,
                kind,
                zoom_reference.as_ref(),
                document_epoch,
                &authorized_url,
                capture_mask.as_deref().unwrap_or_default(),
                deadline_ms,
            );
            // Read which document the page shows once the capture has
            // returned, on the same admitted operation, so nothing this module
            // issues can sit between the capture and this check.
            // A failed capture returns no page content. Do not spend a second
            // deadline checking its document while the renderer is still busy.
            let live_after = match &result {
                Err(
                    error @ crate::browser_session::NavigationDriveError::CommandDeadline { .. },
                ) => Err(error.clone()),
                _ => session_operation.committed_document(&route_key, deadline_ms),
            };
            (session_operation, result, live_after)
        })
        .await
        .map_err(|_| BrowserError::Internal {
            reason_code: JournalReasonCode::InternalFailure,
        })?;
        let (session_operation, drive_result, live_after) = driven;
        session_operation.finish();
        let mut observation = match drive_result {
            Ok(observation) => observation,
            Err(error) => {
                if invocation.is_some()
                    && matches!(
                        error,
                        crate::browser_session::NavigationDriveError::FrameChanged { .. }
                    )
                {
                    return Err(ability_reach::refuse_site(
                        &refusals,
                        CommitRefused::OutOfReach,
                    ));
                }
                // A capture fails when the page commits another document
                // while it is being read: Chrome answers the accessibility
                // read with "Invalid ID" once the nodes it named are gone
                // (`examples/handoff_attachment_probe.rs` records it). The
                // caller can act on that move, so it is reported as the move
                // rather than as a module failure.
                if live_after
                    .as_ref()
                    .is_ok_and(|live| *live != source_document)
                {
                    self.confirm_read_document(
                        identity,
                        BrowserCapability::Snapshot,
                        &source_document,
                        live_after,
                    )
                    .await?;
                }
                let error = match map_navigation_drive_error(error) {
                    BrowserError::CdpStepFailure { step } if zoom.is_some() => {
                        BrowserError::ZoomStepFailure { step }
                    }
                    error => error,
                };
                if let BrowserError::PageNavigatedDuringRead { live_origin, .. } = &error {
                    self.record_snapshot_refusal(
                        identity,
                        live_origin,
                        SnapshotRefusalReason::PageNavigatedDuringRead,
                    )
                    .await?;
                    self.finalize(
                        identity,
                        BrowserCapability::Snapshot,
                        Outcome::Denied,
                        error.detail().unwrap_or(Value::Null),
                    )
                    .await?;
                }
                return Err(error);
            }
        };
        self.confirm_read_document(
            identity,
            BrowserCapability::Snapshot,
            &source_document,
            live_after,
        )
        .await?;
        if let Some(guard) = &invocation {
            let documents = observation
                .documents
                .as_deref()
                .filter(|documents| !documents.is_empty())
                .ok_or_else(|| ability_reach::refuse_site(&refusals, CommitRefused::OutOfReach))?;
            for document in documents {
                ability_reach::check_input_site(guard, &document.origin, &refusals)?;
            }
        }
        if let Some(filled) = &fill_mask {
            fill::mask_filled_fields(&mut observation, filled);
        }
        if frames_omitted > 0 {
            let mut note = if frames_omitted == 1 {
                "1 embedded frame from a local, private or opaque origin omitted; it needs site permission".to_owned()
            } else {
                format!("{frames_omitted} embedded frames from a local, private or opaque origin omitted; they need site permission")
            };
            if local_page_omitted {
                note.push_str(". ");
                note.push_str(refusal_text::EMBEDDED_LOCAL_PAGE);
            }
            observation.records.push(AxRecord {
                depth: 0,
                role: state_text::UNREAD_FRAME_ROLE.into(),
                name: note.clone(),
                value: None,
                reference: None,
            });
            observation
                .dom_text
                .get_or_insert_with(String::new)
                .push_str(&format!("\n<!-- {note} -->\n"));
        }
        let (result, ref_count) = self
            .retain_text_snapshot_inner(
                identity,
                kind,
                &observation.records,
                observation.dom_text.as_deref(),
                observation.refs,
                &observation.facts,
                zoom,
                filters,
                max_bytes,
                observation.ax_truncated,
                observation.refs_truncated,
                Some(source_document),
            )
            .await?;
        // The journal records sizes, never page text: the page text's bytes
        // and how many refs it names.
        let content_bytes = result
            .get(state_text::STATE_TEXT_FIELD)
            .and_then(Value::as_str)
            .map(str::len)
            .unwrap_or_default();
        self.finalize(
            identity,
            BrowserCapability::Snapshot,
            Outcome::Success,
            json!({
                "outcome": "ok",
                "snapshot_id": result["snapshot_id"],
                "content_bytes": content_bytes,
                "ref_count": ref_count,
                "truncated": result["truncated"],
                "refs_truncated": result["refs_truncated"],
            }),
        )
        .await?;
        Ok(result)
    }
}
