//! A site card in the person's Chrome that a suspended program waits for. The
//! scripted consent service panics on an unscripted call, so an unexpected
//! `consent.detach` fails the exchange that sent it.

use super::super::website_reader::{answer_accepted, saved_registry};
use super::*;
use crate::agent_grants::{AgentGrants, TestWebsiteClock};
use crate::cingulate_client::desk::RaisedCard;

const ID: &str = "el_site_program";
const ALWAYS: &str = "allow_origin_always";

fn store() -> Arc<AgentGrants> {
    Arc::new(
        AgentGrants::in_memory(Some("test-machine".into()))
            .with_fixture_clock(TestWebsiteClock::new()),
    )
}

async fn fixture(
    script: &Arc<ScriptedCingulate>,
    store: &Arc<AgentGrants>,
    saved: &[RaisedCard],
) -> Fixture {
    let fixture = Fixture::with_saved_cards(
        Some(Arc::new(Arc::clone(script))),
        Some(Arc::clone(store)),
        false,
        saved,
    );
    bind_run(&fixture, true).await;
    fixture
}

fn open_tab() -> Value {
    json!({"browser":"user","action":"open_tab","url":"https://example.com/start"})
}

fn raises(script: &Arc<ScriptedCingulate>) {
    script.then(
        wire::CONSENT_REQUEST,
        Reply::Result(json!({"elicitation_id":ID})),
    );
}

fn feeds(script: &Arc<ScriptedCingulate>, records: Value) {
    script
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"records":records,"cursor":1})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({"cursor":1})));
}

fn detaches(script: &Arc<ScriptedCingulate>) {
    script.then(
        wire::CONSENT_DETACH,
        Reply::Result(json!({"elicitation_id":ID,"state":"pending","detached":true})),
    );
}

fn detach_count(script: &Arc<ScriptedCingulate>) -> usize {
    script
        .methods()
        .iter()
        .filter(|method| *method == wire::CONSENT_DETACH)
        .count()
}

async fn hold(fixture: &Fixture) {
    let held = fixture
        .finish(start_run(fixture, open_tab(), Some("asked")))
        .await;
    assert_eq!(held["held"]["detail"]["ask_id"], ID, "{held}");
}

async fn withdraw(fixture: &Fixture) {
    let reply = fixture
        .finish(start_run_named(
            fixture,
            "tool.withdraw",
            json!({"call_key":"asked"}),
            None,
        ))
        .await;
    assert_eq!(reply["answer"], "withdrawn", "{reply}");
}

/// A head call that doesn't share the program's browser lane, as when the
/// head's relay and runner routes carry different conversation keys. In one
/// lane the program's call would wait until this one is done with its card.
fn start_beside_the_lane(fixture: &Fixture, channel: u16, args: Value) -> Started {
    let corr = fixture.corr.fetch_add(1, Ordering::Relaxed);
    let frame = tool_frame(channel, corr, args);
    let registration = fixture
        .planes
        .test_cancellations()
        .register((channel, 1, corr));
    let (writer, replies) = mpsc::channel(16);
    let planes = fixture.planes.clone();
    let task = tokio::spawn(crate::computer_grants::tests::with_live(async move {
        let _registration = registration;
        crate::handle_route_request(frame, &writer, &planes)
            .await
            .unwrap();
    }));
    Started {
        corr,
        replies,
        task,
    }
}

/// Any call of the head's session reads the answers feed first.
async fn head_status(fixture: &Fixture) {
    let reply = fixture
        .finish(fixture.start_arbitrated(json!({"browser":"user","action":"status"})))
        .await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
}

fn always(store: &AgentGrants) -> Value {
    answer_accepted(store, ID, ALWAYS, Some(store.now_ms()))
}

fn rows(store: &AgentGrants) -> usize {
    store.live_rows(None, store.now_ms()).unwrap().len()
}

#[tokio::test]
async fn ending_the_program_detaches_its_open_site_card_and_keeps_its_offer() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let store = store();
    let fixture = fixture(&script, &store, &[]).await;
    raises(&script);
    hold(&fixture).await;
    assert_eq!(script.methods(), [wire::CONSENT_REQUEST]);
    feeds(&script, json!([]));
    detaches(&script);
    withdraw(&fixture).await;
    assert_eq!(script.methods().last().unwrap(), wire::CONSENT_DETACH);
    let saved = saved_registry(&fixture);
    assert!(saved[0].lifecycle.user_browser_detached);
    assert!(!saved[0].lifecycle.program_waits);
    assert!(saved[0].lifecycle.user_browser_grant.is_some());
    let tabs = fixture.state.lock().unwrap().tabs.len();
    feeds(&script, json!([always(&store)]));
    head_status(&fixture).await;
    assert_eq!(rows(&store), 1);
    assert_eq!(detach_count(&script), 1);
    assert_eq!(
        fixture.state.lock().unwrap().tabs.len(),
        tabs,
        "the withdrawn call never runs"
    );
}

