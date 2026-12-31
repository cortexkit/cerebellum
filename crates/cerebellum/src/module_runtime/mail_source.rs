use std::{sync::Arc, time::Duration};

use serde_json::json;
use subc_protocol::MachineId;
use tokio::{sync::mpsc, task::JoinHandle};

use crate::{
    mail_address::source::service::Service, mail_restrictions,
    management_dispatch::mail_source::Connection, Planes,
};

use super::shared_bus::SharedBus;

pub(super) struct Running {
    connection: Arc<Connection>,
    hints: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.connection.close();
        self.hints.abort();
    }
}

pub(super) fn start(
    planes: &Planes,
    reader: &Arc<mail_restrictions::Task>,
    bus: &Arc<SharedBus>,
    machine: &str,
) -> Option<Running> {
    let machine = MachineId::parse(machine).ok()?;
    let home = cerebellum_core::platform_dirs::data_home()?;
    let (send, mut hints) = mpsc::channel::<Vec<u8>>(32);
    let source = Service::start(
        reader,
        planes.management.abilities.ability_grants.clone()?,
        planes.mail_address.clone()?,
        machine,
        &home,
        move |hint| {
            // The grant store is locked during this callback. Drop a hint
            // when the queue is full rather than waiting on the bus.
            let id = u128::from_le_bytes(hint.change_id);
            let body = serde_json::to_vec(&json!({
                "change_id": format!("{id:032x}"),
                "assignment_id": hint.assignment,
                "revision": hint.revision.to_string(),
            }));
            if let Ok(body) = body {
                let _ = send.try_send(body);
            }
        },
    )?;
    planes.mail_source.install(source);
    let bus = Arc::clone(bus);
    let hints = tokio::spawn(async move {
        while let Some(hint) = hints.recv().await {
            if let Some((_, bus)) = bus.join_live() {
                let _ = tokio::time::timeout(
                    Duration::from_secs(3),
                    bus.live_hint("mail_matches_changed", 1, hint),
                )
                .await;
            }
        }
    });
    Some(Running {
        connection: Arc::clone(&planes.mail_source),
        hints,
    })
}
