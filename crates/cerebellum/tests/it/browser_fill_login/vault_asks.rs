//! A vault that asks the person about a saved login itself: `fill_login` files
//! no card, repeats its question until the vault answers, and never asks for a
//! page that changed meanwhile.
//!
//! Each fixture is built in real time and the clock is paused before the fill,
//! so a wait of minutes takes no time and its pauses are exact.

use super::*;
use std::time::SystemTime;
use tokio::time::Instant;

/// One scripted answer of the vault.
#[derive(Clone)]
enum Step {
    /// The value of `result` in the vault's reply.
    Says(Value),
    /// The vault's own card, ending this many milliseconds after the first
    /// question that got it.
    CardEndingIn(u64),
    /// The vault has no route, as while it restarts.
    Unreachable,
    /// The vault never answers.
    Silent,
}

type OnQuestion = Box<dyn FnMut(usize) + Send>;

/// Answers with `steps` in order; the last one repeats.
struct AskingVault {
    steps: Vec<Step>,
    asked_at: Mutex<Vec<Instant>>,
    card_ends_at_ms: std::sync::OnceLock<u64>,
    /// Called with the number of questions so far, this one included.
    on_question: Mutex<Option<OnQuestion>>,
}

impl AskingVault {
    fn new(steps: impl IntoIterator<Item = Step>) -> Arc<Self> {
        Arc::new(Self {
            steps: steps.into_iter().collect(),
            asked_at: Mutex::default(),
            card_ends_at_ms: Default::default(),
            on_question: Mutex::default(),
        })
    }

    fn questions(&self) -> usize {
        self.asked_at.lock().unwrap().len()
    }

    /// When each question came, in seconds after the first.
    fn seconds(&self) -> Vec<u64> {
        let asked_at = self.asked_at.lock().unwrap();
        asked_at
            .iter()
            .map(|at| at.duration_since(asked_at[0]).as_secs_f64().round() as u64)
            .collect()
    }
}

impl LoginMaterialSource for AskingVault {
    fn secret_use(&self, _: &SecretUseRequest) -> SourceFuture<'_> {
        let count = {
            let mut asked_at = self.asked_at.lock().unwrap();
            asked_at.push(Instant::now());
            asked_at.len()
        };
        if let Some(on_question) = self.on_question.lock().unwrap().as_mut() {
            on_question(count);
        }
        let mut step = self.steps[(count - 1).min(self.steps.len() - 1)].clone();
        if let Step::CardEndingIn(left_ms) = step {
            let ends_at_ms = *self
                .card_ends_at_ms
                .get_or_init(|| wall_clock_ms() + left_ms);
            step = open_card("req_1", ends_at_ms);
        }
        Box::pin(async move {
            match step {
                Step::Says(result) => Ok(cerebellum::browser::fill::SecretUseAnswer::from_wire(
                    zeroize::Zeroizing::new(
                        serde_json::to_vec(&json!({"result": result})).unwrap(),
                    ),
                )),
                Step::CardEndingIn(_) => unreachable!("replaced by the card above"),
                Step::Unreachable => Err(cerebellum::browser::fill::SourceUnavailable),
                Step::Silent => std::future::pending().await,
            }
        })
    }
}

fn open() -> Step {
    open_card("req_1", FAR_AWAY_MS)
}

/// The vault saved no card.
fn no_card() -> Step {
    Step::Says(json!({"status": "approval_required"}))
}

fn open_card(request_id: &str, expires_at_ms: u64) -> Step {
    Step::Says(json!({
        "status": "approval_required", "request_id": request_id, "expires_at_ms": expires_at_ms,
    }))
}

fn old_form() -> Step {
    Step::Says(json!({
        "status": "approval_required", "request_id": "req_vault_1",
        "statement_b64url": "c3Q", "expires_at_ms": FAR_AWAY_MS,
    }))
}

fn pending_limit(reason: Option<&str>) -> Step {
    let mut error = json!({"code": "pending_limit", "class": "transient"});
    if let Some(reason) = reason {
        error["reason"] = json!(reason);
    }
    Step::Says(json!({"error": error}))
}

fn released() -> Step {
    Step::Says(json!({
        "status": "released", "kind": "site_login", "username": USERNAME, "password": PASSWORD,
    }))
}

const FAR_AWAY_MS: u64 = 4_102_444_800_000;

fn wall_clock_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

