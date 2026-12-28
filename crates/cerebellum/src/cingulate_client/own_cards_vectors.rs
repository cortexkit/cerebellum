//! Approvals' recorded calls for a module that reads its own cards without a
//! session (`tests/vectors/consent-own-cards-v1`), checked byte for byte and
//! against what this client sends and reads.

use serde_json::{json, Value};

use super::wire::{self, AnswersPage, CardState, Execution, ExecutionReason, Record};

const VECTORS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/vectors");

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}

/// The steps of one recorded case.
pub(crate) fn steps(case: &str) -> Vec<Value> {
    let path = format!("{VECTORS}/consent-own-cards-v1/{case}.json");
    let recorded: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    recorded["steps"].as_array().unwrap().clone()
}

/// The reply to the module's own `method` in one recorded case.
pub(crate) fn module_reply(case: &str, method: &str) -> Value {
    steps(case)
        .into_iter()
        .find(|step| step["route"] == "module" && step["request"]["method"] == method)
        .unwrap_or_else(|| panic!("{case} has no {method}"))["reply"]["result"]
        .clone()
}

#[test]
fn the_samples_are_the_ones_approvals_published() {
    for (folder, manifest) in [
        (
            "consent-own-cards-v1",
            "c146bfa38ae919c2e632c17872a8b562c65f40b3e3fd4e65ae3222a5a2e22fd1",
        ),
        (
            "card-settled-v1.1",
            "93f54e2c771ff43dcda039481a47c9861f0f3a1315c954cff5a16edca893d769",
        ),
    ] {
        let directory = std::path::Path::new(VECTORS).join(folder);
        let sums = std::fs::read(directory.join("SHA256SUMS")).unwrap();
        assert_eq!(sha256_hex(&sums), manifest, "{folder}");
        let mut listed = Vec::new();
        for line in String::from_utf8(sums).unwrap().lines() {
            let (expected, name) = line.split_once("  ").unwrap();
            let bytes = std::fs::read(directory.join(name)).unwrap();
            assert_eq!(sha256_hex(&bytes), expected, "{folder}/{name}");
            listed.push(name.to_owned());
        }
        let mut present: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name != "SHA256SUMS")
            .collect();
        present.sort();
        listed.sort();
        assert_eq!(present, listed, "{folder}");
    }
}

#[test]
fn the_module_sends_what_approvals_recorded() {
    let sent = [
        (wire::CONSENT_ANSWERS, wire::own_answers_params(0)),
        (
            wire::CONSENT_REPORT_EXECUTION,
            wire::report_execution_with_reason(
                "el_1",
                Execution::ApprovedNotExecuted,
                Some(ExecutionReason::NobodyWaits),
            ),
        ),
        (wire::CONSENT_ACK, wire::own_ack_params(1)),
        (wire::CONSENT_ANSWERS, wire::own_answers_params(1)),
    ];
    let recorded: Vec<_> = steps("late-yes")
        .into_iter()
        .filter(|step| step["route"] == "module")
        .map(|step| step["request"].clone())
        .collect();
    let sent: Vec<_> = sent
        .into_iter()
        .map(|(method, params)| json!({"method": method, "params": params}))
        .collect();
    assert_eq!(sent, recorded);

    for (method, step) in [(wire::CONSENT_GET, 2), (wire::CONSENT_WITHDRAW, 3)] {
        let step = &steps("by-id")[step];
        assert_eq!(step["route"], "module");
        assert_eq!(
            step["request"],
            json!({"method": method, "params": wire::id_params("el_1")})
        );
    }
}

#[test]
fn the_late_yes_reads_as_an_answer_to_our_card() {
    let page = AnswersPage::parse(&module_reply("late-yes", wire::CONSENT_ANSWERS)).unwrap();
    assert_eq!((page.cursor, page.continuation, page.unread), (1, None, 0));
    let [record] = &page.records[..] else {
        panic!("one answer was recorded: {page:?}");
    };
    assert_eq!(record.elicitation_id, "el_1");
    assert_eq!(record.state, CardState::Answered);
    assert_eq!(record.answered_choice_id.as_deref(), Some("allow_always"));

    let withdrawn = Record::parse(module_reply("by-id", wire::CONSENT_WITHDRAW)).unwrap();
    assert_eq!(withdrawn.state, CardState::Withdrawn);
}

/// Without the marker Approvals hides the answers that the sessions wait for,
/// and only the plain `true` on the module's own route shows them.
#[test]
fn an_unmarked_question_shows_none_of_the_sessions_answers() {
    let steps = steps("limits");
    let asked = |route: &str, params: Value| {
        steps
            .iter()
            .find(|step| step["route"] == route && step["request"]["params"] == params)
            .unwrap()["reply"]
            .clone()
    };
    assert_eq!(
        asked("module", wire::answers_params(0))["result"]["records"],
        json!([])
    );
    assert_eq!(
        asked("session", wire::own_answers_params(0))["code"],
        "elicitation_requester_refused"
    );
    assert_eq!(
        asked("other_module", wire::own_answers_params(0))["result"]["records"],
        json!([])
    );
}
