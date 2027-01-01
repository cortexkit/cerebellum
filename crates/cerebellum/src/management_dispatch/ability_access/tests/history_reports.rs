use super::{grant, grant_items, paired_devices, *};
use crate::cingulate_client::{
    desk::ConsentDesk,
    features::CingulateFeatures,
    wire::{self, PERMISSIONS_REPORT_GIVEN, PERMISSIONS_REPORT_REMOVED},
    Reply, ScriptedCingulate,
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
    choose_options(f, ability, names, |option, name| option["label"] == name).await
}

async fn choose_options(
    f: &Fixture,
    ability: &str,
    keys: &[&str],
    matches: impl Fn(&Value, &str) -> bool,
) -> Value {
    let response = call(
        &f.planes,
        CHOICES,
        json!({"agent_id":AGENT,"ability":ability}),
    )
    .await;
    let section = &response["result"]["sections"][0];
    let options = section["options"].as_array().unwrap();
    let ids: Vec<_> = keys
        .iter()
        .map(|key| &options.iter().find(|option| matches(option, key)).unwrap()["id"])
        .collect();
    json!({
        "ability": ability,
        "reach_digest": response["result"]["reach_digest"],
        "picks": {section["key"].as_str().unwrap(): ids},
    })
}

pub(super) async fn grant(f: &Fixture, corr: u64, mut params: Value) -> Value {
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

async fn withdraw(f: &Fixture, mut params: Value) -> Value {
    params["agent_id"] = json!(AGENT);
    super::organizer_saves::unasked(f, &params).await
}

fn labels(f: &Fixture) -> Vec<String> {
    pending(f)
        .iter()
        .flat_map(|report| report["rows"].as_array().unwrap())
        .map(|row| row["scope_label"].as_str().unwrap().into())
        .collect()
}

fn queue_bytes(f: &Fixture) -> String {
    fs::read_to_string(f.home.path().join("removal-reports/save-presses.json")).unwrap()
}

/// A save says that the person was checked only if it asked for that.
fn by_person(asked: bool) -> Value {
    if asked {
        json!({"place":"this_computer","verified":true})
    } else {
        json!({"place":"this_computer"})
    }
}

fn expected_row(ability: &str, label: &str) -> Value {
    let mut row =
        json!({"id":ability,"scope_label":label,"holder":{"kind":"agent","agent_id":AGENT}});
    let (title, noun, count) = match label {
        "Calendar: 1 calendar" => ("Calendar", "noun_calendar", 1),
        "Calendar: 2 calendars" => ("Calendar", "noun_calendar", 2),
        "Reminders: 1 reminder list" => ("Reminders", "noun_reminder_list", 1),
        "Reminders: 2 reminder lists" => ("Reminders", "noun_reminder_list", 2),
        "Messages: 1 chat" => ("Messages", "noun_chat", 1),
        "Messages: 3 chats" => ("Messages", "noun_chat", 3),
        "Messages: All chats" | "Calendar" => {
            let (code, title) = if label == "Calendar" {
                ("the_ability", "Calendar")
            } else {
                ("ability_all_chats", "Messages")
            };
            row["words"] = json!({"scope_label":{"code":code,"values":{"ability":{"id":ability,"name":title}}}});
            return row;
        }
        _ => return row,
    };
    row["words"] = json!({"scope_label":{"code":"ability_with_count","values":{
        "ability":{"id":ability,"name":title},"count":count,"noun":noun,
    }}});
    row
}

/// A report on a save. The ones that only take something away asked nobody.
fn expected(report: &Value, pressed: &str, timestamp: &str, rows: &[(&str, &str)]) -> Value {
    json!({
        "by": by_person(pressed != "ability_reduced"),
        "id": report["id"].as_str().unwrap(),
        "pressed": pressed,
        timestamp: report[timestamp].as_u64().unwrap(),
        "rows": rows.iter().map(|(ability, label)| expected_row(ability, label)).collect::<Vec<_>>(),
        "scope":"this_computer",
    })
}

async fn assert_calls(f: &Fixture, expected: &[(&'static str, Value)]) {
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        history_given: Some(true),
        history_removals: Some(true),
        ..Default::default()
    }));
    let ((last, _), earlier) = expected.split_last().unwrap();
    for (method, _) in earlier {
        peer.then(method, Reply::Result(json!({"recorded":true})));
    }
    let (called, started) = tokio::sync::oneshot::channel();
    let (_answer, reply) = tokio::sync::oneshot::channel();
    peer.then(last, Reply::Controlled { called, reply });
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let history = &f.planes.consent_drain.history;
    tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            () = history.keep_sending(&desk) => unreachable!(),
            started = started => started.unwrap(),
        }
    })
    .await
    .unwrap();
    assert_eq!(
        peer.calls(),
        expected
            .iter()
            .map(|(method, params)| ((*method).into(), params.clone()))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn unchanged_reordered_picks_create_no_press_file() {
    let f = choices_fixture();
    f.seed(true, &["kept", "work"]);
    let picks = choose(&f, ABILITY, &["Work", "Family"]).await;
    assert_eq!(withdraw(&f, picks).await["result"]["state"], "granted");
    assert!(pending(&f).is_empty());
    assert!(!f
        .home
        .path()
        .join("removal-reports/save-presses.json")
        .exists());
}

#[tokio::test]
async fn a_same_count_swap_reports_both_count_only_halves_with_one_id() {
    let f = choices_fixture();
    f.seed(true, &["work"]);
    let picks = choose(&f, ABILITY, &["New"]).await;
    let reply = grant(&f, 20, picks.clone()).await;
    assert_eq!(reply, json!({"result":{"state":"granted"}}));
    let reports = pending(&f);
    let [given, removed] = reports.as_slice() else {
        panic!("expected both swap halves")
    };
    let rows = [(ABILITY, "Calendar: 1 calendar")];
    assert_eq!(
        *given,
        expected(given, "ability_changed", "given_at_ms", &rows)
    );
    assert_eq!(
        *removed,
        expected(removed, "ability_changed", "removed_at_ms", &rows)
    );
    assert_eq!(given["id"], removed["id"]);
    assert_eq!(given["given_at_ms"], removed["removed_at_ms"]);
    let bytes = queue_bytes(&f);
    assert_eq!(
        serde_json::from_str::<Value>(&bytes).unwrap()["presses"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for forbidden in [
        "Work",
        "New",
        "work",
        "\"added\"",
        picks["picks"]["calendar"][0].as_str().unwrap(),
    ] {
        assert!(
            !bytes.contains(forbidden),
            "choice data in history: {bytes}"
        );
        assert!(!reports
            .iter()
            .any(|params| params.to_string().contains(forbidden)));
    }
    assert_calls(
        &f,
        &[
            (PERMISSIONS_REPORT_GIVEN, given.clone()),
            (PERMISSIONS_REPORT_REMOVED, removed.clone()),
        ],
    )
    .await;
    assert!(!queue_bytes(&f).contains("Work"));
}

#[tokio::test]
async fn a_batch_with_a_given_half_counts_even_other_abilities_pure_reductions() {
    let f = choices_fixture();
    f.seed(true, &["kept", "work"]);
    let first = choose(&f, ABILITY, &["Family"]).await;
    let reminders = grant_items::REMINDERS;
    let second = choose(&f, reminders, &["New"]).await;
    let reply = grant(&f, 20, json!({"items":[first, second]})).await;
    assert_eq!(reply["result"]["items"].as_array().unwrap().len(), 2);
    let reports = pending(&f);
    let [given, removed] = reports.as_slice() else {
        panic!("expected both combined halves")
    };
    assert_eq!(
        *given,
        expected(
            given,
            "ability_changed",
            "given_at_ms",
            &[(reminders, "Reminders: 1 reminder list")]
        )
    );
    assert_eq!(
        *removed,
        expected(
            removed,
            "ability_changed",
            "removed_at_ms",
            &[(ABILITY, "Calendar: 1 calendar")]
        )
    );
    assert_eq!(given["id"], removed["id"]);
    assert!(!queue_bytes(&f).contains("Work"));
    // The older Approvals drops the given half without restoring the old
    // removal label. Its removal request stays count-only.
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        history_removals: Some(true),
        history_given: Some(false),
        ..Default::default()
    }));
    let (called, started) = tokio::sync::oneshot::channel();
    let (_answer, reply) = tokio::sync::oneshot::channel();
    peer.then(
        PERMISSIONS_REPORT_REMOVED,
        Reply::Controlled { called, reply },
    );
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            () = f.planes.consent_drain.history.keep_sending(&desk) => unreachable!(),
            started = started => started.unwrap(),
        }
    })
    .await
    .unwrap();
    assert_eq!(
        peer.calls(),
        [(PERMISSIONS_REPORT_REMOVED.into(), removed.clone())]
    );
    assert_eq!(pending(&f), std::slice::from_ref(removed));
    assert!(!queue_bytes(&f).contains("Work"));
}

