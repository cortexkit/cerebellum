//! What is known about a Fonso after its deletion, also in a later start.

use super::*;
use crate::agent_grants::{AppApproval, GrantSubject};
use crate::computer_grants::{ConsentContext, GrantCaller, GrantNeed, SignedByFixtureTeam};
use crate::CancelHandle;

fn file(home: &Home) -> PathBuf {
    home.0.join("journal").join(ENDED_FILE)
}

fn remembered(home: &Home) -> Vec<String> {
    let Ok(bytes) = fs::read(file(home)) else {
        return Vec::new();
    };
    let saved: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(saved["version"], 1);
    serde_json::from_value(saved["agents"].clone()).unwrap()
}

/// Whether "Signed apps don't ask" may still save an app for this Fonso. Each
/// call asks for an app that nobody has asked for yet.
async fn setting_saves_an_app(planes: &Planes, agent: &str) -> bool {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let app = format!("com.example.app{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let grants = planes.management.agent_grants();
    grants.apply_app_approval(AppApproval::SignedApps);
    let caller = GrantCaller::new("fixture-conversation".into(), agent.into(), true);
    let mut context = ConsentContext::without_carrier(caller);
    context.approvals.signed_apps = true;
    let need = GrantNeed::App {
        bundle_identity: app.clone(),
        display_name: "Fixture App".into(),
        code: Arc::new(SignedByFixtureTeam),
    };
    let admitted = planes
        .management
        .apps
        .computer_grants()
        .require(&need, &context, &CancelHandle::pending())
        .await
        .is_ok();
    let subject = GrantSubject::App(app);
    let saved = grants
        .live_rows(Some(agent), grants.now_ms())
        .unwrap()
        .iter()
        .any(|row| row.subject == subject && row.setting_issued());
    assert_eq!(admitted, saved);
    saved
}

async fn assert_gets_nothing_new(planes: &Planes, agent: &str) {
    assert!(!setting_saves_an_app(planes, agent).await);
    let mut identity = tool_identity();
    identity.agent_project_id = agent.into();
    assert!(!planes
        .deleted_fonsos
        .admit_launch(&planes.sessions, &identity));
    let abilities = planes.management.abilities.ability_grants.as_ref().unwrap();
    let mut row = ability_row(agent);
    row.ability = "@cortexkit/ability-contacts".into();
    let stamp = abilities.snapshot(agent, &row.ability).unwrap().stamp;
    assert!(abilities.compare_and_write(row, stamp).unwrap().is_none());
    assert!(add_rule(planes, agent, Effect::Allow).await.is_err());
    // A login that was being filled in when the Fonso was deleted is recorded
    // only now.
    let signed_in = &planes.signed_in;
    let named = signed_in.agents();
    assert!(signed_in
        .record(agent, "default", "https://example.org")
        .is_err());
    assert!(signed_in
        .initialize_profile(agent, "default", "new-profile", true)
        .is_err());
    assert_eq!(signed_in.agents(), named);
}

#[tokio::test]
async fn deleted_fonso_gets_nothing_after_a_restart_without_agents_and_projects() {
    let home = Home::new().await;
    // The person had taken this app away from it.
    sweep(&home.start(), &Entorhinal::with_gone(false)).await;
    assert_eq!(remembered(&home), [GONE]);

    let planes = home.start();
    assert_gets_nothing_new(&planes, GONE).await;
    assert!(setting_saves_an_app(&planes, OTHER).await);
    let mut identity = tool_identity();
    identity.agent_project_id = OTHER.into();
    assert!(planes
        .deleted_fonsos
        .admit_launch(&planes.sessions, &identity));
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
}

#[tokio::test]
async fn deleted_fonso_without_anything_saved_is_remembered_and_asked_about_once() {
    let home = Home::new().await;
    // Nothing of it is left, as if there never was anything.
    sweep(&home.start(), &Entorhinal::with_gone(false)).await;
    fs::remove_file(file(&home)).unwrap();
    let planes = home.start();
    assert!(!planes.deleted_fonsos.has_ended(GONE));
    let entorhinal = Entorhinal::with_gone(false);

    // Without a connection the pass stops, and the next one goes on there.
    entorhinal.resolve(Answer::Transport);
    sweep(&planes, &entorhinal).await;
    assert_eq!(remembered(&home), Vec::<String>::new());
    entorhinal.resolve(Answer::Reply(replies::retired(GONE)));
    sweep(&planes, &entorhinal).await;
    assert_eq!(remembered(&home), [GONE]);
    assert_gets_nothing_new(&planes, GONE).await;
    assert!(!health_says_browser_left(&planes));

    sweep(&planes, &entorhinal).await;
    sweep(&home.start(), &entorhinal).await;
    assert_eq!(entorhinal.count("agent.resolve"), 2);
    // Nothing was removed, so the journal says nothing.
    assert_eq!(journal_rows(&planes).await, Vec::<Value>::new());
}

#[tokio::test]
async fn id_is_saved_before_the_first_row_goes_and_a_stop_in_between_loses_nothing() {
    let home = Home::new().await;
    let rows = home.all_of(GONE);
    let planes = home.start();
    planes.deleted_fonsos.state().before_removal = Some(Box::new(|| panic!("the computer stops")));
    let stopped =
        tokio::spawn(async move { sweep(&planes, &Entorhinal::with_gone(false)).await }).await;
    assert!(stopped.unwrap_err().is_panic());
    assert_eq!(home.all_of(GONE), rows);
    assert_eq!(remembered(&home), [GONE]);

    let planes = home.start();
    assert_gets_nothing_new(&planes, GONE).await;
    sweep(&planes, &Entorhinal::with_gone(false)).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(remembered(&home), [GONE]);
}

#[tokio::test]
async fn file_that_cannot_be_written_does_not_stop_the_removal() {
    let home = Home::new().await;
    fs::create_dir(file(&home)).unwrap();
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_gets_nothing_new(&planes, GONE).await;

    fs::remove_dir(file(&home)).unwrap();
    sweep(&planes, &entorhinal).await;
    assert_eq!(remembered(&home), [GONE]);
}

#[tokio::test]
async fn damaged_file_counts_as_empty_and_is_written_again() {
    for damaged in [
        "",
        "{",
        r#"["agent_00000000000000bb"]"#,
        r#"{"version": 1}"#,
        r#"{"version": 1, "agents": "agent_00000000000000bb"}"#,
        r#"{"version": 0, "agents": ["agent_00000000000000bb"]}"#,
        r#"{"agents": ["agent_00000000000000bb"]}"#,
    ] {
        let home = Home::new().await;
        fs::write(file(&home), damaged).unwrap();
        let planes = home.start();
        assert!(!planes.deleted_fonsos.has_ended(OTHER), "{damaged}");
        assert!(setting_saves_an_app(&planes, OTHER).await, "{damaged}");
        sweep(&planes, &Entorhinal::with_gone(false)).await;
        assert_eq!(remembered(&home), [GONE], "{damaged}");
    }
}

#[tokio::test]
async fn file_of_a_newer_version_stays_as_it_is() {
    let home = Home::new().await;
    let newer = r#"{"version": 2, "ended": {"agent_00000000000000bb": "why"}}"#;
    fs::write(file(&home), newer).unwrap();
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    sweep(&planes, &entorhinal).await;
    assert_eq!(fs::read_to_string(file(&home)).unwrap(), newer);
    // The removal and this run's memory work without the file.
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_gets_nothing_new(&planes, GONE).await;
    assert!(setting_saves_an_app(&planes, OTHER).await);
    sweep(&planes, &entorhinal).await;
    assert_eq!(entorhinal.count("agent.resolve"), 1);
}

/// Staging refuses a build that doesn't know every format named in the floor. The
/// last version without this list could then no longer be put back.
#[tokio::test]
async fn list_of_ended_fonsos_never_blocks_the_way_back() {
    let home = Home::new().await;

    sweep(&home.start(), &Entorhinal::with_gone(false)).await;

    assert_eq!(remembered(&home), [GONE]);
    let floor = fs::read(home.0.join("journal/format-floor.json")).unwrap();
    let floor: Value = serde_json::from_slice(&floor).unwrap();
    let floors = floor["floors"].as_object().unwrap();
    // The other files that the removal wrote again did raise theirs.
    assert!(!floors.is_empty(), "{floor}");
    assert!(!floors.contains_key("ended-fonsos"), "{floor}");
}

#[tokio::test(start_paused = true)]
async fn list_alone_never_stops_a_living_fonso() {
    let home = Home::new().await;
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    for (case, answer) in replies::not_gone() {
        entorhinal.resolve(answer);
        sweep(&planes, &entorhinal).await;
        assert!(!planes.deleted_fonsos.has_ended(GONE), "{case}");
        assert!(!file(&home).exists(), "{case}");
        assert!(setting_saves_an_app(&planes, GONE).await, "{case}");
    }
}

/// Agents and Projects can say so after its registry was restored from an older
/// backup.
#[tokio::test(start_paused = true)]
async fn fonso_that_lives_again_is_taken_out_when_asked_about_exactly_it() {
    let home = Home::new().await;
    sweep(&home.start(), &Entorhinal::with_gone(false)).await;
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![replies::page(&[GONE, OTHER], &[], None)]);
    // The list alone is not enough, and neither is an unclear answer.
    let unclear = replies::not_gone()
        .into_iter()
        .filter(|(case, _)| *case != "live");
    for (case, answer) in unclear.chain([("gone", Answer::Reply(replies::retired(GONE)))]) {
        entorhinal.resolve(answer);
        sweep(&planes, &entorhinal).await;
        assert!(planes.deleted_fonsos.has_ended(GONE), "{case}");
        assert_eq!(remembered(&home), [GONE], "{case}");
    }

    entorhinal.resolve(Answer::Reply(replies::live(GONE)));
    sweep(&planes, &entorhinal).await;
    assert_eq!(remembered(&home), Vec::<String>::new());
    for planes in [planes, home.start()] {
        assert!(!planes.deleted_fonsos.has_ended(GONE));
        assert!(setting_saves_an_app(&planes, GONE).await);
        add_rule(&planes, GONE, Effect::Allow).await.unwrap();
    }
}

