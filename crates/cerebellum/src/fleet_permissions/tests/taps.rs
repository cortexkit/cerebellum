//! Permissions that a person gave with a mere tap. Approvals says whether that is
//! enough on this computer.

use std::time::Duration;

use tokio::time::Instant;

use super::mail_page::{ask, list, page, row_id};
use super::*;
use crate::authorization::COMPOSE;
use crate::permissions::{LIST, RECORD, REVOKE};

const SITE: &str = "https://www.example.com";
const OTHER: &str = "https://www.example.org";
const MARBLE: &str = "agent-marble";

fn permission(number: u64) -> Permission {
    Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")])
}

fn tapped(number: u64) -> Vec<u8> {
    permission(number).sign_with(&tap_key())
}

fn waits(reason: &str) -> Option<(String, Option<String>)> {
    Some(("waiting".into(), Some(reason.into())))
}

fn applied() -> Option<(String, Option<String>)> {
    Some(("applied".into(), None))
}

fn asked(desk: &Desk) -> usize {
    desk.setting.asked.load(Ordering::SeqCst)
}

/// The rows of the page that wait for the person, by their ids.
async fn waiting(desk: &Desk) -> Vec<String> {
    let rows = list(&page(desk, true), json!({})).await;
    let waiting = rows.iter().filter(|row| row.get("waiting").is_some());
    waiting
        .map(|row| {
            assert_eq!(row["waiting"], json!({"reason": "needs_check"}));
            row["id"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[tokio::test]
async fn a_tap_is_enough_only_where_approvals_says_so_at_this_delivery() {
    for (case, reply, expected) in [
        (
            "tap",
            Some(json!({"result": {"card_check": "tap"}})),
            applied(),
        ),
        (
            "tap_and_check",
            Some(json!({"result": {"card_check": "tap_and_check"}})),
            waits("needs_check"),
        ),
        ("nobody", None, waits("guard_unavailable")),
        (
            "a later word",
            Some(json!({"result": {"card_check": "never"}})),
            waits("guard_unavailable"),
        ),
        (
            "another reply",
            Some(json!({"card_check": "tap"})),
            waits("guard_unavailable"),
        ),
    ] {
        let desk = Desk::ready().await;
        *desk.setting.reply.lock().unwrap() = reply;
        desk.deliver(&tapped(1)).await.unwrap();
        assert_eq!(desk.answer(1), expected, "{case}");
        assert_eq!(desk.allows(SITE, COMPOSE), expected == applied(), "{case}");
        let listed = list(&page(&desk, true), json!({})).await.len();
        let shown = expected != waits("guard_unavailable");
        assert_eq!(listed, usize::from(shown), "{case}");

        // The next delivery asks again, and what is said then counts.
        desk.setting.say("tap");
        desk.deliver(&tapped(1)).await.unwrap();
        assert_eq!(desk.answer(1), applied(), "{case}");
        assert!(desk.allows(SITE, COMPOSE), "{case}");
        assert_eq!(asked(&desk), 2, "{case}");
        assert!(waiting(&desk).await.is_empty(), "{case}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_delivery_waits_a_second_for_approvals_and_then_the_permission_waits() {
    let desk = Desk::ready().await;
    desk.setting.say("tap");
    desk.setting.hangs.store(true, Ordering::SeqCst);
    let start = Instant::now();
    desk.deliver(&tapped(1)).await.unwrap();
    assert_eq!(start.elapsed().as_secs(), 1);
    assert_eq!(desk.answer(1), waits("guard_unavailable"));
    assert!(!desk.allows(SITE, COMPOSE));
    assert!(waiting(&desk).await.is_empty());
}

/// The step waits for whatever else is being done with the permissions, an email for
/// example. The person can change the setting meanwhile.
#[tokio::test(start_paused = true)]
async fn an_answer_that_is_old_when_the_step_begins_lets_nothing_count() {
    for (wait, expected) in [(1, applied()), (3, waits("guard_unavailable"))] {
        let desk = Desk::ready().await;
        desk.setting.say("tap");
        let container = URL_SAFE_NO_PAD.encode(tapped(1));
        let held = desk.grants.fleet.mail().lock().await;
        let released = async {
            tokio::time::sleep(Duration::from_secs(wait)).await;
            drop(held);
        };
        let (delivered, ()) = tokio::join!(desk.grants.deliver_shared(&container), released);
        delivered.unwrap();
        assert_eq!(desk.answer(1), expected, "{wait} seconds");
        assert_eq!(desk.allows(SITE, COMPOSE), wait == 1, "{wait} seconds");
        // The next delivery asks again.
        desk.deliver(&tapped(1)).await.unwrap();
        assert!(desk.allows(SITE, COMPOSE), "{wait} seconds");
    }
}

/// They count whatever that setting says, so they must not wait for Approvals.
#[tokio::test(start_paused = true)]
async fn nothing_but_the_delivery_of_a_permission_asks_approvals() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1).sign()).await.unwrap();
    assert_eq!(asked(&desk), 1);
    desk.setting.hangs.store(true, Ordering::SeqCst);
    let start = Instant::now();
    let no = signed_mail::No::new(
        9,
        vec![signed_mail::no_email(signed_mail::one(CEDAR), None)],
    );
    for record in [removal(20, 1), no.sign(), no.lift(10)] {
        desk.deliver(&record).await.unwrap();
    }
    assert!(!desk.allows(SITE, COMPOSE));
    desk.grants.held_shared(None).await.unwrap();
    desk.caught_up().await;
    desk.outbox(true).await;
    waiting(&desk).await;
    assert_eq!(start.elapsed(), Duration::ZERO);
    assert_eq!(asked(&desk), 1);
}

#[tokio::test]
async fn what_counted_once_stays_when_the_setting_gets_stricter() {
    let mut desk = Desk::ready().await;
    desk.setting.say("tap");
    desk.deliver(&tapped(1)).await.unwrap();
    desk.setting.say("tap_and_check");
    desk.deliver(&tapped(1)).await.unwrap();
    assert_eq!(desk.answer(1), applied());
    assert!(desk.allows(SITE, COMPOSE));
    desk.restart();
    desk.deliver(&tapped(1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    assert!(waiting(&desk).await.is_empty());
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
}

/// Approvals is asked only at a delivery, but every step looks at every record. Its
/// answer has to last until the next delivery if it says that the person is needed, and
/// must not last if it lets something count.
#[tokio::test]
async fn between_two_deliveries_a_permission_keeps_waiting_for_the_person() {
    let desk = Desk::ready().await;
    desk.setting.say("tap_and_check");
    desk.deliver(&tapped(1)).await.unwrap();
    let id = row_id(1, 0);
    let still = async |step: &str| {
        assert_eq!(waiting(&desk).await, [&*id], "{step}");
        let answer = desk.answer(1);
        assert!(answer.is_none() || answer == waits("needs_check"), "{step}");
        assert!(!desk.allows(SITE, COMPOSE), "{step}");
    };
    still("the delivery").await;
    desk.outbox(false).await;
    still("the report").await;
    // Not even a setting that has changed since is used before the next delivery.
    desk.setting.say("tap");
    desk.deliver(&removal(20, 7)).await.unwrap();
    still("a delivered removal").await;
    desk.devices
        .say(|book| book["devices"][0]["registered_at_ms"] = json!(2));
    desk.hear().await;
    still("a message of the key book").await;
    desk.outbox(true).await;
    still("the outbox").await;
    let reports = desk.devices.calls_of(carrier::REPORT);
    let mine = reports
        .iter()
        .filter(|report| report["record_id"] == json!(super::id(1)));
    assert_eq!(mine.count(), 1, "one answer, told once");

    // No answer replaces it as well.
    *desk.setting.reply.lock().unwrap() = None;
    desk.deliver(&permission(2).sign()).await.unwrap();
    assert!(waiting(&desk).await.is_empty());
    assert_eq!(desk.answer(1), waits("guard_unavailable"));
}

#[tokio::test]
async fn an_earlier_yes_lets_nothing_count_in_a_step_that_didnt_ask() {
    let desk = Desk::ready().await;
    desk.setting.say("tap");
    // Nobody can check it when it comes, and nobody has asked again when the keys come.
    desk.devices.go_silent();
    desk.deliver(&tapped(1)).await.unwrap();
    desk.setting.say("tap_and_check");
    desk.devices.say(|_| {});
    desk.hear().await;
    desk.outbox(true).await;
    assert_eq!(desk.answer(1), None, "the answer was taken over");
    assert!(!desk.allows(SITE, COMPOSE));
    assert!(waiting(&desk).await.is_empty());
    desk.deliver(&tapped(1)).await.unwrap();
    assert_eq!(desk.answer(1), waits("needs_check"));
}

#[tokio::test]
async fn the_permissions_page_shows_what_waits_for_the_person_and_can_remove_it() {
    let desk = Desk::ready().await;
    desk.setting.say("tap_and_check");
    let sites = [EXAMPLE, "domain:example.org"].map(|key| site(CEDAR, key, "browse"));
    let container = Permission::new(1, sites.to_vec()).sign_with(&tap_key());
    desk.deliver(&container).await.unwrap();
    let rows = list(&page(&desk, true), json!({})).await;
    assert_eq!(rows.len(), 2);
    let record: Value = serde_json::from_slice(&container).unwrap();
    let digest = {
        let bytes = cingulate_grant::canonicalize(record["record"].to_string().as_bytes());
        fingerprint(&bytes.unwrap())
    };
    assert_eq!(
        rows[0],
        json!({
            "id": row_id(1, 0),
            "agent_id": CEDAR,
            "holder": {"kind": "agent", "agent_id": CEDAR},
            "module": "cerebellum",
            "subject_label": "example.com and its subdomains: Browse",
            "scope": "site",
            "scope_label": "example.com and its subdomains, in the Fonso's own browser. Only over HTTPS on the standard port (443).",
            "words": {
                "subject_label":{"code":"website_permission","values":{"access":"browse","reach":"with_subdomains","site":"example.com"}},
                "scope_label":{"join":"sentences","of":[
                    {"code":"site_with_subdomains_in_browser","values":{"browser":"own","site":"example.com"}},
                    {"code":"only_over_https"},
                ]},
            },
            "granted_at_ms": NOW - 999,
            "fleet": {
                "grant_id": id(1),
                "record_digest": digest,
                "row_key": row_key(CEDAR, EXAMPLE),
                "computers": [HERE, ELSEWHERE],
            },
            "waiting": {"reason": "needs_check"},
        })
    );
    let of_marble = json!({"agent_id": MARBLE});
    assert!(list(&page(&desk, true), of_marble).await.is_empty());

    // An Approvals that can't have it confirmed would show it as if it counted.
    let older = page(&desk, false);
    let listed = ask(&older, LIST, json!({})).await.1;
    assert_eq!(listed, json!({"grants": [], "incomplete": true}));

    let planes = page(&desk, true);
    let first = || json!({"id": row_id(1, 0)});
    assert_eq!(
        ask(&planes, RECORD, first()).await.1["container_b64url"],
        URL_SAFE_NO_PAD.encode(&container)
    );
    let removed = ask(&planes, REVOKE, first()).await.1;
    assert_eq!(removed, json!({"outcome": "revoked"}));
    let removed = ask(&planes, REVOKE, first()).await.1;
    assert_eq!(removed, json!({"outcome": "not_found"}));
    assert_eq!(ask(&planes, RECORD, first()).await.1["code"], "not_found");
    assert_eq!(waiting(&desk).await, [row_id(1, 1)]);

    // Neither the setting nor the person's check brings the removed row back.
    desk.setting.say("tap");
    desk.deliver(&container).await.unwrap();
    assert!(desk.allows(OTHER, COMPOSE) && !desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_waiting_permission_can_be_removed_on_every_computer() {
    let desk = Desk::ready().await;
    desk.setting.say("tap_and_check");
    desk.deliver(&tapped(1)).await.unwrap();
    let (was_here, _) = desk.remove_everywhere(1, &row_key(CEDAR, EXAMPLE)).await;
    assert!(was_here);
    assert!(waiting(&desk).await.is_empty());
    desk.setting.say("tap");
    desk.deliver(&tapped(1)).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_waiting_permission_counts_once_the_person_has_confirmed_it() {
    let desk = Desk::ready().await;
    desk.setting.say("tap_and_check");
    for number in [1, 2] {
        desk.deliver(&tapped(number)).await.unwrap();
    }
    assert_eq!(waiting(&desk).await.len(), 2);
    // The same record, signed after a check.
    desk.deliver(&permission(1).sign()).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    // A new record in place of the old one, as the Permissions page makes it.
    let mut confirmed = permission(3);
    confirmed.replaces = vec![id(2)];
    desk.deliver(&confirmed.sign()).await.unwrap();
    assert!(waiting(&desk).await.is_empty());
    let rows = desk.grants.shared_rows();
    let counting: Vec<_> = rows.iter().map(|row| row.id().to_owned()).collect();
    assert_eq!(counting, [row_id(1, 0), row_id(3, 0)]);
}

/// Whoever holds a phone without its owner's face, finger or code could otherwise let
/// emails go. Not even a confirmation is offered for such a record.
#[tokio::test]
async fn a_permission_to_send_emails_never_counts_by_a_tap() {
    let row = signed_mail::sending(CEDAR, "ada@work.example", "exact:boss@acme.com");
    let email = Permission::new(1, vec![row]);
    for setting in ["tap", "tap_and_check"] {
        let desk = Desk::ready().await;
        desk.setting.say(setting);
        let allows = async || desk.rules.shared_rules().allows().await.len();
        desk.deliver(&email.sign_with(&tap_key())).await.unwrap();
        assert_eq!(desk.answer(1), waits("guard_unavailable"), "{setting}");
        assert_eq!(allows().await, 0, "{setting}");
        assert!(list(&page(&desk, true), json!({})).await.is_empty());
        desk.deliver(&email.sign()).await.unwrap();
        assert_eq!(allows().await, 1, "{setting}");
    }
}

/// What a record says that nobody has checked is only the claim of whoever sent it.
#[tokio::test]
async fn an_unchecked_permission_is_never_offered_for_confirmation() {
    let desk = Desk::ready().await;
    desk.setting.say("tap_and_check");
    let stranger = SigningKey::from_slice(&[8; 32]).unwrap();
    desk.deliver(&permission(2).sign_with(&stranger))
        .await
        .unwrap();
    assert_eq!(desk.answer(2), waits("signer_unknown"));
    desk.devices.go_silent();
    desk.deliver(&tapped(1)).await.unwrap();
    assert!(waiting(&desk).await.is_empty());
    for number in [1, 2] {
        let row = json!({"id": row_id(number, 0)});
        let reply = ask(&page(&desk, true), RECORD, row).await.1;
        assert_eq!(reply["code"], "not_found");
    }
    desk.devices.say(|_| {});
    desk.deliver(&tapped(1)).await.unwrap();
    assert_eq!(waiting(&desk).await, [row_id(1, 0)]);
}

#[tokio::test]
async fn a_deleted_fonso_has_nothing_that_waits() {
    let desk = Desk::ready().await;
    desk.setting.say("tap_and_check");
    desk.deliver(&tapped(1)).await.unwrap();
    assert!(desk.grants.agents_with_rows().contains(CEDAR));
    desk.grants
        .remove_agent(CEDAR, &mut Counts::default())
        .await
        .unwrap();
    assert!(waiting(&desk).await.is_empty());
    assert!(!desk.grants.agents_with_rows().contains(CEDAR));
    desk.deliver(&tapped(1)).await.unwrap();
    assert!(waiting(&desk).await.is_empty());
}
