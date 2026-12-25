//! A "Don't allow" that was said on the Permissions page of this computer and counts here
//! alone: after the computer has left the group, and when nobody will ever sign it. Whether
//! an email may go is asked where every send asks it.

use std::slice;

use subc_protocol::FrameType;
use tokio::time::Instant;

use super::forbid::{no_to, no_to_press, one_row, page_of, HOME, PRESS, WORK};
use super::mail_page::{ask, list};
use super::signed_mail::{no_email, one, No};
use super::*;
use crate::cingulate_client::{desk::ConsentDesk, features::CingulateFeatures, ScriptedCingulate};
use crate::email_rules::matching::{Path, SendScope};
use crate::email_rules::{ComputerId, Effect};
use crate::management_dispatch::email::tests::{Setup, AGENT, SELF_ID};
use crate::permissions::{LIST, RECORD, REVOKE};

const PRESS_KEY: &str = "exact:press@example.com";

/// The page of an Approvals that has the person checked before it asks to remove a "Don't
/// allow".
fn checking_page(desk: &Desk) -> Setup {
    let mut page = page_of(desk);
    let approvals = ScriptedCingulate::new();
    approvals.report_features(Some(CingulateFeatures {
        permissions_sign: true,
        deny_revoke_check: true,
        ..Default::default()
    }));
    page.planes.consent = Arc::new(ConsentDesk::new(Arc::new(approvals)));
    page
}

impl Desk {
    /// Connected Devices says that this computer is in this group now, or in none.
    async fn moves_to(&self, group: Option<&str>) {
        self.devices.say(|book| book["fleet_id"] = json!(group));
        self.hear().await;
    }

    /// What a send finds out before there is a card. The page writes its rules under an id
    /// of its own, so both are asked.
    async fn blocks(&self, to: &str) -> bool {
        self.blocks_as(HERE, to).await || self.blocks_as(SELF_ID, to).await
    }

    async fn blocks_as(&self, computer: &str, to: &str) -> bool {
        let here = || std::future::ready(ComputerId::from_connected_devices_self(computer.into()));
        let to = [to.to_owned()];
        let scope = SendScope {
            agent_id: AGENT,
            mail_account_id: "work",
            sender: "Ada@work.example",
            recipients: &to,
        };
        let drain = &self.grants.revoke_drain;
        let soon = Instant::now() + std::time::Duration::from_secs(10);
        let found = self.rules.evaluate(scope, here, drain, soon).await;
        matches!(found.unwrap().path, Path::Blocked)
    }

    /// Whether health says that a "Don't allow" has ended here with its group.
    fn says_that_one_ended(&self) -> bool {
        let said = self.health();
        said.iter().any(|one| one.contains("isn't in that group"))
    }
}

/// Said here, and signed by this computer or by nobody yet, it doesn't matter where the
/// computer goes and how often the program starts again.
#[tokio::test]
async fn a_no_said_here_goes_on_here_when_the_computer_leaves_the_group() {
    for signed in [false, true] {
        for next in [None, Some("fleet-two")] {
            let mut desk = Desk::ready().await;
            // Otherwise the email would ask in any case.
            desk.rule_here(Effect::Allow).await;
            let mut row = one_row(&page_of(&desk).save(no_to_press()).await);
            if signed {
                let container = desk.signed_no().await;
                desk.deliver(&container).await.unwrap();
            }
            let handed_over = desk.devices.calls_of(carrier::SIGN_DENY).len();
            desk.moves_to(next).await;
            row.as_object_mut().unwrap().remove("fleet");
            for time in ["at once", "after a start", "after another start"] {
                let case = format!("signed {signed}, to {next:?}, {time}");
                assert!(desk.blocks(PRESS).await, "{case}");
                assert!(!desk.blocks("other@example.com").await, "{case}");
                assert!(!desk.says_that_one_ended(), "{case}");
                // The list shows it, also where Approvals can't have anything signed.
                for can_sign in [true, false] {
                    let page = super::mail_page::page(&desk, can_sign);
                    let (_, listed) = ask(&page, LIST, json!({})).await;
                    // In another group, something of that one may be missing.
                    assert_eq!(listed.get("incomplete").is_some(), next.is_some(), "{case}");
                    let rows = listed["grants"].as_array().unwrap();
                    assert_eq!(rows.len(), 2, "{case}: {listed}");
                    assert!(rows.contains(&row), "{case}: {listed}");
                    let stopped = rows.iter().find(|one| one["effect"] != "deny").unwrap();
                    assert_eq!(stopped["stopped_by"], row["id"], "{case}");
                }
                // It isn't a record of a group any more, and no rule that can be edited.
                let page = page_of(&desk);
                let id = json!({"id": row["id"]});
                let (_, reply) = ask(&page.planes, RECORD, id).await;
                assert_eq!(reply["code"], "not_found", "{case}");
                let mut edit = no_to_press();
                edit["replaces"] = row["id"].clone();
                let reply = page.save(edit).await;
                assert_eq!(reply, json!({"outcome": "rule_unknown"}), "{case}");
                desk.outbox(true).await;
                // The next start begins with what the file says, before anybody is heard.
                desk.restart();
                assert!(desk.blocks(PRESS).await, "{case}: right after the start");
                desk.hear().await;
            }
            // Nobody in another group is asked to sign it.
            let asked = desk.devices.calls_of(carrier::SIGN_DENY).len();
            assert_eq!(asked, handed_over);

            // Back in the group, it's the group's again.
            desk.moves_to(Some(FLEET)).await;
            let rows = list(&page_of(&desk).planes, json!({})).await;
            let back = rows.iter().find(|one| one["id"] == row["id"]).unwrap();
            assert_eq!(back["fleet"]["computers"], "fleet");
        }
    }
}

