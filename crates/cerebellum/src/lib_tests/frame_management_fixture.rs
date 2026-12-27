use std::sync::Arc;

use cerebellum_computer::platform::TargetResolution;

use crate::computer_capability::apps::TargetResolver;
use crate::management::ManagementPlane;

/// A resolver that answers without consulting the machine. Tests of frame
/// routing should not depend on which applications happen to be running.
pub(super) struct NothingRunning;

impl TargetResolver for NothingRunning {
    fn resolve(&self, _bundle_identity: &str) -> TargetResolution {
        TargetResolution::NotRunning
    }
}

pub(super) fn test_management_plane() -> Arc<ManagementPlane> {
    Arc::new(ManagementPlane::new(Arc::new(NothingRunning)))
}
