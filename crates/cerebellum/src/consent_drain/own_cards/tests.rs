//! An answer counts although no Fonso calls, and only once.

use super::*;
use crate::agent_grants::{AgentGrants, GrantSubject};
use crate::browser_standing_grants::{ManualWallClock, WallClock};
use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{
    ApplyFailed, CardLifecycle, Ending, FileRegistryStore, RegistryStore,
};
use crate::cingulate_client::double::approvals::{Approvals, Caller};
use crate::cingulate_client::wire::{self, Record};
use crate::computer_grants::tests::{session_key, with_live};
use crate::computer_grants_wire_tests as app;
use crate::consent_drain::arrivals::Task;
use crate::consent_drain::{AppliedSettlement, ConsentEffects};
use crate::Frame;
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::time::Duration;
use tokio::sync::mpsc;

mod restart;

const MINUTE: u64 = 60_000;
/// Later than today, so that a start never takes a removal for an old one by the
/// real clock.
const WALL: u64 = 4_102_444_800_000;
const EDITOR: &str = "com.example.Editor";
const FONSO: &str = "test-project";

/// A computer whose module can be started again on the same files, beside an
/// Approvals that goes on.
pub(crate) struct Computer {
    pub(crate) approvals: Arc<Approvals>,
    files: ScratchDir,
    pub(crate) wall: Arc<ManualWallClock>,
    pub(crate) uptime: Arc<crate::agent_grants::TestWebsiteClock>,
}

impl Computer {
    pub(crate) fn new(own_cards: bool) -> Self {
        let uptime = crate::agent_grants::TestWebsiteClock::new();
        uptime.set_ms(600 * MINUTE);
        Self {
            approvals: Approvals::new(own_cards),
            files: ScratchDir::new("own-cards"),
            wall: Arc::new(ManualWallClock::at(WALL)),
            uptime,
        }
    }

    pub(crate) fn grants(&self) -> Arc<AgentGrants> {
        let storage = crate::agent_grants::FilesystemAgentGrantStorage::new(
            self.files.path().join("agent-grants.json"),
        );
        Arc::new(
            AgentGrants::open_filesystem(storage, Some("this-computer".into()))
                .with_clock(self.wall.clone())
                .with_fixture_clock(self.uptime.clone()),
        )
    }

    pub(crate) fn registry(&self) -> Arc<FileRegistryStore> {
        Arc::new(FileRegistryStore::new(self.files.path().join("cards.json")))
    }

    /// Start the module. Channel 1 is a route of the Fonso.
    pub(crate) fn start(&self) -> Planes {
        self.start_with(self.grants())
    }

    pub(crate) fn start_with(&self, grants: Arc<AgentGrants>) -> Planes {
        let mut planes = app::app_planes();
        planes.management = Arc::new(
            crate::management::ManagementPlane::new(Arc::new(app::Running))
                .with_agent_grants(grants),
        );
        planes.with_cingulate(Arc::new(self.approvals.clone()), self.registry())
    }

    pub(crate) fn pass(&self, ms: u64) {
        self.wall.advance_ms(ms);
        self.uptime.advance_ms(ms);
    }

    /// The person answers a minute from the last thing that happened.
    pub(crate) fn answer(&self, id: &str, option: &str) {
        self.pass(MINUTE);
        let now = (self.wall.now_ms(), self.uptime.now_ms());
        self.approvals.answer(id, option, now);
    }

    fn saved_grants(&self) -> String {
        std::fs::read_to_string(self.files.path().join("agent-grants.json")).unwrap_or_default()
    }
}

pub(crate) fn reader(planes: &Planes) -> Task {
    Task::spawn(keep_reading(planes.clone()))
}

/// Everything that is allowed now.
pub(crate) fn allowed(planes: &Planes) -> Vec<GrantSubject> {
    let grants = planes.management.agent_grants();
    let rows = grants.live_rows(None, grants.now_ms()).unwrap();
    rows.into_iter().map(|row| row.subject).collect()
}

pub(crate) fn editor() -> GrantSubject {
    GrantSubject::App(EDITOR.into())
}

