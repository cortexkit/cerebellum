//! Select a direct Linux browser image using the system package inventory.

use super::{
    resolution::{ResolutionBudget, ResolutionFailure},
    BrowserProduct,
};
use crate::browser_launch::VerifiedExecutableIdentity;
use cerebellum_linux::{
    desktop_entry::{
        read_dpkg_package_status, read_rpm_chrome_stable_status_until, read_system_helper_until,
        DpkgPackageStatus, PackageReading, PackageSource, RpmChromeStableStatus,
        SystemHelperReading,
    },
    identity::{IdentityReader, Refusal},
};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, Metadata},
    io::{self, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[cfg(test)]
pub(crate) mod launch_diagnostics;
#[cfg(test)]
use launch_diagnostics::{note, Phase};

#[derive(Debug)]
pub(crate) struct HeldExecutable {
    pub(crate) path: PathBuf,
    pub(crate) file: File,
    pub(crate) metadata: Metadata,
    pub(crate) package: PackageReading,
    pub(crate) identity: VerifiedExecutableIdentity,
}

pub(crate) struct Candidate {
    path: &'static Path,
    package: &'static str,
    pub(crate) packages: PackageSource,
}

impl From<BrowserProduct> for Candidate {
    fn from(product: BrowserProduct) -> Self {
        match product {
            BrowserProduct::ChromeStable => Self {
                path: Path::new("/opt/google/chrome/chrome"),
                package: "google-chrome-stable",
                packages: PackageSource::DpkgOrRpm,
            },
            BrowserProduct::DebianChromium => Self {
                path: Path::new("/usr/lib/chromium/chromium"),
                package: "chromium",
                packages: PackageSource::DpkgOnly,
            },
        }
    }
}

trait PackageEvidence {
    fn image(&self, candidate: &Candidate, deadline: Instant) -> io::Result<SystemHelperReading>;
    fn dpkg_status(&self, package: &str) -> Result<DpkgPackageStatus, Refusal>;
    fn rpm_chrome_status(&self, deadline: Instant) -> Result<RpmChromeStableStatus, Refusal>;
}

impl PackageEvidence for IdentityReader {
    fn image(&self, candidate: &Candidate, deadline: Instant) -> io::Result<SystemHelperReading> {
        read_system_helper_until(self, candidate.path, deadline, candidate.packages)
    }

    fn dpkg_status(&self, package: &str) -> Result<DpkgPackageStatus, Refusal> {
        read_dpkg_package_status(package)
    }

    fn rpm_chrome_status(&self, deadline: Instant) -> Result<RpmChromeStableStatus, Refusal> {
        read_rpm_chrome_stable_status_until(self, deadline)
    }
}

pub(crate) fn resolve(
    reader: &IdentityReader,
    product: BrowserProduct,
    budget: ResolutionBudget,
) -> Result<HeldExecutable, ResolutionFailure> {
    resolve_with(reader, product, budget)
}

fn resolve_with(
    reader: &impl PackageEvidence,
    product: BrowserProduct,
    budget: ResolutionBudget,
) -> Result<HeldExecutable, ResolutionFailure> {
    let candidate = Candidate::from(product);
    let now = Instant::now();
    #[cfg(test)]
    if budget.remaining_at(now, Duration::MAX).is_none() {
        note(Phase::DeadlineElapsed);
    }
    let deadline = now
        + budget
            .remaining_at(now, Duration::MAX)
            .ok_or(ResolutionFailure::Expired)?;
    #[cfg(test)]
    note(Phase::ReadExecutable);
    let image = reader.image(&candidate, deadline);
    #[cfg(test)]
    if let Err(error) = &image {
        launch_diagnostics::note_read_failure(error);
    }
    check_deadline(deadline)?;
    let outcome = match image {
        Ok(image) => verify(&candidate, image),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            #[cfg(test)]
            note(Phase::CheckPackageAbsence);
            confirm_absence(reader, &candidate, deadline).and(Err(ResolutionFailure::NotInstalled))
        }
        Err(_) => Err(ResolutionFailure::Unverified),
    };
    check_deadline(deadline)?;
    #[cfg(test)]
    note((
        Phase::Resolved,
        outcome.as_ref().map(|_| ()).map_err(|error| *error),
    ));
    outcome
}

