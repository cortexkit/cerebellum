//! What the name of an ability stands for in this build, on this computer.
//!
//! Everything that looks up a named ability asks [`find`]. When a package was
//! uninstalled, the saved permissions for it are removed for every agent. So
//! "not installed" is an answer of its own, which carries the proof that such
//! a removal takes, and only this file can make that proof.

use std::borrow::Borrow;

#[cfg(feature = "test-support")]
use cerebellum_ability::package::PackageError;
use cerebellum_ability::package::{
    builtin_guide, builtin_manifest, parse_builtin, Package, HOST_BUILTINS,
};

use super::reconcile::{builtin, catalog, SelectedCopy, SelectionError};
use crate::{
    ability::AbilityPlane, ability_access::managed::Abilities, ability_grants::StoreError,
};

#[cfg(feature = "test-support")]
mod packaged;

/// The answer for one name.
#[derive(Debug)]
pub(crate) enum Lookup<T, E> {
    Available(T),
    /// This build knows the ability but doesn't offer it here, or this computer
    /// has never been told which abilities are installed. Whoever asked gets
    /// the same answer as for a name nobody knows, but the saved permissions
    /// stay for the time when the ability is there.
    NotOffered,
    /// No such package is installed.
    Absent(Absent),
    /// It can't be told, or the package that is there can't be used.
    Failed(E),
}

impl<T, E> Lookup<T, E> {
    /// For callers that need the package itself and do nothing without it.
    pub(crate) fn available(self) -> Option<T> {
        match self {
            Self::Available(found) => Some(found),
            Self::NotOffered | Self::Absent(_) | Self::Failed(_) => None,
        }
    }

    pub(crate) fn map<U>(self, change: impl FnOnce(T) -> U) -> Lookup<U, E> {
        match self {
            Self::Available(found) => Lookup::Available(change(found)),
            Self::NotOffered => Lookup::NotOffered,
            Self::Absent(absent) => Lookup::Absent(absent),
            Self::Failed(error) => Lookup::Failed(error),
        }
    }

    pub(crate) fn map_err<F>(self, change: impl FnOnce(E) -> F) -> Lookup<T, F> {
        match self {
            Self::Available(found) => Lookup::Available(found),
            Self::NotOffered => Lookup::NotOffered,
            Self::Absent(absent) => Lookup::Absent(absent),
            Self::Failed(error) => Lookup::Failed(change(error)),
        }
    }
}

/// Proof that a lookup found no package with this name. Removing the saved
/// permissions of an uninstalled ability takes one, so no other answer and no
/// error can lead there. Don't give it a public constructor.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct Absent {
    name: String,
}

impl Absent {
    fn new(name: &str) -> Self {
        Self { name: name.into() }
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    #[cfg(test)]
    pub(crate) fn for_test(name: &str) -> Self {
        Self::new(name)
    }
}

/// Lets a map keyed by the proof be asked by name. The derived order and
/// equality are those of the name alone, as this requires.
impl Borrow<str> for Absent {
    fn borrow(&self) -> &str {
        &self.name
    }
}

pub(crate) enum ResolvedPackage {
    Local(Package),
    Applied(SelectedCopy),
}

impl ResolvedPackage {
    pub(crate) fn package(&self) -> &Package {
        match self {
            Self::Local(package) => package,
            Self::Applied(selected) => &selected.copy.package,
        }
    }