async fn asking_fixture(vault: &Arc<AskingVault>) -> Fixture {
    fixture_with_source(
        Page::default(),
        VaultState::default(),
        Duration::from_secs(600),
        Some(vault.clone()),
    )
    .await
}

/// Holds the clock still, except for the waits that nothing else can end, until
/// dropped. A test with several fixtures builds the next one in real time.
struct PausedClock;

impl PausedClock {
    fn pause() -> Self {
        tokio::time::pause();
        Self
    }
}

impl Drop for PausedClock {
    fn drop(&mut self) {
        tokio::time::resume();
    }
}

/// A fill under way on a paused clock.
struct Fill {
    replies: mpsc::Receiver<Frame>,
    _clock: PausedClock,
}

/// Send a fill with the clock paused.
async fn start(fixture: &Fixture, limit: Option<Duration>) -> Fill {
    let arguments = fixture.fill_arguments(false).await;
    let clock = PausedClock::pause();
    let frame = tool_frame(
        fixture.corr(),
        json!({"name": "browser.fill_login", "arguments": arguments}),
    );
    let (tx, rx) = mpsc::channel(8);
    match limit {
        None => cerebellum::handle_frame_for_test(frame, &tx, &fixture.planes)
            .await
            .map(|_| ()),
        Some(limit) => {
            cerebellum::handle_browser_consent_deadline_for_test(frame, &tx, &fixture.planes, limit)
                .await
        }
    }
    .unwrap();
    Fill {
        replies: rx,
        _clock: clock,
    }
}

/// The fill's reply, on the paused clock.
async fn reply(fill: &mut Fill) -> Value {
    reply_body(
        &tokio::time::timeout(Duration::from_secs(3_600), fill.replies.recv())
            .await
            .expect("the fill replies")
            .unwrap(),
    )
}

/// Whatever ended the wait, no card of ours was filed, withdrawn or
/// acknowledged, and the reply is one the fill's schema declares.
fn assert_no_card_and_valid_reply(fixture: &Fixture) {
    let calls = fixture.carrier().calls();
    assert!(calls.is_empty(), "{calls:?}");
    assert!(fixture.planes.browser.result_schema_findings().is_empty());
}

/// Run one fill against `steps` and check that nothing was typed.
async fn refused(steps: impl IntoIterator<Item = Step>) -> (Value, Vec<u64>) {
    let vault = AskingVault::new(steps);
    let fixture = asking_fixture(&vault).await;
    let reply = reply(&mut start(&fixture, None).await).await;
    assert_eq!(fixture.page.insertions(), 0, "{reply}");
    assert_no_card_and_valid_reply(&fixture);
    (reply, vault.seconds())
}

fn assert_not_approved(reply: &Value, outcome: &str, decision: &str) {
    assert_eq!(reply["outcome"], outcome, "{reply}");
    assert_eq!(reason_code(reply), "login_approval_not_given", "{reply}");
    assert_eq!(reply["detail"]["decision"], decision, "{reply}");
}

fn waiting_calls(fixture: &Fixture) -> (u64, u64) {
    let subc_protocol::session::ModuleControlResponse::HealthCheck {
        metrics: Some(metrics),
        ..
    } = fixture.planes.health.report()
    else {
        panic!("health metrics");
    };
    (
        metrics["awaitingConsent"].as_u64().unwrap(),
        metrics["inFlightActions"].as_u64().unwrap(),
    )
}

#[tokio::test]
async fn the_login_is_filled_when_the_vault_releases_it_and_no_card_is_filed() {
    // In the second case the vault could save its card only a moment later.
    for first in [open(), no_card()] {
        let vault = AskingVault::new([first, open(), open(), released()]);
        let fixture = asking_fixture(&vault).await;
        let reply = reply(&mut start(&fixture, None).await).await;
        assert_eq!(reply["outcome"], "ok", "{reply}");
        assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
        assert_eq!(vault.seconds(), [0, 2, 4, 6]);
        assert_no_card_and_valid_reply(&fixture);
        let journal = fixture.planes.browser.journal_export_for_test().await;
        assert!(journal.contains("browser.fill_login"));
        for secret in [USERNAME, PASSWORD] {
            assert!(!reply.to_string().contains(secret));
            assert!(!journal.contains(secret));
        }
    }
}

