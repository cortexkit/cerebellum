//! Read Chrome's fixed install locations without opening a browser process.

mod installed_file;

use super::{
    resolution::{ResolutionBudget, ResolutionFailure},
    BrowserProduct,
};
use crate::browser_launch::VerifiedExecutableIdentity;
use cerebellum_macos::{BundleCodeReading, CHROME_PARENT_REQUIREMENT};
use installed_file::InstalledFile;
use std::{
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const MACHINE_APPLICATIONS: &str = "/Applications";
const BUNDLE_NAME: &str = "Google Chrome.app";
const EXECUTABLE: &str = "Contents/MacOS/Google Chrome";
const SIGNING_IDENTIFIER: &str = "com.google.Chrome";

#[derive(Debug)]
#[cfg_attr(not(test), expect(dead_code, reason = "settings cutover"))]
pub(crate) struct HeldExecutable {
    pub(crate) bundle: PathBuf,
    pub(crate) image: InstalledFile,
    pub(crate) identity: VerifiedExecutableIdentity,
}

trait BundleEvidence {
    fn console_home(&self) -> io::Result<Option<PathBuf>>;
    fn requirement(&self, bundle: &Path, requirement: &str) -> Result<BundleCodeReading, ()>;
    fn slice_identity(
        &self,
        path: &Path,
        budget: ResolutionBudget,
    ) -> Result<VerifiedExecutableIdentity, ()>;
}

struct SystemEvidence;

impl BundleEvidence for SystemEvidence {
    fn console_home(&self) -> io::Result<Option<PathBuf>> {
        cerebellum_macos::console_user_home()
    }

    fn requirement(&self, bundle: &Path, requirement: &str) -> Result<BundleCodeReading, ()> {
        cerebellum_macos::bundle_code_requirement_all_architectures(bundle, requirement)
            .map_err(|_| ())
    }

    fn slice_identity(
        &self,
        path: &Path,
        budget: ResolutionBudget,
    ) -> Result<VerifiedExecutableIdentity, ()> {
        crate::browser_executable_identity::installed_slice_identity(path, budget).map_err(|_| ())
    }
}

/// A blocking preflight for the bounded resolution worker. Detection and
/// launch select the same bundle and read the same evidence on each attempt.
pub(crate) fn resolve(
    product: BrowserProduct,
    budget: ResolutionBudget,
) -> Result<HeldExecutable, ResolutionFailure> {
    match product {
        BrowserProduct::ChromeStable => {
            resolve_with(&SystemEvidence, Path::new(MACHINE_APPLICATIONS), budget)
        }
    }
}

fn resolve_with(
    evidence: &impl BundleEvidence,
    machine_applications: &Path,
    budget: ResolutionBudget,
) -> Result<HeldExecutable, ResolutionFailure> {
    if let Some(proof) = read_candidate(evidence, machine_applications.join(BUNDLE_NAME), budget)? {
        return Ok(proof);
    }
    let home = evidence.console_home();
    check_budget(budget)?;
    let Some(home) = home.map_err(|_| ResolutionFailure::Unverified)? else {
        return Err(ResolutionFailure::NotInstalled);
    };
    let bundle = home.join("Applications").join(BUNDLE_NAME);
    read_candidate(evidence, bundle, budget)?.ok_or(ResolutionFailure::NotInstalled)
}

fn read_candidate(
    evidence: &impl BundleEvidence,
    bundle: PathBuf,
    budget: ResolutionBudget,
) -> Result<Option<HeldExecutable>, ResolutionFailure> {
    check_budget(budget)?;
    let image = InstalledFile::open(&bundle);
    check_budget(budget)?;
    let Some(image) = image.map_err(|_| ResolutionFailure::Unverified)? else {
        return Ok(None);
    };

    let requirement = evidence.requirement(&bundle, CHROME_PARENT_REQUIREMENT);
    check_budget(budget)?;
    let Ok(BundleCodeReading::Satisfied { main_executable }) = requirement else {
        return Err(ResolutionFailure::Unverified);
    };
    if main_executable != image.path {
        return Err(ResolutionFailure::Unverified);
    }
    check_unchanged(&image, budget)?;

    let identity = evidence.slice_identity(&image.path, budget);
    check_budget(budget)?;
    let identity = identity.map_err(|_| ResolutionFailure::Unverified)?;
    if !matches!(&identity, VerifiedExecutableIdentity::CodeSignedFile {
        signing_identifier, slice_code_hashes,
    } if signing_identifier == SIGNING_IDENTIFIER && !slice_code_hashes.is_empty())
    {
        return Err(ResolutionFailure::Unverified);
    }
    check_unchanged(&image, budget)?;
    Ok(Some(HeldExecutable {
        bundle,
        image,
        identity,
    }))
}

fn check_budget(budget: ResolutionBudget) -> Result<(), ResolutionFailure> {
    budget
        .remaining_at(Instant::now(), Duration::MAX)
        .map(|_| ())
        .ok_or(ResolutionFailure::Expired)
}

fn check_unchanged(
    image: &InstalledFile,
    budget: ResolutionBudget,
) -> Result<(), ResolutionFailure> {
    let reading = image.unchanged();
    check_budget(budget)?;
    reading.map_err(|_| ResolutionFailure::Unverified)
}

#[cfg(test)]
mod tests;
