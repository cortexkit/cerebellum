//! What each way of asking for an ability does to the permissions that two
//! agents have saved for it. Only an uninstalled package may cost the agent
//! that didn't ask its permission.

use cerebellum_ability::{
    package::{builtin_manifest, parse_builtin, Package},
    page::ScopeChoice,
    Platform, Token,
};

use subc_protocol::FrameType;

use super::{
    fixture_io::catalog_io,
    grant_effects::{invoke, reply, seed, settings, tool_facts},
    lookup::planes,
    *,
};
use crate::{
    ability_catalog::{lookup, Consumer},
    ability_grants::{
        card_picks::{self, PickError, Surface},
        turn_on::{AbilityVersion, CallAnswer, FreshChoices, Settlement, TurnOnSettlement},
        GrantRow, Picks,
    },
    cingulate_client::{
        desk::ConsentDesk,
        features::CingulateFeatures,
        live_call::{CallHold, LiveCall},
        route::BoxFuture,
        wire, Reply, ScriptedCingulate,
    },
    test_support::cause_samples,
    Planes,
};

const AGENT: &str = "agent";
const OTHER: &str = "other";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const GONE: &str = "@acme/ability-gone";
/// A name nobody ever saved a permission for.
const NOBODY: &str = "@acme/ability-nobody";

/// What the ability that is asked for is on this computer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Known {
    /// A built-in ability that the build doesn't offer.
    Hidden,
    /// Its package was uninstalled.
    Absent,
    /// The permissions came back with a backup, the installed abilities didn't,
    /// and no refresh has run since.
    NeverRefreshed,
    /// The record of the installed abilities can't be read.
    Unreadable,
    /// It is installed, but its copy on disk was altered.
    Altered,
}

impl Known {
    fn name(self) -> &'static str {
        match self {
            Self::Hidden => CALENDAR,
            Self::Absent | Self::NeverRefreshed => GONE,
            Self::Unreadable | Self::Altered => ROOT,
        }
    }
}

struct World {
    _home: Home,
    install: Arc<Reconciler>,
    planes: Planes,
    name: &'static str,
}

impl World {
    /// Two agents have a permission saved for the ability.
    async fn new(known: Known) -> Self {
        let home = Home::new();
        let install = home.load();
        if matches!(known, Known::Altered | Known::Absent) {
            catalog_io!(apply_card_version(&install, 1, "1.0.0", "inc", false)).await;
        }
        if known == Known::Absent {
            run(&install, &everything_uninstalled(2), "empty")
                .await
                .unwrap();
        }
        let name = known.name();
        save_two(&install, name);
        if known == Known::Altered {
            home.corrupt_applied_module(&install);
        }
        let mut planes = planes(&home, &install);
        // No personal-data reader is connected on Windows, so a build for it
        // hides Calendar.
        let platform = if known == Known::Hidden {
            Platform::Windows
        } else {
            Platform::Linux
        };
        Arc::get_mut(&mut planes.management)
            .unwrap()
            .abilities
            .abilities
            .pretend(platform);
        if known == Known::Unreadable {
            planes.catalog = Some(Arc::new(Consumer {
                opener: Arc::new(Route::new(Value::Null, vec![])),
                copies: Some(Arc::clone(&install.copies)),
                installations: None,
                triggers: Arc::default(),
            }));
        }
        Self {
            _home: home,
            install,
            planes,
            name,
        }
    }

    /// The reply without its causes, which the recorded samples check.
    async fn setting(&self, method: &str, name: &str) -> Value {
        cause_samples::without_causes(self.whole_setting(method, name).await)
    }

    async fn whole_setting(&self, method: &str, name: &str) -> Value {
        let mut params = json!({"agent_id": AGENT, "ability": name});
        if method == "ability_access.grant" {
            params["reach_digest"] = json!("sha256:test");
            params["picks"] = json!({});
        }
        reply(&settings(&self.planes, method, params).await)
    }
}

/// The calendar's own manifest under another name.
fn package(name: &str) -> Package {
    let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Calendar)).unwrap();
    manifest["name"] = json!(name);
    parse_builtin(&serde_json::to_vec(&manifest).unwrap()).unwrap()
}

fn save_two(install: &Reconciler, name: &str) {
    let version = AbilityVersion::from_package(&package(name));
    for agent in [AGENT, OTHER] {
        seed(
            install,
            GrantRow {
                agent_id: agent.into(),
                ability: name.into(),
                reach: version.reach.clone(),
                reach_digest: version.reach_digest.clone(),
                acts_allowed: version.acts,
                picks: Picks {
                    mail_address: None,
                    apps: vec![],
                    sites: vec![],
                    stores: [(Token::Calendar.as_str().into(), vec!["live".into()])].into(),
                },
                granted_at_ms: 1,
                machine_uuid: None,
            },
        );
    }
}

