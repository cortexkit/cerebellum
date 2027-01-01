use super::*;
use cerebellum_ability::mail_address::incoming::facts;
use serde_json::{json, Value};

const INBOX: &str = "billing+uk@example.com";
const ADA: &str = "ada@example.org";
const BO: &str = "bo@example.org";

fn checked(sender: &str, subject: &str) -> Facts {
    let raw = format!("From: {sender}\r\nCc: {INBOX}\r\nSubject: {subject}\r\n");
    facts(
        Some(&raw),
        Some(sender),
        Some(subject),
        &[],
        &[Some(INBOX.into())],
        Some(INBOX),
    )
}

fn history(rows: Value, revision: &str, effective: u64, current: Value) -> Option<Rules> {
    Rules::new(
        INBOX,
        serde_json::from_value(rows).ok()?,
        revision.into(),
        effective,
        serde_json::from_value(current).ok()?,
    )
}

fn prior() -> Value {
    json!({"revision":"7","effective_ms":1000500,"until_ms":2000300,
           "rule":{"from":[ADA],"subject_contains":"Invoice"}})
}

#[test]
fn both_ends_of_the_previous_interval_are_inside_excluded_seconds() {
    let rows = json!([{"revision":"1","effective_ms":700,"until_ms":1700,"rule":{"all_new":true}}]);
    let rules = history(rows, "2", 1700, json!({"from":["partner@example.org"]})).unwrap();
    let partner = checked("partner@example.org", "News");
    for s in [i64::MIN, -1, 0, 1, 253_402_300_800, i64::MAX] {
        assert!(!rules.admits(INBOX, &partner, s), "{s}");
    }
    assert!(rules.admits(INBOX, &partner, 2));
    assert!(!rules.admits(INBOX, &checked(ADA, "News"), 2));
}

#[test]
fn the_prior_rule_and_the_current_one_must_both_match_the_same_mail() {
    let wide = json!({"from":[ADA,BO],"subject_contains":"Invoice"});
    let rules = history(json!([prior()]), "8", 2000300, wide.clone()).unwrap();
    let ada = checked(ADA, "Re: INVOICE");
    let bo = checked(BO, "Invoice 11");
    assert!(!rules.admits(INBOX, &ada, 1000));
    assert!(rules.admits("Billing+UK@example.com", &ada, 1001));
    assert!(!rules.admits(INBOX, &bo, 1001));
    assert!(!rules.admits(INBOX, &ada, 2000));
    assert!(!rules.admits(INBOX, &bo, 2000));
    assert!(rules.admits(INBOX, &bo, 2001));
    assert!(!rules.admits(INBOX, &checked(BO, "Quote"), 2001));
    let past =
        json!([prior(),{"revision":"8","effective_ms":2000300,"until_ms":3000900,"rule":wide}]);
    let narrowed = history(
        past,
        "9",
        3000900,
        json!({"from":[BO],"subject_contains":"Invoice"}),
    )
    .unwrap();
    assert!(!narrowed.admits(INBOX, &ada, 1001));
    assert!(narrowed.admits(INBOX, &bo, 2001));
}

#[test]
fn missing_optional_fields_do_not_replace_recipient_evidence() {
    let apply = |rule| history(json!([]), "5", 1, rule).unwrap();
    let any = apply(json!({"all_new":true}));
    let from = apply(json!({"from":[ADA]}));
    let subject = apply(json!({"subject_contains":"invoice"}));
    let row = facts(
        Some(&format!("To: {INBOX}")),
        None,
        None,
        &[Some(INBOX.into())],
        &[],
        Some(INBOX),
    );
    assert!(any.admits(INBOX, &row, 2));
    assert!(!from.admits(INBOX, &row, 2));
    assert!(!subject.admits(INBOX, &row, 2));
    assert!(!any.admits("billing@example.com", &row, 2));
    assert!(!any.admits("bill.ing+uk@example.com", &row, 2));
    let bad = facts(
        Some(&format!("To: {INBOX}")),
        None,
        None,
        &[],
        &[Some(INBOX.into())],
        Some(INBOX),
    );
    assert!(!any.admits(INBOX, &bad, 2));
    let conflicting = facts(
        Some(&format!("To: {INBOX}\nFrom: {BO}\nSubject: Quote")),
        Some(ADA),
        Some("Invoice"),
        &[Some(INBOX.into())],
        &[],
        Some(INBOX),
    );
    assert!(any.admits(INBOX, &conflicting, 2));
    assert!(!from.admits(INBOX, &conflicting, 2));
    assert!(!subject.admits(INBOX, &conflicting, 2));
}

#[test]
fn times_must_join_even_when_revision_numbers_skip() {
    let apply = |past, rev| history(past, rev, 2000300, json!({"all_new":true}));
    let rules = apply(json!([prior()]), "14").unwrap();
    assert!(rules.admits(INBOX, &checked(ADA, "invoice"), 1001));
    assert!(!rules.admits(INBOX, &checked(ADA, "invoice"), 999));
    for rev in ["0", "6", "7", "08", "18446744073709551616"] {
        assert!(apply(json!([prior()]), rev).is_none());
    }
    for (field, invalid) in [
        ("revision", json!("0")),
        ("revision", json!(7)),
        ("revision", json!("07")),
        ("effective_ms", json!(2000300)),
        ("until_ms", Value::Null),
        ("until_ms", json!(2000299)),
        ("until_ms", json!(2000301)),
        ("rule", json!({"all_new":true,"unknown":true})),
    ] {
        let mut row = prior();
        row[field] = invalid;
        assert!(apply(json!([row]), "8").is_none());
    }
    let repeated =
        r#"{"rule":{"all_new":true,"all_new":true},"revision":"2","effective_ms":5,"until_ms":6}"#;
    assert!(serde_json::from_str::<Earlier>(repeated).is_err());
}

#[test]
fn a_long_history_requires_every_boundary_and_room_for_the_current_rule() {
    let rows = |n: u64| {
        (1..=n).map(|i|json!({"revision":i.to_string(),"effective_ms":i,"until_ms":i+1,"rule":{"all_new":true}})).collect::<Vec<_>>()
    };
    let apply = |v, end| history(Value::Array(v), "1002", end, json!({"all_new":true}));
    assert!(apply(rows(999), 1000).is_some());
    assert!(apply(rows(1000), 1001).is_none());
    let mut broken = rows(999);
    broken.remove(333);
    assert!(apply(broken, 1000).is_none());
}
