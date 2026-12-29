use crate::computer_grants::tests::cards::{
    check_first_revoke_drain_timeout, check_whole_computer_takeover_revoke_drain,
};
use crate::computer_grants::ComputerGrants;
use crate::{HealthState, Planes};
use std::sync::Arc;

fn start_offline_reader(grants: Arc<ComputerGrants>) -> impl FnOnce() {
    let mut planes = Planes::new(Arc::new(HealthState::default()));
    planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
        Arc::new(crate::computer_capability::apps::PlatformResolver::new()),
        grants,
    ));
    let reader = crate::module_runtime::revokes::test_feed::offline(&planes);
    move || {
        reader.abort();
        drop(planes);
    }
}

#[tokio::test(start_paused = true)]
async fn first_revoke_drain_timeout_reasks_for_app_but_keeps_denial_and_setting() {
    check_first_revoke_drain_timeout(start_offline_reader).await;
}

#[tokio::test(start_paused = true)]
async fn whole_computer_takeover_reasks_while_the_revoke_drain_is_pending() {
    check_whole_computer_takeover_revoke_drain(start_offline_reader).await;
}
