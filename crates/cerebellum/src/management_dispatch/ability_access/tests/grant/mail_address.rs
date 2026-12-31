use super::*;
use crate::ability::MAIL_ADDRESS;
use crate::mail_address::{
    fake::{FakeMail, FakePermission, Message, Question},
    page::{Direction, PageQuery},
    MailWorker, SourceError, State,
};
use crate::test_support::HANG_GUARD;
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};
use std::time::Instant;

mod samples;

const ADDRESS: &str = "O'Neil+Team@Example.com";
const CASE_CHANGED: &str = "o'neil+team@example.COM";
const OTHER: &str = "deleted-fonso";
const TITLE: &str = "Mail to one address";

fn fixture() -> Option<Fixture> {
    option_env!("CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION")
        .filter(|key| !key.trim().is_empty())
        .map(|_| {
            let calendar = ScopeChoice {
                id: "live".into(),
                label: "Work".into(),
                account: None,
                kind: None,
                detail: None,
            };
            let f = Fixture::on(Platform::MacOs, vec![calendar]);
            f.store().enable_unrestricted_mail_fixture(AGENT);
            f.store().enable_unrestricted_mail_fixture(OTHER);
            f
        })
}

fn params(offer: &Value, agent: &str, address: &str) -> Value {
    let mut params = grant_params(offer, json!({"address": [address]}));
    params["agent_id"] = json!(agent);
    params
}

fn item(mut params: Value) -> Value {
    params.as_object_mut().unwrap().remove("agent_id");
    params
}

fn section(options: Value) -> Value {
    json!({
        "key": "address", "label": "Email address", "item_noun": "email address",
        "item_kind": "email_address",
        "options": options, "min": 1, "max": 1,
        "input": {"kind": "email", "max_bytes": 100,
            "hint": "The Fonso gets mail to this address when it arrives in Mail."}
    })
}

async fn confirmed(f: &Fixture, params: Value, summary: &str) -> Value {
    let (writer, mut outgoing) = mpsc::channel(8);
    start(f, &writer, 8, params).await;
    allow(f, confirmation(&mut outgoing, summary).await);
    reply(&mut outgoing, 8).await
}

#[tokio::test]
async fn choices_only_reports_known_source_problems_for_a_granted_address() {
    let Some(mut f) = fixture() else { return };
    let source = FakeMail::new(vec![]);
    source.set_state(State::NotRunning);
    f.planes.mail_address = Some(Arc::new(MailWorker::start(source.clone()).unwrap()));
    let offer = choices(&f, MAIL_ADDRESS).await;
    assert!(offer.get("source_state").is_none());
    assert!(source.questions().is_empty());
    assert_eq!(
        confirmed(
            &f,
            params(&offer, AGENT, ADDRESS),
            &format!("Turn on {TITLE} for this Fonso: {ADDRESS}")
        )
        .await,
        json!({"result":{"state":"granted"}}),
    );
    for (state, reason) in [
        (State::NotRunning, Some("not_running")),
        (State::Refused, Some("not_permitted")),
        (State::NotAskedYet, Some("not_permitted")),
        (State::Ready, None),
        (State::Unknown, None),
    ] {
        source.set_state(state);
        let reply = choices(&f, MAIL_ADDRESS).await;
        assert_eq!(
            reply.get("source_state").cloned(),
            reason.map(|r| json!({"reason":r}))
        );
    }
    assert_eq!(source.questions(), [Question::State; 5]);

    let held = source.hold_next(Question::State);
    let (observed, reply) = tokio::join!(
        tokio::time::timeout(HANG_GUARD, held.started),
        choices(&f, MAIL_ADDRESS),
    );
    observed.unwrap().unwrap();
    assert!(reply.get("source_state").is_none());
    held.release.send(()).unwrap();

    source.set_state(State::NotRunning);
    let asked = source.questions();
    call(
        &f.planes,
        REVOKE,
        json!({"agent_id":AGENT, "ability":MAIL_ADDRESS}),
    )
    .await;
    assert_eq!(choices(&f, MAIL_ADDRESS).await, offer);
    assert_eq!(source.questions(), asked);
}

