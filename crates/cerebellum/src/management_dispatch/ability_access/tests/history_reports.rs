use super::{grant, grant_items, paired_devices, *};
use crate::cingulate_client::{
    desk::ConsentDesk, features::CingulateFeatures, wire::PERMISSIONS_REPORT_REMOVED, Reply,
    ScriptedCingulate,
};
use crate::test_support::HANG_GUARD;

fn pending(f: &Fixture) -> Vec<Value> {
    f.planes.consent_drain.history.pending_for_test()
}

fn choices_fixture() -> Fixture {
    Fixture::on(
        Platform::Linux,
        [
            ("kept", "Family"),
            ("work", "Work"),
            ("home", "Home"),
            ("added", "New"),
        ]
        .into_iter()
        .map(|(id, label)| ScopeChoice {
            id: id.into(),
            label: label.into(),
            account: None,
            kind: None,
            detail: None,
        })
        .collect(),
    )
}

async fn choose(f: &Fixture, ability: &str, names: &[&str]) -> Value {
    let response = call(
        &f.planes,
        CHOICES,
        json!({"agent_id":AGENT,"ability":ability}),
    )
    .await;
    let section = &response["result"]["sections"][0];
    let options = section["options"].as_array().unwrap();
    let ids: Vec<_> = names
        .iter()
        .map(|name| {
            &options
                .iter()
                .find(|option| option["label"] == *name)
                .unwrap()["id"]
        })
        .collect();
    json!({
        "ability": ability,
        "reach_digest": response["result"]["reach_digest"],
        "picks": {section["key"].as_str().unwrap(): ids},
    })
}

async fn grant(f: &Fixture, corr: u64, mut params: Value) -> Value {
    params["agent_id"] = json!(AGENT);
    let (writer, mut outgoing) = mpsc::channel(8);
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        1,
        corr,
        serde_json::to_vec(&json!({"method": GRANT, "params": params})).unwrap(),
    )
    .unwrap();
    crate::handle_frame(frame, &writer, &f.planes)
        .await
        .unwrap();
    let check = grant::recv(&mut outgoing).await;
    assert_eq!(check.header.ty, FrameType::Request);
    assert_eq!(
        serde_json::from_slice::<Value>(&check.body).unwrap()["op"],
        "operator.confirm"
    );
    grant::allow(f, check.header.corr);
    without_causes(grant::whole_reply(&mut outgoing, corr).await)
}

fn labels(f: &Fixture) -> Vec<String> {
    pending(f)
        .iter()
        .map(|report| report["rows"][0]["scope_label"].as_str().unwrap().into())
        .collect()
}

#[tokio::test]
async fn switching_off_reports_the_title_once_and_never_claims_an_earlier_check() {
    let f = choices_fixture();
    let picked = choose(&f, ABILITY, &["Work"]).await;
    assert_eq!(grant(&f, 20, picked).await["result"]["state"], "granted");
    assert!(pending(&f).is_empty());
    let reads = f.source_calls.load(Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            call(&f.planes, REVOKE, params(REVOKE)).await["result"]["state"],
            "none"
        );
    }
    let reports = pending(&f);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0]["pressed"], "ability_off");
    assert_eq!(reports[0]["scope"], "this_computer");
    assert_eq!(
        reports[0]["rows"],
        json!([{"id":ABILITY,"scope_label":"Calendar","holder":{"kind":"agent","agent_id":AGENT}}])
    );
    assert_eq!(reports[0]["by"], json!({"place":"this_computer"}));
    assert_eq!(f.source_calls.load(Ordering::SeqCst), reads);
}

#[tokio::test]
async fn fewer_calendar_picks_name_only_removed_picks_including_a_count_for_missing_options() {
    for (before, picked, expected) in [
        (
            &["kept", "work", "home"][..],
            &["Family"][..],
            "Calendar: Work and Home",
        ),
        (
            &["kept", "work", "lost"][..],
            &["Family"][..],
            "Calendar: Work and 1 more",
        ),
        (
            &["kept", "lost", "also-lost"][..],
            &["Family"][..],
            "Calendar: 2 calendars",
        ),
        (
            &["kept", "work"][..],
            &["Family", "New"][..],
            "Calendar: Work",
        ),
    ] {
        let f = choices_fixture();
        f.seed(true, before);
        let picked = choose(&f, ABILITY, picked).await;
        assert_eq!(grant(&f, 20, picked).await["result"]["state"], "granted");
        assert_eq!(labels(&f), [expected]);
        let report = &pending(&f)[0];
        assert_eq!(report["pressed"], "ability_reduced");
        assert_eq!(
            report["by"],
            json!({"place":"this_computer","verified":true})
        );
    }
}

#[tokio::test]
async fn retaining_all_picks_and_adding_one_saves_no_report() {
    let f = choices_fixture();
    f.seed(true, &["kept"]);
    let picks = choose(&f, ABILITY, &["Family", "Work"]).await;
    assert_eq!(grant(&f, 20, picks).await["result"]["state"], "granted");
    assert!(pending(&f).is_empty());
}