#[tokio::test]
async fn the_vault_is_asked_every_two_seconds_and_after_two_minutes_every_five() {
    let vault = AskingVault::new([open()]);
    let fixture = asking_fixture(&vault).await;
    let mut fill = start(&fixture, Some(Duration::from_secs(140))).await;
    assert_not_approved(&reply(&mut fill).await, "authorization_denied", "waiting");
    let expected: Vec<u64> = (0..=60).map(|n| n * 2).chain([125, 130, 135]).collect();
    assert_eq!(vault.seconds(), expected);
}

#[tokio::test]
async fn an_unanswered_question_ends_as_waiting_at_our_own_limit() {
    let vault = AskingVault::new([open()]);
    let fixture = asking_fixture(&vault).await;
    let mut fill = start(&fixture, None).await;
    let started = Instant::now();
    let reply = reply(&mut fill).await;
    assert_eq!(started.elapsed().as_secs(), 120);
    assert_not_approved(&reply, "authorization_denied", "waiting");
    assert!(reply["remedy"]
        .as_str()
        .unwrap()
        .contains("no message tells you when"));
    assert_eq!(fixture.page.insertions(), 0);
    assert_no_card_and_valid_reply(&fixture);
}

#[tokio::test]
async fn a_pending_limit_after_an_open_question_is_the_persons_no_unless_it_says_otherwise() {
    for (reason, outcome, decision) in [
        (None, "authorization_denied", "declined"),
        (Some("declined"), "authorization_denied", "declined"),
        // A vault that names another reason says that it wasn't a no.
        (Some("future_word"), "consent_unavailable", "too_many_open"),
    ] {
        let (reply, asked) = refused([open(), open(), pending_limit(reason), released()]).await;
        assert_not_approved(&reply, outcome, decision);
        assert_eq!(asked, [0, 2, 4]);
    }
}

#[tokio::test]
async fn a_pending_limit_on_the_first_question_tells_a_no_from_too_many_questions() {
    for (reason, outcome, decision) in [
        (Some("declined"), "authorization_denied", "declined"),
        (None, "consent_unavailable", "too_many_open"),
        (Some("future_word"), "consent_unavailable", "too_many_open"),
    ] {
        let (reply, asked) = refused([pending_limit(reason), released()]).await;
        assert_not_approved(&reply, outcome, decision);
        assert_eq!(asked, [0]);
    }
}

#[tokio::test]
async fn no_card_after_an_open_one_or_the_old_form_means_that_the_question_ran_out() {
    for second in [no_card(), old_form()] {
        let (reply, asked) = refused([open(), second, released()]).await;
        assert_not_approved(&reply, "authorization_denied", "expired");
        assert_eq!(asked, [0, 2]);
    }
}

/// Another call of the same Fonso can use up a yes for one use. The person is
/// then asked again, and somebody has to wait for that answer.
#[tokio::test]
async fn a_new_card_before_the_end_of_the_known_one_is_waited_for() {
    let vault = AskingVault::new([
        open(),
        open_card("req_2", FAR_AWAY_MS),
        open_card("req_2", FAR_AWAY_MS),
        released(),
    ]);
    let fixture = asking_fixture(&vault).await;
    let reply = reply(&mut start(&fixture, None).await).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(vault.seconds(), [0, 2, 4, 6]);
}

#[tokio::test]
async fn a_vault_that_saves_no_card_is_asked_for_ten_seconds() {
    let (reply, asked) = refused([no_card()]).await;
    assert_not_approved(&reply, "consent_unavailable", "not_asked");
    assert_eq!(asked, [0, 2, 4, 6, 8, 10]);
}

/// The vault's own recordings of a saved login, with its times moved to now.
#[tokio::test]
async fn the_vaults_recorded_answers_fill_the_login_or_say_no() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(
        "../../vectors/secret-use-v1/fleet/samples.json"
    ))
    .unwrap();
    for (case, outcome, decision) in [
        ("site_login_approved_once", "ok", None),
        (
            "site_login_declined",
            "authorization_denied",
            Some("declined"),
        ),
    ] {
        let case = cases.iter().find(|found| found["case"] == case).unwrap();
        let recorded = case["steps"].as_array().unwrap();
        let later = wall_clock_ms() - recorded[0]["at_ms"].as_u64().unwrap();
        let vault = AskingVault::new(recorded.iter().map(|step| {
            let mut result = step["response"]["result"].clone();
            if let Some(end) = result["expires_at_ms"].as_u64() {
                result["expires_at_ms"] = json!(end + later);
            }
            Step::Says(result)
        }));
        let fixture = asking_fixture(&vault).await;
        let reply = reply(&mut start(&fixture, None).await).await;
        assert_eq!(reply["outcome"], outcome, "{reply}");
        assert_eq!(reply["detail"]["decision"].as_str(), decision, "{reply}");
        assert_eq!(vault.seconds(), [0, 2]);
        let typed = decision.map_or("fixture-password", |_| "");
        assert_eq!(fixture.page.value(PASSWORD_NODE), typed);
    }
}