/// Ask to use the app, and return where the reply comes.
pub(crate) async fn ask(planes: &Planes) -> mpsc::Receiver<Frame> {
    let (writer, reply) = mpsc::channel(8);
    crate::handle_frame(app::app_request(1), &writer, planes)
        .await
        .unwrap();
    reply
}

/// Ask to use the app and wait until the call stops waiting for the person. The
/// paused clock passes its two minutes at once.
pub(crate) async fn ask_and_leave(planes: &Planes) {
    let mut reply = ask(planes).await;
    let reply = tokio::time::timeout(Duration::from_secs(10 * 60), reply.recv());
    let reply = reply.await.expect("the call stops waiting").unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert!(reply.to_string().contains("consent_pending"), "{reply}");
}

pub(crate) async fn all_acknowledged(approvals: &Approvals) {
    approvals
        .until("no unread answer", |approvals| {
            approvals.unacknowledged().is_empty()
        })
        .await;
}

fn raised(id: &str, kind: CardKind, agent: &str) -> RaisedCard {
    RaisedCard {
        elicitation_id: id.into(),
        session: session_key(agent),
        kind,
        subject: format!("subject of {id}"),
        grant_ids: vec!["allow_always".into(), "allow_once".into()],
        decline_id: "deny".into(),
        next_steps: Default::default(),
        applied: false,
        lifecycle: CardLifecycle {
            agent_id: Some(agent.into()),
            raised_at_ms: Some(WALL),
            ..Default::default()
        },
    }
}

/// A flow that remembers which answers it saved.
#[derive(Default)]
struct Saves {
    saved: std::sync::Mutex<Vec<String>>,
    broken: std::sync::Mutex<BTreeSet<String>>,
}

impl Saves {
    fn saved(&self) -> Vec<String> {
        self.saved.lock().unwrap().clone()
    }
}

impl ConsentEffects for Saves {
    fn has_pending(&self, _: &RaisedCard) -> bool {
        true
    }

    fn apply(
        &self,
        card: &RaisedCard,
        _: &Record,
        ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed> {
        let id = &card.elicitation_id;
        if self.broken.lock().unwrap().contains(id) {
            return Err(ApplyFailed("the disk is full".into()));
        }
        if matches!(ending, Ending::Granted { .. }) {
            self.saved.lock().unwrap().push(id.clone());
        }
        Ok(AppliedSettlement {
            effect: crate::cingulate_client::desk::Apply::Applied,
            completion: None,
        })
    }
}

/// A module that starts with these cards of the Fonso, all still open.
fn started_with(computer: &Computer, ids: &[&str]) -> (Planes, Arc<Saves>) {
    let cards: Vec<_> = ids
        .iter()
        .map(|id| raised(id, CardKind::AppControl, FONSO))
        .collect();
    for card in &cards {
        computer
            .approvals
            .file(&card.session, &card.elicitation_id, FONSO);
    }
    computer.registry().save(&cards).unwrap();
    let planes = computer.start();
    let saves = Arc::new(Saves::default());
    planes
        .consent_drain
        .register(CardKind::AppControl, saves.clone());
    (planes, saves)
}

#[tokio::test(start_paused = true)]
async fn a_yes_counts_although_no_fonso_calls() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    let _reader = reader(&planes);
    computer.answer("el_1", "allow_always");
    planes.consent_drain.look();
    all_acknowledged(&computer.approvals).await;

    assert_eq!(allowed(&planes), [editor()]);
    let record = computer.approvals.record("el_1");
    assert_eq!(record["execution"], "approved_not_executed");
    assert_eq!(record["execution_reason"], "nobody_waits");
    // The report comes before the acknowledgement, as Approvals recorded it.
    assert_eq!(
        computer.approvals.methods(Caller::Module),
        [
            wire::CONSENT_ANSWERS,
            wire::CONSENT_REPORT_EXECUTION,
            wire::CONSENT_ACK
        ]
    );
    assert!(!computer
        .approvals
        .methods(Caller::Session)
        .contains(&wire::CONSENT_ANSWERS.to_owned()));

