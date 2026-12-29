use super::{app_planes, drain_call, wire_reply};
use crate::cingulate_client::desk::RegistryStore;
use crate::cingulate_client::{wire, ScriptedAnswer};
use crate::computer_grants::tests::{app_request, until};
use crate::computer_grants::{GrantCaller, GrantNeed, SignedByFixtureTeam};
use crate::test_support::HANG_GUARD;
use crate::FrameType;
use serde_json::{json, Value};
use std::{fs, sync::Arc};
use subc_protocol::Principal;

#[tokio::test]
async fn app_cards_use_cingulate_ids_and_never_the_route_writer() {
    let planes = app_planes();
    let script = crate::cingulate_client::ScriptedCingulate::new();
    script.then(wire::CONSENT_REQUEST, crate::cingulate_client::Reply::Result(json!({"elicitation_id":"el_remote"})))
        .then(wire::CONSENT_AWAIT, crate::cingulate_client::Reply::Result(json!({"elicitation_id":"el_remote","state":"answered","answered_choice_id":"allow_30m",
            "answered_uptime_ms":planes.management.agent_grants().accepted_uptime_ms()})));
    script.advertise_answer_uptime();
    let store = Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
        planes
            .consent_test
            .as_ref()
            .unwrap()
            .scratch()
            .join("scripted.json"),
    ));
    let planes = planes.with_cingulate(Arc::new(script.clone()), store.clone());
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(app_request(1), &tx, &planes)
        .await
        .unwrap();
    assert_eq!(wire_reply(&mut rx).await["outcome"], "granted");
    assert!(
        rx.try_recv().is_err(),
        "the route writer must contain no question"
    );
    assert_eq!(
        script.methods(),
        [wire::CONSENT_REQUEST, wire::CONSENT_AWAIT]
    );
    assert!(
        script.calls()[0].1.get("requester_ref").is_none(),
        "a management call without a call key has no requester ref"
    );
    assert_eq!(script.calls()[1].1["elicitation_id"], "el_remote");
    assert!(store.load().unwrap()[0].applied);
}

#[tokio::test]
async fn computer_cards_require_an_attested_agent_session_not_elicitation() {
    for mode in ["unscoped", "direct", "unattested", "admitted"] {
        let planes = app_planes();
        let mut facts = planes.routes.get(1, 1).unwrap();
        facts.consumer_capabilities.clear();
        match mode {
            "unscoped" => facts.scope = None,
            "direct" => facts.principal = Some(Principal::Direct),
            "unattested" => facts.agent_project_id_attested = false,
            _ => {}
        }
        planes.routes.insert(1, 1, facts);
        let script = crate::cingulate_client::ScriptedCingulate::new();
        script.then(wire::CONSENT_REQUEST, crate::cingulate_client::Reply::Result(json!({"elicitation_id":"el_admission"})))
            .then(wire::CONSENT_AWAIT, crate::cingulate_client::Reply::Result(json!({"elicitation_id":"el_admission","state":"answered","answered_choice_id":"allow_30m",
                "answered_uptime_ms":planes.management.agent_grants().accepted_uptime_ms()})));
        script.advertise_answer_uptime();
        let store = Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
            planes
                .consent_test
                .as_ref()
                .unwrap()
                .scratch()
                .join("admission.json"),
        ));
        let planes = planes.with_cingulate(Arc::new(script.clone()), store);
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        crate::handle_frame(app_request(1), &tx, &planes)
            .await
            .unwrap();
        if mode == "direct" {
            let frame = tokio::time::timeout(HANG_GUARD, rx.recv())
                .await
                .unwrap()
                .unwrap();
            let reply: Value = serde_json::from_slice(&frame.body).unwrap();
            assert_eq!(frame.header.ty, FrameType::Error);
            assert_eq!(reply["code"], "session_caller_not_admitted");
            assert_eq!(script.opens(), 0);
            continue;
        }
        let reply = wire_reply(&mut rx).await;
        if mode == "admitted" {
            assert_eq!(reply["outcome"], "granted");
        } else {
            assert_eq!(reply["reason"], "no_agent_session", "{mode}: {reply}");
            assert_eq!(script.opens(), 0, "{mode}");
        }
        assert!(rx.try_recv().is_err());
    }
}

#[tokio::test]
async fn app_open_refusals_and_unreadable_registry_keep_their_reasons() {
    for (cause, reason) in [
        ("scope_not_carrier", "not_a_carrier"),
        ("scope_ended", "scope_ended"),
        ("damaged", "consent_registry_unreadable"),
    ] {
        let planes = app_planes();
        let script = crate::cingulate_client::ScriptedCingulate::new();
        if cause != "damaged" {
            *script.refuse_open.lock().unwrap() = Some(cause);
        }
        let path = planes
            .consent_test
            .as_ref()
            .unwrap()
            .scratch()
            .join("refused.json");
        if cause == "damaged" {
            fs::write(&path, "{\"version\":999}").unwrap();
        }
        let planes = planes.with_cingulate(
            Arc::new(script.clone()),
            Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
                path.clone(),
            )),
        );
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        crate::handle_frame(app_request(1), &tx, &planes)
            .await
            .unwrap();
        assert_eq!(wire_reply(&mut rx).await["reason"], reason);
        assert!(script.calls().is_empty());
        if cause == "damaged" {
            assert_eq!(script.opens(), 0);
            assert_eq!(fs::read_to_string(path).unwrap(), "{\"version\":999}");
        }
    }
}

#[tokio::test]
async fn app_holder_loses_to_the_session_drain_only_after_the_grant_exists() {
    let planes = app_planes();
    let service = planes.consent_test.as_ref().unwrap();
    service.defer_awaits();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(app_request(1), &tx, &planes)
        .await
        .unwrap();
    let question = service.card(1, 1).await;
    until(|| {
        service
            .calls()
            .iter()
            .any(|(method, _)| method == wire::CONSENT_AWAIT)
    })
    .await;
    assert!(service.answer(
        question.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))
    ));
    drain_call(&planes, 1, 1).await;
    assert_eq!(
        wire_reply(&mut rx).await["outcome"],
        "consent_granted_not_executed"
    );
    let facts = planes.routes.get(1, 1).unwrap();
    let caller = GrantCaller::new(
        facts.identity.conversation_key,
        facts.identity.agent_project_id,
        true,
    );
    let need = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(SignedByFixtureTeam),
    };
    assert!(planes
        .management
        .apps
        .computer_grants()
        .holds(&caller, &need));
    assert_eq!(
        service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_REQUEST)
            .count(),
        1
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn two_app_holders_elect_exactly_one_execution() {
    let planes = app_planes();
    let service = planes.consent_test.as_ref().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(app_request(1), &tx, &planes)
        .await
        .unwrap();
    let question = service.card(1, 1).await;
    crate::handle_frame(app_request(2), &tx, &planes)
        .await
        .unwrap();
    until(|| {
        service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_AWAIT)
            .count()
            == 2
    })
    .await;
    assert!(service.answer(
        question.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_30m"}))
    ));
    let mut outcomes = vec![
        wire_reply(&mut rx).await["outcome"]
            .as_str()
            .unwrap()
            .to_string(),
        wire_reply(&mut rx).await["outcome"]
            .as_str()
            .unwrap()
            .to_string(),
    ];
    outcomes.sort();
    assert_eq!(outcomes, ["consent_granted_not_executed", "granted"]);
    assert_eq!(
        service
            .calls()
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_REQUEST)
            .count(),
        1
    );
}
