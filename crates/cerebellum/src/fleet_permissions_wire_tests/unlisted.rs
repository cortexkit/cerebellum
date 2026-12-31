//! Removing a permission that no list shows just then, although it's kept and can still
//! count. The person or the Fonso is told that it's removed, so it must never count
//! again without a new answer.

use super::mail_page::{ask, list, page};
use super::*;
use crate::authorization::COMPOSE;
use crate::browser_standing_grants::RevokeTarget;
use crate::fleet_permissions::tests::{by_device, phone, removal};
use crate::module_runtime::revokes::test_feed::{
    comes_again, confirmed, confirmed_by_itself, put_aside, running,
};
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
    cerebellum_permissions::retained_browser_ops::revoke_own_rows(&desk.grants, target, holder)
        .await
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
    desk.run_outbox(false).await;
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
    desk.run_outbox(false).await;
    assert_eq!(removals(&desk).len(), 2);
}

/// Nobody can write a removal for a group that the computer isn't in. The person has been
/// told that the permission is gone, so it's removed when the computer comes back.
#[tokio::test]
async fn what_is_removed_outside_the_group_never_counts_again() {
    #[derive(Clone, Copy, Debug)]
    enum Way {
        Page,
        GivenUp,
    }
    let two = json!("fleet-two");
    for (way, group) in [
        (Way::Page, Value::Null),
        (Way::Page, two.clone()),
        (Way::GivenUp, Value::Null),
        (Way::GivenUp, two),
    ] {
        for restarts in [false, true] {
            let case = format!("{way:?} {group} {restarts}");
            let mut desk = Desk::ready().await;
            for (number, key) in [(1, EXAMPLE), (2, OTHER)] {
                desk.deliver(&permission(number, &[key]).sign())
                    .await
                    .unwrap();
            }
            desk.run_outbox(false).await;
            desk.devices.say(|book| book["fleet_id"] = group.clone());
            desk.hear().await;
            for _ in 0..2 {
                let reply = match way {
                    Way::GivenUp => gives_up(&desk, "example.com").await,
                    Way::Page => confirmed(&page(&desk, true), &row_id(1, 0), None).await,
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

            desk.run_outbox(false).await;
            let removals = removals(&desk);
            assert_eq!(removals.len(), 1, "{case}");
            assert_eq!(removals[0]["computers"], json!([HERE]), "{case}");
            // Not the time of coming back: what the person allowed since they removed it
            // is a new answer.
            assert_eq!(removals[0]["issued_at_ms"], NOW, "{case}");
            let mut later = permission(3, &[EXAMPLE]);
            later.issued_at_ms = NOW + 60_000;
            desk.deliver(&later.sign()).await.unwrap();
            assert!(desk.allows(SITE, COMPOSE), "{case}");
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

/// While a tap is enough, the page shows only the newer permission. Its removal is meant
/// for the site, so the older one must not count again when a tap is no longer enough.
#[tokio::test]
async fn a_permission_that_was_replaced_doesnt_come_back_after_the_removal() {
    for by_the_fonso in [false, true] {
        let desk = Desk::ready().await;
        desk.setting.say("tap");
        desk.deliver(&permission(1, &[EXAMPLE]).sign())
            .await
            .unwrap();
        let mut newer = permission(2, &[EXAMPLE]);
        newer.replaces = vec![id(1)];
        desk.deliver(&newer.sign_with(&tap_key())).await.unwrap();
        assert!(desk.allows(SITE, COMPOSE));
        if by_the_fonso {
            assert_eq!(gives_up(&desk, "example.com").await["outcome"], "revoked");
        } else {
            let row = json!({"id": row_id(2, 0)});
            let reply = ask(&page(&desk, true), REVOKE, row).await.1;
            assert_eq!(reply, json!({"outcome": "revoked"}));
        }
        assert!(!desk.allows(SITE, COMPOSE), "by the Fonso {by_the_fonso}");
        desk.setting.say("tap_and_check");
        desk.hear().await;
        assert!(!desk.allows(SITE, COMPOSE), "by the Fonso {by_the_fonso}");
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
    desk.run_outbox(true).await;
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
    // The Fonso gave up the site, so a permission from before that comes only now is no new
    // answer. A later one is.
    desk.deliver(&permission(3, &[EXAMPLE]).sign())
        .await
        .unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    let rows = list(&page(&desk, true), json!({})).await;
    let ids: Vec<_> = rows.iter().map(|row| row["id"].clone()).collect();
    assert_eq!(ids, [json!(row_id(2, 0))]);
    let mut later = permission(4, &[EXAMPLE]);
    later.issued_at_ms = NOW + 60_000;
    desk.deliver(&later.sign()).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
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
    let name = "permissions.revoke.catching_up";
    crate::test_support::cause_samples::sample(name, kind, &reply);
    let message = reply["message"].as_str().unwrap();
    assert_eq!(
        message,
        crate::test_support::cause_samples::CATCHING_UP_MESSAGE
    );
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
    desk.run_outbox(false).await;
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

async fn moves_to(desk: &Desk, group: &Value) {
    desk.devices.say(|book| book["fleet_id"] = group.clone());
    desk.hear().await;
}

/// The other computers keep the permission until this one is back in the group and can write
/// the removal. So the person reads that it's pending, and not that it's done.
#[tokio::test]
async fn a_removal_on_all_computers_outside_the_group_is_confirmed_after_the_return() {
    for group in [Value::Null, json!("fleet-two")] {
        for restarts in [false, true] {
            let case = format!("{group} {restarts}");
            let mut desk = Desk::ready().await;
            for (number, key) in [(1, EXAMPLE), (2, OTHER)] {
                desk.deliver(&permission(number, &[key]).sign())
                    .await
                    .unwrap();
            }
            desk.run_outbox(false).await;
            moves_to(&desk, &group).await;
            // Approvals asks again each day. That is the same wish, from the same moment.
            for _ in 0..2 {
                put_aside(&page(&desk, true), &row_id(1, 0), everywhere()).await;
                if restarts {
                    desk.restart();
                    desk.hear().await;
                }
                assert!(confirmed_by_itself(&page(&desk, true)).await.is_empty());
                let wishes = saved(&desk)["wished_removals"].clone();
                assert_eq!(wishes.as_array().unwrap().len(), 1, "{case}");
                assert_eq!(wishes[0]["at_ms"], NOW, "{case}");
                desk.clock.advance_ms(DAY);
            }
            assert!(removals(&desk).is_empty(), "{case}");

            moves_to(&desk, &json!(FLEET)).await;
            if restarts {
                // It was carried out and not confirmed yet.
                desk.restart();
                desk.hear().await;
            }
            let planes = page(&desk, true);
            let confirms = confirmed_by_itself(&planes).await;
            assert_eq!(confirms.len(), 1, "{case}");
            desk.run_outbox(false).await;
            let removals = removals(&desk);
            assert_eq!(removals.len(), 1, "{case}");
            assert_eq!(removals[0]["computers"], "fleet", "{case}");
            assert_eq!(removals[0]["issued_at_ms"], NOW, "{case}");
            let record = cingulate_grant::canonicalize(removals[0].to_string().as_bytes());
            assert_eq!(
                confirms[0],
                json!({
                    "revoke_id": "rvk_true", "grant_id": row_id(1, 0), "outcome": "revoked",
                    "applied_at_ms": confirms[0]["applied_at_ms"],
                    "fleet_revoke": {
                        "id": removals[0]["id"], "digest": fingerprint(&record.unwrap()),
                    },
                }),
                "{case}"
            );
            assert!(confirmed_by_itself(&planes).await.is_empty(), "{case}");
            desk.restart();
            desk.hear().await;
            let planes = page(&desk, true);
            assert!(confirmed_by_itself(&planes).await.is_empty(), "{case}");

            desk.caught_up().await;
            assert!(!desk.allows(SITE, COMPOSE), "{case}");
            assert!(desk.allows(OTHER_SITE, COMPOSE), "{case}");
            // The person removed the site, so an older permission for it that comes only now
            // doesn't count either.
            let mut earlier = permission(4, &[EXAMPLE]);
            earlier.issued_at_ms = NOW - 1_000;
            desk.deliver(&earlier.sign()).await.unwrap();
            assert!(!desk.allows(SITE, COMPOSE), "{case}");
            // What the person has allowed since is a new answer, also if the same request
            // comes once more.
            let mut later = permission(3, &[EXAMPLE]);
            later.issued_at_ms = NOW + 60_000;
            desk.deliver(&later.sign()).await.unwrap();
            let again = confirmed(&planes, &row_id(1, 0), everywhere()).await;
            assert_eq!(again["fleet_revoke"], confirms[0]["fleet_revoke"], "{case}");
            assert!(desk.allows(SITE, COMPOSE), "{case}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_carried_out_during_the_read_clears_its_due_confirmation_before_ack() {
    use crate::grant_revokes::tests::FakeBus;
    use crate::module_runtime::revokes::stores;

    for fail_confirmation in [true, false] {
        let desk = Desk::ready().await;
        desk.deliver(&permission(1, &[EXAMPLE]).sign())
            .await
            .unwrap();
        moves_to(&desk, &Value::Null).await;
        let planes = page(&desk, true);
        let stores = stores(&planes.management, &planes.lease_clock);
        let row = row_id(1, 0);
        put_aside(&planes, &row, everywhere()).await;
        assert!(desk.grants.unconfirmed_removal().is_none());

        desk.grants.revoke_drain.begin();
        let bus = FakeBus::default();
        bus.report_outstanding_once();
        bus.fail_confirmation(fail_confirmation);
        bus.fail_acknowledgement(true);
        let reading = bus.step(stores);
        tokio::pin!(reading);
        tokio::select! {
            biased;
            _ = &mut reading => panic!("the feed must first wait for the request"),
            () = std::future::ready(()) => {}
        }
        // The store carries out the saved request after the reader checked for
        // due confirmations, but before the delivery reaches it.
        moves_to(&desk, &json!(FLEET)).await;
        let done = desk.grants.unconfirmed_removal().unwrap();
        let expected = json!({
            "revoke_id": "rvk_true",
            "grant_id": row,
            "outcome": "revoked",
            "applied_at_ms": NOW,
            "fleet_revoke": done.record,
        });
        bus.ask(&row, everywhere());
        assert!(!reading.await);
        assert!(!bus.is_empty());
        let prior_calls: &[&str] = if fail_confirmation {
            assert_eq!(bus.calls(), ["publish"]);
            assert!(bus.confirms().is_empty());
            assert_eq!(
                desk.grants.unconfirmed_removal().unwrap().revoke_id,
                done.revoke_id
            );
            bus.fail_confirmation(false);
            // The delivery still counts as outstanding while the reader sends
            // the store's confirmation. An empty count would end the startup
            // drain, letting the store's wake-up take the next pass instead.
            assert!(bus.step(stores).await);
            assert!(!bus.is_empty());
            &["publish", "publish", "published"]
        } else {
            &["publish", "published", "ack"]
        };
        assert_eq!(bus.calls(), prior_calls);
        assert_eq!(bus.confirms(), std::slice::from_ref(&expected));
        assert!(desk.grants.unconfirmed_removal().is_none());
        assert!(desk.grants.revoke_drain.draining());

        bus.fail_acknowledgement(false);
        assert!(bus.step(stores).await);
        assert_eq!(
            bus.calls(),
            [prior_calls, &["publish", "published", "ack"]].concat()
        );
        assert_eq!(bus.confirms(), [expected.clone(), expected]);
        assert!(bus.is_empty());
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn a_shared_wish_saved_before_mark_clear_fails_comes_again_without_confirmation() {
    use crate::grant_revokes::tests::{isolated_disk_drain, FakeBus};
    use crate::module_runtime::revokes::stores;

    let mut desk = Desk::new();
    let mark_path = desk.file().with_file_name("unread-revokes.json");
    Arc::get_mut(&mut desk.grants).unwrap().revoke_drain = isolated_disk_drain(mark_path.clone());
    desk.caught_up().await;
    desk.deliver(&permission(1, &[EXAMPLE]).sign())
        .await
        .unwrap();
    moves_to(&desk, &Value::Null).await;
    let planes = page(&desk, true);
    let stores = stores(&planes.management, &planes.lease_clock);
    let bus = FakeBus::default();
    bus.ask(&row_id(1, 0), everywhere());
    bus.reject_body(true);
    assert!(bus.step(stores).await);
    let saved_path = mark_path.with_extension("saved");
    std::fs::rename(&mark_path, &saved_path).unwrap();
    cerebellum_core::private_fs::create_dir(&mark_path).unwrap();

    bus.reject_body(false);
    assert!(!bus.step(stores).await);
    let wishes = saved(&desk)["wished_removals"].clone();
    assert_eq!(wishes.as_array().unwrap().len(), 1);
    assert!(!desk.grants.revoke_drain.ready());
    assert!(!bus.is_empty());
    assert!(bus.calls().is_empty());

    std::fs::remove_dir(&mark_path).unwrap();
    std::fs::rename(&saved_path, &mark_path).unwrap();
    assert!(bus.step(stores).await);
    assert_eq!(saved(&desk)["wished_removals"], wishes);
    assert!(!mark_path.exists());
    assert_eq!(bus.calls(), ["ack"]);
    assert!(bus.is_empty());
    assert!(desk.grants.unconfirmed_removal().is_none());
}

#[cfg(app_commands_reviewed)]
#[tokio::test(start_paused = true)]
async fn the_store_retries_delayed_confirmation_only_after_withdrawn_mail_returns() {
    use super::signed_mail::sending;
    use crate::email_rules::matching::Path;
    use crate::fleet_permissions::tests::mail::{cutoff, here, scope, ACME, ADA};
    use crate::grant_revokes::tests::FakeBus;
    use crate::mail_handoffs::Signal;
    use crate::module_runtime::revokes::stores;
    use crate::permission_revoke::StoreError;

    let desk = Desk::ready().await;
    desk.deliver(&permission(1, &[EXAMPLE]).sign())
        .await
        .unwrap();
    desk.deliver(&Permission::new(2, vec![sending(CEDAR, ADA, ACME)]).sign())
        .await
        .unwrap();
    let rule_id = row_id(2, 0);
    let drain = &desk.grants.revoke_drain;
    let to = ["reader@acme.com".to_owned()];
    let scope = scope(CEDAR, ADA, &to);
    let computer = here();
    let evaluated = desk
        .rules
        .evaluate(
            scope,
            || std::future::ready(Some(computer.clone())),
            drain,
            cutoff(),
        )
        .await
        .unwrap();
    assert!(
        matches!(&evaluated.path, Path::Covered(allows) if allows == std::slice::from_ref(&rule_id))
    );
    let handoff = desk
        .rules
        .with_commit_rules(cutoff(), |rules| {
            let marked = rules
                .authorize(scope, &evaluated, Some(&computer), drain)
                .unwrap();
            rules
                .authorize_issue(scope, &marked, Some(&computer))
                .unwrap()
        })
        .await
        .unwrap();
    let outstanding = desk
        .rules
        .handoffs
        .register(CEDAR, Signal::default(), Some(handoff));
    let planes = page(&desk, true);
    let stores = stores(&planes.management, &planes.lease_clock);
    assert!(matches!(
        crate::permissions::revoke_without_device_check(&planes, &rule_id, None).await,
        Err(StoreError::HandoffOutstanding)
    ));

    moves_to(&desk, &Value::Null).await;
    put_aside(&planes, &row_id(1, 0), everywhere()).await;
    moves_to(&desk, &json!(FLEET)).await;
    let done = desk.grants.unconfirmed_removal().unwrap();
    assert!(desk.grants.revoke_drain.ready());

    let empty = FakeBus::default();
    empty.fail_confirmation(true);
    assert!(!empty.step(stores).await);
    assert!(
        empty.calls().is_empty(),
        "published before the withdrawn Send returned"
    );
    drop(outstanding);
    assert!(!empty.step(stores).await);
    assert_eq!(empty.calls(), ["publish"]);
    assert_eq!(
        desk.grants.unconfirmed_removal().unwrap().revoke_id,
        done.revoke_id
    );

    empty.fail_confirmation(false);
    assert!(empty.step(stores).await);
    assert_eq!(empty.calls(), ["publish", "publish", "published"]);
    assert_eq!(empty.confirms()[0]["fleet_revoke"], json!(done.record));
    assert!(desk.grants.unconfirmed_removal().is_none());
}

/// The reader as the module runs it: after a start, what a person allowed on a card counts
/// only once the queue is empty.
#[tokio::test]
async fn a_removal_that_waits_for_the_group_holds_up_nothing_else() {
    let desk = Desk::ready().await;
    for (number, key) in [(1, EXAMPLE), (2, OTHER)] {
        desk.deliver(&permission(number, &[key]).sign())
            .await
            .unwrap();
    }
    moves_to(&desk, &Value::Null).await;
    let planes = page(&desk, true);
    let (queue, reader) = running(&planes);
    let until = async |what: &dyn Fn() -> bool| {
        let waiting = async {
            while !what() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        let limit = std::time::Duration::from_secs(20);
        tokio::time::timeout(limit, waiting).await.unwrap();
    };
    queue.ask(&row_id(1, 0), everywhere());
    until(&|| queue.is_empty() && desk.grants.revoke_drain.ready()).await;
    assert!(queue.confirms().is_empty());
    queue.ask(&row_id(2, 0), None);
    until(&|| queue.confirms().len() == 1).await;
    assert_eq!(queue.confirms()[0]["grant_id"], row_id(2, 0));

    // Nothing else comes, and it's confirmed all the same.
    moves_to(&desk, &json!(FLEET)).await;
    until(&|| queue.confirms().len() == 2).await;
    assert_eq!(queue.confirms()[1]["revoke_id"], "rvk_true");
    reader.abort();
}

/// This computer has lost the permission meanwhile, or has removed it for itself before. The
/// others still have it, and the wish knows what to name.
#[tokio::test]
async fn a_removal_on_all_computers_reaches_the_others_whatever_is_left_here() {
    for lost in [true, false] {
        let mut desk = Desk::ready().await;
        desk.deliver(&permission(1, &[EXAMPLE]).sign())
            .await
            .unwrap();
        if !lost {
            confirmed(&page(&desk, true), &row_id(1, 0), None).await;
            desk.run_outbox(false).await;
            desk.devices.calls.lock().unwrap().clear();
        }
        moves_to(&desk, &Value::Null).await;
        put_aside(&page(&desk, true), &row_id(1, 0), everywhere()).await;
        if lost {
            let mut file = saved(&desk);
            file["state"]["records"] = json!([]);
            std::fs::write(desk.file(), file.to_string()).unwrap();
            desk.restart();
        }
        moves_to(&desk, &json!(FLEET)).await;
        let confirms = confirmed_by_itself(&page(&desk, true)).await;
        assert_eq!(confirms.len(), 1, "lost {lost}");
        desk.run_outbox(false).await;
        let removals = removals(&desk);
        assert_eq!(removals.len(), 1, "lost {lost}");
        assert_eq!(removals[0]["computers"], "fleet");
        assert_eq!(removals[0]["cancels"][0]["grant_id"], id(1));
        assert_eq!(confirms[0]["fleet_revoke"]["id"], removals[0]["id"]);
    }
}

/// The person removed the row. In the group that this computer is in now, that is done at
/// once, but it says nothing about the group of the reviewed permission.
#[tokio::test]
async fn the_same_row_from_two_groups_is_confirmed_with_the_removal_for_the_reviewed_one() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1, &[EXAMPLE]).sign())
        .await
        .unwrap();
    moves_to(&desk, &json!("fleet-two")).await;
    let mut second = permission(2, &[EXAMPLE]);
    second.fleet_id = "fleet-two".into();
    let planes = page(&desk, true);
    let container = URL_SAFE_NO_PAD.encode(second.sign());
    desk.grants.deliver_shared(&container).await.unwrap();
    assert_eq!(list(&planes, json!({})).await.len(), 1);
    put_aside(&planes, &row_id(1, 0), everywhere()).await;
    assert!(list(&planes, json!({})).await.is_empty());
    assert!(confirmed_by_itself(&planes).await.is_empty());

    moves_to(&desk, &json!(FLEET)).await;
    let confirms = confirmed_by_itself(&planes).await;
    assert_eq!(confirms.len(), 1);
    desk.run_outbox(false).await;
    let removals = removals(&desk);
    let record = removals.iter().find(|record| record["fleet_id"] == FLEET);
    assert_eq!(confirms[0]["fleet_revoke"]["id"], record.unwrap()["id"]);
}

/// Neither the permission nor a wish nor a removal is here, for example because the file was
/// lost, so this program can't write the removal. The confirmation then names none, and no
/// error either: an error would keep Approvals from ever asking again, also after the computer
/// has joined the group.
#[tokio::test]
async fn a_removal_that_cant_be_written_is_confirmed_without_one() {
    let desk = Desk::ready().await;
    moves_to(&desk, &Value::Null).await;
    for _ in 0..2 {
        let reply = confirmed(&page(&desk, true), &row_id(1, 0), everywhere()).await;
        assert_eq!(reply["outcome"], "not_found");
        assert_eq!(reply.get("fleet_revoke"), None);
        assert_eq!(reply.get("fleet_error"), None);
        assert_eq!(saved(&desk).get("wished_removals"), None);
    }
}

/// The person asks for a removal on all computers, and the permission is already gone here.
/// Approvals gets the id and the digest of a removal that it can look up, and the same
/// request once more changes nothing.
#[tokio::test]
async fn a_removal_of_what_is_gone_already_names_a_removal_that_exists() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Before {
        /// The permission never came here.
        Nothing,
        /// Removed on all computers here, and Connected Devices hasn't brought the signed
        /// form back.
        Here,
        /// The signed form is here as well.
        HereAndSigned,
        /// Removed on all computers with the phone.
        ByThePhone,
    }
    use Before::*;
    for (before, group) in [
        (Nothing, json!(FLEET)),
        (Here, Value::Null),
        (Here, json!("fleet-two")),
        (HereAndSigned, Value::Null),
        (ByThePhone, Value::Null),
        (ByThePhone, json!("fleet-two")),
    ] {
        let case = format!("{before:?}, now in {group}");
        let mut desk = Desk::ready().await;
        let key = row_key(CEDAR, EXAMPLE);
        if before != Nothing {
            desk.deliver(&permission(1, &[EXAMPLE]).sign())
                .await
                .unwrap();
        }
        let earlier = match before {
            Nothing => None,
            Here | HereAndSigned => {
                let (removed, signed) = desk.remove_everywhere(1, &key).await;
                assert!(removed, "{case}");
                if before == HereAndSigned {
                    desk.deliver(&signed).await.unwrap();
                }
                Some(signed)
            }
            ByThePhone => {
                let signed = removal(20, 1);
                desk.deliver(&signed).await.unwrap();
                Some(signed)
            }
        };
        moves_to(&desk, &group).await;

        let first = confirmed(&page(&desk, true), &row_id(1, 0), everywhere()).await;
        assert_eq!(first["outcome"], "not_found", "{case}");
        assert_eq!(first.get("fleet_error"), None, "{case}");
        desk.run_outbox(false).await;
        let record = match earlier {
            Some(signed) => serde_json::from_slice::<Value>(&signed).unwrap()["record"].clone(),
            None => removals(&desk).pop().unwrap(),
        };
        assert_eq!(record["computers"], "fleet", "{case}");
        let canonical = cingulate_grant::canonicalize(record.to_string().as_bytes()).unwrap();
        let named = json!({"id": record["id"], "digest": fingerprint(&canonical)});
        assert_eq!(first["fleet_revoke"], named, "{case}");

        let (file, asked) = (std::fs::read(desk.file()).unwrap(), removals(&desk).len());
        for restarts in [false, true] {
            if restarts {
                desk.restart();
                desk.hear().await;
            }
            let again = confirmed(&page(&desk, true), &row_id(1, 0), everywhere()).await;
            assert_eq!(again["outcome"], "not_found", "{case}");
            assert_eq!(again["fleet_revoke"], named, "{case}");
        }
        desk.run_outbox(false).await;
        assert_eq!(std::fs::read(desk.file()).unwrap(), file, "{case}");
        assert_eq!(removals(&desk).len(), asked, "{case}");
    }
}

/// Anybody can send a removal that nobody has checked, and one for a single computer leaves
/// the permission on the others. Neither is named.
#[tokio::test]
async fn only_a_checked_removal_on_all_computers_is_named() {
    let desk = Desk::ready().await;
    let record = Record::Revoke(Revoke {
        id: id(20),
        fleet_id: FLEET.into(),
        issuer: "cerebellum".into(),
        computers: Computers::Fleet,
        cancels: vec![Cancel::Grant {
            grant_id: id(1),
            row_key: None,
            action_id: None,
        }],
        issued_at_ms: NOW,
    });
    let stranger = SigningKey::from_slice(&[8; 32]).unwrap();
    desk.deliver(&by_device(&record, &stranger, None))
        .await
        .unwrap();
    let Record::Revoke(mut here_only) = record else {
        unreachable!("it was made above");
    };
    here_only.id = id(21);
    here_only.computers = Computers::Listed(vec![HERE.into()]);
    let here_only = Record::Revoke(here_only);
    desk.deliver(&by_device(&here_only, &phone(), None))
        .await
        .unwrap();
    moves_to(&desk, &Value::Null).await;
    let reply = confirmed(&page(&desk, true), &row_id(1, 0), everywhere()).await;
    assert_eq!(reply["outcome"], "not_found");
    assert_eq!(reply.get("fleet_revoke"), None);
    assert_eq!(reply.get("fleet_error"), None);
}

/// There is no room for another removal. If an earlier one has told the other computers, the
/// request is answered with it. Otherwise it stays open.
#[tokio::test]
async fn without_room_an_earlier_removal_answers_or_the_request_comes_again() {
    for earlier in [true, false] {
        let mut desk = Desk::ready().await;
        if earlier {
            desk.deliver(&permission(1, &[EXAMPLE]).sign())
                .await
                .unwrap();
            desk.deliver(&removal(20, 1)).await.unwrap();
        }
        // There has to be a file for the room to be filled in.
        desk.deliver(&permission(2, &[OTHER]).sign()).await.unwrap();
        super::removal::fill_the_room_for_removals(&desk);
        desk.restart();
        desk.caught_up().await;
        let planes = page(&desk, true);
        if earlier {
            let reply = confirmed(&planes, &row_id(1, 0), everywhere()).await;
            assert_eq!(reply["outcome"], "not_found");
            assert_eq!(reply["fleet_revoke"]["id"], id(20));
        } else {
            comes_again(&planes, &row_id(1, 0), everywhere()).await;
        }
    }
}
