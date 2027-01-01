//! Standing approvals for changes in `permissions.list`, and their removal by
//! `permissions.revoke` and the revoke feed.

use super::organizer_commits::is_withdrawn;
use super::organizer_saves::{item, rig, saved_grant, single, unasked, Rig, CALENDAR};
use super::*;
use crate::ability_grants::organizer::fixture::{Phase, Rule, SaveError, Step};
use crate::email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount};
use crate::module_runtime::revokes::mail_test_feed::deliver;
use crate::organizer_wording::unconfirmed_withdrawal;
use crate::organizer_wording::{ALL_CHANGES_NOW_OFF, ALL_CHANGES_NOW_OFF_BUT_ONE};
use cerebellum_permissions::ability_grants::organizer::HandoffEnd;

const LIST_RULES: &str = crate::permissions::LIST;
const REMOVE_RULE: &str = crate::permissions::REVOKE;

/// What Approvals gets when it sends `params` for a Permissions operation.
pub(super) async fn permissions(r: &Fixture, method: &str, params: Value) -> (FrameType, Value) {
    const CHANNEL: u16 = 20;
    r.planes
        .routes
        .insert(CHANNEL, 1, facts(principal("cingulate")));
    let body = serde_json::to_vec(&json!({"method": method, "params": params})).unwrap();
    let flags = crate::control_flags();
    let frame = Frame::build(FrameType::Request, flags, CHANNEL, 1, 7, body).unwrap();
    exchange(&r.planes, frame).await
}

async fn list_for(r: &Rig, params: Value) -> Value {
    let (ty, reply) = permissions(r, LIST_RULES, params).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply
}

/// The ids in a list, which must say that it is complete.
async fn listed(r: &Rig) -> Vec<Value> {
    let reply = list_for(r, json!({})).await;
    assert!(reply.get("incomplete").is_none(), "{reply}");
    ids(&reply)
}

fn ids(reply: &Value) -> Vec<Value> {
    let grants = reply["grants"].as_array().unwrap();
    grants.iter().map(|grant| grant["id"].clone()).collect()
}

async fn remove(r: &Rig, rule: &Rule) -> Value {
    let (ty, reply) = permissions(r, REMOVE_RULE, json!({"id": rule.id})).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    reply
}

/// The removal is neither confirmed directly nor to the feed, which keeps the
/// request to deliver it again.
async fn assert_unavailable(r: &Rig, rule: &Rule) {
    let (ty, reply) = permissions(r, REMOVE_RULE, json!({"id": rule.id})).await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "permissions_unavailable");
    assert_eq!(deliver(&r.planes, &rule.id).await, None);
}

/// The outcome the feed confirms, in the feed's own format.
async fn fed(r: &Rig, rule: &Rule) -> Value {
    let confirmation = deliver(&r.planes, &rule.id).await.unwrap();
    let members: Vec<_> = confirmation.as_object().unwrap().keys().collect();
    assert_eq!(
        members,
        ["applied_at_ms", "grant_id", "outcome", "revoke_id"]
    );
    confirmation["outcome"].clone()
}

/// A permission of another kind, which every list must still show.
async fn add_email_rule(r: &Rig) -> Value {
    let add = Add {
        agent_id: AGENT,
        computer: &ComputerId::from_connected_devices_self("a".repeat(32)).unwrap(),
        accounts: &[ReviewedAccount {
            mail_account_id: "mail-1".into(),
            addresses: vec!["Sender@example.org".into()],
        }],
        recipients: &RecipientScope::Anyone {},
        effect: Effect::Allow,
    };
    let rules = r
        .planes
        .management
        .abilities
        .email_rules
        .add(add, || true)
        .await;
    json!(rules.unwrap()[0].rule_id)
}

fn revoked() -> Value {
    json!({"outcome": "revoked"})
}

fn not_found() -> Value {
    json!({"outcome": "not_found"})
}

/// The reply with the sentence that all changes are off.
fn all_off(mut reply: Value) -> Value {
    let sentence = match reply["outcome"].as_str() {
        Some("revoked") => ALL_CHANGES_NOW_OFF,
        _ => ALL_CHANGES_NOW_OFF_BUT_ONE,
    };
    assert!(sentence.chars().count() <= 200);
    reply["message"] = json!(sentence);
    reply
}