#[tokio::test]
async fn an_ordinary_call_joining_the_programs_site_card_keeps_its_wake() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let store = store();
    let fixture = fixture(&script, &store, &[]).await;
    raises(&script);
    hold(&fixture).await;
    feeds(&script, json!([]));
    script.then(
        wire::CONSENT_AWAIT,
        Reply::Result(json!({"elicitation_id":ID,"state":"pending"})),
    );
    detaches(&script);
    let pending = fixture.finish(fixture.start_arbitrated(open_tab())).await;
    assert_eq!(pending["outcome"], "consent_pending", "{pending}");
    assert_eq!(detach_count(&script), 1);
    let saved = saved_registry(&fixture);
    assert!(saved[0].lifecycle.user_browser_detached);
    feeds(&script, json!([]));
    withdraw(&fixture).await;
    assert_eq!(detach_count(&script), 1);
}

#[tokio::test]
async fn a_joined_call_that_loses_the_service_leaves_the_detach_to_the_program() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let store = store();
    let fixture = fixture(&script, &store, &[]).await;
    raises(&script);
    hold(&fixture).await;
    feeds(&script, json!([]));
    script.then(wire::CONSENT_AWAIT, Reply::Transport);
    let refused = fixture.finish(fixture.start_arbitrated(open_tab())).await;
    assert_eq!(refused["reason"], "consent_unavailable", "{refused}");
    assert_eq!(detach_count(&script), 0);
    feeds(&script, json!([]));
    detaches(&script);
    withdraw(&fixture).await;
    assert_eq!(detach_count(&script), 1);
}

#[tokio::test]
async fn a_program_joining_a_waiting_calls_site_card_saves_no_offer_for_it() {
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let store = store();
    let fixture = fixture(&script, &store, &[]).await;
    raises(&script);
    let (called, waiting) = tokio::sync::oneshot::channel();
    let (answer, reply) = tokio::sync::oneshot::channel();
    script.then(wire::CONSENT_AWAIT, Reply::Controlled { called, reply });
    let ordinary = start_beside_the_lane(&fixture, 1, open_tab());
    waiting.await.unwrap();
    feeds(&script, json!([]));
    hold(&fixture).await;
    // The waiting call can still cancel the card, so a crash now must not
    // leave anything that could grant.
    let saved = saved_registry(&fixture);
    assert!(!saved[0].lifecycle.program_waits);
    assert!(!saved[0].lifecycle.user_browser_detached);
    assert!(saved[0].lifecycle.user_browser_grant.is_none());
    feeds(&script, json!([]));
    withdraw(&fixture).await;
    assert_eq!(detach_count(&script), 0);
    answer.send(always(&store)).unwrap();
    let opened = fixture.finish(ordinary).await;
    assert_eq!(opened["outcome"], "ok", "{opened}");
    assert_eq!(rows(&store), 1);
}

#[tokio::test]
async fn a_restart_applies_the_programs_site_answer_once() {
    for answered_first in [false, true] {
        let script = ScriptedCingulate::new()
            .accept_execution_reports()
            .advertise_answer_uptime();
        let store = store();
        let before = fixture(&script, &store, &[]).await;
        raises(&script);
        hold(&before).await;
        let saved = saved_registry(&before);
        drop(before);
        assert!(saved[0].lifecycle.program_waits);
        assert!(!saved[0].lifecycle.user_browser_detached);
        assert!(saved[0].lifecycle.user_browser_grant.is_some());

        let fixture = fixture(&script, &store, &saved).await;
        let answer = always(&store);
        if answered_first {
            script.then(wire::CONSENT_DETACH, Reply::Result(answer.clone()));
        } else {
            detaches(&script);
            feeds(&script, json!([]));
            head_status(&fixture).await;
            assert!(saved_registry(&fixture)[0].lifecycle.user_browser_detached);
        }
        feeds(&script, json!([answer]));
        head_status(&fixture).await;
        assert_eq!(rows(&store), 1, "answered first: {answered_first}");
        assert_eq!(detach_count(&script), 1);
        let card = &saved_registry(&fixture)[0];
        assert!(card.applied && !card.lifecycle.program_waits);
    }
}

