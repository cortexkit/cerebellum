//! How a plane builds its macOS input driver.
//!
//! The service and the desk probes share this, so a probe measures what the
//! service does.

use std::sync::{Arc, Mutex};

use cerebellum_computer::dispatch::UserIdleEstimator;
use cerebellum_computer::platform::MacOs26PlatformDriver;

/// The reviews that admit a driver to what it may do. An absent one refuses.
#[derive(Clone, Debug, Default)]
pub struct MacDriverReviews {
    pub global_dispatch: Option<String>,
    pub takeover_dispatch: Option<String>,
    pub takeover_pointer_fronting: Option<String>,
}

impl MacDriverReviews {
    /// The reviews this build was released with.
    pub(crate) fn of_this_build() -> Self {
        let inputs = crate::runtime::release::compiled_release_inputs();
        Self {
            global_dispatch: inputs.global_dispatch_review_revision,
            takeover_dispatch: inputs.takeover_dispatch_review_revision,
            takeover_pointer_fronting: inputs.takeover_pointer_fronting_review_revision,
        }
    }
}

/// The driver factory of one [`ComputerPlane`](super::ComputerPlane).
///
/// A driver is built fresh for each dispatch: it caches accessibility trees,
/// and a stale cache may name a process generation that is gone. What must
/// outlive a dispatch is the memory of our own posts, or the next idle check
/// takes them for the person's input. The factory keeps that one estimator for
/// as long as the plane has it, and every driver shares it.
pub fn mac_driver_factory(
    reviews: MacDriverReviews,
) -> impl Fn() -> MacOs26PlatformDriver + Send + Sync + 'static {
    let user_idle = Arc::new(Mutex::new(UserIdleEstimator::new()));
    move || {
        MacOs26PlatformDriver::default()
            // Synthetic requests declare no post-condition, so their effects
            // remain indeterminate.
            .without_expected_post_condition()
            .with_global_dispatch_review_revision(reviews.global_dispatch.clone())
            .with_takeover_dispatch_review_revision(reviews.takeover_dispatch.clone())
            .with_takeover_pointer_fronting_review_revision(
                reviews.takeover_pointer_fronting.clone(),
            )
            .with_keyboard_layout_reader(super::keyboard_layout::keyboard_layout_reader())
            .with_shared_user_idle(Arc::clone(&user_idle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_computer::platform::PlatformDriver;

    /// Two calls of one plane share what the first one posted; two planes do
    /// not.
    #[test]
    fn every_driver_of_a_plane_shares_one_idle_estimator() {
        let reviews = MacDriverReviews {
            takeover_dispatch: Some("fixture-takeover".into()),
            ..MacDriverReviews::default()
        };
        let idle = |factory: &dyn Fn() -> MacOs26PlatformDriver| {
            factory().fronting_session().unwrap().user_idle()
        };
        let plane = mac_driver_factory(reviews.clone());
        let other = mac_driver_factory(reviews);
        assert!(Arc::ptr_eq(&idle(&plane), &idle(&plane)));
        assert!(!Arc::ptr_eq(&idle(&plane), &idle(&other)));
    }
}
