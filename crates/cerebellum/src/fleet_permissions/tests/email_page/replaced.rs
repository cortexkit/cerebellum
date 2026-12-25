//! What a signed permission does to the rules of this computer.

use super::*;

impl Desk {
    /// The rules file says that this rule was saved at that time.
    fn was_saved_at(&self, rule: &Value, at_ms: u64) {
        let file = self.rules_file();
        let mut saved: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        let rules = saved["rules"].as_array_mut().unwrap();
        let mut rules = rules.iter_mut();
        let rule = rules.find(|there| there["rule_id"] == rule["rule_id"]);
        rule.unwrap()["created_at"] = json!(at_ms);
        std::fs::write(file, saved.to_string()).unwrap();
    }
}

fn replacing(mut request: Value, old: &Value) -> Value {
    request["replaces"] = old["rule_id"].clone();
    request
}

fn acme() -> Value {
    json!({"kind": "domain", "value": "acme.com"})
}

async fn saved(page: &Setup, request: Value) -> Value {
    let reply = page.save_after_the_question(request).await;
    rules_in(&reply).remove(0)
}

/// "Don't allow", as a rule of this computer: not every sender is named.
async fn said_no(page: &Setup, mut request: Value) -> Value {
    request["effect"] = json!("block");
    let rule = rules_in(&page.save(request).await).remove(0);
    assert_eq!(rule["effect"], "block");
    rule
}

#[tokio::test]
async fn rules_that_say_the_same_go_and_every_other_rule_stays() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let boss = json!({"kind": "exact", "value": BOSS});
    let same = saved(&page, yes_to_boss()).await;
    let mut capitals = yes_to_boss();
    capitals["recipients"]["value"] = json!("boss@ACME.com");
    let in_capitals = saved(&page, capitals).await;
    // Ada's rule and the one for her other address are both in the new one.
    let less = yes_to(boss.clone(), &[("account", true, &["Team@Work.example"])]);
    let less = saved(&page, less).await;

    let one_more = saved(&page, yes_to(boss.clone(), &[HOME])).await;
    let wider = saved(&page, yes_to(acme(), &[JUST_ADA])).await;
    let mut marble = yes_to_boss();
    marble["agent_id"] = json!("agent-marble");
    let marble = saved(&page, marble).await;
    let no = said_no(&page, yes_to_boss()).await;
    let before: Vec<_> = desk.rules_of_this_computer().await;
    assert_eq!(before.len(), 7);

    let request = yes_to(boss, &[WORK]);
    let container = signed(&page, &request).await;
    let rules = rules_in(&page.save(with(&request, &container)).await);
    assert_eq!(rules.len(), 2);
    let left = json!(desk.rules_of_this_computer().await);
    assert_eq!(left, json!([one_more, wider, marble, no]));
    for gone in [same, in_capitals, less] {
        assert!(!left.as_array().unwrap().contains(&gone));
    }
}

/// It also covers an address that the person hasn't signed for.
#[tokio::test]
async fn a_rule_with_one_address_more_stays() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let boss = json!({"kind": "exact", "value": BOSS});
    let both = saved(&page, yes_to(boss, &[WORK])).await;
    let container = signed(&page, &yes_to_boss()).await;
    page.save(with(&yes_to_boss(), &container)).await;
    assert_eq!(json!(desk.rules_of_this_computer().await), json!([both]));
}

#[tokio::test]
async fn the_rule_that_is_edited_goes_and_the_answer_can_be_repeated() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let old = saved(&page, yes_to(acme(), &[WORK])).await;
    let request = replacing(yes_to_boss(), &old);
    // A container that isn't taken in removes nothing.
    let wrong = Permission::new(7, vec![sending(CEDAR, ADA, "anyone")]).sign();
    let reply = page.save(with(&request, &wrong)).await;
    assert_eq!(reply, grant_changed());
    assert_eq!(json!(desk.rules_of_this_computer().await), json!([old]));

    let container = signed(&page, &request).await;
    let first = page.save(with(&request, &container)).await;
    assert_eq!(rules_in(&first).len(), 1);
    assert!(desk.rules_of_this_computer().await.is_empty());
    let before = desk.files();
    assert_eq!(page.save(with(&request, &container)).await, first);
    assert_eq!(desk.files(), before);
    // Without the permission that has taken its place, it's an unknown rule as ever.
    let other = Permission::new(8, vec![sending(CEDAR, ADA, TO_BOSS)]).sign();
    let reply = page.save(with(&request, &other)).await;
    assert_eq!(reply, json!({"outcome": "rule_unknown"}));
}

/// The signature says yes to what stands in the record, and to nothing else. So another
/// "Don't allow" goes only after the question that its removal always asks.
#[tokio::test]
async fn a_no_goes_without_a_question_only_if_the_person_signed_its_opposite_later() {
    let boss = || json!({"kind": "exact", "value": BOSS});
    let ada = || yes_to(boss(), &[JUST_ADA]);
    let both = || yes_to(boss(), &[WORK]);
    for (name, no, at_ms, request, asks) in [
        ("the same, before", ada(), NOW - 1, ada(), false),
        ("for fewer addresses", ada(), NOW - 1, both(), false),
        ("at the same time", ada(), NOW, ada(), true),
        ("after the signature", ada(), NOW + 1, ada(), true),
        ("for one address more", both(), NOW - 1, ada(), true),
        ("for a domain", yes_to(acme(), &[JUST_ADA]), 1, ada(), true),
    ] {
        let desk = Desk::ready().await;
        let page = page_of(&desk);
        let no = said_no(&page, no).await;
        desk.was_saved_at(&no, at_ms);
        let request = replacing(request, &no);
        let container = signed(&page, &request).await;
        let request = with(&request, &container);
        if asks {
            let before = desk.files();
            let reply = page.answer_over_a_no(request.clone(), false).await;
            let declined = json!({"outcome": "operator_confirmation_declined"});
            assert_eq!(reply, declined, "{name}");
            assert_eq!(desk.files(), before, "{name}");
            assert!(!desk.some_shared_one_counts().await, "{name}");
        }
        let reply = if asks {
            page.answer_over_a_no(request, true).await
        } else {
            page.save(request).await
        };
        assert!(!rules_in(&reply).is_empty(), "{name}");
        assert!(desk.rules_of_this_computer().await.is_empty(), "{name}");
        let verdict = email_to(&desk, CEDAR, &[BOSS]).await;
        assert_eq!(verdict, Verdict::Goes, "{name}");
    }
}

