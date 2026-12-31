//! Every file lives in a folder of its own, and Agents and Projects is a script
//! of its recorded replies.

mod changes;
mod ended;
mod formats;
mod replies;
mod retries;

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use cerebellum_core::health::HealthState;
use serde_json::{json, Value};

use super::*;
use crate::{
    ability_grants::{AbilityGrants, GrantRow},
    agent_grants::{AgentGrant, AgentGrants, FilesystemAgentGrantStorage, GrantHolder},
    browser_signed_in::SignedInDomains,
    cingulate_client::{
        card::CardKind,
        desk::{FileRegistryStore, RaisedCard, RegistryStore},
        live_call::SessionKey,
        ScriptedCingulate,
    },
    computer_capability::apps::PlatformResolver,
    email_rules::{self, Effect, RecipientScope, ReviewedAccount},
    management::ManagementPlane,
    profile::{ProfileLifecycle, RegistryConfig},
    profile_custody::{ProfileCustodyAcquisition, ProfileCustodyKey, ProfileCustodyLocks},
};
use replies::{Answer, Entorhinal};

const GONE: &str = "agent_00000000000000aa";
const OTHER: &str = "agent_00000000000000bb";
const MACHINE: &str = "this-machine";
const ABILITY: &str = "@cortexkit/ability-calendar";

