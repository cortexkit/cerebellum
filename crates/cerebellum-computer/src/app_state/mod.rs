//! An application's state as a compact text tree, with element ids that stay
//! attached to their elements across reads and a diff between reads.
//!
//! [`source`] is the seam a platform reads through, [`render`] turns elements
//! into lines, [`session`] numbers elements and diffs reads, [`person`] tells
//! whether the person used an application since the agent last saw it, and
//! [`image`] carries the optional window image through custody.

#[cfg(any(windows, test))]
pub(crate) mod daemon_launch;
pub mod handover;
pub mod image;
mod launch_latch;
pub use launch_latch::LaunchLatch;
pub mod menu;
#[cfg(target_os = "macos")]
pub mod native;
pub mod person;
#[cfg(any(
    target_os = "macos",
    target_os = "windows",
    test,
    feature = "test-support"
))]
pub mod picture_text;
pub mod pointer_sensitivity;
pub mod render;
pub mod session;
pub mod source;
#[cfg(any(windows, test))]
pub(crate) mod suspended_launch;

use cerebellum_core::journal::{
    DispatchCommitmentToken, JournalIdentity, JournalStorage, Redactor, ReservationHandle,
    SeverityTaxonomy,
};

use crate::audit::{
    ComputerCapability, ComputerPlaneDescriptor, ObservationState, SharedAudit,
    TypedCaptureDispatch, TypedDispatchMaterial,
};
use crate::capture_custody::{CaptureScope, CustodyUnavailable, PixelArtifact};
use crate::grounding::ContainmentRung;
use image::{CustodyStepFailed, ImageCustody, ImageUnavailable, RetainFailure, WindowImageCapture};

/// One successful state read's journal row, with optional image custody.
/// Tree-only reads use the same finalization path without preparing a capture.
pub struct AuditImageCustody<'a, R, T, S>
where
    R: Redactor,
    T: SeverityTaxonomy,
    S: JournalStorage,
{
    /// The writer does not run the capture, so a slow window read cannot
    /// stall journaling for other applications.
    pub audit: &'a SharedAudit<R, T, S>,
    /// Bounds the acknowledgment wait, not the terminal write itself.
    pub audit_deadline: Option<std::time::Instant>,
    pub identity: JournalIdentity,
    pub now_ms: u64,
    pub summary: ReadStateSummary,
    pub finalized: bool,
    pub capture_dispatch: Option<DispatchCommitmentToken>,
    pub image_evidence: &'a std::cell::RefCell<ImageReadEvidence>,
}

#[derive(Default)]
pub struct ImageReadEvidence {
    pub decision: Option<image::ImageDecision>,
    pub fronting: Option<image::ImageFronting>,
    /// How the read used the front of the screen, written under `fronting`
    /// in the row's open result. Unlike `fronting` above, which describes
    /// only an image bracket, this is the read's whole reply-level record.
    pub fronting_record: Option<crate::audit::FrontingRecord>,
    pub dock_overlay_exemption: Option<OverlayExemption>,
    pub notification_center_exemption: Option<OverlayExemption>,
}

/// A clear window of macOS itself that the picture was allowed to lie under.
pub struct OverlayExemption {
    pub window_id: u32,
    pub sample_count: usize,
}

/// Only counts and process identity cross the journal boundary; tree strings
/// are deliberately absent so labels and values cannot become durable text.
pub struct ReadStateSummary {
    pub grant_identity: crate::platform::ProcessGrant,
    pub element_count: usize,
    pub unreadable_subtrees: usize,
}

fn descriptor() -> ComputerPlaneDescriptor {
    ComputerPlaneDescriptor::new(
        ComputerCapability::ReadState,
        ContainmentRung::PidStructural,
        ObservationState::HumanUnobserved,
    )
}