    pub(crate) fn selected(&self) -> Option<&SelectedCopy> {
        match self {
            Self::Local(_) => None,
            Self::Applied(selected) => Some(selected),
        }
    }
}

#[derive(Debug)]
pub(crate) enum ResolutionError {
    /// The installed abilities can't be read.
    Catalog(StoreError),
    /// The ability is installed, but its copy can't be used.
    Applied(SelectionError),
    #[cfg(feature = "test-support")]
    Local(PackageError),
}

/// Look up one name. A caller that pairs the answer with saved permissions
/// holds the catalog's `serving` guard. This may run under the lock of the
/// permission store and doesn't enter that store.
pub(crate) fn find(
    consumer: Option<&super::Consumer>,
    abilities: &Abilities,
    name: &str,
) -> Lookup<ResolvedPackage, ResolutionError> {
    if builtin(name) {
        // The build reserves the names of all its built-in abilities, so one
        // that it doesn't offer is never an uninstalled package.
        return builtins(&abilities.abilities)
            .find(|package| package.manifest()["name"] == name)
            .map_or(Lookup::NotOffered, |package| {
                Lookup::Available(ResolvedPackage::Local(package))
            });
    }
    let catalog = match catalog(consumer, name) {
        Ok(catalog) => catalog,
        Err(error) => return Lookup::Failed(ResolutionError::Catalog(error)),
    };
    if let Some(catalog) = catalog {
        match catalog.select(name) {
            Ok(Some(selected)) => return Lookup::Available(ResolvedPackage::Applied(selected)),
            Ok(None) => {}
            Err(error) => return Lookup::Failed(ResolutionError::Applied(error)),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Some(found) = stand_in(abilities, name) {
        return found.map(ResolvedPackage::Local);
    }
    // A restored backup brings the permissions back but not the installed
    // abilities. Until the first refresh, a missing package proves nothing.
    if catalog.is_some_and(|catalog| catalog.never_refreshed()) {
        return Lookup::NotOffered;
    }
    Lookup::Absent(Absent::new(name))
}

/// The answer of what a test uses in place of the catalog: a function, or a
/// folder of packages. `None` if it uses neither or the name isn't valid.
#[cfg(any(test, feature = "test-support"))]
fn stand_in(abilities: &Abilities, name: &str) -> Option<Lookup<Package, ResolutionError>> {
    let (_scope, _package) = ability_name_parts(name)?;
    #[cfg(test)]
    if let Some(resolve) = &abilities.ability_access_fixture.resolve {
        return Some(match resolve(name) {
            Some(package) => Lookup::Available(package),
            None => Lookup::Absent(Absent::new(name)),
        });
    }
    #[cfg(feature = "test-support")]
    if let Some(folder) = &abilities.ability_package_folder {
        let platform = abilities.abilities.platform;
        return Some(
            packaged::resolve(folder, name, (_scope, _package), platform)
                .map_err(ResolutionError::Local),
        );
    }
    None
}

pub(crate) fn ability_name_parts(ability: &str) -> Option<(&str, &str)> {
    // Same grammar and bounds as the ck-ability/1 package manifest name.
    fn part(s: &str, max: usize) -> bool {
        fn alnum(b: u8) -> bool {
            b.is_ascii_lowercase() || b.is_ascii_digit()
        }
        s.len() <= max
            && s.bytes().next().is_some_and(alnum)
            && s.bytes().all(|b| alnum(b) || b == b'-')
    }
    let (scope, package) = ability.split_once('/')?;
    (part(scope.strip_prefix('@')?, 64) && part(package.strip_prefix("ability-")?, 56))
        .then_some((scope, package))
}

/// The built-in abilities that this build offers here.
pub(crate) fn builtins(abilities: &AbilityPlane) -> impl Iterator<Item = Package> {
    builtins_with_guides(abilities).map(|(package, _)| package)
}

pub(crate) fn builtins_with_guides(
    abilities: &AbilityPlane,
) -> impl Iterator<Item = (Package, &'static str)> {
    let platform = abilities.platform;
    abilities
        .offered()
        .iter()
        .map(|&token| (builtin_manifest(token), builtin_guide(token)))
        .chain(HOST_BUILTINS.iter().filter_map(move |builtin| {
            crate::ability::host_builtin_reviewed(builtin, platform)
                .then_some((builtin.manifest, builtin.guide))
        }))
        .map(|(manifest, guide)| {
            (
                parse_builtin(manifest).expect("the compiled-in ability manifest is valid"),
                guide,
            )
        })
}