fn pending_file(r: &Rig) -> std::path::PathBuf {
    r.changes_file()
        .with_file_name("ability-changes.json.pending")
}

/// The two states in which a rule can't be removed alone.
#[derive(Clone, Copy, Debug)]
enum Broken {
    Unreadable,
    Recovering,
}

const BROKEN: [Broken; 2] = [Broken::Unreadable, Broken::Recovering];

impl Broken {
    fn apply(self, r: &Rig) {
        match self {
            Self::Unreadable => fs::write(r.changes_file(), b"unreadable").unwrap(),
            Self::Recovering => {
                fs::copy(r.changes_file(), pending_file(r)).unwrap();
                r.changes.fail_at(&[(Step::Recovery, Phase::Before)]);
            }
        }
    }
}

#[tokio::test]
async fn only_rules_of_a_live_opt_in_are_listed() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let email = add_email_rule(&r).await;
    let rule = r.save_calendar_rule();
    assert_eq!(listed(&r).await, [json!(rule.id), email.clone()]);
    let reply = list_for(&r, json!({"agent_id": AGENT})).await;
    assert_eq!(
        reply["grants"][0],
        json!({
            "id": rule.id,
            "agent_id": AGENT,
            "holder": {"kind": "agent", "agent_id": AGENT},
            "module": "cerebellum",
            "subject_label": "Edit events",
            "scope": "ability_change",
            "scope_label": "The calendar “A calendar” (An account)",
            "granted_at_ms": 10,
            "words": {
                "subject_label": {"code": "change_permission", "values": {"change": "events.edit"}},
                "scope_label": {"code": "change_permission_place", "values": {
                    "kind": "calendar", "place": "A calendar", "account": "An account"}},
            },
        })
    );
    let reply = list_for(&r, json!({"agent_id": "another-agent"})).await;
    assert_eq!(reply, json!({"grants": []}));

    // An older build saved the same access again and left this file alone.
    let mut newer = r.row(CALENDAR).unwrap();
    newer.granted_at_ms += 1;
    let rows = json!({"format": 1, "rows": [newer]});
    r.set_bytes(&serde_json::to_vec_pretty(&rows).unwrap());
    assert_eq!(listed(&r).await, [email]);
}

#[tokio::test]
async fn a_rule_whose_withdrawal_is_not_durable_stays_listed() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let rule = r.save_calendar_rule();
    r.changes.fail_at(&[(Step::Pending, Phase::Before)]);
    let off = single(item(CALENDAR, &["live"], Some(false)));
    let reply = unasked(&r, &off).await;
    assert_eq!(reply["outcome"], "save_unconfirmed");
    // It allows nothing now, but would again after a restart.
    assert_eq!(r.calendar_rules().err(), Some(SaveError::Unavailable));
    assert_eq!(listed(&r).await, [json!(rule.id)]);
    r.changes.fail_at(&[]);
    assert_eq!(remove(&r, &rule).await, revoked());
    assert!(listed(&r).await.is_empty());
}

#[tokio::test]
async fn unreadable_grants_make_the_rules_unavailable_rather_than_absent() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    r.save_calendar_rule();
    r.set_bytes(b"unreadable");
    let (ty, reply) = permissions(&r, LIST_RULES, json!({})).await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "permissions_unavailable");
}

#[tokio::test]
async fn a_removal_is_exact_and_a_repeat_finds_nothing() {
    for by_feed in [false, true] {
        let r = rig(&[(CALENDAR, &["live"], true)]);
        let rule = r.save_calendar_rule();
        if by_feed {
            assert_eq!(fed(&r, &rule).await, "revoked");
        } else {
            assert_eq!(remove(&r, &rule).await, revoked());
        }
        assert_eq!(r.calendar_rules(), Ok(0));
        // Changes stay on, and the same approval can be given again.
        assert_eq!(r.calendar_on(), Ok(true));
        let later = r.save_calendar_rule();
        assert_eq!(remove(&r, &rule).await, not_found());
        assert_eq!(fed(&r, &rule).await, "not_found");
        assert_eq!(listed(&r).await, [json!(later.id)]);
        assert_eq!(r.calendar_rules(), Ok(1));
    }
}

