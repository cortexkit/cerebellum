//! Installed-package lookup and the evidence required to remove saved grants.

use std::borrow::Borrow;

#[cfg(feature = "test-support")]
use cerebellum_ability::package::PackageError;
use cerebellum_ability::{
    package::{builtin_guide, builtin_manifest, parse_builtin, Package, HOST_BUILTINS},
    Platform, Token,
};

use super::{builtin, Reconciler, SelectedCopy, SelectionError};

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
    /// The installed set couldn't be checked, or the selected package can't be used.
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

    #[cfg(feature = "test-support")]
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
    /// The ability is installed, but its copy can't be used.
    Applied(SelectionError),
    #[cfg(feature = "test-support")]
    Local(PackageError),
}

#[derive(Clone, Copy)]
pub(crate) struct ReviewedBuiltins(&'static str);

impl ReviewedBuiltins {
    pub(crate) const fn new(bound_keys: &'static str) -> Self {
        Self(bound_keys)
    }

    pub(crate) fn permits(
        self,
        builtin: &cerebellum_ability::package::HostBuiltin,
        platform: Platform,
    ) -> bool {
        let platform = match platform {
            Platform::MacOs => "macos",
            Platform::Windows => "windows",
            Platform::Linux => "linux",
        };
        builtin.platform == platform && self.0.split(',').any(|key| key == builtin.review_key)
    }
}

#[cfg(test)]
type TestPackageReader = dyn Fn(&str) -> Option<Package> + Sync + Send;

#[derive(Clone, Copy)]
pub(crate) struct ReadOffers<'a> {
    readers: &'a [Token],
    platform: Platform,
    #[cfg(test)]
    fixture: Option<&'a TestPackageReader>,
    #[cfg(feature = "test-support")]
    folder: Option<&'a std::path::Path>,
}

impl<'a> ReadOffers<'a> {
    pub(crate) fn new(readers: &'a [Token], platform: Platform) -> Self {
        Self {
            readers,
            platform,
            #[cfg(test)]
            fixture: None,
            #[cfg(feature = "test-support")]
            folder: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_fixture(mut self, fixture: Option<&'a TestPackageReader>) -> Self {
        self.fixture = fixture;
        self
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn with_folder(mut self, folder: Option<&'a std::path::Path>) -> Self {
        self.folder = folder;
        self
    }
}

pub(crate) fn read_installed(
    catalog: Option<&Reconciler>,
    offers: ReadOffers<'_>,
    name: &str,
    isolated: bool,
    reviewed: ReviewedBuiltins,
) -> Lookup<ResolvedPackage, ResolutionError> {
    if builtin(name) {
        // The build reserves the names of all its built-in abilities, so one
        // that it doesn't offer is never an uninstalled package.
        return offered_builtins(offers, reviewed)
            .map(|(package, _)| package)
            .find(|package| package.manifest()["name"] == name)
            .map_or(Lookup::NotOffered, |package| {
                Lookup::Available(ResolvedPackage::Local(package))
            });
    }
    if let Some(catalog) = catalog {
        match catalog.select(name) {
            Ok(Some(selected)) => return Lookup::Available(ResolvedPackage::Applied(selected)),
            Ok(None) => {}
            Err(error) => return Lookup::Failed(ResolutionError::Applied(error)),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    if let Some(found) = isolated.then(|| stand_in(offers, name)).flatten() {
        return found.map(ResolvedPackage::Local);
    }
    #[cfg(not(any(test, feature = "test-support")))]
    let _ = isolated;
    // A restored backup brings the permissions back but not the installed
    // abilities. Until the first refresh, a missing package proves nothing.
    if catalog.is_none_or(|catalog| catalog.never_refreshed()) {
        return Lookup::NotOffered;
    }
    Lookup::Absent(Absent::new(name))
}

/// The answer of what a test uses in place of the catalog: a function, or a
/// folder of packages. `None` if it uses neither or the name isn't valid.
#[cfg(any(test, feature = "test-support"))]
fn stand_in(offers: ReadOffers<'_>, name: &str) -> Option<Lookup<Package, ResolutionError>> {
    let (_scope, _package) = ability_name_parts(name)?;
    #[cfg(test)]
    if let Some(resolve) = offers.fixture {
        return Some(match resolve(name) {
            Some(package) => Lookup::Available(package),
            None => Lookup::Absent(Absent::new(name)),
        });
    }
    #[cfg(feature = "test-support")]
    if let Some(folder) = offers.folder {
        let platform = offers.platform;
        return Some(
            packaged::resolve(folder, name, (_scope, _package), platform)
                .map_err(ResolutionError::Local),
        );
    }
    None
}

pub(crate) const fn platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::MacOs
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    }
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

pub(crate) fn offered_builtins(
    offers: ReadOffers<'_>,
    reviewed: ReviewedBuiltins,
) -> impl Iterator<Item = (Package, &'static str)> + '_ {
    offers
        .readers
        .iter()
        .map(|&token| (builtin_manifest(token), builtin_guide(token)))
        .chain(HOST_BUILTINS.iter().filter_map(move |builtin| {
            reviewed
                .permits(builtin, offers.platform)
                .then_some((builtin.manifest, builtin.guide))
        }))
        .map(|(manifest, guide)| {
            (
                parse_builtin(manifest).expect("the compiled-in ability manifest is valid"),
                guide,
            )
        })
}
