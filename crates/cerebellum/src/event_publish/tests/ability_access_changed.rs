use cortexkit_test_support::ScratchDir;

use crate::ability_catalog::reconcile::{
    resolve::ReadOffers,
    tests::{after_uninstall, grant_store, Home, ROOT},
};
use crate::ability_grants::{AbilityGrants, GrantRow, Picks, Reach, STORE_FILE};

use super::*;

const AGENT: &str = "agent_0000000000000a11";
const ABILITY: &str = "@cortexkit/ability-calendar";

fn grant_row(agent_id: &str) -> GrantRow {
    GrantRow {
        agent_id: agent_id.into(),
        ability: ABILITY.into(),
        reach: Reach {
            mail_address: false,
            app_commands: vec![],
            apps: Vec::new(),
            sites: Vec::new(),
            stores: vec!["calendar".into()],
        },
        reach_digest: "sha256:test".into(),
        acts_allowed: false,
        picks: Picks {
            mail_address: None,
            apps: Vec::new(),
            sites: Vec::new(),
            stores: [("calendar".into(), vec!["personal".into()])].into(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    }
}

fn grant(store: &AbilityGrants, publisher: &Publisher) {
    let stamp = store.snapshot(AGENT, ABILITY).unwrap().stamp;
    let change = store
        .compare_and_write(grant_row(AGENT), stamp)
        .unwrap()
        .unwrap();
    publisher.ability_access_changed(change);
}

fn revoke(store: &AbilityGrants, publisher: &Publisher) {
    let change = store.revoke(AGENT, ABILITY).unwrap().unwrap();
    publisher.ability_access_changed(change);
}

fn masked_message_id(id: &str) -> String {
    let (event, nonce) = id.split_once(':').unwrap();
    assert_eq!(nonce.len(), 32);
    assert!(nonce
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    format!("{event}:<notice-id>")
}

#[tokio::test]
async fn first_revoke_after_removal_publishes_only_the_dropped_rows() {
    for agents in [&[AGENT, "other-agent"][..], &[][..]] {
        let home = Home::new();
        let install = after_uninstall(&home).await;
        let store = grant_store(&install);
        for agent in agents {
            let stamp = store.snapshot(agent, ROOT).unwrap().stamp;
            let mut row = grant_row(agent);
            row.ability = ROOT.into();
            assert!(store.compare_and_write(row, stamp).unwrap().is_some());
            assert!(store.snapshot(agent, ROOT).unwrap().row.is_some());
        }
        let (publisher, fake) = publisher();
        let (owed, removed, package) = store
            .revoke_named_read(
                AGENT,
                ROOT,
                Some(&install.serving().unwrap()),
                ReadOffers::new(&[], crate::ability::platform()),
                |change| publisher.ability_access_changed(change),
                |removed| removed,
            )
            .unwrap();
        assert!(owed.is_none() && !removed && package.is_none());
        assert!(store.snapshot(AGENT, ROOT).unwrap().row.is_none());
        settle().await;
        let writes = fake.writes.lock().unwrap();
        assert_eq!(writes.len(), agents.len());
        for (write, agent) in writes.iter().zip(agents) {
            let body = serde_json::from_slice::<Value>(&write.bytes).unwrap();
            assert_eq!(
                body,
                json!({"agent_id": agent, "ability": ROOT, "state": "none"})
            );
            assert_eq!(
                write.kind,
                Kind::AbilityAccessChanged {
                    agent_id: (*agent).into(),
                    ability: ROOT.into(),
                }
            );
            assert_eq!(write.kind.publish_parts().2, None);
            assert!(store.snapshot(agent, ROOT).unwrap().row.is_none());
        }
    }
}

#[tokio::test]
async fn granted_and_none_match_the_unqualified_packaged_vector() {
    let home = ScratchDir::new("cerebellum-access-event-vector");
    let store = AbilityGrants::at_data_home(home.path(), None);
    let (publisher, fake) = publisher();
    grant(&store, &publisher);
    revoke(&store, &publisher);
    revoke(&store, &publisher); // An absent row produces no notice.
    settle().await;

    let writes = fake.writes.lock().unwrap();
    assert_eq!(writes.len(), 2);
    let actual = writes
        .iter()
        .map(|write| {
            assert_eq!(
                write.kind,
                Kind::AbilityAccessChanged {
                    agent_id: AGENT.into(),
                    ability: ABILITY.into(),
                }
            );
            assert_eq!(
                write.kind.publish_parts(),
                ("ability_access_changed", 1, None)
            );
            let headers = write
                .kind
                .access_notice_headers(&write.id, &write.bytes)
                .unwrap()
                .unwrap();
            let headers = headers
                .iter()
                .map(|(name, values)| {
                    let [value] = values.as_slice() else {
                        panic!("expected one value for {name}");
                    };
                    let name: &str = name.as_ref();
                    let value = if name == "Nats-Msg-Id" {
                        assert_eq!(value.as_str(), write.id);
                        masked_message_id(value.as_str())
                    } else {
                        value.as_str().to_owned()
                    };
                    (name.to_owned(), Value::String(value))
                })
                .collect::<Map<_, _>>();
            json!({
                "subject": write.kind.subject("test").unwrap(),
                "headers": headers,
                "body": serde_json::from_slice::<Value>(&write.bytes).unwrap(),
            })
        })
        .collect::<Vec<_>>();
    let expected: Value = serde_json::from_str(include_str!(
        "../../../tests/vectors/ability-access-v1/ability_access_changed.json"
    ))
    .unwrap();
    assert_eq!(Value::Array(actual), expected);
}

#[test]
fn control_characters_cannot_be_used_as_access_filters() {
    for (agent_id, ability) in [("bad\nagent", ABILITY), (AGENT, "bad\rability")] {
        let kind = Kind::AbilityAccessChanged {
            agent_id: agent_id.into(),
            ability: ability.into(),
        };
        assert!(matches!(
            kind.access_notice_headers("notice", b"{}"),
            Err(Failure::Unavailable)
        ));
    }
}

#[tokio::test]
async fn same_pair_grants_get_fresh_notice_ids_across_a_memory_only_restart() {
    let home = ScratchDir::new("cerebellum-access-event-restart");
    let mut ids = std::collections::BTreeSet::new();
    for grant_count in [2, 1] {
        let store = AbilityGrants::at_data_home(home.path(), None);
        assert!(store.snapshot(AGENT, ABILITY).unwrap().row.is_none());
        let (publisher, fake) = publisher();
        for _ in 0..grant_count {
            grant(&store, &publisher);
        }
        settle().await;
        let writes = fake.writes.lock().unwrap();
        assert_eq!(writes.len(), grant_count);
        for write in writes.iter() {
            assert!(ids.insert(write.id.clone()), "reused id: {}", write.id);
        }
        assert!(!home
            .path()
            .join("cortexkit/cerebellum/journal")
            .join(STORE_FILE)
            .exists());
    }
    assert_eq!(ids.len(), 3);
}

#[tokio::test]
async fn publish_failure_is_counted_without_failing_the_grant_or_revoke() {
    let home = ScratchDir::new("cerebellum-access-event-failure");
    let store = AbilityGrants::at_data_home(home.path(), None);
    let (publisher, fake) = publisher();
    fake.fail_publish.store(true, Relaxed);

    grant(&store, &publisher);
    settle().await;
    assert!(store.snapshot(AGENT, ABILITY).unwrap().row.is_some());
    assert_eq!(publisher.gauges.failed.load(Relaxed), 1);

    revoke(&store, &publisher);
    settle().await;
    assert!(store.snapshot(AGENT, ABILITY).unwrap().row.is_none());
    assert_eq!(fake.writes.lock().unwrap().len(), 2);
    assert_eq!(publisher.gauges.failed.load(Relaxed), 2);
    assert_eq!(publisher.gauges.published.load(Relaxed), 0);
    assert_eq!(
        publisher.gauges.last_failure.load(Relaxed),
        Failure::Unavailable as u8
    );
}