#[tokio::test]
async fn messages_reductions_send_chat_counts_or_all_chats_without_contact_data() {
    const MESSAGES: &str = "@cortexkit/ability-messages";
    const KEPT: &str = "+12025550110";
    const FIRST: &str = "+12025550111";
    const SECOND: &str = "other-chat@example.invalid";
    const THIRD: &str = "+12025550112";
    const ALL: &str = "All chats";
    const NAME: &str = "Synthetic Chat Contact";

    for (before, label) in [
        (&[KEPT, FIRST][..], "Messages: 1 chat"),
        (&[KEPT, THIRD][..], "Messages: 1 chat"),
        (&[KEPT, FIRST, SECOND, THIRD][..], "Messages: 3 chats"),
        (&[ALL][..], "Messages: All chats"),
    ] {
        let choices = [
            (KEPT, "Kept chat"),
            (FIRST, NAME),
            (SECOND, NAME),
            (THIRD, ALL),
        ]
        .into_iter()
        .map(|(address, name)| ScopeChoice {
            id: format!("h:{address}"),
            label: name.into(),
            account: None,
            kind: None,
            detail: Some(address.into()),
        })
        .chain(std::iter::once(ScopeChoice {
            id: "all".into(),
            label: ALL.into(),
            account: None,
            kind: None,
            detail: None,
        }))
        .collect();
        let f = Fixture::on(Platform::MacOs, choices);
        let by_address = |option: &Value, key: &str| {
            if key == ALL {
                option["label"] == ALL && option["detail"].is_null()
            } else {
                option["detail"] == key
            }
        };
        let picks = choose_options(&f, MESSAGES, before, by_address).await;
        assert_eq!(grant(&f, 20, picks).await["result"]["state"], "granted");
        let initial = if before == [ALL] {
            "Messages: All chats".into()
        } else {
            format!("Messages: {} chats", before.len())
        };
        assert_eq!(labels(&f), [initial]);
        let picks = choose_options(&f, MESSAGES, &[KEPT], by_address).await;
        assert_eq!(withdraw(&f, picks).await["result"]["state"], "granted");
        let bytes = queue_bytes(&f);
        let body = sent_reduction(&f, MESSAGES, label, false).await;
        for secret in [NAME, KEPT, FIRST, SECOND, THIRD] {
            assert!(!body.contains(secret), "contact data in history: {body}");
            assert!(
                !bytes.contains(secret),
                "contact data in history file: {bytes}"
            );
        }
    }
}

