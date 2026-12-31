//! Read-only registry inspection for `ck doctor`, and the locked rebind step
//! that applies an allowed profile-folder approval card on macOS and Linux.

use super::*;

impl ProfileRegistry {
    #[cfg(not(windows))]
    pub(super) fn rebind_managed_root_locked(
        &self,
        provenance: &RebindProvenance,
        expected: Option<&RebindReport>,
        confirm: impl FnOnce(&RebindReport) -> bool,
    ) -> Result<RebindReport, RebindRefusal> {
        let (mut document, report) = self.inspect_rebind_locked()?;
        if expected.is_some_and(|expected| expected != &report) || !confirm(&report) {
            return Err(RebindRefusal::RootUnstable);
        }
        self.write_rebind_record(&report, provenance)?;
        document.managed_root_identity = ManagedRootIdentity::Facts(report.new_identity.clone());
        document.generation = report.generation_after;
        self.write_document(document)
            .map_err(rebind_registry_error)?;
        Ok(report)
    }

    /// Preview the exact rebind transition from an already bounded registry read.
    /// No registry lock or store is opened for writing, and no journal entry is created.
    #[doc(hidden)]
    pub fn rebind_preview_from_snapshot(
        &self,
        bytes: &[u8],
    ) -> Result<Option<ActiveRebindReport>, RebindRefusal> {
        let document = decode_rebind_document(bytes)?;
        #[cfg(not(windows))]
        let preview = self.inspect_rebind_document(&document);
        #[cfg(windows)]
        let preview = self.preview_windows_rebind_snapshot(document);
        match preview {
            Ok(report) => Ok(Some(report)),
            Err(RebindRefusal::AlreadyBound) => Ok(None),
            Err(error) => Err(error),
        }
    }
}
