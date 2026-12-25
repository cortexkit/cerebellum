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
    desk.outbox(false).await;
    desk
}

async fn remove_here(desk: &Desk, id: &str) -> super::super::removal::Removed {
    desk.grants.remove_shared_row(id).await.unwrap()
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

    assert_eq!(desk.outbox(false).await, Rest::Retry);
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(desk.outbox(false).await, Rest::Retry);
    desk.devices.takes.store(true, Ordering::SeqCst);
    desk.outbox(false).await;
    desk.outbox(false).await;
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
    use cortexkit_fleet_guard::cortexkit_fleet_records::Cancel;
    let desk = desk_with(&[1, 2]).await;
    let key = row_key(CEDAR, EXAMPLE);
    let second = id(2);
    let request = || EverywhereRequest {
        revoke_id: "rvk_1",
        grant_id: &second,
        row_key: &key,
        row_id: "fleet:reviewed:0",
    };
    let (removed, record) = desk
        .grants
        .remove_shared_everywhere(request())
        .await
        .unwrap();
    assert!(removed);
    let record = record.unwrap();
    assert!(ids(&desk).is_empty());
    let mut later = Permission::new(3, vec![site(CEDAR, EXAMPLE, "browse")]);
    later.issued_at_ms = NOW + 60_000;
    desk.deliver(&later.sign()).await.unwrap();
    assert_eq!(
        ids(&desk),
        [id(3)],
        "one that was given after the removal stays"
    );

    // The same request again, also after it was handed over, gets the same record.
    desk.outbox(false).await;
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
    // The reviewed record by its id, and the row for whatever else there is.
    let named: Vec<Cancel> = serde_json::from_value(sent["cancels"].clone()).unwrap();
    assert_eq!(
        named,
        [
            Cancel::Grant {
                grant_id: id(2),
                row_key: Some(key.clone()),
                action_id: None,
            },
            Cancel::Subject {
                subject: "ability:browser".into(),
                row_key: Some(key.clone()),
                action_id: None,
            },
        ]
    );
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
            row_id: "fleet:reviewed:0",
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
            row_id: "fleet:reviewed:0",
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
    desk.outbox(false).await;
    let asked = desk.devices.calls_of(carrier::SIGN_REMOVAL);
    assert_eq!(asked[0]["record"]["computers"], json!([HERE]));
}

fn ids(desk: &Desk) -> Vec<String> {
    let rows = desk.grants.shared_rows();
    let mut ids: Vec<_> = rows
        .iter()
        .map(|row| row.record().grant_id.clone())
        .collect();
    ids.sort();
    ids
}

/// A computer that was paired later never gets the earlier record, and can't name
/// it. The person sees one permission and removes it.
#[tokio::test]
async fn a_removal_everywhere_reaches_a_record_that_only_another_computer_has() {
    let here = Desk::ready().await;
    let there = Desk::elsewhere().await;
    let mut earlier = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]);
    earlier.computers = vec![ELSEWHERE.into()];
    for permission in [
        earlier,
        Permission::new(2, vec![site(CEDAR, EXAMPLE, "browse")]),
        Permission::new(3, vec![site(CEDAR, "domain:example.org", "browse")]),
        Permission::new(4, vec![site("agent-marble", EXAMPLE, "browse")]),
    ] {
        for desk in [&here, &there] {
            desk.deliver(&permission.sign()).await.unwrap();
        }
    }
    assert_eq!(ids(&here), [id(2), id(3), id(4)]);
    assert_eq!(ids(&there), [id(1), id(2), id(3), id(4)]);
    let (removed, record) = here.remove_everywhere(2, &row_key(CEDAR, EXAMPLE)).await;
    assert!(removed);
    there.deliver(&record).await.unwrap();
    for desk in [&here, &there] {
        assert!(!desk.allows(SITE, COMPOSE));
        assert_eq!(ids(desk), [id(3), id(4)], "another site, another Fonso");
    }
}

