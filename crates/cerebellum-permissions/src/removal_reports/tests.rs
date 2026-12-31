use cortexkit_test_support::ScratchDir;
use serde_json::json;
use std::{fs, sync::Arc};

use super::*;
use crate::cingulate_client::{features::CingulateFeatures, Reply, ScriptedCingulate};

mod saves;
mod words;

const NOW: u64 = 1798355500000;
const AGE: u64 = 30 * 24 * 60 * 60 * 1000;
const FILE: &str = "removal-reports/removal-reports.json";

fn script(offers: Option<bool>) -> (Arc<ScriptedCingulate>, ConsentDesk) {
    let peer = ScriptedCingulate::new();
    peer.report_features(offers.map(|offered| CingulateFeatures {
        history_removals: Some(offered),
        ..Default::default()
    }));
    let desk = ConsentDesk::new(Arc::new(peer.clone()));
    (peer, desk)
}

fn vector(name: &str) -> Value {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../cerebellum/tests/vectors/approvals-history-removals-v1-pretag")
        .join(format!("{name}.json"));
    serde_json::from_slice(&fs::read(file).unwrap()).unwrap()
}

fn from_vector(name: &str) -> (Report, Value) {
    let example = vector(name);
    assert_eq!(example["reporter"]["principal"], "reserved:cerebellum");
    assert_eq!(example["reporter"]["scoped"], false);
    let call = &example["reports"][0]["call"];
    let value = call["params"].clone();
    let report = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(call["method"], PERMISSIONS_REPORT_REMOVED);
    (report, example["reports"][0].clone())
}

#[tokio::test]
async fn plays_the_ability_reduced_and_without_by_vectors_on_an_unscoped_route() {
    for name in ["ability-reduced", "without-by"] {
        let (report, vector) = from_vector(name);
        let (peer, desk) = script(Some(true));
        peer.then(
            PERMISSIONS_REPORT_REMOVED,
            Reply::Result(vector["reply"]["result"].clone()),
        );
        let reports = Reports::default();
        reports.store.append([report], NOW);
        reports.send(&desk, NOW).await;
        assert_eq!(
            peer.calls(),
            [(
                PERMISSIONS_REPORT_REMOVED.into(),
                vector["call"]["params"].clone()
            )]
        );
        assert_eq!(peer.opens(), 1);
        assert!(peer.scopes().is_empty());
        assert!(reports.store.pending(NOW).is_empty());
    }
}

#[tokio::test]
async fn a_retry_after_refusal_and_restart_sends_the_same_request_once_more() {
    let home = ScratchDir::new("history-report-restart");
    let (report, _) = from_vector("ability-reduced");
    let (peer, desk) = script(Some(true));
    let refusals = refusal_replies();
    let repeat = vector("repeat");
    assert_eq!(repeat["reports"][0]["call"], repeat["reports"][1]["call"]);
    let success = repeat["reports"][1]["reply"]["result"].clone();
    peer.then(
        PERMISSIONS_REPORT_REMOVED,
        refusal(&refusals, "elicitation_store_error"),
    )
    .then(PERMISSIONS_REPORT_REMOVED, Reply::Transport)
    .then(PERMISSIONS_REPORT_REMOVED, Reply::Result(success));
    let reports = Reports::at(home.path());
    reports.store.append([report.clone()], NOW);
    let stored: Value = serde_json::from_slice(&fs::read(home.join(FILE)).unwrap()).unwrap();
    assert!(stored["reports"][0]["rows"][0].get("words").is_none());
    reports.send(&desk, NOW).await;
    reports.send(&desk, NOW).await;
    drop(reports);
    let reopened = Reports::at(home.path());
    reopened.send(&desk, NOW).await;
    assert_eq!(
        peer.calls(),
        vec![(PERMISSIONS_REPORT_REMOVED.into(), report.params()); 3]
    );
    for (_, params) in peer.calls() {
        assert!(params["rows"][0].get("words").is_none());
    }
    assert!(reopened.store.pending(NOW).is_empty());
    assert!(Reports::at(home.path()).store.pending(NOW).is_empty());
}