#[tokio::test]
async fn choices_without_time_for_mail_answer_without_asking_it() {
    let Some(mut f) = fixture() else { return };
    let source = FakeMail::new(vec![]);
    source.set_state(State::NotRunning);
    f.planes.mail_address = Some(Arc::new(MailWorker::start(source.clone()).unwrap()));
    let offer = choices(&f, MAIL_ADDRESS).await;
    confirmed(
        &f,
        params(&offer, AGENT, ADDRESS),
        &format!("Turn on {TITLE} for this Fonso: {ADDRESS}"),
    )
    .await;

    // Dispatch directly: the wire entry point always gives a call its full time.
    let (writer, mut outgoing) = mpsc::channel(8);
    let request = request(json!({"method":CHOICES,
        "params":{"agent_id":AGENT, "ability":MAIL_ADDRESS}}));
    crate::call_context::CALL_DEADLINE
        .scope(
            tokio::time::Instant::now(),
            crate::management_dispatch::handle_management_request(
                request,
                &writer,
                &desktop(),
                &f.planes,
            ),
        )
        .await
        .unwrap();
    let shown = &body(&recv(&mut outgoing).await)["result"];
    assert_eq!(shown["picks"], json!({"address":[ADDRESS]}));
    assert!(shown.get("source_state").is_none());
    assert!(source.questions().is_empty());
}

#[tokio::test]
async fn held_mail_does_not_block_browser_or_choices_and_expired_mail_never_starts() {
    use crate::call_mode_tests::held_reply_tests::{
        decode, exchange, held_browser_tests::fixture_service,
    };

    let Some(mut f) = fixture() else { return };
    let offer = choices(&f, MAIL_ADDRESS).await;
    assert_eq!(
        confirmed(
            &f,
            params(&offer, AGENT, ADDRESS),
            &format!("Turn on {TITLE} for this Fonso: {ADDRESS}")
        )
        .await,
        json!({"result":{"state":"granted"}}),
    );

    // Both routes dispatch against the same Planes; the browser has a ready
    // in-process session and never starts a browser executable.
    let consent = crate::tests::ScriptedConsent::new();
    let (browser, _, _) =
        fixture_service(&consent, Planes::short_test_browser_config(), None).await;
    f.planes.sessions = browser.sessions.clone();
    f.planes
        .routes
        .insert(8, 3, browser.routes.get(8, 3).unwrap());

    let source = FakeMail::new(vec![Message::new("account-a", 1, 10, ADDRESS)]);
    source.set_state(State::NotRunning);
    let held = source.hold_next(Question::Page);
    let worker = Arc::new(MailWorker::start(source.clone()).unwrap());
    f.planes.mail_address = Some(worker.clone());
    let query = PageQuery {
        direction: Direction::NewestFirst,
        oldest_second: None,
        newest_second: None,
        after: None,
        limit: 1,
    };
    let first = tokio::spawn({
        let worker = worker.clone();
        async move { worker.page(query, Instant::now() + HANG_GUARD).await }
    });
    tokio::time::timeout(HANG_GUARD, held.started)
        .await
        .unwrap()
        .unwrap();

    let browser = async {
        let reply = decode(
            exchange(
                &f.planes,
                8,
                41,
                json!({"name":"browser_use","arguments":{"action":"status"}}),
            )
            .await,
        );
        let result = reply.get("structuredContent").unwrap_or(&reply);
        assert_eq!(result["outcome"], "ready", "{reply}");
    };
    let settings = async {
        let reply = choices(&f, MAIL_ADDRESS).await;
        assert!(reply.get("source_state").is_none());
        assert_eq!(reply["picks"], json!({"address":[ADDRESS]}));
    };
    let second = async {
        let error = worker
            .page(query, Instant::now() + Duration::from_millis(50))
            .await
            .err()
            .unwrap();
        assert_eq!(error, SourceError::Deadline);
        assert_eq!(error.reply()["reason"], "timeout");
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(browser, settings, second);
    })
    .await
    .unwrap();
    assert_eq!(source.questions(), [Question::Page]);
    assert!(!first.is_finished());
    held.release.send(()).unwrap();
    assert_eq!(first.await.unwrap().unwrap().looked_at(), 1);
    assert_eq!(
        worker.state(Instant::now() + HANG_GUARD).await.unwrap(),
        State::NotRunning
    );
    assert_eq!(source.questions(), [Question::Page, Question::State]);
}

