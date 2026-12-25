//! Removing a permission that no list shows just then, although it's kept and can still
//! count. The person or the Fonso is told that it's removed, so it must never count
//! again without a new answer.

use super::mail_page::{ask, list, page, row_id};
use super::*;
use crate::authorization::COMPOSE;
use crate::browser_standing_grants::RevokeTarget;
use crate::grant_revokes::tests::{comes_again, confirmed};
use crate::permissions::REVOKE;

const SITE: &str = "https://www.example.com";
const OTHER: &str = "domain:example.org";
const OTHER_SITE: &str = "https://www.example.org";

fn permission(number: u64, sites: &[&str]) -> Permission {
    let rows = sites.iter().map(|key| site(CEDAR, key, "browse"));
    Permission::new(number, rows.collect())
}

/// What the Fonso does with `browser.revoke_access`.
async fn gives_up(desk: &Desk, domain: &str) -> Value {
    gives_up_as(desk, &cedar(), &RevokeTarget::Domain(domain.into())).await
}

async fn gives_up_as(desk: &Desk, holder: &GrantHolder, target: &RevokeTarget) -> Value {
    crate::management::retained_browser_ops::revoke_own_rows(&desk.grants, target, holder).await
}

/// "On all computers", for the first permission.
fn everywhere() -> Option<Value> {
    Some(json!({
        "scope": "all_computers",
        "grant_id": id(1),
        "row_key": row_key(CEDAR, EXAMPLE),
    }))
}

fn saved(desk: &Desk) -> Value {
    serde_json::from_slice(&std::fs::read(desk.file()).unwrap()).unwrap()
}

fn removals(desk: &Desk) -> Vec<Value> {
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    asked.iter().map(|call| call["record"].clone()).collect()
}

/// The queue of removals is worked off right at the start. Approvals hasn't said anything
/// since then, so the list doesn't have the row yet.
#[tokio::test]
async fn a_waiting_permission_that_is_removed_right_after_a_restart_never_counts() {
    for fleet in [None, everywhere()] {
        let mut desk = Desk::ready().await;
        desk.setting.say("tap_and_check");
        let tapped = permission(1, &[EXAMPLE]).sign_with(&tap_key());
        desk.deliver(&tapped).await.unwrap();
        desk.restart();
        let planes = page(&desk, true);
        assert!(list(&planes, json!({})).await.is_empty());
        let reply = confirmed(&planes, &row_id(1, 0), fleet.clone()).await;
        assert_eq!(reply["outcome"], "revoked", "{fleet:?}");
        assert_eq!(reply.get("fleet_revoke").is_some(), fleet.is_some());
        let again = ask(&planes, REVOKE, json!({"id": row_id(1, 0)})).await.1;
        assert_eq!(again, json!({"outcome": "not_found"}), "{fleet:?}");

        desk.setting.say("tap");
        desk.deliver(&tapped).await.unwrap();
        assert!(!desk.allows(SITE, COMPOSE), "{fleet:?}");
        assert_eq!(desk.answer(1), Some(("removed".into(), None)));
    }
}

#[tokio::test]
async fn a_fonso_can_give_up_a_site_that_approvals_was_too_slow_for() {
    let desk = Desk::ready().await;
    let tapped = permission(1, &[EXAMPLE]).sign_with(&tap_key());
    desk.deliver(&tapped).await.unwrap();
    assert!(desk.grants.waiting_rows().is_empty());
    let reply = gives_up(&desk, "example.com").await;
    assert_eq!(reply["outcome"], "revoked");
    assert_eq!(reply["revoked"], 1);
    let nothing = json!({"outcome": "nothing_to_revoke", "revoked": 0});
    for domain in ["example.com", "example.org"] {
        assert_eq!(gives_up(&desk, domain).await, nothing, "{domain}");
    }
    desk.outbox(false).await;
    let removals = removals(&desk);
    assert_eq!(removals.len(), 1);
    assert_eq!(removals[0]["computers"], json!([HERE]));

    desk.setting.say("tap");
    desk.deliver(&tapped).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    // One that was given before and comes only now is the same permission for a person.
    desk.deliver(&permission(2, &[EXAMPLE]).sign())
        .await
        .unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    let mut later = permission(3, &[EXAMPLE]);
    later.issued_at_ms = NOW + 60_000;
    desk.deliver(&later.sign()).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE), "a new answer of the person");
}

