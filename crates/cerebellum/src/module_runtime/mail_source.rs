#[cfg(not(test))]
mod connection {
    use std::{sync::Arc, time::Duration};

    use subc_protocol::MachineId;
    use tokio::{sync::mpsc, task::JoinHandle};

    use crate::{
        mail_address::source::{service::Service, tool::Config},
        mail_restrictions,
        management_dispatch::mail_source::Connection,
        Planes,
    };

    use super::super::shared_bus::SharedBus;
    use super::{matches_changed, MATCHES_CHANGED};

    pub(in crate::module_runtime) struct Running {
        connection: Arc<Connection>,
        hints: JoinHandle<()>,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.connection.close();
            self.hints.abort();
        }
    }

    pub(in crate::module_runtime) fn start(
        planes: &mut Planes,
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
            machine.clone(),
            &home,
            move |hint| {
                // The grant store is locked during this callback. Drop a hint
                // when the queue is full rather than waiting on the bus.
                let body = serde_json::to_vec(&matches_changed(
                    hint.change_id,
                    hint.assignment,
                    hint.revision,
                ));
                if let Ok(body) = body {
                    let _ = send.try_send(body);
                }
            },
        )?;
        planes.mail_source.install(source);
        planes.assigned_mail = Some(Config {
            machine,
            data_home: home,
        });
        let bus = Arc::clone(bus);
        let hints = tokio::spawn(async move {
            while let Some(hint) = hints.recv().await {
                if let Some((_, bus)) = bus.join_live() {
                    let _ = tokio::time::timeout(
                        Duration::from_secs(3),
                        bus.live_hint(MATCHES_CHANGED.0, MATCHES_CHANGED.1, hint),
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
}
#[cfg(not(test))]
pub(super) use connection::start;

use serde_json::{json, Value};

const MATCHES_CHANGED: (&str, u32) = ("mail_matches_changed", 1);

fn matches_changed(change_id: [u8; 16], assignment: &str, revision: u64) -> Value {
    let id = u128::from_le_bytes(change_id);
    json!({
        "change_id": format!("{id:032x}"),
        "assignment_id": assignment,
        "revision": revision.to_string(),
    })
}

#[test]
fn assigned_mail_live_hint_is_an_invalidation_not_a_count() {
    let names = cortexkit_bus_naming::AccountNames::derive("test").unwrap();
    assert_eq!(
        names
            .live_subject("cerebellum", MATCHES_CHANGED.0, MATCHES_CHANGED.1)
            .unwrap(),
        "ck.test.live.cerebellum.mail_matches_changed.v1"
    );
    assert_eq!(
        matches_changed(1u128.to_le_bytes(), "assignment-1", 7),
        json!({
            "change_id": "00000000000000000000000000000001",
            "assignment_id": "assignment-1",
            "revision": "7",
        })
    );
}