/// Whether the permissions of [`AGENT`] and of [`OTHER`] are still saved.
fn saved(install: &Reconciler, name: &str) -> [bool; 2] {
    [AGENT, OTHER].map(|agent| install.grants.snapshot(agent, name).unwrap().row.is_some())
}

/// Check that each lost permission, and no other, was announced as off.
fn assert_announced(install: &Reconciler, name: &str, still_saved: [bool; 2]) {
    let off: Vec<_> = [AGENT, OTHER]
        .into_iter()
        .zip(still_saved)
        .filter(|(_, saved)| !saved)
        .map(|(agent, _)| json!({"agent_id": agent, "ability": name, "state": "none"}))
        .collect();
    assert_eq!(install.events.drain_queued_access_changes(), off);
}

#[tokio::test]
async fn asking_in_settings_removes_only_the_permissions_of_an_uninstalled_ability() {
    for method in [
        "ability_access.get",
        "ability_access.choices",
        "ability_access.grant",
    ] {
        for (known, outcome, kept) in [
            (Known::Hidden, "ability_unknown", [true; 2]),
            (Known::Absent, "ability_not_installed", [false; 2]),
            (Known::Unreadable, "ability_grants_unavailable", [true; 2]),
            (Known::Altered, "ability_copy_invalid", [true; 2]),
            (Known::NeverRefreshed, "ability_unknown", [true; 2]),
        ] {
            let world = World::new(known).await;
            let answer = world.setting(method, world.name).await;
            assert_eq!(answer["outcome"], outcome, "{method} {known:?}: {answer}");
            assert_eq!(
                saved(&world.install, world.name),
                kept,
                "{method} {known:?}"
            );
            assert_announced(&world.install, world.name, kept);
            if known == Known::Hidden {
                assert_eq!(answer, world.setting(method, NOBODY).await, "{method}");
            }
        }
    }
}

#[tokio::test]
async fn a_withdrawal_removes_another_agents_permission_only_with_an_uninstalled_ability() {
    let off = json!({"result": {"state": "none"}});
    let unavailable = json!({"outcome": "ability_grants_unavailable"});
    for (known, answer, kept) in [
        (Known::Hidden, &off, [false, true]),
        (Known::Absent, &off, [false; 2]),
        (Known::Unreadable, &unavailable, [true; 2]),
        (Known::Altered, &off, [false, true]),
        (Known::NeverRefreshed, &off, [false, true]),
    ] {
        let world = World::new(known).await;
        assert_eq!(
            &world.setting("ability_access.revoke", world.name).await,
            answer,
            "{known:?}"
        );
        assert_eq!(saved(&world.install, world.name), kept, "{known:?}");
        assert_announced(&world.install, world.name, kept);
    }
}

#[tokio::test]
async fn settings_say_that_the_copy_of_an_ability_is_damaged() {
    let world = World::new(Known::Altered).await;
    let answer = world.whole_setting("ability_access.get", world.name).await;
    assert_eq!(answer["outcome"], "ability_copy_invalid");
    let name = "ability_access.get.ability_copy_invalid";
    cause_samples::sample(name, FrameType::Response, &answer);
}

#[tokio::test]
async fn using_an_ability_removes_only_the_permissions_of_an_uninstalled_one() {
    for (known, outcome, kept) in [
        (Known::Hidden, "ability_unknown", [true; 2]),
        (Known::Absent, "ability_not_installed", [false; 2]),
        (Known::Unreadable, "ability_grants_unavailable", [true; 2]),
        (Known::Altered, "ability_copy_invalid", [true; 2]),
        (Known::NeverRefreshed, "ability_unknown", [true; 2]),
    ] {
        let world = World::new(known).await;
        let answer = reply(&invoke(&world.planes, world.name, true).await);
        assert_eq!(answer["outcome"], outcome, "{known:?}: {answer}");
        assert_eq!(saved(&world.install, world.name), kept, "{known:?}");
        assert_announced(&world.install, world.name, kept);
        if known == Known::Hidden {
            let nobody = reply(&invoke(&world.planes, NOBODY, true).await);
            assert_eq!(answer, nobody);
        }
    }
}

struct Held;
impl CallHold for Held {
    fn held(&self) -> bool {
        true
    }
}

fn live_calendar() -> Vec<ScopeChoice> {
    vec![ScopeChoice {
        id: "live".into(),
        label: "Live".into(),
        account: None,
        kind: None,
        detail: None,
    }]
}

struct LiveCalendar;
impl FreshChoices for LiveCalendar {
    fn list(&self, _: Token) -> BoxFuture<'_, Result<Vec<ScopeChoice>, PickError>> {
        Box::pin(async { Ok(live_calendar()) })
    }
}

