//! A terminal gets a yes for 30 minutes at most, however the yes was given.

use super::cards::{approve_settings_fixture_card, grants};
use super::*;
use crate::ability_grants::card_text::FleetIdentity;
use crate::agent_grants::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreState, AgentGrants, GrantHolder, GrantSubject,
    InMemoryAgentGrantStorage,
};
use crate::computer_grants::terminal_apps::FIXTURE as TERMINAL;
use crate::login_capture::vault::{CookieVault, VaultReachError, VaultRoute};

const EDITOR: &str = "com.example.Editor";
const FONSO: &str = "test-project";
const HALF_HOUR: u64 = 1_800_000;

fn need(app: &str) -> GrantNeed {
    GrantNeed::App {
        bundle_identity: app.into(),
        display_name: "Ghostty".into(),
        code: Arc::new(SignedByFixtureTeam),
    }
}

fn head() -> GrantHolder {
    GrantHolder::Head {
        agent_id: FONSO.into(),
    }
}

fn row(id: &str, subject: GrantSubject, minutes_30: bool) -> AgentGrant {
    let now = crate::wall_clock_ms();
    AgentGrant {
        id: id.into(),
        holder: head(),
        subject,
        browser_target: None,
        machine_uuid: "machine".into(),
        granted_at_ms: now,
        expires_at_ms: minutes_30.then_some(now + HALF_HOUR),
        card_ref: Some(format!("card-{id}")),
        max_level: 4,
        hazards: vec![],
        team_id: Some("FIXTURE001".into()),
        designated_requirement: Some(
            SignedByFixtureTeam
                .identity()
                .unwrap()
                .designated_requirement,
        ),
    }
}

/// The grants over a file that already has these rows.
fn saved(rows: Vec<AgentGrant>) -> (Arc<ComputerGrants>, Arc<InMemoryAgentGrantStorage>) {
    let file = Arc::new(InMemoryAgentGrantStorage::default());
    file.save(&AgentGrantStoreState {
        version: crate::agent_grants::AGENT_GRANT_STORE_FORMAT.version,
        grants: rows,
    })
    .unwrap();
    let store = AgentGrants::open(
        file.clone(),
        &crate::agent_grants::LegacyGrantStores::beside(std::path::Path::new(
            "/nonexistent/agent-grants.json",
        )),
        Some("machine".into()),
    );
    (
        Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(store))),
        file,
    )
}

fn offered(grants: &ComputerGrants, caller: &GrantCaller, need: &GrantNeed) -> Vec<&'static str> {
    grants.offered_choices(caller, need, SignedByFixtureTeam.identity().ok().as_ref())
}

#[test]
fn a_terminals_card_offers_no_lasting_choice() {
    let grants = grants();
    let mut caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
    assert_eq!(
        offered(&grants, &caller, &need(TERMINAL)),
        [ALLOW_30M, COMPUTER_30M, DENY]
    );
    assert_eq!(
        offered(&grants, &caller, &need(EDITOR)),
        [ALLOW_30M, ALLOW_ALWAYS, COMPUTER_30M, COMPUTER_ALWAYS, DENY]
    );
    caller.holder = Some(GrantHolder::Worker {
        agent_id: FONSO.into(),
        scope_ref: "worker".into(),
    });
    assert_eq!(
        offered(&grants, &caller, &need(TERMINAL)),
        [ALLOW_30M, COMPUTER_30M, DENY]
    );
    caller.holder = None;
    assert_eq!(
        offered(&grants, &caller, &need(TERMINAL)),
        [ALLOW_ONCE, DENY]
    );
}