    // The Fonso's next call uses it without another card.
    let reply = app::wire_reply(&mut ask(&planes).await).await;
    assert_eq!(reply["outcome"], "granted", "{reply}");
    assert!(computer.approvals.open().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_from_before_the_start_counts_at_the_start() {
    let computer = Computer::new(true);
    let (planes, saves) = started_with(&computer, &["el_1"]);
    computer.answer("el_1", "allow_always");
    let _reader = reader(&planes);
    all_acknowledged(&computer.approvals).await;
    assert_eq!(saves.saved(), ["el_1"]);
}

#[tokio::test(start_paused = true)]
async fn nobody_is_asked_while_nothing_happens() {
    let without_cards = Computer::new(true);
    let planes = without_cards.start();
    let _reader = reader(&planes);
    tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    planes.consent_drain.look();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(without_cards.approvals.opened(Caller::Module), 0);

    let with_an_open_card = Computer::new(true);
    let (planes, _) = started_with(&with_an_open_card, &["el_1"]);
    let _reader = reader(&planes);
    tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    assert_eq!(with_an_open_card.approvals.opened(Caller::Module), 1);
}

#[tokio::test(start_paused = true)]
async fn a_storm_of_reasons_makes_one_look_and_one_more() {
    let computer = Computer::new(true);
    let (planes, _) = started_with(&computer, &["el_1"]);
    let _reader = reader(&planes);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = computer.approvals.opened(Caller::Module);
    for _ in 0..100 {
        planes.consent_drain.look();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(computer.approvals.opened(Caller::Module), before + 2);
}

#[tokio::test(start_paused = true)]
async fn a_waiting_call_uses_its_answer_first() {
    let computer = Computer::new(true);
    let planes = computer.start();
    computer.approvals.hold_awaits(true);
    let mut reply = ask(&planes).await;
    computer
        .approvals
        .until("a waiting call", |approvals| {
            approvals
                .methods(Caller::Session)
                .contains(&wire::CONSENT_AWAIT.to_owned())
        })
        .await;
    computer.answer("el_1", "allow_30m");
    assert_eq!(read_all(&planes).await.waiting, ["el_1"]);
    assert_eq!(allowed(&planes), []);
    assert_eq!(computer.approvals.unacknowledged(), ["el_1"]);

    let _reader = reader(&planes);
    computer.approvals.hold_awaits(false);
    let reply = app::wire_reply(&mut reply).await;
    assert_eq!(reply["outcome"], "granted", "{reply}");
    all_acknowledged(&computer.approvals).await;
    assert_eq!(allowed(&planes), [editor()]);
    let record = computer.approvals.record("el_1");
    assert_ne!(record["execution_reason"], "nobody_waits", "{record}");
}

#[tokio::test(start_paused = true)]
async fn a_call_that_comes_after_the_reader_finds_the_permission() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    computer.answer("el_1", "allow_30m");
    assert_eq!(read_all(&planes).await.applied, ["el_1"]);
    let reply = app::wire_reply(&mut ask(&planes).await).await;
    assert_eq!(reply["outcome"], "granted", "{reply}");
    let asked = computer.approvals.methods(Caller::Session);
    let cards = asked
        .iter()
        .filter(|method| *method == wire::CONSENT_REQUEST);
    assert_eq!(cards.count(), 1);
    assert_eq!(allowed(&planes), [editor()]);
}

#[tokio::test(start_paused = true)]
async fn an_approvals_that_changes_its_version_while_we_run() {
    let computer = Computer::new(false);
    let (planes, saves) = started_with(&computer, &["el_1", "el_2", "el_3"]);
    let _reader = reader(&planes);
    computer.answer("el_1", "allow_always");
    planes.consent_drain.look();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(computer.approvals.opened(Caller::Module), 0);
    assert!(saves.saved().is_empty());
    // As today: the session's next call reads for itself.
    app::drain_call(&planes, 1, 1).await;
    assert_eq!(saves.saved(), ["el_1"]);

    computer.answer("el_2", "allow_always");
    computer.approvals.offer_own_cards(true);
    let session_calls = computer.approvals.methods(Caller::Session).len();
    app::drain_call(&planes, 1, 1).await;
    assert_eq!(saves.saved(), ["el_1", "el_2"]);
    let answers = [wire::CONSENT_ANSWERS.to_owned(), wire::CONSENT_ACK.into()];
    let later = computer.approvals.methods(Caller::Session)[session_calls..].to_vec();
    assert!(!later.iter().any(|method| answers.contains(method)));
    all_acknowledged(&computer.approvals).await;

    // It goes back a version.
    computer.answer("el_3", "allow_always");
    computer.approvals.offer_own_cards(false);
    app::drain_call(&planes, 1, 1).await;
    assert_eq!(saves.saved(), ["el_1", "el_2", "el_3"]);
    let methods = computer.approvals.methods(Caller::Session);
    assert_eq!(methods[methods.len() - 2..], answers);
}

#[tokio::test(start_paused = true)]
async fn an_answer_that_cant_be_saved_doesnt_stop_the_later_ones() {
    let computer = Computer::new(true);
    let (planes, saves) = started_with(&computer, &["el_1", "el_2"]);
    saves.broken.lock().unwrap().insert("el_1".into());
    computer.answer("el_1", "allow_always");
    computer.answer("el_2", "allow_always");
    read_all(&planes).await;
    assert_eq!(saves.saved(), ["el_2"]);
    assert_eq!(computer.approvals.unacknowledged(), ["el_1", "el_2"]);

    saves.broken.lock().unwrap().clear();
    read_all(&planes).await;
    assert_eq!(saves.saved(), ["el_2", "el_1"]);
    assert!(computer.approvals.unacknowledged().is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_waits_while_approvals_is_away() {
    let computer = Computer::new(true);
    let (planes, saves) = started_with(&computer, &["el_1"]);
    let _reader = reader(&planes);
    computer.answer("el_1", "allow_always");
    computer.approvals.set_away(true);
    planes.consent_drain.look();
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert!(saves.saved().is_empty());
    computer.approvals.set_away(false);
    planes.consent_drain.look();
    all_acknowledged(&computer.approvals).await;
    assert_eq!(saves.saved(), ["el_1"]);
}

#[tokio::test(start_paused = true)]
async fn a_card_that_was_taken_back_allows_nothing_after_a_restart_either() {
    for answered in [true, false] {
        let computer = Computer::new(true);
        let planes = computer.start();
        ask_and_leave(&planes).await;
        computer.approvals.lose_next(wire::CONSENT_WITHDRAW);
        with_live(async {
            let facts = planes.routes.get(1, 1).unwrap();
            let live = crate::consent_drain::live_call_on(&facts, &planes, (1, 1)).unwrap();
            let mut session = planes.consent.session(&live).await.unwrap();
            session.withdraw("el_1").await.unwrap_err();
        })
        .await;
        if answered {
            computer.answer("el_1", "allow_always");
        }
        drop(planes);
        let planes = computer.start();
        read_all(&planes).await;
        assert_eq!(allowed(&planes), []);
        assert!(computer.approvals.unacknowledged().is_empty());
        assert!(computer.approvals.open().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn person_stop_retries_a_lost_reply_after_restart_without_allowing_a_late_yes() {
    for answered in [true, false] {
        let computer = Computer::new(true);
        let planes = computer.start();
        ask_and_leave(&planes).await;
        computer.approvals.lose_next(wire::CONSENT_WITHDRAW);
        with_live(async {
            let facts = planes.routes.get(1, 1).unwrap();
            let live = crate::consent_drain::live_call_on(&facts, &planes, (1, 1)).unwrap();
            let lock = planes.consent.settlement_lock(live.session());
            let _pass = lock.lock().await;
            assert!(planes
                .consent
                .mark_person_stop(live.session(), Some("el_1"), None, || {}));
            let mut session = planes.consent.session(&live).await.unwrap();
            session.send_person_stop("el_1").await.unwrap_err();
        })
        .await;
        if answered {
            computer.answer("el_1", "allow_always");
        }
        drop(planes);

        let planes = computer.start();
        read_all(&planes).await;
        assert_eq!(allowed(&planes), []);
        assert!(computer.approvals.unacknowledged().is_empty());
        assert!(computer.approvals.open().is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn a_yes_for_a_deleted_fonso_allows_nothing() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    computer.answer("el_1", "allow_always");
    let ended = crate::deleted_fonso::EndedAgents::default();
    ended.insert(FONSO);
    drop(planes);
    let grants = Arc::into_inner(computer.grants()).unwrap();
    let planes = computer.start_with(Arc::new(grants.with_ended_agents(ended)));
    read_all(&planes).await;
    assert!(!computer.saved_grants().contains(EDITOR));
    assert!(computer.approvals.unacknowledged().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_record_about_another_fonso_allows_nothing() {
    let computer = Computer::new(true);
    let (planes, saves) = started_with(&computer, &["el_1"]);
    computer.answer("el_1", "allow_always");
    computer.approvals.edit("el_1", |record| {
        record["subject"]["agent_id"] = json!("another-fonso");
    });
    read_all(&planes).await;
    assert!(saves.saved().is_empty());
    assert!(computer.approvals.unacknowledged().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_yes_waits_until_the_removals_are_read_and_a_no_doesnt() {
    let computer = Computer::new(true);
    let (planes, saves) = started_with(&computer, &["el_1", "el_2"]);
    let removals = &planes.management.agent_grants().revoke_drain;
    removals.begin();
    computer.answer("el_1", "allow_always");
    computer.answer("el_2", "deny");
    let report = tokio::time::timeout(Duration::from_secs(1), read_all(&planes))
        .await
        .expect("a background pass does not wait for removals");
    assert_eq!(report.failed, ["el_1"]);
    assert!(report.acked.is_none());
    let _reader = reader(&planes);
    planes.consent_drain.look();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(saves.saved().is_empty());
    assert!(planes.consent.raised("el_2").unwrap().applied);
    assert_eq!(computer.approvals.unacknowledged(), ["el_1", "el_2"]);
    let looks = computer.approvals.opened(Caller::Module);

    tokio::time::sleep(Duration::from_secs(24 * 60 * 60)).await;
    assert_eq!(computer.approvals.opened(Caller::Module), looks);
    crate::grant_revokes::tests::read_empty_queue(planes.management.agent_grants()).await;
    all_acknowledged(&computer.approvals).await;
    assert_eq!(saves.saved(), ["el_1"]);
}

/// The person allowed the app, and removed that while the module was stopped. The
/// module reads the older yes first and hears of the removal only later.
#[tokio::test(start_paused = true)]
async fn a_removal_that_comes_after_an_older_yes_was_read_wins() {
    let computer = Computer::new(true);
    let planes = computer.start();
    ask_and_leave(&planes).await;
    let before_the_answer = computer.registry().load().unwrap();
    computer.answer("el_1", "allow_always");
    read_all(&planes).await;
    assert_eq!(allowed(&planes), [editor()]);
    drop(planes);
    computer.approvals.forget_acknowledgements();
    computer.registry().save(&before_the_answer).unwrap();

    let planes = computer.start();
    let grants = planes.management.agent_grants();
    grants.revoke_drain.begin();
    let _reader = reader(&planes);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(computer.approvals.opened(Caller::Module), 2);
    assert_eq!(computer.approvals.unacknowledged(), ["el_1"]);
    // A call that joins the card finds the yes, but can't use it either.
    ask_and_leave(&planes).await;

    computer.pass(MINUTE);
    grants.revoke_matching(grants.now_ms(), |_| true).unwrap();
    crate::grant_revokes::tests::read_empty_queue(grants).await;
    all_acknowledged(&computer.approvals).await;
    assert_eq!(allowed(&planes), []);
    assert!(!computer.saved_grants().contains(EDITOR));
}

/// Removals come in just after the reader has admitted the first yes, and before the
/// permission is written.
pub(crate) struct NotYet {
    gate: Arc<dyn Gate>,
    grants: Arc<AgentGrants>,
    came: std::sync::atomic::AtomicBool,
}

impl NotYet {
    pub(crate) fn guard(planes: &Planes) {
        let gate = planes.consent_drain.installed_gate_for_test();
        planes.consent_drain.install_gate(Arc::new(Self {
            gate,
            grants: Arc::clone(planes.management.agent_grants()),
            came: Default::default(),
        }));
    }
}

impl Gate for NotYet {
    fn admit(&self, card: &RaisedCard, allows: bool) -> Admitted {
        let admitted = self.gate.admit(card, allows);
        if allows && !self.came.swap(true, std::sync::atomic::Ordering::SeqCst) {
            assert!(matches!(admitted, Admitted::Now(_)));
            self.grants.revoke_drain.begin();
        }
        admitted
    }

    fn removals(&self) -> BoxFuture<'_, ()> {
        self.gate.removals()
    }
}

/// The answer is still in the feed after it was saved, because the module stopped
/// before it could acknowledge it. Meanwhile the person removed the permission.
#[tokio::test(start_paused = true)]
async fn a_removed_permission_doesnt_come_back_with_the_same_answer() {
    for removed_before_the_restart in [true, false] {
        let computer = Computer::new(true);
        let planes = computer.start();
        ask_and_leave(&planes).await;
        let before_the_answer = computer.registry().load().unwrap();
        computer.answer("el_1", "allow_always");
        read_all(&planes).await;
        assert_eq!(allowed(&planes), [editor()]);
        computer.pass(MINUTE);
        let remove = |planes: &Planes| {
            let grants = planes.management.agent_grants();
            grants.revoke_matching(grants.now_ms(), |_| true).unwrap();
        };
        if removed_before_the_restart {
            remove(&planes);
        }
        drop(planes);
        computer.approvals.forget_acknowledgements();
        // The list of cards wasn't saved after the answer either.
        computer.registry().save(&before_the_answer).unwrap();
        let planes = computer.start();
        if !removed_before_the_restart {
            // A removal from the queue comes first.
            remove(&planes);
        }
        read_all(&planes).await;
        assert_eq!(allowed(&planes), []);
        assert!(computer.approvals.unacknowledged().is_empty());
    }
}

#[test]
fn the_recorded_answer_reads_the_same_on_our_own_route() {
    let page: Value =
        crate::cingulate_client::own_cards_vectors::module_reply("late-yes", wire::CONSENT_ANSWERS);
    let record = Record::parse(page["records"][0].clone()).unwrap();
    let mut card = raised("el_1", CardKind::AppControl, "agent-alf");
    assert!(crate::cingulate_client::desk::same_agent(&record, &card));
    card.lifecycle.agent_id = Some("agent-bea".into());
    assert!(!crate::cingulate_client::desk::same_agent(&record, &card));
}

/// A program is suspended on the card. Whoever started it hears at once that the
/// call has its answer, without asking for it.
#[tokio::test(start_paused = true)]
async fn a_program_hears_at_once_that_its_call_has_an_answer() {
    use crate::event_publish::tests::Fake;
    let computer = Computer::new(true);
    let (planes, saves) = started_with(&computer, &["el_1"]);
    let bus = Arc::new(Fake::default());
    planes.calls.events.connect(Arc::new(bus.clone()));
    let (owner, call) = ("reserved:broca", "call:program");
    let scope = crate::journal::call_records::ScopeIdentity {
        owner: owner.into(),
        reference: "scope".into(),
        scope_epoch: 1,
    };
    planes
        .calls
        .begin_scoped(owner, call, "conversation", Some(scope), WALL);
    planes
        .calls
        .hold_consent(owner, call, "el_1", WALL)
        .unwrap();
    let _reader = reader(&planes);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(bus.writes.lock().unwrap().is_empty());

    computer.answer("el_1", "allow_always");
    planes.consent_drain.look();
    tokio::time::timeout(Duration::from_secs(5), bus.wrote.notified())
        .await
        .expect("a notice for the program");
    assert_eq!(saves.saved(), ["el_1"]);
    let writes = bus.writes.lock().unwrap().clone();
    assert_eq!(writes.len(), 1);
    assert_eq!(
        writes[0].kind.subject("box_example").unwrap(),
        "ck.box_example.event.cerebellum.late_result_ready.v1.broca"
    );
    // The program goes on with its call, so its use isn't written off.
    assert!(computer.approvals.record("el_1")["execution"].is_null());
}
