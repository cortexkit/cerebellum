//! Approvals' published `answer-uptime/v1` samples, read the way the consent
//! desk reads Cingulate's replies.
//!
//! The sample set is copied unchanged under `resources/answer-uptime-v1/`, and
//! its README says what each file holds. In it the paired phone, the paired
//! Desktop and the local Desktop answer cards `el_1`, `el_2` and `el_3` at
//! host uptimes of 123, 456 and 789 whole milliseconds. Requester replies
//! carry that reading as `answered_uptime_ms`; operator replies never do.

use std::collections::BTreeSet;

use sha2::{Digest, Sha256};

use super::*;
use crate::cingulate_client::features::{from_catalog, test_answer_uptime, CingulateFeatures};
use crate::cingulate_client::wire::{AnswersPage, CardState};

const SAMPLES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/resources/answer-uptime-v1");

/// The digest of the published `SHA256SUMS`, as Approvals announced it.
const PUBLISHED_SUMS_SHA256: &str =
    "1e363e39b3825a1a3db9193a2121ee83df9c9775964de38712258f7a23e77103";

/// The arrival reading stamped on records read outside a desk.
const ARRIVAL_NS: u64 = 5_000_000_000;

fn sample(name: &str) -> Vec<u8> {
    let path = std::path::Path::new(SAMPLES).join(name);
    std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

fn sample_json(name: &str) -> Value {
    serde_json::from_slice(&sample(name)).unwrap_or_else(|error| panic!("{name}: {error}"))
}

#[test]
fn copied_answer_uptime_samples_match_their_published_checksums() {
    let sums = sample("SHA256SUMS");
    assert_eq!(
        format!("{:x}", Sha256::digest(&sums)),
        PUBLISHED_SUMS_SHA256,
        "SHA256SUMS differs from the published set"
    );
    let mut listed = BTreeSet::new();
    for line in String::from_utf8(sums).unwrap().lines() {
        let (digest, name) = line
            .split_once("  ")
            .unwrap_or_else(|| panic!("not a shasum line: {line:?}"));
        assert_eq!(
            format!("{:x}", Sha256::digest(sample(name))),
            digest,
            "{name}"
        );
        assert!(listed.insert(name.to_string()), "{name} is listed twice");
    }
    // Every copied file other than the sums themselves is covered, so a file
    // added to the directory cannot sit there unchecked.
    let copied: BTreeSet<String> = std::fs::read_dir(SAMPLES)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "SHA256SUMS")
        .collect();
    assert_eq!(copied, listed);
}

// ---------------------------------------------------------------------------
// Reading replies the desk's way
// ---------------------------------------------------------------------------

/// A reply file's body as `CingulateRoute::call` hands it to the desk: the
/// `result` member of the response frame, taken by `wire::result_of`.
fn result(name: &str) -> Value {
    wire::result_of(&sample(name)).unwrap_or_else(|| panic!("{name}: no result member"))
}

/// A single-record reply read as `DeskSession::record` reads every get,
/// await and withdraw reply.
fn read_record(name: &str, features: Option<CingulateFeatures>) -> Record {
    Record::parse(result(name))
        .unwrap_or_else(|| panic!("{name}: not a record"))
        .received_at(Some(ARRIVAL_NS), features)
}

/// An answers-feed page read as `DeskSession::drain_answers_with_ability`
/// reads one: every record gets the page's single arrival reading.
fn read_page(name: &str, features: Option<CingulateFeatures>) -> Vec<Record> {
    let raw = result(name);
    let page = AnswersPage::parse(&raw).unwrap_or_else(|| panic!("{name}: not a page"));
    assert_eq!(
        page.records.len(),
        raw["records"].as_array().unwrap().len(),
        "{name}: a record did not parse"
    );
    page.records
        .into_iter()
        .map(|record| record.received_at(Some(ARRIVAL_NS), features))
        .collect()
}

/// A single-record reply read by a real desk session, through a scripted
/// route that reports `features`. Get, await and withdraw replies all pass
/// through the same `DeskSession::record`, so await replies are served here
/// as the reply to a `consent.get`.
async fn desk_read(
    name: &str,
    method: &'static str,
    features: Option<CingulateFeatures>,
) -> Record {
    let cingulate = ScriptedCingulate::new();
    cingulate.report_features(features);
    let body = result(name);
    let id = body["elicitation_id"].as_str().unwrap().to_string();
    cingulate.then(method, Reply::Result(body));
    let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
    let (live, _) = live_call("sc_head_alf");
    let mut session = desk.session(&live).await.unwrap();
    let record = if method == wire::CONSENT_WITHDRAW {
        session.withdraw(&id).await
    } else {
        session.get(&id).await
    }
    .unwrap_or_else(|ending| panic!("{name}: {ending:?}"));
    assert_eq!(cingulate.methods(), [method], "{name}");
    record
}

