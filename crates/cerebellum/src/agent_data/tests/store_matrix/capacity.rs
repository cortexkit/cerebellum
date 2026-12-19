use super::*;
use cerebellum_core::format_floor::{read_floors, FormatFloor};

const LIMIT: usize = 16 * 1024 * 1024;
const THIRD: &str = "cccccccccccccccccccccccccccccccc";
const FOURTH: &str = "dddddddddddddddddddddddddddddddd";

fn len(value: &Value) -> usize {
    serde_json::to_vec(value).unwrap().len()
}

fn write(path: &Path, image: &Value) -> Vec<u8> {
    let bytes = serde_json::to_vec(image).unwrap();
    assert!(bytes.len() <= LIMIT);
    fs::write(path, &bytes).unwrap();
    bytes
}

fn finished_abort(input: &Value) -> Value {
    json!({"step":"aborted","refs":null,"payloads":{},"replies":{
        "agent_data.abort":{"request":input,"reply":{}}
    }})
}

fn add_padding(image: &mut Value, padding: &str) {
    if image.get("last").is_none() {
        image["last"] = json!({});
    }
    image["last"][padding] = json!([]);
}

fn padding(candidate: &Value, size: usize) -> String {
    let mut candidate = candidate.clone();
    add_padding(&mut candidate, "z");
    "z".repeat(1 + size - len(&candidate))
}

// Measure gross growth without dropping the pending import's refs, payloads,
// or proof. Finalization may need a new last map and every permanent category.
fn finish_space(id: &str, cut: &Value) -> usize {
    let import = &cut["replies"]["agent_data.import"]["request"];
    let mut activated = cut.clone();
    activated["step"] = json!("activated");
    activated["replies"]["agent_data.activate"] = json!({"request":import,"reply":{}});
    let mut aborted = cut.clone();
    let mut abort = json!({"cutId":id,"refs":import["refs"]});
    abort["sourceCutId"] = json!(id);
    aborted["replies"]["agent_data.abort"] = json!({"request":abort,"reply":{}});

    let payloads = cut["payloads"].as_object().unwrap();
    let full = json!([
        "person_browser",
        "desktop_app",
        "signed_in_site",
        "unattributed"
    ]);
    let mut labels = 0;
    if !payloads.is_empty() {
        labels += len(&json!({"cuts":{},"last":{}})) - len(&json!({"cuts":{}}));
    }
    for (owner, payload) in payloads {
        let entry = len(&json!({(owner):full})) - len(&json!({})) + 1;
        labels += entry;
        if payload["sources"] != json!([]) {
            labels += entry;
        }
    }
    (len(&activated) - len(cut) + labels).max(len(&aborted) - len(cut))
}

