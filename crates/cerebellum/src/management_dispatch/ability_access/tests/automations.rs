//! What Agent Coordination reads to keep each Fonso's automation in step with
//! the ability it belongs to. A build without the ability's key answers too, so
//! every test here runs with and without it.

use super::*;
use crate::ability::{MAIL_ADDRESS, MAIL_DRAFTS};
use crate::agent_data::tests::released_admission::release_fixture_agent;
use cerebellum_ability::package::builtin_mail_drafts_manifest;

const AUTOMATION: &str = "@cortexkit/flow-mail-address";
const MACHINE: &str = "machine";

/// Whether this test build offers the ability on macOS.
fn offered() -> bool {
    option_env!("CEREBELLUM_MAIL_ADDRESS_REVIEW_REVISION").is_some_and(|key| !key.trim().is_empty())
}

fn fixture(platform: Platform, machine: Option<&str>) -> Fixture {
    let mut f = Fixture::on(platform, vec![]);
    restart(&mut f, platform, machine);
    f.planes
        .routes
        .insert(19, 1, facts(principal("prefrontal")));
    f
}

/// A module start on the same data, reading `machine` as this computer's id.
fn restart(f: &mut Fixture, platform: Platform, machine: Option<&str>) {
    let store = AbilityGrants::at_data_home_on(f.home.path(), machine.map(Into::into), platform);
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = Some(Arc::new(store));
}

fn address_row(agent: &str, address: &str, machine: &str) -> GrantRow {
    GrantRow::for_mail_address(agent, address, machine)
}

fn seed(f: &Fixture, rows: &[GrantRow]) {
    f.set_bytes(&serde_json::to_vec(&json!({"format": 3, "rows": rows})).unwrap());
}

fn answer(complete: bool, agents: &[&str]) -> Value {
    let items: Vec<_> = agents
        .iter()
        .map(|agent| json!({"agent_id": agent, "ability": MAIL_ADDRESS, "package": AUTOMATION}))
        .collect();
    json!({"result": {"complete": complete, "items": items}})
}

/// The answer that lists `agents`, or that of a build that doesn't offer the
/// ability but holds permissions for it.
fn listed(agents: &[&str]) -> Value {
    if offered() {
        answer(true, agents)
    } else {
        answer(false, &[])
    }
}

async fn read(f: &Fixture) -> Value {
    call(&f.planes, AUTOMATIONS, json!({})).await
}

#[tokio::test]
async fn lists_every_live_permission_here_whose_ability_has_an_automation() {
    let f = fixture(Platform::MacOs, Some(MACHINE));
    assert_eq!(read(&f).await, answer(true, &[]));

    // Neither another computer's permission nor one for an ability without an
    // automation says anything about the automations here.
    let mail =
        AbilityVersion::from_package(&parse_builtin(builtin_mail_drafts_manifest()).unwrap());
    let mut drafts = address_row("drafts", "unused@example.com", MACHINE);
    drafts.ability = MAIL_DRAFTS.into();
    drafts.reach = mail.reach;
    drafts.picks.mail_address = None;
    let foreign = address_row("foreign", "ada@example.com", "another-machine");
    seed(&f, &[drafts.clone(), foreign.clone()]);
    f.seed(true, &["live"]);
    assert_eq!(read(&f).await, answer(true, &[]));

    let ada = address_row("ada", "ada@example.com", MACHINE);
    let bob = address_row("bob", "bob@example.com", MACHINE);
    seed(&f, &[bob, drafts, foreign, ada]);
    let reply = read(&f).await;
    assert_eq!(reply, listed(&["ada", "bob"]));
    assert!(!reply.to_string().contains("example.com"));
}

#[tokio::test]
async fn a_computer_that_cannot_offer_the_ability_says_unknown_while_it_holds_a_permission() {
    for platform in [Platform::Linux, Platform::Windows] {
        let f = fixture(platform, Some(MACHINE));
        assert_eq!(read(&f).await, answer(true, &[]));
        seed(&f, &[address_row("ada", "ada@example.com", MACHINE)]);
        assert_eq!(read(&f).await, answer(false, &[]));
        seed(
            &f,
            &[address_row("ada", "ada@example.com", "another-machine")],
        );
        assert_eq!(read(&f).await, answer(true, &[]));
    }
}

#[tokio::test]
async fn a_store_that_cannot_be_read_in_full_is_unknown_not_empty() {
    let mut f = fixture(Platform::MacOs, Some(MACHINE));
    let ada = address_row("ada", "ada@example.com", MACHINE);
    let twice = address_row("bob", "ada@example.com", MACHINE);
    for bytes in [
        b"not JSON".to_vec(),
        serde_json::to_vec(&json!({"format": 4, "rows": []})).unwrap(),
        // One bad row makes the whole file unreadable.
        serde_json::to_vec(&json!({"format": 3, "rows": [ada, twice]})).unwrap(),
    ] {
        f.set_bytes(&bytes);
        assert_eq!(read(&f).await, answer(false, &[]));
    }
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_grants = None;
    assert_eq!(read(&f).await, answer(false, &[]));
}