struct Home(PathBuf);

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Home {
    fn empty() -> Self {
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let home = Self(std::env::temp_dir().join(format!(
            "ck-deleted-fonso-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        )));
        for folder in ["journal", "browser"] {
            cerebellum_core::private_fs::create_dir_all(&home.0.join(folder)).unwrap();
        }
        home
    }

    /// Two Fonsos with a row in every file and a saved browser each.
    async fn new() -> Self {
        let home = Self::empty();
        let of_both = |row: fn(&str) -> Value| json!([row(GONE), row(OTHER)]);
        home.write(
            "journal/agent-grants.json",
            &json!({"version": 1, "grants": of_both(app_row)}),
        );
        home.write(
            "journal/app-approval-exceptions.json",
            &json!({"version": 1, "exceptions": of_both(|agent|
                json!({"agent_id": agent, "app": "com.example.notes", "withdrawn_at_ms": 5}))}),
        );
        home.write(
            "journal/permission-removals.json",
            &json!({"version": 1, "unknown_until": null, "removals": of_both(|agent| json!({
                "holder": {"kind": "head", "agent_id": agent}, "browser": null,
                "subject": {"kind": "app", "value": "com.example.mail"},
                // Far ahead, so that it isn't deleted as too old.
                "at": {"uptime_ms": null, "wall_ms": 4_102_444_800_000_u64}}))}),
        );
        for file in ["browser_standing_grants", "user-browser-standing-grants"] {
            home.write(
                &format!("journal/{file}.json"),
                &json!({"version": 1, "grants": of_both(|agent| json!({
                    "agent_id": agent, "subject": {"origin": "https://example.com"},
                    "max_level": 3, "hazards": [], "expires_at_ms": null, "granted_at_ms": 10,
                    "consent_ref": format!("card of {agent}"), "revoked_at_ms": null,
                    "machine_uuid": MACHINE}))}),
            );
        }
        home.write(
            "journal/computer_grants.json",
            &json!({"version": 2, "records": of_both(|agent| json!({
                "agent_project_id": agent, "bundle_identity": "com.example.notes",
                "machine_uuid": "another-machine", "created_at_ms": 10}))}),
        );
        let planes = home.start();
        for agent in [GONE, OTHER] {
            let abilities = planes.management.abilities.ability_grants.as_ref().unwrap();
            let row = ability_row(agent);
            let stamp = abilities.snapshot(agent, ABILITY).unwrap().stamp;
            assert!(abilities.compare_and_write(row, stamp).unwrap().is_some());
            for effect in [Effect::Allow, Effect::Block] {
                add_rule(&planes, agent, effect).await.unwrap();
            }
            save_browser(&planes, agent);
        }
        home
    }

    fn write(&self, name: &str, value: &Value) {
        use std::io::Write;
        cerebellum_core::private_fs::create_new_file(&self.0.join(name))
            .unwrap()
            .write_all(value.to_string().as_bytes())
            .unwrap();
    }

    /// A start of the module on these files.
    fn start(&self) -> Planes {
        let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
        let journal = self.0.join("journal");
        let profiles = ProfileLifecycle::open_with_config(
            self.0.join("browser"),
            RegistryConfig {
                uuid_protocol_compatible: true,
                grant_verifier_available: true,
                sealing_available: true,
                ..RegistryConfig::default()
            },
        )
        .unwrap();
        planes.deleted_fonsos = Arc::new(Ended::open(journal.join(ENDED_FILE)));
        let ended = || planes.deleted_fonsos.agents();
        let grants = AgentGrants::open_filesystem(
            FilesystemAgentGrantStorage::new(journal.join("agent-grants.json")),
            Some(MACHINE.into()),
        )
        .with_ended_agents(ended())
        .with_lease_clock(planes.lease_clock().clone());
        let mut management = ManagementPlane::with_profile_lifecycle(
            Arc::new(PlatformResolver::new()),
            Arc::new(profiles),
        );
        management.profiles = management.profiles.with_isolated_storage(true);
        let mut management = management.with_agent_grants(Arc::new(grants));
        management.abilities.ability_grants = Some(Arc::new(
            AbilityGrants::at_data_home(&self.0.join("abilities"), Some(MACHINE.into()))
                .with_ended_agents(ended()),
        ));
        management.abilities.email_rules = Arc::new(
            email_rules::Store::isolated_disk(journal.join("email-rules.json"))
                .with_ended_agents(ended()),
        );
        planes.management = Arc::new(management);
        planes.signed_in = Arc::new(
            SignedInDomains::open(self.0.join("browser/signed-in-domains.json"))
                .with_ended_agents(ended()),
        );
        planes
    }

    /// Every file below, with its bytes.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        fn collect(folder: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    collect(&path, files);
                } else {
                    files.insert(path.clone(), fs::read(&path).unwrap());
                }
            }
        }
        let mut files = BTreeMap::new();
        collect(&self.0, &mut files);
        files
    }

    /// The names of the files in which the Fonso has something. The file that
    /// remembers deleted Fonsos names them on purpose and doesn't count.
    fn files_naming(&self, agent: &str) -> Vec<String> {
        self.files()
            .into_iter()
            .filter(|(path, bytes)| {
                !path.ends_with(ENDED_FILE)
                    && bytes
                        .windows(agent.len())
                        .any(|text| text == agent.as_bytes())
            })
            .map(|(path, _)| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    /// Every row and record of the Fonso as it is written, and its browser's
    /// files.
    fn all_of(&self, agent: &str) -> Vec<String> {
        fn rows(value: &Value, agent: &str, found: &mut Vec<String>) {
            let of_agent = |value: &Value| value.to_string().contains(agent);
            match value {
                Value::Array(items) => {
                    found.extend(items.iter().filter(|i| of_agent(i)).map(Value::to_string));
                }
                Value::Object(members) => {
                    for (key, value) in members {
                        if key == agent {
                            found.push(value.to_string());
                        } else {
                            rows(value, agent, found);
                        }
                    }
                }
                _ => {}
            }
        }
        let mut found = Vec::new();
        for (path, bytes) in self.files() {
            if path.ends_with(ENDED_FILE) {
                continue;
            }
            if path
                .extension()
                .is_some_and(|extension| extension == "json")
            {
                rows(&serde_json::from_slice(&bytes).unwrap(), agent, &mut found);
            } else if path.ends_with("Cookies") && bytes == agent.as_bytes() {
                found.push(path.display().to_string());
            }
        }
        found
    }
}

const FILES_WITH_ROWS: [&str; 11] = [
    "Cookies",
    ".ck-browser-profile-registry-v1.json",
    "signed-in-domains.json",
    "ability-grants.json",
    "agent-grants.json",
    "app-approval-exceptions.json",
    "browser_standing_grants.json",
    "computer_grants.json",
    "email-rules.json",
    "permission-removals.json",
    "user-browser-standing-grants.json",
];

fn app_row(agent: &str) -> Value {
    json!({
        "id": format!("grt_{agent}"), "holder": {"kind": "head", "agent_id": agent},
        "subject": {"kind": "app", "value": "com.example.notes"}, "browser_target": null,
        "machine_uuid": MACHINE, "granted_at_ms": 10, "expires_at_ms": null,
        "card_ref": "card", "max_level": 4, "hazards": [], "team_id": "TEAM",
        "designated_requirement": "signed requirement"
    })
}

fn ability_row(agent: &str) -> GrantRow {
    serde_json::from_value(json!({
        "agent_id": agent, "ability": ABILITY,
        "reach": {
            "apps": [{
                "title": "Calendar",
                "macos": {"bundle_id": "com.example.calendar", "team_id": "EXAMPLE"},
                "linux": {"desktop_id": "example.desktop"},
                "windows": {"publisher": "Example", "exe": "calendar.exe"}
            }],
            "sites": ["https://example.com"], "stores": ["calendar"]
        },
        "reach_digest": "sha256:example", "acts_allowed": false,
        "picks": {"apps": ["Calendar"], "sites": [], "stores": {"calendar": ["picked"]}},
        "granted_at_ms": 1, "machine_uuid": MACHINE
    }))
    .unwrap()
}

async fn add_rule(planes: &Planes, agent: &str, effect: Effect) -> Result<(), email_rules::Error> {
    let computer = email_rules::ComputerId::from_connected_devices_self(
        "0123456789abcdef0123456789abcdef".into(),
    )
    .unwrap();
    planes
        .management
        .abilities
        .email_rules
        .add(
            email_rules::Add {
                agent_id: agent,
                computer: &computer,
                accounts: &[ReviewedAccount {
                    mail_account_id: "mail-1".into(),
                    addresses: vec!["personal@example.test".into()],
                }],
                recipients: &RecipientScope::Anyone {},
                effect,
            },
            || true,
        )
        .await
        .map(drop)
}

/// The profile of a browser that was closed properly.
fn save_browser(planes: &Planes, agent: &str) {
    use crate::profile::{stamped_bind_context, BindFacts, PrepareResult, ReleaseCause};
    use crate::profile::{DispatchCommitmentToken, InvocationToken, JournalReservationHandle};
    let (root, config) = planes
        .management
        .profiles
        .with_existing_profiles(|registry| {
            let root = registry.root().canonical_path().to_owned();
            Ok((root, registry.config().clone()))
        })
        .unwrap()
        .unwrap();
    let mut profiles = ProfileLifecycle::open_with_config(root, config).unwrap();
    let context = stamped_bind_context(BindFacts {
        principal: "direct:agent".into(),
        conversation_key: format!("conversation of {agent}"),
        agent_project_id: agent.into(),
        session_kind: Some("primary".into()),
        session_kind_attested: true,
        profile_disposition: Some("durable".into()),
        effective_capability_scope: Some(vec!["*".into()]),
        provenance: "daemon_attested_spec_a".into(),
    })
    .unwrap();
    let invocation = InvocationToken::for_test(agent);
    let reservation = JournalReservationHandle::for_test(&invocation, "reservation");
    let PrepareResult::Prepared(prepared) =
        profiles.prepare_context_open(&invocation, &reservation, &context)
    else {
        panic!("the profile was not prepared")
    };
    let folder = profiles
        .prepared_profile_attempt(&prepared)
        .unwrap()
        .directory()
        .to_owned();
    fs::create_dir(folder.join("Default")).unwrap();
    fs::write(folder.join("Default/Cookies"), agent).unwrap();
    let commitment = DispatchCommitmentToken::for_test(&invocation, &reservation, "commitment");
    let crate::profile::LaunchResult::Opened(opened) =
        profiles.launch_prepared_context(prepared, &commitment)
    else {
        panic!("the profile was not opened")
    };
    let uuid = profiles
        .current_open(context.conversation_key())
        .profile_uuid
        .unwrap();
    assert_eq!(
        profiles.release_context(opened, ReleaseCause::SessionEnd),
        crate::profile::ReleaseResult::Released
    );
    planes
        .signed_in
        .initialize_profile(agent, "default", &uuid, true)
        .unwrap();
}

/// A removal note names its Fonso and gives only a total count.
async fn journal_rows(planes: &Planes) -> Vec<Value> {
    planes
        .activity_lines_for_test()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|row| row["what"] == "fonso_removed")
        .map(|row| json!({"agent":row["agent"],"items":row["with"]["items"]}))
        .collect()
}

