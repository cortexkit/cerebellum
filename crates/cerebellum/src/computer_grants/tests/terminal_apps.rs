//! A terminal gets a yes for 30 minutes at most, however the yes was given.

use super::cards::{approve_settings_fixture_card, grants};
use super::*;
use crate::ability_grants::card_text::FleetIdentity;
use crate::agent_grants::TestWebsiteClock;
use crate::agent_grants::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreState, AgentGrants, GrantHolder, GrantSubject,
    InMemoryAgentGrantStorage,
};
use crate::browser_standing_grants::{ManualWallClock, WallClock};
use crate::computer_grants::terminal_apps::FIXTURE as TERMINAL;
use crate::login_capture::vault::{CookieVault, VaultReachError, VaultRoute};
use std::sync::atomic::AtomicBool;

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

/// The grants over a file that already has the lasting rows. The others were
/// given since the start.
fn saved(rows: Vec<AgentGrant>) -> (Arc<ComputerGrants>, Arc<InMemoryAgentGrantStorage>) {
    let (temporary, rows): (Vec<_>, _) = rows
        .into_iter()
        .partition(|row| row.expires_at_ms.is_some());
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
    for row in temporary {
        store.seed_grant(row, store.now_ms()).unwrap();
    }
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

/// The signature of a runtime is the same for every app that runs in it, so a
/// lasting yes would cover them all.
#[test]
fn a_runtime_that_many_apps_share_gets_no_lasting_choice_of_its_own() {
    let grants = grants();
    let caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
    for runtime in [
        "com.apple.python3",
        "org.python.python",
        "net.java.openjdk.java",
        "com.codeweavers.CrossOver.wineloader",
        "org.xquartz.X11",
        "com.apple.osascript",
    ] {
        let need = need(runtime);
        let offered = offered(&grants, &caller, &need);
        assert_eq!(
            offered,
            [ALLOW_30M, COMPUTER_30M, COMPUTER_ALWAYS, DENY],
            "{runtime}"
        );
        // The setting for signed apps gives a lasting yes without asking.
        assert!(grants.grant_signed_app(&caller, &need).is_none());
        let card = question_body(&need, &offered, false, None);
        assert_eq!(
            card["params"]["options"][0]["detail"],
            "Different apps can run in this program"
        );
    }
    assert!(grants.grant_signed_app(&caller, &need(EDITOR)).is_some());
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
    let written = file.load().unwrap().unwrap().grants;
    assert_eq!(ids(written), ["editor"], "the next write leaves it out");
}

/// A row saved before the rule would let every program in the runtime through.
#[tokio::test]
async fn an_old_lasting_yes_for_a_shared_runtime_ends_and_the_next_use_asks() {
    const PYTHON: &str = "org.python.python";
    let mut by_setting = row(
        "setting",
        GrantSubject::App("com.apple.python3".into()),
        false,
    );
    by_setting.card_ref = Some(crate::agent_grants::SETTING_APP_APPROVAL.into());
    let mut elsewhere = row("elsewhere", GrantSubject::App(PYTHON.into()), false);
    elsewhere.machine_uuid = "another".into();
    let (grants, file) = saved(vec![
        row("python", GrantSubject::App(PYTHON.into()), false),
        by_setting,
        row(
            "store",
            GrantSubject::App(
                "win-package:PythonSoftwareFoundation.Python.3.12_qbz5n2kfra8p0!Python".into(),
            ),
            false,
        ),
        elsewhere,
        row("editor", GrantSubject::App(EDITOR.into()), false),
    ]);
    let before = file.load().unwrap();
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    assert!(!grants.holds(&consent.caller, &need(PYTHON)));
    assert!(!grants.holds(&consent.caller, &need("com.apple.python3")));
    assert!(!grants.has_standing_app_grant(FONSO, PYTHON));
    assert!(grants.holds(&consent.caller, &need(EDITOR)));
    assert_eq!(file.load().unwrap(), before, "nothing was written for it");

    approve_settings_fixture_card(&service, &grants, &need(PYTHON), &consent, ALLOW_30M).await;
    assert!(grants.holds(&consent.caller, &need(PYTHON)));
    let written = file.load().unwrap().unwrap().grants;
    let ids: Vec<_> = written.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(ids, ["elsewhere", "editor"]);

    let (grants, _) = saved(vec![row("whole", GrantSubject::WholeComputer, false)]);
    assert!(grants.holds(&consent.caller, &need(PYTHON)));
}

/// Each maker of a Java runtime sets how its launcher's identifier starts.
#[test]
fn a_java_launcher_is_known_by_the_end_of_its_identifier_and_its_file_name() {
    struct Launcher(Option<&'static str>);
    impl AppCode for Launcher {
        fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
            SignedByFixtureTeam.identity()
        }
        fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
            SignedByFixtureTeam.satisfies(requirement)
        }
        fn program_name(&self) -> Result<Option<String>, AppIdentityUnreadable> {
            let name = self.0.ok_or_else(|| AppIdentityUnreadable::Failed {
                detail: "the program exited".into(),
            })?;
            Ok(Some(name.into()))
        }
    }
    for (identity, file, shared) in [
        ("com.azul.zulu.java", Some("java"), true),
        ("com.azul.zulu.java", None, true),
        ("com.example.java", Some("Java Editor"), false),
        ("com.example.javascript", Some("java"), false),
    ] {
        let case = format!("{identity} {file:?}");
        let need = GrantNeed::App {
            bundle_identity: identity.into(),
            display_name: "java".into(),
            code: Arc::new(Launcher(file)),
        };
        let caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
        let choices = offered(&grants(), &caller, &need);
        assert_eq!(!choices.contains(&ALLOW_ALWAYS), shared, "{case}");
        let (old, _) = saved(vec![row("old", GrantSubject::App(identity.into()), false)]);
        assert_eq!(!old.holds(&caller, &need), shared, "{case}");
        // Its card is an ordinary one, without a word about the signature.
        let asked = matches!(old.standing(&caller, &need, false), Standing::Unasked);
        assert_eq!(asked, shared, "{case}");
    }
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

const MINUTE: u64 = 60 * 1000;

/// A running app whose files other programs can change, so that its approval
/// counts only for this process.
struct Changeable {
    app: &'static str,
    open: AtomicBool,
}

impl AppCode for Changeable {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        SignedByFixtureTeam.identity()
    }
    fn satisfies(&self, _requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(false)
    }
    fn process_approval(
        &self,
    ) -> Result<Option<cerebellum_computer::platform::ProcessGrant>, AppIdentityUnreadable> {
        if !self.open.load(Ordering::SeqCst) {
            return Err(AppIdentityUnreadable::Failed {
                detail: "the app closed".into(),
            });
        }
        Ok(Some(cerebellum_computer::platform::ProcessGrant {
            pid: 23,
            bundle_identity: self.app.into(),
            process_generation_evidence: "1".into(),
        }))
    }
}