impl<R, T, S> ImageCustody for AuditImageCustody<'_, R, T, S>
where
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
{
    type Reservation = ReservationHandle;
    type Admission = crate::capture_custody::CaptureAdmissionToken;

    fn reserve(&mut self) -> Result<Self::Reservation, CustodyStepFailed> {
        self.audit
            .reserve(
                self.audit_deadline,
                self.identity.clone(),
                descriptor(),
                |audit, handle| {
                    audit
                        .finalize_actuation_no_action(
                            handle,
                            &crate::dispatch::DispatchError::DispatchStopped,
                        )
                        .map(drop)
                },
            )
            .wait(self.audit_deadline)
            .map(|claim| claim.take())
            .map_err(|_| CustodyStepFailed)
    }

    fn prepare(
        &mut self,
        reservation: &Self::Reservation,
    ) -> Result<Self::Admission, CustodyStepFailed> {
        let reservation = *reservation;
        let now_ms = self.now_ms;
        self.audit
            .transaction(self.audit_deadline, move |audit| {
                Ok(audit.prepare_capture(reservation, CaptureScope::PerWindow, None, now_ms))
            })
            .wait(self.audit_deadline)
            .map_err(|_| CustodyStepFailed)?
            .map_err(|_| CustodyStepFailed)
    }

    fn commit_capture(&mut self, reservation: &Self::Reservation) -> Result<(), CustodyStepFailed> {
        let dispatch = match self.read_dispatch() {
            Ok(dispatch) => dispatch,
            Err(error) => {
                let reservation = *reservation;
                self.audit.finalize(
                    reservation.action_obligation_id(),
                    self.audit_deadline,
                    move |audit, _| {
                        audit
                            .finalize_actuation_no_action(
                                reservation,
                                &crate::dispatch::DispatchError::DispatchStopped,
                            )
                            .map(drop)
                    },
                );
                return Err(error);
            }
        };
        let mut abandoned = self.result();
        abandoned["image_returned"] = serde_json::json!(false);
        let claim = self
            .audit
            .commit_app_grant_dispatch(
                self.audit_deadline,
                *reservation,
                dispatch,
                abandoned.to_string().into_bytes(),
                self.context(),
            )
            .wait(self.audit_deadline)
            .map_err(|_| CustodyStepFailed)?;
        self.capture_dispatch = Some(claim.take());
        Ok(())
    }

    fn retain(
        &mut self,
        admission: Self::Admission,
        capture: &WindowImageCapture,
        width_px: u32,
        height_px: u32,
    ) -> Result<(), RetainFailure> {
        let artifact = PixelArtifact::per_window(
            capture.jpeg.clone(),
            self.now_ms,
            capture.window_id.clone(),
            capture.owning_pid,
            width_px,
            height_px,
        );
        let now_ms = self.now_ms;
        self.audit
            .transaction(self.audit_deadline, move |audit| {
                let Ok(artifact_id) = audit.admit_capture(admission, artifact, now_ms) else {
                    return Ok(Err(RetainFailure::NotRetained));
                };
                // Confirm custody holds what the reply would release.
                Ok(match audit.custody().artifact_readable(&artifact_id) {
                    Ok(true) => Ok(()),
                    Ok(false) => Err(RetainFailure::NotRetained),
                    Err(CustodyUnavailable) => Err(RetainFailure::CustodyUnavailable),
                })
            })
            .wait(self.audit_deadline)
            .map_err(|_| RetainFailure::NotRetained)?
    }

    fn finalize(&mut self, reservation: Self::Reservation) -> Result<(), CustodyStepFailed> {
        self.finalize_read(reservation, true)
    }

    fn reject(&mut self, reservation: Self::Reservation, _reason: ImageUnavailable) {
        // The image failed, not the tree read. Its successful tree still needs
        // the same completed row, explicitly saying that no image was released.
        let _ = self.finalize_read(reservation, false);
    }
}

impl<
        R: Redactor + Send + 'static,
        T: SeverityTaxonomy + Send + 'static,
        S: JournalStorage + Send + 'static,
    > AuditImageCustody<'_, R, T, S>
{
    pub fn finalize_read(
        &mut self,
        reservation: ReservationHandle,
        image_returned: bool,
    ) -> Result<(), CustodyStepFailed> {
        self.finalize_read_row(reservation, image_returned)
    }

    fn read_dispatch(&self) -> Result<TypedDispatchMaterial, CustodyStepFailed> {
        Ok(TypedCaptureDispatch::new(
            ComputerCapability::ReadState,
            ContainmentRung::PidStructural,
            ObservationState::HumanUnobserved,
        )
        .dispatch_material(
            serde_json::to_vec(&self.summary.grant_identity).map_err(|_| CustodyStepFailed)?,
        ))
    }

    fn result(&self) -> serde_json::Value {
        let mut result = serde_json::json!({
            "element_count": self.summary.element_count,
            "unreadable_subtrees": self.summary.unreadable_subtrees,
        });
        // These rows already carry image_returned. The result and codec envelope
        // are open JSON, so optional text-free facts do not change a closed format.
        let evidence = self.image_evidence.borrow();
        if let Some(decision) = evidence.decision {
            result["image_decision"] = serde_json::json!(decision);
        }
        if let Some(fronting) = &evidence.fronting {
            result["image_fronting"] = serde_json::json!(fronting);
            result["longest_fronted_interval_ms"] =
                serde_json::json!(fronting.longest_fronted_interval_ms);
        }
        if let Some(record) = &evidence.fronting_record {
            result["fronting"] = serde_json::json!(record);
        }
        if let Some(exemption) = &evidence.dock_overlay_exemption {
            result["dock_overlay_window_id"] = serde_json::json!(exemption.window_id);
            result["dock_overlay_sample_count"] = serde_json::json!(exemption.sample_count);
        }
        if let Some(exemption) = &evidence.notification_center_exemption {
            result["notification_center_window_id"] = serde_json::json!(exemption.window_id);
            result["notification_center_sample_count"] = serde_json::json!(exemption.sample_count);
        }
        result
    }

    fn context(&self) -> Vec<u8> {
        self.summary
            .grant_identity
            .bundle_identity
            .as_bytes()
            .to_vec()
    }

    fn finalize_read_row(
        &mut self,
        reservation: ReservationHandle,
        image_returned: bool,
    ) -> Result<(), CustodyStepFailed> {
        let committed = self.capture_dispatch.take();
        let dispatch = committed
            .is_none()
            .then(|| self.read_dispatch())
            .transpose()?;
        let mut result = self.result();
        let context = self.context();
        self.audit
            .finalize(
                reservation.action_obligation_id(),
                self.audit_deadline,
                move |audit, live| {
                    let token = match committed {
                        Some(token) => token,
                        None => audit.commit_dispatched(
                            reservation,
                            &dispatch.expect("a read without a capture needs a dispatch marker"),
                            b"app_grant".to_vec(),
                            None,
                        )?,
                    };
                    // This authorizes release, not delivery. A waiter that left before
                    // the append begins cannot get an image; a write already in storage
                    // cannot be changed if its acknowledgment is late.
                    result["image_returned"] = serde_json::json!(image_returned && live());
                    audit
                        .finalize_dispatched(token, result.to_string().into_bytes(), context)
                        .map(drop)
                },
            )
            .wait(self.audit_deadline)
            .map_err(|_| CustodyStepFailed)?;
        self.finalized = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