#[tokio::test]
async fn a_removal_is_confirmed_only_once_it_is_durable() {
    // Nothing was written: the rule is still there.
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let rule = r.save_calendar_rule();
    r.changes.fail_at(&[(Step::Pending, Phase::Before)]);
    assert_unavailable(&r, &rule).await;
    assert_eq!(listed(&r).await, [json!(rule.id)]);
    r.changes.fail_at(&[]);
    assert_eq!(fed(&r, &rule).await, "revoked");

    // The rule is gone from the file, but its directory can't be synced.
    r.changes.fail_at(&[(Step::Recheck, Phase::Sync)]);
    let (ty, reply) = permissions(&r, REMOVE_RULE, json!({"id": rule.id})).await;
    assert_eq!(ty, FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "permissions_unavailable");
    r.changes.fail_at(&[]);
    assert_eq!(fed(&r, &rule).await, "not_found");
    r.changes.fail_at(&[(Step::Recheck, Phase::Sync)]);
    assert_eq!(deliver(&r.planes, &rule.id).await, None);
    r.changes.fail_at(&[]);
    assert_eq!(remove(&r, &rule).await, not_found());
    // Neither repeat emptied the store.
    assert_eq!(r.calendar_on(), Ok(true));
}

#[tokio::test]
async fn a_store_that_cannot_be_edited_lists_the_rest_and_is_emptied_by_a_removal() {
    let other = saved_grant("other-agent", CALENDAR, &["live"]);
    for broken in BROKEN {
        for by_feed in [false, true] {
            let r = rig(&[(CALENDAR, &["live"], true)]);
            let email = add_email_rule(&r).await;
            let rule = r.save_calendar_rule();
            let changes = &r.changes;
            changes.enable_grants(&[&other], 10).unwrap();
            let waiting = r.begin_attempt(CALENDAR);
            broken.apply(&r);
            let reply = list_for(&r, json!({})).await;
            assert_eq!(reply["incomplete"], json!(true), "{broken:?}");
            assert_eq!(ids(&reply), std::slice::from_ref(&email));
            assert_eq!(r.calendar_rules().err(), Some(SaveError::Unavailable));

            if by_feed {
                assert_eq!(fed(&r, &rule).await, "revoked");
            } else {
                assert_eq!(remove(&r, &rule).await, all_off(revoked()));
            }
            assert!(is_withdrawn(&waiting).await);
            assert_eq!(r.calendar_on(), Ok(false), "{broken:?}");
            assert_eq!(r.on(&other), Ok(false));
            assert_eq!(listed(&r).await, [email]);
            assert_eq!(remove(&r, &rule).await, not_found());
        }
    }
}

#[tokio::test]
async fn a_failed_emptying_is_never_reported_as_a_removal() {
    for broken in BROKEN {
        let r = rig(&[(CALENDAR, &["live"], true)]);
        let rule = r.save_calendar_rule();
        broken.apply(&r);
        r.changes.fail_at(&[
            (Step::Recovery, Phase::Before),
            (Step::Final, Phase::Before),
        ]);
        assert_unavailable(&r, &rule).await;
        let reply = list_for(&r, json!({})).await;
        assert_eq!(reply["incomplete"], json!(true));
        assert_eq!(r.calendar_on(), Err(SaveError::Unavailable));
        r.changes.fail_at(&[]);
        match broken {
            Broken::Unreadable => assert_eq!(fed(&r, &rule).await, "revoked"),
            // The next load can finish the emptying by itself.
            Broken::Recovering => assert_eq!(fed(&r, &rule).await, "not_found"),
        }
        assert_eq!(r.calendar_on(), Ok(false), "{broken:?}");
    }
}

/// The ways a rule can end while a change it allowed is running.
#[derive(Clone, Copy, Debug)]
enum Ended {
    Removed,
    ByFeed,
    ChangesTurnedOff,
    GrantRemoved,
    Emptied(Broken),
}