/// Such an app, with clocks that a test sets.
struct Session {
    grants: Arc<ComputerGrants>,
    code: Arc<Changeable>,
    need: GrantNeed,
    consent: ConsentContext,
    service: Arc<CardService>,
    uptime: Arc<TestWebsiteClock>,
    wall: Arc<ManualWallClock>,
}

impl Session {
    fn new(app: &'static str) -> Self {
        let uptime = TestWebsiteClock::new();
        uptime.set_ms(1000 * MINUTE);
        let wall = Arc::new(ManualWallClock::at(100_000 * MINUTE));
        let store = AgentGrants::in_memory(Some("machine".into()))
            .with_clock(wall.clone())
            .with_lease_clock(uptime.clone());
        let code = Arc::new(Changeable {
            app,
            open: AtomicBool::new(true),
        });
        let service = CardService::new();
        Self {
            grants: Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(store))),
            need: GrantNeed::App {
                bundle_identity: app.into(),
                display_name: "Ghostty".into(),
                code: code.clone(),
            },
            code,
            consent: context(TestCarrier::new(&service)),
            service,
            uptime,
            wall,
        }
    }

    /// Ask, answer with the card's only yes, and return the card.
    async fn approve(&self) -> (GrantAdmission, Value) {
        let cancel = CancelHandle::pending();
        let answer = async {
            let card = self.service.card(1, 1).await;
            assert!(self.service.answer(
                card.header.corr,
                ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
            ));
            let body: Value = serde_json::from_slice(&card.body).unwrap();
            body["params"].clone()
        };
        let (admitted, card) = tokio::join!(
            self.grants.require(&self.need, &self.consent, &cancel),
            answer
        );
        (admitted.unwrap(), card)
    }

    /// Whether the app may be used now, as every reader of the approval sees it.
    fn allowed(&self) -> bool {
        let caller = &self.consent.caller;
        let held = self.grants.holds(caller, &self.need);
        let exact = self.grants.exact_process_approval(caller, self.code.app);
        assert_eq!(exact.is_some(), held);
        // Asked last, because it also removes an approval that has ended.
        let scope = caller.scope.as_ref().unwrap();
        assert_eq!(self.grants.has_live_process_approvals(scope), held);
        held
    }
}

