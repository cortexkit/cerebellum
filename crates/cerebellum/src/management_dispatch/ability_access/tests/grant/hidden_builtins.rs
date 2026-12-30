//! Saved permissions for built-in abilities this build knows but doesn't offer.

use super::app_commands::{fixture, invoke, stored_version};
use super::*;
use crate::ability::{MAIL_ADDRESS, MAIL_DRAFTS};
use cerebellum_ability::package::{builtin_mail_drafts_manifest, builtin_manifest};

const OTHER: &str = "other-agent";

fn save(f: &Fixture, row: GrantRow) -> GrantRow {
    f.store().enable_unrestricted_mail_fixture(&row.agent_id);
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
async fn mail_address_review_key_controls_listing_and_lookup_without_touching_rows() {
    let key = option_env!("CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION")
        .is_some_and(|value| !value.trim().is_empty());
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
        if key && platform == Platform::MacOs {
            let listed = call(&f.planes, LIST, json!({"agent_id": AGENT})).await;
            let command = listed["result"]["abilities"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["ability"] == MAIL_ADDRESS)
                .unwrap();
            assert_eq!(command["namespace"], "mail_address");
            assert_eq!(
                command["operations"],
                json!(["messages.list", "messages.get", "messages.reply"])
            );
            assert_eq!(command["acts"], true);
            let guides = call(&f.planes, GUIDES, json!({"agent_id": AGENT})).await;
            let guide = guides["result"]["guides"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["ability"] == MAIL_ADDRESS)
                .unwrap();
            assert_eq!(guide["namespace"], "mail_address");
            assert!(guide["guide"]["text"]
                .as_str()
                .unwrap()
                .contains("tools.mail_address.messages_list"));
            let used = invoke(&f, MAIL_ADDRESS, "send", json!({}), None).await;
            assert_eq!(used["outcome"], "ability_unknown_action", "{used}");
            assert_eq!(
                used["detail"]["operations"],
                json!(["messages.list", "messages.get", "messages.reply"])
            );
            assert_eq!(
                f.store().snapshot(AGENT, MAIL_ADDRESS).unwrap().row,
                Some(rows[0].clone())
            );
            assert!(notices(&f).is_empty());
            assert_eq!(f.source_calls.load(Ordering::Relaxed), 0);
            continue;
        }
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
        let used = invoke(&f, MAIL_ADDRESS, "messages.list", json!({}), None).await;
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

/// Windows has no reader for these yet. Asking for one must not count as if its
/// package had been removed, which deletes every agent's saved permission.
#[tokio::test]
async fn readers_that_windows_does_not_offer_keep_every_saved_permission() {
    let mut f = fixture(Platform::Windows);
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .abilities = crate::ability::AbilityPlane::as_built_for(Platform::Windows);
    for token in Platform::Windows.tokens() {
        let row = stored_version(&f, builtin_manifest(*token));
        let mut other = row.clone();
        other.agent_id = OTHER.into();
        let other = save(&f, other);
        let ability = row.ability.clone();

        let named = json!({"agent_id": AGENT, "ability": ability});
        let mut grant = named.clone();
        grant["reach_digest"] = json!(row.reach_digest);
        grant["picks"] = json!({});
        for (method, params) in [(GET, named.clone()), (CHOICES, named), (GRANT, grant)] {
            assert_eq!(
                call(&f.planes, method, params).await,
                refusal("ability_unknown"),
                "{method} {ability}"
            );
        }
        let action = token.info().ops[0].name;
        let used = invoke(&f, &ability, action, json!({}), None).await;
        assert_eq!(used["outcome"], "ability_unknown", "{used}");
        assert!(!used.to_string().contains(&ability), "{used}");

        for kept in [&row, &other] {
            let saved = f.store().snapshot(&kept.agent_id, &ability).unwrap().row;
            assert_eq!(saved.as_ref(), Some(kept), "{ability}");
        }
        assert!(notices(&f).is_empty(), "{ability}");

        // Withdrawing one still works, and only for the agent it names.
        assert_revoke_removes_only_the_named_row(&f, &ability, other).await;
    }
}

/// The packages of the readers name Windows, but no reader is connected there yet.
#[tokio::test]
async fn only_abilities_with_a_reader_are_offered() {
    let on_macos = ["calendar", "contacts", "mail", "messages", "reminders"];
    let on_linux = ["calendar", "contacts", "reminders"];
    for (platform, readers) in [
        (Platform::MacOs, &on_macos[..]),
        (Platform::Linux, &on_linux[..]),
        (Platform::Windows, &[]),
    ] {
        let mut f = Fixture::new();
        Arc::get_mut(&mut f.planes.management)
            .unwrap()
            .abilities
            .abilities = crate::ability::AbilityPlane::as_built_for(platform);
        let listed = call(&f.planes, LIST, json!({"agent_id": AGENT})).await;
        let listed: Vec<_> = listed["result"]["abilities"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| crate::ability::host_builtin(row["ability"].as_str().unwrap()).is_none())
            .map(|row| row["namespace"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(listed, readers, "{platform:?}");
        let calendar = call(&f.planes, GET, params(GET)).await;
        if platform == Platform::Windows {
            assert_eq!(calendar, refusal("ability_unknown"));
        } else {
            assert_eq!(calendar, json!({"result": {"state": "none"}}));
        }
    }
}
