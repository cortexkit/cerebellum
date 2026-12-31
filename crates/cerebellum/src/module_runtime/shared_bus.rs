//! Open the shared SDK connection with the running module’s registration.

pub(crate) use cerebellum_permissions::shared_bus::SharedBus;
#[cfg(not(test))]
use cortexkit_bus_client::BusClient;
#[cfg(not(test))]
use std::sync::Arc;

#[cfg(not(test))]
pub(super) fn new(config: &crate::ModuleConfig) -> SharedBus {
    use cortexkit_bus_client::BusClientOptions;
    use subc_client_rs::{consumer::ConsumerOptions, SubcConsumer};

    let path = config.connection_file_path.clone();
    let module = config.module_id.clone();
    SharedBus::with_dial(move || {
        let path = path.clone();
        let options = BusClientOptions::new(&module).map_err(|_| ());
        async move {
            let subc = SubcConsumer::connect(&path, ConsumerOptions::default())
                .await
                .map_err(|_| ())?;
            let client = BusClient::connect(Arc::new(subc), options?)
                .await
                .map_err(|_| ())?;
            let changes = client.connection_changes();
            let state = client.connection_state();
            Ok((client, changes, state))
        }
    })
}

#[cfg(not(test))]
pub(super) fn annotate_health(bus: &SharedBus, report: &mut crate::health_sentences::Report) {
    if bus.unreachable_at(
        tokio::time::Instant::now(),
        crate::event_publish::unix_now_ms(),
    ) {
        crate::event_publish::annotate_bus_unreachable(report);
    }
}

#[cfg(test)]
mod tests;