#[tokio::test]
async fn a_terminal_approved_for_one_run_asks_again_after_30_minutes() {
    let session = Session::new(TERMINAL);
    let (admitted, card) = session.approve().await;
    let process = admitted.process.as_ref().unwrap();
    assert_eq!(
        card["options"][0],
        json!({
            "id": "allow_running_app",
            "effect": "grant",
            "label": "Use Ghostty for 30 minutes",
            "detail": "Other programs can change this app's files",
        })
    );
    let facts = card["facts"].as_array().unwrap();
    assert!(facts.iter().any(|fact| fact["label"] == "Commands"));

    // Only elapsed time counts, whatever the wall clock is set to.
    session.wall.advance_ms(300 * MINUTE);
    session.uptime.advance_ms(30 * MINUTE - 1);
    assert!(admitted.commit() && process.still_approved());
    assert!(session.allowed());

    session.uptime.advance_ms(1);
    assert!(session.code.open.load(Ordering::SeqCst), "it still runs");
    assert!(!admitted.commit() && !process.still_approved());
    assert!(!session.allowed());

    let (again, _) = session.approve().await;
    assert!(again.commit() && session.allowed());
    assert!(!admitted.commit(), "the ended approval stays ended");
}

#[tokio::test]
async fn an_ordinary_app_approved_for_one_run_stays_approved_until_it_closes() {
    let session = Session::new(EDITOR);
    let (admitted, card) = session.approve().await;
    assert_eq!(card["options"][0]["label"], "Allow until the app closes");
    session.uptime.advance_ms(3 * 24 * 60 * MINUTE);
    assert!(admitted.commit() && session.allowed());
    session.code.open.store(false, Ordering::SeqCst);
    assert!(!admitted.commit() && !session.allowed());
}

#[tokio::test]
async fn closing_a_terminal_ends_its_approval_before_the_30_minutes() {
    let session = Session::new(TERMINAL);
    let (admitted, _) = session.approve().await;
    session.uptime.advance_ms(MINUTE);
    assert!(admitted.commit() && session.allowed());
    session.code.open.store(false, Ordering::SeqCst);
    assert!(!admitted.commit() && !session.allowed());
}

/// An answer that is applied after its call stopped waiting.
#[tokio::test]
async fn a_late_answer_for_a_terminal_counts_from_when_it_was_given() {
    use crate::cingulate_client::answer_time::{applying, AnswerTime};

    for (minutes_ago, left) in [(20, 10), (30, 0)] {
        let mut session = Session::new(TERMINAL);
        session.consent.park_limit = Duration::ZERO;
        let asked = session
            .grants
            .require(&session.need, &session.consent, &CancelHandle::pending())
            .await;
        let Err(ConsentRefusal::Pending { ask_id }) = asked else {
            panic!("the call waited for an answer: {asked:?}");
        };
        let answered = session.uptime.now_ms() - minutes_ago * MINUTE;
        // The wall clock was set back since the answer.
        let time = AnswerTime::Answered(session.wall.now_ms() + 60 * MINUTE);
        let yes = CardEnding::Granted {
            choice_id: "allow_running_app".into(),
        };
        applying(time, Some(answered), || {
            session.grants.settle(&ask_id, &yes, None)
        })
        .unwrap()
        .unwrap()
        .send_replace(true);
        assert_eq!(session.allowed(), left > 0, "{minutes_ago} minutes ago");
        session.uptime.advance_ms(left * MINUTE);
        assert!(!session.allowed(), "{minutes_ago} minutes ago");
    }
}