/// The ability can't be used any more when the person allows it on the card.
#[tokio::test]
async fn an_answered_card_removes_only_the_permissions_of_an_uninstalled_ability() {
    for (known, kept) in [
        (Known::Hidden, [true; 2]),
        (Known::Absent, [false; 2]),
        (Known::Unreadable, [true; 2]),
        (Known::NeverRefreshed, [true; 2]),
    ] {
        let world = World::new(known).await;
        let cingulate = ScriptedCingulate::new().accept_execution_reports();
        cingulate.report_features(Some(CingulateFeatures {
            card_picks: true,
            card_presence: true,
            ..Default::default()
        }));
        let desk = ConsentDesk::new(Arc::new(cingulate.clone()));
        let live = LiveCall::new(tool_facts(false).scope.as_ref(), Arc::new(Held)).unwrap();
        let mut session = desk.session(&live).await.unwrap();
        let package = package(world.name);
        let offer = card_picks::build(
            &AbilityVersion::from_package(&package).reach,
            Platform::Linux,
            Surface::Card,
            |_| None,
            |_| async { Ok(live_calendar()) },
        )
        .await
        .unwrap();
        cingulate.then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id": "el_card"})),
        );
        let filing = world
            .install
            .grants
            .file_turn_on(&mut session, &package, offer, None)
            .await
            .unwrap();
        cingulate.then(
            wire::CONSENT_AWAIT,
            Reply::Result(json!({
                "elicitation_id": filing.ask_id(), "state": "answered",
                "answered_choice_id": "allow", "presence": "verified",
                "picks_digest": filing.offered.picks_digest,
                "selections": {"calendar": [filing.offered.card_picks.sections[0].options[0].id]},
            })),
        );
        let settlement = TurnOnSettlement {
            grants: &world.install.grants,
            resolve: &|name: &str| {
                lookup::find(
                    world.planes.catalog.as_deref(),
                    &world.planes.management.abilities,
                    name,
                )
                .map(|found| AbilityVersion::from_package(found.package()))
                .map_err(drop)
            },
            choices: &LiveCalendar,
            publish: &|change| world.planes.calls.events.ability_access_changed(change),
            catalog: world
                .planes
                .catalog
                .as_ref()
                .and_then(|consumer| consumer.installations()),
        };
        let answer = settlement
            .await_filed(
                &mut session,
                &filing,
                Duration::from_secs(60),
                std::future::pending(),
            )
            .await;
        assert!(
            matches!(answer, CallAnswer::Denied(Some(Settlement::AbilityChanged))),
            "{known:?}: {answer:?}"
        );
        assert_eq!(saved(&world.install, world.name), kept, "{known:?}");
        assert_announced(&world.install, world.name, kept);
    }
}

/// The installed abilities are now none, and this module's part is confirmed.
fn everything_uninstalled(revision: u64) -> Route {
    let mut route = active(revision, "empty", &[], vec![]);
    route.generation["active"]["consumers"] = json!(["cerebellum"]);
    route
}

#[tokio::test]
async fn a_missing_active_member_is_not_confirmation_of_an_empty_catalog() {
    let home = Home::new();
    let install = home.load();
    catalog_io!(apply_card_version(&install, 1, "1.0.0", "inc", false)).await;
    save_two(&install, ROOT);
    assert!(install.installed(ROOT));
    assert_eq!(saved(&install, ROOT), [true; 2]);

    // The catalog sends an explicit null when nothing is active. Repeating
    // an incomplete answer after the usual delay must not make it complete.
    let mut reply = view(2, Value::Null, vec![], &[]);
    assert_eq!(
        reply.as_object_mut().unwrap().remove("active"),
        Some(Value::Null)
    );
    let incomplete = Route::new(reply, vec![]);
    let first = run(&install, &incomplete, "first").await;
    tokio::time::pause();
    tokio::time::advance(EMPTY_CONFIRMATION_DELAY + Duration::from_secs(1)).await;
    tokio::time::resume();
    let second = run(&install, &incomplete, "again").await;
    assert_eq!(incomplete.methods(), [INSTALL, INSTALL]);
    assert_eq!(saved(&install, ROOT), [true; 2]);
    assert!(install.installed(ROOT));
    assert_announced(&install, ROOT, [true; 2]);
    assert_eq!(first.unwrap_err().code, MALFORMED);
    assert_eq!(second.unwrap_err().code, MALFORMED);
}

