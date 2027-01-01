//! Resolve named abilities for module callers that do not alter saved grants.

use crate::ability::{managed::Abilities, AbilityPlane};
use cerebellum_ability::package::Package;

pub use super::reconcile::resolve::{ability_name_parts, ResolutionError, ResolvedPackage};
use super::reconcile::resolve::{offered_builtins, read_available, ReadOffers};

/// Resolve a package for a module caller without changing the grant store.
pub fn find(
    consumer: Option<&super::Consumer>,
    abilities: &Abilities,
    name: &str,
) -> Option<ResolvedPackage> {
    let catalog = super::catalog(consumer, name).ok()?;
    read_available(catalog, abilities.read_offers(), name)
}

/// The built-in abilities that this build offers here.
pub fn builtins(abilities: &AbilityPlane) -> impl Iterator<Item = Package> {
    builtins_with_guides(abilities).map(|(package, _)| package)
}

pub fn builtins_with_guides(
    abilities: &AbilityPlane,
) -> impl Iterator<Item = (Package, &'static str)> {
    offered_builtins(ReadOffers::new(abilities.offered(), abilities.platform))
}
