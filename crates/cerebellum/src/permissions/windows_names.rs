use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use cerebellum_ability::label::clean_app_name;
use cerebellum_computer::platform::windows::identity::{
    is_package_requirement, package_requirement, packaged::SIGNATURE_KIND_STORE, Principal,
};
use cerebellum_windows::PackageApplicationRegistration;

use crate::computer_capability::apps::{StoredApp, TargetResolver};

pub(crate) fn verified_windows_names(
    resolver: &dyn TargetResolver,
    apps: Vec<StoredApp>,
    deadline: Instant,
) -> BTreeMap<StoredApp, String> {
    let candidates: Vec<_> = apps
        .into_iter()
        .filter_map(|app| {
            let principal = app.0.parse().ok()?;
            match principal {
                Principal::Packaged { .. } if is_package_requirement(&app.1) => {
                    Some((app, principal))
                }
                _ => None,
            }
        })
        .collect();
    let families: BTreeSet<_> = candidates
        .iter()
        .filter_map(|(_, principal)| match principal {
            Principal::Packaged { family, .. } => Some(family.clone()),
            _ => None,
        })
        .collect();
    if families.is_empty() || Instant::now() >= deadline {
        return BTreeMap::new();
    }
    let Ok(registrations) = resolver.windows_permission_registrations(&families, deadline) else {
        return BTreeMap::new();
    };
    candidates
        .into_iter()
        .filter_map(|(app, principal)| {
            let Principal::Packaged { family, .. } = &principal else {
                return None;
            };
            let [Ok(registration)] = registrations.get(family)?.as_slice() else {
                return None;
            };
            let name = verified_name(registration, &principal, &app.1)?;
            Some((app, name))
        })
        .collect()
}

fn verified_name(
    registration: &PackageApplicationRegistration,
    principal: &Principal,
    requirement: &str,
) -> Option<String> {
    let Principal::Packaged {
        family,
        application,
    } = principal
    else {
        return None;
    };
    let facts = &registration.before;
    if facts != &registration.after
        || facts.full_name.is_empty()
        || &facts.family != family
        || facts.signature_kind != SIGNATURE_KIND_STORE
        || facts.development_mode
        || !facts.status_ok
        || facts.mutable_path.is_some()
        || !facts.external_paths.is_empty()
        || package_requirement(principal, &facts.publisher).as_deref() != Some(requirement)
    {
        return None;
    }
    // A package can register several distinct apps. Check the exact application
    // user model ID, not just the family that those apps share.
    let mut matching_ids = registration
        .application_ids
        .iter()
        .filter(|id| id.split_once('!') == Some((family.as_str(), application.as_str())));
    matching_ids.next()?;
    if matching_ids.next().is_some() {
        return None;
    }
    clean_app_name(&facts.name)
}
