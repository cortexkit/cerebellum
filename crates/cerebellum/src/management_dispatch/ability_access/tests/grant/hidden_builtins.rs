//! Saved permissions for built-in abilities this build knows but doesn't offer.

use super::app_commands::{fixture, invoke, stored_version};
use super::*;
use crate::ability::{app_command_reviewed_with, host_builtin, MAIL_DRAFTS};
use cerebellum_ability::package::MAIL_ADDRESS;
use cerebellum_ability::{
    app_command::AppCommand,
    package::{builtin_mail_drafts_manifest, builtin_manifest, HOST_BUILTINS, PHOTOSHOP_EXPORT},
};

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
        .abilities = crate::ability::AbilityPlane::as_built_for(Platform::Windows).into();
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
    let on_macos = [
        "calendar",
        "contacts",
        "mail",
        "messages",
        #[cfg(notes_reviewed)]
        "notes",
        "reminders",
    ];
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
            .abilities = crate::ability::AbilityPlane::as_built_for(platform).into();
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

fn photoshop_manifest() -> &'static [u8] {
    host_builtin(PHOTOSHOP_EXPORT).unwrap().manifest
}

#[tokio::test]
async fn withdrawing_a_hidden_photoshop_permission_removes_only_that_one() {
    let f = fixture(Platform::Linux);
    let mut other = stored_version(&f, photoshop_manifest());
    other.agent_id = OTHER.into();
    let kept = save(&f, other);
    let mail = stored_version(&f, builtin_mail_drafts_manifest());
    assert_revoke_removes_only_the_named_row(&f, PHOTOSHOP_EXPORT, kept).await;
    assert_eq!(
        f.store().snapshot(AGENT, &mail.ability).unwrap().row,
        Some(mail)
    );
}

/// Covers every combination of keys, also those this build doesn't have.
#[test]
fn only_the_review_key_of_its_own_ability_makes_an_app_command_callable() {
    let mut declared = Vec::new();
    for builtin in HOST_BUILTINS {
        let package = parse_builtin(builtin.manifest).unwrap();
        for command in package.commands().iter().map(|command| command.command()) {
            declared.push(command);
            for set in 0..1 << HOST_BUILTINS.len() {
                let bound: Vec<_> = HOST_BUILTINS
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| set & (1 << index) != 0)
                    .map(|(_, builtin)| builtin.review_key)
                    .collect();
                let keys = bound.join(",");
                let callable = |platform| app_command_reviewed_with(&keys, platform, command);
                assert_eq!(
                    callable(Platform::MacOs),
                    bound.contains(&builtin.review_key),
                    "{command:?} with {keys:?}"
                );
                assert!(!callable(Platform::Linux) && !callable(Platform::Windows));
            }
        }
    }
    assert_eq!(declared, AppCommand::ALL);
}

/// Both permissions are already saved, as after an update from another build.
/// Photoshop's works again, and Mail's still depends only on Mail's own key.
#[cfg(photoshop_export_reviewed)]
#[tokio::test]
async fn a_saved_photoshop_permission_works_with_its_key_on_macos_only() {
    use super::app_commands::draft;
    use crate::ability_use::host_command::Outcome;
    use cerebellum_ability::app_command::CommandArgs;

    for platform in [Platform::MacOs, Platform::Linux, Platform::Windows] {
        let mut f = fixture(platform);
        let reached = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::clone(&reached);
        cerebellum_ability_service::for_tests::ability::set_invoke_app_command(
            &mut Arc::get_mut(&mut f.planes.management).unwrap().abilities,
            Some(Arc::new(move |_, args| {
                commands.lock().unwrap().push(match args {
                    CommandArgs::MailCreateDraft(_) => AppCommand::MailCreateDraft,
                    CommandArgs::MailSend(_) => AppCommand::MailSend,
                    CommandArgs::PhotoshopDocuments => AppCommand::PhotoshopDocuments,
                    CommandArgs::PhotoshopExport(_) => AppCommand::PhotoshopExport,
                });
                Box::pin(async { Outcome::Created })
            })),
        );
        let rows = [
            stored_version(&f, builtin_mail_drafts_manifest()),
            stored_version(&f, photoshop_manifest()),
        ];
        let macos = platform == Platform::MacOs;
        let mail = macos && cfg!(app_commands_reviewed);
        for (method, section) in [(LIST, "abilities"), (GUIDES, "guides")] {
            let response = call(&f.planes, method, json!({"agent_id": AGENT})).await;
            let shown = |ability: &str| {
                let rows = response["result"][section].as_array().unwrap();
                rows.iter().any(|row| row["ability"] == ability)
            };
            assert_eq!(shown(PHOTOSHOP_EXPORT), macos, "{method}");
            assert_eq!(shown(MAIL_DRAFTS), mail, "{method}");
        }
        let mut expected = Vec::new();
        for (ability, action, input, command, offered) in [
            (
                PHOTOSHOP_EXPORT,
                "documents",
                json!({}),
                AppCommand::PhotoshopDocuments,
                macos,
            ),
            (
                PHOTOSHOP_EXPORT,
                "export",
                json!({"document": 1, "format": "png"}),
                AppCommand::PhotoshopExport,
                macos,
            ),
            (
                MAIL_DRAFTS,
                "create_draft",
                draft(),
                AppCommand::MailCreateDraft,
                mail,
            ),
        ] {
            let reply = invoke(&f, ability, action, input, None).await;
            if offered {
                assert!(reply.get("outcome").is_none(), "{reply}");
                expected.push(command);
            } else {
                assert_eq!(reply["outcome"], "ability_unknown", "{reply}");
            }
        }
        assert_eq!(*reached.lock().unwrap(), expected);
        for row in rows {
            assert_eq!(
                f.store().snapshot(AGENT, &row.ability).unwrap().row,
                Some(row)
            );
        }
    }
}

#[cfg(photoshop_export_reviewed)]
#[tokio::test]
async fn photoshop_export_is_turned_on_once_with_both_commands() {
    let f = fixture(Platform::MacOs);
    let export = json!({"document": 1, "format": "png"});
    let refused = invoke(&f, PHOTOSHOP_EXPORT, "export", export, None).await;
    assert_eq!(refused["outcome"], "ability_grant_required", "{refused}");

    let offer = choices(&f, PHOTOSHOP_EXPORT).await;
    let picks = json!({"app_commands": ["documents", "export"]});
    let (writer, mut outgoing) = mpsc::channel(8);
    start(&f, &writer, 8, grant_params(&offer, picks)).await;
    let check = confirmation(&mut outgoing, "Turn on Photoshop export for this Fonso").await;
    allow(&f, check);
    assert_eq!(
        reply(&mut outgoing, 8).await,
        json!({"result": {"state": "granted"}})
    );
    let row = f.store().snapshot(AGENT, PHOTOSHOP_EXPORT).unwrap().row;
    assert_eq!(row.unwrap().reach.app_commands.len(), 2);
}