#[tokio::test]
async fn the_vault_is_not_asked_within_five_seconds_of_its_cards_end() {
    // The card ends ten seconds after the first question. That leaves room for
    // the questions at 2 s and 4 s; the one at 6 s would be too late.
    let (reply, asked) = refused([Step::CardEndingIn(10_000)]).await;
    assert_not_approved(&reply, "authorization_denied", "expired");
    assert_eq!(asked, [0, 2, 4]);
}

#[tokio::test]
async fn any_other_refusal_while_waiting_is_given_as_it_is() {
    let (reply, asked) = refused([
        open(),
        Step::Says(
            json!({"error": {"code": "not_found", "class": "permanent", "reason": "unknown_name"}}),
        ),
        released(),
    ])
    .await;
    assert_eq!(reply["outcome"], "authorization_denied", "{reply}");
    assert_eq!(reason_code(&reply), "login_unavailable", "{reply}");
    assert_eq!(reply["detail"]["reason"], "unknown_name", "{reply}");
    assert_eq!(asked, [0, 2]);
}

#[tokio::test]
async fn a_vault_that_restarts_while_the_person_decides_is_asked_again() {
    let vault = AskingVault::new([
        open(),
        Step::Unreachable,
        Step::Unreachable,
        open(),
        released(),
    ]);
    let fixture = asking_fixture(&vault).await;
    let reply = reply(&mut start(&fixture, None).await).await;
    assert_eq!(reply["outcome"], "ok", "{reply}");
    assert_eq!(fixture.page.value(PASSWORD_NODE), PASSWORD);
    assert_eq!(vault.seconds(), [0, 2, 4, 6, 8]);
}

/// The vault tells a no for a minute. After a longer silence the next question
/// could be a new card for a person who has just said no.
#[tokio::test]
async fn a_vault_that_is_silent_for_a_minute_is_not_asked_again() {
    let (reply, asked) = refused([open(), Step::Unreachable]).await;
    assert_not_approved(&reply, "authorization_denied", "expired");
    assert_eq!(asked.last(), Some(&58));
}

#[tokio::test]
async fn a_vault_that_is_unreachable_at_first_is_not_waited_for() {
    let (reply, asked) = refused([Step::Unreachable, released()]).await;
    assert_eq!(reason_code(&reply), "vault_unavailable", "{reply}");
    assert_eq!(asked, [0]);
}

/// The vault would release the login on the next question, which would spend a
/// permission for one use. It must not be asked for the page that is there now.
#[tokio::test]
async fn a_page_that_changes_while_the_question_is_open_is_never_asked_about_again() {
    for changes_at in [1, 2] {
        let mut steps = vec![open(); changes_at];
        steps.push(released());
        let vault = AskingVault::new(steps);
        let fixture = asking_fixture(&vault).await;
        let page = fixture.page.clone();
        *vault.on_question.lock().unwrap() = Some(Box::new(move |count| {
            if count == changes_at {
                page.navigate_away();
            }
        }));
        let reply = reply(&mut start(&fixture, None).await).await;
        assert_eq!(reply["outcome"], "stale_snapshot", "{reply}");
        assert_eq!(vault.questions(), changes_at);
        assert_eq!(fixture.page.insertions(), 0);
        assert_no_card_and_valid_reply(&fixture);
    }
}

#[tokio::test]
async fn the_call_counts_as_waiting_for_a_person_until_it_replies() {
    let vault = AskingVault::new([open()]);
    let fixture = asking_fixture(&vault).await;
    let mut fill = start(&fixture, None).await;
    tokio::time::sleep(Duration::from_secs(11)).await;
    assert_eq!(vault.questions(), 6);
    assert_eq!(waiting_calls(&fixture), (1, 0));
    reply(&mut fill).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(waiting_calls(&fixture), (0, 0));
}

