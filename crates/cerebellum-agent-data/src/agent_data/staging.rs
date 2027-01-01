//! Verify staged imports and build the activation image without changing live labels.

use super::{
    checkpoint::{schema, Cut, Document, Stage},
    *,
};
use crate::private_content::Activated;
use cortexkit_role_agent_data::errors::DigestMismatchDetail;

impl Cut {
    fn saved_import(&self) -> Result<&Value, ErrorBody> {
        self.replies
            .get(Op::Import.method())
            .map(|saved| &saved.request)
            .ok_or_else(|| unavailable("imported cut has no saved import"))
    }

    pub(super) fn check_source_cut(&self, activate: &Value) -> Result<(), ErrorBody> {
        if self.saved_import()?.get("sourceCutId") != activate.get("sourceCutId") {
            return Err(error(
                RefusalCode::InvalidRequest,
                "sourceCutId differs from import",
            ));
        }
        Ok(())
    }

    pub(super) fn check_integrity(
        &self,
        id: &str,
        local: Option<&Activated>,
    ) -> Result<(), ErrorBody> {
        let matches = match &self.stage {
            Some(Stage::Proof(proof)) => {
                let request = Request::decode(Op::Import.method(), self.saved_import()?)?;
                schema::stage_proof(id, &request, &self.payloads) == *proof
            }
            Some(Stage::LegacyApplied(true)) => match local {
                None => true, // Aborting a legacy import must not read the label store.
                Some(local) => {
                    schema::check_cut(id, self, schema::READABLE_VERSION)?;
                    self.payloads
                        .iter()
                        .all(|(owner, payload)| payload.sources.is_subset(&local[owner]))
                }
            },
            _ => return Err(unavailable("imported cut has no valid stage")),
        };
        if !matches {
            return Err(ErrorBody::with_digest_mismatch_detail(
                DigestMismatchDetail::new("staging_digest_mismatch"),
                "staged labels could not be verified",
            ));
        }
        Ok(())
    }
}

/// Return the old view only when the view changes. The writer uses it to
/// restore the privacy barrier after a definitive failure before rename.
pub(super) fn activate(
    document: &mut Document,
    cut: &Cut,
    id: &str,
    marks: &PrivateContent,
) -> Result<Option<Activated>, ErrorBody> {
    let local = marks
        .legacy_agent_labels(cut.payloads.keys())
        .ok_or_else(|| unavailable("private-content labels could not be read"))?;
    cut.check_integrity(id, Some(&local))?;

    let before = document.activated_view();
    document.upgrade_to_v3();
    let activated = document.activated.as_mut().expect("version 3 view");
    for (owner, mut permanent) in local {
        let sources = &cut.payloads[&owner].sources;
        if !sources.is_empty() {
            activated.entry(owner.clone()).or_default().extend(sources);
        }
        if let Some(active) = activated.get(&owner) {
            permanent.extend(active);
        }
        document.last.insert(owner, permanent);
    }
    Ok((*activated != before).then_some(before))
}
