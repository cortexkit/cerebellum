//! Resolve Chrome Stable through the discovery used for Windows launches.

use super::{resolution::ResolutionFailure, BrowserProduct, BrowserTiming};
use crate::windows_launch::discovery::{
    DiscoveryError, DiscoveryRoots, PreparedExecutable, SkipReason,
};

pub(crate) fn resolve(
    roots: &DiscoveryRoots,
    product: BrowserProduct,
) -> Result<PreparedExecutable, ResolutionFailure> {
    let BrowserProduct::ChromeStable = product;
    let config = BrowserTiming::default().into_pathless_config();
    roots.prepare(&config).map_err(|error| match error {
        DiscoveryError::Exhausted { skipped, .. }
            if roots.all_roots_known()
                && skipped
                    .iter()
                    .all(|skip| skip.reason == SkipReason::Missing) =>
        {
            ResolutionFailure::NotInstalled
        }
        // A wrong-machine install or an unreadable root is not confirmed absence.
        _ => ResolutionFailure::Unverified,
    })
}

#[cfg(test)]
mod tests;