/// A permission can name several sites, and the library names only the whole one while it
/// waits.
#[tokio::test]
async fn each_row_of_an_unchecked_permission_is_removed_by_itself_and_only_once() {
    let desk = Desk::ready().await;
    let stranger = SigningKey::from_slice(&[8; 32]).unwrap();
    let unchecked = permission(1, &[EXAMPLE, OTHER]).sign_with(&stranger);
    desk.deliver(&unchecked).await.unwrap();
    let planes = page(&desk, true);
    for index in [0, 1] {
        for outcome in ["revoked", "not_found"] {
            let row = json!({"id": row_id(1, index)});
            let reply = ask(&planes, REVOKE, row).await.1;
            assert_eq!(reply, json!({"outcome": outcome}), "{index}");
        }
    }
    desk.outbox(false).await;
    assert_eq!(removals(&desk).len(), 2);
}

/// Nobody can write a removal for a group that the computer isn't in. The person has been
/// told that the permission is gone, so it's removed when the computer comes back.
#[tokio::test]
async fn what_is_removed_outside_the_group_never_counts_again() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Way {
        Page,
        GivenUp,
        AllComputers,
    }
    let two = json!("fleet-two");
    for (way, group) in [
        (Way::Page, Value::Null),
        (Way::Page, two.clone()),
        (Way::GivenUp, Value::Null),
        (Way::GivenUp, two),
        (Way::AllComputers, Value::Null),
    ] {
        for restarts in [false, true] {
            let case = format!("{way:?} {group} {restarts}");
            let mut desk = Desk::ready().await;
            for (number, key) in [(1, EXAMPLE), (2, OTHER)] {
                desk.deliver(&permission(number, &[key]).sign())
                    .await
                    .unwrap();
            }
            desk.outbox(false).await;
            desk.devices.say(|book| book["fleet_id"] = group.clone());
            desk.hear().await;
            for _ in 0..2 {
                let reply = match way {
                    Way::GivenUp => gives_up(&desk, "example.com").await,
                    _ => {
                        let fleet = everywhere().filter(|_| way == Way::AllComputers);
                        confirmed(&page(&desk, true), &row_id(1, 0), fleet).await
                    }
                };
                assert_eq!(reply["outcome"], "revoked", "{case}");
                assert_eq!(reply.get("fleet_revoke"), None, "{case}");
            }
            assert_eq!(
                saved(&desk)["wished_removals"].as_array().unwrap().len(),
                1,
                "{case}"
            );
            if restarts {
                desk.restart();
            }
            desk.clock.advance_ms(DAY);
            assert!(removals(&desk).is_empty(), "{case}");

            desk.devices.say(|_| {});
            desk.hear().await;
            let rows = list(&page(&desk, true), json!({})).await;
            let ids: Vec<_> = rows.iter().map(|row| row["id"].clone()).collect();
            assert_eq!(ids, [json!(row_id(2, 0))], "{case}: it isn't even listed");
            desk.caught_up().await;
            assert!(!desk.allows(SITE, COMPOSE), "{case}");
            assert!(desk.allows(OTHER_SITE, COMPOSE), "{case}");
            assert_eq!(saved(&desk).get("wished_removals"), None, "{case}");

            desk.outbox(false).await;
            let removals = removals(&desk);
            assert_eq!(removals.len(), 1, "{case}");
            let computers = match way {
                Way::AllComputers => json!("fleet"),
                _ => json!([HERE]),
            };
            assert_eq!(removals[0]["computers"], computers, "{case}");
            // Not the time of coming back: what the person allowed since they removed it
            // is a new answer.
            assert_eq!(removals[0]["issued_at_ms"], NOW, "{case}");
            let mut later = permission(3, &[EXAMPLE]);
            later.issued_at_ms = NOW + 60_000;
            desk.deliver(&later.sign()).await.unwrap();
            assert!(desk.allows(SITE, COMPOSE), "{case}");
            if way == Way::AllComputers {
                // The same request again gets the removal that was made for it.
                let reply = confirmed(&page(&desk, true), &row_id(1, 0), everywhere()).await;
                assert_eq!(reply["fleet_revoke"]["id"], removals[0]["id"], "{case}");
                assert!(desk.allows(SITE, COMPOSE), "{case}");
            }
        }
    }
}

