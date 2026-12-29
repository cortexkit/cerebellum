//! Resolve named abilities for module callers that do not alter saved grants.

use crate::{ability::AbilityPlane, ability_access::managed::Abilities};
use cerebellum_ability::package::Package;

pub(crate) use super::reconcile::resolve::{ability_name_parts, ResolutionError, ResolvedPackage};
use super::reconcile::resolve::{offered_builtins, read_installed, ReadOffers};
#[cfg(test)]
pub(crate) use super::reconcile::resolve::{Absent, Lookup};

/// Resolve a package for a module caller without changing the grant store.
pub(crate) fn find(
    consumer: Option<&super::Consumer>,
    abilities: &Abilities,
    name: &str,
) -> Option<ResolvedPackage> {
    let catalog = super::catalog(consumer, name).ok()?;
    read_installed(
        catalog,
        abilities.read_offers(),
        name,
        true,
        crate::ability::REVIEWED_BUILTINS,
    )
    .available()
}

/// The built-in abilities that this build offers here.
pub(crate) fn builtins(abilities: &AbilityPlane) -> impl Iterator<Item = Package> {
    builtins_with_guides(abilities).map(|(package, _)| package)
}

pub(crate) fn builtins_with_guides(
    abilities: &AbilityPlane,
) -> impl Iterator<Item = (Package, &'static str)> {
    offered_builtins(
        ReadOffers::new(abilities.offered(), abilities.platform),
        crate::ability::REVIEWED_BUILTINS,
    )
}