/// The permissions that still allow this Fonso something, one store after the
/// other. Whatever [`Home`] or the test itself saved for it is still there.
async fn allowed(planes: &Planes, agent: &str) -> Vec<&'static str> {
    use crate::{
        agent_grants::{BrowserTarget, GrantDemand},
        email_rules::matching::{Path, SendScope},
    };
    let management = &planes.management;
    let grants = management.agent_grants();
    let holder = GrantHolder::Head {
        agent_id: agent.into(),
    };
    let website = GrantDemand::Browser {
        target: BrowserTarget::AgentProfile,
        origin: "https://example.com".into(),
        severity: crate::authorization::Severity::new(1, false, false),
        hazards: Default::default(),
    };
    let abilities = management.abilities.ability_grants.as_ref().unwrap();
    let to = ["reader@example.org".to_owned()];
    let email = management
        .abilities
        .email_rules
        .evaluate(
            SendScope {
                agent_id: agent,
                mail_account_id: "mail-1",
                sender: "personal@example.test",
                recipients: &to,
            },
            || {
                std::future::ready(email_rules::ComputerId::from_connected_devices_self(
                    "0123456789abcdef0123456789abcdef".into(),
                ))
            },
            &grants.revoke_drain,
            tokio::time::Instant::now() + crate::test_support::HANG_GUARD,
        )
        .await
        .unwrap();
    let listed = grants.shown_rows(Some(agent), grants.now_ms()).unwrap();
    [
        (
            "takeover",
            grants.authorize(&holder, GrantDemand::Takeover).is_some(),
        ),
        ("website", grants.authorize(&holder, website).is_some()),
        (
            "app",
            management
                .apps
                .computer_grants()
                .has_exact_standing_app_grant(agent, "com.example.notes", "signed requirement"),
        ),
        (
            "ability",
            abilities.snapshot(agent, ABILITY).unwrap().row.is_some(),
        ),
        (
            "listed ability",
            !abilities.rows_for_agent(agent).unwrap().is_empty(),
        ),
        ("email", matches!(email.path, Path::Covered(_))),
        ("listed permission", !listed.is_empty()),
        (
            "listed email rule",
            !management
                .abilities
                .email_rules
                .list_for_permissions(Some(agent))
                .await
                .unwrap()
                .is_empty(),
        ),
    ]
    .into_iter()
    .filter_map(|(name, allowed)| allowed.then_some(name))
    .collect()
}