fn gone_row(removed: Value) -> Value {
    let items = removed
        .as_object()
        .unwrap()
        .values()
        .map(|n| n.as_u64().unwrap())
        .sum::<u64>();
    json!({"agent": GONE, "items": items})
}

fn all_removed() -> Value {
    let mut removed = permissions_removed();
    removed["browser_profiles"] = json!(1);
    removed["signed_in_profiles"] = json!(1);
    removed
}

fn permissions_removed() -> Value {
    json!({"ability_grants": 1, "agent_grants": 1, "app_approval_exceptions": 1,
        "browser_standing_grants": 2, "computer_grants": 1, "email_rules": 2,
        "permission_removals": 1})
}

#[tokio::test]
async fn deleted_or_merged_fonso_loses_everything_and_the_other_nothing() {
    for merged in [false, true] {
        let home = Home::new().await;
        let mut named = home.files_naming(GONE);
        named.sort();
        let mut expected = FILES_WITH_ROWS.map(String::from);
        expected.sort();
        assert_eq!(named, expected);
        let others = home.all_of(OTHER);
        // Two rules and otherwise one of everything.
        assert_eq!(others.len(), FILES_WITH_ROWS.len() + 1);
        let planes = home.start();
        let entorhinal = Entorhinal::with_gone(merged);

        sweep(&planes, &entorhinal).await;

        assert_eq!(home.all_of(GONE), Vec::<String>::new());
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        assert_eq!(home.all_of(OTHER), others);
        assert_eq!(journal_rows(&planes).await, [gone_row(all_removed())]);
        // One route for the list and one for the question, both closed again.
        assert_eq!(entorhinal.methods(), ["agent.list", "agent.resolve"]);
        assert_eq!(entorhinal.routes(), (2, 2));

        // Nothing of the Fonso is left, so nothing is asked about it again.
        sweep(&planes, &entorhinal).await;
        assert_eq!(entorhinal.count("agent.resolve"), 1);
        assert_eq!(home.all_of(OTHER), others);
        assert_eq!(journal_rows(&planes).await.len(), 1);
    }
}

