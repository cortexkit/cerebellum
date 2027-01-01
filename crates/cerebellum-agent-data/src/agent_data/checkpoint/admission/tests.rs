use super::*;
use crate::agent_data::checkpoint::{replacement, schema};
use crate::agent_data::tests::Scratch;
use cortexkit_role_agent_data::{errors::RefusalCode, request::Request};
use serde_json::Value;

const SUBJECT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn parked(id: &str, owner: &str, sources: Value) -> Value {
    let refs = json!([{"ref_kind": "agent", "ref": owner}]);
    json!({
        "step": "imported", "refs": refs,
        "payloads": {owner: {"v": 1, "agent_id": owner, "sources": sources}},
        "replies": {"agent_data.import": {
            "request": {"cutId": id, "refs": refs}, "reply": {"items": []}
        }}
    })
}

fn aborted(document: &mut Document, id: &str) {
    let cut = document.cuts.get_mut(id).unwrap();
    let canonical = &cut.replies[Op::Import.method()].request;
    cut.replies.insert(
        Op::Abort.method().into(),
        Reply {
            request: json!({"cutId":id, "refs":canonical["refs"], "sourceCutId":OTHER}),
            reply: json!({}),
        },
    );
    cut.step = Step::Aborted;
    cut.refs = None;
    cut.payloads.clear();
    cut.stage = None;
}

fn pad_last(document: &mut Document, limit: usize) {
    assert!(document.last.insert("z".into(), BTreeSet::new()).is_none());
    let bytes = serde_json::to_vec(&Image::of(document)).unwrap().len();
    document.last.remove("z");
    document
        .last
        .insert("z".repeat(1 + limit - bytes), BTreeSet::new());
}

fn refuse(document: &Document, reserve: usize) {
    assert_eq!(
        admit(document, reserve).unwrap_err().code,
        RefusalCode::Unavailable
    );
}

#[test]
fn import_and_abort_candidates_fit_exactly_then_refuse_one_more_byte() {
    let fixture = include_bytes!(
        "../../../../../cerebellum/src/agent_data/tests/fixtures/reader/unanswered-import.json"
    );
    for finish_subject in [false, true] {
        let mut document = schema::decode(fixture).unwrap();
        // Keep this second import parked even when the subject completes.
        let mut other = parked(OTHER, "quoted\"\\agent", json!(["signed_in_site"]));
        let request = Request::decode(
            Op::Import.method(),
            &other["replies"][Op::Import.method()]["request"],
        )
        .unwrap();
        let payloads = serde_json::from_value(other["payloads"].clone()).unwrap();
        other["stage"] = json!({"proof": schema::stage_proof(OTHER, &request, &payloads)});
        document
            .cuts
            .insert(OTHER.into(), serde_json::from_value(other).unwrap());
        let both = parked_growth(&document).unwrap();
        if finish_subject {
            let subject_reserve = finish_growth(&document.cuts[SUBJECT], &all_sources()).unwrap();
            aborted(&mut document, SUBJECT);
            assert_eq!(parked_growth(&document).unwrap(), both - subject_reserve);
        }
        let reserve = parked_growth(&document).unwrap();
        assert!(reserve > 0);
        pad_last(&mut document, SIZE_LIMIT - reserve);
        let exact = admit(&document, 0).unwrap();
        assert_eq!(exact.len(), SIZE_LIMIT - reserve);
        assert_eq!(exact, serde_json::to_vec(&document).unwrap());
        schema::decode(&exact).unwrap();

        let padding = document.last.pop_last().unwrap().0;
        document.last.insert(padding + "z", BTreeSet::new());
        assert_eq!(
            serde_json::to_vec(&document).unwrap().len(),
            exact.len() + 1
        );
        refuse(&document, 0);
    }
}