const ALL: [&str; 8] = [
    "takeover",
    "website",
    "app",
    "ability",
    "listed ability",
    "email",
    "listed permission",
    "listed email rule",
];

/// Adds what [`allowed`] needs beside the rows of [`Home`].
async fn allow_more(planes: &Planes, agent: &str) {
    use crate::agent_grants::{BrowserTarget, GrantSubject};
    let grants = planes.management.agent_grants();
    for (subject, target) in [
        (GrantSubject::WholeComputer, None),
        (
            GrantSubject::Origin("https://example.com".into()),
            Some(BrowserTarget::AgentProfile),
        ),
    ] {
        let mut row: AgentGrant = serde_json::from_value(app_row(agent)).unwrap();
        row.subject = subject;
        row.browser_target = target;
        row.max_level = 3;
        row.team_id = None;
        row.designated_requirement = None;
        grants.upsert(row, grants.now_ms()).unwrap();
    }
    let rules = &planes.management.abilities.email_rules;
    let approvals = crate::cingulate_client::ScriptedCingulate::new();
    approvals.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
        deny_revoke_check: true,
        ..Default::default()
    }));
    let desk = crate::cingulate_client::desk::ConsentDesk::new(std::sync::Arc::new(approvals));
    for rule in rules.list(Some(agent)).await.unwrap() {
        if rule.effect == Effect::Block {
            let (outcome, _) = crate::permission_revoke::revoke_direct(
                grants,
                rules,
                planes.management.apps.computer_grants(),
                planes.lease_clock.as_ref(),
                &desk,
                &rule.rule_id,
            )
            .await
            .unwrap();
            assert_eq!(outcome, crate::permission_revoke::RevokeOutcome::Revoked);
        }
    }
}

