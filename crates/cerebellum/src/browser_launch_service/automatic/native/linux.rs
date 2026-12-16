use super::{
    deadline, no_walk, read, remaining, AttestedLaunchRequest, ChildFds, VerifiedChild,
    VerifiedLauncher,
};
use crate::browser_choice::{
    linux::{self, image_stamp, Candidate, HeldExecutable},
    resolution::{ResolutionBudget, ResolutionFailure},
    BrowserProduct,
};
use crate::browser_launch::{
    AttestedLaunchError, BrowserProcessGeneration, ExecutableIdentityChain,
    ExecutableIdentityClaim, PlatformLaunchError, VerifiedExecutableIdentity,
};
use cerebellum_linux::{
    desktop_entry::{read_system_helper_until, SystemHelperReading},
    identity::IdentityReader,
    BarredChild, ProcessGeneration, ProcessGenerationReading, ReleasedChild, SpawnError,
};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path, sync::Arc};

pub(in super::super) fn resolve(
    product: BrowserProduct,
    budget: ResolutionBudget,
) -> Result<Box<dyn VerifiedLauncher>, ResolutionFailure> {
    let reader = IdentityReader::new().map_err(|_reason| {
        #[cfg(test)]
        {
            use linux::launch_diagnostics::{note, Phase};
            note((Phase::IdentityReaderFailed, _reason));
        }
        ResolutionFailure::Unverified
    })?;
    let source = Candidate::from(product.clone()).packages;
    let held = linux::resolve(&reader, product, budget)?;
    Ok(Box::new(Launcher {
        held: Arc::new(held),
        read_install: Arc::new(move |path, deadline| {
            read_system_helper_until(&reader, path, deadline, source)
        }),
    }))
}

type InstallReader =
    dyn Fn(&Path, std::time::Instant) -> io::Result<SystemHelperReading> + Send + Sync;

struct Launcher {
    held: Arc<HeldExecutable>,
    read_install: Arc<InstallReader>,
}

impl VerifiedLauncher for Launcher {
    fn path(&self) -> &Path {
        &self.held.path
    }

    fn identity(&self) -> &VerifiedExecutableIdentity {
        &self.held.identity
    }

    fn verify_install(&self, budget: ResolutionBudget) -> Result<(), ()> {
        let held = self.held.clone();
        let read_install = self.read_install.clone();
        read(budget, move |budget| {
            let reading = read_install(&held.path, deadline(budget)?).map_err(|_| ())?;
            remaining(budget)?;
            same_install(&held, reading)
        })
    }

    fn spawn_barred(
        &self,
        request: &AttestedLaunchRequest,
        fds: ChildFds,
        budget: ResolutionBudget,
    ) -> Result<Box<dyn VerifiedChild + '_>, AttestedLaunchError> {
        let child = cerebellum_linux::spawn_barred_until(
            self.path(),
            &request.arguments,
            &request.environment,
            fds.command,
            fds.response,
            deadline(budget).map_err(|()| AttestedLaunchError::SpawnFailed)?,
        )
        .map_err(|error| match error {
            SpawnError::TerminationUnproven => AttestedLaunchError::TerminationOrReapFailed,
            SpawnError::UnexpectedStop | SpawnError::ProcessMissing => {
                AttestedLaunchError::ImageAttestationFailed {
                    expected_identity: self.identity().display_identity(),
                }
            }
            _ => AttestedLaunchError::SpawnFailed,
        })?;
        Ok(Box::new(Child {
            child,
            held: &self.held,
        }))
    }
}

fn same_install(held: &HeldExecutable, reading: SystemHelperReading) -> Result<(), ()> {
    let expected = image_stamp(&held.metadata);
    let package = reading.package.map_err(|_| ())?.ok_or(())?;
    if reading.resolved_path != held.path
        || image_stamp(&reading.before) != expected
        || image_stamp(&reading.after) != expected
        || package.subject != held.package.subject
        || package.expected_checksum != held.package.expected_checksum
        || package.observed_checksum != held.package.observed_checksum
        // The package query can outlast the file's name. Recheck the selected
        // path and held descriptor after the query, not only the new open.
        || image_stamp(&fs::symlink_metadata(&held.path).map_err(|_| ())?) != expected
        || image_stamp(&held.file.metadata().map_err(|_| ())?) != expected
    {
        return Err(());
    }
    Ok(())
}

