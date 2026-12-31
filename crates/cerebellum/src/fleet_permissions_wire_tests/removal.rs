//! A Fonso gives up its access through the service, also while no removal has room.

use super::*;
use crate::authorization::COMPOSE;
use crate::fleet_permissions::tests::removal::desk_with;
use crate::fleet_permissions::EverywhereRequest;

const SITE: &str = "https://www.example.com";

#[tokio::test]
async fn a_fonso_that_gives_up_its_access_loses_the_shared_one_here_only() {
    use crate::browser_standing_grants::RevokeTarget;
    use cerebellum_permissions::retained_browser_ops::revoke_rows;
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
    desk.run_outbox(false).await;
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    assert_eq!(asked[0]["record"]["computers"], json!([HERE]));
}

/// 64 rows are allowed in one removal, but with names of this length they are
/// longer than a removal may be.
#[tokio::test]
async fn a_fonso_can_give_up_everything_whatever_the_names_of_the_sites() {
    use crate::browser_standing_grants::RevokeTarget;
    use cerebellum_permissions::retained_browser_ops::revoke_rows;
    let desk = Desk::ready().await;
    let label = "a".repeat(60);
    for number in 0..4 {
        let sites = (0..16).map(|index| {
            let key = format!("site:https://{label}.{label}.{label}.s{number}-{index}.example.com");
            site(CEDAR, &key, "browse")
        });
        desk.deliver(&Permission::new(number + 1, sites.collect()).sign())
            .await
            .unwrap();
    }
    assert_eq!(desk.grants.shared_rows().len(), 64);
    let target = crate::agent_grants::BrowserTarget::AgentProfile;
    let mine = |holder: &GrantHolder| *holder == cedar();
    let reply = revoke_rows(&desk.grants, target, &RevokeTarget::Everything, mine).await;
    assert_eq!(
        (&reply["outcome"], &reply["revoked"]),
        (&json!("revoked"), &json!(64))
    );
    assert!(desk.grants.shared_rows().is_empty());
}

/// Fill the room for removals, as if they had come over the years.
pub(super) fn fill_the_room_for_removals(desk: &Desk) {
    use cortexkit_fleet_guard::MAX_REMOVAL_BYTES;
    let removal = |number: u64, keys: Vec<String>| {
        let record = Record::Revoke(Revoke {
            id: id(number),
            fleet_id: FLEET.into(),
            issuer: "cerebellum".into(),
            computers: Computers::Fleet,
            cancels: keys
                .into_iter()
                .map(|row_key| Cancel::Grant {
                    grant_id: id(number),
                    row_key: Some(row_key),
                    action_id: None,
                })
                .collect(),
            issued_at_ms: 1,
        });
        String::from_utf8(record.canonical_bytes().unwrap()).unwrap()
    };
    let mut left = MAX_REMOVAL_BYTES;
    let mut own = Vec::new();
    let empty = removal(0, vec![String::new()]).len();
    while left >= empty {
        let keys = vec!["k".repeat(170); 64];
        let mut next = removal(1_000 + own.len() as u64, keys);
        if next.len() > left {
            next = removal(1_000 + own.len() as u64, vec!["k".repeat(left - empty)]);
        }
        left -= next.len();
        own.push(json!({"record": next, "signed": true}));
    }
    let mut saved: Value = serde_json::from_slice(&std::fs::read(desk.file()).unwrap()).unwrap();
    saved["state"]["own_removals"] = json!(own);
    std::fs::write(desk.file(), saved.to_string()).unwrap();
}

#[tokio::test]
async fn a_removal_without_room_says_that_the_permission_still_counts() {
    use crate::browser_standing_grants::RevokeTarget;
    use cerebellum_permissions::retained_browser_ops::revoke_rows;
    let mut desk = desk_with(&[1]).await;
    fill_the_room_for_removals(&desk);
    desk.restart();
    desk.caught_up().await;
    assert!(desk.allows(SITE, COMPOSE));

    let here = desk.grants.remove_shared_here(|_, _| true, None).await;
    let (first, key) = (id(1), row_key(CEDAR, EXAMPLE));
    let everywhere = desk.grants.remove_shared_everywhere(EverywhereRequest {
        revoke_id: "rvk_1",
        grant_id: &first,
        row_key: &key,
        row_id: "fleet:reviewed:0",
    });
    let everywhere = everywhere.await.map(|_| ());
    for refused in [here.map(|_| ()), everywhere] {
        let problem = refused.unwrap_err();
        assert_eq!(problem.code(), "state_full");
        let message = problem.message();
        assert!(message.contains("still counts"), "{message}");
        assert!(message.contains("frees no room"), "{message}");
    }
    // The Fonso hears the same reason, and not that a file couldn't be written.
    let target = crate::agent_grants::BrowserTarget::AgentProfile;
    let mine = |holder: &GrantHolder| *holder == cedar();
    let reply = revoke_rows(&desk.grants, target, &RevokeTarget::Everything, mine).await;
    assert_eq!(reply["outcome"], "revoke_failed");
    assert_eq!(reply["reason"], "state_full");
    assert!(reply["remedy"].as_str().unwrap().contains("still counts"));
    assert!(desk.allows(SITE, COMPOSE));
    let health = desk.health();
    assert_eq!(health.len(), 1, "{health:?}");
    assert!(health[0].contains("frees no room"), "{health:?}");
}