/// The person answered, then removed a permission that lies in the answer, and only
/// after a restart the answer is read.
#[tokio::test]
async fn after_a_restart_an_older_site_answer_doesnt_bring_back_what_was_removed() {
    use crate::agent_grants::{AgentGrant, GrantSubject};

    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    let clock = TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::in_memory(Some("test-machine".into())).with_fixture_clock(clock.clone()),
    );
    let before = fixture(&script, &store, &[]).await;
    raises(&script);
    hold(&before).await;
    let saved = saved_registry(&before);
    drop(before);

    clock.advance_ms(1);
    let answer = always(&store);
    clock.advance_ms(1);
    let offer = saved[0].lifecycle.user_browser_grant.as_ref().unwrap();
    let id = store
        .upsert(
            AgentGrant {
                id: String::new(),
                holder: offer.holder.clone(),
                subject: GrantSubject::AllSites,
                browser_target: Some(crate::agent_grants::BrowserTarget::UserBrowser),
                machine_uuid: "test-machine".into(),
                granted_at_ms: store.now_ms(),
                expires_at_ms: None,
                card_ref: Some("another-card".into()),
                max_level: 3,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            store.now_ms(),
        )
        .unwrap();
    assert!(store.revoke(&id, store.now_ms()).unwrap());
    clock.advance_ms(1);

    let fixture = fixture(&script, &store, &saved).await;
    detaches(&script);
    feeds(&script, json!([]));
    head_status(&fixture).await;
    feeds(&script, json!([answer]));
    head_status(&fixture).await;
    assert_eq!(rows(&store), 0);
    assert!(saved_registry(&fixture)[0].applied, "the answer was read");
}

/// A call that joins the program's card takes its grant offer off the disk,
/// because it can cancel the card. When it ends it leaves the card to the
/// program, and the offer goes back once no other call can cancel it.
#[tokio::test]
async fn leaving_calls_return_the_site_card_and_its_offer_to_the_program() {
    for route_closed in [false, true] {
        let script = ScriptedCingulate::new()
            .accept_execution_reports()
            .advertise_answer_uptime();
        let store = store();
        let fixture = fixture(&script, &store, &[]).await;
        raises(&script);
        hold(&fixture).await;
        let mut waiting = Vec::new();
        for joined in 1..=2 {
            feeds(&script, json!([]));
            script.then(wire::CONSENT_AWAIT, Reply::Hang);
            waiting.push(start_beside_the_lane(&fixture, 2, open_tab()));
            until(|| {
                script
                    .methods()
                    .iter()
                    .filter(|method| *method == wire::CONSENT_AWAIT)
                    .count()
                    == joined
            })
            .await;
        }
        let offer_on_disk = || {
            let saved = saved_registry(&fixture);
            assert_eq!(
                saved[0].lifecycle.program_waits,
                saved[0].lifecycle.user_browser_grant.is_some()
            );
            assert!(!saved[0].lifecycle.user_browser_detached);
            saved[0].lifecycle.program_waits
        };
        assert!(!offer_on_disk());
        let first = waiting.remove(0);
        let cancel = |corr| {
            fixture
                .planes
                .test_cancellations()
                .get((2, 1, corr))
                .unwrap()
                .cancel()
        };
        cancel(first.corr);
        let reply = fixture.finish(first).await;
        assert_eq!(reply["outcome"], "cancelled", "{reply}");
        assert!(!offer_on_disk(), "the other call can still cancel the card");
        let last = waiting.remove(0);
        if route_closed {
            fixture.planes.test_routes().remove(2, 1);
            tokio::time::timeout(HANG_GUARD, last.task)
                .await
                .expect("the call ends with its route")
                .unwrap();
        } else {
            cancel(last.corr);
            fixture.finish(last).await;
        }
        assert!(offer_on_disk());
        assert_eq!(detach_count(&script), 0);
        assert!(!script
            .methods()
            .iter()
            .any(|method| method == wire::CONSENT_WITHDRAW));

        let tabs = fixture.state.lock().unwrap().tabs.len();
        feeds(&script, json!([always(&store)]));
        let result = tokio::time::timeout(HANG_GUARD, async {
            loop {
                let reply = fixture
                    .finish(start_run_named(
                        &fixture,
                        "late_results",
                        json!({"since":null}),
                        None,
                    ))
                    .await;
                if let [entry] = reply["entries"].as_array().unwrap().as_slice() {
                    break entry.clone();
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the program goes on with the answer");
        assert_eq!(result["kind"], "result", "{result}");
        assert_eq!(structured(&result["result"])["outcome"], "ok", "{result}");
        assert_eq!(rows(&store), 1);
        assert_eq!(fixture.state.lock().unwrap().tabs.len(), tabs + 1);
    }
}