#[tokio::test]
async fn moving_from_one_chat_to_all_chats_is_only_a_widening() {
    let ability = "@cortexkit/ability-messages";
    let address = "ava@example.invalid";
    let f = Fixture::on(
        Platform::MacOs,
        vec![
            ScopeChoice {
                id: "all".into(),
                label: "All chats".into(),
                account: None,
                kind: None,
                detail: None,
            },
            ScopeChoice {
                id: format!("h:{address}"),
                label: "Ava Synthetic".into(),
                account: None,
                kind: None,
                detail: Some(address.into()),
            },
        ],
    );
    let one = choose_options(&f, ability, &[address], |option, detail| {
        option["detail"] == detail
    })
    .await;
    assert_eq!(grant(&f, 19, one).await["result"]["state"], "granted");
    let picks = choose_options(&f, ability, &["All chats"], |option, label| {
        option["label"] == label
    })
    .await;
    assert_eq!(grant(&f, 20, picks).await["result"]["state"], "granted");
    let reports = pending(&f);
    let [on, given] = reports.as_slice() else {
        panic!("expected an initial grant and one widening, got {reports:?}")
    };
    assert_eq!(
        *on,
        expected(
            on,
            "ability_on",
            "given_at_ms",
            &[(ability, "Messages: 1 chat")]
        )
    );
    assert_eq!(
        *given,
        expected(
            given,
            "ability_widened",
            "given_at_ms",
            &[(ability, "Messages: All chats")]
        )
    );
    let bytes = queue_bytes(&f);
    assert!(!bytes.contains(address));
    assert!(!bytes.contains("Ava Synthetic"));
}

