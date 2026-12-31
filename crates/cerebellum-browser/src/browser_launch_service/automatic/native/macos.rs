use super::{
    deadline, no_walk, read, remaining, AttestedLaunchRequest, ChildFds, VerifiedChild,
    VerifiedLauncher,
};
use crate::browser_choice::{
    macos::{self, HeldExecutable},
    resolution::{ResolutionBudget, ResolutionFailure},
    BrowserProduct,
};
use crate::browser_launch::{
    AttestedLaunchError, BrowserProcessGeneration, ExecutableIdentityChain,
    ExecutableIdentityClaim, PlatformLaunchError, VerifiedExecutableIdentity,
};
use cerebellum_macos::{
    BarredChild, BundleCodeReading, ProcessGeneration, ReleasedChild, RequirementCheck, SpawnError,
    CHROME_PARENT_REQUIREMENT,
};
use std::{path::Path, sync::Arc};

pub(in super::super) fn resolve(
    product: BrowserProduct,
    budget: ResolutionBudget,
) -> Result<Box<dyn VerifiedLauncher>, ResolutionFailure> {
    let held = macos::resolve(product, budget)?;
    Ok(Box::new(Launcher {
        held: Arc::new(held),
        requirement: CHROME_PARENT_REQUIREMENT,
        #[cfg(any(test, browser_fixtures))]
        bundle_fixture: None,
    }))
}

struct Launcher {
    held: Arc<HeldExecutable>,
    requirement: &'static str,
    #[cfg(any(test, browser_fixtures))]
    bundle_fixture: Option<fn(&Path) -> BundleCodeReading>,
}

impl VerifiedLauncher for Launcher {
    fn path(&self) -> &Path {
        &self.held.image.path
    }

    fn identity(&self) -> &VerifiedExecutableIdentity {
        &self.held.identity
    }

    fn verify_install(&self, budget: ResolutionBudget) -> Result<(), ()> {
        let held = self.held.clone();
        let requirement = self.requirement;
        #[cfg(any(test, browser_fixtures))]
        let bundle_fixture = self.bundle_fixture;
        read(budget, move |budget| {
            held.image.unchanged().map_err(|_| ())?;
            remaining(budget)?;
            #[cfg(any(test, browser_fixtures))]
            let fixture = bundle_fixture.map(|read| read(&held.bundle));
            #[cfg(not(any(test, browser_fixtures)))]
            let fixture = None;
            let reading = match fixture {
                Some(reading) => reading,
                None => cerebellum_macos::bundle_code_requirement_all_architectures(
                    &held.bundle,
                    requirement,
                )
                .map_err(|_| ())?,
            };
            remaining(budget)?;
            if !matches!(reading, BundleCodeReading::Satisfied { main_executable } if main_executable == held.image.path)
            {
                return Err(());
            }
            held.image.unchanged().map_err(|_| ())
        })
    }

    fn spawn_barred(
        &self,
        request: &AttestedLaunchRequest,
        fds: ChildFds,
        budget: ResolutionBudget,
    ) -> Result<Box<dyn VerifiedChild + '_>, AttestedLaunchError> {
        let child = cerebellum_macos::spawn_barred_until(
            self.path(),
            &request.arguments,
            &request.environment,
            fds.command,
            fds.response,
            deadline(budget).map_err(|()| AttestedLaunchError::SpawnFailed)?,
        )
        .map_err(|error| match error {
            SpawnError::TerminationUnproven => AttestedLaunchError::TerminationOrReapFailed,
            SpawnError::Spawn(_) | SpawnError::ProcessMissing => {
                AttestedLaunchError::ImageAttestationFailed {
                    expected_identity: self.identity().display_identity(),
                }
            }
            _ => AttestedLaunchError::SpawnFailed,
        })?;
        Ok(Box::new(Child {
            child,
            launcher: self,
        }))
    }
}

struct Child<'a> {
    child: BarredChild,
    launcher: &'a Launcher,
}

impl VerifiedChild for Child<'_> {
    fn generation(&self) -> BrowserProcessGeneration {
        self.child.generation().into()
    }

    fn verify_first_image(&self, budget: ResolutionBudget) -> Result<ExecutableIdentityChain, ()> {
        let generation = self.child.generation();
        let held = self.launcher.held.clone();
        let requirement = self.launcher.requirement;
        read(budget, move |budget| {
            first_image(&held, generation, requirement, budget)
        })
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
    requirement: &str,
    budget: ResolutionBudget,
) -> Result<ExecutableIdentityChain, ()> {
    require_generation(generation)?;
    remaining(budget)?;
    // The resolution worker must hold its permit for the entire signing read,
    // including any time the platform spends on it after the caller times out.
    let requirement =
        cerebellum_macos::code_satisfies_requirement_blocking(generation.pid, requirement)
            .map_err(|_| ())?;
    if !matches!(requirement, RequirementCheck::Satisfied) {
        return Err(());
    }
    remaining(budget)?;
    let image = cerebellum_macos::executed_image_identity(generation.pid).map_err(|_| ())?;
    require_generation(generation)?;
    let claim = ExecutableIdentityClaim::CodeSigned {
        signing_identifier: image.signing_identifier,
        unique_code_hash: image.unique_code_hash,
    };
    if !held.identity.admits(&claim) {
        return Err(());
    }
    Ok(no_walk(&held.image.path, claim))
}

fn require_generation(generation: ProcessGeneration) -> Result<(), ()> {
    (cerebellum_macos::process_start_time_micros(generation.pid)
        == Some(generation.start_time_micros))
    .then_some(())
    .ok_or(())
}

#[cfg(any(test, browser_fixtures))]
pub(in super::super) fn fixture(
    path: &Path,
    budget: ResolutionBudget,
) -> Box<dyn VerifiedLauncher> {
    let bundle = path.ancestors().nth(3).unwrap();
    let held = HeldExecutable::for_fixture(bundle.into(), budget);
    assert_eq!(held.image.path, path);
    Box::new(Launcher {
        held: Arc::new(held),
        requirement: "identifier \"ckdev.barred-shell\"",
        bundle_fixture: Some(|bundle| BundleCodeReading::Satisfied {
            main_executable: bundle.join("Contents/MacOS/Google Chrome"),
        }),
    })
}
