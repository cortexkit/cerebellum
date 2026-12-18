//! Checkpoint decoding: which records load, and which are refused before any
//! request is answered or replayed from them.

use super::*;
use checkpoint::schema::{decode, stage_proof};

const OTHER: &str = "agent-y";
const PROOF: &str = "abababababababababababababababababababababababababababababababab";

fn durable(door: &Arc<FakeDoor>, path: &Path) -> Planes {
    let mut planes = planes(door);
    planes.agent_data = Arc::new(Participant {
        path: Some(path.to_owned()),
        ..Participant::in_memory()
    });
    planes.agent_data.set_door(door.clone());
    planes
}

fn cut_params(owners: &[&str]) -> Value {
    let refs: Vec<Value> = owners
        .iter()
        .map(|owner| json!({"ref_kind":"agent","ref":owner}))
        .collect();
    json!({"refs":refs,"cutId":CUT})
}

fn payload(owner: &str, sources: Value) -> Value {
    json!({"v":1,"agent_id":owner,"sources":sources})
}

/// A pending import of one agent as the version 2 writer saved it.
fn imported() -> Value {
    json!({
        "step":"imported","refs":params()["refs"],
        "payloads":{(AGENT):payload(AGENT, json!(["desktop_app"]))},
        "replies":{"agent_data.import":{"request":params(),"reply":{"items":[]}}},
    })
}

fn staged() -> Value {
    let mut cut = imported();
    cut["stage"] = json!({"proof":PROOF});
    cut
}

fn v1(cut: Value) -> Value {
    json!({"format_version":1,"cuts":{(CUT):cut}})
}

fn v2(cut: Value) -> Value {
    json!({"format_version":2,"cuts":{(CUT):cut}})
}

fn v3(cut: Value) -> Value {
    json!({"format_version":3,"cuts":{(CUT):cut},"activated":{}})
}

fn edit(mut value: Value, change: impl FnOnce(&mut Value)) -> Value {
    change(&mut value);
    value
}

fn bytes(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).unwrap()
}

/// A cut that names two agents, with `step` and the given saved replies.
fn two_agent_cut(step: &str, replies: Value) -> Value {
    json!({
        "step":step,"refs":cut_params(&[AGENT, OTHER])["refs"],
        "payloads":{
            (AGENT):payload(AGENT, json!(["person_browser"])),
            (OTHER):payload(OTHER, json!([])),
        },
        "replies":replies,
    })
}

#[test]
fn stage_proof_matches_its_frozen_vector() {
    // Refs arrive unsorted; the proof covers the canonical, sorted request.
    let request = Request::decode("agent_data.import", &cut_params(&[OTHER, AGENT])).unwrap();
    assert_eq!(
        serde_json::to_vec(&request.with_sorted_refs().params()).unwrap(),
        br#"{"cutId":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","refs":[{"ref":"agent-x","ref_kind":"agent"},{"ref":"agent-y","ref_kind":"agent"}]}"#
    );
    let payloads = BTreeMap::from([
        (
            AGENT.to_owned(),
            Payload {
                v: 1,
                agent_id: AGENT.into(),
                sources: BTreeSet::from([Source::DesktopApp, Source::PersonBrowser]),
            },
        ),
        (
            OTHER.to_owned(),
            Payload {
                v: 1,
                agent_id: OTHER.into(),
                sources: BTreeSet::from([Source::Unattributed, Source::SignedInSite]),
            },
        ),
    ]);
    assert_eq!(
        serde_json::to_vec(&payloads).unwrap(),
        br#"{"agent-x":{"v":1,"agent_id":"agent-x","sources":["person_browser","desktop_app"]},"agent-y":{"v":1,"agent_id":"agent-y","sources":["signed_in_site","unattributed"]}}"#
    );
    // Computed independently: SHA-256 of the domain tag, then each of the
    // cut ID and the two byte strings above after its big-endian u64 length.
    const VECTOR: &str = "dc175ec1667ec135b4c456748eb5f25e3def0321f85a581669aa24396961860e";
    assert_eq!(stage_proof(CUT, &request, &payloads), VECTOR);
    let sorted = Request::decode("agent_data.import", &cut_params(&[AGENT, OTHER])).unwrap();
    assert_eq!(stage_proof(CUT, &sorted, &payloads), VECTOR);
    let other_cut = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    assert_ne!(stage_proof(other_cut, &request, &payloads), VECTOR);
}