/// Time stands still, so an answer that never comes is a timeout at once.
#[tokio::test(start_paused = true)]
async fn fonso_that_is_not_plainly_gone_loses_nothing() {
    let home = Home::new().await;
    let planes = home.start();
    let before = home.files();
    let entorhinal = Entorhinal::with_gone(false);
    let mut asked = 0;
    for (case, answer) in replies::not_gone() {
        entorhinal.resolve(answer);
        sweep(&planes, &entorhinal).await;
        asked += 1;
        assert_eq!(entorhinal.count("agent.resolve"), asked, "{case}");
        assert_eq!(home.files(), before, "resolve: {case}");
    }
    entorhinal.resolve(Answer::Reply(replies::retired(GONE)));
    for (case, answer) in replies::lists_without_gone() {
        entorhinal.list(vec![answer]);
        sweep(&planes, &entorhinal).await;
        assert_eq!(entorhinal.count("agent.resolve"), asked, "{case}");
        assert_eq!(home.files(), before, "list: {case}");
    }
    assert_eq!(journal_rows(&planes).await, Vec::<Value>::new());
    assert!(!planes.deleted_fonsos.has_ended(GONE));
}

#[tokio::test(start_paused = true)]
async fn list_that_breaks_off_is_used_as_far_as_it_came() {
    for (case, second) in [
        ("error", Answer::Transport),
        ("timeout", Answer::Never),
        ("the same page again", replies::page(&[], &[], Some("next"))),
    ] {
        let home = Home::new().await;
        let planes = home.start();
        let entorhinal = Entorhinal::with_gone(false);
        entorhinal.list(vec![replies::page(&[OTHER], &[GONE], Some("next")), second]);
        sweep(&planes, &entorhinal).await;
        assert_eq!(home.all_of(GONE), Vec::<String>::new(), "{case}");
        assert_eq!(entorhinal.count("agent.list"), 2, "{case}");
    }
}

/// Both Fonsos were deleted.
fn with_both_gone() -> Entorhinal {
    let entorhinal = Entorhinal::default();
    entorhinal.list(vec![replies::page(&[], &[GONE, OTHER], None)]);
    for agent in [GONE, OTHER] {
        let retired = Answer::Reply(replies::retired(agent));
        entorhinal.resolve_about(agent, vec![retired]);
    }
    entorhinal
}

/// The removal of one Fonso can take long, and until it ends the other one must
/// not be allowed anything either.
#[tokio::test]
async fn every_deleted_fonso_is_marked_before_the_first_one_is_removed() {
    let home = Home::new().await;
    let planes = home.start();
    // Left by a deletion that was interrupted.
    let folder = home.0.join(format!("browser/.deleted-{}", "0".repeat(32)));
    cerebellum_core::private_fs::create_dir_all(&folder).unwrap();
    let ended = Arc::clone(&planes.deleted_fonsos);
    let grants = home.0.join("journal/agent-grants.json");
    let (rows, still_there) = (fs::read(&grants).unwrap(), folder.clone());
    let checked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let check = Arc::clone(&checked);
    planes.deleted_fonsos.state().before_removal = Some(Box::new(move || {
        assert!(ended.has_ended(GONE) && ended.has_ended(OTHER));
        assert_eq!(fs::read(&grants).unwrap(), rows, "nothing is removed yet");
        assert!(still_there.exists(), "not even an old folder");
        check.store(true, Ordering::SeqCst);
    }));
    let entorhinal = with_both_gone();

    sweep(&planes, &entorhinal).await;

    assert!(checked.load(Ordering::SeqCst));
    for agent in [GONE, OTHER] {
        assert_eq!(home.files_naming(agent), Vec::<String>::new());
    }
    assert!(!folder.exists());
    assert_eq!(entorhinal.count("agent.resolve"), 2);
    assert!(!planes.deleted_fonsos.has_something_left());
}

/// Whether something of it is saved here or not.
#[tokio::test(start_paused = true)]
async fn fonso_without_an_answer_does_not_keep_the_others_from_being_handled() {
    let home = Home::new().await;
    let saved = home.start();
    let nothing_saved = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    for (case, planes) in [("saved", saved), ("nothing saved", nothing_saved)] {
        for silence in [Answer::Transport, Answer::Never] {
            let entorhinal = with_both_gone();
            // This one is asked about first.
            entorhinal.resolve_about(GONE, vec![silence]);
            sweep(&planes, &entorhinal).await;
            assert!(planes.deleted_fonsos.has_ended(OTHER), "{case}");
            assert!(!planes.deleted_fonsos.has_ended(GONE), "{case}");
        }
    }
    assert_eq!(home.files_naming(OTHER), Vec::<String>::new());
    assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
}

/// A wrong removal can't be undone. Here the question about the other Fonso
/// takes so long that the answer about this one is old when its removal comes.
#[tokio::test(start_paused = true)]
async fn answer_that_got_old_is_asked_for_again_right_before_the_removal() {
    for (again, removed) in [
        (Answer::Reply(replies::retired(GONE)), true),
        (Answer::Reply(replies::live(GONE)), false),
        (Answer::Transport, false),
    ] {
        let home = Home::new().await;
        let planes = home.start();
        let entorhinal = with_both_gone();
        let retired = Answer::Reply(replies::retired(GONE));
        entorhinal.resolve_about(GONE, vec![retired, again.clone()]);
        entorhinal.resolve_about(OTHER, vec![Answer::Never]);
        sweep(&planes, &entorhinal).await;
        assert_eq!(home.files_naming(GONE).is_empty(), removed, "{again:?}");
        assert_eq!(entorhinal.count("agent.resolve"), 3);
        // Without an answer it stays marked, and the next pass goes on.
        let ended = &planes.deleted_fonsos;
        assert_eq!(
            ended.has_ended(GONE),
            !matches!(&again, Answer::Reply(_)) || removed
        );
        assert!(ended.has_something_left(), "the other one is unanswered");
    }
}

