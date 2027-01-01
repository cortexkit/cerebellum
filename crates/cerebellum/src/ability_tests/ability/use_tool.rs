use crate::{
    ability_grants::{AbilityGrants, GrantRow},
    ability_source::UnitKind,
    ability_tests::readers::for_readers::{principal, request},
    cingulate_client::{features::CingulateFeatures, wire, Reply},
    flat_tools::{ABILITY_USE, ABILITY_USE_CAPABILITY},
    AcceptedBindFacts, TerminalArbiter,
};
use cerebellum_ability::tokens::{Platform, Token};
use cerebellum_ability_service::for_tests::ability::stores::{self, FakeStore};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::sync::mpsc;

mod automations_discovery;
#[cfg(any_app_commands_reviewed)]
mod commands;
mod native;
mod organizer_changes;
mod organizer_resends;
mod permission_ended;

use crate::for_tests::abilities::use_tool::{Fixture, AGENT, ASK, CALENDAR, CHANNEL};

use crate::for_tests::abilities::use_tool::answer;

#[tokio::test]
async fn classic_person_stop_closes_the_ability_card_in_both_frame_orders() {
    use crate::call_mode_tests::classic_stop as classic;

    for cancel_first in [false, true] {
        let fixture = Fixture::new(None);
        fixture.head();
        fixture.service.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":ASK})),
        );
        let request = json!({"name":ABILITY_USE,"call_key":classic::CALL_KEY,"arguments":{
            "ability":CALENDAR,"action":"calendars.list","input":{}
        }});
        let call = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            CHANNEL,
            1,
            7,
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        classic::check_both_stop_frames(&fixture.planes, &fixture.service, call, ASK, cancel_first)
            .await;
        let yes = answer(&fixture.service, "allow");
        classic::check_late_answer_ignored(&fixture.planes, &fixture.service, (CHANNEL, 1), yes)
            .await;
        assert!(fixture
            .store()
            .snapshot(AGENT, CALENDAR)
            .unwrap()
            .row
            .is_none());
        assert!(fixture.source.scopes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn classic_person_stop_closes_a_mail_turn_on_while_filing_or_awaiting() {
    use crate::{call_mode_tests::classic_stop as classic, test_support::HANG_GUARD};
    use tokio::sync::oneshot;

    const MAIL: &str = "@cortexkit/ability-mail";
    for while_filing in [false, true] {
        let fixture = Fixture::with_source(Platform::MacOs, FakeStore::default());
        fixture.head();
        fixture.service.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            withdraw_person_stopped: true,
            ..Default::default()
        }));
        fixture.store().enable_unrestricted_mail_fixture(AGENT);
        let call = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            CHANNEL,
            1,
            7,
            serde_json::to_vec(
                &json!({"name":ABILITY_USE,"call_key":classic::CALL_KEY,"arguments":{
                    "ability":MAIL,"action":"mailboxes.list","input":{}
                }}),
            )
            .unwrap(),
        )
        .unwrap();
        let raised = json!({"elicitation_id":ASK,"state":"pending"});
        if while_filing {
            let (called, started) = oneshot::channel();
            let (give_id, reply) = oneshot::channel();
            fixture
                .service
                .then(wire::CONSENT_REQUEST, Reply::Controlled { called, reply });
            let (called, withdrawing) = oneshot::channel();
            let (withdrawn, reply) = oneshot::channel();
            fixture
                .service
                .then(wire::CONSENT_WITHDRAW, Reply::Controlled { called, reply });
            let (writer, mut outgoing) = mpsc::channel(8);
            crate::handle_frame_for_test(call.clone(), &writer, &fixture.planes)
                .await
                .unwrap();
            tokio::time::timeout(HANG_GUARD, async {
                started.await.unwrap();
                let stop = classic::withdraw(&fixture.planes, &call, true);
                let finish_filing = async {
                    assert_eq!(
                        classic::next_reply(&mut outgoing).await.header.corr,
                        call.header.corr
                    );
                    give_id.send(raised).unwrap();
                    withdrawing.await.unwrap();
                    withdrawn
                        .send(json!({"elicitation_id":ASK,"state":"withdrawn"}))
                        .unwrap();
                };
                let (answer, ()) = tokio::join!(stop, finish_filing);
                assert_eq!(answer["answer"], "already_started");
                classic::stopped(&fixture.planes, &call).await;
                while fixture.planes.consent.raised(ASK).is_some() {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("stopped Mail filing is taken back");
        } else {
            fixture
                .service
                .then(wire::CONSENT_REQUEST, Reply::Result(raised));
            classic::check_both_stop_frames(&fixture.planes, &fixture.service, call, ASK, false)
                .await;
        }
        let calls = fixture.service.calls();
        let withdrawals: Vec<_> = calls
            .iter()
            .filter(|(method, _)| method == wire::CONSENT_WITHDRAW)
            .map(|(_, params)| params)
            .collect();
        assert_eq!(
            withdrawals,
            [&json!({"elicitation_id":ASK,"reason":"person_stopped"})]
        );
        assert!(!calls
            .iter()
            .any(|(method, _)| method == wire::CONSENT_DETACH));
        let (_, request) = calls
            .iter()
            .find(|(method, _)| method == wire::CONSENT_REQUEST)
            .unwrap();
        let section = &request["card_picks"]["sections"][0];
        let key = section["key"].as_str().unwrap();
        let yes = json!({"elicitation_id":ASK,"state":"answered","answered_choice_id":"allow",
            "picks_digest":request["picks_digest"],"presence":"verified",
            "selections":{key:[section["options"][1]["id"]]}});
        classic::check_late_answer_ignored(&fixture.planes, &fixture.service, (CHANNEL, 1), yes)
            .await;
        assert!(fixture.store().snapshot(AGENT, MAIL).unwrap().row.is_none());
        assert!(fixture.source.scopes.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn late_allow_drain_saves_a_row_without_running_the_parked_call() {
    let mut fixture = Fixture::new(None);
    let (publisher, events) = crate::event_publish::tests::publisher();
    let mut calls = crate::journal::call_records::CallRecords::in_memory();
    calls.events = publisher;
    fixture.planes.calls = Arc::new(calls);
    fixture.head();
    let (called, started) = tokio::sync::oneshot::channel();
    let (_keep_waiting, reply) = tokio::sync::oneshot::channel();
    fixture
        .service
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": ASK})),
        )
        .then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply })
        .then(
            wire::CONSENT_DETACH,
            Reply::Result(json!({"elicitation_id": ASK, "state":"pending", "detached":true})),
        );
    let park = crate::computer_grants::CONSENT_PARK_LIMIT;
    let test_wait = std::time::Duration::from_secs(5);
    let expire = async {
        tokio::time::timeout(test_wait, started)
            .await
            .unwrap()
            .unwrap();
        tokio::time::pause();
        tokio::time::advance(park + std::time::Duration::from_millis(1)).await;
        tokio::time::resume();
    };
    let call = fixture.call_with_timeout(
        CHANNEL,
        CALENDAR,
        "calendars.list",
        json!({}),
        Some("parked-ability-test"),
        park + test_wait,
    );
    let ((ty, reply), ()) = tokio::join!(call, expire);
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply["outcome"], "consent_pending", "{reply}");
    assert_eq!(reply["ask_id"], ASK);
    assert!(fixture
        .store()
        .snapshot(AGENT, CALENDAR)
        .unwrap()
        .row
        .is_none());
    let allowed = answer(&fixture.service, "allow");
    fixture
        .service
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":[allowed], "cursor":1})),
        )
        .then(wire::CONSENT_GET, Reply::Result(allowed))
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    // The trigger has no operation to run; any read would be the parked call.
    let (_, reply) = fixture
        .call(CHANNEL, CALENDAR, "unknown", json!({}), None)
        .await;
    assert_eq!(reply["outcome"], "ability_unknown_action", "{reply}");
    assert!(fixture
        .store()
        .snapshot(AGENT, CALENDAR)
        .unwrap()
        .row
        .is_some());
    assert!(fixture.source.scopes.lock().unwrap().is_empty());
    let late = fixture
        .planes
        .calls
        .late_results(
            "reserved:prefrontal",
            &cortexkit_role_tool_provider::late_results::LateResultsRequest::new(),
            crate::wall_clock_ms(),
        )
        .unwrap();
    assert!(
        late.entries.is_empty(),
        "the parked call has no late result"
    );
    crate::event_publish::tests::settle().await;
    let writes = events.writes.lock().unwrap();
    assert_eq!(
        writes.len(),
        1,
        "only the change to ability access is published"
    );
    assert!(matches!(
        writes[0].kind,
        crate::event_publish::Kind::AbilityAccessChanged { .. }
    ));
}

fn activity_endings(export: &str, actions: &[&str]) -> Vec<Value> {
    let mut effects = std::collections::BTreeMap::new();
    export
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter_map(|mut row| {
            match row["do"].as_str() {
                Some("begin") => {
                    effects.insert(row["id"].as_str().unwrap().to_owned(), row["what"].clone());
                    return None;
                }
                Some("end") => {
                    row["what"] = effects
                        .remove(row["id"].as_str().unwrap())
                        .expect("end matches a begin");
                }
                Some("note") => {}
                _ => return None,
            }
            actions
                .contains(&row["what"].as_str().unwrap())
                .then_some(row)
        })
        .collect()
}
