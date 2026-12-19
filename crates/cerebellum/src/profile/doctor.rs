//! Read-only registry inspection and confirmed offline rebind application.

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

    /// Apply the confirmed rebind while holding one registry slot across
    /// the transition, its durable provenance record, and the registry update.
    #[cfg(not(windows))]
    pub(crate) fn rebind_managed_root_confirmed(
        &self,
        provenance: &RebindProvenance,
        confirm: impl FnOnce(&RebindReport) -> bool,
    ) -> Result<RebindReport, RebindRefusal> {
        let _lock = self.acquire_rebind_slot_lock()?;
        self.rebind_managed_root_locked(provenance, None, confirm)
    }

    /// Preview the exact rebind transition from an already bounded registry read.
    /// No registry lock or store is opened for writing, and no journal entry is created.
    pub(crate) fn rebind_preview_from_snapshot(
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