#[test]
fn v2_admission_reserves_the_exact_v3_envelope_but_writes_no_stage() {
    let mut document = schema::decode(include_bytes!(
        "../../../../../cerebellum/src/agent_data/tests/fixtures/reader/old-v2-pending-import.json"
    ))
    .unwrap();
    schema::convert_legacy_stages(&mut document).unwrap();
    let v2 = admit(&document, 0).unwrap();
    assert!(schema::decode(&v2)
        .unwrap()
        .cuts
        .values()
        .all(|cut| cut.stage.is_none()));
    assert_eq!(
        serde_json::from_slice::<Value>(&v2).unwrap()["format_version"],
        2
    );
    let v2_reserve = parked_growth(&document).unwrap();
    document.upgrade_to_v3();
    let v3 = admit(&document, 0).unwrap();
    let v3_reserve = parked_growth(&document).unwrap();
    assert_eq!(v2_reserve - v3_reserve, v3.len() - v2.len());
    assert!(v3.len() > v2.len());
    let reopened = schema::decode(&v3).unwrap();
    assert_eq!(
        reopened.cuts.values().next().unwrap().stage,
        Some(Stage::LegacyApplied(true))
    );
}

#[test]
fn legacy_abort_can_reclaim_its_own_bytes_but_not_another_cuts() {
    let wide_owner = "wide\"\\agent".repeat(512);
    let narrow_owner = "narrow\"\\agent".repeat(32);
    for reclaim_enough in [true, false] {
        let (subject_owner, other_owner) = if reclaim_enough {
            (wide_owner.as_str(), "a")
        } else {
            (narrow_owner.as_str(), wide_owner.as_str())
        };
        let mut document = schema::decode(
            &serde_json::to_vec(&json!({
                "format_version":2, "cuts":{
                    SUBJECT: parked(SUBJECT, subject_owner, json!(["desktop_app"])),
                    OTHER: parked(OTHER, other_owner, json!([])),
                },
            }))
            .unwrap(),
        )
        .unwrap();
        pad_last(&mut document, SIZE_LIMIT);
        let before = serde_json::to_vec(&document).unwrap();
        assert_eq!(before.len(), SIZE_LIMIT);
        let home = Scratch::new();
        let path = home.0.join("agent-data/cuts.json");
        replacement::replace(&path, &before).unwrap();

        schema::convert_legacy_stages(&mut document).unwrap();
        let mut migrating = document.clone();
        migrating.upgrade_to_v3();
        refuse(&migrating, 0);
        aborted(&mut document, SUBJECT);
        if reclaim_enough {
            let bytes = admit(&document, 0).unwrap();
            replacement::replace(&path, &bytes).unwrap();
            let reopened = schema::decode(&std::fs::read(path).unwrap()).unwrap();
            assert_eq!(reopened.format_version, 2);
            assert_eq!(reopened.cuts[SUBJECT].step, Step::Aborted);
            assert_eq!(reopened.cuts[OTHER].step, Step::Imported);
            assert!(reopened.cuts[OTHER].stage.is_none());
            assert_eq!(
                reopened.cuts[OTHER].payloads.keys().next().unwrap(),
                other_owner
            );
        } else {
            assert!(serde_json::to_vec(&Image::of(&document)).unwrap().len() < SIZE_LIMIT);
            refuse(&document, 0);
            assert_eq!(std::fs::read(path).unwrap(), before);
        }
    }
}

#[test]
fn legacy_conversion_requires_coverage_and_never_mints_a_proof() {
    for version in [1, 2] {
        let mut document = schema::decode(
            &serde_json::to_vec(&json!({
                "format_version":version, "cuts":{
                    SUBJECT: parked(SUBJECT, "legacy", json!([])),
                    OTHER: {"step":"aborted", "refs":null, "payloads":{}, "replies":{}},
                },
            }))
            .unwrap(),
        )
        .unwrap();
        let mut incomplete = document.clone();
        incomplete.cuts.get_mut(SUBJECT).unwrap().payloads.clear();
        assert_eq!(
            schema::convert_legacy_stages(&mut incomplete)
                .unwrap_err()
                .code,
            RefusalCode::Unavailable
        );
        assert!(incomplete.cuts.values().all(|cut| cut.stage.is_none()));

        schema::convert_legacy_stages(&mut document).unwrap();
        assert_eq!(document.format_version, version);
        assert_eq!(
            document.cuts[SUBJECT].stage,
            Some(Stage::LegacyApplied(true))
        );
        assert!(document.cuts[OTHER].stage.is_none());
        assert!(document.activated.is_none());
        let projected = admit(&document, 0).unwrap();
        assert_eq!(schema::decode(&projected).unwrap().format_version, 2);
    }
}