async fn sent_reduction(f: &Fixture, ability: &str, label: &str, asked: bool) -> String {
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        history_removals: Some(true),
        history_given: Some(false),
        ..Default::default()
    }));
    let (called, started) = tokio::sync::oneshot::channel();
    let (answer, reply) = tokio::sync::oneshot::channel();
    peer.then(
        PERMISSIONS_REPORT_REMOVED,
        Reply::Controlled { called, reply },
    );
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let history = &f.planes.consent_drain.history;
    let calls = tokio::time::timeout(HANG_GUARD, async {
        tokio::select! {
            () = history.keep_sending(&desk) => unreachable!(),
            started = started => {
                started.unwrap();
                peer.calls()
            }
        }
    })
    .await
    .unwrap();
    drop(answer);
    let [(method, params)] = calls.as_slice() else {
        panic!("expected one removal report, got {calls:?}");
    };
    assert_eq!(method, PERMISSIONS_REPORT_REMOVED);
    assert_eq!(
        params,
        &json!({
            "by":by_person(asked),
            "id":params["id"].as_str().unwrap(),
            "pressed":"ability_reduced",
            "removed_at_ms":params["removed_at_ms"].as_u64().unwrap(),
            "rows":[expected_row(ability, label)],
            "scope":"this_computer",
        })
    );
    let body = String::from_utf8(wire::envelope(method, params.clone())).unwrap();
    assert!(
        body.contains(&format!("\"scope_label\":\"{label}\"")),
        "{body}"
    );
    body
}

#[tokio::test]
async fn switching_off_reports_the_title_once_and_never_claims_an_earlier_check() {
    let f = choices_fixture();
    let picked = choose(&f, ABILITY, &["Work"]).await;
    assert_eq!(grant(&f, 20, picked).await["result"]["state"], "granted");
    assert_eq!(labels(&f), ["Calendar: 1 calendar"]);
    let reads = f.source_calls.load(Ordering::SeqCst);
    for _ in 0..2 {
        assert_eq!(
            call(&f.planes, REVOKE, params(REVOKE)).await["result"]["state"],
            "none"
        );
    }
    let reports = pending(&f);
    let [off, on] = reports.as_slice() else {
        panic!("expected one off and one on report")
    };
    assert_eq!(on["pressed"], "ability_on");
    assert_eq!(off["pressed"], "ability_off");
    assert_eq!(off["scope"], "this_computer");
    assert_eq!(off["rows"], json!([expected_row(ABILITY, "Calendar")]));
    assert_eq!(off["by"], json!({"place":"this_computer"}));
    assert_eq!(f.source_calls.load(Ordering::SeqCst), reads);
}