/// Whoever allows the emails again for the whole group means this computer, too. So leaving
/// the group doesn't bring the "Don't allow" back.
#[tokio::test]
async fn a_no_said_here_that_was_lifted_in_the_group_stays_lifted_outside_it() {
    let mut desk = Desk::ready().await;
    let no = No::new(9, vec![no_email(one(AGENT), Some(PRESS_KEY))]);
    desk.deliver(&no.sign_here()).await.unwrap();
    assert!(desk.blocks(PRESS).await);
    desk.deliver(&no.lift(12)).await.unwrap();
    for group in [Some(FLEET), None, Some("fleet-two"), Some(FLEET), None] {
        desk.moves_to(group).await;
        for time in ["at once", "after a start"] {
            assert!(!desk.blocks(PRESS).await, "in {group:?}, {time}");
            assert!(list(&page_of(&desk).planes, json!({})).await.is_empty());
            desk.restart();
            desk.hear().await;
        }
    }
}

/// The person said it elsewhere, and there it goes on counting.
#[tokio::test]
async fn a_no_from_another_computer_still_ends_with_the_group() {
    let desk = Desk::ready().await;
    let other = json!({"kind": "exact", "value": "other@example.com"});
    one_row(&page_of(&desk).save(no_to(other, &[WORK, HOME])).await);
    let by_phone = No::new(9, vec![no_email(one(AGENT), Some(PRESS_KEY))]);
    desk.deliver(&by_phone.sign()).await.unwrap();
    assert!(desk.blocks(PRESS).await);
    desk.moves_to(None).await;
    assert!(!desk.blocks(PRESS).await);
    assert!(desk.blocks("other@example.com").await);
    assert!(desk.says_that_one_ended());
}

/// Whoever writes a record can name this computer as its signer. While nobody can check that
/// signature, the record doesn't count, also after the computer has left the group.
#[tokio::test]
async fn an_unchecked_claim_that_it_was_said_here_counts_for_nothing() {
    let desk = Desk::ready().await;
    let no = No::new(9, vec![no_email(one(AGENT), Some(PRESS_KEY))]);
    desk.grants.fleet.key_book_lost();
    let container = URL_SAFE_NO_PAD.encode(no.sign_here());
    desk.grants.deliver_shared(&container).await.unwrap();
    desk.moves_to(None).await;
    assert!(!desk.blocks(PRESS).await);
    assert!(list(&page_of(&desk).planes, json!({})).await.is_empty());
}