fn accepted_records() -> Vec<(&'static str, Value)> {
    let finished = json!({
        "step":"aborted","refs":null,"payloads":{},
        "replies":{"agent_data.abort":{"request":params(),"reply":{}}},
    });
    vec![
        ("v2 finished cut, refs null, no last", v2(finished.clone())),
        (
            "v2 refs omitted",
            v2(edit(finished.clone(), |c| {
                c.as_object_mut().unwrap().remove("refs");
            })),
        ),
        (
            "v2 last {}",
            edit(v2(finished.clone()), |d| d["last"] = json!({})),
        ),
        (
            "v2 pending import of an unmarked agent",
            v2(edit(imported(), |c| {
                c["payloads"][AGENT]["sources"] = json!([]);
            })),
        ),
        (
            "v1 refs null with no replies",
            json!({"format_version":1,"cuts":{(CUT):{"step":"aborted","refs":null,"payloads":{},"replies":{}}}}),
        ),
        (
            "v3 empty",
            json!({"format_version":3,"cuts":{},"activated":{}}),
        ),
        (
            "v3 empty last",
            json!({"format_version":3,"cuts":{},"activated":{},"last":{}}),
        ),
        (
            "v3 activated and an empty last entry",
            json!({"format_version":3,"cuts":{},"activated":{(AGENT):["unattributed"]},"last":{(AGENT):[]}}),
        ),
        ("v3 proof stage", v3(staged())),
        (
            "v3 legacy stage",
            v3(edit(imported(), |c| {
                c["stage"] = json!({"legacy_applied":true});
            })),
        ),
        (
            "v3 import of no refs",
            v3(json!({
                "step":"imported","refs":[],"payloads":{},"stage":{"proof":PROOF},
                "replies":{"agent_data.import":{"request":cut_params(&[]),"reply":{"items":[]}}},
            })),
        ),
        (
            "import reply on a later aborted cut",
            v2(two_agent_cut(
                "aborted",
                json!({
                    "agent_data.import":{"request":cut_params(&[AGENT, OTHER]),"reply":{"items":[]}},
                    "agent_data.abort":{"request":cut_params(&[AGENT, OTHER]),"reply":{}},
                }),
            )),
        ),
        (
            "import reply on an activated cut",
            v2(edit(imported(), |c| {
                c["step"] = json!("activated");
                c["replies"]["agent_data.activate"] = json!({"request":params(),"reply":{}});
            })),
        ),
        (
            "activated with no saved history",
            v2(json!({"step":"activated","refs":null,"payloads":{},"replies":{}})),
        ),
        (
            "failed prepare snapshot",
            v2(two_agent_cut("none", json!({}))),
        ),
        (
            "whitespace-only owner",
            v2(json!({
                "step":"prepared","refs":cut_params(&[" "])["refs"],
                "payloads":{" ":payload(" ", json!([]))},
                "replies":{"agent_data.prepare":{"request":cut_params(&[" "]),"reply":{"items":[],"external":[]}}},
            })),
        ),
    ]
}

#[test]
fn every_checkpoint_version_decodes_in_its_written_encoding() {
    for (name, record) in accepted_records() {
        let document = decode(&bytes(&record)).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        let cut = document.cuts.get(CUT);
        if let Some(cut) = cut.filter(|c| c.refs.is_none()) {
            // An omitted refs is written back as null.
            let written = serde_json::to_value(cut).unwrap();
            assert_eq!(written["refs"], Value::Null, "{name}");
            assert!(written.as_object().unwrap().contains_key("refs"), "{name}");
        }
    }
}

