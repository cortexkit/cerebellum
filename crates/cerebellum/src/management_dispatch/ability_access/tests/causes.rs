//! Each refusal that the other samples don't already record, as the settings get it.

use super::*;
use crate::ability::AbilityPlane;
use crate::test_support::cause_samples;

fn ability(token: Token) -> String {
    let package = parse_builtin(builtin_manifest(token)).unwrap();
    AbilityVersion::from_package(&package).ability
}

fn reach_digest(token: Token) -> String {
    let package = parse_builtin(builtin_manifest(token)).unwrap();
    AbilityVersion::from_package(&package).reach_digest
}

async fn sample(f: &Fixture, name: &str, method: &str, params: Value) -> Value {
    let (ty, reply) = exchange_whole(
        &f.planes,
        request(json!({"method": method, "params": params})),
    )
    .await;
    cause_samples::sample(&format!("{method}.{name}"), ty, &reply);
    reply
}

fn refusing(platform: Platform, reason: &'static str) -> Fixture {
    let mut f = Fixture::on(platform, Vec::new());
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .abilities = AbilityPlane::for_refused_access_tests(platform, reason).into();
    f
}

#[tokio::test]
async fn each_reason_why_a_store_cant_be_read() {
    use Platform::{Linux, MacOs};
    use Token::{Calendar, Contacts, Mail, Messages, Reminders};
    for (name, platform, token, reason) in [
        ("mail_missing", MacOs, Mail, "source_missing"),
        ("messages_missing", MacOs, Messages, "source_missing"),
        ("calendar_missing", Linux, Calendar, "data_service_missing"),
        ("reminders_missing", Linux, Reminders, "source_missing"),
        ("contacts_missing", Linux, Contacts, "source_missing"),
        ("setup_needed", MacOs, Reminders, "setup_needed"),
        ("os_unsupported", MacOs, Calendar, "os_unsupported"),
        ("timeout", Linux, Calendar, "ability_source_timeout"),
        ("unresponsive", Linux, Contacts, "source_unresponsive"),
        ("unverified", MacOs, Mail, "helper_unverified"),
        ("revision_mismatch", MacOs, Mail, "helper_revision_mismatch"),
        (
            "format_unrecognized",
            MacOs,
            Messages,
            "format_unrecognized",
        ),
        ("failed", Linux, Reminders, "ability_source_failed"),
    ] {
        let f = refusing(platform, reason);
        let ability = ability(token);
        let params = json!({"agent_id": AGENT, "ability": ability});
        let reply = sample(&f, name, CHOICES, params).await;
        assert_eq!(reply["outcome"], "ability_store_unavailable", "{name}");
        assert_eq!(reply["detail"]["token"], token.as_str(), "{name}");
    }

    let f = refusing(Linux, "ability_source_timeout");
    let digest = reach_digest(Calendar);
    let picks = json!({"calendar": ["one"]});
    let grant =
        json!({"agent_id": AGENT, "ability": ABILITY, "reach_digest": digest, "picks": picks});
    let reply = sample(&f, "timeout", GRANT, grant).await;
    assert_eq!(reply["outcome"], "ability_store_unavailable");
}

#[tokio::test]
async fn each_reason_why_the_saved_permissions_cant_be_used() {
    let f = Fixture::new();
    f.set_bytes(b"not JSON");
    sample(&f, "permissions_unreadable", GRANT, params(GRANT)).await;
    f.set_bytes(br#"{"format": 99, "rows": []}"#);
    sample(&f, "permissions_newer", GET, params(GET)).await;
    sample(&f, "permissions_newer", GRANT, params(GRANT)).await;

    // The permission was saved while this computer's ID could be read.
    let mut f = Fixture::new();
    f.seed(true, &["live"]);
    let store = AbilityGrants::at_data_home_on(f.home.path(), None, Platform::Linux);
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(store));
    let reply = sample(&f, "computer_unknown", REVOKE, params(REVOKE)).await;
    assert_eq!(reply["outcome"], "ability_grants_unavailable");
}

#[tokio::test]
async fn a_refusal_of_several_abilities_names_the_one_that_changed() {
    let f = Fixture::new();
    let item = json!({"ability": ABILITY, "reach_digest": "sha256:old", "picks": {}});
    let items = json!({"agent_id": AGENT, "items": [item]});
    let reply = sample(&f, "items.ability_changed", GRANT, items).await;
    assert_eq!(reply["outcome"], "ability_changed");
    assert_eq!(reply["detail"]["ability"], ABILITY);
}