/// How a requester reply file is shaped.
#[derive(Clone, Copy)]
enum Body {
    /// One record, read by the desk with this method.
    Single(&'static str),
    /// An answers-feed page.
    Page,
}

/// What one record in a requester reply must read as.
struct Want {
    id: &'static str,
    state: CardState,
    choice: Option<&'static str>,
    /// The uptime the sample carries; `None` when it carries none.
    uptime: Option<u64>,
}

fn answered(id: &'static str, uptime: Option<u64>) -> Want {
    Want {
        id,
        state: CardState::Answered,
        choice: Some("allow_once"),
        uptime,
    }
}

fn unanswered(id: &'static str, state: CardState) -> Want {
    Want {
        id,
        state,
        choice: None,
        uptime: None,
    }
}

/// Every requester reply in the set, with the records it holds.
fn requester_samples() -> Vec<(String, Body, Vec<Want>)> {
    let mut samples = Vec::new();
    for (device, id, uptime) in [
        ("phone", "el_1", 123),
        ("paired-desktop", "el_2", 456),
        ("local-desktop", "el_3", 789),
    ] {
        for (read, body) in [
            ("get", Body::Single(wire::CONSENT_GET)),
            ("await", Body::Single(wire::CONSENT_GET)),
            ("answers", Body::Page),
        ] {
            samples.push((
                format!("{device}-requester-{read}-reply.json"),
                body,
                vec![answered(id, Some(uptime))],
            ));
        }
    }
    let single = Body::Single(wire::CONSENT_GET);
    samples.extend([
        (
            "core-outcomes-reply.json".to_string(),
            Body::Page,
            vec![
                answered("el_1", Some(123)),
                answered("el_2", Some(456)),
                answered("el_3", Some(789)),
            ],
        ),
        (
            "repeat-requester-get-reply.json".into(),
            single,
            vec![answered("el_1", Some(123))],
        ),
        (
            "conflict-requester-get-reply.json".into(),
            single,
            vec![answered("el_1", Some(123))],
        ),
        (
            "expired-requester-get-reply.json".into(),
            single,
            vec![unanswered("el_4", CardState::Expired)],
        ),
        (
            "withdrawn-withdraw-reply.json".into(),
            Body::Single(wire::CONSENT_WITHDRAW),
            vec![unanswered("el_5", CardState::Withdrawn)],
        ),
        (
            "withdrawn-requester-get-reply.json".into(),
            single,
            vec![unanswered("el_5", CardState::Withdrawn)],
        ),
        (
            "historical-requester-get-reply.json".into(),
            single,
            vec![answered("el_6", None)],
        ),
    ]);
    samples
}

/// Read every requester reply under `features`, check each record against
/// its expectation (uptime only when `uptime_on`), and return the records by
/// file. Single records are also read by a real desk session, which must agree.
async fn read_requester_samples(
    features: Option<CingulateFeatures>,
    uptime_on: bool,
) -> Vec<(String, Vec<Record>)> {
    let mut read = Vec::new();
    for (name, body, wants) in requester_samples() {
        let records = match body {
            Body::Single(method) => {
                let record = read_record(&name, features);
                let desk = desk_read(&name, method, features).await;
                assert_eq!(desk.raw, record.raw, "{name}");
                assert_eq!(desk.state, record.state, "{name}");
                assert_eq!(desk.answered_choice_id, record.answered_choice_id, "{name}");
                assert_eq!(
                    desk.answered_uptime_ms(),
                    record.answered_uptime_ms(),
                    "{name}: the desk read a different uptime"
                );
                vec![record]
            }
            Body::Page => read_page(&name, features),
        };
        assert_eq!(records.len(), wants.len(), "{name}");
        for (record, want) in records.iter().zip(&wants) {
            assert_eq!(record.elicitation_id, want.id, "{name}");
            assert_eq!(record.state, want.state, "{name} {}", want.id);
            assert_eq!(
                record.answered_choice_id.as_deref(),
                want.choice,
                "{name} {}",
                want.id
            );
            assert_eq!(
                record.raw.get("answered_uptime_ms").and_then(Value::as_u64),
                want.uptime,
                "{name} {}: the sample's own member",
                want.id
            );
            assert_eq!(
                record.answered_uptime_ms(),
                want.uptime.filter(|_| uptime_on),
                "{name} {}",
                want.id
            );
            assert_eq!(record.received_uptime_ns, Some(ARRIVAL_NS), "{name}");
        }
        read.push((name, records));
    }
    read
}

#[tokio::test]
async fn an_advertising_route_reads_each_devices_answer_uptime_from_every_requester_reply() {
    read_requester_samples(test_answer_uptime(), true).await;
}

#[tokio::test]
async fn without_the_capability_no_uptime_is_read_and_records_are_otherwise_identical() {
    let present = read_requester_samples(test_answer_uptime(), true).await;
    for features in [None, Some(CingulateFeatures::default())] {
        let absent = read_requester_samples(features, false).await;
        assert_eq!(absent.len(), present.len());
        for ((name, without), (_, with)) in absent.iter().zip(&present) {
            for (without, with) in without.iter().zip(with) {
                assert_eq!(without.answered_uptime_ms(), None, "{name} {features:?}");
                assert_eq!(without.elicitation_id, with.elicitation_id, "{name}");
                assert_eq!(without.state, with.state, "{name}");
                assert_eq!(
                    without.answered_choice_id, with.answered_choice_id,
                    "{name}"
                );
                assert_eq!(
                    without.raw.get("answered_at_ms"),
                    with.raw.get("answered_at_ms"),
                    "{name}"
                );
                assert_eq!(without.requester_ref, with.requester_ref, "{name}");
                assert_eq!(without.detached, with.detached, "{name}");
                assert_eq!(
                    without.received_uptime_ns, with.received_uptime_ns,
                    "{name}"
                );
                assert_eq!(without.raw, with.raw, "{name}");
            }
        }
    }
}

/// Every object key named like the answer uptime, in either spelling, with
/// its JSON pointer.
fn uptime_members(value: &Value, at: &str, found: &mut Vec<String>) {
    match value {
        Value::Object(object) => {
            for (key, member) in object {
                let path = format!("{at}/{key}");
                if key == "answered_uptime_ms" || key == "answeredUptimeMs" {
                    found.push(path.clone());
                }
                uptime_members(member, &path, found);
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                uptime_members(item, &format!("{at}/{index}"), found);
            }
        }
        _ => {}
    }
}

#[test]
fn operator_replies_carry_no_answer_uptime_in_either_spelling() {
    // The scan does find the member where the set carries it.
    let mut found = Vec::new();
    uptime_members(&sample_json("core-outcomes-reply.json"), "", &mut found);
    assert_eq!(found.len(), 3, "{found:?}");

    let mut operator = Vec::new();
    for device in ["phone", "paired-desktop", "local-desktop"] {
        operator.push(format!("{device}-answer-reply.json"));
        operator.push(format!("{device}-operator-get-reply.json"));
    }
    operator.extend([
        "repeat-answer-reply.json".to_string(),
        "conflict-answer-reply.json".into(),
        "expired-answer-reply.json".into(),
    ]);
    for name in operator {
        let reply = sample_json(&name);
        assert!(reply["result"].is_object(), "{name}: not a result reply");
        let mut found = Vec::new();
        uptime_members(&reply, "", &mut found);
        assert!(found.is_empty(), "{name}: {found:?}");
    }
}

#[test]
fn a_catalog_entry_providing_exactly_answer_uptime_turns_the_reader_on() {
    use subc_control::{CatalogEntry, ClientControlResponse};
    use subc_protocol::manifest::CapabilityDeclarations;
    let entry = CatalogEntry::new("cingulate", vec![], vec![]).with_capabilities(Some(
        CapabilityDeclarations {
            provides: vec!["answer-uptime/v1".into()],
            requires: vec![],
            must_never_reach: vec![],
        },
    ));
    let body = serde_json::to_vec(&ClientControlResponse::CatalogList {
        generation: 1,
        modules: vec![entry],
        subc_ops: vec![],
    })
    .unwrap();
    let features = from_catalog(&body);
    assert_eq!(features, test_answer_uptime());
    assert_eq!(
        read_record("phone-requester-get-reply.json", features).answered_uptime_ms(),
        Some(123)
    );
    assert_eq!(
        read_page("core-outcomes-reply.json", features)
            .iter()
            .map(Record::answered_uptime_ms)
            .collect::<Vec<_>>(),
        [Some(123), Some(456), Some(789)]
    );
}