#[test]
fn prepare_and_export_reserve_only_the_unknown_serialized_growth() {
    let owner = "quoted\"\\\nagent";
    let mut cut: Cut = serde_json::from_value(parked(SUBJECT, owner, json!([]))).unwrap();
    cut.replies.clear();
    cut.step = Step::Prepared;
    let snapshot_bound = prepare_growth(&cut, true).unwrap();
    let empty_snapshot_len = serde_json::to_vec(&cut.payloads).unwrap().len();
    assert_eq!(prepare_growth(&cut, false).unwrap(), 0);
    assert_eq!(export_growth(&cut).unwrap(), 0);
    cut.payloads.get_mut(owner).unwrap().sources = all_sources();
    let payload = &cut.payloads[owner];
    let end = serde_json::to_vec(payload).unwrap().len();
    let session = "a".repeat(32);
    let digest = "f".repeat(64);
    let prepare_item = json!({
        "ref_kind":"agent", "ref":owner, "format":"cerebellum-flags/1", "frozen":false,
        "sessionRef":session, "stream":"reserved:cerebellum", "endOffset":end, "digest":digest,
    });
    let export_item = format!(r#"{{"sessionRef":"{session}","endOffset":{end}}}"#);
    let prepare_len = serde_json::to_vec(&prepare_item).unwrap().len();
    assert_eq!(prepare_growth(&cut, false).unwrap(), prepare_len);
    assert_eq!(export_growth(&cut).unwrap(), export_item.len());
    assert_eq!(
        snapshot_bound,
        prepare_len + serde_json::to_vec(&cut.payloads).unwrap().len() - empty_snapshot_len
    );

    let document = schema::decode(include_bytes!(
        "../../../../../cerebellum/src/agent_data/tests/fixtures/reader/unanswered-import.json"
    ))
    .unwrap();
    // Addition of known reserve and the unknown reply bound must refuse on
    // overflow, even though the candidate itself is small.
    refuse(&document, usize::MAX);
}

#[test]
fn parked_growth_covers_both_complete_label_maps_and_the_longest_requests() {
    let owner = "quoted\"\\\nagent";
    let mut cut: Cut =
        serde_json::from_value(parked(SUBJECT, owner, json!(["desktop_app"]))).unwrap();
    let import = &mut cut.replies.get_mut(Op::Import.method()).unwrap().request;
    import["carried"] = json!({
        "kind":"move", "agent_id":owner,
        "streams":[{"sessionRef":"a".repeat(32), "floor":0, "end":256, "digest":"f".repeat(64)}],
    });
    let activate = Request::decode(Op::Activate.method(), import)
        .unwrap()
        .with_sorted_refs()
        .params();
    let abort = Request::decode(
        Op::Abort.method(),
        &json!({"cutId":SUBJECT, "refs":import["refs"], "sourceCutId":OTHER}),
    )
    .unwrap()
    .with_sorted_refs()
    .params();
    for (op, request) in [(Op::Activate, activate), (Op::Abort, abort)] {
        let mut document = Document::default();
        document.upgrade_to_v3();
        cut.stage = Some(Stage::LegacyApplied(true));
        document.cuts.insert(SUBJECT.into(), cut.clone());
        let before = serde_json::to_vec(&document).unwrap().len();
        // Keep payloads, refs and stage in this hypothetical image to measure
        // gross growth with none of the parked bytes counted as free space.
        let candidate_cut = document.cuts.get_mut(SUBJECT).unwrap();
        candidate_cut.replies.insert(
            op.method().into(),
            Reply {
                request,
                reply: json!({}),
            },
        );
        if op == Op::Activate {
            candidate_cut.step = Step::Activated;
            document.last.insert(owner.into(), all_sources());
            document
                .activated
                .as_mut()
                .unwrap()
                .insert(owner.into(), all_sources());
        } else {
            candidate_cut.step = Step::Aborted;
        }
        let growth = serde_json::to_vec(&document).unwrap().len() - before;
        assert!(finish_growth(&cut, &all_sources()).unwrap() >= growth);
    }
}