fn confirm_absence(
    reader: &impl PackageEvidence,
    candidate: &Candidate,
    deadline: Instant,
) -> Result<(), ResolutionFailure> {
    let dpkg = reader
        .dpkg_status(candidate.package)
        .map_err(|_| ResolutionFailure::Unverified)?;
    if dpkg == DpkgPackageStatus::Installed {
        return Err(ResolutionFailure::Unverified);
    }
    if matches!(candidate.packages, PackageSource::DpkgOnly) {
        return if dpkg == DpkgPackageStatus::NotInstalled {
            Ok(())
        } else {
            Err(ResolutionFailure::Unverified)
        };
    }
    check_deadline(deadline)?;
    let rpm = reader
        .rpm_chrome_status(deadline)
        .map_err(|_| ResolutionFailure::Unverified)?;
    match (dpkg, rpm) {
        (
            DpkgPackageStatus::NotInstalled,
            RpmChromeStableStatus::NoDatabase | RpmChromeStableStatus::NotInstalled,
        )
        | (DpkgPackageStatus::NoDatabase, RpmChromeStableStatus::NotInstalled) => Ok(()),
        _ => Err(ResolutionFailure::Unverified),
    }
}

fn verify(
    candidate: &Candidate,
    reading: SystemHelperReading,
) -> Result<HeldExecutable, ResolutionFailure> {
    let SystemHelperReading {
        mut file,
        resolved_path,
        before,
        after,
        magic,
        package,
    } = reading;
    let refused = ResolutionFailure::Unverified;
    #[cfg(test)]
    match &package {
        Err(reason) => note((Phase::PackageLookupFailed, reason)),
        Ok(None) => note(Phase::PackageRecordAbsent),
        Ok(Some(_)) => {}
    }
    let package = package.map_err(|_| refused)?.ok_or(refused)?;
    let subject_matches = package
        .subject
        .split_once(':')
        .is_some_and(|(source, name)| {
            name == candidate.package
                && (source == "dpkg"
                    || (source == "rpm" && matches!(candidate.packages, PackageSource::DpkgOrRpm)))
        });
    #[cfg(test)]
    note((
        Phase::VerifyExecutable,
        [
            ("canonical_path", resolved_path == candidate.path),
            ("elf", magic == *b"\x7fELF"),
            ("regular", before.is_file()),
            ("executable_mode", before.mode() & 0o111 != 0),
            ("protected_mode", before.mode() & 0o6022 == 0),
            ("package_subject_matches", subject_matches),
            ("checksum_present", !package.expected_checksum.is_empty()),
            (
                "checksum_matches",
                package.expected_checksum == package.observed_checksum,
            ),
            ("unchanged", image_stamp(&before) == image_stamp(&after)),
        ],
    ));
    if resolved_path != candidate.path
        || magic != *b"\x7fELF"
        || !before.is_file()
        || before.mode() & 0o111 == 0
        || before.mode() & 0o6022 != 0
        || !subject_matches
        || package.expected_checksum.is_empty()
        || package.expected_checksum != package.observed_checksum
        || image_stamp(&before) != image_stamp(&after)
    {
        return Err(refused);
    }

    // The package checksum established trust. Hash those same held bytes for
    // comparison with the first executed image, never reopen the install path.
    #[cfg(test)]
    note(Phase::HashHeldImage);
    file.seek(SeekFrom::Start(0)).map_err(|_| refused)?;
    let mut sha256 = Sha256::new();
    io::copy(&mut file, &mut sha256).map_err(|_| refused)?;
    let metadata = file.metadata().map_err(|_| refused)?;
    if image_stamp(&after) != image_stamp(&metadata) {
        return Err(refused);
    }
    Ok(HeldExecutable {
        path: candidate.path.into(),
        file,
        metadata,
        package,
        identity: VerifiedExecutableIdentity::ImageDigest {
            sha256: format!("{:x}", sha256.finalize()),
        },
    })
}

pub(crate) fn image_stamp(metadata: &Metadata) -> (u64, u64, u64, i64, i64, i64, i64) {
    (
        metadata.dev(),
        metadata.ino(),
        metadata.len(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    )
}

fn check_deadline(deadline: Instant) -> Result<(), ResolutionFailure> {
    if Instant::now() >= deadline {
        #[cfg(test)]
        note(Phase::DeadlineElapsed);
        Err(ResolutionFailure::Expired)
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
