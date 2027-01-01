use cerebellum::{
    for_tests::abilities::{
        handle_management_request,
        readers::{body, facts, fixture, flow, request},
    },
    AcceptedBindFacts, Planes,
};
use cerebellum_ability::tokens::Platform;
use cerebellum_ability_service::for_tests::ability::status::FakeStatus;
use serde_json::{json, Value};
use std::sync::{atomic::Ordering, Arc};
use subc_protocol::{Frame, FrameType};

async fn management(planes: &Planes, facts: &AcceptedBindFacts, inputs: Value) -> Frame {
    let (writer, mut reader) = tokio::sync::mpsc::channel(2);
    handle_management_request(request(inputs), &writer, facts, planes)
        .await
        .unwrap();
    let response = reader.recv().await.unwrap();
    assert_eq!(
        (
            response.header.channel,
            response.header.epoch,
            response.header.corr
        ),
        (19, 1, 7)
    );
    assert!(reader.try_recv().is_err(), "more than one reply");
    response
}

#[tokio::test]
async fn retired_ability_methods_are_unknown_before_field_validation_on_core_and_basal_routes() {
    let source = Arc::new(FakeStatus::default());
    let planes = fixture(source.clone(), Platform::MacOs);
    let journal = planes.activity_lines_for_test();
    for (method, params) in [
        ("ability.describe", json!({})),
        (
            "ability.scope_choices",
            json!({"token":"cap/calendar.read@1", "key":"calendar"}),
        ),
        ("ability.setup", json!({"token":"cap/calendar.read@1"})),
        (
            "ability.call",
            json!({"key":"family_calendar", "token":"cap/calendar.read@1",
            "op":"calendars.list", "scope":{"calendar":["bound"]}, "args":{}}),
        ),
    ] {
        assert!(!cerebellum::dispatchable_management_operation(method));
        assert!(cerebellum::management::call_limits(method).is_none());
        for route in [facts("prefrontal"), flow()] {
            for envelope in [
                json!({"method":method, "params":params}),
                json!({"method":method, "params":params, "origin":"https://example.test"}),
                json!({"method":method, "params":null, "origin":null, "extra":true}),
            ] {
                let reply = management(&planes, &route, envelope.clone()).await;
                assert_eq!(reply.header.ty, FrameType::Error, "{envelope}");
                assert_eq!(
                    body(&reply),
                    json!({"code":"unknown_method", "message":format!("unknown method '{method}'")}),
                    "{envelope}"
                );
            }
        }
    }
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    assert_eq!(planes.activity_lines_for_test(), journal);
}

#[tokio::test]
async fn live_management_methods_reject_top_level_origin() {
    let planes = fixture(Arc::new(FakeStatus::default()), Platform::MacOs);
    for method in cerebellum::management::OPERATIONS {
        let reply = management(
            &planes,
            &facts("prefrontal"),
            json!({"method":method,"params":{},"origin":null}),
        )
        .await;
        assert_eq!(reply.header.ty, FrameType::Response, "{method}");
        assert_eq!(body(&reply)["outcome"], "invalid_request", "{method}");
        assert_eq!(
            body(&reply)["detail"],
            json!({"field":"origin", "reason_code":"unknown_field"}),
            "{method}"
        );
    }
}
