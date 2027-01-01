use super::*;
use crate::mail_address::batches::{Handoff, Item, Observation, Progress, Proposal, Scan, Scope};

const CHECK: u64 = 1_798_587_140_000;
const SCOPE: Scope = Scope {
    binding: [9; 32],
    revision: 9,
};

fn cases<const N: usize>(text: &str) -> [Value; N] {
    let rows: Vec<Value> = text
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    rows.try_into().unwrap()
}

fn commit<T>(update: Proposal<T>) -> (Progress, T) {
    let bytes = update.next().encode().unwrap();
    let persisted = Progress::decode(&bytes, SCOPE.binding).unwrap();
    let (progress, result) = update.publish();
    assert!(progress == persisted);
    (persisted, result)
}

fn mail(n: u8) -> Item {
    Item {
        identity: [n; 32],
        evidence: [n + 10; 32],
        received_at_ms: CHECK - 900_000,
    }
}

fn checked(at: u64, eligible: &[Item]) -> Observation<'_> {
    Observation::Complete(Scan {
        oldest_undecided: None,
        checked_at_ms: at,
        eligible,
    })
}

/// Stop after saving the batch but before receiving an acknowledgment.
fn outstanding(revision: u64) -> (Progress, Value) {
    let scope = Scope { revision, ..SCOPE };
    let now = CHECK - 600_000;
    let new = Progress::new(scope);
    let params = json!({"assignment_id":"assignment-1", "revision":revision.to_string(), "accepted_position":null});
    let query = parse(&params).unwrap();
    let Handoff::Proposed(update) = new
        .next_batch(scope, query.request, checked(now, &[mail(1), mail(2)]), now)
        .unwrap()
    else {
        panic!("expected a new batch")
    };
    let (mut current, reply) = commit(*update);
    let result = response(Ok(reply));
    let batch = &result["result"];
    assert_eq!(batch["outcome"], "batch");
    assert_eq!(batch["count"], 2);
    assert_eq!(batch["checked_at_ms"], now);
    for next in revision + 1..=9 {
        current = commit(
            current
                .revise(Scope {
                    revision: next,
                    ..SCOPE
                })
                .unwrap(),
        )
        .0;
    }
    (current, batch.clone())
}

fn call(progress: &mut Progress, params: &Value, observation: Observation<'_>, now: u64) -> Value {
    let query = parse(params).unwrap();
    assert_eq!(query.assignment_id, "assignment-1");
    let result = progress
        .next_batch(SCOPE, query.request, observation, now)
        .map(|handoff| match handoff {
            Handoff::Unchanged(reply) => reply,
            Handoff::Proposed(update) => {
                let (next, reply) = commit(*update);
                *progress = next;
                reply
            }
        });
    response(result)
}

// Examples give short names to opaque values. Bind a name once from a
// successful response, then compare every field on every retry.
fn replace_pair(dst: &mut Value, src: &Value) {
    for key in ["position", "batch_ref"] {
        assert!(dst[key].is_string() && src[key].is_string());
        dst[key] = src[key].clone();
    }
}

#[test]
fn two_rule_edits_then_a_lost_reply_do_not_consume_the_next_group() {
    let (mut progress, old) = outstanding(7);
    let rows = cases::<2>(include_str!("common.jsonl"));
    let remaining = [mail(1)];
    for mut row in rows {
        let params = &mut row["request"]["params"];
        if let Some(settle) = params.get_mut("settle_previous") {
            settle["position"] = old["position"].clone();
            assert_ne!(settle["batch_ref"], old["batch_ref"]);
        }
        let reply = call(&mut progress, params, checked(CHECK, &remaining), CHECK);
        replace_pair(&mut row["response"]["result"], &old);
        assert_eq!(reply, row["response"]);
    }

    for examples in [
        include_str!("accepted.jsonl"),
        include_str!("discard.jsonl"),
    ] {
        let mut branch = progress.clone();
        let mut frozen = None;
        for (i, mut row) in cases::<2>(examples).into_iter().enumerate() {
            let now = CHECK + i as u64;
            let params = &mut row["request"]["params"];
            replace_pair(&mut params["settle_previous"], &old);
            let reply = call(&mut branch, params, checked(now, &remaining), now);
            let expected = &mut row["response"]["result"];
            if expected["outcome"] == "batch" {
                let new = frozen.get_or_insert_with(|| reply["result"].clone());
                assert_ne!(old["position"], new["position"]);
                assert_ne!(old["batch_ref"], new["batch_ref"]);
                replace_pair(expected, new);
            }
            assert_eq!(reply, row["response"]);
        }
    }
    let [expired] = cases(include_str!("expired.jsonl"));
    let later = CHECK + 30 * 86_400_000;
    let reset = call(
        &mut progress,
        &expired["request"]["params"],
        Observation::Unavailable,
        later,
    );
    assert_eq!(reset, expired["response"]);
    assert!(progress.warning(SCOPE).unwrap().is_some());
}