fn reserve(image: &Value) -> usize {
    let v2 = image["format_version"] == 2;
    let mut bytes = if v2 { r#","activated":{}"#.len() } else { 0 };
    for (id, row) in image["cuts"].as_object().unwrap() {
        if row["step"] == "imported" {
            bytes += finish_space(id, row);
            if v2 {
                bytes += r#","stage":{"legacy_applied":true}"#.len();
            }
        }
    }
    bytes
}

#[tokio::test]
async fn source_capacity_refusals_precede_snapshot_save_and_upload() {
    let door = Arc::new(FakeDoor::default());
    let now = crate::wall_clock_ms();
    let sample = Scratch::new();
    let source = durable_planes(&sample, &door);
    empty_cut(&door, SECOND);
    let other = request(SECOND, OTHER);
    call(&source, "agent_data.import", other).await;
    seed(&source, AGENT, Source::DesktopApp).await;
    let sample_path = checkpoint(&source);
    let parked = image(&sample_path);
    call(&source, "agent_data.prepare", params()).await;
    let prepared = image(&sample_path);
    call(&source, "agent_data.export", params()).await;
    let exported = image(&sample_path);
    drop(source);

    let mut snapshot = parked.clone();
    snapshot["cuts"][CUT] = prepared["cuts"][CUT].clone();
    snapshot["cuts"][CUT]["step"] = json!("none");
    snapshot["cuts"][CUT]["replies"] = json!({});
    let room = LIMIT - reserve(&parked);
    let pad = padding(&snapshot, room);
    add_padding(&mut snapshot, &pad);
    assert_eq!(len(&snapshot), room);
    assert!(len(&prepared) > len(&parked));

    let mut before_prepare = parked;
    add_padding(&mut before_prepare, &pad);
    let home = Scratch::new();
    let source = open(&home, &door, now);
    seed(&source, AGENT, Source::DesktopApp).await;
    let path = checkpoint(&source);
    let bytes = materialize(&path, &before_prepare, 3);
    let floor = fs::read(named_floor(&path)).unwrap();
    let mut would_prepare = prepared.clone();
    add_padding(&mut would_prepare, &pad);
    assert!(len(&would_prepare) > room);
    door.calls.lock().unwrap().clear();
    refused_for_space(&source, Op::Prepare, params(), &bytes).await;
    assert_eq!(fs::read(named_floor(&path)).unwrap(), floor);
    assert_no_door(&door);

    let home = Scratch::new();
    let source = open(&home, &door, now);
    let path = checkpoint(&source);
    let mut added = prepared.clone();
    let intervening_abort = request(THIRD, OTHER);
    added["cuts"][THIRD] = finished_abort(&intervening_abort);
    let pad = padding(&added, room);
    let mut before_abort = prepared;
    add_padding(&mut before_abort, &pad);
    materialize(&path, &before_abort, 3);
    call(&source, "agent_data.abort", intervening_abort).await;
    let after_abort = fs::read(&path).unwrap();
    assert_eq!(after_abort.len(), room);
    let mut would_export = exported;
    would_export["cuts"][THIRD] = added["cuts"][THIRD].clone();
    add_padding(&mut would_export, &pad);
    assert!(len(&would_export) > room);
    refused_for_space(&source, Op::Export, params(), &after_abort).await;
    assert_eq!(fs::read(named_floor(&path)).unwrap(), floor);
    assert_no_door(&door);
}

fn legacy(id: &str, owner: &str, categories: Value) -> Value {
    let request = request(id, owner);
    json!({"step":"imported","refs":request["refs"],
        "payloads":{(owner):{"v":1,"agent_id":owner,"sources":categories}},
        "replies":{"agent_data.import":{"request":request,"reply":{"items":[]}}}
    })
}

#[tokio::test]
async fn migration_reserves_legacy_envelopes_and_full_v2_still_allows_legacy_abort() {
    for full in [false, true] {
        let door = Arc::new(FakeDoor::default());
        let now = crate::wall_clock_ms();
        let home = Scratch::new();
        let receiver = open(&home, &door, now);
        let wide = "legacy\"\\owner".repeat(128);
        seed(&receiver, &wide, Source::DesktopApp).await;
        let marks = fs::read(marks_path(&home)).unwrap();
        let initial = json!({"format_version":2,"cuts":{
            (CUT):legacy(CUT, &wide, json!(["desktop_app"])),
            (SECOND):legacy(SECOND, AGENT, json!([])),
            (THIRD):legacy(THIRD, OTHER, json!([])),
        }});
        let path = checkpoint(&receiver);
        let input = request(CUT, &wide);
        if full {
            let pad = padding(&initial, LIMIT);
            let mut initial = initial;
            add_padding(&mut initial, &pad);
            let before = materialize(&path, &initial, 3);
            assert_eq!(before.len(), LIMIT);
            assert_eq!(
                call(&receiver, "agent_data.status", input.clone()).await,
                json!({"step":"imported"})
            );
            refused_for_space(&receiver, Op::Activate, input.clone(), &before).await;
            assert_no_door(&door);
            call(&receiver, "agent_data.abort", input).await;
            let saved = image(&path);
            assert_eq!(saved["format_version"], 2);
            assert_eq!(saved["cuts"][CUT]["step"], "aborted");
            for other in [SECOND, THIRD] {
                assert_eq!(saved["cuts"][other], initial["cuts"][other]);
            }
        } else {
            let abort = request(FOURTH, "unrelated");
            let mut candidate = initial.clone();
            candidate["cuts"][FOURTH] = finished_abort(&abort);
            let room = LIMIT - reserve(&candidate);
            let pad = padding(&candidate, room);
            let mut initial = initial;
            add_padding(&mut initial, &pad);
            materialize(&path, &initial, 2);
            call(&receiver, "agent_data.abort", abort).await;
            assert_eq!(fs::metadata(&path).unwrap().len() as usize, room);
            let saved = image(&path);
            assert_eq!(saved["format_version"], 2);
            for legacy in [CUT, SECOND, THIRD] {
                assert_eq!(saved["cuts"][legacy], initial["cuts"][legacy]);
            }
        }
        receiver.private_content.shut_down_cleanly_at(now);
        drop(receiver);
        let receiver = open(&home, &door, now);
        let floor = read_floors(&named_floor(&path)).unwrap();
        assert_eq!(floor["agent-data-cuts"], if full { 3 } else { 2 });
        if full {
            assert_eq!(
                call(&receiver, "agent_data.status", request(CUT, &wide)).await,
                json!({"step":"aborted"})
            );
            empty_cut(&door, FOURTH);
            call(&receiver, "agent_data.import", request(FOURTH, OTHER)).await;
        } else {
            call(&receiver, "agent_data.activate", request(CUT, &wide)).await;
        }
        assert_eq!(
            read_floors(&named_floor(&path)).unwrap()["agent-data-cuts"],
            3
        );
        let saved = image(&path);
        assert_eq!(saved["format_version"], 3);
        assert_eq!(
            saved["activated"],
            if full {
                json!({})
            } else {
                json!({(&wide):["desktop_app"]})
            }
        );
        for id in [SECOND, THIRD] {
            assert_eq!(saved["cuts"][id]["stage"], json!({"legacy_applied":true}));
        }
        assert!(fs::metadata(&path).unwrap().len() as usize <= LIMIT);
        assert_eq!(fs::read(marks_path(&home)).unwrap(), marks);
        assert_eq!(
            answer_for(&receiver, &wide)["sources"],
            json!(["desktop_app"])
        );
    }
}

fn named_floor(path: &Path) -> PathBuf {
    path.with_file_name(FORMAT_FLOOR_FILE)
}

fn materialize(path: &Path, image: &Value, floor: u64) -> Vec<u8> {
    FormatFloor::at(named_floor(path))
        .raise(DurableFormat::new("agent-data-cuts", floor))
        .unwrap();
    write(path, image)
}

fn empty_cut(door: &FakeDoor, cut: &str) {
    door.sealed.lock().unwrap().insert(cut.into(), json!([]));
}

async fn refused_for_space(receiver: &Planes, op: Op, args: Value, before: &[u8]) {
    let refusal = refused(receiver, op, args).await;
    assert_eq!(refusal.code, RefusalCode::Unavailable);
    assert!(
        refusal.message.contains("size limit with reserved space"),
        "{refusal:?}"
    );
    assert!(
        fs::read(checkpoint(receiver)).unwrap() == before,
        "capacity refusal wrote the checkpoint"
    );
}

#[tokio::test]
async fn import_and_abort_at_the_last_byte_preserve_space_for_other_parked_cuts() {
    let home = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    empty_cut(&door, SECOND);
    let input = publish(&door, &[AGENT]).await;
    let now = crate::wall_clock_ms();
    let parked = request(SECOND, "quoted\"\\owner");
    let template = durable_planes(&home, &door);
    let path = checkpoint(&template);
    call(&template, "agent_data.import", parked.clone()).await;
    let one_parked = image(&path);
    call(&template, "agent_data.import", input.clone()).await;
    let both_parked = image(&path);
    call(&template, "agent_data.abort", input.clone()).await;
    let aborted = image(&path);
    drop(template);

    for (op, prior, candidate) in [
        (Op::Import, &one_parked, &both_parked),
        (Op::Abort, &both_parked, &aborted),
    ] {
        let room = LIMIT - reserve(candidate);
        for extra in [0, 1] {
            let home = Scratch::new();
            let receiver = open(&home, &door, now);
            seed(&receiver, AGENT, Source::DesktopApp).await;
            let marks = fs::read(marks_path(&home)).unwrap();
            let path = checkpoint(&receiver);
            let pad = padding(candidate, room + extra);
            let mut initial = prior.clone();
            add_padding(&mut initial, &pad);
            let before = materialize(&path, &initial, 3);
            let mut expected = candidate.clone();
            add_padding(&mut expected, &pad);
            assert_eq!(len(&expected), room + extra);
            if extra == 1 {
                refused_for_space(&receiver, op, input.clone(), &before).await;
            } else {
                call(&receiver, op.method(), input.clone()).await;
                assert_eq!(fs::metadata(&path).unwrap().len() as usize, room);
                assert!(image(&path) == expected, "wrong candidate at the boundary");
                assert_eq!(
                    answer_for(&receiver, AGENT)["sources"],
                    json!(["desktop_app"])
                );
                receiver.private_content.shut_down_cleanly_at(now);
                drop(receiver);
                let receiver = open(&home, &door, now);
                call(&receiver, "agent_data.abort", parked.clone()).await;
                let after_abort = fs::read(&path).unwrap();
                assert!(after_abort.len() <= LIMIT);
                let oversized = request(THIRD, &"x".repeat(4096));
                refused_for_space(&receiver, Op::Abort, oversized, &after_abort).await;
                if op == Op::Import {
                    call(&receiver, "agent_data.activate", input.clone()).await;
                    assert_eq!(
                        answer_for(&receiver, AGENT)["sources"],
                        json!(["person_browser", "desktop_app"])
                    );
                }
                assert!(fs::metadata(&path).unwrap().len() as usize <= LIMIT);
            }
            assert!(fs::read(marks_path(&home)).unwrap() == marks);
        }
    }
}