#[tokio::test]
async fn dropping_the_right_to_act_is_reported_with_unchanged_picks() {
    let f = choices_fixture();
    f.seed(true, &["kept"]);
    let mut before = f.saved_row(ABILITY);
    before["acts_allowed"] = json!(true);
    let format = serde_json::from_slice::<Value>(&fs::read(f.journal().join(STORE_FILE)).unwrap())
        .unwrap()["format"]
        .clone();
    f.set_bytes(&serde_json::to_vec(&json!({"format":format,"rows":[before]})).unwrap());
    let picks = choose(&f, ABILITY, &["Family"]).await;
    assert_eq!(grant(&f, 20, picks).await["result"]["state"], "granted");
    assert_eq!(labels(&f), ["Calendar: Press, fill and type"]);
}

#[tokio::test]
async fn a_batch_sends_one_report_for_each_narrowed_ability_in_request_order() {
    let f = choices_fixture();
    let reminders = grant_items::REMINDERS;
    let first = choose(&f, ABILITY, &["Family", "Work"]).await;
    let second = choose(&f, reminders, &["Family", "Home"]).await;
    assert_eq!(
        grant(&f, 20, json!({"items":[first, second]})).await["result"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert!(pending(&f).is_empty());
    let first = choose(&f, ABILITY, &["Family"]).await;
    let second = choose(&f, reminders, &["Family"]).await;
    assert_eq!(
        grant(&f, 21, json!({"items":[second, first]})).await["result"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(labels(&f), ["Reminders: Home", "Calendar: Work"]);
    assert!(pending(&f)
        .iter()
        .all(|report| report["by"]["verified"] == true));
}

#[tokio::test]
async fn package_and_deleted_fonso_cleanup_do_not_report_a_press() {
    let home = crate::ability_catalog::service_fixture::Home::new();
    let f = Fixture::after_uninstall(&home).await;
    assert_eq!(
        call(
            &f.planes,
            REVOKE,
            json!({"agent_id":AGENT,"ability":UNKNOWN})
        )
        .await["result"]["state"],
        "none"
    );
    assert!(f.store().snapshot(AGENT, UNKNOWN).unwrap().row.is_none());
    assert!(pending(&f).is_empty());
    f.seed(true, &["live"]);
    assert_eq!(f.store().remove_agent(AGENT, || ()).unwrap().0.len(), 1);
    assert!(pending(&f).is_empty());
}

#[tokio::test]
async fn a_paired_press_names_its_admitted_device_but_does_not_claim_verification() {
    let f = paired_devices::unbound();
    assert_eq!(
        paired_devices::bind_device(&f, PHONE_HARNESS, paired_devices::production())
            .await
            .0,
        FrameType::Response
    );
    f.seed(true, &["live"]);
    assert_eq!(
        call(&f.planes, REVOKE, params(REVOKE)).await["result"]["state"],
        "none"
    );
    assert_eq!(
        pending(&f)[0]["by"],
        json!({"place":"phone","device":"0123456789abcdef0123456789abcdef"})
    );
}

#[tokio::test]
async fn a_refused_device_bind_leaves_no_route_to_attribute_or_report() {
    let f = paired_devices::unbound();
    assert_eq!(
        paired_devices::bind_device(&f, "fed-phone:invalid", paired_devices::production())
            .await
            .0,
        FrameType::Error
    );
    assert!(f.planes.routes.get(19, 1).is_none());
    assert!(pending(&f).is_empty());
}

#[tokio::test]
async fn the_revoke_reply_does_not_wait_for_approvals_to_answer() {
    let mut f = Fixture::new();
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        history_removals: Some(true),
        ..Default::default()
    }));
    let (called, started) = tokio::sync::oneshot::channel();
    let (answer, reply) = tokio::sync::oneshot::channel();
    peer.then(
        PERMISSIONS_REPORT_REMOVED,
        Reply::Controlled { called, reply },
    );
    f.planes.consent = Arc::new(ConsentDesk::new(Arc::new(peer.clone())));
    f.seed(true, &["live"]);
    let worker = tokio::spawn(crate::consent_drain::own_cards::keep_reading(
        f.planes.clone(),
    ));
    let result = tokio::time::timeout(HANG_GUARD, async {
        let (response, started) = tokio::join!(call(&f.planes, REVOKE, params(REVOKE)), started);
        started.unwrap();
        response
    })
    .await
    .unwrap();
    assert_eq!(result["result"]["state"], "none");
    assert_eq!(peer.calls()[0].1["rows"][0]["scope_label"], "Calendar");
    answer.send(json!({"recorded":true})).unwrap();
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn a_bad_queue_file_does_not_stop_a_settings_removal() {
    let mut f = Fixture::new();
    let dir = f.home.path().join("removal-reports");
    let path = dir.join("removal-reports.json");
    fs::create_dir(&dir).unwrap();
    fs::write(&path, "not JSON").unwrap();
    let (_, findings) = f.planes.health.report_with_sentences();
    Arc::get_mut(&mut f.planes.consent_drain).unwrap().history =
        crate::removal_reports::Reports::at(f.home.path());
    f.seed(true, &["live"]);
    assert_eq!(
        call(&f.planes, REVOKE, params(REVOKE)).await["result"]["state"],
        "none"
    );
    assert_eq!(labels(&f), ["Calendar"]);
    assert_eq!(f.planes.health.report_with_sentences().1, findings);
    assert!(fs::read_dir(dir).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_str()
            .unwrap()
            .starts_with("removal-reports.corrupt.")
    }));
}
