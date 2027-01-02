//! A terminal gets a yes for 30 minutes at most, however the yes was given.

use super::cards::{approve_settings_fixture_card, grants};
use super::*;
use crate::agent_grants::TestWebsiteClock;
use crate::agent_grants::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreState, AgentGrants, GrantHolder, GrantSubject,
    InMemoryAgentGrantStorage,
};
use crate::browser_standing_grants::{ManualWallClock, WallClock};
use crate::cingulate_client::answer_time::{applying, AnswerTime};
use crate::computer_grants::terminal_apps::FIXTURE as TERMINAL;
use std::ops::AsyncFn;
use std::sync::atomic::AtomicBool;

pub const EDITOR: &str = "com.example.Editor";
pub const FONSO: &str = "test-project";
const HALF_HOUR: u64 = 1_800_000;

pub fn need(app: &str) -> GrantNeed {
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
#[cfg(test)]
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

#[tokio::test]
async fn chat_app_on_open_and_a_lasting_whole_computer_grant_still_asks() {
    use crate::agent_grants::AppApproval;
    let chat = crate::chat_services::FIXTURE;
    let app = need(chat);
    let (grants, _) = saved(vec![row("whole", GrantSubject::WholeComputer, false)]);
    grants
        .agent_grants()
        .apply_app_approval(AppApproval::SignedApps);
    let service = CardService::new();
    let consent = context(TestCarrier::new(&service));
    let signer = SignedByFixtureTeam
        .identity()
        .unwrap()
        .designated_requirement;
    assert!(!grants.holds(&consent.caller, &app));
    assert!(grants.holds(&consent.caller, &need(EDITOR)));
    assert!(grants.grant_signed_app(&consent.caller, &app).is_none());
    assert!(!grants.has_standing_app_grant(FONSO, chat));
    assert!(!grants.has_exact_standing_app_grant(FONSO, chat, &signer));
    let other = GrantCaller::new("conversation".into(), "another".into(), true);
    assert_eq!(
        offered(&grants, &other, &app),
        [ALLOW_30M, ALLOW_ALWAYS, COMPUTER_30M, DENY]
    );
    let params = tokio::time::timeout(
        Duration::from_secs(5),
        approve_settings_fixture_card(&service, &grants, &app, &consent, ALLOW_ALWAYS),
    )
    .await
    .expect("the signed chat app must ask");
    let ids: Vec<_> = params["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, [ALLOW_30M, ALLOW_ALWAYS, DENY]);
    assert_eq!(params["prompt"], "It can read this app and act in it. It can write to anybody there in your name, also to your other Fonsos.");
    assert!(grants.holds(&consent.caller, &app));
    assert!(grants.has_standing_app_grant(FONSO, chat));
    assert!(grants.has_exact_standing_app_grant(FONSO, chat, &signer));

    let (timed, _) = saved(vec![row("timed", GrantSubject::WholeComputer, true)]);
    assert!(timed.holds(&consent.caller, &app));
}

#[test]
fn chat_app_setting_rows_stop_counting_and_only_the_card_row_survives_a_write() {
    use crate::agent_grants::{AppApproval, SETTING_APP_APPROVAL};
    let subject = GrantSubject::App(crate::chat_services::FIXTURE.into());
    let mut automatic = row("automatic", subject.clone(), false);
    automatic.card_ref = Some(SETTING_APP_APPROVAL.into());
    let mut named = row("named", subject, false);
    let other = GrantCaller::new("conversation".into(), "another".into(), true);
    named.holder = other.holder.clone().unwrap();
    let (grants, file) = saved(vec![automatic, named.clone()]);
    let store = grants.agent_grants();
    store.apply_app_approval(AppApproval::SignedApps);
    let caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
    let app = need(crate::chat_services::FIXTURE);
    assert!(!grants.holds(&caller, &app));
    assert!(grants.holds(&other, &app));
    assert_eq!(file.load().unwrap().unwrap().grants.len(), 2);
    store
        .upsert(
            row("editor", GrantSubject::App(EDITOR.into()), false),
            store.now_ms(),
        )
        .unwrap();
    let written = file.load().unwrap().unwrap().grants;
    assert!(!written.iter().any(AgentGrant::setting_issued));
    assert!(written.contains(&named));
    assert!(grants.holds(&other, &app));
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
    grants
        .agent_grants()
        .apply_app_approval(crate::agent_grants::AppApproval::SignedApps);
    let caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
    for runtime in [
        "com.apple.python3",
        "org.python.python",
        "net.java.openjdk.java",
        "com.codeweavers.CrossOver.wineloader",
        "org.xquartz.X11",
        "com.apple.osascript",
        "com.tcltk.wish",
        // Each maker of Java chooses how its launcher's identifier starts.
        "com.azul.zulu.java",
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
            card["params"]["prompt"],
            "It can read this app and act in it. Different apps can run in Ghostty. Your yes covers all of them."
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

/// A copy of the launcher under another name keeps its identifier, so the name of
/// the file isn't asked. An identifier that only looks alike is an ordinary app's.
#[test]
fn a_java_launcher_is_known_by_the_end_of_its_identifier() {
    let caller = GrantCaller::new("conversation".into(), FONSO.into(), true);
    for (identity, shared) in [
        ("com.azul.zulu.java", true),
        ("com.jetbrains.jbr.JAVA", true),
        ("com.example.javascript", false),
        ("com.example.java.editor", false),
    ] {
        let need = need(identity);
        let choices = offered(&grants(), &caller, &need);
        assert_eq!(!choices.contains(&ALLOW_ALWAYS), shared, "{identity}");
        let (old, _) = saved(vec![row("old", GrantSubject::App(identity.into()), false)]);
        assert_eq!(!old.holds(&caller, &need), shared, "{identity}");
        // Its card is an ordinary one, without a word about the signature.
        let asked = matches!(old.standing(&caller, &need, false), Standing::Unasked);
        assert_eq!(asked, shared, "{identity}");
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
    grants
        .agent_grants()
        .apply_app_approval(crate::agent_grants::AppApproval::SignedApps);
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

const MINUTE: u64 = 60 * 1000;

/// A running app whose files other programs can change, so that its approval
/// counts only for this process.
struct Changeable {
    app: &'static str,
    open: AtomicBool,
    /// Whether it has a console window.
    console: AtomicBool,
}

impl AppCode for Changeable {
    fn has_console_window(&self) -> bool {
        self.console.load(Ordering::SeqCst)
    }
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
            .with_fixture_clock(uptime.clone());
        let code = Arc::new(Changeable {
            app,
            open: AtomicBool::new(true),
            console: AtomicBool::new(false),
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
                ScriptedAnswer::Answered(json!({
                    "decision": "allow_running_app",
                    "answered_uptime_ms": self.uptime.now_ms(),
                }))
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
            "label": "Allow for 30 minutes",
        })
    );
    assert_eq!(card["prompt"], "It can read this app and act in it. In a terminal it can run any command as you. Other programs can change this app's files, so this ends when it closes.");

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
    assert_eq!(card["options"][0]["label"], "Allow until it closes");
    session.uptime.advance_ms(3 * 24 * 60 * MINUTE);
    assert!(admitted.commit() && session.allowed());
    session.code.open.store(false, Ordering::SeqCst);
    assert!(!admitted.commit() && !session.allowed());
}

/// The person was asked about it as an ordinary app.
#[tokio::test]
async fn an_app_that_opens_a_console_window_later_asks_again_as_a_terminal() {
    let session = Session::new(EDITOR);
    let (admitted, _) = session.approve().await;
    let console = &session.code.console;
    console.store(true, Ordering::SeqCst);
    assert!(!admitted.commit() && !session.allowed());

    let (again, card) = session.approve().await;
    assert_eq!(card["options"][0]["label"], "Allow for 30 minutes");
    assert!(again.commit() && session.allowed());
    session.uptime.advance_ms(30 * MINUTE);
    assert!(!again.commit() && !session.allowed());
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
        Self::with(file, |store| store)
    }

    fn with(
        file: Arc<InMemoryAgentGrantStorage>,
        change: impl FnOnce(AgentGrants) -> AgentGrants,
    ) -> Self {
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
        .with_fixture_clock(uptime.clone());
        let store = change(store);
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

    /// Ask in this conversation and let the call end with its card still open.
    async fn ask(&self, conversation: &str, need: &GrantNeed) -> String {
        let mut consent = self.consent.clone();
        consent.caller.conversation_key = conversation.into();
        consent.park_limit = Duration::ZERO;
        let asked = self
            .grants
            .require(need, &consent, &CancelHandle::pending())
            .await;
        let Err(ConsentRefusal::Pending { ask_id }) = asked else {
            panic!("the call waited for an answer: {asked:?}");
        };
        self.service.card(1, 1).await;
        ask_id
    }

    /// What the consent service records for an answer given now.
    fn answered_now(&self, choice: &str) -> ScriptedAnswer {
        ScriptedAnswer::Answered(json!({
            "decision": choice,
            "answered_at_ms": self.wall.now_ms(),
            "answered_uptime_ms": self.uptime.now_ms(),
        }))
    }

    /// Apply the answer to a card whose call has ended, with this time.
    fn apply(&self, ask_id: &str, choice: &str, time: AnswerTime, uptime_ms: Option<u64>) {
        let answer = match choice {
            DENY => CardEnding::Declined {
                choice_id: DENY.into(),
            },
            _ => CardEnding::Granted {
                choice_id: choice.into(),
            },
        };
        applying(time, uptime_ms, || {
            self.grants.settle(ask_id, &answer, None)
        })
        .unwrap()
        .unwrap()
        .send_replace(true);
    }

    fn pass(&self, ms: u64) {
        self.uptime.advance_ms(ms);
        self.wall.advance_ms(ms);
    }

    fn rows(&self) -> Vec<AgentGrant> {
        let store = self.grants.agent_grants();
        store.live_rows(None, store.now_ms()).unwrap()
    }

    /// Remove the one permission there is, as the person does in Permissions.
    fn remove(&self) {
        let rows = self.rows();
        assert_eq!(rows.len(), 1);
        let store = self.grants.agent_grants();
        store
            .revoke_with_stopping(&rows[0].id, store.now_ms(), None, |_| {})
            .unwrap();
        assert_eq!(self.rows(), []);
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

/// The wall clock can be set, so it doesn't say when the 30 minutes began. A yes
/// for good has no such end and needs no time.
#[tokio::test]
async fn an_answer_without_its_elapsed_time_gives_no_thirty_minutes() {
    for (app, choice, kept) in [
        (EDITOR, ALLOW_30M, false),
        (EDITOR, COMPUTER_30M, false),
        (EDITOR, ALLOW_ALWAYS, true),
    ] {
        let clocks = Clocks::new();
        let need = need(app);
        let cancel = CancelHandle::pending();
        let answer = async {
            let card = clocks.service.card(1, 1).await;
            let answer = ScriptedAnswer::Answered(json!({
                "decision": choice,
                "answered_at_ms": clocks.wall.now_ms(),
                "answered_uptime_ms": null,
            }));
            assert!(clocks.service.answer(card.header.corr, answer));
        };
        let (used, ()) = tokio::join!(
            clocks.grants.require(&need, &clocks.consent, &cancel),
            answer
        );
        assert_eq!(used.is_ok(), kept, "{choice}");
        assert_eq!(clocks.rows().len(), usize::from(kept), "{choice}");
    }
}

/// An answer that is applied after its call stopped waiting.
#[tokio::test]
async fn a_late_answer_that_is_saved_counts_from_when_it_was_given() {
    for (minutes_ago, left) in [(20, 10), (30, 0)] {
        let mut clocks = Clocks::new();
        clocks.pass(minutes_ago * MINUTE);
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
        let time = AnswerTime::Answered(START + 120 * MINUTE);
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

/// The person allowed the same thing on two cards, in two conversations, and
/// removed the permission after only the second answer had been applied.
#[tokio::test]
async fn an_answer_from_before_a_removal_does_not_bring_the_permission_back() {
    for (app, choice) in [
        (TERMINAL, ALLOW_30M),
        (EDITOR, ALLOW_ALWAYS),
        (EDITOR, COMPUTER_ALWAYS),
    ] {
        let clocks = Clocks::new();
        let carrier = clocks.consent.carrier.clone().unwrap();
        let drain = crate::consent_drain::ConsentDrain::default();
        clocks.grants.register_drain(&drain);
        let next_call = async || {
            let live = carrier.live().unwrap();
            drain.run(&carrier.desk(), &live).await.unwrap()
        };
        let need = need(app);
        let older = clocks.ask("first", &need).await;
        assert!(clocks
            .service
            .answer_id(&older, clocks.answered_now(choice)));
        clocks.pass(MINUTE);
        approve_settings_fixture_card(
            &clocks.service,
            &clocks.grants,
            &need,
            &clocks.consent,
            choice,
        )
        .await;
        clocks.pass(MINUTE);
        clocks.remove();
        clocks.pass(MINUTE);

        assert_eq!(next_call().await.applied, [older], "{app} {choice}");
        assert_eq!(clocks.rows(), [], "{app} {choice}");
        assert!(!clocks.grants.holds(&clocks.consent.caller, &need));

        // The next call asks again, and that answer counts.
        let newer = clocks.ask("first", &need).await;
        assert!(clocks
            .service
            .answer_id(&newer, clocks.answered_now(choice)));
        next_call().await;
        assert_eq!(clocks.rows().len(), 1, "{app} {choice}");
        assert!(clocks.grants.holds(&clocks.consent.caller, &need));
    }
}

/// A yes for the whole computer includes every app, so an older one would give
/// back a removed app, and an older one for an app a part of the removed whole.
#[tokio::test]
async fn a_removal_holds_back_older_answers_that_would_give_any_of_it_back() {
    const OTHER: &str = "com.example.Other";
    let app = |app: &str| GrantSubject::App(app.into());
    for (removed, kept) in [
        (app(EDITOR), vec![app(OTHER)]),
        (GrantSubject::WholeComputer, vec![]),
    ] {
        let clocks = Clocks::new();
        let mut older = Vec::new();
        for (conversation, need, choice) in [
            ("first", need(EDITOR), ALLOW_30M),
            ("first", need(OTHER), ALLOW_30M),
            // An app's card gives the whole computer, too.
            ("second", need(EDITOR), COMPUTER_ALWAYS),
            ("first", GrantNeed::Takeover, COMPUTER_30M),
        ] {
            older.push((clocks.ask(conversation, &need).await, choice));
        }
        let (wall, uptime) = (clocks.wall.now_ms(), clocks.uptime.now_ms());
        let store = clocks.grants.agent_grants();
        let mut newer = row("newer", removed.clone(), true);
        newer.granted_at_ms = START;
        newer.expires_at_ms = Some(START + HALF_HOUR);
        store.seed_grant(newer, START).unwrap();
        clocks.pass(MINUTE);
        clocks.remove();
        for (ask_id, choice) in &older {
            clocks.apply(ask_id, choice, AnswerTime::Answered(wall), Some(uptime));
        }
        let rows: Vec<_> = clocks.rows().into_iter().map(|row| row.subject).collect();
        assert_eq!(rows, kept, "after {removed:?} was removed");
    }
}

/// What was removed can't be read, so nobody knows after a restart whether the
/// permission of such an answer was removed in between.
#[tokio::test]
async fn without_the_saved_removals_an_answer_from_before_the_start_gives_no_app_permission() {
    use AnswerTime::{Answered, RaisedNoEarlierThan, Unknown};
    const UPTIME: u64 = 1000 * MINUTE;
    for (time, uptime_ms, counts) in [
        // The elapsed clock decides, whatever the wall clock was set to.
        (Answered(START + 1), Some(UPTIME - 1), false),
        (Answered(START - 1), Some(UPTIME), true),
        // The computer was started again since the answer, too.
        (Answered(START - 1), Some(UPTIME + 2 * MINUTE), false),
        (Answered(START - 1), None, false),
        (Answered(START), None, true),
        (RaisedNoEarlierThan(START - 1), None, false),
        (Unknown, None, true),
    ] {
        let clocks = Clocks::with(Arc::default(), AgentGrants::with_unreadable_removals);
        let ask_id = clocks.ask("first", &need(EDITOR)).await;
        clocks.pass(MINUTE);
        clocks.apply(&ask_id, ALLOW_ALWAYS, time, uptime_ms);
        assert_eq!(!clocks.rows().is_empty(), counts, "{time:?} {uptime_ms:?}");
    }
}

/// The elapsed clock decides, because the wall clock can be set. An answer
/// without a reading of it is compared by its wall time.
#[tokio::test]
async fn an_answer_counts_after_a_removal_only_if_it_is_shown_to_be_later() {
    use AnswerTime::{Answered, RaisedNoEarlierThan, Unknown};
    const UPTIME: u64 = 1000 * MINUTE;
    // The removal is at START and UPTIME, the answer is applied a minute later.
    for (time, uptime_ms, counts) in [
        (Answered(START - 1), Some(UPTIME + 1), true),
        (Answered(START + 1), Some(UPTIME), false),
        (Unknown, Some(UPTIME + 1), true),
        (Answered(START + 1), None, true),
        (Answered(START), None, false),
        (Answered(START - MINUTE), None, false),
        (RaisedNoEarlierThan(START + 1), None, true),
        (RaisedNoEarlierThan(START), None, false),
        (Unknown, None, false),
        // A reading from after now says nothing, so the wall time decides.
        (Answered(START - 1), Some(UPTIME + 2 * MINUTE), false),
        // The wall clock was set back since this answer.
        (Answered(START + 2 * MINUTE), None, false),
    ] {
        let clocks = Clocks::new();
        let ask_id = clocks.ask("first", &need(EDITOR)).await;
        let mut newer = row("newer", GrantSubject::App(EDITOR.into()), false);
        newer.granted_at_ms = START;
        clocks
            .grants
            .agent_grants()
            .seed_grant(newer, START)
            .unwrap();
        clocks.remove();
        clocks.pass(MINUTE);
        clocks.apply(&ask_id, ALLOW_ALWAYS, time, uptime_ms);
        assert_eq!(!clocks.rows().is_empty(), counts, "{time:?} {uptime_ms:?}");
    }
}

/// The computer sleeps after the person answered and before the waiting call
/// can apply the answer.
#[tokio::test]
async fn a_waiting_call_counts_the_30_minutes_from_the_answer() {
    for (choice, minutes, on_uptime) in [
        (ALLOW_30M, 29, true),
        (ALLOW_30M, 29, false),
        (COMPUTER_30M, 29, true),
        (ALLOW_30M, 30, true),
        (COMPUTER_30M, 510, true),
    ] {
        let case = format!("{choice}, {minutes} minutes, elapsed clock: {on_uptime}");
        let clocks = Clocks::new();
        let (terminal, cancel) = (need(TERMINAL), CancelHandle::pending());
        let answer = async {
            let card = clocks.service.card(1, 1).await;
            let answered = clocks.answered_now(choice);
            clocks.pass(minutes * MINUTE);
            assert!(clocks.service.answer(card.header.corr, answered));
        };
        let asked = async {
            let call = clocks.grants.require(&terminal, &clocks.consent, &cancel);
            tokio::time::timeout(HANG_GUARD, call).await.unwrap()
        };
        let (asked, ()) = tokio::join!(asked, answer);
        if minutes >= 30 {
            assert!(
                matches!(
                    asked,
                    Err(ConsentRefusal::Unavailable {
                        reason: "grant_not_recorded",
                        ..
                    })
                ),
                "{case}: {asked:?}"
            );
            assert!(!clocks.allowed(), "{case}");
            continue;
        }
        let used = asked.unwrap();
        // Either clock alone ends it.
        let advance = |ms| match on_uptime {
            true => clocks.uptime.advance_ms(ms),
            false => clocks.wall.advance_ms(ms),
        };
        advance(MINUTE - 1);
        assert!(used.commit() && clocks.allowed(), "{case}");
        advance(1);
        assert!(!used.commit() && !clocks.allowed(), "{case}");
    }
}

/// The same for a terminal that is approved for one run.
#[tokio::test]
async fn a_waiting_call_counts_the_30_minutes_of_one_run_from_the_answer() {
    for minutes in [29, 30] {
        let session = Session::new(TERMINAL);
        let cancel = CancelHandle::pending();
        let answer = async {
            let card = session.service.card(1, 1).await;
            let answered = ScriptedAnswer::Answered(json!({
                "decision": "allow_running_app",
                "answered_at_ms": session.wall.now_ms(),
                "answered_uptime_ms": session.uptime.now_ms(),
            }));
            session.uptime.advance_ms(minutes * MINUTE);
            session.wall.advance_ms(minutes * MINUTE);
            assert!(session.service.answer(card.header.corr, answered));
        };
        let call = session
            .grants
            .require(&session.need, &session.consent, &cancel);
        let (asked, ()) = tokio::join!(tokio::time::timeout(HANG_GUARD, call), answer);
        let asked = asked.unwrap();
        if minutes == 30 {
            assert!(
                matches!(
                    asked,
                    Err(ConsentRefusal::Unavailable {
                        reason: "grant_not_recorded",
                        ..
                    })
                ),
                "{asked:?}"
            );
            assert!(!session.allowed());
            continue;
        }
        let used = asked.unwrap();
        session.uptime.advance_ms(MINUTE - 1);
        assert!(used.commit() && session.allowed());
        session.uptime.advance_ms(1);
        assert!(!used.commit() && !session.allowed());
    }
}

/// How a call uses the app: like typing into it, or by moving the real mouse
/// over it, which only checks the app's permission.
#[derive(Clone, Copy, Debug)]
pub enum Uses {
    App,
    Pointer,
}

/// The refusal answers an older card, so it removes no permission.
pub async fn check_running_app_refusal(
    stopped_by: impl for<'a> AsyncFn(
        &'a Arc<ComputerGrants>,
        &'a ConsentContext,
        (Uses, GrantNeed, &'a str),
        Box<dyn FnOnce() + 'a>,
    ) -> bool,
) {
    for uses in [Uses::App, Uses::Pointer] {
        for (app, conversation, stops) in [
            (EDITOR, "conversation", true),
            ("com.example.Other", "conversation", false),
            (EDITOR, "another", false),
        ] {
            let case = format!("{uses:?} {app} {conversation}");
            let clocks = Clocks::new();
            let older = clocks.ask("conversation", &need(EDITOR)).await;
            approve_settings_fixture_card(
                &clocks.service,
                &clocks.grants,
                &GrantNeed::Takeover,
                &clocks.consent,
                COMPUTER_30M,
            )
            .await;
            let time = AnswerTime::Answered(START);
            let deny = || clocks.apply(&older, DENY, time, Some(clocks.uptime.now_ms()));
            let stopped = stopped_by(
                &clocks.grants,
                &clocks.consent,
                (uses, need(app), conversation),
                Box::new(deny),
            )
            .await;
            assert_eq!(stopped, stops, "{case}");
            assert_eq!(clocks.rows().len(), 1, "{case}: the wider yes stays");
            assert!(clocks
                .grants
                .holds(&clocks.consent.caller, &GrantNeed::Takeover));
            assert!(!clocks.grants.holds(&clocks.consent.caller, &need(EDITOR)));

            // A removal ends the call in the same way.
            clocks.grants.end_conversation("conversation");
            let remove = || clocks.remove();
            assert!(
                stopped_by(
                    &clocks.grants,
                    &clocks.consent,
                    (uses, need(app), conversation),
                    Box::new(remove),
                )
                .await
            );
        }
    }
}

/// The same for the mouse and keyboard, which a yes for the whole computer gives,
/// too: the running call ends, and the next one isn't admitted.
#[tokio::test]
async fn dont_allow_for_the_mouse_counts_under_a_yes_for_the_whole_computer() {
    for (conversation, stops) in [("conversation", true), ("another", false)] {
        let clocks = Clocks::new();
        let older = clocks.ask("conversation", &GrantNeed::Takeover).await;
        clocks.approve(COMPUTER_30M).await;
        let mut consent = clocks.consent.clone();
        consent.caller.conversation_key = conversation.into();
        let ask = async || {
            let cancel = CancelHandle::pending();
            let call = clocks
                .grants
                .require(&GrantNeed::Takeover, &consent, &cancel);
            tokio::time::timeout(HANG_GUARD, call).await.unwrap()
        };
        let running = ask().await.unwrap();
        let time = AnswerTime::Answered(START);
        clocks.apply(&older, DENY, time, Some(clocks.uptime.now_ms()));
        assert_eq!(running.commit(), !stops, "{conversation}");
        assert_eq!(ask().await.is_ok(), !stops, "{conversation}");
        let held = clocks.grants.holds(&consent.caller, &GrantNeed::Takeover);
        assert_eq!(held, !stops, "{conversation}");
        assert_eq!(clocks.rows().len(), 1, "the wider yes stays");
        assert!(clocks.grants.holds(&consent.caller, &need(EDITOR)));
    }
}

/// A launch's last step doesn't look at the rows again, so it asks about the
/// refusal itself. An approval for one run ends with the refusal too.
#[tokio::test]
async fn dont_allow_is_seen_at_a_launchs_last_step_and_ends_an_approval_for_one_run() {
    let refuse = |grants: &ComputerGrants, consent: &ConsentContext, app: &str| {
        grants.remember_deny(&Subject::App {
            conversation_key: consent.caller.conversation_key.clone(),
            bundle_identity: app.into(),
        });
    };
    let clocks = Clocks::new();
    clocks.approve(COMPUTER_30M).await;
    let used = clocks
        .grants
        .require(&need(EDITOR), &clocks.consent, &CancelHandle::pending())
        .await
        .unwrap();
    let rows = [used.row.unwrap()];
    let proofs = [rows[0].prove_for_launch().unwrap()];
    let last_check = crate::agent_grants::GrantUse::proven_rows_unexpired;
    assert!(last_check(&rows, &proofs));
    refuse(&clocks.grants, &clocks.consent, EDITOR);
    assert!(!last_check(&rows, &proofs));

    let session = Session::new(EDITOR);
    let (admitted, _) = session.approve().await;
    refuse(&session.grants, &session.consent, "com.example.Other");
    assert!(admitted.commit() && session.allowed());
    refuse(&session.grants, &session.consent, EDITOR);
    assert!(!admitted.commit() && !session.allowed());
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
    store.apply_app_approval(crate::agent_grants::AppApproval::SignedApps);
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
