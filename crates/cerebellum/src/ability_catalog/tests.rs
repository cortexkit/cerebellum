use cerebellum_ability::package::{load_bytes, Package};
use serde_json::{json, Value};

use crate::{ability_grants::Reach, ability_runtime};

use super::{review::Review, wording::card_block};

pub(super) const SAMPLE: &[u8] = include_bytes!(
    "../../../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample/ability.json"
);
pub(super) const MODULE: &[u8] = include_bytes!(
    "../../../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample/module.wasm"
);

fn sample() -> Package {
    load_bytes(SAMPLE, MODULE.to_vec()).unwrap()
}

fn renamed(name: &str, title: &str, edit: impl FnOnce(&mut Value)) -> Package {
    let mut manifest: Value = serde_json::from_slice(SAMPLE).unwrap();
    manifest["name"] = json!(name);
    manifest["title"] = json!(title);
    edit(&mut manifest);
    load_bytes(&serde_json::to_vec(&manifest).unwrap(), MODULE.to_vec()).unwrap()
}

fn helper() -> Package {
    renamed("@cortexkit/ability-helper", "Helper", |manifest| {
        manifest["version"] = json!("2.1.0");
        manifest["operations"][0]["acts"] = json!(true);
        manifest["reach"] = json!({"apps": [], "sites": [], "stores": ["cap/mail.read@1"]});
    })
}

fn accepted_reply(packages: &[(&Package, bool, &[String])]) -> Option<Value> {
    let mut review = Review::default();
    for (package, root, dependency_of) in packages {
        review.add(package, *root, dependency_of, false);
    }
    review.finish()
}

fn check_section(reply: &Value, golden: &str) {
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["card_section"], golden.trim_end_matches('\n'));
}

#[test]
fn one_root_matches_golden() {
    let reply = accepted_reply(&[(&sample(), true, &[])]).unwrap();
    check_section(&reply, include_str!("goldens/one_root.txt"));
}

#[test]
fn dependency_only_matches_golden() {
    let roots = ["@acme/ability-sample".into(), "@acme/ability-other".into()];
    let reply = accepted_reply(&[(&helper(), false, &roots)]).unwrap();
    check_section(&reply, include_str!("goldens/dependency_only.txt"));
}

fn mixed_check() -> Value {
    let second_root = renamed("@acme/ability-sample-more", "Another sample", |_| {});
    let second_helper = renamed("@acme/ability-helper-two", "Helper two", |_| {});
    let first_names = ["@acme/ability-sample".into()];
    let second_names = ["@acme/ability-sample-more".into()];
    accepted_reply(&[
        (&helper(), false, &first_names),
        (&sample(), true, &[]),
        (&second_helper, false, &second_names),
        (&second_root, true, &[]),
    ])
    .unwrap()
}

#[test]
fn mixed_check_groups_blocks_in_request_order_within_each_group() {
    check_section(&mixed_check(), include_str!("goldens/mixed.txt"));
}

#[test]
fn mixed_check_card_facts_match_the_request_order_digest() {
    assert_eq!(
        mixed_check()["card_facts"],
        json!({
            "abilities": 4,
            "digest": include_str!("goldens/mixed.sha256").trim_end_matches('\n'),
        })
    );
}

#[test]
fn many_packages_keep_only_a_count_and_digest_in_card_facts() {
    let packages: Vec<_> = (0..257)
        .map(|index| renamed(&format!("@acme/ability-sample-{index}"), "Sample", |_| {}))
        .collect();
    let inputs: Vec<(&Package, bool, &[String])> = packages
        .iter()
        .map(|package| (package, true, &[][..]))
        .collect();
    let one = accepted_reply(&inputs[..1]).unwrap();
    let many = accepted_reply(&inputs).unwrap();
    let facts = &many["card_facts"];
    let digest = facts["digest"].as_str().unwrap();
    assert_eq!(digest.len(), 64);
    assert!(digest
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
    assert_eq!(*facts, json!({"abilities": 257, "digest": digest}));
    assert_eq!(
        facts.to_string().len(),
        one["card_facts"].to_string().len() + 2
    );
    assert_eq!(
        many["card_section"].as_str().unwrap().split("\n\n").count(),
        257
    );
}

#[test]
fn no_ability_never_yields_an_empty_success_section() {
    assert!(accepted_reply(&[]).is_none());
}

#[test]
fn missing_display_title_uses_package_name() {
    let reach = Reach {
        mail_address: false,
        app_commands: vec![],
        apps: vec![],
        sites: vec![],
        stores: vec!["cap/mail.read@1".into()],
    };
    let block = card_block(
        "@cortexkit/ability-test",
        "3.0.0",
        None,
        false,
        &reach,
        None,
    );
    assert_eq!(
        block.lines().next(),
        Some("@cortexkit/ability-test (@cortexkit/ability-test · version 3.0.0)")
    );
}

#[test]
fn installed_refusals_match_wording_snapshot() {
    let outcomes = [
        "ability_host_unavailable",
        "ability_version_revoked",
        "ability_off",
        "platform_unlisted",
        "reach_unenforceable",
        "ability_copy_invalid",
        "ability_module_invalid",
    ];
    let replies: Vec<_> = outcomes
        .into_iter()
        .map(|code| match ability_runtime::refusal(code) {
            ability_runtime::Failure::Reply(reply) => reply,
            ability_runtime::Failure::Stopped => panic!("expected reply for {code}"),
            ability_runtime::Failure::CommitInProgress => {
                panic!("expected refusal wording for {code}")
            }
        })
        .collect();
    let expected: Vec<Value> = serde_json::from_str(include_str!("goldens/refusals.json")).unwrap();
    assert_eq!(replies, expected);
}
