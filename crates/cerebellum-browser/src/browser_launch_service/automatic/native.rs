//! Bind the held install to the child's first executable image without letting it run.

use super::{
    AttestedLaunchRequest, ChildFds, ExecutableIdentityChain, ResolutionBudget, ResolutionFailure,
    ResolutionWorkers, VerifiedChild, VerifiedLauncher,
};
use crate::browser_launch::{ExecutableIdentityClaim, ExecutableIdentityRecord};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(super) use linux::resolve;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(any(test, browser_fixtures), target_os = "linux"))]
pub(super) use linux::{fixture, fixture_with_package_subject};
#[cfg(all(any(test, browser_fixtures), target_os = "macos"))]
pub(super) use macos::fixture;
#[cfg(target_os = "macos")]
pub(super) use macos::resolve;

fn remaining(budget: ResolutionBudget) -> Result<Duration, ()> {
    budget.remaining_at(Instant::now(), Duration::MAX).ok_or(())
}

fn deadline(budget: ResolutionBudget) -> Result<Instant, ()> {
    let now = Instant::now();
    Ok(now + budget.remaining_at(now, Duration::MAX).ok_or(())?)
}

fn read<T: Send + 'static>(
    budget: ResolutionBudget,
    read: impl FnOnce(ResolutionBudget) -> Result<T, ()> + Send + 'static,
) -> Result<T, ()> {
    // Filesystem and signing reads can stall in the OS. Unlike the native
    // process barrier, these workers have no authority to release the child.
    let place = ResolutionWorkers::shared()
        .place_blocking(budget, || Ok::<_, ()>(()))?
        .ok_or(())?;
    let (reply, result) = mpsc::channel();
    place
        .start_read(
            budget,
            move |budget| read(budget).map_err(|()| ResolutionFailure::Unverified),
            move |reading| {
                let _ = reply.send(reading);
            },
        )
        .map_err(|_| ())?;
    result
        .recv_timeout(remaining(budget)?)
        .map_err(|_| ())?
        .map_err(|_| ())
}

fn no_walk(path: &Path, claim: ExecutableIdentityClaim) -> ExecutableIdentityChain {
    ExecutableIdentityChain::NoWalkPerformed {
        attestation: ExecutableIdentityRecord {
            claim,
            path: Some(path.into()),
        },
    }
}