#[tokio::test]
async fn a_terminals_card_never_replaces_a_lasting_yes_for_the_whole_computer() {
    let (grants, _) = saved(vec![row("whole", GrantSubject::WholeComputer, false)]);
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let other = GrantCaller::new("conversation".into(), "another".into(), true);
    assert_eq!(
        offered(&grants, &other, &need(TERMINAL)),
        [ALLOW_30M, COMPUTER_30M, DENY],
        "another Fonso's lasting yes takes no choice away"
    );

    let params =
        approve_settings_fixture_card(&service, &grants, &need(TERMINAL), &consent, ALLOW_30M)
            .await;
    let choices: Vec<_> = params["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["id"].as_str().unwrap())
        .collect();
    assert_eq!(choices, [ALLOW_30M, DENY]);
    let store = grants.agent_grants();
    let rows = store.live_rows(None, store.now_ms()).unwrap();
    assert!(rows
        .iter()
        .any(|row| row.subject == GrantSubject::WholeComputer && row.expires_at_ms.is_none()));
    assert!(rows.iter().any(|row| {
        row.subject == GrantSubject::App(TERMINAL.into()) && row.expires_at_ms.is_some()
    }));
    assert!(grants.holds(&consent.caller, &need(TERMINAL)));
}

#[tokio::test]
async fn an_old_lasting_yes_for_a_terminal_ends_and_the_next_use_asks() {
    let (grants, file) = saved(vec![
        row("terminal", GrantSubject::App(TERMINAL.into()), false),
        row("editor", GrantSubject::App(EDITOR.into()), false),
    ]);
    let before = file.load().unwrap();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    assert!(!grants.holds(&consent.caller, &need(TERMINAL)));
    assert!(grants.holds(&consent.caller, &need(EDITOR)));

    let store = grants.agent_grants();
    let ids = |rows: Vec<AgentGrant>| rows.into_iter().map(|row| row.id).collect::<Vec<_>>();
    assert_eq!(
        ids(store.live_rows(None, store.now_ms()).unwrap()),
        ["editor"]
    );
    assert_eq!(
        ids(store.shown_rows(None, store.now_ms()).unwrap()),
        ["editor"]
    );
    assert_eq!(grants.list()["grants"].as_array().unwrap().len(), 1);
    assert_eq!(file.load().unwrap(), before, "the file keeps the old row");

    approve_settings_fixture_card(&service, &grants, &need(TERMINAL), &consent, ALLOW_30M).await;
    assert!(grants.holds(&consent.caller, &need(TERMINAL)));
    let shown = store.shown_rows(None, store.now_ms()).unwrap();
    assert!(shown.iter().any(|row| {
        row.subject == GrantSubject::App(TERMINAL.into()) && row.expires_at_ms.is_some()
    }));
}

#[test]
fn only_a_whole_computer_yes_that_ends_covers_a_terminal() {
    let caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
    for minutes_30 in [false, true] {
        let (grants, _) = saved(vec![row("whole", GrantSubject::WholeComputer, minutes_30)]);
        assert_eq!(grants.holds(&caller, &need(TERMINAL)), minutes_30);
        assert!(grants.holds(&caller, &need(EDITOR)));
        assert!(grants.holds(&caller, &GrantNeed::Takeover));
    }
}

#[tokio::test]
async fn the_signed_apps_setting_lets_no_terminal_through() {
    let (grants, file) = saved(vec![]);
    let service = CardService::new();
    let mut consent = context(TestCarrier::new(&service));
    consent.approvals.signed_apps = true;
    let cancel = CancelHandle::pending();
    let admitted = grants
        .require(&need(EDITOR), &consent, &cancel)
        .await
        .unwrap();
    assert!(admitted.row.unwrap().row().setting_issued());
    assert!(service.calls().is_empty());

    let terminal = need(TERMINAL);
    let decline = async {
        let card = service.card(1, 1).await;
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":DENY}))
        ));
    };
    let (declined, ()) = tokio::join!(grants.require(&terminal, &consent, &cancel), decline);
    assert!(matches!(declined, Err(ConsentRefusal::Denied { .. })));
    // A row for the terminal would count for nothing, but it isn't even saved.
    let saved = file.load().unwrap().unwrap().grants;
    let apps: Vec<_> = saved.iter().map(|row| &row.subject).collect();
    assert_eq!(apps, [&GrantSubject::App(EDITOR.into())]);
}

/// Whatever its Fonso holds at the moment, a flow gets no terminal, neither
/// when it runs nor in the check before it is installed.
#[tokio::test]
async fn a_flow_never_uses_a_terminal() {
    let signer = SignedByFixtureTeam
        .identity()
        .unwrap()
        .designated_requirement;
    for (minutes_30, whole) in [(true, false), (true, true), (false, false), (false, true)] {
        let subject = |app: &str| match whole {
            true => GrantSubject::WholeComputer,
            false => GrantSubject::App(app.into()),
        };
        for (app, allowed) in [(TERMINAL, false), (EDITOR, true)] {
            let case = format!("{app}, 30 minutes: {minutes_30}, whole computer: {whole}");
            let (grants, _) = saved(vec![row("yes", subject(app), minutes_30)]);
            assert_eq!(grants.has_standing_app_grant(FONSO, app), allowed, "{case}");
            assert_eq!(
                grants.has_exact_standing_app_grant(FONSO, app, &signer),
                allowed,
                "{case}"
            );
            let mut flow = ConsentContext::without_carrier(GrantCaller::new(
                String::new(),
                FONSO.into(),
                true,
            ));
            flow.unattended = true;
            let used = grants
                .require(&need(app), &flow, &CancelHandle::pending())
                .await;
            match used {
                Ok(_) => assert!(allowed, "{case}"),
                Err(ConsentRefusal::MissingFlowGrant { .. }) => assert!(!allowed, "{case}"),
                Err(other) => panic!("{case}: {other:?}"),
            }
        }
    }
}

