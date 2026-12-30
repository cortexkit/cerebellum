use super::*;
use crate::ability_catalog::reconcile::resolve::{reader_guide, reader_manifest};
use cerebellum_ability::package::builtin_guide;

#[test]
fn organizer_changes_manifest_is_selected_only_for_keyed_macos() {
    if let Ok(expected) = std::env::var("ORGANIZER_CHANGES_TEST_EXPECTED") {
        assert_eq!(
            cfg!(organizer_changes_reviewed),
            expected.parse::<bool>().unwrap()
        );
    }
    for (token, action) in [
        (Token::Calendar, "events.create"),
        (Token::Reminders, "reminders.complete"),
        (Token::Contacts, "contacts.edit"),
    ] {
        for platform in [Platform::MacOs, Platform::Linux, Platform::Windows] {
            let bytes = reader_manifest(platform, token);
            let changes_expected = cfg!(organizer_changes_reviewed) && platform == Platform::MacOs;
            if !changes_expected {
                assert_eq!(bytes, builtin_manifest(token));
            }
            let guide = reader_guide(platform, token);
            assert_eq!(guide == builtin_guide(token), !changes_expected);
            assert_eq!(guide.contains(action), changes_expected);
            let package = parse_builtin(bytes).unwrap();
            assert_eq!(
                package.operation_schemas(action).is_some(),
                changes_expected
            );

            let version = AbilityVersion::from_package(&package);
            let read =
                AbilityVersion::from_package(&parse_builtin(builtin_manifest(token)).unwrap());
            let row = crate::ability_grants::GrantRow {
                agent_id: AGENT.into(),
                ability: read.ability,
                reach: read.reach,
                reach_digest: read.reach_digest,
                acts_allowed: false,
                picks: Picks {
                    mail_address: None,
                    apps: vec![],
                    sites: vec![],
                    stores: Default::default(),
                },
                granted_at_ms: 0,
                machine_uuid: Some("fixture".into()),
            };
            assert_eq!(row.reach_digest, version.reach_digest);
            assert!(row.covers(&version.reach, version.acts));
        }
    }
}