/// Grants whose 30-minute rows are saved ones, with clocks that a test sets.
struct Clocks {
    grants: Arc<ComputerGrants>,
    consent: ConsentContext,
    service: Arc<CardService>,
    uptime: Arc<TestWebsiteClock>,
    wall: Arc<ManualWallClock>,
    file: Arc<InMemoryAgentGrantStorage>,
}

const START: u64 = 100_000 * MINUTE;

impl Clocks {
    fn new() -> Self {
        Self::over(Arc::default())
    }

    /// The grants as a newly started module reads them from this file.
    fn over(file: Arc<InMemoryAgentGrantStorage>) -> Self {
        let uptime = TestWebsiteClock::new();
        uptime.set_ms(1000 * MINUTE);
        let wall = Arc::new(ManualWallClock::at(START));
        let store = AgentGrants::open(
            file.clone(),
            &crate::agent_grants::LegacyGrantStores::beside(std::path::Path::new(
                "/nonexistent/agent-grants.json",
            )),
            Some("machine".into()),
        )
        .with_clock(wall.clone())
        .with_lease_clock(uptime.clone());
        let service = CardService::new();
        Self {
            grants: Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(store))),
            consent: context(TestCarrier::new(&service)),
            service,
            uptime,
            wall,
            file,
        }
    }

    /// Answer the terminal's card with `choice`, and return the card.
    async fn approve(&self, choice: &str) -> Value {
        approve_settings_fixture_card(
            &self.service,
            &self.grants,
            &need(TERMINAL),
            &self.consent,
            choice,
        )
        .await
    }

    /// Whether the terminal may be used now, and listed as allowed.
    fn allowed(&self) -> bool {
        let store = self.grants.agent_grants();
        let held = self.grants.holds(&self.consent.caller, &need(TERMINAL));
        let shown = store.shown_rows(None, store.now_ms()).unwrap();
        assert_eq!(!shown.is_empty(), held);
        held
    }
}

#[tokio::test]
async fn thirty_minutes_end_on_the_elapsed_clock_or_the_wall_clock_whichever_is_first() {
    for choice in [ALLOW_30M, COMPUTER_30M] {
        let takeover = |clocks: &Clocks| {
            let caller = &clocks.consent.caller;
            clocks.grants.holds(caller, &GrantNeed::Takeover)
        };
        // The wall clock was set back while the approval ran.
        let clocks = Clocks::new();
        clocks.approve(choice).await;
        let used = clocks
            .grants
            .require(&need(TERMINAL), &clocks.consent, &CancelHandle::pending())
            .await
            .unwrap();
        clocks.uptime.advance_ms(30 * MINUTE - 1);
        clocks.wall.set_ms_for_test(START + MINUTE);
        assert!(used.commit() && clocks.allowed(), "{choice}");
        assert_eq!(takeover(&clocks), choice == COMPUTER_30M);
        let store = clocks.grants.agent_grants();
        let shown = store.shown_rows(None, store.now_ms()).unwrap();
        assert_eq!(shown[0].expires_at_ms, Some(START + MINUTE + 1));
        clocks.uptime.advance_ms(1);
        assert!(!used.commit() && !clocks.allowed(), "{choice}");
        assert!(!takeover(&clocks));

        let clocks = Clocks::new();
        clocks.approve(choice).await;
        clocks.wall.advance_ms(30 * MINUTE);
        assert!(!clocks.allowed(), "{choice}: the wall clock went on");
    }
}

#[tokio::test]
async fn a_yes_that_begins_later_than_now_or_is_longer_than_30_minutes_does_not_count() {
    let clocks = Clocks::new();
    clocks.approve(ALLOW_30M).await;
    clocks.wall.set_ms_for_test(START - 1);
    assert!(!clocks.allowed());
    clocks.wall.set_ms_for_test(START);
    assert!(clocks.allowed());
    // It can be withdrawn in the meantime.
    clocks.wall.set_ms_for_test(START - 1);
    let store = clocks.grants.agent_grants();
    let ids = store.revoke_matching(START - 1, |_| true).unwrap();
    assert_eq!(ids.len(), 1);

    for (minutes, counts) in [(30, true), (31, false)] {
        let clocks = Clocks::new();
        let mut long = row("long", GrantSubject::App(TERMINAL.into()), false);
        long.granted_at_ms = START;
        long.expires_at_ms = Some(START + minutes * MINUTE);
        let store = clocks.grants.agent_grants();
        store.seed_grant(long, START).unwrap();
        assert_eq!(clocks.allowed(), counts, "{minutes} minutes");
    }
}

