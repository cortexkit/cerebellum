use std::sync::Arc;

use serde_json::Value;

use crate::{
    ability_catalog::reader::{CallError, CatalogOpener, CatalogReadRoute},
    agent_data::{
        waiting::{self, Reply, WaitingOpener, WaitingRoute},
        Participant,
    },
};

struct Opener(Arc<dyn CatalogOpener>);

pub(crate) fn install(participant: &Participant, opener: Arc<dyn CatalogOpener>) {
    participant.set_waiting_route(Arc::new(Opener(opener)));
}

struct Route(Box<dyn CatalogReadRoute>);

fn failure(error: CallError) -> waiting::CallError {
    match error {
        CallError::Transport => waiting::CallError::Transport,
        CallError::Refused(code, _) => waiting::CallError::Refused(code),
    }
}

impl WaitingOpener for Opener {
    fn open(&self) -> Reply<'_, Box<dyn WaitingRoute>> {
        Box::pin(async move {
            let route = self.0.open().await.map_err(failure)?;
            Ok(Box::new(Route(route)) as Box<dyn WaitingRoute>)
        })
    }
}

impl WaitingRoute for Route {
    fn call(&mut self, method: &'static str, params: Value) -> Reply<'_, Value> {
        Box::pin(async move { self.0.call(method, params).await.map_err(failure) })
    }
}