/// Stopping the call, closing its route and draining the module each end the
/// wait, both between two questions and while the vault has one.
#[tokio::test]
async fn a_stopped_call_a_closed_route_and_a_drain_end_the_questions() {
    for ended_by in ["cancel", "goodbye", "drain"] {
        for second in [open(), Step::Silent] {
            let vault = AskingVault::new([open(), second]);
            let fixture = asking_fixture(&vault).await;
            let mut fill = start(&fixture, None).await;
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert_eq!(vault.questions(), 2);
            let corr = *fixture.next_corr.lock().unwrap();
            let (kind, channel, epoch, corr, body) = match ended_by {
                "cancel" => (FrameType::Cancel, CHANNEL, EPOCH, corr, vec![]),
                "goodbye" => (FrameType::Goodbye, CHANNEL, EPOCH, 0, vec![]),
                _ => (
                    FrameType::Push,
                    0,
                    0,
                    0,
                    serde_json::to_vec(
                        &json!({"op": "module.draining", "reason": "restart", "deadline_ms": 123}),
                    )
                    .unwrap(),
                ),
            };
            let frame = Frame::build_with_version(
                PROTOCOL_VERSION,
                kind,
                Flags::new(false, Priority::Interactive, false),
                channel,
                epoch,
                corr,
                body,
            )
            .unwrap();
            let (tx, _control) = mpsc::channel(8);
            cerebellum::handle_frame_for_test(frame, &tx, &fixture.planes)
                .await
                .unwrap();
            if ended_by != "goodbye" {
                let expected = if ended_by == "cancel" {
                    "cancelled"
                } else {
                    "module_draining"
                };
                let reply = reply(&mut fill).await;
                assert!(reply.to_string().contains(expected), "{ended_by}: {reply}");
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
            assert_eq!(vault.questions(), 2, "{ended_by}: the vault was asked on");
            assert_eq!(waiting_calls(&fixture), (0, 0), "{ended_by}");
            assert_eq!(fixture.page.insertions(), 0);
            assert_no_card_and_valid_reply(&fixture);
        }
    }
}

/// A flow, and a program's run without a Fonso's session behind it, get their
/// refusal at once: nobody there could use an answer that comes later. The
/// refusal still says that the person was asked, because the vault did ask.
#[tokio::test]
async fn a_flow_and_a_run_without_a_session_do_not_wait() {
    for flow in [true, false] {
        let vault = AskingVault::new([open(), released()]);
        let fixture = asking_fixture(&vault).await;
        let arguments = fixture.fill_arguments(false).await;
        let mut facts = fixture
            .planes
            .routes
            .accepted_bind_for_test(CHANNEL, EPOCH)
            .unwrap();
        if flow {
            facts.flow_id = Some("flow-test".into());
        } else {
            facts.scope.as_mut().unwrap().attributes.run_id = Some("run-test".into());
        }
        fixture.planes.routes.insert_for_test(CHANNEL, EPOCH, facts);
        let _clock = PausedClock::pause();
        let started = Instant::now();
        let reply = fixture.call("browser.fill_login", arguments).await;
        assert_not_approved(&reply, "authorization_denied", "asked_without_waiting");
        assert_eq!(
            reply["remedy"],
            "The person has been asked to allow this saved login, but this run doesn't wait for the answer. It can use the login once they've allowed it."
        );
        assert_eq!(started.elapsed().as_secs(), 0, "flow={flow}");
        assert_eq!(vault.questions(), 1, "flow={flow}");
        assert_eq!(fixture.page.insertions(), 0);
        assert_no_card_and_valid_reply(&fixture);
    }
}

/// A program's call ends after 20 s, also when the vault doesn't answer the
/// last question.
#[tokio::test]
async fn a_program_waits_twenty_seconds_at_most() {
    for (second, questions) in [(open(), 10), (Step::Silent, 2)] {
        let vault = AskingVault::new([open(), second]);
        let fixture = asking_fixture(&vault).await;
        bind_program(&fixture.planes).await;
        let mut arguments = fixture.fill_arguments(false).await;
        arguments["action"] = json!("fill_login");
        let _clock = PausedClock::pause();
        let started = Instant::now();
        let reply = program_exchange(
            &fixture.planes,
            PROGRAM,
            json!({"name": "browser_use", "call_key": "fill", "arguments": arguments}),
        )
        .await;
        let reply: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(started.elapsed().as_secs(), 20, "{reply}");
        assert!(reply.get("held").is_none(), "{reply}");
        assert_not_approved(
            &reply["structuredContent"],
            "authorization_denied",
            "waiting",
        );
        assert_eq!(vault.questions(), questions);
        assert_eq!(fixture.page.insertions(), 0);
        assert_no_card_and_valid_reply(&fixture);
    }
}
