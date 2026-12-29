//! Join a test installation to the same notification queue as the service.

use super::reconcile::{
    tests::{self, NoticeQueue},
    PublishBatch, Reconciler,
};
use super::Consumer;
use crate::event_publish::Publisher;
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
    Arc::new(Consumer {
        opener: tests::empty_route(),
        copies: Some(tests::copy_store(install)),
        installations: Some(Arc::clone(install)),
        triggers: Arc::default(),
    })
}
