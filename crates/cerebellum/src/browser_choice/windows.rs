//! Resolve Chrome Stable through the discovery used for Windows launches.

#[cfg(test)]
use super::BrowserTiming;
use super::{resolution::ResolutionFailure, BrowserProduct};
use crate::windows_launch::discovery::{
    DiscoveryError, DiscoveryRoots, PreparedExecutable, SkipReason, CHROME_PUBLISHER,
};

pub(crate) fn resolve(
    roots: &DiscoveryRoots,
    product: BrowserProduct,
) -> Result<PreparedExecutable, ResolutionFailure> {
    let BrowserProduct::ChromeStable = product;
    roots
        .prepare_executable(None, CHROME_PUBLISHER)
        .map_err(|error| match error {
            DiscoveryError::Exhausted { skipped, .. }
                if roots.all_roots_known()
                    && skipped
                        .iter()
                        .all(|skip| skip.reason == SkipReason::Missing) =>
            {
                ResolutionFailure::NotInstalled
            }
            // An install for another architecture or an unreadable root does not prove absence.
            _ => ResolutionFailure::Unverified,
        })
}

#[cfg(test)]
pub(crate) mod tests;
