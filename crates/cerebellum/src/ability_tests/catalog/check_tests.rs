use cerebellum_permissions::ability_catalog::test_packages::Fixture;
use subc_protocol::{BindIdentity, FrameType, Principal, RouteTarget};

use crate::for_tests::abilities::catalog::{bind, call, checked_planes, planes, CHANNEL, EPOCH};

#[tokio::test]
async fn check_and_prefetch_bind_refuse_every_caller_except_reserved_entorhinal() {
    let (catalog, _, pins) = checked_planes(vec![Fixture::new().publish()], None, 0).await;
    for principal in [
        None,
        Some(Principal::Direct),
        Some(Principal::Unverified),
        Some(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
    ] {
        let planes = planes(catalog.clone());
        let (ty, reply) = bind(&planes, principal.clone(), "catalog-consumer").await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "caller_forbidden");
        assert!(planes.routes.get(CHANNEL, EPOCH).is_none());

        // Even a retained bind cannot authorize a different caller at dispatch.
        let facts = crate::AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "catalog-consumer"),
            principal,
            None,
            None,
            &RouteTarget::InternalService {
                module_id: "cerebellum".into(),
                service_id: "catalog-consumer".into(),
            },
        );
        planes.routes.insert(CHANNEL, EPOCH, facts);
        for op in ["catalog_consumer.check", "catalog_consumer.prefetch"] {
            let (ty, reply) = call(&planes, op, &pins).await;
            assert_eq!(ty, FrameType::Error);
            assert_eq!(reply["code"], "caller_forbidden");
        }
    }
    assert!(catalog.requests.lock().unwrap().is_empty());
}
