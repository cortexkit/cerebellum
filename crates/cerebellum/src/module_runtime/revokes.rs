use std::sync::Arc;

use crate::{grant_revokes::Stores, management::ManagementPlane, Planes};

pub(crate) fn stores<'a>(
    management: &'a ManagementPlane,
    lease_clock: &'a cerebellum_core::clock::SystemClock,
) -> Stores<'a> {
    Stores {
        agents: management.agent_grants(),
        abilities: management.abilities.ability_grants.as_deref(),
        mail: &management.abilities.email_rules,
        computers: management.apps.computer_grants(),
        lease_clock,
    }
}

#[cfg(not(test))]
pub(super) struct Running(tokio::task::JoinHandle<()>);

#[cfg(not(test))]
impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(not(test))]
pub(super) fn start(bus: Arc<super::shared_bus::SharedBus>, planes: &Planes) -> Running {
    let management = Arc::clone(&planes.management);
    let lease_clock = Arc::clone(&planes.lease_clock);
    management.agent_grants().revoke_drain.begin();
    Running(tokio::spawn(async move {
        crate::grant_revokes::run_bus(|| bus.acquire(), stores(&management, &lease_clock)).await;
    }))
}

#[cfg(any(test, module_fixtures))]
pub(crate) mod test_feed {
    use super::{stores, Arc, Planes};
    use crate::grant_revokes::tests::{self as feed, FakeBus};
    #[cfg(test)]
    use serde_json::Value;
    use tokio::task::JoinHandle;

    pub fn offline(planes: &Planes) -> JoinHandle<()> {
        startup(planes, false)
    }

    pub fn recovering(planes: &Planes) -> JoinHandle<()> {
        startup(planes, true)
    }

    fn startup(planes: &Planes, recover: bool) -> JoinHandle<()> {
        let bus = FakeBus::default();
        bus.set_offline(true);
        spawn(planes, bus, recover)
    }

    #[cfg(test)]
    pub(crate) fn running(planes: &Planes) -> (FakeBus, JoinHandle<()>) {
        let bus = FakeBus::default();
        let reader = spawn(planes, bus.clone(), false);
        (bus, reader)
    }

    fn spawn(planes: &Planes, bus: FakeBus, recover: bool) -> JoinHandle<()> {
        let management = Arc::clone(&planes.management);
        let lease_clock = Arc::clone(&planes.lease_clock);
        management.agent_grants().revoke_drain.begin();
        tokio::spawn(async move {
            feed::run_fake(bus, stores(&management, &lease_clock), recover).await;
        })
    }

    #[cfg(test)]
    pub(crate) async fn confirmed(planes: &Planes, grant_id: &str, fleet: Option<Value>) -> Value {
        feed::confirmed(
            stores(&planes.management, &planes.lease_clock),
            grant_id,
            fleet,
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn comes_again(planes: &Planes, grant_id: &str, fleet: Option<Value>) {
        feed::comes_again(
            stores(&planes.management, &planes.lease_clock),
            grant_id,
            fleet,
        )
        .await;
    }

    #[cfg(test)]
    pub(crate) async fn put_aside(planes: &Planes, grant_id: &str, fleet: Option<Value>) {
        feed::put_aside(
            stores(&planes.management, &planes.lease_clock),
            grant_id,
            fleet,
        )
        .await;
    }

    #[cfg(test)]
    pub(crate) async fn confirmed_by_itself(planes: &Planes) -> Vec<Value> {
        feed::confirmed_by_itself(stores(&planes.management, &planes.lease_clock)).await
    }
}

#[cfg(test)]
pub(crate) mod mail_test_feed {
    use super::{stores, Planes};
    use crate::grant_revokes::mail_test_feed;

    #[cfg(app_commands_reviewed)]
    pub(crate) async fn revoke(planes: &Planes, rule_id: &str) -> serde_json::Value {
        mail_test_feed::revoke(stores(&planes.management, &planes.lease_clock), rule_id).await
    }

    pub(crate) async fn deliver(planes: &Planes, rule_id: &str) -> Option<serde_json::Value> {
        mail_test_feed::deliver(stores(&planes.management, &planes.lease_clock), rule_id).await
    }
}