#[tokio::test]
async fn a_calendar_withdrawal_counts_removed_picks_even_without_their_names() {
    for before in [
        ["kept", "work", "home"],
        ["kept", "work", "lost"],
        ["kept", "lost", "also-lost"],
    ] {
        let f = choices_fixture();
        f.seed(true, &before);
        let picked = choose(&f, ABILITY, &["Family"]).await;
        assert_eq!(withdraw(&f, picked).await["result"]["state"], "granted");
        let expected = "Calendar: 2 calendars";
        assert_eq!(labels(&f), [expected]);
        let report = &pending(&f)[0];
        assert_eq!(report["pressed"], "ability_reduced");
        assert_eq!(report["by"], by_person(false));
        sent_reduction(&f, ABILITY, expected, false).await;
    }
}

#[tokio::test]
async fn a_confirmed_save_that_enables_changes_can_name_calendar_or_reminder_picks_it_removes() {
    for (ability, expected) in [
        (ABILITY, "Calendar: Work and 1 more"),
        (grant_items::REMINDERS, "Reminders: Work and 1 more"),
    ] {
        let f = super::organizer_saves::rig_on(
            choices_fixture(),
            Platform::Linux,
            &[(ability, &["kept", "work", "lost"], false)],
        );
        let mut picked = choose(&f, ability, &["Family"]).await;
        picked["changes"] = json!(true);
        let reply = grant(&f, 20, picked).await;
        assert_eq!(reply["result"]["changes"], true, "{reply}");
        assert_eq!(labels(&f), [expected]);
        sent_reduction(&f, ability, expected, true).await;
    }
}

#[tokio::test]
async fn retaining_all_picks_and_adding_one_reports_only_the_whole_given_scope() {
    let f = choices_fixture();
    f.seed(true, &["kept"]);
    let picks = choose(&f, ABILITY, &["Family", "Work"]).await;
    assert_eq!(grant(&f, 20, picks).await["result"]["state"], "granted");
    let reports = pending(&f);
    let [given] = reports.as_slice() else {
        panic!("expected one given report")
    };
    assert_eq!(
        *given,
        expected(
            given,
            "ability_widened",
            "given_at_ms",
            &[(ABILITY, "Calendar: 2 calendars")]
        )
    );
    assert_calls(&f, &[(PERMISSIONS_REPORT_GIVEN, given.clone())]).await;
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
    assert_eq!(withdraw(&f, picks).await["result"]["state"], "granted");
    assert_eq!(labels(&f), ["Calendar: Press, fill and type"]);
}

