use std::fs;

use super::*;

#[test]
fn append_and_compaction_preserve_call_record_bytes() {
    let scratch = cortexkit_test_support::ScratchDir::new("call-record-wire-bytes");
    let path = scratch.path().join(CALL_RECORD_FILE);
    let calls = CallRecords::open(Box::new(FilesystemCallRecordStorage::new(&path)), 0);
    let scope = |owner: &str| ScopeIdentity {
        owner: owner.to_owned(),
        reference: "fixture".into(),
        scope_epoch: 0,
    };
    let begin = |key, owner, now| {
        let Begin::Execute(ticket) = calls.begin_attributed(
            "reserved:runner",
            key,
            "test",
            Some(scope(owner)),
            CallOriginRecord::OriginInvalid,
            now,
        ) else {
            panic!("a new call should start");
        };
        ticket
    };
    let refused = begin("d", "reserved:prefrontal", 10);
    let _running_c = begin("c", "reserved:prefrontal-core", 11);
    let replied = begin("b", "reserved:prefrontal-core", 12);
    let _running_a = begin("a", "reserved:prefrontal", 12);
    calls.settle(
        refused,
        Settlement {
            state: CallState::Refused,
            outcome: Some("refused".into()),
            refusal_reason: Some("not_started".into()),
            effect_status: None,
            posts_returned: None,
            ask_id: None,
            reply: None,
        },
        13,
    );
    calls.settle(
        replied,
        Settlement {
            state: CallState::Replied,
            outcome: Some("ok".into()),
            refusal_reason: None,
            effect_status: Some("posted".into()),
            posts_returned: Some(0),
            ask_id: None,
            reply: None,
        },
        14,
    );
    let _held_e = begin("e", "reserved:prefrontal", 15);
    calls
        .hold_consent("reserved:runner", "e", "fixture-card", 16)
        .unwrap();

    let header = r#"{"format":"call-records","version":7}"#;
    let d_start = r#"{"principal":"reserved:runner","call_key":"d","scope":{"owner":"reserved:prefrontal","ref":"fixture","scope_epoch":0},"state":"started","outcome":null,"refusal_reason":null,"effect_status":null,"posts_returned":null,"origin":{"status":"origin_invalid"},"started_at_ms":10,"settled_at_ms":null}"#;
    let c_start = r#"{"principal":"reserved:runner","call_key":"c","scope":{"owner":"reserved:prefrontal-core","ref":"fixture","scope_epoch":0},"state":"started","outcome":null,"refusal_reason":null,"effect_status":null,"posts_returned":null,"origin":{"status":"origin_invalid"},"started_at_ms":11,"settled_at_ms":null}"#;
    let b_start = r#"{"principal":"reserved:runner","call_key":"b","scope":{"owner":"reserved:prefrontal-core","ref":"fixture","scope_epoch":0},"state":"started","outcome":null,"refusal_reason":null,"effect_status":null,"posts_returned":null,"origin":{"status":"origin_invalid"},"started_at_ms":12,"settled_at_ms":null}"#;
    let a_start = r#"{"principal":"reserved:runner","call_key":"a","scope":{"owner":"reserved:prefrontal","ref":"fixture","scope_epoch":0},"state":"started","outcome":null,"refusal_reason":null,"effect_status":null,"posts_returned":null,"origin":{"status":"origin_invalid"},"started_at_ms":12,"settled_at_ms":null}"#;
    let d_end = r#"{"principal":"reserved:runner","call_key":"d","scope":{"owner":"reserved:prefrontal","ref":"fixture","scope_epoch":0},"state":"refused","outcome":"refused","refusal_reason":"not_started","effect_status":null,"posts_returned":null,"origin":{"status":"origin_invalid"},"started_at_ms":10,"settled_at_ms":13}"#;
    let b_end = r#"{"principal":"reserved:runner","call_key":"b","scope":{"owner":"reserved:prefrontal-core","ref":"fixture","scope_epoch":0},"state":"replied","outcome":"ok","refusal_reason":null,"effect_status":"posted","posts_returned":0,"origin":{"status":"origin_invalid"},"started_at_ms":12,"settled_at_ms":14}"#;
    let e_start = r#"{"principal":"reserved:runner","call_key":"e","scope":{"owner":"reserved:prefrontal","ref":"fixture","scope_epoch":0},"state":"started","outcome":null,"refusal_reason":null,"effect_status":null,"posts_returned":null,"origin":{"status":"origin_invalid"},"started_at_ms":15,"settled_at_ms":null}"#;
    let e_held = r#"{"principal":"reserved:runner","call_key":"e","scope":{"owner":"reserved:prefrontal","ref":"fixture","scope_epoch":0},"state":"asked","outcome":"consent_pending","refusal_reason":null,"effect_status":null,"posts_returned":null,"origin":{"status":"origin_invalid"},"started_at_ms":15,"settled_at_ms":null,"handoff":{"scope":{"owner":"reserved:prefrontal","ref":"fixture","scope_epoch":0},"phase":{"state":"pending"},"consent":"fixture-card"}}"#;
    let appended = [
        header, d_start, c_start, b_start, a_start, d_end, b_end, e_start, e_held, "",
    ]
    .join("\n");
    assert_eq!(fs::read(&path).unwrap(), appended.as_bytes());

    calls.compact_with(&mut calls.lock(), None).unwrap();
    let compacted = [header, d_end, c_start, a_start, b_end, e_held, ""].join("\n");
    assert_eq!(fs::read(&path).unwrap(), compacted.as_bytes());
}

#[test]
fn call_row_layout_stays_small_without_process_local_data() {
    let slot = std::mem::size_of::<(Key, Entry)>();
    let local = std::mem::size_of::<Local>();
    eprintln!(
        "call table slot: {slot}; slot with replay payload: {}",
        slot + local
    );
    assert!(slot <= 128);
    assert!(local <= 160);
}