#[tokio::test]
async fn without_this_computers_id_a_stored_permission_is_unknown_until_a_later_start() {
    let mut f = fixture(Platform::MacOs, None);
    assert_eq!(read(&f).await, answer(true, &[]));
    // A stored permission for an ability without an automation doesn't matter.
    f.set_earlier_macos_grant(Token::Calendar, &["live"]);
    assert_eq!(read(&f).await, answer(true, &[]));

    // This run keeps a new permission only in memory, and knows it is its own.
    f.store().enable_unrestricted_mail_fixture("bob");
    let bob = address_row("bob", "bob@example.com", MACHINE);
    let stamp = f.store().snapshot("bob", MAIL_ADDRESS).unwrap().stamp;
    f.store().compare_and_write(bob, stamp).unwrap().unwrap();
    assert_eq!(read(&f).await, listed(&["bob"]));

    // Nothing says whether the stored one is this computer's.
    seed(&f, &[address_row("ada", "ada@example.com", MACHINE)]);
    let known: &[&str] = if offered() { &["bob"] } else { &[] };
    assert_eq!(read(&f).await, answer(false, known));

    restart(&mut f, Platform::MacOs, None);
    assert_eq!(read(&f).await, answer(false, &[]));
    restart(&mut f, Platform::MacOs, Some(MACHINE));
    assert_eq!(read(&f).await, listed(&["ada"]));
}

#[tokio::test]
async fn a_moved_or_deleted_fonso_stays_listed_until_its_permission_is_revoked() {
    // This module isn't told when a Fonso is deleted or archived. It takes part
    // only in a move to another computer, which `release_fixture_agent` runs.
    const MOVED: &str = "agent-x";
    let f = fixture(Platform::MacOs, Some(MACHINE));
    seed(
        &f,
        &[
            address_row(MOVED, "ada@example.com", MACHINE),
            address_row("deleted", "bob@example.com", MACHINE),
        ],
    );
    release_fixture_agent(&f.planes).await;
    assert_eq!(read(&f).await, listed(&[MOVED, "deleted"]));

    for (agent, left) in [(MOVED, &["deleted"][..]), ("deleted", &[])] {
        let named = json!({"agent_id": agent, "ability": MAIL_ADDRESS});
        assert_eq!(
            call(&f.planes, REVOKE, named).await,
            json!({"result": {"state": "none"}})
        );
        let expected = if left.is_empty() {
            answer(true, &[])
        } else {
            listed(left)
        };
        assert_eq!(read(&f).await, expected);
    }
}

#[tokio::test]
async fn params_are_exactly_an_empty_object() {
    let f = fixture(Platform::MacOs, Some(MACHINE));
    let before = f.store().load_count();
    for (params, refused) in [
        (json!(null), invalid("/params", "wrong_type")),
        (json!([]), invalid("/params", "wrong_type")),
        (
            json!({"agent_id": AGENT}),
            invalid("/agent_id", "unknown_field"),
        ),
        (
            json!({"b": 1, "a/~": null}),
            invalid("/a~1~0", "unknown_field"),
        ),
    ] {
        assert_eq!(call(&f.planes, AUTOMATIONS, params).await, refused);
    }
    let (ty, reply) = exchange(&f.planes, request(json!({"method": AUTOMATIONS}))).await;
    assert_eq!(ty, FrameType::Response, "{reply}");
    assert_eq!(reply, invalid("/params", "missing_field"));
    assert_eq!(f.store().load_count(), before);
}

#[tokio::test]
async fn only_agent_coordination_gets_an_answer() {
    let f = fixture(Platform::MacOs, Some(MACHINE));
    seed(&f, &[address_row("ada", "ada@example.com", MACHINE)]);
    assert_eq!(read(&f).await, listed(&["ada"]));

    let prefrontal = || facts(principal("prefrontal"));
    let mut acting = prefrontal();
    acting.acts_as_agent = true;
    let mut attested = prefrontal();
    attested.agent_project_id_attested = true;
    let mut automation = prefrontal();
    automation.call_mode = CallMode::Flow;
    automation.flow_id = Some("flow".into());
    let mut program = prefrontal();
    program.call_mode = CallMode::Codemode;
    let mut borrowed = desktop();
    borrowed.codemode_head = Some(Box::new(prefrontal()));
    let before = f.store().load_count();
    for refused in [
        desktop(),
        facts(Principal::Direct),
        paired(PairedDevice::ProductionPhone),
        paired(PairedDevice::UnprovenPhone),
        paired(PairedDevice::App),
        facts(callosum()),
        facts(principal("basal")),
        acting,
        attested,
        automation,
        program,
        borrowed,
    ] {
        f.planes.routes.insert(19, 1, refused.clone());
        for params in [json!({}), json!({"agent_id": "ada"})] {
            assert_eq!(
                call(&f.planes, AUTOMATIONS, params).await,
                refusal("operator_authority_required"),
                "{refused:?}"
            );
        }
    }
    assert_eq!(f.store().load_count(), before);
}