/// Agents and Projects may drop old entries from its list. The rest of a Fonso
/// that is known to be gone must not stay for good then.
#[tokio::test(start_paused = true)]
async fn known_deleted_fonso_is_removed_although_the_list_names_it_no_more() {
    let home = Home::new().await;
    let others = home.all_of(OTHER);
    home.start().deleted_fonsos.remember(GONE);
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![replies::page(&[OTHER], &[], None)]);
    let rows = home.all_of(GONE);
    for (case, answer) in replies::not_gone() {
        // A plain "live" gives it back what it had, in a test of its own.
        if case == "live" {
            continue;
        }
        entorhinal.resolve(answer);
        sweep(&planes, &entorhinal).await;
        assert_eq!(home.all_of(GONE), rows, "{case}");
        assert!(planes.deleted_fonsos.has_ended(GONE), "{case}");
        assert!(planes.deleted_fonsos.has_something_left(), "{case}");
    }

    entorhinal.resolve(Answer::Reply(replies::retired(GONE)));
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert!(!planes.deleted_fonsos.has_something_left());
}

/// Without the person's data nothing is saved, but a session that outlives its
/// Fonso is still told no in this run.
#[tokio::test]
async fn deleted_fonso_is_known_although_no_file_names_one() {
    let planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    let entorhinal = Entorhinal::with_gone(false);
    for _ in 0..2 {
        sweep(&planes, &entorhinal).await;
        assert!(planes.deleted_fonsos.has_ended(GONE));
        assert!(!planes.deleted_fonsos.has_ended(OTHER));
        let record = |agent| {
            planes
                .signed_in
                .record(agent, "default", "https://example.com")
        };
        assert!(record(GONE).is_err());
        assert!(record(OTHER).is_ok());
    }
    assert_eq!(entorhinal.count("agent.list"), 2);
    assert_eq!(entorhinal.count("agent.resolve"), 1);
}

#[tokio::test]
async fn browser_that_cannot_be_closed_keeps_its_profile_until_a_later_start() {
    let home = Home::new().await;
    let others = home.all_of(OTHER);
    let planes = home.start();
    // A browser that is running, or couldn't be stopped, holds this.
    let mut locks = ProfileCustodyLocks::open_filesystem(home.0.join("browser")).unwrap();
    let holder = locks.mint_holder().unwrap();
    let ProfileCustodyAcquisition::Acquired(claim) = locks
        .acquire(ProfileCustodyKey::durable(GONE), holder)
        .unwrap()
    else {
        panic!("the profile was already held")
    };
    let entorhinal = Entorhinal::with_gone(false);

    sweep(&planes, &entorhinal).await;
    let mut left = home.files_naming(GONE);
    left.sort();
    assert_eq!(
        left,
        [
            ".ck-browser-profile-registry-v1.json",
            "Cookies",
            "signed-in-domains.json"
        ]
    );
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(permissions_removed())]
    );
    assert!(health_says_browser_left(&planes));

    locks.release_exact(&claim).unwrap();
    let planes = home.start();
    assert!(!health_says_browser_left(&planes));
    sweep(&planes, &entorhinal).await;
    assert!(!health_says_browser_left(&planes));
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(
            json!({"browser_profiles": 1, "signed_in_profiles": 1})
        )]
    );
}

fn health_says_browser_left(planes: &Planes) -> bool {
    let report = crate::control::health_report(&HealthState::new(), &planes.routes, Some(planes));
    let subc_protocol::session::ModuleControlResponse::HealthCheck { status, detail, .. } = report
    else {
        panic!("not a health report")
    };
    let said = detail.is_some_and(|detail| {
        assert!(!detail.contains(GONE), "{detail}");
        detail.contains(BROWSER_LEFT_MESSAGE)
    });
    assert!(!said || status == subc_protocol::session::HealthStatus::Degraded);
    said
}