#[tokio::test]
async fn reloading_and_retrying_legacy_messages_reports_never_sends_unproven_labels() {
    let home = ScratchDir::new("history-report-legacy-messages");
    let path = home.join(FILE);
    fs::create_dir(path.parent().unwrap()).unwrap();
    let (example, _) = from_vector("ability-reduced");
    let cases = [
        (
            "Messages: Fixture Contact <old@example.invalid>",
            "Messages",
        ),
        ("Messages: 03 chats", "Messages"),
        ("Messages: All chats and +1-202-555-0118", "Messages"),
        ("Messages: 1 chat and more", "Messages"),
        ("Messages: 1 chats", "Messages"),
        ("Messages: 0 chats", "Messages"),
        ("Messages: 1 chat", "Messages"),
        ("Messages: 3 chats", "Messages"),
        ("Messages: All chats", "Messages"),
        ("Messages", "Messages"),
        ("Calendar: Work", "Calendar: Work"),
        ("Combined: Work and Synthetic Contact", "Ability"),
    ];
    let legacy: Vec<_> = cases
        .iter()
        .enumerate()
        .map(|(i, &(label, _))| {
            let mut report = example.clone();
            report.id = format!("{i:032x}");
            report.rows[0].id = if label.starts_with("Calendar:") {
                "@cortexkit/ability-calendar".into()
            } else if label.starts_with("Combined:") {
                "@example/combined".into()
            } else {
                "@cortexkit/ability-messages".into()
            };
            report.rows[0].scope_label = label.into();
            report
        })
        .collect();
    fs::write(
        &path,
        serde_json::to_vec(&json!({"format":1,"reports":legacy})).unwrap(),
    )
    .unwrap();
    let expected: Vec<(String, Value)> = legacy
        .iter()
        .zip(cases)
        .map(|(report, (_, safe))| {
            let mut params = report.params();
            params["rows"][0]["scope_label"] = json!(safe);
            (PERMISSIONS_REPORT_REMOVED.into(), params)
        })
        .collect();

    let (peer, desk) = script(Some(true));
    peer.then(PERMISSIONS_REPORT_REMOVED, Reply::Transport);
    for _ in &cases {
        peer.then(
            PERMISSIONS_REPORT_REMOVED,
            Reply::Result(json!({"recorded":true})),
        );
    }
    let reports = Reports::at(home.path());
    reports.send(&desk, NOW).await;
    assert_eq!(peer.calls(), expected[..1]);
    let stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["format"], 1);
    for (row, (_, params)) in stored["reports"].as_array().unwrap().iter().zip(&expected) {
        let mut queued = params.clone();
        queued.as_object_mut().unwrap().remove("scope");
        assert_eq!(*row, queued);
    }
    assert_eq!(stored["reports"].as_array().unwrap().len(), cases.len());

    drop(reports);
    let reopened = Reports::at(home.path());
    reopened.send(&desk, NOW).await;
    reopened.send(&desk, NOW).await;
    assert_eq!(peer.calls(), [&expected[..1], expected.as_slice()].concat());
    assert!(reopened.store.pending(NOW).is_empty());
    assert!(Reports::at(home.path()).store.pending(NOW).is_empty());
}

#[test]
fn retries_keep_new_counts_but_never_infer_them_from_an_older_label() {
    let home = ScratchDir::new("history-report-counts");
    let (example, _) = from_vector("ability-reduced");
    let rows = [
        (MESSAGES_ABILITY, "Messages: 1 chat"),
        (MESSAGES_ABILITY, "Messages: 3 chats"),
        (MESSAGES_ABILITY, "Messages: All chats"),
        ("@example/combined", "Combined: 2 chats and Work"),
    ];
    let reports: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, &(ability, label))| {
            let mut report = example.clone();
            report.id = format!("{i:032x}");
            report.rows[0].id = ability.into();
            report.rows[0].scope_label = label.into();
            report
        })
        .collect();
    let expected: Vec<_> = reports.iter().map(Report::params).collect();
    Reports::at(home.path()).store.append(reports, NOW);
    let pending = || Reports::at(home.path()).store.pending(NOW);
    assert_eq!(
        pending().iter().map(Report::params).collect::<Vec<_>>(),
        expected
    );

    // A previous release writes only these two fields. On the next upgrade
    // even a contact literally named "3 chats" must not be taken for a count.
    let path = home.join(FILE);
    let old: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(old["format"], 1);
    fs::write(
        &path,
        serde_json::to_vec(&json!({"format":1, "reports":old["reports"]})).unwrap(),
    )
    .unwrap();
    let mut redacted = expected;
    for (i, report) in redacted.iter_mut().enumerate() {
        report["rows"][0]["scope_label"] = json!(if i < 3 { "Messages" } else { "Ability" });
    }
    assert_eq!(
        pending().iter().map(Report::params).collect::<Vec<_>>(),
        redacted
    );
}

