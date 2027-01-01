//! Prove ability route authority from the module's current bindings.

use std::sync::Arc;

use cerebellum_permissions::cingulate_client::live_call::{LiveCall, NotLive};

use crate::ability::routes::AbilityRoutes;
use crate::{AcceptedBindFacts, RouteBindings};

#[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
use crate::ability::routes::BindProof;

impl AbilityRoutes for RouteBindings {
    fn is_bound(&self, channel: u16, epoch: u32) -> bool {
        self.get(channel, epoch).is_some()
    }

    fn live(
        self: Arc<Self>,
        facts: &AcceptedBindFacts,
        route: (u16, u32),
    ) -> Result<LiveCall, NotLive> {
        crate::consent_drain::live_call_for_route(facts, &self, route)
    }

    #[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
    fn bind(
        self: Arc<Self>,
        facts: &AcceptedBindFacts,
        (channel, epoch): (u16, u32),
    ) -> Result<Box<dyn BindProof>, NotLive> {
        Ok(Box::new(AdmissionBind {
            sequence: self.bind_sequence(channel, epoch),
            routes: self,
            facts: facts.clone(),
        }))
    }

    #[cfg(ability_package_host_reviewed)]
    fn suppress_nested_browser(&self, address: (u16, u32, u64), conversation_key: &str) -> bool {
        super::plane::suppressed(self, address, conversation_key, true, true)
    }
}

#[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
struct AdmissionBind {
    routes: Arc<RouteBindings>,
    sequence: Option<u64>,
    facts: AcceptedBindFacts,
}

#[cfg(any(mail_command_worker, test, module_fixtures, organizer_changes_reviewed))]
impl BindProof for AdmissionBind {
    fn present(&self, channel: u16, epoch: u32) -> bool {
        self.routes.get(channel, epoch).is_some_and(|mut current| {
            // These are per-request annotations, not authority from route.bind.
            current.identity.witness = self.facts.identity.witness.clone();
            current.identity.origin = self.facts.identity.origin.clone();
            current == self.facts
        }) && self.sequence.is_some()
            && self.routes.bind_sequence(channel, epoch) == self.sequence
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_core::{dispatch_witness::DispatchWitness, journal::CallOriginRecord};

    const ROUTE: (u16, u32) = (1, 1);

    #[test]
    fn a_binding_lookup_without_a_proof_refuses() {
        struct LookupOnly;
        impl AbilityRoutes for LookupOnly {
            fn is_bound(&self, _: u16, _: u32) -> bool {
                true
            }

            fn live(
                self: Arc<Self>,
                _: &AcceptedBindFacts,
                _: (u16, u32),
            ) -> Result<LiveCall, NotLive> {
                Err(NotLive::CallEnded)
            }

            #[cfg(ability_package_host_reviewed)]
            fn suppress_nested_browser(&self, _: (u16, u32, u64), _: &str) -> bool {
                true
            }
        }

        let planes = crate::tests::management_bound_planes(ROUTE.0, ROUTE.1);
        let facts = planes.routes.get(ROUTE.0, ROUTE.1).unwrap();
        let routes = Arc::new(LookupOnly);
        assert!(routes.is_bound(ROUTE.0, ROUTE.1));
        assert!(matches!(
            routes.bind(&facts, ROUTE),
            Err(NotLive::CallEnded)
        ));
        assert!(!facts.identity.witness.committed());
    }

    #[test]
    fn ability_bind_proof_refuses_unbound_and_rebound_routes() {
        let planes = crate::tests::management_bound_planes(ROUTE.0, ROUTE.1);
        let routes: Arc<dyn AbilityRoutes> = planes.routes.clone();
        let facts = planes.routes.get(ROUTE.0, ROUTE.1).unwrap();
        let proof = routes.clone().bind(&facts, ROUTE).unwrap();
        assert!(proof.present(ROUTE.0, ROUTE.1));

        planes.routes.remove(ROUTE.0, ROUTE.1);
        assert!(!proof.present(ROUTE.0, ROUTE.1));
        let unbound = routes.bind(&facts, ROUTE).unwrap();
        planes.routes.insert(ROUTE.0, ROUTE.1, facts);
        assert!(!proof.present(ROUTE.0, ROUTE.1));
        assert!(!unbound.present(ROUTE.0, ROUTE.1));
    }

    #[test]
    fn ability_bind_proof_ignores_request_annotations() {
        let planes = crate::tests::management_bound_planes(ROUTE.0, ROUTE.1);
        let routes: Arc<dyn AbilityRoutes> = planes.routes.clone();
        let mut facts = planes.routes.get(ROUTE.0, ROUTE.1).unwrap();
        facts.identity.origin = CallOriginRecord::OriginInvalid;
        facts.identity.witness = DispatchWitness::armed();
        assert!(routes
            .bind(&facts, ROUTE)
            .unwrap()
            .present(ROUTE.0, ROUTE.1));
    }

    #[tokio::test]
    async fn ability_live_call_on_an_unscoped_route_keeps_the_refusal() {
        let planes = crate::tests::management_bound_planes(ROUTE.0, ROUTE.1);
        let routes: Arc<dyn AbilityRoutes> = planes.routes.clone();
        let mut facts = planes.routes.get(ROUTE.0, ROUTE.1).unwrap();
        facts.scope = None;
        let live = cerebellum_core::call_context::ROUTE_GUARD
            .scope(Arc::new(planes.health.enter_request()), async {
                routes.live(&facts, ROUTE)
            })
            .await;
        assert!(matches!(live, Err(NotLive::Unscoped)));
    }
}