#[tokio::test]
async fn removed_here_it_stays_removed_until_the_computer_is_in_the_group_again() {
    let mut desk = Desk::ready().await;
    let row = one_row(&page_of(&desk).save(no_to_press()).await);
    let id = json!({"id": row["id"]});
    let shared = ask(&checking_page(&desk).planes, REVOKE, id.clone()).await;
    assert_eq!(shared.1["code"], "lift_required");
    desk.moves_to(None).await;

    // As for a rule of this computer, only Approvals can say that the person was checked.
    let page = page_of(&desk).planes;
    let unchecked = json!({"outcome": "check_required"});
    assert_eq!(ask(&page, REVOKE, id.clone()).await.1, unchecked);
    let row_id = row["id"].as_str().unwrap();
    let confirmed = crate::grant_revokes::tests::confirmed(&page, row_id, None).await;
    assert_eq!(confirmed["outcome"], "check_required");
    assert!(desk.blocks(PRESS).await);

    let page = checking_page(&desk).planes;
    let (kind, reply) = ask(&page, REVOKE, id.clone()).await;
    assert_eq!(
        (kind, reply),
        (FrameType::Response, json!({"outcome": "revoked"}))
    );
    for time in ["at once", "after a start"] {
        assert!(!desk.blocks(PRESS).await, "{time}");
        let page = checking_page(&desk).planes;
        assert!(list(&page, json!({})).await.is_empty(), "{time}");
        let (_, again) = ask(&page, REVOKE, id.clone()).await;
        assert_eq!(again, json!({"outcome": "not_found"}), "{time}");
        desk.restart();
        desk.hear().await;
    }

    desk.moves_to(Some(FLEET)).await;
    assert!(desk.blocks(PRESS).await);
    let page = checking_page(&desk);
    assert_eq!(
        list(&page.planes, json!({})).await,
        slice::from_ref(&row),
        "it's the group's again"
    );
    let reply = ask(&page.planes, REVOKE, id).await;
    assert_eq!(reply.1["code"], "lift_required");
    desk.moves_to(None).await;
    assert!(!desk.blocks(PRESS).await, "it was removed here before");

    // The person says it again while it's the group's. That is newer than the removal.
    desk.moves_to(Some(FLEET)).await;
    assert_eq!(one_row(&page_of(&desk).save(no_to_press()).await), row);
    desk.moves_to(None).await;
    assert!(desk.blocks(PRESS).await);
}

#[tokio::test]
async fn a_removal_that_cant_be_saved_leaves_it_in_force() {
    let desk = Desk::ready().await;
    let row = one_row(&page_of(&desk).save(no_to_press()).await);
    desk.moves_to(None).await;
    let blocked = super::durable::block(&desk.file());
    let page = checking_page(&desk).planes;
    let (kind, _) = ask(&page, REVOKE, json!({"id": row["id"]})).await;
    assert_eq!(kind, FrameType::Error);
    assert!(desk.blocks(PRESS).await);
    drop(blocked);
}

#[tokio::test]
async fn said_again_a_new_one_takes_its_place() {
    for next in [None, Some("fleet-two")] {
        let mut desk = Desk::ready().await;
        let old = one_row(&page_of(&desk).save(no_to_press()).await);
        desk.moves_to(next).await;

        // "Not from my work address" says less than the old one.
        let press = json!({"kind": "exact", "value": PRESS});
        let reply = page_of(&desk).save(no_to(press, &[WORK])).await;
        let from_work = reply["result"]["rules"][0].clone();
        let rows = list(&page_of(&desk).planes, json!({})).await;
        assert!(rows.iter().any(|row| row["id"] == old["id"]), "{next:?}");
        let from_work = from_work["rule_id"].as_str().unwrap();
        assert!(desk.rules.revoke(from_work).await.unwrap());

        let reply = page_of(&desk).save(no_to_press()).await;
        for time in ["at once", "after a start"] {
            assert!(desk.blocks(PRESS).await, "{next:?}, {time}");
            let rows = list(&page_of(&desk).planes, json!({})).await;
            assert!(rows.iter().all(|row| row["id"] != old["id"]), "{next:?}");
            if next.is_some() {
                assert_eq!(rows, [one_row(&reply)], "a shared one, {time}");
                assert_eq!(rows[0]["fleet"]["computers"], "fleet");
            } else {
                let rules = desk.rules_here().await;
                assert_eq!(reply, json!({"result": {"rules": rules}}), "{time}");
                assert_eq!(rows.len(), 2, "one rule for each account, {time}");
            }
            desk.restart();
            desk.hear().await;
        }
    }
}

/// The other one would end with the group, and then nothing said here would be left.
#[tokio::test]
async fn said_again_beside_one_from_another_computer_it_still_was_said_here() {
    let desk = Desk::ready().await;
    desk.moves_to(Some("fleet-two")).await;
    let old = one_row(&page_of(&desk).save(no_to_press()).await);
    desk.moves_to(Some(FLEET)).await;
    let by_phone = No::new(9, vec![no_email(one(AGENT), Some(PRESS_KEY))]);
    desk.deliver(&by_phone.sign()).await.unwrap();
    let new = one_row(&page_of(&desk).save(no_to_press()).await);
    assert_ne!(new["id"], old["id"]);
    assert_ne!(new["fleet"]["deny_id"], id(9));
    desk.moves_to(None).await;
    assert!(desk.blocks(PRESS).await);
}

