//! Recorded requests and replies for Calendar, Contacts and Reminders on a
//! computer that can change their items, taken from the real handlers against
//! isolated stores. `tests/vectors/ability-changes-v1/README.md` describes the
//! files and how to record them.

use super::organizer_commits::CALENDAR_ON;
use super::organizer_rules::permissions;
use super::organizer_saves::{batch, item, rig_on, single, Rig, CALENDAR};
use super::*;
use crate::ability_changes::{image::Rule, Phase, Step};
use crate::test_support::mail_vectors::check_sums;
use std::path::{Path, PathBuf};

const RECORD: &str = "CEREBELLUM_ORGANIZER_RECORDING_OUTPUT";
const SET: &str = "ability-changes-v1";
const CONTACTS: &str = "@cortexkit/ability-contacts";
const REMINDERS: &str = super::grant_items::REMINDERS;

fn computer(grants: &[(&str, &[&str], bool)]) -> Rig {
    let choice = |id: &str| ScopeChoice {
        id: id.into(),
        label: "Work".into(),
        account: None,
        kind: None,
        detail: None,
    };
    let f = Fixture::on(Platform::MacOs, vec![choice("live"), choice("other")]);
    rig_on(f, Platform::MacOs, grants)
}

/// Record the samples or compare them with the recorded ones. Only a macOS build
/// with both review keys of the README lists the change operations, so only that
/// build records, and only it compares `operations`.
fn check(name: &str, mut samples: Value) {
    let json = |value: &Value| serde_json::to_string_pretty(value).unwrap() + "\n";
    if let Some(output) = std::env::var_os(RECORD) {
        if !cfg!(organizer_changes_reviewed) {
            panic!("this build doesn't list the change operations, so it can't record");
        }
        fs::write(PathBuf::from(output).join(name), json(&samples)).unwrap();
        return;
    }
    let vectors = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors");
    let mut expected: Value =
        serde_json::from_slice(&fs::read(vectors.join(SET).join(name)).unwrap()).unwrap();
    if !cfg!(organizer_changes_reviewed) {
        for samples in [&mut samples, &mut expected] {
            for sample in samples.as_array_mut().unwrap() {
                let rows = sample.pointer_mut("/reply/result/abilities");
                for row in rows.and_then(Value::as_array_mut).into_iter().flatten() {
                    row.as_object_mut().unwrap().remove("operations").unwrap();
                }
            }
        }
    }
    assert_eq!(json(&samples), json(&expected), "{name}");
}

fn sample(case: &str, method: &str, params: Value, reply: Value) -> Value {
    json!({"case": case, "request": {"method": method, "params": params}, "reply": reply})
}

/// The settings list, without the rows of other abilities.
async fn listed(f: &Fixture, case: &str) -> Value {
    let mut reply = call(&f.planes, LIST, params(LIST)).await;
    let rows = reply["result"]["abilities"].as_array_mut().unwrap();
    rows.retain(|row| [CALENDAR, CONTACTS, REMINDERS].contains(&row["ability"].as_str().unwrap()));
    assert_eq!(rows.len(), 3);
    sample(case, LIST, params(LIST), reply)
}

/// A save the person confirms, with the text they are shown.
async fn saved(r: &Rig, case: &str, params: Value, text: &str) -> Value {
    let reply = super::organizer_saves::confirmed(r, &params, text, || ()).await;
    let mut saved = sample(case, GRANT, params, reply);
    saved["confirmation"] = json!(text);
    saved
}

/// A Permissions operation. Rule ids are random, so they get a fixed one here.
async fn permission(f: &Fixture, case: &str, method: &str, params: Value, rule: &Rule) -> Value {
    let (ty, reply) = permissions(f, method, params.clone()).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    let recorded = sample(case, method, params, reply).to_string();
    let fixed = format!("change-rule-{:064x}", 1);
    serde_json::from_str(&recorded.replace(&rule.id, &fixed)).unwrap()
}