#[tokio::test]
async fn saves_as_typed_and_publishes_changes_and_removal() {
    let Some(f) = fixture() else { return };
    f.planes
        .management
        .abilities
        .set_ability_fleet_identity(FleetIdentity::for_test(Fleet("Lin".into())));
    let offer = choices(&f, MAIL_ADDRESS).await;
    assert_eq!(offer["sections"], json!([section(json!([]))]));
    assert!(offer.get("picks").is_none());
    for address in [ADDRESS, CASE_CHANGED, "new.address@example.com"] {
        assert_eq!(
            confirmed(
                &f,
                params(&offer, AGENT, address),
                &format!("Turn on {TITLE} for Lin: {address}")
            )
            .await,
            json!({"result":{"state":"granted"}})
        );
        let fresh = choices(&f, MAIL_ADDRESS).await;
        assert_eq!(
            fresh["sections"],
            json!([section(json!([{"id":address, "label":address}]))])
        );
        assert_eq!(fresh["picks"], json!({"address":[address]}));
        let document: Value =
            serde_json::from_slice(&fs::read(f.journal().join(STORE_FILE)).unwrap()).unwrap();
        assert_eq!(document["format"], 3);
        assert_eq!(document["rows"].as_array().unwrap().len(), 1);
        assert_eq!(document["rows"][0]["reach"]["mail_address"], true);
        assert_eq!(document["rows"][0]["picks"]["mail_address"], address);
        assert_eq!(
            notices(&f),
            [json!({"agent_id":AGENT,"ability":MAIL_ADDRESS,"state":"granted"})]
        );
    }
    let history = f.planes.consent_drain.history.pending_for_test();
    let [on, given, removed] = history.as_slice() else {
        panic!("expected one new-address report and one two-sided replacement")
    };
    assert_eq!(on["pressed"], "ability_on");
    assert_eq!(given["pressed"], "ability_changed");
    assert_eq!(removed["pressed"], "ability_changed");
    assert_eq!(given["id"], removed["id"]);
    assert_eq!(given["given_at_ms"], removed["removed_at_ms"]);
    let rows = json!([{
        "id":MAIL_ADDRESS, "scope_label":"Mail to one address: 1 email address",
        "holder":{"kind":"agent","agent_id":AGENT}
    }]);
    assert!(history.iter().all(|half| half["rows"] == rows));
    let bytes =
        fs::read_to_string(f.home.path().join("removal-reports/save-presses.json")).unwrap();
    for address in [ADDRESS, CASE_CHANGED, "new.address@example.com"] {
        assert!(!bytes.contains(address));
        assert!(!history
            .iter()
            .any(|half| half.to_string().contains(address)));
    }
    assert_eq!(
        read_floors(&f.journal().join(FORMAT_FLOOR_FILE)).unwrap()["ability-grants"],
        3
    );
    let named = json!({"agent_id":AGENT, "ability":MAIL_ADDRESS});
    assert_eq!(
        call(&f.planes, GET, named.clone()).await,
        json!({"result":{"state":"granted"}})
    );
    let listed = call(&f.planes, LIST, json!({"agent_id":AGENT})).await;
    let mail = listed["result"]["abilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["ability"] == MAIL_ADDRESS)
        .unwrap();
    assert_eq!(mail["state"], "granted");
    assert_eq!(
        call(&f.planes, REVOKE, named).await,
        json!({"result":{"state":"none"}})
    );
    assert_eq!(choices(&f, MAIL_ADDRESS).await, offer);
    assert_eq!(
        notices(&f),
        [json!({"agent_id":AGENT,"ability":MAIL_ADDRESS,"state":"none"})]
    );
    assert_eq!(f.source_calls.load(Ordering::Relaxed), 0);
    let journal = f.planes.activity_lines_for_test();
    assert!(!journal.contains("example.com") && !journal.contains("Example.com"));
    assert!(!journal.contains("Lin"));
}

#[tokio::test]
async fn bad_picks_are_refused_without_echo_or_confirmation() {
    let Some(f) = fixture() else { return };
    let offer = choices(&f, MAIL_ADDRESS).await;
    let mut expected = json!({"outcome":"invalid_request", "detail":{"field":"picks", "reason":"address_invalid"},
        "message":"Enter one email address, such as billing@example.com."});
    for picks in [
        json!({}),
        json!({"address": []}),
        json!({"address": [42]}),
        json!({"address": [ADDRESS, CASE_CHANGED]}),
        json!({"address": [format!(" {ADDRESS}")]}),
        json!({"address": [format!("{}@example.com", "x".repeat(89))]}),
        json!({"address": ["name <one@example.com>"]}),
        json!({"address": ["one@two@example.com"]}),
        json!({"address": ["thé@example.com"]}),
        json!({"secret@example.com": "not an array"}),
    ] {
        assert_eq!(
            call(&f.planes, GRANT, grant_params(&offer, picks)).await,
            expected
        );
    }
    expected["detail"]["ability"] = json!(MAIL_ADDRESS);
    expected["detail"]["abilities"] = json!([MAIL_ADDRESS]);
    let bad = item(params(&offer, AGENT, "name <one@example.com>"));
    assert_eq!(
        call(&f.planes, GRANT, json!({"agent_id":AGENT,"items":[bad]})).await,
        expected
    );
    let valid = item(params(&offer, AGENT, ADDRESS));
    assert_eq!(
        call(
            &f.planes,
            GRANT,
            json!({"agent_id":AGENT,"items":[valid, valid]})
        )
        .await,
        invalid("/items/1/ability", "invalid_value")
    );
    assert_no_effect(&f, MAIL_ADDRESS);
    assert!(audit(&f).await.is_empty());
}

#[tokio::test]
async fn full_address_fits_with_a_long_name_and_a_batch_too_long_for_it_is_counted() {
    let Some(f) = fixture() else { return };
    let address = format!("{}@example.com", "x".repeat(88));
    assert_eq!(address.len(), 100);
    let mail = choices(&f, MAIL_ADDRESS).await;
    let calendar = choices(&f, ABILITY).await;
    let alpha = item(grant_params(&calendar, first_pick(&calendar)));
    let beta = item(params(&mail, AGENT, &address));
    f.planes
        .management
        .abilities
        .set_ability_fleet_identity(FleetIdentity::for_test(Fleet("L".repeat(130))));
    assert_eq!(
        confirmed(
            &f,
            params(&mail, AGENT, &address),
            &format!("Turn on {TITLE} for this Fonso: {address}")
        )
        .await,
        json!({"result":{"state":"granted"}})
    );
    let saved = confirmed(
        &f,
        json!({"agent_id":AGENT,"items":[alpha, beta]}),
        &format!("Turn on 2 abilities for {}", "L".repeat(130)),
    )
    .await;
    assert_eq!(
        saved["result"]["items"].as_array().map(Vec::len),
        Some(2),
        "{saved}"
    );
    assert_eq!(
        choices(&f, MAIL_ADDRESS).await["picks"],
        json!({"address":[address]})
    );
}

#[tokio::test]
async fn only_one_confirmed_save_owns_an_address_and_revoke_frees_it() {
    for batch_loses in [false, true] {
        let Some(mut f) = fixture() else { return };
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new([tokio::sync::Notify::new(), tokio::sync::Notify::new()]);
        Arc::get_mut(&mut f.planes.management)
            .unwrap()
            .abilities
            .ability_access_fixture
            .before_grant_commit = Some(Arc::new({
            let entered = entered.clone();
            let release = release.clone();
            let commits = AtomicUsize::new(0);
            move || {
                let entered = entered.clone();
                let release = release.clone();
                let index = commits.fetch_add(1, Ordering::Relaxed);
                Box::pin(async move {
                    if let Some(release) = release.get(index) {
                        entered.notify_one();
                        release.notified().await;
                    }
                })
            }
        }));
        let mail = choices(&f, MAIL_ADDRESS).await;
        let calendar = choices(&f, ABILITY).await;
        let calendar_title = calendar["title"].as_str().unwrap();
        let single = |agent, address| params(&mail, agent, address);
        let batch = |agent, address| {
            json!({"agent_id":agent,"items":[
                item(grant_params(&calendar, first_pick(&calendar))), item(single(agent, address))
            ]})
        };
        let single_summary = |address| format!("Turn on {TITLE} for this Fonso: {address}");
        let batch_summary =
            |address| format!("Turn on {calendar_title} and {TITLE}: {address} for this Fonso");

        let (writer, mut outgoing) = mpsc::channel(8);
        let (winner, first_summary, loser, second_summary) = if batch_loses {
            (
                single(OTHER, ADDRESS),
                single_summary(ADDRESS),
                batch(AGENT, CASE_CHANGED),
                batch_summary(CASE_CHANGED),
            )
        } else {
            (
                batch(OTHER, ADDRESS),
                batch_summary(ADDRESS),
                single(AGENT, CASE_CHANGED),
                single_summary(CASE_CHANGED),
            )
        };
        start(&f, &writer, 8, winner).await;
        let first = confirmation(&mut outgoing, &first_summary).await;
        start(&f, &writer, 9, loser).await;
        let second = confirmation(&mut outgoing, &second_summary).await;

        // Both reach the write with the address still free. Only the first
        // writer may claim it once the holds are released.
        allow(&f, first);
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        allow(&f, second);
        tokio::time::timeout(HANG_GUARD, entered.notified())
            .await
            .unwrap();
        release[0].notify_one();
        let saved = reply(&mut outgoing, 8).await;
        if batch_loses {
            assert_eq!(saved, json!({"result":{"state":"granted"}}));
        } else {
            assert_eq!(
                saved,
                json!({"result":{"items":[
                    {"ability":ABILITY,"state":"granted"}, {"ability":MAIL_ADDRESS,"state":"granted"}
                ]}})
            );
        }
        let changes = notices(&f);
        assert_eq!(changes.len(), if batch_loses { 1 } else { 2 });
        assert_eq!(
            changes.last().unwrap(),
            &json!({"agent_id":OTHER,"ability":MAIL_ADDRESS,"state":"granted"})
        );
        let single_taken = json!({"outcome":"address_taken", "detail":{"agent_id":OTHER}});
        let mut batch_taken = single_taken.clone();
        batch_taken["detail"]["ability"] = json!(MAIL_ADDRESS);
        batch_taken["detail"]["abilities"] = json!([MAIL_ADDRESS]);
        release[1].notify_one();
        assert_eq!(
            reply(&mut outgoing, 9).await,
            if batch_loses {
                &batch_taken
            } else {
                &single_taken
            }
            .clone()
        );
        assert_eq!(
            call(&f.planes, GRANT, single(AGENT, CASE_CHANGED)).await,
            single_taken
        );
        assert_eq!(
            call(&f.planes, GRANT, batch(AGENT, CASE_CHANGED)).await,
            batch_taken
        );
        assert_no_effect(&f, MAIL_ADDRESS);
        assert_no_effect(&f, ABILITY);
        assert_eq!(audit(&f).await.len(), 2);

        // The Fonso no longer has a profile. Its id in the refusal is enough
        // to withdraw the grant.
        let owner = single_taken["detail"]["agent_id"].as_str().unwrap();
        assert_eq!(
            call(
                &f.planes,
                REVOKE,
                json!({"agent_id":owner,"ability":MAIL_ADDRESS})
            )
            .await,
            json!({"result":{"state":"none"}})
        );
        assert_eq!(
            confirmed(
                &f,
                single(AGENT, CASE_CHANGED),
                &single_summary(CASE_CHANGED)
            )
            .await,
            json!({"result":{"state":"granted"}})
        );
    }
}

#[tokio::test]
async fn only_a_save_in_this_computers_app_makes_macos_ask_about_mail() {
    let Some(mut f) = fixture() else { return };
    let source = FakeMail::new(vec![]);
    source.set_state(State::NotAskedYet);
    let (permission, answer) = FakePermission::new(&source);
    let worker = MailWorker::start(source.clone())
        .unwrap()
        .asking_with(permission.clone());
    f.planes.mail_address = Some(Arc::new(worker));
    let offer = choices(&f, MAIL_ADDRESS).await;
    let summary = format!("Turn on {TITLE} for this Fonso: {ADDRESS}");
    let granted = json!({"result":{"state":"granted"}});

    for device in [PairedDevice::ProductionPhone, PairedDevice::App] {
        f.planes.routes.insert(19, 1, paired(device));
        let reply = confirmed(&f, params(&offer, AGENT, ADDRESS), &summary).await;
        assert_eq!(reply, granted, "{device:?}");
        let shown = choices(&f, MAIL_ADDRESS).await;
        assert_eq!(shown["source_state"]["reason"], "not_permitted");
    }
    f.planes.routes.insert(19, 1, desktop());
    choices(&f, MAIL_ADDRESS).await;
    // A refused save changes nothing, so there is nothing to ask for.
    let bad = params(&offer, AGENT, "no address");
    assert_eq!(
        call(&f.planes, GRANT, bad).await["outcome"],
        "invalid_request"
    );

    // The question stays open until the test answers it, so this reply can't
    // have waited for it.
    let reply = confirmed(&f, params(&offer, AGENT, ADDRESS), &summary).await;
    assert_eq!(reply, granted);
    permission.wait_for_question(1).await;
    assert_eq!(permission.counts(), (1, 1), "no earlier step looked");
    let calendar = choices(&f, ABILITY).await;
    let title = calendar["title"].as_str().unwrap();
    let batch = json!({"agent_id":AGENT,"items":[
        item(grant_params(&calendar, first_pick(&calendar))),
        item(params(&offer, AGENT, ADDRESS)),
    ]});
    let summary = format!("Turn on {title} and {TITLE}: {ADDRESS} for this Fonso");
    confirmed(&f, batch.clone(), &summary).await;
    let shown = choices(&f, MAIL_ADDRESS).await;
    assert_eq!(shown["source_state"]["reason"], "not_permitted");
    assert_eq!(permission.counts(), (1, 1), "one question at a time");

    // The person closed it without an answer. A batch asks as well.
    answer.send(State::NotAskedYet).unwrap();
    let worker = f.planes.mail_address.as_ref().unwrap();
    worker.wait_for_no_question().await;
    let reply = confirmed(&f, batch, &summary).await;
    assert_eq!(reply["result"]["items"][1]["state"], "granted");
    permission.wait_for_question(2).await;
    answer.send(State::Ready).unwrap();
    worker.wait_for_no_question().await;
    let shown = choices(&f, MAIL_ADDRESS).await;
    assert!(shown.get("source_state").is_none());
}