#[tokio::test]
async fn one_that_is_never_signed_is_shown_and_removed_as_one_of_this_computer() {
    let mut desk = Desk::ready().await;
    let mut row = one_row(&page_of(&desk).save(no_to_press()).await);
    assert_eq!(row["fleet"]["computers"], "fleet", "nobody has refused yet");
    desk.devices.never_signs.store(true, Ordering::SeqCst);
    desk.outbox(false).await;
    row.as_object_mut().unwrap().remove("fleet");
    for time in ["at once", "after a start"] {
        assert!(desk.blocks(PRESS).await, "{time}");
        let rows = list(&page_of(&desk).planes, json!({})).await;
        assert_eq!(rows, slice::from_ref(&row), "{time}");
        desk.restart();
        desk.hear().await;
    }

    // The same words again go to the vault again.
    desk.devices.never_signs.store(false, Ordering::SeqCst);
    let new = one_row(&page_of(&desk).save(no_to_press()).await);
    assert_ne!(new["id"], row["id"]);
    assert_eq!(new["fleet"]["computers"], "fleet");
    let rows = list(&page_of(&desk).planes, json!({})).await;
    assert_eq!(rows, slice::from_ref(&new));
    desk.outbox(false).await;
    let asked = desk.devices.calls_of(carrier::SIGN_DENY);
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[1]["record"]["id"], new["fleet"]["deny_id"]);
}

#[tokio::test]
async fn one_that_is_never_signed_stays_removed_in_its_own_group() {
    let mut desk = Desk::ready().await;
    let row = one_row(&page_of(&desk).save(no_to_press()).await);
    desk.devices.never_signs.store(true, Ordering::SeqCst);
    desk.outbox(false).await;
    let page = checking_page(&desk).planes;
    let (_, reply) = ask(&page, REVOKE, json!({"id": row["id"]})).await;
    assert_eq!(reply, json!({"outcome": "revoked"}));
    for time in ["at once", "after a start"] {
        assert!(!desk.blocks(PRESS).await, "{time}");
        let rows = list(&page_of(&desk).planes, json!({})).await;
        assert!(rows.is_empty(), "{time}: {rows:?}");
        desk.restart();
        desk.outbox(false).await;
    }
    // A removed one isn't one that says the same already.
    let new = one_row(&page_of(&desk).save(no_to_press()).await);
    assert_ne!(new["id"], row["id"]);
    assert!(desk.blocks(PRESS).await);
}

/// A signed form came all the same, so other computers have it, and only a lift ends it.
#[tokio::test]
async fn one_that_was_signed_after_all_is_the_groups() {
    let desk = Desk::ready().await;
    let row = one_row(&page_of(&desk).save(no_to_press()).await);
    desk.devices.never_signs.store(true, Ordering::SeqCst);
    let container = desk.signed_no().await;
    desk.deliver(&container).await.unwrap();
    let rows = list(&page_of(&desk).planes, json!({})).await;
    assert_eq!(rows, slice::from_ref(&row));
}

/// It ends between the moment in which it's found or written and the one in which the old
/// rule would go: the person allows the emails again on their phone.
#[tokio::test]
async fn an_edit_whose_new_no_has_just_ended_leaves_a_rule_of_this_computer() {
    for place in ["after a no was said", "before a rule is replaced"] {
        for old in [Effect::Allow, Effect::Block] {
            let case = format!("{place}, over {old:?}");
            let desk = Desk::ready().await;
            let no = No::new(9, vec![no_email(one(AGENT), Some(PRESS_KEY))]);
            desk.deliver(&no.sign()).await.unwrap();
            let replaced = desk.rule_here(old).await.rule_id;
            let mut request = no_to_press();
            request["replaces"] = json!(replaced);

            let grants = Arc::clone(&desk.grants);
            let lift = URL_SAFE_NO_PAD.encode(no.lift(12));
            let lifted = Box::pin(async move {
                grants.deliver_shared(&lift).await.unwrap();
            });
            let meanwhile = &desk.grants.fleet.meanwhile;
            meanwhile.lock().unwrap().insert(place, lifted);
            let page = page_of(&desk);
            let reply = match old {
                Effect::Allow => page.save(request).await,
                Effect::Block => page.save_over_a_no(request).await,
            };
            assert!(meanwhile.lock().unwrap().is_empty(), "{case}");
            let rules = desk.rules_here().await;
            assert_eq!(reply, json!({"result": {"rules": rules}}), "{case}");
            assert_eq!(rules.len(), 2, "{case}");
            assert!(rules
                .iter()
                .all(|rule| rule.effect == Effect::Block && rule.rule_id != replaced));
            assert!(desk.blocks(PRESS).await, "{case}");
            let denies = desk.rules.shared_rules().listed().await.denies;
            assert!(denies.is_empty(), "{case}");
        }
    }
}
