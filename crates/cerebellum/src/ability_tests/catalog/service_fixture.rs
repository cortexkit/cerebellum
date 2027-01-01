//! Join a test installation to the same notification queue as the service.

pub(super) mod calls;
mod grant_effects;
#[cfg(all(ability_package_host_reviewed, not(feature = "test-support")))]
mod lifecycle;
mod lookup;
#[cfg(ability_package_host_reviewed)]
mod packed_install;
mod pin_status;
mod replaces;
mod saved_permissions;
mod watch_triggers;

#[cfg(ability_package_host_reviewed)]
pub(crate) use packed_install::install_and_grant;

use crate::ability_catalog::reconcile::{
    tests::{self, NoticeQueue},
    PublishBatch, Reconciler,
};
use crate::ability_catalog::Consumer;
use crate::{event_publish::Publisher, HealthState, Planes};
use std::sync::Arc;

pub(crate) type Home = tests::TestHome<Publisher>;
pub(crate) type Loaded = tests::Installation<Publisher>;

impl NoticeQueue for Publisher {
    fn open() -> (Arc<Self>, Arc<PublishBatch>) {
        let queue = Arc::new(Self::in_memory(Arc::default()));
        let sender = Arc::clone(&queue);
        let publish: Arc<PublishBatch> = Arc::new(move |batch| sender.ability_access_batch(batch));
        (queue, publish)
    }
}

pub(crate) fn consumer(install: &Arc<Reconciler>) -> Arc<Consumer> {
    Arc::new(
        cerebellum_ability_service::for_tests::catalog::consumer_with(
            tests::empty_route(),
            Some(tests::copy_store(install)),
            Some(Arc::clone(install)),
            Arc::default(),
        ),
    )
}

pub(crate) fn planes(install: &Loaded) -> Planes {
    let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    planes.catalog = Some(consumer(install));
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::clone(tests::grant_store(install)));
    let mut calls = crate::journal::call_records::CallRecords::in_memory();
    calls.events = install.events.clone();
    planes.calls = Arc::new(calls);
    planes
}
