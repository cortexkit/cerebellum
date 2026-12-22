//! Saved permissions for built-in abilities this build knows but doesn't offer.

use super::app_commands::{draft, fixture, invoke, stored_version};
use super::*;
use crate::ability::{MAIL_ADDRESS, MAIL_DRAFTS};

const OTHER: &str = "other-agent";

fn save(f: &Fixture, row: GrantRow) -> GrantRow {
    let stamp = f
        .store()
        .snapshot(&row.agent_id, &row.ability)
        .unwrap()
        .stamp;
    f.store()
        .compare_and_write(row.clone(), stamp)
        .unwrap()
        .unwrap();
    row
}

fn address_row(agent: &str, address: &str) -> GrantRow {
    GrantRow::for_mail_address(agent, address, "machine")
}

#[tokio::test]
async fn an_address_permission_shows_and_serves_nothing_and_stays() {
    for platform in [Platform::MacOs, Platform::Linux, Platform::Windows] {
        let f = fixture(platform);
        // Only the permissions page's own module may list permissions.
        f.planes.routes.insert(21, 1, facts(principal("cingulate")));
        let shown = || async {
            let mut replies = Vec::new();
            for (channel, method) in [(19, LIST), (19, GUIDES), (21, crate::permissions::LIST)] {
                let body = json!({"method": method, "params": {"agent_id": AGENT}});
                let request = frame(FrameType::Request, channel, 1, 7, body);
                let (ty, reply) = exchange(&f.planes, request).await;
                assert_eq!(ty, FrameType::Response, "{method}: {reply}");
                assert!(reply.get("outcome").is_none(), "{method}: {reply}");
                replies.push(reply);
            }
            replies
        };
        let without = shown().await;
        let rows = [
            save(&f, address_row(AGENT, "ada@example.com")),
            save(&f, address_row(OTHER, "bob@example.com")),
        ];
        assert_eq!(shown().await, without);

        let named = json!({"agent_id": AGENT, "ability": MAIL_ADDRESS});
        let mut grant = named.clone();
        grant["reach_digest"] = json!(rows[0].reach_digest);
        grant["picks"] = json!({});
        for (method, params) in [(GET, named.clone()), (CHOICES, named), (GRANT, grant)] {
            assert_eq!(
                call(&f.planes, method, params).await,
                refusal("ability_unknown"),
                "{method}"
            );
        }
        let used = invoke(&f, MAIL_ADDRESS, "send", draft(), None).await;
        assert_eq!(used["outcome"], "ability_unknown", "{used}");
        let used = used.to_string();
        assert!(!used.contains("mail-address") && !used.contains("example.com"));

        for row in rows {
            let kept = f.store().snapshot(&row.agent_id, MAIL_ADDRESS).unwrap().row;
            assert_eq!(kept, Some(row));
        }
        assert!(notices(&f).is_empty());
        assert_eq!(f.source_calls.load(Ordering::Relaxed), 0);
    }
}

/// Were a hidden name open to the catalog, its package could be installed, and
/// removing that package would delete the saved permissions.
#[test]
fn the_names_of_hidden_abilities_never_go_to_the_catalog() {
    for name in [MAIL_ADDRESS, MAIL_DRAFTS] {
        assert!(crate::ability_catalog::reconcile::builtin(name), "{name}");
    }
}

/// Withdraw `ability` from one of two agents that have it.
async fn assert_revoke_removes_only_the_named_row(f: &Fixture, ability: &str, kept: GrantRow) {
    let params = json!({"agent_id": AGENT, "ability": ability});
    let off = json!({"result": {"state": "none"}});
    assert_eq!(call(&f.planes, REVOKE, params.clone()).await, off);
    let row = |agent: &str| f.store().snapshot(agent, ability).unwrap().row;
    assert_eq!(row(AGENT), None);
    assert_eq!(row(OTHER), Some(kept.clone()));
    assert_eq!(
        notices(f),
        [json!({"agent_id": AGENT, "ability": ability, "state": "none"})]
    );

    // Without a row the answer is the same, and nothing changed to announce.
    assert_eq!(call(&f.planes, REVOKE, params).await, off);
    assert_eq!(row(OTHER), Some(kept));
    assert!(notices(f).is_empty());
}

#[tokio::test]
async fn withdrawing_an_address_permission_keeps_another_agents() {
    let f = fixture(Platform::Linux);
    save(&f, address_row(AGENT, "ada@example.com"));
    let kept = save(&f, address_row(OTHER, "bob@example.com"));
    assert_revoke_removes_only_the_named_row(&f, MAIL_ADDRESS, kept).await;
}

#[tokio::test]
async fn withdrawing_a_hidden_mail_commands_permission_keeps_another_agents() {
    let f = fixture(Platform::Linux);
    let mut other = stored_version(&f, builtin_mail_drafts_manifest());
    other.agent_id = OTHER.into();
    let kept = save(&f, other);
    assert_revoke_removes_only_the_named_row(&f, MAIL_DRAFTS, kept).await;
}