/// A registry of a newer version, or a damaged one, doesn't say who has a
/// browser, so nobody may conclude that the deleted Fonso has none.
#[tokio::test]
async fn registry_that_cannot_be_read_does_not_say_that_the_browser_is_gone() {
    let home = Home::new().await;
    let registry = home.0.join("browser/.ck-browser-profile-registry-v1.json");
    let saved = fs::read(&registry).unwrap();
    // Otherwise this file would still name the Fonso.
    fs::remove_file(home.0.join("browser/signed-in-domains.json")).unwrap();
    let entorhinal = Entorhinal::with_gone(false);
    let planes = home.start();
    fs::write(&registry, "{").unwrap();
    // The rest is removed. Only the second pass finds nothing else that names
    // the Fonso.
    for _ in 0..2 {
        sweep(&planes, &entorhinal).await;
        assert!(health_says_browser_left(&planes));
        assert!(planes.deleted_fonsos.has_something_left());
    }
    assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));

    // A new start knows only that this Fonso is gone.
    fs::write(&registry, &saved).unwrap();
    let planes = home.start();
    fs::write(&registry, "{").unwrap();
    sweep(&planes, &entorhinal).await;
    assert!(health_says_browser_left(&planes));

    fs::write(&registry, &saved).unwrap();
    sweep(&planes, &entorhinal).await;
    assert!(!health_says_browser_left(&planes));
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    // What was read once in this start isn't doubted later.
    fs::write(&registry, "{").unwrap();
    sweep(&planes, &entorhinal).await;
    assert!(!health_says_browser_left(&planes));
}

#[tokio::test]
async fn registry_that_cannot_be_read_says_nothing_when_no_fonso_was_deleted() {
    let home = Home::new().await;
    let planes = home.start();
    fs::write(
        home.0.join("browser/.ck-browser-profile-registry-v1.json"),
        "{",
    )
    .unwrap();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![replies::page(&[GONE, OTHER], &[], None)]);
    sweep(&planes, &entorhinal).await;
    assert!(!health_says_browser_left(&planes));
    assert!(!planes.deleted_fonsos.has_something_left());
}

/// One permission can't be removed, so the browser wasn't tried, and whether
/// there is one can't be read.
#[tokio::test]
async fn browser_may_be_left_when_neither_it_nor_a_permission_can_be_read() {
    let home = Home::new().await;
    fs::write(home.0.join("journal/email-rules.json"), "not a rule file").unwrap();
    let planes = home.start();
    fs::write(
        home.0.join("browser/.ck-browser-profile-registry-v1.json"),
        "{",
    )
    .unwrap();
    // Without the pass that usually calls this, which reads the registry too.
    remove(&planes, GONE).await;
    assert!(health_says_browser_left(&planes));
}