struct Child<'a> {
    child: BarredChild,
    held: &'a Arc<HeldExecutable>,
}

impl VerifiedChild for Child<'_> {
    fn generation(&self) -> BrowserProcessGeneration {
        self.child.generation().into()
    }

    fn verify_first_image(&self, budget: ResolutionBudget) -> Result<ExecutableIdentityChain, ()> {
        let generation = self.child.generation();
        let held = self.held.clone();
        read(budget, move |budget| first_image(&held, generation, budget))
    }

    fn terminate_and_reap(self: Box<Self>) -> Result<(), PlatformLaunchError> {
        self.child
            .terminate_and_reap()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }

    fn release(self: Box<Self>) -> Result<ReleasedChild, PlatformLaunchError> {
        self.child
            .release()
            .map_err(|_| PlatformLaunchError::ProcessControl)
    }
}

fn first_image(
    held: &HeldExecutable,
    generation: ProcessGeneration,
    budget: ResolutionBudget,
) -> Result<ExecutableIdentityChain, ()> {
    require_generation(generation)?;
    let mut image = cerebellum_linux::open_mapped_executable(generation.pid).map_err(|_| ())?;
    let before = image_stamp(&image.metadata().map_err(|_| ())?);
    if before != image_stamp(&held.metadata) {
        return Err(());
    }
    remaining(budget)?;
    let mut digest = Sha256::new();
    io::copy(&mut image, &mut digest).map_err(|_| ())?;
    remaining(budget)?;
    let claim = ExecutableIdentityClaim::ImageDigest {
        sha256: format!("{:x}", digest.finalize()),
    };
    if before != image_stamp(&image.metadata().map_err(|_| ())?) || !held.identity.admits(&claim) {
        return Err(());
    }
    require_generation(generation)?;
    Ok(no_walk(&held.path, claim))
}

fn require_generation(generation: ProcessGeneration) -> Result<(), ()> {
    match cerebellum_linux::process_generation(generation.pid) {
        ProcessGenerationReading::Started {
            boot_id,
            start_ticks,
        } if boot_id == generation.boot_id && start_ticks == generation.start_ticks => Ok(()),
        _ => Err(()),
    }
}

#[cfg(test)]
pub(in super::super) fn fixture(path: &Path, _: ResolutionBudget) -> Box<dyn VerifiedLauncher> {
    fixture_with_package_subject(path, || "dpkg:disposable-test-shell".into())
}

#[cfg(test)]
pub(in super::super) fn fixture_with_package_subject(
    path: &Path,
    package_subject: impl Fn() -> String + Send + Sync + 'static,
) -> Box<dyn VerifiedLauncher> {
    use cerebellum_linux::desktop_entry::PackageReading;

    let file = fs::File::open(path).unwrap();
    let metadata = file.metadata().unwrap();
    let sha256 = format!("{:x}", Sha256::digest(fs::read(path).unwrap()));
    let package = move |checksum: &str| PackageReading {
        subject: package_subject(),
        expected_checksum: checksum.into(),
        observed_checksum: checksum.into(),
    };
    Box::new(Launcher {
        held: Arc::new(HeldExecutable {
            path: path.into(),
            file,
            metadata,
            package: package(&sha256),
            identity: VerifiedExecutableIdentity::ImageDigest { sha256 },
        }),
        // The native tests need no root-owned package install. The reader's
        // fake package claims are backed by separate reads of the fixture.
        read_install: Arc::new(move |path, _| {
            let file = fs::File::open(path)?;
            let before = file.metadata()?;
            let checksum = format!("{:x}", Sha256::digest(fs::read(path)?));
            let after = file.metadata()?;
            Ok(SystemHelperReading {
                file,
                resolved_path: path.into(),
                before,
                after,
                magic: *b"\x7fELF",
                package: Ok(Some(package(&checksum))),
            })
        }),
    })
}