#[test]
fn the_same_retry_distinguishes_known_unknown_outstanding_and_lost_history() {
    let [mut known, unknown, mut other, lost] = cases(include_str!("settlement.jsonl"));
    assert!([&unknown, &other, &lost]
        .iter()
        .all(|row| row["request"] == known["request"]));
    let (mut earlier, old) = outstanding(7);
    let mut params = known["request"]["params"].clone();
    replace_pair(&mut params["settle_previous"], &old);
    let remaining = [mail(1)];
    let first = call(&mut earlier, &params, checked(CHECK, &remaining), CHECK);
    replace_pair(&mut known["response"]["result"], &first["result"]);
    let retry = call(
        &mut earlier,
        &params,
        checked(CHECK + 1, &remaining),
        CHECK + 1,
    );
    assert_eq!(retry, known["response"]);
    assert_eq!(retry, first);

    let (mut current, _) = outstanding(9);
    let before = current.clone();
    assert_eq!(
        call(&mut current, &params, checked(CHECK, &remaining), CHECK),
        unknown["response"]
    );
    assert!(current == before);

    let (mut pending, actual) = outstanding(8);
    replace_pair(&mut other["response"]["result"], &actual);
    assert_eq!(
        call(&mut pending, &params, checked(CHECK, &remaining), CHECK),
        other["response"]
    );
    assert_eq!(
        call(&mut current, &params, Observation::ProofLost, CHECK),
        lost["response"]
    );
    assert!(current.warning(SCOPE).unwrap().is_some());
}

#[test]
fn an_ambiguous_request_is_not_a_retry_at_the_saved_position() {
    let [row, ..] = cases::<4>(include_str!("settlement.jsonl"));
    let base = &row["request"]["params"];
    assert!(parse(base).is_some());
    for field in ["accepted_position", "revision", "assignment_id"] {
        let mut missing = base.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(parse(&missing).is_none());
    }
    for (field, bad) in [
        ("revision", json!(9)),
        ("revision", json!("09")),
        ("revision", json!("18446744073709551616")),
        ("assignment_id", json!("one@example.net")),
        ("agent_id", json!("other")),
        ("accepted_position", json!("pos-1")),
        ("discard_batch_ref", json!(null)),
        ("discard_batch_ref", json!("batch-a")),
        ("settle_previous", json!(null)),
    ] {
        let mut wrong = base.clone();
        wrong[field] = bad;
        assert!(parse(&wrong).is_none());
    }
    for (field, bad) in [
        ("revision", json!("9")),
        ("revision", json!("10")),
        ("revision", json!("+7")),
        ("batch_ref", json!("x".repeat(257))),
        ("position", json!("")),
        ("position", json!("ç")),
        ("disposition", json!("waiting")),
        ("account_id", json!("other")),
    ] {
        let mut wrong = base.clone();
        wrong["settle_previous"][field] = bad;
        assert!(parse(&wrong).is_none());
    }
}

#[test]
fn a_change_within_one_revision_reports_no_revision_and_no_count() {
    let (mut progress, old) = outstanding(9);
    let mut params =
        json!({"assignment_id":"assignment-1", "revision":"9", "accepted_position":null});
    let remaining = [mail(1)];
    let reply = call(&mut progress, &params, checked(CHECK, &remaining), CHECK);
    assert_eq!(
        reply,
        json!({"result":{"outcome":"not_now", "state":{"code":"batch_changed"},
        "position":old["position"], "batch_ref":old["batch_ref"]}})
    );
    params["discard_batch_ref"] = old["batch_ref"].clone();
    let next = call(&mut progress, &params, checked(CHECK, &remaining), CHECK);
    assert_eq!(next["result"]["count"], 1);
    params.as_object_mut().unwrap().remove("discard_batch_ref");
    params["accepted_position"] = next["result"]["position"].clone();
    let last = call(&mut progress, &params, checked(CHECK, &remaining), CHECK);
    assert_eq!(
        last,
        json!({"result":{"outcome":"nothing", "position":params["accepted_position"], "more":false}})
    );
    let failed = call(&mut progress, &params, Observation::Unavailable, CHECK);
    assert_eq!(
        failed,
        json!({"result":{"outcome":"not_now","state":{"code":"unknown"}}})
    );
    params["revision"] = json!("8");
    let stale = call(&mut progress, &params, Observation::Unavailable, CHECK);
    assert_eq!(stale["error"]["code"], "assignment_not_current");
    assert!(stale.get("result").is_none());
}