/// The elapsed clock can't be compared across a restart, so the yes ends with
/// the module, as one for a website does.
#[tokio::test]
async fn a_restart_ends_a_yes_for_30_minutes() {
    let clocks = Clocks::new();
    let card = clocks.approve(ALLOW_30M).await;
    assert!(clocks.allowed());
    assert_eq!(clocks.file.load().unwrap().unwrap().grants, []);
    let restarted = Clocks::over(clocks.file.clone());
    assert!(!restarted.allowed());
    // The next use asks the ordinary question.
    assert_eq!(restarted.approve(ALLOW_30M).await, card);
    assert!(restarted.allowed());

    // Earlier versions saved such a row.
    let mut old = row("old", GrantSubject::App(TERMINAL.into()), false);
    old.granted_at_ms = START;
    old.expires_at_ms = Some(START + 30 * MINUTE);
    clocks
        .file
        .save(&AgentGrantStoreState {
            version: 1,
            grants: vec![old],
        })
        .unwrap();
    let restarted = Clocks::over(clocks.file.clone());
    assert!(!restarted.allowed());
    assert_eq!(restarted.approve(ALLOW_30M).await, card);
}

/// `ComputerGrants::open` gives its store a clock of its own, which must never
/// measure a yes in the running module.
#[test]
fn the_stores_of_the_module_run_on_the_modules_own_clock() {
    let planes = Planes::with_browser_config_journaling(
        Arc::new(crate::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    let own = Arc::as_ptr(planes.lease_clock()).cast::<()>();
    for store in [
        planes.management.agent_grants(),
        planes.management.computer_grants().agent_grants(),
        planes.management.unified_agent_grants().unwrap(),
    ] {
        let clock = store.website_clock().unwrap();
        assert_eq!(Arc::as_ptr(&clock).cast::<()>(), own);
    }
}

/// An answer that is applied after its call stopped waiting.
#[tokio::test]
async fn a_late_answer_that_is_saved_counts_from_when_it_was_given() {
    use crate::cingulate_client::answer_time::{applying, AnswerTime};

    for (minutes_ago, left) in [(20, 10), (30, 0)] {
        let mut clocks = Clocks::new();
        clocks.consent.park_limit = Duration::ZERO;
        let asked = clocks
            .grants
            .require(&need(TERMINAL), &clocks.consent, &CancelHandle::pending())
            .await;
        let Err(ConsentRefusal::Pending { ask_id }) = asked else {
            panic!("the call waited for an answer: {asked:?}");
        };
        let answered = clocks.uptime.now_ms() - minutes_ago * MINUTE;
        // The wall clock was set back since the answer.
        let time = AnswerTime::Answered(START + 60 * MINUTE);
        let yes = CardEnding::Granted {
            choice_id: ALLOW_30M.into(),
        };
        applying(time, Some(answered), || {
            clocks.grants.settle(&ask_id, &yes, None)
        })
        .unwrap()
        .unwrap()
        .send_replace(true);
        assert_eq!(clocks.allowed(), left > 0, "{minutes_ago} minutes ago");
        clocks.uptime.advance_ms(left * MINUTE);
        assert!(!clocks.allowed(), "{minutes_ago} minutes ago");
    }
}

/// The setting for signed apps gives a lasting yes once the 30 minutes are over,
/// also when the wall clock says that they still run.
#[tokio::test]
async fn an_ended_yes_does_not_keep_the_signed_apps_setting_from_working() {
    let clocks = Clocks::new();
    let mut ended = row("ended", GrantSubject::App(EDITOR.into()), false);
    ended.granted_at_ms = START;
    ended.expires_at_ms = Some(START + 30 * MINUTE);
    let store = clocks.grants.agent_grants();
    store.seed_grant(ended, START).unwrap();
    let caller = &clocks.consent.caller;
    clocks.uptime.advance_ms(30 * MINUTE);
    let used = clocks.grants.grant_signed_app(caller, &need(EDITOR));
    assert!(used.unwrap().row().setting_issued());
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