#[derive(Clone)]
struct Names;

impl CookieVault for Names {
    fn open(&self) -> BoxFuture<'_, Result<Box<dyn VaultRoute>, VaultReachError>> {
        Box::pin(async { Ok(Box::new(Names) as Box<dyn VaultRoute>) })
    }
}

impl VaultRoute for Names {
    fn call<'a>(
        &'a mut self,
        _request: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, VaultReachError>> {
        Box::pin(async {
            Ok(serde_json::to_vec(
                &json!({"result":{"token":"fleet","agents":[{"agentId":FONSO,"displayName":"Cedar"}]}}),
            )
            .unwrap())
        })
    }
}

#[tokio::test]
async fn a_terminals_card_says_that_the_fonso_can_run_commands() {
    for (app, named, said) in [
        (
            TERMINAL,
            true,
            Some("In a terminal, Cedar can run any command as you."),
        ),
        (
            TERMINAL,
            false,
            Some("In a terminal, a Fonso can run any command as you."),
        ),
        (EDITOR, true, None),
    ] {
        let service = CardService::new();
        let mut planes = app_planes();
        planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
            Arc::new(Running),
            grants(),
        ));
        if named {
            planes
                .management
                .set_ability_fleet_identity(FleetIdentity::for_test(Names));
        }
        let facts = planes.routes.get(1, 1).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let mut consent = crate::consent_context(&planes, &facts, &tx, 1, 1);
        consent.carrier = Some(TestCarrier::new(&service));
        let params = approve_settings_fixture_card(
            &service,
            planes.management.computer_grants(),
            &need(app),
            &consent,
            ALLOW_30M,
        )
        .await;
        let facts = params["facts"].as_array().unwrap();
        let commands: Vec<_> = facts
            .iter()
            .filter(|fact| fact["label"] == "Commands")
            .map(|fact| fact["value"].as_str().unwrap())
            .collect();
        assert_eq!(commands, Vec::from_iter(said), "{app}");
    }
}

/// A program whose files can change keeps its yes until the app closes.
#[test]
fn a_terminal_approved_until_it_closes_gets_the_sentence_too() {
    let body = question_body(
        &need(TERMINAL),
        &[process_approval::ALLOW_RUNNING_APP, DENY],
        false,
        None,
    );
    let facts = body["params"]["facts"].as_array().unwrap();
    assert!(facts.iter().any(|fact| fact["label"] == "Commands"));
    assert_eq!(body["params"]["options"][0]["id"], "allow_running_app");
}

#[cfg(target_os = "linux")]
#[test]
fn a_linux_program_without_a_package_is_judged_by_its_verified_file_name() {
    struct Unpackaged(Result<&'static str, ()>);
    impl AppCode for Unpackaged {
        fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
            SignedByFixtureTeam.identity()
        }
        fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
            SignedByFixtureTeam.satisfies(requirement)
        }
        fn program_name(&self) -> Result<Option<String>, AppIdentityUnreadable> {
            match self.0 {
                Ok(name) => Ok(Some(name.into())),
                Err(()) => Err(AppIdentityUnreadable::Failed {
                    detail: "the program exited".into(),
                }),
            }
        }
    }
    let (grants, _) = saved(vec![row("whole", GrantSubject::WholeComputer, false)]);
    let caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
    for (program, covered) in [(Ok("kitty"), false), (Ok("editor"), true), (Err(()), false)] {
        let need = GrantNeed::App {
            bundle_identity: "sha256:0123".into(),
            // What a window calls itself never decides.
            display_name: "kitty".into(),
            code: Arc::new(Unpackaged(program)),
        };
        assert_eq!(grants.holds(&caller, &need), covered, "{program:?}");
    }
}