/// Somebody has an old container and names a "Don't allow" that came later.
#[tokio::test]
async fn an_old_signature_removes_no_later_no_without_a_question() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let container = signed(&page, &yes_to_boss()).await;
    let request = with(&yes_to_boss(), &container);
    assert_eq!(rules_in(&page.save(request.clone()).await).len(), 1);
    let no = said_no(&page, yes_to_boss()).await;
    desk.was_saved_at(&no, NOW + 1);
    let again = replacing(request, &no);
    let reply = page.answer_over_a_no(again, false).await;
    assert_eq!(reply["outcome"], "operator_confirmation_declined");
    assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Verdict::Refused);
}

/// The first of the two saves. The other one is below.
#[tokio::test]
async fn if_the_permission_cant_be_saved_the_old_rule_stays() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let old = saved(&page, yes_to_boss()).await;
    let request = replacing(yes_to_boss(), &old);
    let container = signed(&page, &request).await;
    let undo = block(&desk.file());
    let reply = page.save(with(&request, &container)).await;
    undo();
    assert_eq!(reply["outcome"], "store_unavailable");
    assert!(!desk.some_shared_one_counts().await);
    assert_eq!(json!(desk.rules_of_this_computer().await), json!([old]));
}

/// The new one is there already, so nobody may be told that nothing happened.
#[cfg(unix)]
#[tokio::test]
async fn if_the_old_rule_cant_be_removed_the_permission_stays() {
    for no in [false, true] {
        let mut desk = Desk::ready().await;
        let page = page_of(&desk);
        let old = if no {
            let old = said_no(&page, yes_to_boss()).await;
            desk.was_saved_at(&old, 1);
            old
        } else {
            saved(&page, yes_to_boss()).await
        };
        let request = replacing(yes_to_boss(), &old);
        let container = signed(&page, &request).await;
        let request = with(&request, &container);
        let mut pending = desk.rules_file().into_os_string();
        pending.push(".pending");
        crate::email_rules::fail_next_directory_sync(Path::new(&pending));
        let reply = page.save(request.clone()).await;
        assert_eq!(reply["outcome"], "save_unconfirmed", "{no}: {reply}");
        assert!(desk.some_shared_one_counts().await, "{no}");
        drop(page);
        desk.restart();
        assert!(desk.some_shared_one_counts().await, "{no}: after a restart");
        // The rules drop an Allow whose removal isn't certain. A "Don't allow" stays.
        let left = desk.rules_of_this_computer().await.len();
        assert_eq!(left, usize::from(no));
        // The same request again finds the new one and finishes the edit.
        let page = page_of(&desk);
        assert_eq!(rules_in(&page.save(request).await).len(), 1);
        assert!(desk.rules_of_this_computer().await.is_empty());
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Verdict::Goes);
    }
}

/// If the rules can't be read, that is found out before the permission is written.
#[tokio::test]
async fn while_the_rules_cant_be_read_nothing_is_taken_in() {
    let desk = Desk::ready().await;
    let page = page_of(&desk);
    let container = signed(&page, &yes_to_boss()).await;
    said_no(&page, yes_to_boss()).await;
    std::fs::write(desk.rules_file(), b"{").unwrap();
    let before = desk.files();
    let reply = page.save(with(&yes_to_boss(), &container)).await;
    assert_eq!(reply, json!({"outcome": "rules_unavailable"}));
    assert_eq!(desk.files(), before);
    assert!(!desk.some_shared_one_counts().await);
}

/// A "Don't allow" that no rule of the page has said isn't edited here, also when it counts
/// on this computer alone and when the signed permission counts already.
#[tokio::test]
async fn a_no_that_isnt_a_rule_of_the_page_is_an_unknown_rule() {
    for here_alone in [false, true] {
        let desk = Desk::ready().await;
        let page = page_of(&desk);
        let boss = json!({"kind": "exact", "value": BOSS});
        let mut no = yes_to(boss, &[WORK, HOME]);
        no["effect"] = json!("block");
        let no = rules_in(&page.save(no).await).remove(0);
        if here_alone {
            desk.devices.never_signs.store(true, Ordering::SeqCst);
            desk.outbox(false).await;
        }
        let denies = desk.rules.shared_rules().listed().await.denies;
        assert_eq!(denies.len(), 1);
        assert_eq!(denies[0].here_alone, here_alone);

        let container = signed(&page, &yes_to_boss()).await;
        let plain = with(&yes_to_boss(), &container);
        let mut edit = plain.clone();
        edit["replaces"] = no["id"].clone();
        let unknown = json!({"outcome": "rule_unknown"});
        assert_eq!(page.save(edit.clone()).await, unknown, "{here_alone}");
        assert!(!desk.some_shared_one_counts().await);
        assert_eq!(rules_in(&page.save(plain).await)[0]["stopped_by"], no["id"]);
        assert_eq!(page.save(edit).await, unknown, "{here_alone}");
        assert_eq!(email_to(&desk, CEDAR, &[BOSS]).await, Verdict::Refused);
    }
}
