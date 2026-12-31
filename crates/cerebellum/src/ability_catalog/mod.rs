//! Admit only daemon-stamped Entorhinal callers on the catalog-consumer service.

mod check;
pub(crate) mod lookup;
pub(crate) mod marker_watch;
mod prefetch;
mod review;
pub(crate) mod route;

#[cfg(test)]
mod check_tests;
#[cfg(test)]
pub(crate) mod service_fixture;
#[cfg(test)]
mod tests;

#[cfg(test)]
use cerebellum_permissions::ability_catalog::test_packages;
pub(crate) use cerebellum_permissions::ability_catalog::{
    copy_store, module_load, reader, reconcile, verify, wording,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use subc_protocol::{ErrorBody, Flags, Frame, FrameType, Principal, Priority};
use tokio::{sync::mpsc, time::Instant};

use self::reader::{deadline_exceeded, open_route, remaining, unavailable};

use crate::{call_context::CALL_DEADLINE, AcceptedBindFacts, ModuleError, RouteSurface};

pub(crate) const CAPABILITY: &str = "ck-catalog-consumer-ability/v1";
pub(crate) const REPLACES_CAPABILITY: &str = "ck-catalog-consumer-check-replaces/v1";
pub(crate) const SERVICE: &str = "catalog-consumer";
const CHECK: &str = "catalog_consumer.check";
const PREFETCH: &str = "catalog_consumer.prefetch";
pub(crate) const OPERATIONS: [&str; 2] = [CHECK, PREFETCH];

pub(crate) struct Consumer {
    opener: Arc<dyn route::CatalogOpener>,
    pub(crate) copies: Option<Arc<copy_store::CopyStore>>,
    installations: Option<Arc<reconcile::Reconciler>>,
    triggers: Arc<marker_watch::Triggers>,
}

impl Consumer {
    pub(crate) fn add_package_health_metrics(&self, metrics: &mut serde_json::Map<String, Value>) {
        if let Some(copies) = &self.copies {
            copies.health().add_metrics(metrics);
        }
    }

    pub(crate) fn production(
        config: &crate::ModuleConfig,
        grants: Option<&Arc<crate::ability_grants::AbilityGrants>>,
        events: &crate::journal::call_records::CallRecords,
    ) -> Self {
        let opener: Arc<dyn reader::CatalogOpener> =
            Arc::new(route::DaemonCatalog::from_config(config));
        let events = events.events.clone();
        let (copies, installations) = match grants.map(|grants| {
            grants.bind_production_catalog(
                Arc::clone(&opener),
                Arc::new(move |changes| events.ability_access_batch(changes)),
            )
        }) {
            Some(Ok(catalog)) => (catalog.copies, catalog.installations),
            // Never reopen the catalog with another owner. The first refresh
            // reports missing installations through the reconciliation metrics.
            Some(Err(_)) => (None, None),
            None => (
                cerebellum_core::platform_dirs::data_home()
                    .as_deref()
                    .map(copy_store::CopyStore::at_data_home)
                    .map(Arc::new),
                None,
            ),
        };
        Self {
            opener,
            copies,
            installations,
            triggers: Arc::default(),
        }
    }

    #[cfg(not(test))]
    pub(crate) fn opener(&self) -> &dyn route::CatalogOpener {
        self.opener.as_ref()
    }

    pub(crate) fn triggers(&self) -> &marker_watch::Triggers {
        &self.triggers
    }

    /// Changes when a Fonso may have been deleted, see [`crate::deleted_fonso`].
    pub(crate) fn registry_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.triggers.registry_changes()
    }

    pub(crate) fn installations(&self) -> Option<&reconcile::Reconciler> {
        self.installations.as_deref()
    }

    pub(crate) async fn reconcile_installations(
        &self,
        marker: Option<&str>,
        deadline: Instant,
    ) -> Result<(), reconcile::Failure> {
        let reconciling = self
            .installations
            .as_ref()
            .ok_or_else(reconcile::storage_unavailable)?;
        #[cfg(not(test))]
        let result = reconciling.reconcile(marker, deadline).await;
        #[cfg(test)]
        let result = reconciling
            .reconcile_from_test_consumer(self.opener.as_ref(), marker, deadline)
            .await;
        reconciling.wake_reports();
        result
    }
}

pub(crate) fn catalog<'a>(
    consumer: Option<&'a Consumer>,
    name: &str,
) -> Result<Option<&'a reconcile::Reconciler>, crate::ability_grants::StoreError> {
    if reconcile::builtin(name) {
        return Ok(None);
    }
    installations(consumer)
}

