//! Removing a shared permission here, or on every computer.

use super::super::outbox::Rest;
use super::*;
use crate::authorization::COMPOSE;

const SITE: &str = "https://www.example.com";

async fn desk_with(numbers: &[u64]) -> Desk {
    let desk = Desk::ready().await;
    for &number in numbers {
        desk.deliver(&Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]).sign())
            .await
            .unwrap();
    }
    desk.grants.clear_fleet_outbox(false).await;
    desk
}

async fn remove_here(desk: &Desk, id: &str) -> super::super::removal::Removed {
    desk.grants
        .remove_shared_here(|row| row.id() == id)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_removal_here_counts_at_once_and_is_handed_over_with_the_same_record() {
    let mut desk = desk_with(&[1]).await;
    let row = desk.grants.shared_rows()[0].id().to_owned();
    desk.devices.go_silent();
    desk.devices.takes.store(false, Ordering::SeqCst);
    assert_eq!(remove_here(&desk, &row).await.count, 1);
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(remove_here(&desk, &row).await.count, 0);

    assert_eq!(desk.grants.clear_fleet_outbox(false).await, Rest::Retry);
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(desk.grants.clear_fleet_outbox(false).await, Rest::Retry);
    desk.devices.takes.store(true, Ordering::SeqCst);
    desk.grants.clear_fleet_outbox(false).await;
    desk.grants.clear_fleet_outbox(false).await;
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    assert_eq!(asked.len(), 3, "never again once it was taken over");
    assert!(asked.iter().all(|call| *call == asked[0]));
    let record = &asked[0]["record"];
    assert_eq!(record["kind"], "fleet-revoke/v1");
    assert_eq!(record["computers"], json!([HERE]));
    assert_eq!(
        record["cancels"],
        json!([{"grant_id": id(1), "row_key": row_key(CEDAR, EXAMPLE)}])
    );

    // The signed form comes back like any record and changes nothing.
    desk.devices.say(|_| {});
    desk.deliver(&signed_by_this_computer(record))
        .await
        .unwrap();
    desk.deliver(&Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]).sign())
        .await
        .unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_removal_everywhere_takes_the_earlier_permissions_for_the_site_along() {
    let desk = desk_with(&[1, 2]).await;
    let mut later = Permission::new(3, vec![site(CEDAR, EXAMPLE, "browse")]);
    later.issued_at_ms = NOW + 60_000;
    desk.deliver(&later.sign()).await.unwrap();
    let key = row_key(CEDAR, EXAMPLE);
    let second = id(2);
    let request = || EverywhereRequest {
        revoke_id: "rvk_1",
        grant_id: &second,
        row_key: &key,
        requested_at_ms: NOW + 1_000,
    };
    let (removed, record) = desk
        .grants
        .remove_shared_everywhere(request())
        .await
        .unwrap();
    assert!(removed);
    let record = record.unwrap();
    let left: Vec<_> = desk
        .grants
        .shared_rows()
        .iter()
        .map(|row| row.record().grant_id.clone())
        .collect();
    assert_eq!(left, [id(3)], "one that was given after the request stays");

    // The same request again, also after it was handed over, gets the same record.
    desk.grants.clear_fleet_outbox(false).await;
    let again = desk
        .grants
        .remove_shared_everywhere(request())
        .await
        .unwrap();
    assert_eq!(again, (true, Some(record.clone())));
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    assert_eq!(asked.len(), 1);
    let sent = &asked[0]["record"];
    assert_eq!(sent["computers"], "fleet");
    assert_eq!(sent["id"], record.id);
    let mut named: Vec<_> = sent["cancels"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cancel| cancel["grant_id"].as_str().unwrap().to_owned())
        .collect();
    named.sort();
    assert_eq!(named, [id(1), id(2)]);
    let canonical = cingulate_grant::canonicalize(sent.to_string().as_bytes()).unwrap();
    assert_eq!(fingerprint(&canonical), record.digest);
}

