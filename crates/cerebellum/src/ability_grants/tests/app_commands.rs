use cerebellum_ability::{
    package::{builtin_mail_drafts_manifest, builtin_manifest, load_dir, parse_builtin},
    Token,
};
use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};
use sha2::{Digest, Sha256};

use super::*;
use crate::ability_grants::turn_on::AbilityVersion;

fn version() -> AbilityVersion {
    AbilityVersion::from_package(&parse_builtin(builtin_mail_drafts_manifest()).unwrap())
}

fn command_row() -> GrantRow {
    let version = version();
    GrantRow {
        ability: version.ability,
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks: Picks {
            apps: vec![],
            sites: vec![],
            stores: Default::default(),
        },
        ..row()
    }
}

#[test]
fn command_coverage_requires_the_subset_and_never_uses_app_or_store_grants() {
    let both = command_row();
    let mut draft_only = both.clone();
    draft_only.reach.app_commands.truncate(1);
    assert!(!draft_only.covers(&both.reach, true));
    assert!(both.covers(&draft_only.reach, true));
    let narrowed = both.allowed_reach(&draft_only.reach, true).unwrap();
    assert_eq!(
        narrowed.app_commands().unwrap(),
        draft_only.reach.app_commands
    );
    assert_eq!(narrowed.apps(), Err(OutOfReach));
    assert_eq!(narrowed.sites(), Err(OutOfReach));
    assert_eq!(narrowed.store_ids(Token::Mail.as_str()), Err(OutOfReach));

    let mut app_only = row();
    app_only.acts_allowed = true;
    app_only.reach.apps[0].macos.as_mut().unwrap().bundle_id = "com.apple.mail".into();
    app_only.reach.stores.clear();
    app_only.reach.sites.clear();
    let mut with_commands = app_only.reach.clone();
    with_commands.app_commands = both.reach.app_commands.clone();
    assert!(!app_only.covers(&with_commands, true));

    let reader =
        AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Mail)).unwrap());
    let reader_row = GrantRow {
        ability: reader.ability,
        reach: reader.reach,
        reach_digest: reader.reach_digest,
        ..row()
    };
    assert!(reader_row.covers(&reader_row.reach, false));
    assert!(!reader_row.covers(&both.reach, true));
    assert!(!both.covers(&reader_row.reach, false));
}

#[test]
fn legacy_builtin_and_installed_reach_digests_are_unchanged() {
    for (token, pinned) in [
        (
            Token::Calendar,
            "c908b2c2651bcb32947090fee432bee84a4eb56845818b7fe41d2c3e5a65b52c",
        ),
        (
            Token::Contacts,
            "7b8a73b8ac85691e1d49ccdd40b51571d3f80a20833764e5a104988e3c082c3e",
        ),
        (
            Token::Mail,
            "43d6fb28102e78f5e5ab2de044061cb928c366cd17595f6daeb2184e39696360",
        ),
        (
            Token::Messages,
            "79aaa132ad47daf1b09c93663066b4d29d1f58d53edcdaf96f5859f44398a5fd",
        ),
        (
            Token::Reminders,
            "f748c13841eb8418d14ee59627008a50039d5620b7ac3b2b5d4b884b72aa249a",
        ),
    ] {
        let package = parse_builtin(builtin_manifest(token)).unwrap();
        let version = AbilityVersion::from_package(&package);
        assert_eq!(version.reach_digest, format!("sha256:{pinned}"));
        assert_eq!(
            serde_json::to_value(version.reach).unwrap(),
            package.manifest()["reach"]
        );
    }
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../cerebellum-ability/tests/vectors/package-v1/valid-reach/@acme/ability-sample");
    let package = load_dir(path).unwrap();
    let version = AbilityVersion::from_package(&package);
    assert_eq!(
        version.reach_digest,
        "sha256:2b858cbef989d62261955a33afad6b3cc8dc3200e259fe53cb986a1ad1e3c567"
    );
    assert_eq!(
        serde_json::to_value(version.reach).unwrap(),
        package.manifest()["reach"]
    );
}

#[test]
fn legacy_grant_bytes_and_floor_stay_unchanged_until_a_command_grant() {
    let home = DataHome::new();
    let floor = home.path().with_file_name(FORMAT_FLOOR_FILE);
    let store = home.store(Some(MACHINE));
    save(&store, row());
    let legacy_bytes = fs::read(home.path()).unwrap();
    assert_eq!(
        format!("{:x}", Sha256::digest(&legacy_bytes)),
        "3a77670281773544d3d5b70d1df632083370b57668d5b758421822f045fdbc81"
    );
    assert!(!floor.exists());

    let command = command_row();
    save(&store, command.clone());
    let command_image: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
    assert_eq!(
        command_image["format"],
        json!(2),
        "a command image must not pass the old reader's exact format-1 check"
    );
    let reader_formats = crate::durable_formats::readable_formats();
    assert!(reader_formats.contains(&ABILITY_GRANTS_FORMAT));
    assert_eq!(read_floors(&floor).unwrap()["ability-grants"], 2);
    let reopened = home.store(Some(MACHINE));
    assert_eq!(snapshot(&reopened).row, Some(row()));
    assert_eq!(
        reopened.snapshot(AGENT, &command.ability).unwrap().row,
        Some(command.clone())
    );

    save(&store, row());
    let rewritten: Value = serde_json::from_slice(&fs::read(home.path()).unwrap()).unwrap();
    assert_eq!(rewritten, command_image);

    store.revoke(AGENT, &command.ability).unwrap();
    assert_eq!(fs::read(home.path()).unwrap(), legacy_bytes);
    assert_eq!(read_floors(&floor).unwrap()["ability-grants"], 2);
}

#[test]
fn version_one_with_a_command_row_is_malformed_even_for_a_legacy_row_lookup() {
    let home = DataHome::new();
    let contents =
        serde_json::to_vec(&json!({"format": 1, "rows": [row(), command_row()]})).unwrap();
    home.seed(&contents);
    let store = home.store(Some(MACHINE));
    assert!(matches!(
        store.snapshot(AGENT, ABILITY),
        Err(StoreError::Malformed(_))
    ));
}

#[test]
fn command_grant_does_not_replace_the_store_if_the_floor_cannot_be_raised() {
    let home = DataHome::new();
    let store = home.store(Some(MACHINE));
    save(&store, row());
    let legacy_bytes = fs::read(home.path()).unwrap();
    fs::write(
        home.path().with_file_name(FORMAT_FLOOR_FILE),
        b"invalid floor",
    )
    .unwrap();
    let command = command_row();
    let stamp = store.snapshot(AGENT, &command.ability).unwrap().stamp;
    assert!(matches!(
        store.compare_and_write(command, stamp),
        Err(StoreError::Write(_))
    ));
    assert_eq!(fs::read(home.path()).unwrap(), legacy_bytes);
}
