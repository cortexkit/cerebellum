use super::{ProfileKind, ProfileRegistry, RegistryError};
use std::path::Path;

/// Profiles that could have acquired a sign-in before the separate list existed.
pub(crate) fn profiles(root: &Path) -> Result<Vec<(String, String, String)>, RegistryError> {
    let registry = ProfileRegistry::open(root)?;
    Ok(registry
        .read_document()?
        .into_iter()
        .flat_map(|doc| doc.records.into_values())
        .filter_map(|record| {
            let name = match record.kind {
                ProfileKind::Durable => "default".into(),
                ProfileKind::Disposable => format!("disposable:{}", record.session_id?),
            };
            Some((record.project_id, name, record.profile_uuid))
        })
        .collect())
}
