use super::*;
use crate::consent_card::{
    words::{Ability, HistoryNoun},
    Phrase,
};

const SAVE_FILE: &str = "removal-reports/save-presses.json";
const CALENDAR: &str = "@cortexkit/ability-calendar";

fn label(title: &str) -> ReportLabel {
    ReportLabel::with_phrase(
        format!("{title}: 2 calendars"),
        Some(Phrase::AbilityWithCount {
            ability: Ability::titled(CALENDAR, title),
            count: 2,
            noun: HistoryNoun::Calendar,
        }),
    )
}

fn reporter() -> By {
    By {
        place: Some(Place::ThisComputer),
        device: None,
        verified: false,
    }
}

fn save_rows(title: &str) -> SaveRows {
    let rows = vec![(CALENDAR.into(), label(title))];
    SaveRows {
        given: rows.clone(),
        removed: rows,
    }
}

// The v1 readers didn't know about words; only Row itself accepts extra fields.
#[derive(Deserialize)]
struct OldRow {
    id: String,
    scope_label: String,
    holder: Holder,
}

#[test]
fn words_survive_restart_and_both_v1_queues_still_deserialize_old_rows() {
    let home = ScratchDir::new("history-words-reload");
    let history = Reports::at(home.path());
    let single = Report::new(
        ("agent", CALENDAR),
        label("Calendar"),
        Pressed::AbilityReduced,
        reporter(),
        NOW,
    )
    .unwrap();
    history.store.append([single], NOW);
    let saved = SavePress::new(
        "agent",
        SavePressed::Changed,
        reporter(),
        NOW,
        save_rows("Calendar"),
    )
    .unwrap();
    history.presses.append(saved, NOW);
    drop(history);

    let legacy: Value = serde_json::from_slice(&fs::read(home.join(FILE)).unwrap()).unwrap();
    let batch: Value = serde_json::from_slice(&fs::read(home.join(SAVE_FILE)).unwrap()).unwrap();
    let words = json!({"scope_label": {"code":"ability_with_count", "values":{
        "ability":{"id":CALENDAR,"name":"Calendar"}, "count":2, "noun":"noun_calendar",
    }}});
    for (queue, path) in [
        (&legacy, "/reports/0/rows/0"),
        (&batch, "/presses/0/given/0"),
        (&batch, "/presses/0/removed/0"),
    ] {
        assert_eq!(queue["format"], 1);
        let value = queue.pointer(path).unwrap();
        assert_eq!(value["words"], words);
        let old: OldRow = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            (
                old.id.as_str(),
                old.scope_label.as_str(),
                old.holder.agent_id.as_str()
            ),
            (CALENDAR, "Calendar: 2 calendars", "agent")
        );
    }
    let reopened = Reports::at(home.path());
    let plain = reopened.store.pending(NOW)[0].params();
    let press = &reopened.presses.pending(NOW)[0];
    for report in [
        plain,
        press.params(Half::Given).unwrap(),
        press.params(Half::Removed).unwrap(),
    ] {
        assert_eq!(report["rows"][0]["words"], words);
    }
}