/// The person allowed more with a tap, and this computer wants a check. Until then the older
/// permission counts, so it can be removed as well.
#[tokio::test]
async fn a_permission_that_a_waiting_one_would_replace_can_be_removed() {
    for (outside, by_the_fonso) in [(false, false), (false, true), (true, false), (true, true)] {
        let case = format!("outside {outside}, by the Fonso {by_the_fonso}");
        let desk = Desk::ready().await;
        desk.setting.say("tap_and_check");
        desk.deliver(&permission(1, &[EXAMPLE]).sign())
            .await
            .unwrap();
        let mut more = permission(2, &[EXAMPLE, OTHER]);
        more.replaces = vec![id(1)];
        let more = more.sign_with(&tap_key());
        desk.deliver(&more).await.unwrap();
        assert!(desk.allows(SITE, COMPOSE), "{case}");
        if outside {
            desk.devices.say(|book| book["fleet_id"] = Value::Null);
            desk.hear().await;
        }
        if by_the_fonso {
            assert_eq!(gives_up(&desk, "example.com").await["outcome"], "revoked");
        } else {
            let row = json!({"id": row_id(1, 0)});
            let reply = ask(&page(&desk, true), REVOKE, row).await.1;
            assert_eq!(reply, json!({"outcome": "revoked"}), "{case}");
        }
        if outside {
            desk.devices.say(|_| {});
            desk.hear().await;
            desk.caught_up().await;
        }
        assert!(!desk.allows(SITE, COMPOSE), "{case}");
        // The waiting one was given before the removal, so it doesn't bring the site back.
        desk.setting.say("tap");
        desk.deliver(&more).await.unwrap();
        assert!(!desk.allows(SITE, COMPOSE), "{case}");
        assert!(desk.allows(OTHER_SITE, COMPOSE), "{case}");
    }
}

/// A permission for emails has the same id form, and only its removal waits for Mail.
#[tokio::test]
async fn a_permission_for_emails_is_removed_outside_the_group_as_well() {
    let desk = Desk::ready().await;
    let row = signed_mail::sending(CEDAR, "ada@work.example", "anyone");
    desk.deliver(&Permission::new(1, vec![row]).sign())
        .await
        .unwrap();
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    let removed = ask(&page(&desk, true), REVOKE, json!({"id": row_id(1, 0)})).await;
    assert_eq!(removed.1, json!({"outcome": "revoked"}));
    desk.devices.say(|_| {});
    desk.caught_up().await;
    assert!(desk.rules.shared_rules().allows().await.is_empty());
}

#[tokio::test]
async fn a_wish_ends_when_its_permission_is_gone() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1, &[EXAMPLE]).sign())
        .await
        .unwrap();
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    gives_up(&desk, "example.com").await;
    desk.outbox(true).await;
    let mut file = saved(&desk);
    assert!(file.get("wished_removals").is_some(), "it's still held");
    file["state"]["records"] = json!([]);
    std::fs::write(desk.file(), file.to_string()).unwrap();
    desk.restart();
    assert_eq!(saved(&desk).get("wished_removals"), None);
}

/// The person has been told that it's removed, so it doesn't count although the removal
/// can't be written. Everything else goes on.
#[tokio::test]
async fn a_wish_that_finds_no_room_still_keeps_its_permission_from_counting() {
    let mut desk = Desk::ready().await;
    for (number, key) in [(1, EXAMPLE), (2, OTHER)] {
        desk.deliver(&permission(number, &[key]).sign())
            .await
            .unwrap();
    }
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    gives_up(&desk, "example.com").await;
    super::removal::fill_the_room_for_removals(&desk);
    desk.restart();
    desk.devices.say(|_| {});
    desk.caught_up().await;
    assert!(!desk.allows(SITE, COMPOSE));
    assert!(desk.allows(OTHER_SITE, COMPOSE));
    assert!(saved(&desk).get("wished_removals").is_some());
}

