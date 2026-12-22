use super::*;
use crate::ability::MAIL_ADDRESS;
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};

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
            Fixture::on(Platform::MacOs, vec![calendar])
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
async fn saves_as_typed_and_publishes_changes_and_removal() {
    let Some(f) = fixture() else { return };
    f.planes
        .management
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
    let journal = f.planes.browser.journal_export_for_test().await;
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
async fn full_address_fits_with_a_long_name_but_counts_against_the_batch_limit() {
    let Some(f) = fixture() else { return };
    let address = format!("{}@example.com", "x".repeat(88));
    assert_eq!(address.len(), 100);
    let mail = choices(&f, MAIL_ADDRESS).await;
    let calendar = choices(&f, ABILITY).await;
    let alpha = item(grant_params(&calendar, first_pick(&calendar)));
    let beta = item(params(&mail, AGENT, &address));
    f.planes
        .management
        .set_ability_fleet_identity(FleetIdentity::for_test(Fleet("L".repeat(130))));
    assert_eq!(
        call(
            &f.planes,
            GRANT,
            json!({"agent_id":AGENT,"items":[alpha, beta]})
        )
        .await,
        json!({"outcome":"invalid_request", "detail":{"field":"/items", "reason":"invalid_value", "max":1}})
    );
    assert_no_effect(&f, MAIL_ADDRESS);
    assert_no_effect(&f, ABILITY);
    assert!(audit(&f).await.is_empty());
    assert_eq!(
        confirmed(
            &f,
            params(&mail, AGENT, &address),
            &format!("Turn on {TITLE} for this Fonso: {address}")
        )
        .await,
        json!({"result":{"state":"granted"}})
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
