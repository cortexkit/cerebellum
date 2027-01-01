//! Installed-package lookup and the evidence required to remove saved grants.

use std::borrow::Borrow;

#[cfg(feature = "module-test-support")]
use cerebellum_ability::package::PackageError;
use cerebellum_ability::{
    package::{builtin_guide, builtin_manifest, parse_builtin, Package, HOST_BUILTINS},
    Platform, Token,
};

use super::{builtin, Reconciler, SelectedCopy, SelectionError};

#[cfg(feature = "module-test-support")]
mod packaged;

/// The answer for one name.
#[derive(Debug)]
pub enum Lookup<T, E> {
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

    #[cfg(feature = "module-test-support")]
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
pub struct Absent {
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

pub enum ResolvedPackage {
    Local(Package),
    Applied(SelectedCopy),
}

impl ResolvedPackage {
    pub fn package(&self) -> &Package {
        match self {
            Self::Local(package) => package,
            Self::Applied(selected) => &selected.copy.package,
        }
    }

    pub fn selected(&self) -> Option<&SelectedCopy> {
        match self {
            Self::Local(_) => None,
            Self::Applied(selected) => Some(selected),
        }
    }
}

#[derive(Debug)]
pub enum ResolutionError {
    /// The ability is installed, but its copy can't be used.
    Applied(SelectionError),
    #[cfg(feature = "module-test-support")]
    Local(PackageError),
}

impl ResolutionError {
    /// Only a published selection error has an installed-copy cause.
    pub fn selection_error(&self) -> Option<&SelectionError> {
        match self {
            Self::Applied(error) => Some(error),
            #[cfg(feature = "module-test-support")]
            Self::Local(_) => None,
        }
    }
}

pub fn resolution_reply(error: ResolutionError) -> serde_json::Value {
    use crate::ability_catalog::wording::catalog_refusal;
    use serde_json::json;

    match error {
        ResolutionError::Applied(SelectionError::Checking) => json!({
            "outcome": "unavailable",
            "remedy": "The list of installed abilities is being checked. Try again in a minute.",
        }),
        ResolutionError::Applied(error) => catalog_refusal(error.code()),
        #[cfg(feature = "module-test-support")]
        ResolutionError::Local(error) => json!({"outcome": error.code(), "detail": {
            "field": error.field, "reason": error.reason.as_str(),
        }}),
    }
}

#[cfg(test)]
mod resolution_replies;

/// Only the build script determines the reviewed set. Callers opening a store
/// or looking up an ability cannot supply their own list of keys.
pub fn host_builtin_reviewed(
    builtin: &cerebellum_ability::package::HostBuiltin,
    platform: Platform,
) -> bool {
    let platform = match platform {
        Platform::MacOs => "macos",
        Platform::Windows => "windows",
        Platform::Linux => "linux",
    };
    builtin.platform == platform
        && env!("CEREBELLUM_BOUND_HOST_BUILTINS")
            .split(',')
            .any(|key| key == builtin.review_key)
}

#[cfg(any(test, permission_fixtures))]
type TestPackageReader = dyn Fn(&str) -> Option<Package> + Sync + Send;

#[derive(Clone, Copy)]
pub struct ReadOffers<'a> {
    readers: &'a [Token],
    platform: Platform,
    #[cfg(any(test, permission_fixtures))]
    fixture: Option<&'a TestPackageReader>,
    #[cfg(feature = "module-test-support")]
    folder: Option<&'a std::path::Path>,
}

impl<'a> ReadOffers<'a> {
    pub fn new(readers: &'a [Token], platform: Platform) -> Self {
        Self {
            readers,
            platform,
            #[cfg(any(test, permission_fixtures))]
            fixture: None,
            #[cfg(feature = "module-test-support")]
            folder: None,
        }
    }

    #[cfg(any(test, permission_fixtures))]
    pub fn with_fixture(mut self, fixture: Option<&'a TestPackageReader>) -> Self {
        self.fixture = fixture;
        self
    }