#[tokio::test]
async fn settings_lists_match_the_recorded_samples() {
    // Without an identity for this computer its grants aren't durable.
    let mut unsupported = computer(&[]);
    let store = AbilityGrants::at_data_home_on(unsupported.home.path(), None, Platform::MacOs)
        .with_organizer_changes(Some(unsupported.changes.clone()));
    Arc::get_mut(&mut unsupported.f.planes.management)
        .unwrap()
        .ability_grants = Some(Arc::new(store));
    let samples = [
        listed(&unsupported, "unsupported").await,
        listed(&computer(&[]), "supported without a grant").await,
        listed(&computer(&[(CALENDAR, &["live"], false)]), "reading only").await,
        listed(&computer(&[(CALENDAR, &["live"], true)]), "changes on").await,
    ];
    let changes = samples.each_ref().map(|sample| {
        let row = &sample["reply"]["result"]["abilities"][0];
        assert_eq!(row["ability"], CALENDAR);
        row.get("changes").and_then(Value::as_bool)
    });
    assert_eq!(changes, [None, Some(false), Some(false), Some(true)]);
    check("settings-list.json", json!(samples));
}

#[tokio::test]
async fn settings_saves_match_the_recorded_samples() {
    let on = || single(item(CALENDAR, &["live"], Some(true)));
    let off = single(item(CALENDAR, &["live"], Some(false)));
    let mut samples = Vec::new();

    let r = computer(&[(CALENDAR, &["live"], false)]);
    samples.push(saved(&r, "only turns changes on", on(), CALENDAR_ON).await);
    // Nobody is asked: `call` fails on any frame besides the reply.
    let reply = call(&r.planes, GRANT, off.clone()).await;
    assert_eq!(reply, super::organizer_saves::saved(false));
    samples.push(sample("only turns changes off", GRANT, off, reply));

    let r = computer(&[(CALENDAR, &["live"], false), (REMINDERS, &["live"], true)]);
    let mixed = batch(&[
        item(CALENDAR, &["live"], Some(true)),
        item(REMINDERS, &["live"], Some(false)),
    ]);
    let text = "Turn on Calendar (read and change) and Reminders (read only) for this Fonso";
    samples.push(saved(&r, "a mixed batch", mixed, text).await);

    let r = computer(&[(CALENDAR, &["live"], true)]);
    let old = single(item(CALENDAR, &["other"], None));
    let reply = call(&r.planes, GRANT, old.clone()).await;
    assert_eq!(reply, refusal("ability_changes_required"));
    let case = "an older client saves while changes are on";
    samples.push(sample(case, GRANT, old, reply));

    let r = computer(&[(CALENDAR, &["live"], false)]);
    r.changes.fail_at(&[(Step::Final, Phase::Before)]);
    let case = "the access is saved but changes stay off";
    samples.push(saved(&r, case, on(), CALENDAR_ON).await);
    check("settings-save.json", json!(samples));
}

#[tokio::test]
async fn permissions_match_the_recorded_samples() {
    use crate::permissions::{LIST, REVOKE};
    let list = || json!({"agent_id": AGENT});
    let r = computer(&[(CALENDAR, &["live"], true)]);
    let rule = r.save_calendar_rule();
    let id = || json!({"id": rule.id});
    let mut samples = vec![
        permission(&r, "a standing rule", LIST, list(), &rule).await,
        permission(&r, "a rule is removed", REVOKE, id(), &rule).await,
        permission(&r, "the same removal again", REVOKE, id(), &rule).await,
    ];

    let rule = r.save_calendar_rule();
    let id = || json!({"id": rule.id});
    fs::write(r.changes_file(), b"unreadable").unwrap();
    samples.extend([
        permission(&r, "the rules can't be read", LIST, list(), &rule).await,
        permission(&r, "a removal turns all changes off", REVOKE, id(), &rule).await,
    ]);

    let r = computer(&[(CALENDAR, &["live"], true)]);
    let rule = r.save_calendar_rule();
    let id = || json!({"id": rule.id});
    let _running = r.hand_over_under(CALENDAR, Some(&rule));
    let case = "a removal while a change it covers is running";
    samples.extend([
        permission(&r, case, REVOKE, id(), &rule).await,
        permission(&r, "the list until that change ends", LIST, list(), &rule).await,
    ]);
    check("permissions.json", json!(samples));
}

#[test]
fn the_sample_checksums_match() {
    check_sums(SET, None);
}