#[tokio::test]
async fn a_batch_groups_all_narrowed_abilities_in_one_removal_in_request_order() {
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
    assert_eq!(
        labels(&f),
        ["Calendar: 2 calendars", "Reminders: 2 reminder lists"]
    );
    let first = choose(&f, ABILITY, &["Family"]).await;
    let second = choose(&f, reminders, &["Family"]).await;
    assert_eq!(
        withdraw(&f, json!({"items":[second, first]})).await["result"]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let reports = pending(&f);
    let [given, removed] = reports.as_slice() else {
        panic!("expected one report per Save")
    };
    assert_eq!(
        *given,
        expected(
            given,
            "ability_changed",
            "given_at_ms",
            &[
                (ABILITY, "Calendar: 2 calendars"),
                (reminders, "Reminders: 2 reminder lists")
            ]
        )
    );
    assert_eq!(
        *removed,
        expected(
            removed,
            "ability_reduced",
            "removed_at_ms",
            &[
                (reminders, "Reminders: 1 reminder list"),
                (ABILITY, "Calendar: 1 calendar")
            ]
        )
    );
}

#[tokio::test]
async fn package_and_deleted_fonso_cleanup_do_not_report_a_press() {
    let home = crate::ability_tests::catalog::service_fixture::Home::new();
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
async fn a_save_replies_before_approvals_can_acknowledge_the_given_report() {
    let f = choices_fixture();
    let picks = choose(&f, ABILITY, &["Work"]).await;
    let reads = f.source_calls.load(Ordering::SeqCst);
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(CingulateFeatures {
        history_given: Some(true),
        history_removals: Some(false),
        ..Default::default()
    }));
    let (called, started) = tokio::sync::oneshot::channel();
    let (answer, reply) = tokio::sync::oneshot::channel();
    peer.then(
        PERMISSIONS_REPORT_GIVEN,
        Reply::Controlled { called, reply },
    );
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    let planes = f.planes.clone();
    let worker =
        tokio::spawn(async move { planes.consent_drain.history.keep_sending(&desk).await });
    let reply = tokio::time::timeout(HANG_GUARD, async {
        let (response, started) = tokio::join!(grant(&f, 20, picks), started);
        started.unwrap();
        response
    })
    .await
    .unwrap();
    assert_eq!(reply, json!({"result":{"state":"granted"}}));
    // Both the check and the recheck read status and choices once.
    assert_eq!(f.source_calls.load(Ordering::SeqCst), reads + 4);
    let calls = peer.calls();
    let [(method, given)] = calls.as_slice() else {
        panic!("expected one history call")
    };
    assert_eq!(method, PERMISSIONS_REPORT_GIVEN);
    assert_eq!(
        *given,
        expected(
            given,
            "ability_on",
            "given_at_ms",
            &[(ABILITY, "Calendar: 1 calendar")]
        )
    );
    answer.send(json!({"recorded":true})).unwrap();
    worker.abort();
    assert!(worker.await.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn a_save_succeeds_when_the_history_file_cannot_be_written() {
    let f = choices_fixture();
    fs::write(f.home.path().join("removal-reports"), "not a directory").unwrap();
    let picks = choose(&f, ABILITY, &["Work"]).await;
    assert_eq!(
        grant(&f, 20, picks).await,
        json!({"result":{"state":"granted"}})
    );
    assert!(f.store().snapshot(AGENT, ABILITY).unwrap().row.is_some());
    assert_eq!(labels(&f), ["Calendar: 1 calendar"]);
    assert!(!f
        .home
        .path()
        .join("removal-reports/save-presses.json")
        .exists());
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

/// Approvals and the apps show these labels as they are. `HISTORY_LABELS_OUTPUT=<file>`
/// writes the samples again.
#[tokio::test]
async fn removed_calendars_and_reminder_lists_match_the_recorded_reports() {
    let mut samples = Vec::new();
    for ability in [ABILITY, grant_items::REMINDERS] {
        for before in [&["kept", "work"][..], &["kept", "work", "home"]] {
            let f = super::organizer_saves::rig_on(
                choices_fixture(),
                Platform::Linux,
                &[(ability, before, false)],
            );
            let picked = choose(&f, ability, &["Family"]).await;
            assert_eq!(withdraw(&f, picked).await["result"]["state"], "granted");
            let mut reports = pending(&f);
            assert_eq!(reports.len(), 1);
            let mut report = reports.remove(0);
            assert!(report["id"].is_string() && report["removed_at_ms"].is_u64());
            report["id"] = json!("00000000000000000000000000000001");
            report["removed_at_ms"] = json!(1_798_700_000_000_u64);
            samples.push(json!({"method": PERMISSIONS_REPORT_REMOVED, "params": report}));
        }
    }
    let recorded = serde_json::to_string_pretty(&samples).unwrap() + "\n";
    if let Some(output) = std::env::var_os("HISTORY_LABELS_OUTPUT") {
        fs::write(output, recorded).unwrap();
        return;
    }
    assert_eq!(
        recorded,
        include_str!("../../../../tests/vectors/history-count-labels-v1/reports.json")
    );
}