#[tokio::test]
async fn a_removal_everywhere_works_for_a_permission_that_never_came_here() {
    let mut desk = Desk::ready().await;
    let key = row_key(CEDAR, EXAMPLE);
    let grant_id = id(1);
    let (removed, record) = desk
        .grants
        .remove_shared_everywhere(EverywhereRequest {
            revoke_id: "rvk_1",
            grant_id: &grant_id,
            row_key: &key,
            requested_at_ms: NOW,
        })
        .await
        .unwrap();
    assert!(!removed && record.is_some());
    desk.restart();
    desk.deliver(&Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]).sign())
        .await
        .unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_request_with_ids_that_no_record_has_is_answered_and_removes_nothing() {
    let desk = desk_with(&[1]).await;
    let answered = desk
        .grants
        .remove_shared_everywhere(EverywhereRequest {
            revoke_id: "rvk_1",
            grant_id: "not an id",
            row_key: "not a key",
            requested_at_ms: NOW,
        })
        .await
        .unwrap();
    assert_eq!(answered, (false, None));
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test(start_paused = true)]
async fn a_running_action_ends_when_a_removal_arrives() {
    let desk = desk_with(&[1]).await;
    let used = desk
        .grants
        .authorize(&cedar(), browse(SITE, COMPOSE))
        .unwrap();
    assert!(used.is_live());
    let mut ended = Box::pin(used.invalidated_if(|| used.is_live()));
    let running = tokio::time::timeout(std::time::Duration::from_secs(5), &mut ended).await;
    assert!(running.is_err(), "it runs as long as the permission stands");
    desk.deliver(&removal(20, 1)).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_millis(1), ended)
        .await
        .expect("the removal wakes the action at once");
    assert!(!used.is_live());
}

/// A shared permission has no end and is only for websites, so nothing that ends
/// a permission by a clock touches it. A removal does, up to the last check
/// before a browser starts.
#[tokio::test]
async fn a_start_under_a_shared_permission_ends_with_its_removal_and_not_with_a_clock() {
    use crate::agent_grants::GrantUse;
    let desk = desk_with(&[1]).await;
    let used = desk
        .grants
        .authorize(&cedar(), browse(SITE, COMPOSE))
        .unwrap();
    let uses = [used];
    for wall in [NOW, 0, NOW + 400 * DAY] {
        desk.clock.set_ms_for_test(wall);
        assert!(desk.allows(SITE, COMPOSE), "{wall}");
        let proven = [uses[0].prove_for_launch().unwrap()];
        assert!(GrantUse::admit_proven(&uses, &proven).is_some(), "{wall}");
        assert!(GrantUse::proven_rows_unexpired(&uses, &proven), "{wall}");
    }
    let proven = [uses[0].prove_for_launch().unwrap()];
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(GrantUse::admit_proven(&uses, &proven).is_none());
    assert!(uses[0].prove_for_launch().is_err());
}

#[tokio::test]
async fn a_fonso_that_gives_up_its_access_loses_the_shared_one_here_only() {
    use crate::browser_standing_grants::RevokeTarget;
    use crate::management::retained_browser_ops::revoke_rows;
    let desk = desk_with(&[1]).await;
    let mine = |holder: &GrantHolder| *holder == cedar();
    let target = crate::agent_grants::BrowserTarget::AgentProfile;
    let other = RevokeTarget::Domain("example.org".into());
    let reply = revoke_rows(&desk.grants, target, &other, mine).await;
    assert_eq!(reply, json!({"outcome": "nothing_to_revoke", "revoked": 0}));
    let reply = revoke_rows(&desk.grants, target, &RevokeTarget::Everything, mine).await;
    assert_eq!(
        (&reply["outcome"], &reply["revoked"]),
        (&json!("revoked"), &json!(1))
    );
    let remedy = reply["remedy"].as_str().unwrap();
    assert!(remedy.contains("on this computer only"), "{remedy}");
    assert!(!desk.allows(SITE, COMPOSE));
    desk.grants.clear_fleet_outbox(false).await;
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    assert_eq!(asked[0]["record"]["computers"], json!([HERE]));
}