/// The browser is gone, but some of its folder is still on the disk.
#[cfg(unix)]
#[tokio::test]
async fn health_says_a_left_folder_until_a_later_pass_removes_it() {
    let home = Home::new().await;
    let cookies = home
        .files()
        .into_iter()
        .find(|(path, bytes)| path.ends_with("Default/Cookies") && bytes == GONE.as_bytes())
        .unwrap()
        .0;
    // A removal doesn't go down this far.
    let profile = cookies.ancestors().nth(2).unwrap();
    fs::create_dir_all(profile.join("n/".repeat(80))).unwrap();
    let entorhinal = Entorhinal::with_gone(false);
    let only_a_folder_is_left = |planes: &Planes| {
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        assert!(planes.deleted_fonsos.state().browsers_left.is_empty());
        health_says_browser_left(planes)
    };

    let planes = home.start();
    assert!(!health_says_browser_left(&planes));
    for _ in 0..2 {
        sweep(&planes, &entorhinal).await;
        assert!(only_a_folder_is_left(&planes));
    }
    let planes = home.start();
    sweep(&planes, &entorhinal).await;
    assert!(only_a_folder_is_left(&planes));

    let left: Vec<PathBuf> = fs::read_dir(home.0.join("browser"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.to_string_lossy().contains("/.deleted-"))
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
    fs::rename(left[0].join("n/".repeat(40)), left[0].join("other half")).unwrap();
    sweep(&planes, &entorhinal).await;
    assert!(!left[0].exists());
    assert!(!only_a_folder_is_left(&planes));
}

/// The module was killed while it held the profile, for a launch that started
/// nothing or for the deletion itself.
#[tokio::test]
async fn holder_that_died_does_not_keep_the_browser() {
    let home = Home::new().await;
    let others = home.all_of(OTHER);
    let mut dead = crate::profile_custody::current_supervisor_generation().unwrap();
    dead.start_time -= 1;
    let root = home.0.join("browser");
    let custody = root.join(".ck-browser-profile-custody");
    // Makes the custody folder as production does.
    drop(ProfileCustodyLocks::open_filesystem(&root).unwrap());
    let mut locks = ProfileCustodyLocks::open(
        &root,
        dead,
        crate::profile_custody::FilesystemProfileCustodyJournal::open(&custody).unwrap(),
        crate::profile_custody::KernelSupervisorLiveness,
    )
    .unwrap();
    let holder = locks.mint_holder().unwrap();
    let ProfileCustodyAcquisition::Acquired(_) = locks
        .acquire(ProfileCustodyKey::durable(GONE), holder)
        .unwrap()
    else {
        panic!("the profile was already held")
    };
    drop(locks);
    let planes = home.start();

    sweep(&planes, &Entorhinal::with_gone(false)).await;

    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert!(!health_says_browser_left(&planes));
}

/// The module was killed right after a launch had attached its browser to the
/// profile's record. It hadn't written yet that it would start one, so none was
/// started. While that holder lives, nothing is taken from it.
#[cfg(all(windows, windows_agent_browser_reviewed))]
#[tokio::test]
async fn windows_holder_that_died_before_its_intent_does_not_keep_the_browser() {
    for died in [true, false] {
        let home = Home::new().await;
        let others = home.all_of(OTHER);
        let mut supervisor = crate::profile_custody::current_supervisor_generation().unwrap();
        if died {
            supervisor.start_time -= 1;
        }
        let root = home.0.join("browser");
        let custody = root.join(".ck-browser-profile-custody");
        // Makes the custody folder as production does.
        drop(ProfileCustodyLocks::open_filesystem(&root).unwrap());
        let mut locks = ProfileCustodyLocks::open(
            &root,
            supervisor,
            crate::profile_custody::FilesystemProfileCustodyJournal::open(&custody).unwrap(),
            crate::profile_custody::KernelSupervisorLiveness,
        )
        .unwrap();
        let holder = locks.mint_holder().unwrap();
        let ProfileCustodyAcquisition::Acquired(mut claim) = locks
            .acquire(ProfileCustodyKey::durable(GONE), holder.clone())
            .unwrap()
        else {
            panic!("the profile was already held")
        };
        let planes = home.start();
        let attach = |registry: &crate::profile::ProfileRegistry| {
            Ok(
                cerebellum_browser::for_tests::windows::attach_before_intent(
                    registry,
                    GONE,
                    holder.as_str(),
                    "attempt-one",
                    supervisor,
                ),
            )
        };
        let profiles = planes.management.profiles.with_existing_profiles(attach);
        locks
            .bind_profile_directory(&mut claim, &profiles.unwrap().unwrap())
            .unwrap();
        drop(locks);

        sweep(&planes, &Entorhinal::with_gone(false)).await;

        assert_eq!(home.files_naming(GONE).is_empty(), died);
        assert_eq!(health_says_browser_left(&planes), !died);
        assert_eq!(home.all_of(OTHER), others);
    }
}

#[tokio::test]
async fn permission_file_that_cannot_be_read_is_left_alone_and_the_browser_waits() {
    let home = Home::new().await;
    let rules = home.0.join("journal/email-rules.json");
    let saved = fs::read(&rules).unwrap();
    fs::write(&rules, "not a rule file").unwrap();
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);

    sweep(&planes, &entorhinal).await;
    assert_eq!(fs::read(&rules).unwrap(), b"not a rule file");
    assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
    let mut removed = permissions_removed();
    removed.as_object_mut().unwrap().remove("email_rules");
    assert_eq!(journal_rows(&planes).await, [gone_row(removed)]);
    assert!(health_says_browser_left(&planes));

    fs::write(&rules, saved).unwrap();
    sweep(&home.start(), &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
}

/// Each answer was given before the deletion and is saved after it.
#[tokio::test]
async fn always_allow_that_is_being_saved_does_not_survive() {
    let home = Home::new().await;
    let planes = home.start();
    let abilities = planes.management.abilities.ability_grants.as_ref().unwrap();
    let mut never_granted = ability_row(GONE);
    never_granted.ability = "@cortexkit/ability-contacts".into();
    let granted = ability_row(GONE);
    let stamp = |row: &GrantRow| abilities.snapshot(GONE, &row.ability).unwrap().stamp;
    let (new, old) = (stamp(&never_granted), stamp(&granted));

    sweep(&planes, &Entorhinal::with_gone(false)).await;

    for (row, stamp) in [(never_granted, new), (granted, old)] {
        assert!(abilities
            .compare_and_write(row.clone(), stamp)
            .unwrap()
            .is_none());
        // Also with a stamp that was read after the deletion.
        let fresh = abilities.snapshot(GONE, &row.ability).unwrap().stamp;
        assert!(abilities
            .compare_and_write(row.clone(), fresh)
            .unwrap()
            .is_none());
        assert!(abilities
            .commit_settings_grants(vec![(row, fresh)], |_| true)
            .unwrap()
            .is_none());
    }
    let grants = planes.management.agent_grants();
    let row = |agent| -> AgentGrant {
        let mut row: AgentGrant = serde_json::from_value(app_row(agent)).unwrap();
        row.subject = crate::agent_grants::GrantSubject::App("com.example.maps".into());
        row
    };
    let now = grants.now_ms();
    assert!(grants.upsert(row(GONE), now).is_err());
    let mut worker = row(GONE);
    worker.holder = GrantHolder::Worker {
        agent_id: GONE.into(),
        scope_ref: "worker".into(),
    };
    worker.expires_at_ms = Some(worker.granted_at_ms + 1000);
    assert!(grants.upsert(worker, 11).is_err());
    grants.apply_app_approval(crate::agent_grants::AppApproval::SignedApps);
    grants.assert_ended_app_writes_are_refused(GONE);
    for effect in [Effect::Allow, Effect::Block] {
        assert!(add_rule(&planes, GONE, effect).await.is_err());
    }
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());

    // The other Fonso still gets what the person allows it.
    grants.upsert(row(OTHER), now).unwrap();
    add_rule(&planes, OTHER, Effect::Allow).await.unwrap();
}