#[test]
fn broken_or_oversize_words_never_remove_a_report_or_leave_a_half_translated() {
    let home = ScratchDir::new("history-broken-words");
    let history = Reports::at(home.path());
    let one = Report::new(
        ("agent", CALENDAR),
        label("Calendar"),
        Pressed::AbilityReduced,
        reporter(),
        NOW,
    )
    .unwrap();
    history.store.append([one], NOW);
    let mut rows = save_rows("Calendar");
    rows.given.push((CALENDAR.into(), label("Calendar")));
    history.presses.append(
        SavePress::new("agent", SavePressed::Changed, reporter(), NOW, rows).unwrap(),
        NOW,
    );
    drop(history);
    let legacy_path = home.join(FILE);
    let batch_path = home.join(SAVE_FILE);
    let mut legacy: Value = serde_json::from_slice(&fs::read(&legacy_path).unwrap()).unwrap();
    let mut batch: Value = serde_json::from_slice(&fs::read(&batch_path).unwrap()).unwrap();
    let malformed = (0..160).fold(json!(true), |inner, _| json!([inner]));
    legacy["reports"][0]["rows"][0]["words"] = malformed;
    batch["presses"][0]["given"][1]["words"]["scope_label"]["values"]["ability"]["name"] =
        json!("x".repeat(2_000));
    fs::write(legacy_path, serde_json::to_vec(&legacy).unwrap()).unwrap();
    fs::write(batch_path, serde_json::to_vec(&batch).unwrap()).unwrap();

    let reopened = Reports::at(home.path());
    let legacy = reopened.store.pending(NOW)[0].params();
    assert_eq!(legacy["rows"][0]["scope_label"], "Calendar: 2 calendars");
    assert!(legacy["rows"][0].get("words").is_none());
    let queue = reopened.presses.pending(NOW);
    let given = queue[0].params(Half::Given).unwrap();
    let rows = given["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .all(|row| row["scope_label"] == "Calendar: 2 calendars" && row.get("words").is_none()));
    assert!(queue[0].params(Half::Removed).unwrap()["rows"][0]["words"].is_object());
}

#[tokio::test]
async fn refused_words_get_one_english_retry_even_if_its_reply_is_lost() {
    for (half, method, file, reason) in [
        (
            Half::Given,
            PERMISSIONS_REPORT_GIVEN,
            SAVE_FILE,
            json!({
                "code":"elicitation_invalid_request", "detail":{"reason":"words_incomplete"},
            }),
        ),
        (
            Half::Removed,
            PERMISSIONS_REPORT_REMOVED,
            FILE,
            json!({"code":"invalid_params"}),
        ),
    ] {
        let home = ScratchDir::new("history-words-refused");
        let history = Reports::at(home.path());
        let with_words = match half {
            Half::Given => {
                let mut rows = save_rows("Calendar");
                rows.removed.clear();
                let press =
                    SavePress::new("agent", SavePressed::On, reporter(), NOW, rows).unwrap();
                let sent = press.params(half).unwrap();
                history.presses.append(press, NOW);
                sent
            }
            Half::Removed => {
                let report = Report::new(
                    ("agent", CALENDAR),
                    label("Calendar"),
                    Pressed::AbilityReduced,
                    reporter(),
                    NOW,
                )
                .unwrap();
                let sent = report.params();
                history.store.append([report], NOW);
                sent
            }
        };
        let (peer, desk) = script(Some(true));
        peer.report_features(Some(CingulateFeatures {
            history_given: Some(true),
            history_removals: Some(true),
            ..Default::default()
        }));
        peer.then(
            method,
            Reply::ErrorBody(serde_json::to_vec(&reason).unwrap()),
        )
        .then(method, Reply::Transport)
        .then(method, Reply::Result(json!({"recorded":true})));

        let before = fs::read(home.join(file)).unwrap();
        history.send(&desk, NOW).await;
        assert_eq!(
            fs::read(home.join(file)).unwrap(),
            before,
            "don't persist the refusal"
        );
        history.send(&desk, NOW).await;
        history.send(&desk, NOW).await;
        let mut english = with_words.clone();
        assert!(super::super::words::strip_wire_words(&mut english));
        assert_eq!(
            peer.calls(),
            [
                (method.into(), with_words),
                (method.into(), english.clone()),
                (method.into(), english)
            ]
        );
    }
}

#[test]
fn a_full_save_queue_keeps_reports_before_their_words() {
    let home = ScratchDir::new("history-words-queue-limit");
    let history = Reports::at(home.path());
    let row = (CALENDAR.to_owned(), label(&"a".repeat(174)));
    let rows = vec![row; 64];
    for i in 0..24 {
        let press = SavePress::new(
            "agent",
            SavePressed::Changed,
            reporter(),
            NOW + i,
            SaveRows {
                given: rows.clone(),
                removed: rows.clone(),
            },
        )
        .unwrap();
        history.presses.append(press, NOW + i);
    }
    let stored = fs::read(home.join(SAVE_FILE)).unwrap();
    assert!(stored.len() <= store::MAX_FILE_BYTES as usize);
    let reopened = Reports::at(home.path()).presses.pending(NOW + 24);
    assert_eq!(
        reopened.len(),
        24,
        "words must not displace English reports"
    );
    assert!(reopened.front().unwrap().params(Half::Given).unwrap()["rows"][0]["words"].is_object());
    assert!(
        reopened.back().unwrap().params(Half::Given).unwrap()["rows"][0]
            .get("words")
            .is_none()
    );
}
