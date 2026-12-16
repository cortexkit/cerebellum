//! The capture owner keeps a temporary profile until the browser has closed.

use super::cleanup::PREVIOUS_SIGN_IN_MAY_BE_OPEN;
use super::*;

/// What the throwaway profile's disposal found.
pub(super) struct Disposal {
    pub(super) deleted: bool,
    pub(super) retained: bool,
}

#[derive(Clone)]
pub(super) enum ResidueCause {
    DeletionFailed(String),
    UnprovenCleanup,
}

pub(super) const RETAINED_SCRATCH_REMEDY: &str = "the capture directory could not be proved safe to remove; leave it in place and ask an operator to check the browser launch";

impl CaptureModule {
    /// The residue refusal where the launcher's registry owns the profile.
    /// Elsewhere the checked cleanup decides (see [`super::cleanup`]); the
    /// fallback remedies here match it and never advise deleting an entry
    /// whose owner may still be running.
    pub(super) fn residue_refusal(&self, root: &Path) -> Option<Value> {
        let residue = match self.env.fs.residue(root) {
            Ok(residue) => residue,
            Err(_) => {
                let unproven_cleanup = self
                    .failed_deletions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .values()
                    .any(|cause| matches!(cause, ResidueCause::UnprovenCleanup));
                return Some(json!({
                    "path": root.display().to_string(),
                    "reason": "capture_directory_unreadable",
                    "remedy": if unproven_cleanup { RETAINED_SCRATCH_REMEDY.to_owned() } else { capture_cleanup_remedy(self.env.fs.registry_manages_profile(), || PREVIOUS_SIGN_IN_MAY_BE_OPEN.to_owned()) },
                }));
            }
        };
        let first = residue.into_iter().next()?;
        let path = first.path.display().to_string();
        let failure = self
            .failed_deletions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&first.path)
            .cloned();
        let mut refusal = json!({
            "path": path,
            "remedy": capture_cleanup_remedy(self.env.fs.registry_manages_profile(), || PREVIOUS_SIGN_IN_MAY_BE_OPEN.to_owned()),
        });
        match failure {
            Some(ResidueCause::DeletionFailed(failure)) => {
                refusal["reason"] = json!(format!("deletion_failed:{failure}"));
            }
            Some(ResidueCause::UnprovenCleanup) => {
                refusal["remedy"] = json!(RETAINED_SCRATCH_REMEDY);
            }
            None => {}
        }
        Some(refusal)
    }

    /// Close any browser and dispose of the throwaway profile. A failed
    /// deletion or an unproved close that requires retaining the profile is
    /// reported as residue on the next capture.
    ///
    /// Where this module owns the profile, only the call that created it
    /// disposes of it here, and only on proof that no browser it started
    /// may still use it: the browser's close succeeded, or, with no browser
    /// handle, `without_browser` is [`CaptureScratch::Dispose`] because none
    /// was started or the launcher proved none outstanding. A close that
    /// failed, or a handle lost after a launch that may have started one, is
    /// no proof: the profile is kept whatever the launcher's policy.
    /// `slot` is held by the close until it ends, even if this call is
    /// dropped meanwhile.
    pub(super) async fn dispose(
        &self,
        slot: &InProgress,
        browser: Option<Box<dyn CaptureBrowser>>,
        placement: &CapturePlacement,
        without_browser: CaptureScratch,
    ) -> Disposal {
        if self.env.fs.registry_manages_profile() {
            let deleted = match browser {
                Some(browser) => matches!(
                    on_browser(slot, browser, |browser| browser.close()).await.1,
                    Some(Ok(()))
                ),
                None => std::fs::symlink_metadata(&placement.profile_directory)
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound),
            };
            return Disposal {
                deleted,
                retained: false,
            };
        }
        let proven_unused = match browser {
            Some(browser) => matches!(
                on_browser(slot, browser, |browser| browser.close()).await.1,
                Some(Ok(()))
            ),
            None => without_browser == CaptureScratch::Dispose,
        };
        match self.remove_created(placement, RemovalGate::new(move || proven_unused)) {
            Removal::Removed => Disposal {
                deleted: true,
                retained: false,
            },
            Removal::Failed => Disposal {
                deleted: false,
                retained: false,
            },
            Removal::Unproven => {
                self.failed_deletions
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(
                        placement.profile_directory.clone(),
                        ResidueCause::UnprovenCleanup,
                    );
                Disposal {
                    deleted: false,
                    retained: true,
                }
            }
        }
    }

    /// Remove a profile directory this process created, only while the root
    /// and the directory are still the ones it created, checked through held
    /// descriptors, and only when `gate` passes right before the first thing
    /// the removal destroys. A failure is recorded for the residue refusal.
    /// One with no creation record is left.
    pub(super) fn remove_created(
        &self,
        placement: &CapturePlacement,
        mut gate: RemovalGate<'_>,
    ) -> Removal {
        let path = &placement.profile_directory;
        let made = self
            .created_profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .copied();
        let result = match (made, path.file_name()) {
            (Some(made), Some(name)) => {
                self.env
                    .fs
                    .remove_profile(&placement.root, name, &made, &mut gate)
            }
            _ => Err(identity_changed_error()),
        };
        let mut failures = self
            .failed_deletions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match result {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            // Nothing was removed; the caller records why.
            Err(error) if profile_may_be_in_use(&error) => return Removal::Unproven,
            Err(error) => {
                failures.insert(
                    path.clone(),
                    ResidueCause::DeletionFailed(format!("{:?}", error.kind())),
                );
                return Removal::Failed;
            }
        }
        failures.remove(path);
        self.created_profiles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(path);
        Removal::Removed
    }
}

/// What [`CaptureModule::remove_created`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Removal {
    /// The directory is gone.
    Removed,
    /// The gate refused, so nothing was removed.
    Unproven,
    /// The removal failed, possibly part way; recorded for the residue
    /// refusal.
    Failed,
}

pub(super) fn capture_cleanup_remedy(
    registry_manages_profile: bool,
    otherwise: impl FnOnce() -> String,
) -> String {
    if registry_manages_profile {
        "Close the sign-in browser window if it is still open. The leftover folder is removed automatically the next time Browser and Computer Use starts; do not delete it while that browser may still be using it.".into()
    } else {
        otherwise()
    }
}

impl Record {
    pub(super) fn after_capture_cancellation(self, disposal: Disposal) -> CaptureOutcome {
        let record = self.with_deletion(disposal.deleted);
        if disposal.retained {
            return record.refused(
                "capture_launch_failed",
                json!({"stage": "reap", "remedy": RETAINED_SCRATCH_REMEDY}),
            );
        }
        record.ended("cancelled", None)
    }
}
