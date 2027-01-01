use super::{
    copy_store::CopyStore, marker_watch::Triggers, reconcile::Reconciler, route::CatalogOpener,
    Consumer,
};
use std::sync::Arc;

pub(crate) mod watch_bus {
    pub(crate) use super::super::marker_watch::test_bus::{
        isolate_watch_refusal, Delivery, Driver, FakeBus,
    };
}

pub(crate) fn consumer(opener: Arc<dyn CatalogOpener>) -> Consumer {
    consumer_with(opener, None, None, Arc::default())
}

pub(crate) fn consumer_with(
    opener: Arc<dyn CatalogOpener>,
    copies: Option<Arc<CopyStore>>,
    installations: Option<Arc<Reconciler>>,
    triggers: Arc<Triggers>,
) -> Consumer {
    Consumer {
        opener,
        copies,
        installations,
        triggers,
    }
}

pub(crate) fn set_copies(consumer: &mut Consumer, copies: Arc<CopyStore>) {
    consumer.copies = Some(copies);
}

pub(crate) fn set_opener(consumer: &mut Consumer, opener: Arc<dyn CatalogOpener>) {
    consumer.opener = opener;
}

#[cfg(ability_package_host_reviewed)]
pub(crate) fn trigger_handle(consumer: &Consumer) -> Arc<Triggers> {
    Arc::clone(&consumer.triggers)
}

pub(crate) async fn prefetch(
    params: serde_json::Value,
    consumer: &Consumer,
    deadline: tokio::time::Instant,
) -> Result<serde_json::Value, subc_protocol::ErrorBody> {
    super::prefetch::prefetch(params, Some(consumer), deadline).await
}