/// The computer stops after it is saved that the Fonso is gone and before the
/// first of its rows goes.
async fn stopped_before_the_removal() -> Home {
    let home = Home::new().await;
    let planes = home.start();
    for agent in [GONE, OTHER] {
        allow_more(&planes, agent).await;
        assert_eq!(allowed(&planes, agent).await, ALL);
    }
    planes.deleted_fonsos.state().before_removal = Some(Box::new(|| panic!("the computer stops")));
    let stopped =
        tokio::spawn(async move { sweep(&planes, &Entorhinal::with_gone(false)).await }).await;
    assert!(stopped.unwrap_err().is_panic());
    home
}

#[tokio::test]
async fn saved_permissions_of_a_deleted_fonso_allow_nothing_in_a_new_start() {
    let home = stopped_before_the_removal().await;
    let rows = home.all_of(GONE);
    let others = home.all_of(OTHER);

    // Agents and Projects hasn't been asked in this start.
    let planes = home.start();
    assert_eq!(allowed(&planes, GONE).await, Vec::<&str>::new());
    assert_eq!(allowed(&planes, OTHER).await, ALL);
    assert_eq!(home.all_of(GONE), rows);

    // The removal finds the rows although they count no more.
    assert!(known_agents(&planes).await.agents.contains(GONE));
    assert!(planes
        .management
        .agent_grants()
        .agents_with_rows()
        .contains(GONE));
    sweep(&planes, &Entorhinal::with_gone(false)).await;
    assert_eq!(home.all_of(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
}

/// The two answers contradict each other, and a removal can't be undone.
#[tokio::test]
async fn nothing_is_removed_while_the_list_still_has_the_fonso_as_live() {
    let home = stopped_before_the_removal().await;
    let saved = home.all_of(GONE);
    assert!(!saved.is_empty());
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![replies::page(&[GONE, OTHER], &[], None)]);
    entorhinal.resolve(Answer::Reply(replies::retired(GONE)));
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.all_of(GONE), saved);
    // It still gets nothing, because both answers may be right a moment later.
    assert_eq!(allowed(&planes, GONE).await, Vec::<&str>::new());
}

#[tokio::test]
async fn saved_permissions_count_again_when_the_fonso_lives_after_all() {
    let home = stopped_before_the_removal().await;
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![replies::page(&[GONE, OTHER], &[], None)]);
    entorhinal.resolve(Answer::Reply(replies::live(GONE)));
    sweep(&planes, &entorhinal).await;
    assert_eq!(allowed(&planes, GONE).await, ALL);
    assert!(!planes.deleted_fonsos.has_something_left());
}

/// A permission that an action has already chosen is asked about once more
/// right before it is used.
#[tokio::test]
async fn permission_that_was_already_chosen_ends_with_the_fonso() {
    use crate::agent_grants::{GrantDemand, GrantUse};
    let home = Home::new().await;
    let planes = home.start();
    allow_more(&planes, GONE).await;
    let grants = planes.management.agent_grants();
    let holder = GrantHolder::Head {
        agent_id: GONE.into(),
    };
    let chosen = [grants.authorize(&holder, GrantDemand::Takeover).unwrap()];
    let proven = [chosen[0].prove_for_launch().unwrap()];
    assert!(GrantUse::proven_rows_unexpired(&chosen, &proven));

    planes.deleted_fonsos.agents().insert(GONE);

    assert!(!chosen[0].is_live());
    assert!(chosen[0].prove_for_launch().is_err());
    assert!(!GrantUse::proven_rows_unexpired(&chosen, &proven));
}
