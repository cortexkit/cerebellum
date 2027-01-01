use cerebellum::for_tests::abilities::{self, isolated_test_planes, mail::assigned};
use cerebellum::{AcceptedBindFacts, HealthState, Planes};
use cerebellum_ability_service::for_tests::{
    mail_address::{
        first, last_mail_second, reply, row, sample, trial_with, Event, EventError, Fact, Fake,
        Letter, Mail, Property, Trial, Value, A, ADDRESS, B, ONE, OTHER, TWO,
    },
    mail_restrictions::SourceRegistry as Registry,
};
use cerebellum_ability_service::mail_address::{
    source::service::{Service, TestPause},
    State,
};
use serde_json::{json, Value as Json};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use subc_protocol::{
    peer::OperatorApp, session::ModuleControlRequest, BindIdentity, Frame, FrameType, Principal,
    RouteTarget,
};
use tokio::{
    sync::{mpsc, oneshot},
    time::timeout,
};

mod vectors;

const DESKTOP: u16 = 3;
const BASAL: u16 = 4;
const REGISTRY: u16 = 5;
const REQUEST: &str = "mail.next_batch";

fn facts(principal: Option<Principal>) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("", ""),
        principal,
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

fn reserved(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

struct Rig {
    planes: Planes,
    trial: TrialHandle,
    now: Arc<AtomicU64>,
    after_save: TestPause,
}

struct TrialHandle(Arc<Fake>);

impl TrialHandle {
    fn hold_on(
        &self,
        mut condition: impl FnMut(&Event) -> bool + Send + 'static,
    ) -> (oneshot::Receiver<()>, std::sync::mpsc::Sender<()>) {
        let (entered, wait) = oneshot::channel();
        let (release, proceed) = std::sync::mpsc::channel();
        let mut entered = Some(entered);
        self.change(|mail| {
            mail.hook = Some(Box::new(move |event, _| {
                if condition(event) {
                    if let Some(entered) = entered.take() {
                        let _ = entered.send(());
                        let _ = proceed.recv_timeout(cerebellum::test_support::HANG_GUARD);
                    }
                }
                None
            }))
        });
        (wait, release)
    }

    fn change(&self, change: impl FnOnce(&mut Mail)) {
        change(&mut self.0.mail.lock().unwrap());
    }

    fn events(&self) -> Vec<Event> {
        std::mem::take(&mut self.0.mail.lock().unwrap().events)
    }
}

#[tokio::test]
async fn unstamped_and_non_service_callers_fail_before_arguments_and_reads() {
    use cerebellum_core::identity::PairedDevice;
    let registry = Registry::new(&[], &[]).await;
    let rig = served(&registry, vec![], 12_000);
    let before = registry.calls();
    let direct = facts(Some(Principal::Direct));
    let callers = [
        direct.clone(),
        facts(None),
        facts(Some(reserved("cingulate"))),
        AcceptedBindFacts {
            paired_device: Some(PairedDevice::UnprovenPhone),
            ..facts(Some(reserved("callosum")))
        },
        AcceptedBindFacts {
            paired_device: Some(PairedDevice::App),
            ..facts(Some(reserved("callosum")))
        },
        AcceptedBindFacts {
            paired_device: Some(PairedDevice::ProductionPhone),
            ..facts(Some(reserved("basal")))
        },
        AcceptedBindFacts {
            flow_id: Some("not-the-service".into()),
            ..facts(Some(reserved("basal")))
        },
        AcceptedBindFacts {
            codemode_head: Some(Box::new(direct.clone())),
            ..facts(Some(reserved("basal")))
        },
        AcceptedBindFacts {
            acts_as_agent: true,
            agent_project_id_attested: true,
            ..direct
        },
    ];
    for (n, caller) in callers.into_iter().enumerate() {
        let channel = 20 + n as u16;
        abilities::routes(&rig.planes).insert(channel, 1, caller);
        for operation in [
            "mail.source_addresses",
            "mail.source_state",
            "mail.source_state_watch",
            "mail.gap_seen",
            REQUEST,
        ] {
            let reply = rig
                .call(channel, operation, json!({"rule":"planted private rule"}))
                .await;
            assert_eq!(decoded(reply)["error"]["code"], "principal_denied");
        }
    }
    assert_eq!(registry.calls(), before);
    assert!(rig.trial.events().is_empty());
    assert_eq!(decoded(rig.call(BASAL, REQUEST, json!({"assignment_id":ONE,"revision":"2","accepted_position":null,"rule":"private"})).await)["error"]["code"], "invalid_request");
    assert_eq!(registry.calls(), before);
}

/// A person's own phone may use what Alfonso's Mail page on the computer uses,
/// and nothing that hands over mail.
#[tokio::test]
async fn a_proven_phone_has_the_mail_page_but_no_mail() {
    use cerebellum_core::identity::PairedDevice;
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    let phone = 20;
    abilities::routes(&rig.planes).insert(
        phone,
        1,
        AcceptedBindFacts {
            paired_device: Some(PairedDevice::ProductionPhone),
            ..facts(Some(reserved("callosum")))
        },
    );
    let on_the_computer = decoded(rig.call(DESKTOP, "mail.source_addresses", json!({})).await);
    let on_the_phone = decoded(rig.call(phone, "mail.source_addresses", json!({})).await);
    assert!(
        on_the_phone["result"]["addresses"].is_array(),
        "{on_the_phone}"
    );
    assert_eq!(on_the_phone["result"], on_the_computer["result"]);
    let batch = rig.call(phone, REQUEST, draw(ONE, 2, Json::Null)).await;
    assert_eq!(decoded(batch)["error"]["code"], "principal_denied");
}

#[tokio::test]
async fn picker_coalesces_in_flight_inventory_and_never_uses_an_old_result() {
    let registry = Registry::new(&[], &[]).await;
    let rig = served(&registry, vec![], 12_000);
    let (waiting, continue_mail) = rig
        .trial
        .hold_on(|event| matches!(event, Event::AccountIds));
    let (writer, mut reader) = mpsc::channel(2);
    rig.dispatch(
        frame(DESKTOP, 1, "mail.source_addresses", json!({})),
        &writer,
    )
    .await;
    timeout(cerebellum::test_support::HANG_GUARD, waiting)
        .await
        .unwrap()
        .unwrap();
    rig.dispatch(
        frame(REGISTRY, 2, "mail.source_addresses", json!({})),
        &writer,
    )
    .await;
    timeout(cerebellum::test_support::HANG_GUARD, async {
        while assigned::picker_waiters(&rig.planes) != 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    continue_mail.send(()).unwrap();
    let (one, two) = (recv(&mut reader).await, recv(&mut reader).await);
    assert_eq!(one.body, two.body);
    let choices = decoded(one);
    assert_eq!(choices["result"]["addresses"].as_array().unwrap().len(), 2);
    assert_eq!(
        rig.trial
            .events()
            .iter()
            .filter(|event| matches!(event, Event::AccountIds))
            .count(),
        2
    );
    rig.trial.change(|mail| mail.process = 0);
    let closed = rig.call(DESKTOP, "mail.source_addresses", json!({})).await;
    assert_eq!(closed.body, br#"{"error":{"code":"source_unavailable","message":"Apple Mail can't be read right now. Try again in a few minutes.","detail":{"retryable":true,"reason":"mail_closed"}}}"#);
    assert!(rig.trial.events().is_empty());
}

#[tokio::test]
async fn filing_one_of_two_previously_checked_mails_in_the_same_second_is_not_a_gap() {
    let registry = first().await;
    let rig = served(
        &registry,
        vec![
            sample("a", 1, 10),
            Letter {
                headers: "To: receipts@example.com\r\nSubject: Other",
                ..sample("a", 2, 10)
            },
        ],
        12_000,
    );
    let original = rig.settled_batch(Json::Null).await;
    assert_eq!(original["result"]["count"], 1);
    let position = original["result"]["position"].clone();
    assert_eq!(
        rig.settled_batch(position.clone()).await["result"]["outcome"],
        "nothing"
    );
    rig.trial
        .change(|mail| mail.letters.retain(|letter| letter.number != 1));
    rig.now.store(13_000, Ordering::Release);
    assert_eq!(
        rig.settled_batch(position).await["result"]["outcome"],
        "nothing"
    );
    assert!(rig.state().await["result"].get("gap").is_none());
}

#[tokio::test]
async fn filed_away_is_not_a_gap_but_renumbering_is_acknowledgeable_elsewhere() {
    let registry = first().await;
    let rig = served(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 11)],
        12_000,
    );
    assert_eq!(rig.settled_batch(Json::Null).await["result"]["count"], 2);
    rig.trial.change(|mail| mail.letters.clear());
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["state"]["code"],
        "batch_changed"
    );
    assert!(rig.state().await["result"].get("gap").is_none());
    rig.trial
        .change(|mail| mail.letters = vec![sample("a", 11, 10), sample("a", 12, 11)]);
    // Until a check on a slow machine is complete, the last answer still holds.
    let renumbered = timeout(cerebellum::test_support::HANG_GUARD, async {
        loop {
            let answer = rig.settled_batch(Json::Null).await;
            let code = answer["result"]["state"]["code"].clone();
            if code != "batch_changed" {
                return code;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(renumbered, "position_reset");
    let gap = rig.wait_gap().await;

    registry.replace(
        2,
        &[(A, 1, true)],
        &[(
            A,
            Registry::reply(2, 1, "elsewhere", 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
        )],
    );
    let stale = rig
        .call(
            DESKTOP,
            "mail.gap_seen",
            json!({"assignment_id":ONE,"expected_revision":"2","gap_id":"gap-old"}),
        )
        .await;
    assert_eq!(stale.body, br#"{"error":{"code":"changed_since_review","message":"The warning changed. Read the current warning before confirming it."}}"#);
    for _ in 0..2 {
        let ack = rig
            .call(
                DESKTOP,
                "mail.gap_seen",
                json!({"assignment_id":ONE,"expected_revision":"2","gap_id":gap}),
            )
            .await;
        assert_eq!(ack.body, br#"{"result":{"acknowledged":true}}"#);
    }
    let state = rig.wait_state("fonso_elsewhere").await;
    assert!(state["result"].get("gap").is_none());
}

fn served(registry: &Registry, letters: Vec<Letter>, now: u64) -> Rig {
    let Trial { raw, worker, .. } = trial_with(letters);
    let now = Arc::new(AtomicU64::new(now));
    let wall = Arc::clone(&now);
    let service = Service::simulated(registry, Arc::new(worker), move || {
        Some(wall.load(Ordering::Acquire))
    });
    let after_save = service.pause_after_save();
    let planes = isolated_test_planes(&Arc::new(HealthState::default()));
    let mut desktop = facts(Some(Principal::Direct));
    desktop.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    abilities::routes(&planes).insert(DESKTOP, 1, desktop);
    abilities::routes(&planes).insert(BASAL, 1, facts(Some(reserved("basal"))));
    abilities::routes(&planes).insert(REGISTRY, 1, facts(Some(reserved("entorhinal"))));
    assigned::install_service(&planes, service);
    Rig {
        planes,
        trial: TrialHandle(raw),
        now,
        after_save,
    }
}

fn frame(channel: u16, corr: u64, method: &str, params: Json) -> Frame {
    Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        channel,
        1,
        corr,
        serde_json::to_vec(&json!({"method":method,"params":params})).unwrap(),
    )
    .unwrap()
}

async fn recv(reader: &mut mpsc::Receiver<Frame>) -> Frame {
    timeout(cerebellum::test_support::HANG_GUARD, reader.recv())
        .await
        .unwrap()
        .unwrap()
}

fn decoded(answer: Frame) -> Json {
    assert_eq!(answer.header.ty, FrameType::Response);
    serde_json::from_slice(&answer.body).unwrap()
}

fn draw(id: &str, revision: u64, position: Json) -> Json {
    json!({"assignment_id":id,"revision":revision.to_string(),"accepted_position":position})
}

impl Rig {
    async fn dispatch(&self, request: Frame, writer: &mpsc::Sender<Frame>) {
        assert!(
            cerebellum::handle_frame_for_test(request, writer, &self.planes)
                .await
                .unwrap()
        );
    }

    async fn start(&self, request: Frame) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
        let (writer, reader) = mpsc::channel(1);
        self.dispatch(request, &writer).await;
        (writer, reader)
    }

    async fn call(&self, channel: u16, method: &str, params: Json) -> Frame {
        let (_writer, mut reader) = self.start(frame(channel, 1, method, params)).await;
        recv(&mut reader).await
    }

    async fn batch(&self, position: Json) -> Json {
        decoded(self.call(BASAL, REQUEST, draw(ONE, 2, position)).await)
    }

    /// Ask again after "not now, unknown", as Automations does. A draw joins a
    /// check that is already running, and a test that changes the mailbox or the
    /// clock during that check makes it end without a result.
    async fn settled_batch(&self, position: Json) -> Json {
        timeout(cerebellum::test_support::HANG_GUARD, async {
            loop {
                let answer = self.batch(position.clone()).await;
                if answer["result"]["state"]["code"] != "unknown" {
                    return answer;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }

    async fn state(&self) -> Json {
        decoded(
            self.call(
                DESKTOP,
                "mail.source_state",
                json!({"assignment_id":ONE,"revision":"2"}),
            )
            .await,
        )
    }

    async fn wait_ready(&self) {
        let _ = self.wait_state("ok").await;
    }

    async fn wait_gap(&self) -> Json {
        timeout(cerebellum::test_support::HANG_GUARD, async {
            loop {
                let page = self.state().await;
                let gap = &page["result"]["gap"]["gap_id"];
                if gap.is_string() {
                    return gap.clone();
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }

    async fn wait_state(&self, code: &str) -> Json {
        timeout(cerebellum::test_support::HANG_GUARD, async {
            loop {
                let state = self.state().await;
                if state["result"]["state"]["code"] == code {
                    return state;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap()
    }
}

#[cfg(mail_source_reviewed)]
#[tokio::test]
async fn recorded_mail_picker_requests_reach_the_service() {
    let id = "assignment-1";
    let registry = Registry::new(
        &[(A, 1, true)],
        &[(A, reply(1, row(A, id, "a", ADDRESS, 7)))],
    )
    .await;
    let rig = served(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 11)],
        12_000,
    );
    let captures = include_str!("source-picker-after.jsonl");
    assert_eq!(captures.lines().count(), 20);
    for (index, line) in captures.lines().enumerate() {
        let capture: Json = serde_json::from_str(line).unwrap();
        let case = capture["case"].as_str().unwrap();
        let (route, method) = (
            match capture["caller"].as_str().unwrap() {
                "desktop" => DESKTOP,
                "registry" => REGISTRY,
                "automations" => BASAL,
                caller => panic!("unexpected caller: {caller}"),
            },
            capture["request"]["method"].as_str().unwrap(),
        );
        match case {
            "picker-incomplete" | "closed-after-gap" | "mail-closed" => {
                rig.trial.change(|m| m.process = 0)
            }
            "ready" | "first" => rig.trial.change(|m| m.process = 1),
            _ => (),
        }
        let (writer, mut reader) = mpsc::channel(16);
        let request = frame(
            route,
            100 + index as u64,
            method,
            capture["request"]["params"].clone(),
        );
        rig.dispatch(request, &writer).await;
        let response = recv(&mut reader).await;
        assert_eq!(response.header.corr, 100 + index as u64, "{case}");
        if case == "invalidation" {
            // The request starts a stream directly. A terminal response would
            // close it before the caller could see a later change.
            assert_eq!(response.header.ty, FrameType::StreamData);
            assert!(
                serde_json::from_slice::<Json>(&response.body).unwrap()["result"]["digest"]
                    .is_string()
            );
            continue;
        }
        assert_eq!(response.header.ty, FrameType::Response, "{case}");
        let body: Json = serde_json::from_slice(&response.body).unwrap();
        assert!(
            body.get("result").is_some()
                || body["error"]["code"].as_str().is_some_and(|code| {
                    // This request names a batch from another run. Its batch
                    // identifier must not discard this run's batch.
                    !matches!(code, "unknown_method" | "principal_denied")
                        && (code != "invalid_request" || case == "closed-without-acceptance")
                }),
            "{case}: {body}"
        );
        match case {
            "picker" | "picker-repeat" | "picker-duplicate" | "picker-renamed" => {
                assert_eq!(body["result"]["source"], "apple_mail")
            }
            "picker-incomplete" => assert_eq!(body["error"]["code"], "source_unavailable"),
            "older-gap" => assert_eq!(body["error"]["code"], "changed_since_review"),
            "wrong-revision" => assert_eq!(body["error"]["code"], "assignment_not_current"),
            _ => (),
        }
    }
}

#[tokio::test]
async fn concurrent_calls_and_a_lost_reply_keep_one_frozen_batch() {
    let registry = first().await;
    let rig = served(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 11)],
        12_000,
    );
    rig.wait_ready().await;
    let (writer, mut reader) = mpsc::channel(2);
    let (saved, continue_reply) = rig.after_save.hold();
    let params = draw(ONE, 2, Json::Null);
    rig.dispatch(frame(BASAL, 1, REQUEST, params.clone()), &writer)
        .await;
    timeout(cerebellum::test_support::HANG_GUARD, saved)
        .await
        .unwrap()
        .unwrap();
    rig.dispatch(frame(BASAL, 2, REQUEST, params), &writer)
        .await;
    assert!(reader.try_recv().is_err());
    continue_reply.send(()).unwrap();
    let first = recv(&mut reader).await;
    let second = recv(&mut reader).await;
    assert_eq!(first.header.corr, 1);
    assert_eq!(second.header.corr, 2);
    assert_eq!(first.body, second.body);
    let batch = decoded(first);
    let result = &batch["result"];
    assert_eq!(result["count"], 2);
    assert_eq!(result["checked_at_ms"], 12_000);
    assert_eq!(rig.batch(Json::Null).await, batch);
    let next = rig.batch(result["position"].clone()).await;
    assert_eq!(
        next["result"],
        json!({"outcome":"nothing","position":result["position"],"more":false})
    );
}

#[tokio::test]
async fn a_failed_fact_on_the_oldest_mail_does_not_stop_notices() {
    for failure in [EventError::Unreadable, EventError::TimedOut] {
        let registry = first().await;
        let rig = served(&registry, vec![], 12_000);
        assert_eq!(
            rig.settled_batch(Json::Null).await["result"]["outcome"],
            "nothing"
        );
        rig.trial.change(|mail| {
            mail.letters = vec![sample("a", 1, 13), sample("a", 2, 14)];
            mail.hook = Some(Box::new(move |event, _| {
                (*event == Event::Fact(1, Fact::Headers)).then_some(failure)
            }));
        });
        rig.now.store(15_000, Ordering::Release);
        assert_eq!(
            rig.batch(Json::Null).await["result"]["count"],
            1,
            "{failure:?}"
        );
    }
}

#[tokio::test]
async fn headers_that_arrive_on_the_third_check_are_announced_once() {
    let registry = first().await;
    let rig = served(&registry, vec![], 12_000);
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["outcome"],
        "nothing"
    );
    rig.trial.change(|mail| {
        mail.letters.push(sample("a", 1, 13));
        mail.fact_overrides
            .insert((1, Fact::Headers), Value::Text(None));
    });
    for now in [15_000, 75_000] {
        rig.now.store(now, Ordering::Release);
        assert_eq!(
            rig.settled_batch(Json::Null).await["result"]["outcome"],
            "nothing"
        );
        assert!(rig.trial.events().contains(&Event::Fact(1, Fact::Headers)));
    }
    rig.trial.change(|mail| {
        mail.fact_overrides.remove(&(1, Fact::Headers));
    });
    rig.now.store(135_000, Ordering::Release);
    let reply = rig.settled_batch(Json::Null).await;
    assert_eq!(reply["result"]["count"], 1);
    let position = reply["result"]["position"].clone();
    assert_eq!(
        rig.settled_batch(position.clone()).await["result"]["outcome"],
        "nothing"
    );
    assert_eq!(
        rig.settled_batch(position).await["result"]["outcome"],
        "nothing"
    );
}

#[tokio::test]
async fn expired_notice_allows_a_null_restart_and_later_notices() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    let batch = rig.settled_batch(Json::Null).await;
    assert_eq!(batch["result"]["count"], 1);

    let later = 12_000 + 31 * DAY;
    rig.now.store(later, Ordering::Release);
    assert_eq!(
        rig.settled_batch(batch["result"]["position"].clone()).await["result"]["state"],
        json!({"code":"position_reset"})
    );
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["outcome"],
        "nothing"
    );

    rig.trial.change(|mail| {
        mail.letters
            .push(sample("a", 2, (later / 1_000 + 1) as i64))
    });
    rig.now.store(later + 2_000, Ordering::Release);
    assert_eq!(rig.settled_batch(Json::Null).await["result"]["count"], 1);
}

#[tokio::test]
async fn impossible_inbox_dates_do_not_stop_the_check() {
    let registry = first().await;
    let rig = served(
        &registry,
        vec![
            sample("a", 1, -1),
            sample("a", 2, (last_mail_second() + 1) as i64),
            sample("a", 3, 10),
        ],
        12_000,
    );
    let reply = rig.settled_batch(Json::Null).await;
    assert_eq!(reply["result"]["outcome"], "batch", "{reply}");
    assert_eq!(reply["result"]["count"], 1);
}

#[tokio::test]
async fn recovery_after_a_clock_reversal_with_only_an_in_memory_check() {
    let registry = first().await;
    let ahead = 3 * DAY;
    let rig = served(&registry, vec![], ahead);
    assert_eq!(
        rig.wait_state("ok").await["result"]["last_checked_ms"],
        ahead
    );
    rig.now.store(12_000, Ordering::Release);
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["state"],
        json!({"code":"position_reset"})
    );
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["outcome"],
        "nothing"
    );
}

#[tokio::test]
async fn recovery_after_a_clock_reversal_with_a_saved_future_gap() {
    let registry = first().await;
    let ahead = 3 * DAY;
    let rig = served(&registry, vec![], ahead);
    assert_eq!(
        rig.settled_batch(json!("lost-position")).await["result"]["state"],
        json!({"code":"position_reset"})
    );
    assert_eq!(rig.state().await["result"]["gap"]["to_ms"], ahead);
    rig.now.store(12_000, Ordering::Release);
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["state"],
        json!({"code":"position_reset"})
    );
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["outcome"],
        "nothing"
    );
}

#[tokio::test]
async fn a_year_of_clock_skew_reconciles_but_ten_minutes_only_pauses() {
    let registry = first().await;
    let ahead = 365 * 24 * 3_600_000_u64;
    let rig = served(
        &registry,
        vec![sample("a", 1, (ahead / 1_000 - 1) as i64)],
        ahead,
    );
    assert_eq!(rig.settled_batch(Json::Null).await["result"]["count"], 1);
    rig.now.store(ahead - 600_000, Ordering::Release);
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["state"],
        json!({"code":"clock_wrong"})
    );
    assert!(rig.state().await["result"].get("gap").is_none());

    rig.now.store(12_000, Ordering::Release);
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["state"],
        json!({"code":"position_reset"})
    );
    let gap = rig.wait_gap().await;
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["outcome"],
        "nothing"
    );
    rig.trial
        .change(|mail| mail.letters.push(sample("a", 2, 13)));
    rig.now.store(14_000, Ordering::Release);
    assert_eq!(rig.settled_batch(Json::Null).await["result"]["count"], 1);
    assert_eq!(rig.wait_gap().await, gap);
}

#[tokio::test]
async fn a_slow_watch_gets_the_latest_counter_and_route_close_ends_it() {
    let registry = Registry::new(&[], &[]).await;
    let rig = served(&registry, vec![], 12_000);
    // Let the checker publish its initial empty index before counting just
    // the changes produced by the ten inventories below.
    timeout(cerebellum::test_support::HANG_GUARD, async {
        while rig.state().await["error"]["code"] != "assignment_not_current" {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let method = "mail.source_state_watch";
    let (slow, mut lagging) = rig.start(frame(DESKTOP, 1, method, json!({}))).await;
    let (_fast, mut prompt) = rig.start(frame(DESKTOP, 2, method, json!({}))).await;
    let counter = |frame: Frame| -> u64 {
        assert_eq!(frame.header.ty, FrameType::StreamData);
        serde_json::from_slice::<Json>(&frame.body).unwrap()["result"]["digest"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap()
    };
    let start = counter(recv(&mut prompt).await);
    timeout(cerebellum::test_support::HANG_GUARD, async {
        while lagging.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for n in 1..=10 {
        rig.trial.change(|mail| {
            mail.assigned_accounts[0].name = Property::Value(format!("account {n}"))
        });
        let answer = decoded(rig.call(REGISTRY, "mail.source_addresses", json!({})).await);
        assert!(answer.get("result").is_some());
        assert_eq!(counter(recv(&mut prompt).await), start.wrapping_add(n));
    }
    assert_eq!(counter(recv(&mut lagging).await), start);
    assert_eq!(counter(recv(&mut lagging).await), start.wrapping_add(10));
    abilities::routes(&rig.planes).remove(DESKTOP, 1);
    drop(slow);
    assert!(
        timeout(cerebellum::test_support::HANG_GUARD, lagging.recv())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn automations_can_confirm_while_another_draw_is_rechecking_mail() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    let original = rig.batch(Json::Null).await;
    assert_eq!(original["result"]["count"], 1);
    let (reading, finish_read) = rig
        .trial
        .hold_on(|event| matches!(event, Event::Fact(_, _)));
    let (writer, mut reader) = mpsc::channel(2);
    rig.dispatch(frame(BASAL, 11, REQUEST, draw(ONE, 2, Json::Null)), &writer)
        .await;
    timeout(cerebellum::test_support::HANG_GUARD, reading)
        .await
        .unwrap()
        .unwrap();
    let position = original["result"]["position"].clone();
    rig.dispatch(
        frame(BASAL, 12, REQUEST, draw(ONE, 2, position.clone())),
        &writer,
    )
    .await;
    assert!(reader.try_recv().is_err());
    finish_read.send(()).unwrap();
    let retry = recv(&mut reader).await;
    assert_eq!(retry.header.corr, 11);
    assert_eq!(decoded(retry), original);
    let confirmation = recv(&mut reader).await;
    assert_eq!(confirmation.header.corr, 12);
    assert_eq!(
        decoded(confirmation)["result"],
        json!({"outcome":"nothing", "position":position,"more":false})
    );
}

fn progress_path(registry: &Registry, assignment: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    cerebellum_core::format_floor::module_directory(registry.home())
        .join("mail-source")
        .join(format!("{:x}.json", Sha256::digest(assignment.as_bytes())))
}

#[tokio::test]
async fn a_closed_connection_drops_the_queued_answer_after_saving() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    rig.wait_ready().await;
    let (saved, continue_reply) = rig.after_save.hold();
    let (writer, mut reader) = rig
        .start(frame(BASAL, 1, REQUEST, draw(ONE, 2, Json::Null)))
        .await;
    timeout(cerebellum::test_support::HANG_GUARD, saved)
        .await
        .unwrap()
        .unwrap();
    assert!(progress_path(&registry, ONE).exists());
    assigned::close_service(&rig.planes);
    let _ = continue_reply.send(());
    drop(writer);
    assert!(timeout(cerebellum::test_support::HANG_GUARD, reader.recv())
        .await
        .unwrap()
        .is_none());

    let next = served(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 13)],
        14_000,
    );
    let replay = next.batch(Json::Null).await;
    assert_eq!(replay["result"]["count"], 1);
    assert_eq!(replay["result"]["checked_at_ms"], 12_000);
}

#[tokio::test]
async fn fresh_evidence_that_changes_in_the_final_question_is_not_counted() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    rig.wait_ready().await;
    rig.trial.change(|mail| {
        mail.hook = Some(Box::new(|event, mail| {
            if matches!(event, Event::Fact(1, Fact::Headers)) {
                mail.letters[0].headers = "To: receipts@example.com\r\nSubject: Private evidence";
                mail.letters[0].to = vec![(OTHER, None)];
            }
            None
        }));
    });
    let reply = rig.batch(Json::Null).await;
    assert_eq!(
        reply["result"],
        json!({"outcome":"not_now","state":{"code":"unknown"}})
    );
    assert!(!progress_path(&registry, ONE).exists());
    assert_eq!(
        rig.wait_state("ok").await["result"]["last_checked_ms"],
        12_000
    );
    assert_eq!(rig.batch(Json::Null).await["result"]["outcome"], "nothing");
}

#[tokio::test]
async fn a_cancelled_draw_cannot_write_after_mail_answers() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    rig.wait_ready().await;
    let (reading, finish_read) = rig
        .trial
        .hold_on(|event| matches!(event, Event::Fact(_, _)));
    // The checker already learned the header, so this is the foreground
    // reread rather than the scheduled initial check.
    let (writer, mut reader) = rig
        .start(frame(BASAL, 1, REQUEST, draw(ONE, 2, Json::Null)))
        .await;
    timeout(cerebellum::test_support::HANG_GUARD, reading)
        .await
        .unwrap()
        .unwrap();
    rig.dispatch(
        Frame::build(
            FrameType::Cancel,
            cerebellum::control_flags(),
            BASAL,
            1,
            1,
            vec![],
        )
        .unwrap(),
        &writer,
    )
    .await;
    assert_eq!(
        decoded(recv(&mut reader).await)["result"]["state"]["code"],
        "unknown"
    );
    finish_read.send(()).unwrap();
    assert!(!progress_path(&registry, ONE).exists());
}

const DAY: u64 = 86_400_000;

#[tokio::test]
async fn mail_notices_catch_up_after_ten_days_before_moving_the_window() {
    check_mail_after_pause(false).await;
}

#[tokio::test]
async fn mail_notices_keep_the_old_edge_if_a_catch_up_stops_partway() {
    check_mail_after_pause(true).await;
}

async fn check_mail_after_pause(interrupt: bool) {
    let registry = first().await;
    let first_ms = 25 * DAY;
    let previous = sample("a", 1, (first_ms / 1_000 - 2) as i64);
    let rig = served(&registry, vec![previous], first_ms);
    rig.wait_ready().await;
    let first = rig.settled_batch(Json::Null).await;
    assert_eq!(first["result"]["count"], 1);
    let accepted = rig.settled_batch(first["result"]["position"].clone()).await;
    let position = accepted["result"]["position"].clone();
    assert!(position.is_string());
    let path = progress_path(&registry, ONE);
    let before = std::fs::read(&path).unwrap();
    let first_image: Json = serde_json::from_slice(&before).unwrap();
    assert_eq!(first_image["admissions"].as_array().unwrap().len(), 1);

    let end = first_ms + 10 * DAY;
    rig.now.store(end, Ordering::Release);
    rig.trial.change(|mail| {
        mail.letters
            .push(sample("a", 2, ((first_ms + 2 * DAY) / 1_000) as i64));
        mail.letters
            .push(sample("a", 3, ((first_ms + 9 * DAY) / 1_000) as i64));
    });
    if interrupt {
        let (entered, finish) = rig
            .trial
            .hold_on(|event| matches!(event, Event::Fact(3, Fact::Headers)));
        let (writer, mut reader) = rig
            .start(frame(BASAL, 11, REQUEST, draw(ONE, 2, position.clone())))
            .await;
        timeout(cerebellum::test_support::HANG_GUARD, entered)
            .await
            .unwrap()
            .unwrap();
        rig.dispatch(
            Frame::build(
                FrameType::Cancel,
                cerebellum::control_flags(),
                BASAL,
                1,
                11,
                vec![],
            )
            .unwrap(),
            &writer,
        )
        .await;
        assert_eq!(
            decoded(recv(&mut reader).await)["result"]["outcome"],
            "not_now"
        );
        finish.send(()).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before);
        rig.trial.change(|mail| mail.hook = None);
    }

    let catch_up = rig.settled_batch(position.clone()).await;
    assert_eq!(catch_up["result"]["count"], 2);
    assert_eq!(rig.settled_batch(position).await, catch_up);
    let accepted = rig
        .settled_batch(catch_up["result"]["position"].clone())
        .await;
    assert_eq!(accepted["result"]["outcome"], "nothing");
    let image: Json = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let admissions = image["admissions"].as_array().unwrap();
    assert_eq!(admissions.len(), 1);
    assert_eq!(admissions[0]["received_at_ms"], first_ms + 9 * DAY);
    assert_eq!(image["receipt_cutoff_second"], (end - 7 * DAY) / 1_000);
    assert_eq!(
        rig.settled_batch(accepted["result"]["position"].clone())
            .await["result"]["outcome"],
        "nothing"
    );
}

#[tokio::test]
async fn the_real_writer_rechecks_authority_after_the_last_async_read() {
    for unrelated in [false, true] {
        let registry = first().await;
        let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
        rig.wait_ready().await;
        let (ready, enqueue) = assigned::before_queue(&rig.planes).hold();
        let (_writer, mut reader) = rig
            .start(frame(BASAL, 1, REQUEST, draw(ONE, 2, Json::Null)))
            .await;
        timeout(cerebellum::test_support::HANG_GUARD, ready)
            .await
            .unwrap()
            .unwrap();
        assert!(progress_path(&registry, ONE).exists());
        if unrelated {
            registry.replace(
                2,
                &[(A, 1, true), (B, 1, true)],
                &[
                    (A, reply(2, row(A, ONE, "a", ADDRESS, 2))),
                    (B, reply(2, row(B, TWO, "b", OTHER, 2))),
                ],
            );
        } else {
            registry.close();
        }
        enqueue.send(()).unwrap();
        let output = decoded(recv(&mut reader).await);
        if unrelated {
            assert_eq!(output["result"]["count"], 1);
        } else {
            assert_eq!(
                output["result"],
                json!({"outcome":"not_now","state":{"code":"unknown"}})
            );
        }
    }
}

#[tokio::test]
async fn future_and_foreign_positions_do_not_consume_a_group() {
    let registry = Registry::new(
        &[(A, 1, true), (B, 1, true)],
        &[
            (A, reply(1, row(A, ONE, "a", ADDRESS, 2))),
            (B, reply(1, row(B, TWO, "b", OTHER, 2))),
        ],
    )
    .await;
    let rig = served(
        &registry,
        vec![
            sample("a", 1, 10),
            Letter {
                headers: "To: receipts@example.com\r\nSubject: Receipt",
                to: vec![(OTHER, None)],
                ..sample("b", 2, 11)
            },
        ],
        12_000,
    );
    let own = rig.batch(Json::Null).await;
    let other = decoded(rig.call(BASAL, REQUEST, draw(TWO, 2, Json::Null)).await);
    assert_eq!(other["result"]["count"], 1);
    for position in [json!("not-yet-issued"), other["result"]["position"].clone()] {
        let reset = rig.batch(position).await;
        assert_eq!(reset["result"]["state"]["code"], "position_reset");
        assert_eq!(rig.batch(Json::Null).await, own);
    }
}

#[tokio::test]
async fn settlement_retries_the_current_result_but_lost_history_wins() {
    let registry = first().await;
    let rig = served(
        &registry,
        vec![sample("a", 1, 10), sample("a", 2, 13)],
        12_000,
    );
    let batch = rig.batch(Json::Null).await;
    let old = &batch["result"];
    assert_eq!(old["count"], 1);
    let mut edited = row(A, ONE, "a", ADDRESS, 3);
    edited["effective_ms"] = json!(12_500);
    edited["history"] =
        json!([{"revision":"2","effective_ms":1700,"until_ms":12_500,"rule":{"all_new":true}}]);
    rig.now.store(14_000, Ordering::Release);
    registry.replace(2, &[(A, 1, true)], &[(A, reply(2, edited))]);
    let mut request = draw(ONE, 3, Json::Null);
    let unsettled = decoded(rig.call(BASAL, REQUEST, request.clone()).await);
    assert_eq!(
        unsettled["result"]["state"],
        json!({"code":"batch_changed","revision":"2"})
    );
    request["settle_previous"] = json!({"revision":"2","batch_ref":old["batch_ref"],"position":old["position"],"disposition":"accepted"});
    let settled = decoded(rig.call(BASAL, REQUEST, request.clone()).await);
    assert_eq!(settled["result"]["count"], 1);
    assert_ne!(settled["result"]["batch_ref"], old["batch_ref"]);
    assert_eq!(
        decoded(rig.call(BASAL, REQUEST, request.clone()).await),
        settled
    );
    request["settle_previous"]["position"] = json!("some-other-position");
    let bytes = std::fs::read(progress_path(&registry, ONE)).unwrap();
    assert_eq!(
        decoded(rig.call(BASAL, REQUEST, request.clone()).await)["error"]["code"],
        "settlement_refused"
    );
    assert_eq!(std::fs::read(progress_path(&registry, ONE)).unwrap(), bytes);
    std::fs::remove_file(progress_path(&registry, ONE)).unwrap();
    assert_eq!(
        decoded(rig.call(BASAL, REQUEST, request.clone()).await)["result"]["state"]["code"],
        "position_reset"
    );
    rig.trial.change(|mail| mail.process = 0);
    assert_eq!(
        decoded(rig.call(BASAL, REQUEST, request).await)["result"]["state"]["code"],
        "position_reset"
    );
}

#[tokio::test]
async fn damaged_newer_foreign_and_unwritable_progress_never_yield_a_count() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    let path = progress_path(&registry, ONE);
    let tree = path.parent().unwrap();
    cerebellum_core::private_fs::create_dir(tree).unwrap();
    let bad_lock = tree.join(".progress.lock");
    std::fs::create_dir(&bad_lock).unwrap();
    assert_eq!(
        rig.batch(Json::Null).await["result"]["state"]["code"],
        "unknown"
    );
    assert!(!path.exists());
    std::fs::remove_dir(&bad_lock).unwrap();
    assert_eq!(rig.batch(Json::Null).await["result"]["count"], 1);
    let original = std::fs::read(&path).unwrap();
    let mut newer = serde_json::from_slice::<Json>(&original).unwrap();
    newer["version"] = json!(99);
    let mut foreign = serde_json::from_slice::<Json>(&original).unwrap();
    foreign["binding"] = json!(vec![0; 32]);
    for bad in [
        original[..17].to_vec(),
        serde_json::to_vec(&newer).unwrap(),
        serde_json::to_vec(&foreign).unwrap(),
    ] {
        std::fs::write(&path, &bad).unwrap();
        assert_eq!(
            rig.batch(Json::Null).await["result"]["state"]["code"],
            "unknown"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bad);
    }
    let bytes = String::from_utf8(original).unwrap();
    assert!(!bytes.contains(ADDRESS));
    assert!(!bytes.contains("ada@example.com"));
    assert!(!bytes.contains("Hello"));
    assert!(!bytes.contains("all_new"));
}

#[tokio::test]
async fn unsupported_authority_never_asks_mail_and_unavailable_mail_is_not_empty() {
    for (residence, persist, machine, state) in [
        (
            "elsewhere",
            true,
            Some(Registry::MACHINE),
            "fonso_elsewhere",
        ),
        ("here", false, Some(Registry::MACHINE), "pending"),
        ("here", true, None, "unknown"),
    ] {
        let registry = Registry::with_authority(
            &[(A, 1, true)],
            &[(
                A,
                Registry::reply(1, 1, residence, 1, vec![row(A, ONE, "a", ADDRESS, 2)]),
            )],
            persist,
            machine,
        )
        .await;
        let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
        assert_eq!(
            rig.batch(Json::Null).await["result"]["state"]["code"],
            state
        );
        assert!(rig.trial.events().is_empty());
        assert!(!progress_path(&registry, ONE).exists());
    }
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    rig.wait_ready().await;
    rig.trial.events();
    rig.trial
        .change(|mail| mail.permission = Some(State::NotAskedYet));
    let denied = rig.batch(Json::Null).await;
    assert_eq!(
        denied["result"]["state"],
        json!({"code":"permission_missing","permission":"automation"})
    );
    assert!(rig.trial.events().is_empty());
    assert!(!progress_path(&registry, ONE).exists());
    rig.trial.change(|mail| {
        mail.permission = Some(State::Ready);
        mail.assigned_accounts[0].enabled = Property::Value(false);
    });
    assert_eq!(
        rig.batch(Json::Null).await["result"]["state"]["code"],
        "sign_in_needed"
    );
    rig.trial.change(|mail| {
        mail.assigned_accounts[0].enabled = Property::Value(true);
        mail.assigned_accounts[1].addresses = Property::Value(vec![Some(ADDRESS.into())]);
        mail.assigned_accounts[1].name = mail.assigned_accounts[0].name.clone();
    });
    assert_eq!(
        rig.batch(Json::Null).await["result"]["state"]["code"],
        "sign_in_needed"
    );
}

#[tokio::test]
async fn source_state_reports_only_the_missing_permission_observed_by_the_check() {
    let vectors = |state| {
        match state {
        State::NotAskedYet => include_bytes!("../../../tests/vectors/permission-mail-automation-v1/source-not-requested-response.json").as_slice(),
        State::Refused => include_bytes!("../../../tests/vectors/permission-mail-automation-v1/source-denied-response.json").as_slice(),
        _ => unreachable!(),
    }
    };
    for (permission, code) in [
        (State::NotAskedYet, "permission_missing"),
        (State::Refused, "permission_missing"),
        (State::Unknown, "unknown"),
        #[cfg(mail_source_reviewed)]
        (State::Asking, "permission_missing"),
    ] {
        let registry = first().await;
        let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
        rig.trial.change(|mail| mail.permission = Some(permission));
        rig.wait_state(code).await;
        let request = frame(
            DESKTOP,
            1,
            "mail.source_state",
            json!({"assignment_id":ONE,"revision":"2"}),
        );
        assert_eq!(
            request.body,
            include_bytes!(
                "../../../tests/vectors/permission-mail-automation-v1/source-state-request.json"
            )
        );
        let (_writer, mut reader) = rig.start(request).await;
        let reply = recv(&mut reader).await;
        if matches!(permission, State::NotAskedYet | State::Refused) {
            assert_eq!(reply.body, vectors(permission));
        } else {
            assert!(decoded(reply)["result"]["state"]
                .get("permission_state")
                .is_none());
        }
        assert!(rig.trial.events().is_empty());
    }
}

#[tokio::test]
async fn source_state_watch_counts_only_until_its_first_frame() {
    let registry = first().await;
    let rig = served(&registry, vec![], 12_000);
    let health = abilities::health(&rig.planes);
    let (writer, mut reader) = mpsc::channel(1);
    let filler = frame(DESKTOP, 1, "mail.source_state_watch", json!({}));
    writer.try_send(filler.clone()).unwrap();
    rig.dispatch(
        frame(DESKTOP, 2, "mail.source_state_watch", json!({})),
        &writer,
    )
    .await;
    timeout(cerebellum::test_support::HANG_GUARD, async {
        while health.oldest_in_flight_instant().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(recv(&mut reader).await.header.corr, filler.header.corr);
    let first = recv(&mut reader).await;
    assert_eq!(first.header.ty, FrameType::StreamData);
    assert_eq!(first.header.corr, 2);
    assert!(health.oldest_in_flight_instant().is_none());
}

#[tokio::test]
async fn source_addresses_reports_missing_automation_permission() {
    let registry = first().await;
    let rig = served(&registry, vec![], 12_000);
    rig.trial
        .change(|mail| mail.permission = Some(State::NotAskedYet));
    let reply = rig.call(DESKTOP, "mail.source_addresses", json!({})).await;
    assert_eq!(reply.header.ty, FrameType::Response);
    assert_eq!(
        std::str::from_utf8(&reply.body).unwrap(),
        r#"{"error":{"code":"source_unavailable","message":"Apple Mail can't be read right now. Try again in a few minutes.","detail":{"retryable":true,"reason":"permission_missing","permission":"automation"}}}"#,
    );
    assert!(rig.trial.events().is_empty());
}

#[tokio::test]
async fn plain_mail_refusals_keep_their_bytes_and_send_only_one_answer() {
    const UNKNOWN: &[u8] = br#"{"error":{"code":"source_unavailable","message":"Apple Mail can't be read right now. Try again in a few minutes.","detail":{"retryable":true,"reason":"unknown"}}}"#;
    const PERMISSION: &[u8] = br#"{"error":{"code":"source_unavailable","message":"Apple Mail can't be read right now. Try again in a few minutes.","detail":{"retryable":true,"reason":"permission_missing","permission":"automation"}}}"#;
    const TIMEOUT: &[u8] = br#"{"result":{"outcome":"not_now","state":{"code":"unknown"}}}"#;

    async fn only_answer(
        writer: mpsc::Sender<Frame>,
        mut reader: mpsc::Receiver<Frame>,
        expected: &[u8],
    ) {
        drop(writer);
        let response = recv(&mut reader).await;
        assert_eq!(response.header.ty, FrameType::Response);
        assert_eq!(response.body, expected);
        assert!(timeout(cerebellum::test_support::HANG_GUARD, reader.recv())
            .await
            .unwrap()
            .is_none());
    }

    let registry = first().await;
    let rig = served(&registry, vec![], 12_000);
    assigned::close_service(&rig.planes);
    let (writer, reader) = rig
        .start(frame(DESKTOP, 1, "mail.source_addresses", json!({})))
        .await;
    only_answer(writer, reader, UNKNOWN).await;

    let registry = first().await;
    let rig = served(&registry, vec![], 12_000);
    rig.trial
        .change(|mail| mail.permission = Some(State::NotAskedYet));
    let (writer, reader) = rig
        .start(frame(DESKTOP, 1, "mail.source_addresses", json!({})))
        .await;
    only_answer(writer, reader, PERMISSION).await;

    let queued_registry = first().await;
    let queued = served(&queued_registry, vec![sample("a", 1, 10)], 12_000);
    queued.wait_ready().await;
    let (writer, mut queued_reader) = queued
        .start(frame(BASAL, 1, REQUEST, draw(ONE, 2, Json::Null)))
        .await;
    assert_eq!(
        decoded(recv(&mut queued_reader).await)["result"]["count"],
        1
    );
    drop(writer);

    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    rig.wait_ready().await;
    let (saved, continue_reply) = rig.after_save.hold();
    let (writer, reader) = rig
        .start(frame(BASAL, 1, REQUEST, draw(ONE, 2, Json::Null)))
        .await;
    timeout(cerebellum::test_support::HANG_GUARD, saved)
        .await
        .unwrap()
        .unwrap();
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(30)).await;
    only_answer(writer, reader, TIMEOUT).await;
    assert!(continue_reply.send(()).is_err());
    assert!(
        timeout(cerebellum::test_support::HANG_GUARD, queued_reader.recv())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn source_state_watch_reports_a_grant_after_the_next_check() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    rig.trial
        .change(|mail| mail.permission = Some(State::NotAskedYet));
    rig.wait_state("permission_missing").await;
    let (_writer, mut watch) = rig
        .start(frame(DESKTOP, 2, "mail.source_state_watch", json!({})))
        .await;
    let before = recv(&mut watch).await;
    assert_eq!(before.header.ty, FrameType::StreamData);

    rig.trial
        .change(|mail| mail.permission = Some(State::Ready));
    // Trigger the next source check through the batch route without waiting for the retry timer.
    assert_eq!(
        rig.settled_batch(Json::Null).await["result"]["outcome"],
        "batch"
    );
    rig.wait_ready().await;
    let after = recv(&mut watch).await;
    assert_eq!(after.header.ty, FrameType::StreamData);
    assert_ne!(after.body, before.body);
    assert_eq!(rig.state().await["result"]["state"], json!({"code":"ok"}));
}

/// Ask for a route the way the daemon does. The other tests here place their
/// routes in the table, so none of them can see that a caller isn't let in.
async fn knock(rig: &Rig, channel: u16, module: &str, target: RouteTarget) -> Frame {
    let bind = ModuleControlRequest::RouteBind {
        principal: Some(reserved(module)),
        target,
        route_channel: channel,
        epoch: 1,
        identity: BindIdentity::new(format!("ck-{module}"), "mail"),
        admission_facts: None,
        consumer_capabilities: None,
        scope: None,
        role_versions: None,
        call_mode: None,
    };
    let body = serde_json::to_vec(&bind).unwrap();
    let request = Frame::build(
        FrameType::Request,
        cerebellum::control_flags(),
        0,
        0,
        1,
        body,
    )
    .unwrap();
    let (_writer, mut reader) = rig.start(request).await;
    recv(&mut reader).await
}

fn management() -> RouteTarget {
    RouteTarget::ManagementSurface {
        module_id: "cerebellum".into(),
    }
}

#[tokio::test]
async fn the_registry_and_automations_are_let_in_for_their_one_mail_operation() {
    let registry = first().await;
    let rig = served(&registry, vec![sample("a", 1, 10)], 12_000);
    for (channel, module, own, params, other) in [
        (
            11,
            "entorhinal",
            "mail.source_addresses",
            json!({}),
            REQUEST,
        ),
        (
            12,
            "basal",
            REQUEST,
            draw(ONE, 2, Json::Null),
            "mail.source_addresses",
        ),
    ] {
        let bound = knock(&rig, channel, module, management()).await;
        assert_eq!(bound.header.ty, FrameType::Response, "{module}");
        let answer = decoded(rig.call(channel, own, params).await);
        assert!(answer.get("result").is_some(), "{module}: {answer}");
        for method in [
            other,
            "mail.source_state",
            "mail.source_state_watch",
            "mail.gap_seen",
        ] {
            let refused = decoded(rig.call(channel, method, json!({})).await);
            assert_eq!(
                refused["error"]["code"], "principal_denied",
                "{module} {method}"
            );
        }
        // Operations of other parts, and one that applies waiting consent answers.
        for method in [
            "permissions.list",
            "permissions.revoke",
            "ability_access.list",
            "browser.open_grant",
            "private_content.query",
            "display.read",
            "no_such_operation",
        ] {
            let refused = rig.call(channel, method, json!({})).await;
            assert_eq!(refused.header.ty, FrameType::Error, "{module} {method}");
            let error: Json = serde_json::from_slice(&refused.body).unwrap();
            assert_eq!(error["code"], "principal_denied", "{module} {method}");
        }
    }
}

#[tokio::test]
async fn no_other_part_and_no_other_surface_is_let_in_for_mail() {
    let registry = Registry::new(&[], &[]).await;
    let rig = served(&registry, Vec::new(), 12_000);
    let tools = RouteTarget::ToolProvider {
        module_id: "cerebellum".into(),
    };
    for (channel, module, target) in [
        (21, "plexus", management()),
        (22, "engram", management()),
        (23, "entorhinal", tools),
        (
            24,
            "entorhinal",
            RouteTarget::InternalService {
                module_id: "cerebellum".into(),
                service_id: "mail".into(),
            },
        ),
        (
            25,
            "basal",
            RouteTarget::InternalService {
                module_id: "cerebellum".into(),
                service_id: "mail".into(),
            },
        ),
    ] {
        let refused = knock(&rig, channel, module, target).await;
        assert_eq!(refused.header.ty, FrameType::Error, "{module} {channel}");
        assert!(
            abilities::routes(&rig.planes).get(channel, 1).is_none(),
            "{module}"
        );
    }
}