#[tokio::test]
async fn readable_records_of_every_version_serve_untouched() {
    for (name, record) in accepted_records() {
        let scratch = Scratch::new();
        let path = scratch.0.join("cuts.json");
        let original = bytes(&record);
        std::fs::write(&path, &original).unwrap();
        // A floor naming version 3 is read beside every version.
        let floor = scratch
            .0
            .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE);
        std::fs::write(&floor, br#"{"version":1,"floors":{"agent-data-cuts":3}}"#).unwrap();
        let door = Arc::new(FakeDoor::default());
        let planes = durable(&door, &path);
        let (ty, reply) = wire(
            &planes,
            facts("entorhinal"),
            json!({"method":"agent_data.status","params":params()}),
        )
        .await;
        assert_eq!(ty, FrameType::Response, "{name}: {reply}");
        let step = record["cuts"][CUT]["step"].clone();
        let step = if step.is_null() { json!("none") } else { step };
        assert_eq!(reply["result"]["step"], step, "{name}");
        assert_eq!(std::fs::read(&path).unwrap(), original, "{name}");
        assert!(door.calls.lock().unwrap().is_empty(), "{name}");
    }
}

fn rejected_records() -> Vec<(&'static str, Vec<u8>)> {
    let mut cases: Vec<(&'static str, Value)> = vec![
        // Members and nulls.
        ("format_version missing", json!({"cuts":{}})),
        ("cuts missing", json!({"format_version":2})),
        ("cuts null", json!({"format_version":2,"cuts":null})),
        (
            "last null",
            json!({"format_version":2,"cuts":{},"last":null}),
        ),
        ("activated missing", json!({"format_version":3,"cuts":{}})),
        (
            "activated null",
            json!({"format_version":3,"cuts":{},"activated":null}),
        ),
        (
            "activated in version 2",
            json!({"format_version":2,"cuts":{},"activated":{}}),
        ),
        ("stage in version 2", v2(staged())),
        (
            "stage in version 1",
            v1(edit(imported(), |c| {
                c["stage"] = json!({"legacy_applied":true});
            })),
        ),
        (
            "stage null",
            v3(edit(staged(), |c| c["stage"] = Value::Null)),
        ),
        (
            "step missing",
            v2(edit(imported(), |c| {
                c.as_object_mut().unwrap().remove("step");
            })),
        ),
        (
            "payloads missing",
            v2(edit(imported(), |c| {
                c.as_object_mut().unwrap().remove("payloads");
            })),
        ),
        (
            "payloads null",
            v2(edit(imported(), |c| c["payloads"] = Value::Null)),
        ),
        (
            "replies missing",
            v2(edit(imported(), |c| {
                c.as_object_mut().unwrap().remove("replies");
            })),
        ),
        (
            "replies null",
            v2(edit(imported(), |c| c["replies"] = Value::Null)),
        ),
        (
            "sources null",
            v2(edit(imported(), |c| {
                c["payloads"][AGENT]["sources"] = Value::Null;
            })),
        ),
        (
            "saved reply without reply",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"] = json!({"request":params()});
            })),
        ),
        (
            "saved reply without request",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"] = json!({"reply":{"items":[]}});
            })),
        ),
        (
            "unknown cut member",
            v2(edit(imported(), |c| c["note"] = json!(1))),
        ),
        // Label sets.
        (
            "repeated payload source",
            v2(edit(imported(), |c| {
                c["payloads"][AGENT]["sources"] = json!(["desktop_app", "desktop_app"]);
            })),
        ),
        (
            "repeated last source",
            json!({"format_version":2,"cuts":{},"last":{(AGENT):["desktop_app","desktop_app"]}}),
        ),
        (
            "repeated activated source",
            json!({"format_version":3,"cuts":{},"activated":{(AGENT):["unattributed","unattributed"]}}),
        ),
        (
            "empty activated set",
            json!({"format_version":3,"cuts":{},"activated":{(AGENT):[]}}),
        ),
        (
            "blank activated owner",
            json!({"format_version":3,"cuts":{},"activated":{"":["unattributed"]}}),
        ),
        (
            "blank last owner",
            json!({"format_version":2,"cuts":{},"last":{"":["unattributed"]}}),
        ),
        (
            "unknown source",
            v2(edit(imported(), |c| {
                c["payloads"][AGENT]["sources"] = json!(["somewhere"]);
            })),
        ),
        // Owners.
        (
            "blank ref owner",
            v2(json!({
                "step":"prepared","refs":cut_params(&[""])["refs"],
                "payloads":{"":payload("", json!([]))},"replies":{},
            })),
        ),
        (
            "payload owner differs from its ref",
            v2(edit(imported(), |c| {
                c["payloads"][AGENT]["agent_id"] = json!("agent-x ");
            })),
        ),
        (
            "same owner twice",
            v2(json!({
                "step":"prepared","refs":[{"ref_kind":"agent","ref":AGENT},{"ref_kind":"agent","ref":AGENT}],
                "payloads":{(AGENT):payload(AGENT, json!([]))},"replies":{},
            })),
        ),
        (
            "same owner under two ref kinds",
            v2(json!({
                "step":"prepared","refs":[{"ref_kind":"agent","ref":AGENT},{"ref_kind":"scope","ref":AGENT}],
                "payloads":{(AGENT):payload(AGENT, json!([]))},"replies":{},
            })),
        ),
        (
            "payload version 2",
            v2(edit(imported(), |c| c["payloads"][AGENT]["v"] = json!(2))),
        ),
        // Ref coverage.
        (
            "failed prepare snapshot missing a payload",
            v2(edit(two_agent_cut("none", json!({})), |c| {
                c["payloads"].as_object_mut().unwrap().remove(OTHER);
            })),
        ),
        (
            "prepared snapshot missing a payload",
            v2(edit(two_agent_cut("prepared", json!({})), |c| {
                c["payloads"].as_object_mut().unwrap().remove(OTHER);
            })),
        ),
        (
            "prepared without refs",
            v2(json!({"step":"prepared","refs":null,"payloads":{},"replies":{}})),
        ),
        (
            "exported without refs",
            v2(json!({"step":"exported","payloads":{},"replies":{}})),
        ),
        (
            "imported without refs",
            v2(edit(imported(), |c| {
                c["refs"] = Value::Null;
                c["payloads"] = json!({});
            })),
        ),
        (
            "stored refs alone lost a member",
            v3(edit(
                two_agent_cut(
                    "imported",
                    json!({"agent_data.import":{"request":cut_params(&[AGENT, OTHER]),"reply":{"items":[]}}}),
                ),
                |c| {
                    c["refs"] = params()["refs"].clone();
                    c["stage"] = json!({"proof":PROOF});
                },
            )),
        ),
        (
            "staged payload missing",
            v3(edit(
                two_agent_cut(
                    "imported",
                    json!({"agent_data.import":{"request":cut_params(&[AGENT, OTHER]),"reply":{"items":[]}}}),
                ),
                |c| {
                    c["payloads"].as_object_mut().unwrap().remove(OTHER);
                    c["stage"] = json!({"proof":PROOF});
                },
            )),
        ),
        (
            "saved import names other refs",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"]["request"] = cut_params(&[AGENT, OTHER]);
            })),
        ),
        (
            "terminal payloads without refs",
            v2(json!({
                "step":"aborted","refs":null,
                "payloads":{(AGENT):payload(AGENT, json!([]))},"replies":{},
            })),
        ),
        // The saved import request of an imported cut.
        (
            "saved import is missing",
            v2(edit(imported(), |c| c["replies"] = json!({}))),
        ),
        (
            "saved import for another cut",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"]["request"]["cutId"] =
                    json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
            })),
        ),
        (
            "saved import repeats a ref",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"]["request"]["refs"] =
                    json!([{"ref_kind":"agent","ref":AGENT},{"ref_kind":"agent","ref":AGENT}]);
            })),
        ),
        (
            "saved import names an unsupported ref",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"]["request"]["refs"] =
                    json!([{"ref_kind":"scope","ref":AGENT}]);
            })),
        ),
        (
            "saved import with an unknown member",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"]["request"]["extra"] = json!(1);
            })),
        ),
        (
            "saved import request null",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.import"]["request"] = Value::Null;
            })),
        ),
        // A saved success on a cut at another step.
        (
            "activate reply on an aborted cut",
            v2(json!({
                "step":"aborted","refs":null,"payloads":{},
                "replies":{"agent_data.activate":{"request":params(),"reply":{}}},
            })),
        ),
        (
            "activate reply on an imported cut",
            v2(edit(imported(), |c| {
                c["replies"]["agent_data.activate"] = json!({"request":params(),"reply":{}});
            })),
        ),
        (
            "abort reply on an imported cut",
            v3(edit(staged(), |c| {
                c["replies"]["agent_data.abort"] = json!({"request":params(),"reply":{}});
            })),
        ),
        (
            "abort reply on an activated cut",
            v2(json!({
                "step":"activated","refs":null,"payloads":{},
                "replies":{"agent_data.abort":{"request":params(),"reply":{}}},
            })),
        ),
        (
            "release reply on an aborted cut",
            v2(json!({
                "step":"aborted","refs":null,"payloads":{},
                "replies":{"agent_data.release":{"request":params(),"reply":{"enforced":false}}},
            })),
        ),
        (
            "activate reply on a released cut",
            v2(json!({
                "step":"released","refs":null,"payloads":{},
                "replies":{"agent_data.activate":{"request":params(),"reply":{}}},
            })),
        ),
        (
            "import reply on a none snapshot",
            v2(two_agent_cut(
                "none",
                json!({"agent_data.import":{"request":cut_params(&[AGENT, OTHER]),"reply":{"items":[]}}}),
            )),
        ),
        (
            "import reply on a prepared cut",
            v2(edit(imported(), |c| c["step"] = json!("prepared"))),
        ),
        (
            "import reply on an exported cut",
            v2(edit(imported(), |c| c["step"] = json!("exported"))),
        ),
        (
            "import reply on a released cut",
            v2(edit(imported(), |c| c["step"] = json!("released"))),
        ),
        // Stage misuse.
        (
            "stage on an activated cut",
            v3(edit(staged(), |c| {
                c["step"] = json!("activated");
                c["replies"]["agent_data.activate"] = json!({"request":params(),"reply":{}});
            })),
        ),
        (
            "stage on a prepared cut",
            v3(edit(two_agent_cut("prepared", json!({})), |c| {
                c["stage"] = json!({"proof":PROOF});
            })),
        ),
        ("imported version 3 cut without stage", v3(imported())),
        (
            "uppercase proof",
            v3(edit(staged(), |c| {
                c["stage"] = json!({"proof":PROOF.to_uppercase()});
            })),
        ),
        (
            "short proof",
            v3(edit(staged(), |c| {
                c["stage"] = json!({"proof":&PROOF[1..]})
            })),
        ),
        (
            "legacy stage false",
            v3(edit(staged(), |c| {
                c["stage"] = json!({"legacy_applied":false});
            })),
        ),
        (
            "stage with two forms",
            v3(edit(staged(), |c| {
                c["stage"] = json!({"proof":PROOF,"legacy_applied":true});
            })),
        ),
        (
            "empty stage",
            v3(edit(staged(), |c| c["stage"] = json!({}))),
        ),
        // Versions.
        (
            "version 4",
            json!({"format_version":4,"cuts":{},"activated":{}}),
        ),
        ("version 0", json!({"format_version":0,"cuts":{}})),
        (
            "version 1 with recorded flags",
            json!({"format_version":1,"cuts":{},"last":{(AGENT):["person_browser"]}}),
        ),
    ];
    // In every version, an imported cut keeps a canonical import request.
    let unsorted = |cut: Value| {
        edit(cut, |c| {
            c["refs"] = cut_params(&[AGENT, OTHER])["refs"].clone();
            c["payloads"][OTHER] = payload(OTHER, json!([]));
            c["replies"]["agent_data.import"]["request"] = cut_params(&[OTHER, AGENT]);
        })
    };
    cases.push(("v1 import request not canonical", v1(unsorted(imported()))));
    cases.push(("v2 import request not canonical", v2(unsorted(imported()))));
    cases.push(("v3 import request not canonical", v3(unsorted(staged()))));
    let mut cases: Vec<(&'static str, Vec<u8>)> = cases
        .into_iter()
        .map(|(name, value)| (name, bytes(&value)))
        .collect();
    cases.extend([
        ("empty checkpoint", Vec::new()),
        (
            "truncated version 2 checkpoint",
            br#"{"format_version":2,"cuts":{}"#.to_vec(),
        ),
        (
            "truncated version 3 checkpoint",
            br#"{"format_version":3,"cuts":{},"activated":{}"#.to_vec(),
        ),
    ]);
    // Duplicate members, which a decoded JSON value would collapse.
    let cut = String::from_utf8(bytes(&imported())).unwrap();
    cases.push((
        "repeated top-level member",
        br#"{"format_version":2,"format_version":2,"cuts":{}}"#.to_vec(),
    ));
    cases.push((
        "repeated cut",
        format!(r#"{{"format_version":2,"cuts":{{"{CUT}":{cut},"{CUT}":{cut}}}}}"#).into_bytes(),
    ));
    cases.push((
        "repeated cut member",
        format!(
            r#"{{"format_version":2,"cuts":{{"{CUT}":{}}}}}"#,
            cut.replacen(
                r#""step":"imported""#,
                r#""step":"aborted","step":"imported""#,
                1
            )
        )
        .into_bytes(),
    ));
    cases.push((
        "repeated payload member",
        format!(
            r#"{{"format_version":2,"cuts":{{"{CUT}":{}}}}}"#,
            cut.replacen(r#""sources":["#, r#""sources":[],"sources":["#, 1)
        )
        .into_bytes(),
    ));
    cases.push((
        "repeated activated owner",
        br#"{"format_version":3,"cuts":{},"activated":{"agent-x":["unattributed"],"agent-x":["desktop_app"]}}"#.to_vec(),
    ));
    cases
}

#[test]
fn damaged_records_are_refused_at_decode() {
    for (name, record) in rejected_records() {
        match decode(&record) {
            Ok(_) => panic!("{name} decoded"),
            Err(e) => assert_eq!(e.code, RefusalCode::Unavailable, "{name}"),
        }
    }
}

/// Version 3 is decoded in full, so each damaged version 3 record must be
/// refused for its own damage, never merely for being version 3. The floor
/// beside it names version 3, so an undamaged record would load.
#[test]
fn damaged_version_3_records_are_refused_at_load_for_their_own_reason() {
    let reasons = BTreeMap::from([
        ("activated missing", "activated is missing"),
        ("activated null", "label map is not an object"),
        ("stage null", "stage is not an object"),
        ("repeated activated source", "label set repeats a category"),
        (
            "empty activated set",
            "blank owner or empty set in activated",
        ),
        (
            "blank activated owner",
            "blank owner or empty set in activated",
        ),
        (
            "stored refs alone lost a member",
            "payloads do not cover exactly the stored refs",
        ),
        (
            "staged payload missing",
            "payloads do not cover exactly the stored refs",
        ),
        (
            "abort reply on an imported cut",
            "saved reply does not match the cut step",
        ),
        (
            "stage on an activated cut",
            "stage on a cut that is not waiting",
        ),
        (
            "stage on a prepared cut",
            "stage on a cut that is not waiting",
        ),
        (
            "imported version 3 cut without stage",
            "imported cut has no stage",
        ),
        ("uppercase proof", "malformed stage proof"),
        ("short proof", "malformed stage proof"),
        ("legacy stage false", "malformed legacy stage"),
        ("stage with two forms", "member has the wrong type"),
        ("empty stage", "member has the wrong type"),
        (
            "v3 import request not canonical",
            "saved import request is invalid for its cut",
        ),
        ("repeated activated owner", "not JSON with unique members"),
    ]);
    let mut checked = BTreeSet::new();
    for (name, record) in rejected_records() {
        let version = serde_json::from_slice::<Value>(&record)
            .ok()
            .and_then(|v| v["format_version"].as_u64());
        if version != Some(3) {
            continue;
        }
        let why = reasons
            .get(name)
            .unwrap_or_else(|| panic!("no reason listed for {name}"));
        let scratch = Scratch::new();
        let path = scratch.0.join("cuts.json");
        std::fs::write(&path, &record).unwrap();
        std::fs::write(
            scratch
                .0
                .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE),
            br#"{"version":1,"floors":{"agent-data-cuts":3}}"#,
        )
        .unwrap();
        let e = checkpoint::read(&path)
            .err()
            .unwrap_or_else(|| panic!("{name} was read"));
        assert_eq!(e.code, RefusalCode::Unavailable, "{name}");
        assert_eq!(
            e.message,
            unavailable(format!("checkpoint record is damaged: {why}")).message,
            "{name}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), record, "{name}");
        checked.insert(name);
    }
    assert_eq!(checked, reasons.keys().copied().collect());
}

#[tokio::test]
async fn damaged_records_answer_unavailable_untouched_with_no_door_call() {
    let door = Arc::new(FakeDoor::default());
    for (name, record) in rejected_records() {
        let scratch = Scratch::new();
        let path = scratch.0.join("cuts.json");
        std::fs::write(&path, &record).unwrap();
        // Beside a floor naming version 3, every readable version loads, so
        // each record is refused for its own damage.
        let floor = br#"{"version":1,"floors":{"agent-data-cuts":3}}"#;
        let floor_path = scratch
            .0
            .join(cerebellum_core::format_floor::FORMAT_FLOOR_FILE);
        std::fs::write(&floor_path, floor).unwrap();
        let why = decode(&record).err().map(|e| e.message);
        let planes = durable(&door, &path);
        // A replay of the saved import would answer from the record, so it
        // must be refused like every other operation.
        for method in [
            "agent_data.describe",
            "agent_data.status",
            "agent_data.diverged",
            "agent_data.import",
            "agent_data.abort",
        ] {
            let params = if method == "agent_data.describe" {
                json!({})
            } else {
                params()
            };
            let (ty, e) = wire(
                &planes,
                facts("entorhinal"),
                json!({"method":method,"params":params}),
            )
            .await;
            assert_eq!(ty, FrameType::Error, "{name}: {method}");
            assert_eq!(e["code"], "unavailable", "{name}: {method}");
            assert_eq!(e["message"].as_str(), why.as_deref(), "{name}: {method}");
        }
        assert_eq!(std::fs::read(&path).unwrap(), record, "{name}");
        assert_eq!(std::fs::read(&floor_path).unwrap(), floor, "{name}");
        assert_eq!(answer_for(&planes, AGENT), closed_answer(), "{name}");
    }
    assert!(door.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn finished_rows_from_older_writers_replay_inertly_and_survive_later_saves() {
    let two = cut_params(&[AGENT, OTHER]);
    let mut release = two.clone();
    release["holder"] = json!("02020202020202020202020202020202");
    for (step, method, request, reply, earlier) in [
        (
            "activated",
            "agent_data.activate",
            two.clone(),
            json!({}),
            json!({"agent_data.import":{"request":two,"reply":{"items":[]}}}),
        ),
        (
            "released",
            "agent_data.release",
            release,
            json!({"enforced":false}),
            json!({"agent_data.prepare":{"request":two,"reply":{"items":[],"external":[]}}}),
        ),
        (
            "aborted",
            "agent_data.abort",
            two.clone(),
            json!({}),
            json!({"agent_data.import":{"request":two,"reply":{"items":[]}}}),
        ),
    ] {
        let mut replies = earlier;
        replies[method] = json!({"request":request,"reply":reply});
        let retained = two_agent_cut(step, replies.clone());
        let cleared = json!({"step":step,"refs":null,"payloads":{},"replies":replies});
        let omitted = edit(cleared.clone(), |c| {
            c.as_object_mut().unwrap().remove("refs");
        });
        for (shape, row) in [
            ("retained", retained),
            ("null", cleared.clone()),
            ("omitted", omitted),
        ] {
            for version in [1, 2] {
                let name = format!("{step} {shape} v{version}");
                let scratch = Scratch::new();
                let door = Arc::new(FakeDoor::default());
                let planes = durable_planes(&scratch, &door);
                let path = planes.agent_data.path.as_ref().unwrap().clone();
                let original = bytes(&json!({"format_version":version,"cuts":{(CUT):row.clone()}}));
                std::fs::write(&path, &original).unwrap();
                assert_eq!(
                    call(&planes, "agent_data.status", two.clone()).await,
                    json!({"step":step}),
                    "{name}"
                );
                assert_eq!(
                    call(&planes, method, request.clone()).await,
                    reply,
                    "{name}"
                );
                assert_eq!(std::fs::read(&path).unwrap(), original, "{name}");
                // A later save of another cut keeps the row as it was; only
                // an omitted refs is written as null.
                let mut other = params();
                other["cutId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
                call(&planes, "agent_data.abort", other).await;
                let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                let expected = if shape == "omitted" {
                    cleared.clone()
                } else {
                    row.clone()
                };
                assert_eq!(saved["format_version"], 2, "{name}");
                assert_eq!(saved["cuts"][CUT], expected, "{name}");
                assert!(saved.get("last").is_none(), "{name}");
                assert!(door.calls.lock().unwrap().is_empty(), "{name}");

                let mut later = params();
                let import_cut = "cccccccccccccccccccccccccccccccc";
                later["cutId"] = json!(import_cut);
                door.sealed
                    .lock()
                    .unwrap()
                    .insert(import_cut.into(), json!([]));
                call(&planes, "agent_data.import", later).await;
                let migrated = std::fs::read(&path).unwrap();
                let saved: Value = serde_json::from_slice(&migrated).unwrap();
                assert_eq!(saved["format_version"], 3, "{name}");
                assert_eq!(saved["cuts"][CUT], expected, "{name}");
                assert_eq!(saved["activated"], json!({}), "{name}");
                assert!(saved.get("last").is_none(), "{name}");
                assert_eq!(door.calls.lock().unwrap().len(), 1, "{name}");
                door.calls.lock().unwrap().clear();
                for agent in [AGENT, OTHER] {
                    assert!(planes.private_content.export_agent(agent).is_empty());
                }
                drop(planes);
                let reopened = durable_planes(&scratch, &door);
                assert_eq!(
                    call(&reopened, method, request.clone()).await,
                    reply,
                    "{name}"
                );
                assert_eq!(
                    call(&reopened, "agent_data.diverged", two.clone()).await,
                    json!({"refs":[{"state":"at_cut"},{"state":"at_cut"}]}),
                    "{name}"
                );
                for agent in [AGENT, OTHER] {
                    assert!(reopened.private_content.export_agent(agent).is_empty());
                }
                assert_eq!(std::fs::read(&path).unwrap(), migrated, "{name}");
                assert!(door.calls.lock().unwrap().is_empty(), "{name}");
            }
        }
    }
}

#[tokio::test]
async fn a_whitespace_only_owner_round_trips_and_authorizes_no_other_owner() {
    let scratch = Scratch::new();
    let path = scratch.0.join("cuts.json");
    let blank = cut_params(&[" "]);
    let prepared = json!({
        "step":"prepared","refs":blank["refs"],
        "payloads":{" ":payload(" ", json!([]))},
        "replies":{"agent_data.prepare":{"request":blank,"reply":{"items":[],"external":[]}}},
    });
    std::fs::write(&path, bytes(&v2(prepared.clone()))).unwrap();
    let door = Arc::new(FakeDoor::default());
    let planes = durable(&door, &path);
    assert_eq!(
        call(&planes, "agent_data.status", blank.clone()).await,
        json!({"step":"prepared"})
    );
    assert_eq!(
        call(&planes, "agent_data.prepare", blank.clone()).await,
        json!({"items":[],"external":[]})
    );
    // Owners are compared exactly: neither a longer blank nor another agent
    // is the prepared owner.
    let (_, e) = wire(
        &planes,
        facts("entorhinal"),
        json!({"method":"agent_data.prepare","params":cut_params(&["  "])}),
    )
    .await;
    assert_eq!(e["code"], "id_reused");
    for owner in ["  ", AGENT] {
        let (_, e) = wire(
            &planes,
            facts("entorhinal"),
            json!({"method":"agent_data.export","params":cut_params(&[owner])}),
        )
        .await;
        assert_eq!(e["code"], "invalid_state", "{owner:?}");
    }
    let mut other = params();
    other["cutId"] = json!("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
    call(&planes, "agent_data.abort", other).await;
    let saved: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["cuts"][CUT], prepared);
    assert!(door.calls.lock().unwrap().is_empty());
}