pub(crate) fn installations(
    consumer: Option<&Consumer>,
) -> Result<Option<&reconcile::Reconciler>, crate::ability_grants::StoreError> {
    consumer
        .map(|consumer| {
            consumer
                .installations()
                .ok_or(crate::ability_grants::StoreError::DataHomeUnavailable)
        })
        .transpose()
}

/// Refresh before looking up an applied ability, leaving at least half the
/// inbound budget for whatever the caller does with the snapshot.
pub(crate) async fn reconcile_in_call(consumer: Option<&Consumer>) {
    let Some(consumer) = consumer else {
        return;
    };
    consumer.triggers.wake_connection();
    let Ok(inbound) = CALL_DEADLINE.try_with(|end| *end) else {
        return;
    };
    let now = Instant::now();
    let budget = (inbound.saturating_duration_since(now) / 2).min(Duration::from_secs(5));
    if !budget.is_zero() {
        let _ = consumer.reconcile_installations(None, now + budget).await;
    }
}

pub(crate) fn caller_admitted(principal: Option<&Principal>) -> bool {
    matches!(principal, Some(Principal::Reserved { module_id }) if module_id == "entorhinal")
}

pub(crate) fn caller_forbidden() -> ErrorBody {
    ErrorBody::new(
        "caller_forbidden",
        "catalog consumer calls require reserved:entorhinal on the catalog-consumer service",
    )
}

/// Route catalog operations here even on a different surface, so they are refused rather than dispatched there.
pub(crate) fn handles(frame: &Frame, facts: &AcceptedBindFacts) -> bool {
    if facts.surface == RouteSurface::CatalogConsumer {
        return true;
    }
    #[derive(Deserialize)]
    struct Operation {
        method: Option<Value>,
        name: Option<Value>,
    }
    serde_json::from_slice::<Operation>(&frame.body).is_ok_and(|op| {
        [op.method, op.name]
            .iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|method| OPERATIONS.contains(&method))
    })
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    consumer: Option<&Consumer>,
    egress_deadlines: &crate::ConnectionDeadlines,
) -> Result<(), ModuleError> {
    let end = Instant::now() + reader::CHECK_READ_BUDGET;
    let deadline = CALL_DEADLINE
        .try_with(|inbound| end.min(*inbound))
        .unwrap_or(end);
    let outcome = if facts.surface != RouteSurface::CatalogConsumer
        || !caller_admitted(facts.principal.as_ref())
    {
        Err(caller_forbidden())
    } else {
        dispatch(&frame.body, consumer, deadline).await
    };
    let prefetch_ready = outcome.as_ref().is_ok_and(|reply| reply["ready"] == true);
    let (ty, body) = match outcome {
        Ok(reply) => (FrameType::Response, json!({"result": reply})),
        Err(error) => (
            FrameType::Error,
            serde_json::to_value(error).map_err(ModuleError::Json)?,
        ),
    };
    let header = &frame.header;
    let reply = Frame::build_with_version(
        header.ver,
        ty,
        Flags::new(false, Priority::Background, false),
        header.channel,
        header.epoch,
        header.corr,
        serde_json::to_vec(&body).map_err(ModuleError::Json)?,
    )
    .map_err(|error| ModuleError::Message(error.to_string()))?;
    if let Some(consumer) = consumer.filter(|_| prefetch_ready) {
        egress_deadlines.track_ready_prefetch(&reply, Arc::clone(&consumer.triggers));
    }
    crate::send(writer, reply).await
}

async fn dispatch(
    body: &[u8],
    consumer: Option<&Consumer>,
    deadline: Instant,
) -> Result<Value, ErrorBody> {
    #[derive(Deserialize)]
    struct Envelope {
        method: String,
        params: Value,
    }
    let envelope: Envelope = serde_json::from_slice(body)
        .map_err(|_| ErrorBody::new("invalid_request", "invalid catalog consumer envelope"))?;
    match envelope.method.as_str() {
        CHECK => check::check(envelope.params, consumer, deadline).await,
        PREFETCH => prefetch::prefetch(envelope.params, consumer, deadline).await,
        _ => Err(ErrorBody::new(
            "method_not_found",
            "unknown catalog consumer operation",
        )),
    }
}

fn read_rpc_error(error: reader::ReadError) -> ErrorBody {
    match error {
        reader::ReadError::Deadline => deadline_exceeded(),
        _ => unavailable(),
    }
}