#[tokio::test]
async fn a_removal_everywhere_also_ends_a_record_that_still_waits_for_its_key() {
    let desk = Desk::ready().await;
    let new_phone = SigningKey::from_slice(&[8; 32]).unwrap();
    let waiting = Permission::new(1, vec![site(CEDAR, EXAMPLE, "browse")]).sign_with(&new_phone);
    desk.deliver(&waiting).await.unwrap();
    desk.deliver(&Permission::new(2, vec![site(CEDAR, EXAMPLE, "browse")]).sign())
        .await
        .unwrap();
    let key = row_key(CEDAR, EXAMPLE);
    assert!(desk.remove_everywhere(2, &key).await.0);

    let public = public_key(&new_phone);
    desk.devices.say(|book| {
        book["devices"].as_array_mut().unwrap().push(json!({
            "fingerprint": fingerprint(&public),
            "public_key_b64url": URL_SAFE_NO_PAD.encode(&public),
            "registered_at_ms": 1,
        }));
    });
    desk.clock.advance_ms(DAY);
    desk.deliver(&waiting).await.unwrap();
    assert_eq!(desk.answer(1), Some(("removed".into(), None)));
    assert!(!desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_removal_everywhere_ends_any_number_of_records_for_the_site() {
    let desk = desk_with(&(1..=70).collect::<Vec<_>>()).await;
    assert_eq!(ids(&desk).len(), 70);
    let key = row_key(CEDAR, EXAMPLE);
    assert!(desk.remove_everywhere(70, &key).await.0);
    assert!(!desk.allows(SITE, COMPOSE));
    assert!(ids(&desk).is_empty());
}

/// A removal names a subject as it is, but only its key is known when the record
/// never came here.
#[test]
fn the_subject_of_a_row_is_read_from_its_key() {
    use super::super::rules::subject_of;
    let rows = vec![
        site(CEDAR, EXAMPLE, "browse"),
        site("agent|with%signs*", "public", "browse"),
        signed_mail::sending(CEDAR, "ada@work.example", "anyone"),
        signed_mail::sending(CEDAR, "a%7Cda*%@work.example", "domain:acme.com"),
    ];
    for row in rows {
        let payload = GrantPayload::encode(
            GrantInput {
                grant_id: id(1),
                issuer: "cerebellum".into(),
                decision: Decision::Use,
                rows: vec![row],
                computers: vec![HERE.into()],
                expires_at_ms: None,
                replaces: Vec::new(),
            },
            NOW as i64,
        )
        .unwrap();
        let row = &payload.rows()[0];
        let subject = row.subject();
        assert_eq!(
            subject_of(row.row_key()),
            Some(format!("{}:{}", subject.kind.as_str(), subject.id))
        );
    }
    for other in [
        "not a key",
        "agent:cedar|ability:browser",
        "agent:cedar|ability:notes|*",
        "agent:cedar|connection:gmail:ada@work.example|email:anyone",
    ] {
        assert_eq!(subject_of(other), None, "{other}");
    }
}

/// 64 rows are allowed in one removal, but with names of this length they are
/// longer than a removal may be.
#[tokio::test]
async fn a_fonso_can_give_up_everything_whatever_the_names_of_the_sites() {
    use crate::browser_standing_grants::RevokeTarget;
    use crate::management::retained_browser_ops::revoke_rows;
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
    use crate::management::retained_browser_ops::revoke_rows;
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

/// The clock of this computer was set back, so a record that is already here is dated
/// after the removal. The person sees one permission and removes it.
#[tokio::test]
async fn a_removal_everywhere_reaches_known_records_whatever_the_clock_says() {
    let here = Desk::ready().await;
    let there = Desk::elsewhere().await;
    let new_phone = SigningKey::from_slice(&[8; 32]).unwrap();
    let browse = |number| Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]);
    for record in [
        browse(1).sign(),
        browse(2).sign(),
        Permission::new(3, vec![site(CEDAR, "domain:example.org", "browse")]).sign(),
        // Nobody knows its phone yet, but it can count later.
        browse(4).sign_with(&new_phone),
    ] {
        for desk in [&here, &there] {
            desk.deliver(&record).await.unwrap();
        }
    }
    here.clock.set_ms_for_test(NOW - DAY);
    let (removed, record) = here.remove_everywhere(1, &row_key(CEDAR, EXAMPLE)).await;
    assert!(removed);
    let sent = here.devices.calls_of(carrier::SIGN_REMOVAL).pop().unwrap();
    let cancels = sent["record"]["cancels"].as_array().unwrap();
    let named = |number| {
        cancels
            .iter()
            .any(|cancel| cancel["grant_id"] == id(number))
    };
    assert!([1, 2, 4].into_iter().all(named), "{cancels:?}");
    assert!(!named(3));
    there.deliver(&record).await.unwrap();
    for desk in [&here, &there] {
        assert!(!desk.allows(SITE, COMPOSE));
        assert_eq!(ids(desk), [id(3)]);
    }
}

/// One removal names 64 things at most. Until the rest is gone, too, nobody is told
/// that the permission is removed.
#[tokio::test]
async fn a_removal_everywhere_isnt_confirmed_while_the_permission_still_counts() {
    let desk = desk_with(&(1..=70).collect::<Vec<_>>()).await;
    desk.clock.set_ms_for_test(NOW - DAY);
    let (first, key) = (id(1), row_key(CEDAR, EXAMPLE));
    let request = || EverywhereRequest {
        revoke_id: "rvk_1",
        grant_id: &first,
        row_key: &key,
        row_id: "fleet:reviewed:0",
    };
    let problem = desk.grants.remove_shared_everywhere(request()).await;
    let problem = problem.unwrap_err();
    assert!(matches!(problem, Problem::StillCounts), "{problem:?}");
    assert!(problem.message().contains("still counts"));
    assert!(desk.allows(SITE, COMPOSE));
    // The same request comes again.
    let done = desk.grants.remove_shared_everywhere(request()).await;
    let (removed, record) = done.unwrap();
    assert!(removed);
    assert!(!desk.allows(SITE, COMPOSE));
    assert!(ids(&desk).is_empty());
    let again = desk.grants.remove_shared_everywhere(request()).await;
    assert_eq!(again.unwrap(), (true, record));
}