    #[cfg(feature = "module-test-support")]
    pub fn with_folder(mut self, folder: Option<&'a std::path::Path>) -> Self {
        self.folder = folder;
        self
    }
}

pub fn read_available(
    catalog: Option<&Reconciler>,
    offers: ReadOffers<'_>,
    name: &str,
) -> Option<ResolvedPackage> {
    read_installed(catalog, offers, name, true).available()
}

pub(crate) fn read_installed(
    catalog: Option<&Reconciler>,
    offers: ReadOffers<'_>,
    name: &str,
    isolated: bool,
) -> Lookup<ResolvedPackage, ResolutionError> {
    if builtin(name) {
        // The build reserves the names of all its built-in abilities, so one
        // that it doesn't offer is never an uninstalled package.
        return offered_builtins(offers)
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
    #[cfg(any(test, permission_fixtures, feature = "module-test-support"))]
    if let Some(found) = isolated.then(|| stand_in(offers, name)).flatten() {
        return found.map(ResolvedPackage::Local);
    }
    #[cfg(not(any(test, permission_fixtures, feature = "module-test-support")))]
    let _ = isolated;
    // A restored backup brings the permissions back but not the installed
    // abilities. Until the first refresh, a missing package proves nothing.
    if catalog.is_none_or(|catalog| catalog.never_refreshed()) {
        return Lookup::NotOffered;
    }
    Lookup::Absent(Absent::new(name))
}

/// A fixture callback can supply a package, but only a checked source can
/// establish that the package is absent.
#[cfg(any(test, permission_fixtures, feature = "module-test-support"))]
fn stand_in(offers: ReadOffers<'_>, name: &str) -> Option<Lookup<Package, ResolutionError>> {
    let (_scope, _package) = ability_name_parts(name)?;
    #[cfg(any(test, permission_fixtures))]
    if let Some(package) = offers.fixture.and_then(|resolve| resolve(name)) {
        return Some(Lookup::Available(package));
    }
    #[cfg(feature = "module-test-support")]
    if let Some(folder) = offers.folder {
        let platform = offers.platform;
        return Some(
            packaged::resolve(folder, name, (_scope, _package), platform)
                .map_err(ResolutionError::Local),
        );
    }
    None
}

pub const fn platform() -> Platform {
    if cfg!(target_os = "macos") {
        Platform::MacOs
    } else if cfg!(target_os = "windows") {
        Platform::Windows
    } else {
        Platform::Linux
    }
}

pub fn ability_name_parts(ability: &str) -> Option<(&str, &str)> {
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

pub fn offered_builtins(
    offers: ReadOffers<'_>,
) -> impl Iterator<Item = (Package, &'static str)> + '_ {
    offers
        .readers
        .iter()
        .filter(move |&&token| {
            token != Token::Notes || (cfg!(notes_reviewed) && offers.platform == Platform::MacOs)
        })
        .map(move |&token| {
            (
                reader_manifest(offers.platform, token),
                reader_guide(offers.platform, token),
            )
        })
        .chain(HOST_BUILTINS.iter().filter_map(move |builtin| {
            host_builtin_reviewed(builtin, offers.platform)
                .then_some((builtin.manifest, builtin.guide))
        }))
        .map(|(manifest, guide)| {
            (
                parse_builtin(manifest).expect("the compiled-in ability manifest is valid"),
                guide,
            )
        })
}

pub fn reader_manifest(_platform: Platform, token: Token) -> &'static [u8] {
    #[cfg(organizer_changes_reviewed)]
    if _platform == Platform::MacOs {
        return cerebellum_ability::package::builtin_organizer_changes_manifest(token)
            .unwrap_or_else(|| builtin_manifest(token));
    }
    builtin_manifest(token)
}

pub fn reader_guide(_platform: Platform, token: Token) -> &'static str {
    #[cfg(organizer_changes_reviewed)]
    if _platform == Platform::MacOs {
        return cerebellum_ability::package::builtin_organizer_changes_guide(token)
            .unwrap_or_else(|| builtin_guide(token));
    }
    builtin_guide(token)
}

#[cfg(test)]
#[test]
fn notes_is_only_in_reviewed_mac_offers_not_an_absent_package() {
    use cerebellum_ability::package::NOTES_NAME;

    let tokens = [Token::Notes];
    for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
        let offers = ReadOffers::new(&tokens, platform);
        let reviewed = cfg!(notes_reviewed) && platform == Platform::MacOs;
        assert_eq!(
            offered_builtins(offers).any(|(package, _)| package.manifest()["name"] == NOTES_NAME),
            reviewed
        );
        let result = read_installed(None, offers, NOTES_NAME, false);
        assert!(if reviewed {
            matches!(result, Lookup::Available(_))
        } else {
            matches!(result, Lookup::NotOffered)
        });
    }
}