#[tokio::test]
async fn a_removed_rule_stays_listed_until_the_change_it_allowed_has_ended() {
    for way in [
        Ended::Removed,
        Ended::ByFeed,
        Ended::ChangesTurnedOff,
        Ended::GrantRemoved,
        Ended::Emptied(Broken::Unreadable),
        Ended::Emptied(Broken::Recovering),
    ] {
        for end in [HandoffEnd::Done, HandoffEnd::Uncertain] {
            let r = rig(&[(CALENDAR, &["live"], true)]);
            let rule = r.save_calendar_rule();
            let before = list_for(&r, json!({})).await;
            let running = r.hand_over_under(CALENDAR, Some(&rule));
            match way {
                Ended::Removed => {
                    assert_eq!(remove(&r, &rule).await, unconfirmed_withdrawal());
                }
                Ended::ByFeed => assert_eq!(deliver(&r.planes, &rule.id).await, None),
                Ended::ChangesTurnedOff => {
                    let off = single(item(CALENDAR, &["live"], Some(false)));
                    assert_eq!(unasked(&r, &off).await, unconfirmed_withdrawal());
                }
                Ended::GrantRemoved => assert_eq!(
                    call(&r.planes, REVOKE, params(REVOKE)).await,
                    unconfirmed_withdrawal()
                ),
                Ended::Emptied(broken) => {
                    broken.apply(&r);
                    assert_eq!(remove(&r, &rule).await, all_off(unconfirmed_withdrawal()));
                    r.changes.fail_at(&[]);
                }
            }
            // The row is the same as before, but the rule allows nothing.
            assert_eq!(list_for(&r, json!({})).await, before, "{way:?}");
            if r.row(CALENDAR).is_some() {
                assert_eq!(r.calendar_rules(), Ok(0), "{way:?}");
            }
            let another = json!({"agent_id": "another-agent"});
            assert_eq!(list_for(&r, another).await, json!({"grants": []}));
            // A repeat waits for the same change again.
            assert_eq!(remove(&r, &rule).await, unconfirmed_withdrawal());
            assert_eq!(deliver(&r.planes, &rule.id).await, None);

            running.ended(end);
            assert!(listed(&r).await.is_empty(), "{way:?}");
            assert_eq!(fed(&r, &rule).await, "revoked", "{way:?}");
            assert_eq!(remove(&r, &rule).await, not_found());
        }
    }
}

#[tokio::test]
async fn an_incomplete_list_still_shows_a_removed_rule_with_a_running_change() {
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let rule = r.save_calendar_rule();
    let running = r.hand_over_under(CALENDAR, Some(&rule));
    // A rule nobody removed is not listed from memory.
    Broken::Recovering.apply(&r);
    assert!(ids(&list_for(&r, json!({})).await).is_empty());
    r.changes.fail_at(&[]);

    assert_eq!(remove(&r, &rule).await, unconfirmed_withdrawal());
    Broken::Unreadable.apply(&r);
    let reply = list_for(&r, json!({})).await;
    assert_eq!(reply["incomplete"], json!(true));
    assert_eq!(ids(&reply), [json!(rule.id)]);
    running.ended(HandoffEnd::Done);
    assert!(ids(&list_for(&r, json!({})).await).is_empty());
}

#[tokio::test]
async fn a_removal_waits_only_for_the_changes_it_covers() {
    // The person approved this change, so removing the rule leaves it alone.
    let r = rig(&[(CALENDAR, &["live"], true)]);
    let rule = r.save_calendar_rule();
    let _approved = r.hand_over_under(CALENDAR, None);
    assert_eq!(remove(&r, &rule).await, revoked());
    assert_eq!(fed(&r, &rule).await, "not_found");

    // A change that ends in time lets the removal be confirmed at once.
    let rule = r.save_calendar_rule();
    let running = r.hand_over_under(CALENDAR, Some(&rule));
    let (reply, ()) = tokio::join!(remove(&r, &rule), async {
        while r.calendar_rules() != Ok(0) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        running.ended(HandoffEnd::Done);
    });
    assert_eq!(reply, revoked());

    // Emptying the store covers every change, and the next delivery finds a
    // rule that no running change relied on.
    let rule = r.save_calendar_rule();
    Broken::Unreadable.apply(&r);
    assert_eq!(deliver(&r.planes, &rule.id).await, None);
    assert_eq!(fed(&r, &rule).await, "not_found");
}

#[tokio::test]
async fn without_a_computer_identity_no_rule_is_listed_or_reported_as_absent() {
    let mut r = rig(&[(CALENDAR, &["live"], true)]);
    let rule = r.save_calendar_rule();
    let store = r
        .changes
        .bind(AbilityGrants::at_data_home(r.home.path(), None));
    Arc::get_mut(&mut r.f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(store));
    assert!(listed(&r).await.is_empty());
    assert_unavailable(&r, &rule).await;
}