/// The file was lost, and with it a permission. Connected Devices delivers it again, so it
/// isn't gone.
#[tokio::test]
async fn during_a_pause_nobody_hears_that_an_unknown_permission_is_gone() {
    let mut desk = Desk::ready().await;
    let first = permission(1, &[EXAMPLE]).sign();
    desk.deliver(&first).await.unwrap();
    std::fs::remove_file(desk.file()).unwrap();
    desk.restart();
    desk.hear().await;

    let planes = page(&desk, true);
    let row = json!({"id": row_id(1, 0)});
    let (kind, reply) = ask(&planes, REVOKE, row.clone()).await;
    assert_eq!(kind, subc_protocol::FrameType::Error, "{reply}");
    assert_eq!(reply["code"], "permissions_unavailable");
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("still catching up"), "{message}");
    comes_again(&planes, &row_id(1, 0), None).await;

    // What has come can be removed, and is known to be gone afterwards.
    desk.deliver(&first).await.unwrap();
    for outcome in ["revoked", "not_found"] {
        let reply = confirmed(&planes, &row_id(1, 0), None).await;
        assert_eq!(reply["outcome"], outcome);
    }
    desk.caught_up().await;
    assert!(!desk.allows(SITE, COMPOSE));
    let reply = ask(&planes, REVOKE, json!({"id": row_id(5, 0)})).await.1;
    assert_eq!(reply, json!({"outcome": "not_found"}), "now it's known");
}

#[tokio::test]
async fn a_site_that_a_fonso_gives_up_during_a_pause_is_closed_for_what_is_on_its_way() {
    let mut desk = Desk::ready().await;
    let sites = permission(1, &[EXAMPLE, OTHER]).sign();
    desk.deliver(&sites).await.unwrap();
    std::fs::remove_file(desk.file()).unwrap();
    desk.restart();
    desk.hear().await;

    let nothing = json!({"outcome": "nothing_to_revoke", "revoked": 0});
    assert_eq!(gives_up(&desk, "example.com").await, nothing);
    // Nobody can share a private address, so nothing about it can come.
    let private = RevokeTarget::Origin("http://192.168.1.2".into());
    assert_eq!(gives_up_as(&desk, &cedar(), &private).await, nothing);
    let worker = GrantHolder::Worker {
        agent_id: CEDAR.into(),
        scope_ref: "one".into(),
    };
    let everything = RevokeTarget::Everything;
    assert_eq!(gives_up_as(&desk, &worker, &everything).await, nothing);
    desk.outbox(false).await;
    let removals = removals(&desk);
    assert_eq!(removals.len(), 1);
    assert_eq!(removals[0]["computers"], json!([HERE]));
    assert_eq!(
        removals[0]["cancels"],
        json!([{"subject": "ability:browser", "row_key": row_key(CEDAR, EXAMPLE)}])
    );

    // "Everything" can't be written down for what nobody has seen.
    let reply = gives_up_as(&desk, &cedar(), &everything).await;
    assert_eq!(reply["outcome"], "revoke_failed", "{reply}");
    assert_eq!(reply["reason"], "catching_up");
    desk.deliver(&sites).await.unwrap();
    desk.caught_up().await;
    assert!(!desk.allows(SITE, COMPOSE));
    assert!(desk.allows(OTHER_SITE, COMPOSE), "it was never named");
    assert_eq!(
        gives_up_as(&desk, &cedar(), &everything).await["outcome"],
        "revoked"
    );
    assert!(!desk.allows(OTHER_SITE, COMPOSE));
}

/// What is here goes at once, although more may come.
#[tokio::test]
async fn giving_up_everything_during_a_pause_removes_what_is_here() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1, &[EXAMPLE]).sign())
        .await
        .unwrap();
    super::durable::goes_away_and_comes_back(&desk).await;
    let reply = gives_up_as(&desk, &cedar(), &RevokeTarget::Everything).await;
    assert_eq!(reply["reason"], "catching_up", "{reply}");
    desk.caught_up().await;
    assert!(!desk.allows(SITE, COMPOSE));
}