fn refusal_replies() -> Vec<Value> {
    vector("refusals")
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|case| {
            case["reports"]
                .as_array()
                .unwrap()
                .iter()
                .map(|report| report["reply"]["error"].clone())
        })
        .collect()
}

fn refusal(replies: &[Value], code: &str) -> Reply {
    let error = replies
        .iter()
        .find(|reply| reply["code"] == code)
        .expect(code);
    Reply::ErrorBody(serde_json::to_vec(error).unwrap())
}

#[tokio::test]
async fn terminal_refusals_drop_reports_but_other_answers_do_not() {
    let (report, _) = from_vector("ability-reduced");
    let refusals = refusal_replies();
    for code in ["invalid_params", "elicitation_requester_refused"] {
        let (peer, desk) = script(Some(true));
        peer.then(
            PERMISSIONS_REPORT_REMOVED,
            Reply::Result(json!({"recorded":false})),
        )
        .then(PERMISSIONS_REPORT_REMOVED, refusal(&refusals, code));
        let reports = Reports::default();
        reports.store.append([report.clone()], NOW);
        reports.send(&desk, NOW).await;
        assert_eq!(reports.store.pending(NOW).len(), 1);
        reports.send(&desk, NOW).await;
        assert!(reports.store.pending(NOW).is_empty());
        reports.send(&desk, NOW).await;
        assert_eq!(peer.calls().len(), 2);
    }
}

#[tokio::test]
async fn no_capability_means_no_send_and_only_an_old_peer_discards() {
    let home = ScratchDir::new("history-report-old-peer");
    let (report, _) = from_vector("ability-reduced");
    let reports = Reports::at(home.path());
    reports.store.append([report], NOW);
    for offer in [None, Some(false)] {
        let (peer, desk) = script(offer);
        reports.send(&desk, NOW).await;
        assert_eq!(peer.opens(), 0);
        assert!(peer.calls().is_empty());
        assert_eq!(
            Reports::at(home.path()).store.pending(NOW).len(),
            usize::from(offer.is_none())
        );
    }
}

#[test]
fn the_201st_press_evicts_the_first_and_pending_reports_expire() {
    let home = ScratchDir::new("history-report-limits");
    let reports = Reports::at(home.path());
    let (example, _) = from_vector("without-by");
    let batch = |end| {
        (0..end).map(|i| Report {
            id: format!("press-{i}"),
            removed_at_ms: NOW,
            ..example.clone()
        })
    };
    reports.store.append(batch(200), NOW);
    reports.store.append(batch(201).skip(200), NOW);
    let reopened = Reports::at(home.path());
    let pending = reopened.store.pending(NOW + AGE - 1);
    assert_eq!(pending.len(), 200);
    assert_eq!(pending.front().unwrap().id, "press-1");
    assert_eq!(pending.back().unwrap().id, "press-200");
    assert!(reopened.store.pending(NOW + AGE).is_empty());
}

#[test]
fn an_unreadable_file_is_set_aside_and_the_next_press_is_saved() {
    let home = ScratchDir::new("history-report-unreadable");
    let path = home.path().join(FILE);
    let dir = path.parent().unwrap();
    fs::create_dir(dir).unwrap();
    fs::write(&path, "not a report").unwrap();
    let reports = Reports::at(home.path());
    assert!(reports.store.pending(NOW).is_empty());
    assert!(!path.exists());
    let archive = fs::read_dir(dir).unwrap().next().unwrap().unwrap().path();
    assert_eq!(fs::read_to_string(archive).unwrap(), "not a report");
    let (report, _) = from_vector("ability-reduced");
    reports.store.append([report], NOW);
    assert_eq!(Reports::at(home.path()).store.pending(NOW).len(), 1);
}