fn card(agent: &str) -> RaisedCard {
    RaisedCard {
        elicitation_id: format!("el of {agent}"),
        session: SessionKey {
            owner: "{}".into(),
            scope_ref: format!("session of {agent}"),
            scope_epoch: 1,
        },
        kind: CardKind::AppControl,
        subject: "com.example.notes".into(),
        grant_ids: vec!["allow".into()],
        decline_id: "deny".into(),
        next_steps: Default::default(),
        applied: false,
        lifecycle: crate::cingulate_client::desk::CardLifecycle {
            agent_id: Some(agent.into()),
            ..Default::default()
        },
    }
}

#[tokio::test]
async fn open_cards_are_withdrawn_and_no_browser_starts_any_more() {
    let home = Home::new().await;
    let registry = Arc::new(FileRegistryStore::new(home.0.join("journal/raised.json")));
    registry.save(&[card(GONE), card(OTHER)]).unwrap();
    let planes = home
        .start()
        .with_cingulate(Arc::new(ScriptedCingulate::new()), registry.clone());
    let launch = |agent: &str| {
        let mut identity = tool_identity();
        identity.agent_project_id = agent.into();
        planes
            .deleted_fonsos
            .admit_launch(&planes.sessions, &identity)
    };
    assert!(launch(GONE));

    sweep(&planes, &Entorhinal::with_gone(false)).await;

    assert!(planes.consent.raised(&format!("el of {GONE}")).is_none());
    assert!(planes.consent.raised(&format!("el of {OTHER}")).is_some());
    assert_eq!(registry.load().unwrap().len(), 1);
    assert_eq!(journal_rows(&planes).await.len(), 1);
    assert!(!launch(GONE));
    assert!(launch(OTHER));
}

fn tool_identity() -> cerebellum_core::identity::RouteIdentity {
    crate::AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "session"),
        None,
        None,
        None,
        &subc_protocol::RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .identity
}

/// A change that arrives leads to one more pass, and without one nothing runs.
#[tokio::test]
async fn each_registry_change_is_looked_at_once_more() {
    let home = Home::new().await;
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![replies::page(&[GONE, OTHER], &[], None)]);
    let (changed, changes) = tokio::sync::watch::channel(());
    let work = async {
        entorhinal.closed(1).await;
        assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        assert_eq!(entorhinal.routes(), (1, 1));

        entorhinal.list(vec![replies::page(&[OTHER], &[GONE], None)]);
        changed.send_replace(());
        entorhinal.closed(3).await;
        // The next question comes only after the removal ended.
        changed.send_replace(());
        entorhinal.closed(4).await;
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    };
    let guarded = tokio::time::timeout(crate::test_support::HANG_GUARD, async {
        tokio::select! {
            () = run(&planes, &entorhinal, changes) => panic!("the work ended"),
            () = work => {}
        }
    });
    guarded.await.expect("every pass ended");
}

/// Windows allows an app until it closes in memory only. The session goes on
/// running after its Fonso was deleted, and no file names the Fonso.
#[tokio::test]
async fn a_running_session_loses_its_app_although_nothing_is_saved() {
    use crate::computer_grants::{
        tests::cards::{writable_code, PROCESS_BUNDLE},
        GrantNeed,
    };
    use crate::computer_grants_wire_tests::process::{approve_writable_app, writable_app_planes};
    const AGENT: &str = "test-project";
    let code = writable_code();
    let planes = writable_app_planes(&code);
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    approve_writable_app(&planes, &tx, &mut rx).await;
    let facts = planes.routes.get(1, 1).unwrap();
    let consent = crate::consent_context(&planes, &facts, &tx, 1, 1);
    let need = GrantNeed::App {
        bundle_identity: PROCESS_BUNDLE.into(),
        display_name: "Editor".into(),
        code,
    };
    let grants = planes.management.apps.computer_grants();
    assert!(grants.holds(&consent.caller, &need));
    // The card of the approval is saved for a while. Without it only the
    // approval itself still names the Fonso.
    planes.consent.forget_agent(AGENT).unwrap();
    assert!(planes.consent.agents_with_cards().is_empty());
    assert_eq!(
        known_agents(&planes).await.agents,
        [AGENT.to_owned()].into()
    );

    let terminal = Arc::new(crate::TerminalArbiter::new(
        crate::computer_grants_wire_tests::app_request(99),
    ));
    let cancel = crate::CancelHandle::pending();
    let action = async {
        let admitted = grants.require(&need, &consent, &cancel).await.unwrap();
        assert!(admitted.commit());
        assert!(terminal.gate.begin_mutation());

        sweep(&planes, &Entorhinal::with_deleted(AGENT)).await;

        assert!(!admitted.commit());
        assert!(
            !terminal.gate.begin_mutation(),
            "the action that is under way does nothing more"
        );
        assert!(!grants.holds(&consent.caller, &need));
    };
    crate::terminal_arbiter::scope_call(
        terminal.clone(),
        crate::grant_enforcement::scope(cancel.clone(), action),
    )
    .await;
}