#[tokio::test]
async fn the_first_empty_catalog_waits_before_calls_can_remove_restored_permissions() {
    let world = World::new(Known::NeverRefreshed).await;
    let empty = Route::new(view(1, Value::Null, vec![], &[]), vec![]);
    run(&world.install, &empty, "empty").await.unwrap();
    assert!(world.install.never_refreshed());

    let checking = json!({
        "outcome": "unavailable",
        "remedy": "The list of installed abilities is being checked. Try again in a minute.",
    });
    let answer = world.whole_setting("ability_access.get", GONE).await;
    cause_samples::sample("ability_access.get.checking", FrameType::Response, &answer);
    assert_eq!(cause_samples::without_causes(answer), checking);
    assert_eq!(reply(&invoke(&world.planes, GONE, true).await), checking);
    assert_eq!(saved(&world.install, GONE), [true; 2]);
    assert_announced(&world.install, GONE, [true; 2]);

    let confirm_at = world.install.empty_retry_at.borrow().unwrap();
    let early = confirm_at - Duration::from_secs(5);
    tokio::time::pause();
    tokio::time::advance(early.saturating_duration_since(Instant::now())).await;
    tokio::time::resume();
    run(&world.install, &empty, "early").await.unwrap();
    assert!(world.install.never_refreshed());

    tokio::time::pause();
    tokio::time::advance(confirm_at.saturating_duration_since(Instant::now())).await;
    tokio::time::resume();
    run(&world.install, &empty, "confirmed").await.unwrap();
    assert!(!world.install.never_refreshed());
    assert_eq!(saved(&world.install, GONE), [true; 2]);
    let answer = reply(&invoke(&world.planes, GONE, true).await);
    assert_eq!(answer["outcome"], "ability_not_installed", "{answer}");
    assert_eq!(saved(&world.install, GONE), [false; 2]);
    assert_announced(&world.install, GONE, [false; 2]);
}

#[tokio::test]
async fn the_first_empty_catalog_does_not_wait_without_saved_package_permissions() {
    for builtin_only in [false, true] {
        let home = Home::new();
        let install = home.load();
        if builtin_only {
            save_two(&install, CALENDAR);
        }
        let empty = Route::new(view(1, Value::Null, vec![], &[]), vec![]);
        run(&install, &empty, "empty").await.unwrap();
        assert_eq!(install.applied_snapshot().revision, 1);
        assert!(install.empty_retry_at.borrow().is_none());
        assert_eq!(saved(&install, CALENDAR), [builtin_only; 2]);
        assert!(install.events.drain_queued_access_changes().is_empty());
    }
}

#[tokio::test]
async fn the_first_refresh_after_a_start_removes_the_permissions_of_an_uninstalled_ability() {
    let home = Home::new();
    let before = home.load();
    catalog_io!(apply_card_version(&before, 1, "1.0.0", "inc", false)).await;
    save_two(&before, ROOT);

    let install = home.load();
    // An answer that can't be read tells nothing about what is installed.
    let unreadable = Route::new(Value::Null, vec![]);
    run(&install, &unreadable, "unreadable").await.unwrap_err();
    assert_eq!(saved(&install, ROOT), [true; 2]);
    assert_announced(&install, ROOT, [true; 2]);

    run(&install, &everything_uninstalled(2), "empty")
        .await
        .unwrap();
    assert!(!install.installed(ROOT));
    assert_eq!(saved(&install, ROOT), [false; 2]);
    assert_announced(&install, ROOT, [false; 2]);
}

#[tokio::test]
async fn a_start_that_cannot_read_the_installed_abilities_keeps_every_permission() {
    let home = Home::new();
    let before = home.load();
    catalog_io!(apply_card_version(&before, 1, "1.0.0", "inc", false)).await;
    save_two(&before, ROOT);
    fs::write(home.file(APPLIED_FILE), b"broken").unwrap();
    assert!(home.try_load().is_err());
    assert_eq!(saved(&before, ROOT), [true; 2]);
}

/// An older build could install a package under a name that is built in today.
/// When that package goes, the built-in ability of this build doesn't.
#[tokio::test]
async fn the_first_refresh_after_a_start_keeps_the_permissions_of_a_built_in_ability() {
    let home = Home::new();
    let before = home.load();
    catalog_io!(apply_card_version(&before, 1, "1.0.0", "inc", false)).await;
    let mut applied = (*before.applied_snapshot()).clone();
    let package = applied.packages.remove(ROOT).unwrap();
    applied.packages.insert(CALENDAR.into(), package);
    before.records.write_applied(&applied).unwrap();
    save_two(&before, CALENDAR);

    let install = home.load();
    assert!(install.installed(CALENDAR));
    run(&install, &everything_uninstalled(2), "empty")
        .await
        .unwrap();
    assert!(!install.installed(CALENDAR));
    assert_eq!(saved(&install, CALENDAR), [true; 2]);
    assert_announced(&install, CALENDAR, [true; 2]);
}
