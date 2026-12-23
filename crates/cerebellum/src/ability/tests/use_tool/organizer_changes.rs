//! Changes to Calendar, Reminders and Contacts, from the wire call to the
//! decision whether they need a card. The helper process that opens the stores is
//! a fake.

use std::{collections::HashMap, io, path::Path, sync::atomic::AtomicBool};

use cerebellum_ability::changes::{
    approval::{Decision, RuleKey, SaveExpectation},
    target::{Caller, Sharing},
    Operation,
};
use cerebellum_ability::helper_server::pim_changes::ExpectedResult;
use cortexkit_test_support::ScratchDir;
use tokio::{io::DuplexStream, sync::oneshot};

use super::*;
use crate::{
    ability::helper::Helpers,
    ability_changes::{
        image::{Labels, Rule, StoredAbility},
        store::Store,
    },
    ability_helper::{
        change_turn::ApplyOutcome, read_frame, write_frame, Channel, ErrorCode, HelperFuture,
        Launcher, PermissionStatus, Process, Reply as HelperReply, TokenStatus, REPLY_MAX,
        REQUEST_MAX,
    },
    ability_use::{
        host_command::Outcome,
        organizer::{
            reads::Reads,
            replies::{applied, StandingApproval::AsAnswered},
            Admitted,
        },
    },
    journal::call_records::{CallRecords, CallState, InMemoryCallRecordStorage, Lookup},
};

mod cards;

const REMINDERS: &str = "@cortexkit/ability-reminders";
const CONTACTS: &str = "@cortexkit/ability-contacts";
const COMPUTER: &str = "test-computer";
const COMPLETE: &str = "reminders.complete";
const REOPEN: &str = "reminders.reopen";

#[derive(Default)]
struct Helper {
    /// The next replies to `call` and `inspect`.
    read: Mutex<Value>,
    inspect: Mutex<Value>,
    /// Runs while an `inspect` is waiting for its reply.
    during_inspect: Mutex<Option<Box<dyn Fn() + Send>>>,
    on_apply: Mutex<OnApply>,
    /// Stops the helper when the next `apply` has arrived.
    hold_apply: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    /// What the pick lists show for each store, by its scope key.
    places: Mutex<HashMap<String, Value>>,
    /// The requests of all helper processes.
    frames: Mutex<Vec<Value>>,
    starts: AtomicUsize,
    /// No helper process runs any more, and none starts.
    gone: AtomicBool,
}

/// What the helper does with an `apply`.
#[derive(Clone)]
enum OnApply {
    Reply(Value),
    /// The dispatcher's own error, as when its worker is still saving.
    Error,
    Malformed,
    Exits,
}

impl Default for OnApply {
    fn default() -> Self {
        Self::Reply(json!({"status": "done", "id": "task", "revision": "2"}))
    }
}

struct HelperLauncher(Arc<Helper>);

impl Launcher for HelperLauncher {
    fn start<'a>(
        &'a self,
        _: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async {
            if self.0.gone.load(Ordering::SeqCst) {
                return Err(io::ErrorKind::NotFound.into());
            }
            self.0.starts.fetch_add(1, Ordering::SeqCst);
            let (host, helper) = tokio::io::duplex(4096);
            tokio::spawn(serve(helper, self.0.clone()));
            Ok(Box::new(HelperProcess::new(host, self.0.clone())) as Box<dyn Process>)
        })
    }
}

struct HelperProcess(Option<DuplexStream>, Arc<Helper>);

impl HelperProcess {
    fn new(host: DuplexStream, helper: Arc<Helper>) -> Self {
        Self(Some(host), helper)
    }
}

impl Process for HelperProcess {
    fn channel(&mut self) -> &mut dyn Channel {
        self.0.as_mut().unwrap()
    }
    fn has_exited(&mut self) -> io::Result<bool> {
        Ok(self.1.gone.load(Ordering::SeqCst))
    }
    fn kill(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn close_channel(&mut self) {
        self.0 = None;
    }
    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

async fn serve(mut channel: DuplexStream, helper: Arc<Helper>) {
    let hello = HelperReply::Hello {
        build_commit: "build".into(),
    };
    write_frame(&mut channel, &hello, REPLY_MAX).await.unwrap();
    while let Ok(request) = read_frame::<Value>(&mut channel, REQUEST_MAX).await {
        let reply = match request["method"].as_str().unwrap() {
            "status" => {
                let tokens: Vec<Token> = serde_json::from_value(request["tokens"].clone()).unwrap();
                let status = PermissionStatus::Granted;
                let tokens = tokens.into_iter();
                HelperReply::Status {
                    tokens: tokens.map(|token| TokenStatus { token, status }).collect(),
                }
            }
            "call" => HelperReply::Result {
                value: helper.read.lock().unwrap().clone(),
            },
            "inspect" => {
                if let Some(run) = &*helper.during_inspect.lock().unwrap() {
                    run();
                }
                HelperReply::Result {
                    value: helper.inspect.lock().unwrap().clone(),
                }
            }
            "choices" => {
                let places = helper.places.lock().unwrap();
                HelperReply::Result {
                    value: json!({"choices": places[request["key"].as_str().unwrap()]}),
                }
            }
            "apply" => {
                let held = helper.hold_apply.lock().unwrap().take();
                if let Some((arrived, release)) = held {
                    let _ = arrived.send(());
                    let _ = release.await;
                }
                let on_apply = helper.on_apply.lock().unwrap().clone();
                match on_apply {
                    OnApply::Reply(value) => HelperReply::Result { value },
                    OnApply::Error => HelperReply::Error {
                        code: ErrorCode::AbilitySourceTimeout,
                    },
                    OnApply::Malformed => HelperReply::Prompting,
                    OnApply::Exits => {
                        helper.frames.lock().unwrap().push(request);
                        return;
                    }
                }
            }
            method => panic!("unexpected {method}"),
        };
        helper.frames.lock().unwrap().push(request);
        write_frame(&mut channel, &reply, REPLY_MAX).await.unwrap();
    }
}

struct Rig {
    f: Fixture,
    home: ScratchDir,
    helper: Arc<Helper>,
}

impl std::ops::Deref for Rig {
    type Target = Fixture;
    fn deref(&self) -> &Fixture {
        &self.f
    }
}

/// A Mac where this Fonso may read the lists "home" and "work", two groups and
/// the calendar "first", and may change them.
fn rig() -> Rig {
    let rig = Rig::with_changes_off();
    rig.turn_on();
    rig
}

impl Rig {
    fn with_changes_off() -> Self {
        let helper = Arc::new(Helper {
            inspect: Mutex::new(refused("item_not_found")),
            ..Default::default()
        });
        let launcher = Arc::new(HelperLauncher(helper.clone()));
        Self::with_helper(launcher, helper, &["family", "team"])
    }

    /// `helper` writes down what `launcher` and its processes do.
    fn with_helper(launcher: Arc<dyn Launcher>, helper: Arc<Helper>, groups: &[&str]) -> Self {
        let home = ScratchDir::new("organizer-changes-call");
        let f = Fixture::with_source(Platform::MacOs, FakeStore::default());
        let mut rig = Self { f, home, helper };
        rig.management().abilities.helpers =
            Some(Helpers::new("build".into(), launcher).past_startup());
        rig.management().ability_access_fixture.serve_changes = true;
        // A store that knows about changes takes grants only from a save.
        rig.management().ability_grants = Some(Arc::new(rig.grants_on_disk()));
        rig.seed_picks(AGENT, Token::Reminders, &["home", "work"]);
        rig.seed_picks(AGENT, Token::Contacts, groups);
        rig.seed_picks(AGENT, Token::Calendar, &["first"]);
        rig.attach_stores();
        rig.head();
        rig
    }

    fn management(&mut self) -> &mut crate::management::ManagementPlane {
        Arc::get_mut(&mut self.f.planes.management).unwrap()
    }

    fn grants_on_disk(&self) -> AbilityGrants {
        AbilityGrants::at_data_home(&self.home, Some(COMPUTER.into()))
    }

    fn attach_stores(&mut self) {
        let changes = Some(Arc::new(Store::open(&self.home)));
        let grants = self
            .grants_on_disk()
            .with_organizer_changes(changes.clone());
        self.management().ability_grants = Some(Arc::new(grants));
        self.management().ability_changes = changes;
    }

    /// Read the call records as after a restart. Kept replies are gone.
    fn restart_records(&mut self, storage: &InMemoryCallRecordStorage) {
        self.f.planes.calls = Arc::new(CallRecords::open(
            Box::new(storage.clone()),
            crate::wall_clock_ms(),
        ));
    }

    fn changes(&self) -> &Arc<Store> {
        self.planes.management.ability_changes.as_ref().unwrap()
    }

    fn grant(&self, ability: &str) -> GrantRow {
        self.store().snapshot(AGENT, ability).unwrap().row.unwrap()
    }

    fn turn_on(&self) {
        let grants = [REMINDERS, CONTACTS, CALENDAR].map(|ability| self.grant(ability));
        turn_on(self.changes(), &grants);
    }

    fn turn_off(&self) {
        turn_off(self.changes());
    }

    /// Give this reply to a read, as the helper returns it.
    async fn read(&self, ability: &str, op: &str, reply: Value) {
        self.read_on(CHANNEL, ability, op, reply).await;
    }

    async fn read_on(&self, channel: u16, ability: &str, op: &str, reply: Value) {
        if !cfg!(organizer_changes_reviewed) {
            // This build's readers know no revisions, so a helper reply that
            // has one never gets to the step that notes what was read.
            if let Some(reads) = self.begin_read(ability) {
                reads.record_reply(&reply);
            }
            return;
        }
        *self.helper.read.lock().unwrap() = reply.clone();
        let input = if op.ends_with(".get") {
            json!({"id": reply["item"]["id"]})
        } else {
            json!({})
        };
        let (_, answer) = self.call(channel, ability, op, input, None).await;
        assert_eq!(answer["result"], reply, "{answer}");
    }

    fn begin_read(&self, ability: &str) -> Option<Reads> {
        let terminal = Arc::new(TerminalArbiter::new(request(json!({}))));
        Reads::begin(&self.planes.management, &terminal, &self.grant(ability))
    }

    async fn list(&self, items: &[Value]) {
        self.read(REMINDERS, "reminders.list", json!({"items": items}))
            .await;
    }

    /// Change something with a call key of its own.
    async fn change(&self, ability: &str, action: &str, input: Value) -> Value {
        self.change_on(CHANNEL, ability, action, input).await
    }

    async fn change_on(&self, channel: u16, ability: &str, action: &str, input: Value) -> Value {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let key = format!("change-{}", NEXT.fetch_add(1, Ordering::SeqCst));
        let (ty, reply) = self.call(channel, ability, action, input, Some(&key)).await;
        assert_eq!(ty, FrameType::Response, "{reply}");
        reply
    }

    async fn complete(&self, revision: &str) -> Value {
        self.change(REMINDERS, COMPLETE, task("home", revision))
            .await
    }

    async fn assert_refused(&self, revision: &str, code: &str) {
        let reply = self.complete(revision).await;
        assert_eq!(reply["outcome"], code, "{reply}");
    }

    fn inspections(&self) -> usize {
        let frames = self.helper.frames.lock().unwrap();
        frames.iter().filter(|f| f["method"] == "inspect").count()
    }

    fn assert_nothing_opened(&self) {
        assert_eq!(self.helper.frames.lock().unwrap().len(), 0);
        assert_eq!(self.service.opens(), 0);
        assert!(self.source.steps.lock().unwrap().is_empty());
    }

    fn inspect_replies(&self, reply: Value) {
        *self.helper.inspect.lock().unwrap() = reply;
    }

    /// Take admitted changes instead of refusing them.
    fn finish_with(&mut self, finish: impl Fn(Admitted) -> Outcome + Send + Sync + 'static) {
        self.management().ability_access_fixture.finish_change = Some(Arc::new(move |admitted| {
            let outcome = finish(admitted);
            Box::pin(async { outcome })
        }));
    }

    fn save_complete_rule(&self) -> Rule {
        self.save_rule(REMINDERS, Operation::RemindersComplete, "home")
    }

    /// Always allow this operation in the place, whose sharing isn't known.
    fn save_rule(&self, ability: &str, operation: Operation, place: &str) -> Rule {
        let grant = self.grant(ability);
        let mut changes = self.changes().load(|| true).unwrap();
        let key = RuleKey::new(
            Caller {
                computer: COMPUTER.into(),
                fonso: AGENT.into(),
            },
            operation.ability(),
            operation,
            place.into(),
            changes.live_opt_in(&grant).unwrap().unwrap(),
            [(place.into(), Sharing::Unknown)].into(),
        );
        let labels = Labels {
            place: "A list".into(),
            account: "An account".into(),
        };
        let absent = SaveExpectation::Absent;
        let saved = changes.save_rule(&grant, COMPUTER, &key, absent, labels, 10);
        saved.ok().unwrap()
    }
}

fn turn_on(changes: &Store, grants: &[GrantRow]) {
    let mut changes = changes.load(|| true).unwrap();
    let grants: Vec<_> = grants.iter().collect();
    changes.enable_grants(&grants, 1).unwrap();
}

fn turn_off(changes: &Store) {
    use StoredAbility::{Calendar, Contacts, Reminders};
    let pairs = [Reminders, Contacts, Calendar].map(|ability| (AGENT, ability));
    let mut changes = changes.load(|| true).unwrap();
    changes.replace_grants(&pairs, || {}, || {}).unwrap();
}

/// The input that names the one reminder.
fn task(list: &str, revision: &str) -> Value {
    json!({"list": list, "id": "task", "revision": revision})
}

/// The same reminder as a read returns it.
fn reminder(revision: &str, truncated: &[&str]) -> Value {
    json!({"id": "task", "list": "home", "title": "private-title", "notes": null, "due_ms": null,
        "completed": false, "completed_ms": null, "truncated": truncated, "revision": revision})
}

fn refused(code: &str) -> Value {
    json!({"status": "refused", "code": code})
}

fn inspected(subject: Value) -> Value {
    json!({"status": "inspected", "inspection": {
        "store": {"readable": [{"id": "home", "resolution": {"unique": {
            "source": "account", "kind": "list", "access": "write", "sharing": "unknown"
        }}}]},
        "place": {"name": "private-list", "account": "private-account", "name_unique": "yes"},
        "subject": subject,
    }})
}

fn inspected_task(revision: &str) -> Value {
    inspected(json!({"kind": "existing", "fresh": {
        "place": "home", "item": "task", "revision": revision, "complete": "yes",
        "details": {"reminders": {"recurring": "no", "due": "none"}}
    }, "before": {"store": "reminder", "values": {
        "title": "private-title", "notes": "", "due": {"kind": "none"},
        "alerts": [], "done": false, "completion": {"kind": "none"}
    }}}))
}

#[tokio::test]
async fn a_flow_run_is_refused_as_unattended_before_anything_is_read() {
    let rig = rig();
    rig.list(&[reminder("1", &[])]).await;
    rig.helper.frames.lock().unwrap().clear();
    let flow = CHANNEL + 1;
    let scope = "organizer-flow";
    rig.bind(flow, scope, true, Some(AGENT), true, ABILITY_USE_CAPABILITY);
    for key in [None, Some("flow-change")] {
        let (_, reply) = rig
            .call(flow, REMINDERS, COMPLETE, task("home", "1"), key)
            .await;
        assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
        assert_eq!(reply["detail"]["reason"], "unattended_flow");
    }
    rig.assert_nothing_opened();
}

#[tokio::test]
async fn a_change_without_a_call_key_or_permission_never_reaches_the_helper_or_a_card() {
    let mut rig = Rig::with_changes_off();
    let keyless = || rig.call(CHANNEL, REMINDERS, COMPLETE, task("home", "1"), None);
    assert_eq!(keyless().await.1["outcome"], "call_key_required");
    // An invalid input is reported whether or not changes are on.
    let invalid = rig
        .change(REMINDERS, COMPLETE, json!({"list": "home"}))
        .await;
    assert_eq!(invalid["outcome"], "ability_input_invalid", "{invalid}");
    rig.assert_refused("1", "writes_not_allowed").await;
    rig.store().revoke(AGENT, REMINDERS).unwrap().unwrap();
    rig.assert_refused("1", "writes_not_allowed").await;

    rig.turn_on_contacts_only();
    let create = json!({"group": "family", "fields": {"given_name": "private-name"}});
    let path = cerebellum_core::format_floor::module_directory(&rig.home)
        .join(cerebellum_core::format_floor::ABILITY_CHANGES_TREE)
        .join("ability-changes.json");
    std::fs::write(&path, b"unreadable").unwrap();
    let reply = rig
        .change(CONTACTS, "contacts.create", create.clone())
        .await;
    assert_eq!(reply["outcome"], "changes_unavailable", "{reply}");
    assert_eq!(keyless().await.1["outcome"], "call_key_required");

    // Without a machine identity a grant isn't durable, so it can't carry
    // changes.
    let changes = rig.management().ability_changes.clone();
    let grants = AbilityGrants::in_memory().with_organizer_changes(changes);
    rig.management().ability_grants = Some(Arc::new(grants));
    rig.seed_picks(AGENT, Token::Contacts, &["family"]);
    let reply = rig.change(CONTACTS, "contacts.create", create).await;
    assert_eq!(reply["outcome"], "changes_unavailable", "{reply}");
    rig.assert_nothing_opened();
    let export = rig.planes.browser.journal_export_for_test().await;
    assert!(!export.contains("private-"), "{export}");
}

impl Rig {
    fn turn_on_contacts_only(&self) {
        turn_on(self.changes(), &[self.grant(CONTACTS)]);
    }
}

#[tokio::test]
async fn an_existing_item_needs_a_picked_place_and_an_uncut_read_of_its_revision() {
    let rig = rig();
    // Nothing was read yet, so a guessed id says nothing about the item.
    let reply = rig.complete("1").await;
    assert_eq!(reply["outcome"], "read_required", "{reply}");
    assert!(reply["message"].as_str().unwrap().contains("Read it first"));

    rig.list(&[reminder("1", &["notes"])]).await;
    let reply = rig.complete("1").await;
    assert_eq!(reply["outcome"], "read_incomplete", "{reply}");
    let message = reply["message"].as_str().unwrap();
    assert!(message.contains("`get`") && message.contains("in the app"));
    rig.assert_refused("2", "read_required").await;
    let reply = rig.change(REMINDERS, COMPLETE, task("work", "1")).await;
    assert_eq!(reply["outcome"], "read_required", "{reply}");
    let reply = rig.change(REMINDERS, COMPLETE, task("secret", "1")).await;
    assert_eq!(reply["outcome"], "place_unavailable", "{reply}");
    assert_eq!(rig.inspections(), 0);

    let whole = json!({"item": reminder("1", &[])});
    rig.read(REMINDERS, "reminders.get", whole).await;
    // It has since moved to a list that wasn't picked, or was deleted.
    let reply = rig.complete("1").await;
    assert_eq!(reply["outcome"], "item_not_found", "{reply}");
    assert_eq!(rig.inspections(), 1);
    let frames = rig.helper.frames.lock().unwrap();
    let inspect = frames.iter().find(|f| f["method"] == "inspect").unwrap();
    assert_eq!(inspect["args"], task("home", "1"));
    assert_eq!(inspect["scope"], json!({"list": ["home", "work"]}));
}

#[tokio::test]
async fn an_item_without_a_revision_is_not_recorded_and_a_contact_is_once_per_group() {
    let rig = rig();
    let mut unverifiable = reminder("1", &[]);
    unverifiable.as_object_mut().unwrap().remove("revision");
    rig.list(&[unverifiable]).await;
    rig.assert_refused("1", "read_required").await;

    let contact = json!({"id": "person", "groups": ["family", "team"], "given_name": "Ada",
        "family_name": null, "organization": null, "emails": [], "phones": [],
        "truncated": [], "revision": "1"});
    rig.read(CONTACTS, "contacts.list", json!({"items": [contact]}))
        .await;
    for group in ["family", "team"] {
        let input = json!({"group": group, "id": "person", "revision": "1"});
        let reply = rig.change(CONTACTS, "contacts.delete", input).await;
        assert_eq!(reply["outcome"], "item_not_found", "{group}: {reply}");
    }
    assert_eq!(rig.inspections(), 2);
}

#[tokio::test]
async fn a_read_counts_for_the_fonso_in_every_conversation_and_for_no_other() {
    let rig = rig();
    let (worker, stranger) = (CHANNEL + 1, CHANNEL + 2);
    let bind = |channel, scope, agent| {
        let capability = ABILITY_USE_CAPABILITY;
        rig.bind(channel, scope, false, Some(agent), true, capability);
    };
    bind(worker, "a-worker", AGENT);
    bind(stranger, "another-head", "another-fonso");
    let page = json!({"items": [reminder("1", &[])]});
    rig.read_on(worker, REMINDERS, "reminders.list", page).await;
    rig.assert_refused("1", "item_not_found").await;
    let reply = rig
        .change_on(stranger, REMINDERS, COMPLETE, task("home", "1"))
        .await;
    assert_eq!(reply["outcome"], "writes_not_allowed", "{reply}");
}

#[tokio::test]
async fn only_a_reply_that_began_and_arrived_under_the_same_opt_in_is_recorded() {
    let rig = Rig::with_changes_off();
    let page = json!({"items": [reminder("1", &[])]});
    // Changes were off during the whole read.
    rig.list(&[reminder("1", &[])]).await;
    assert!(rig.begin_read(REMINDERS).is_none());
    rig.turn_on();
    rig.assert_refused("1", "read_required").await;

    // They are turned off and on again while a read runs.
    let reads = rig.begin_read(REMINDERS).unwrap();
    rig.turn_off();
    rig.turn_on();
    reads.record_reply(&page);
    rig.assert_refused("1", "read_required").await;

    // What was read before is forgotten too.
    rig.list(&[reminder("1", &[])]).await;
    rig.assert_refused("1", "item_not_found").await;
    rig.turn_off();
    rig.turn_on();
    rig.assert_refused("1", "read_required").await;
}

#[tokio::test]
async fn the_revision_of_a_finished_change_counts_as_read_but_a_resent_reply_does_not() {
    let mut rig = rig();
    let saved = Arc::new(Mutex::new("2"));
    let next = saved.clone();
    rig.finish_with(move |admitted| {
        assert!(matches!(admitted.decision, Decision::AskOnce { .. }));
        let done = ApplyOutcome::Done {
            id: "task".into(),
            revision: Some((*next.lock().unwrap()).into()),
            added_alerts: false,
        };
        admitted.admission.reads.record_saved("home", &done);
        applied(Operation::RemindersComplete, done, AsAnswered)
    });
    rig.list(&[reminder("1", &[])]).await;
    rig.inspect_replies(inspected_task("1"));
    let first = |key| rig.call(CHANNEL, REMINDERS, COMPLETE, task("home", "1"), Some(key));
    let (_, done) = first("done").await;
    assert_eq!(
        done["result"],
        json!({"status": "done", "id": "task", "revision": "2"})
    );
    assert_eq!(done["ability"], REMINDERS);
    assert_eq!(done["action"], COMPLETE);

    rig.inspect_replies(inspected_task("2"));
    *saved.lock().unwrap() = "3";
    let reopened = rig.change(REMINDERS, REOPEN, task("home", "2")).await;
    assert_eq!(reopened["result"]["revision"], "3", "{reopened}");
    assert_eq!(rig.inspections(), 2);

    // Forget what was read, but keep the opt-in the reply is bound to.
    let grant = rig.grant(REMINDERS);
    let changes = rig.changes().load(|| true).unwrap();
    changes.forget_reads_for_test(&grant);
    drop(changes);
    assert_eq!(first("done").await.1, done);
    assert_eq!(rig.inspections(), 2);
    for revision in ["1", "2", "3"] {
        rig.assert_refused(revision, "read_required").await;
    }
}

#[tokio::test]
async fn a_create_needs_no_read_and_stays_bound_to_the_opt_in_it_started_under() {
    let mut rig = rig();
    let admitted = Arc::new(AtomicUsize::new(0));
    let count = admitted.clone();
    rig.finish_with(move |admitted| {
        assert!(admitted.read.is_none());
        count.fetch_add(1, Ordering::SeqCst);
        Outcome::Created
    });
    rig.inspect_replies(inspected(
        json!({"kind": "create", "destination": "reminders"}),
    ));
    let create = || {
        let input = json!({"list": "home", "fields": {"title": "private-new"}});
        rig.change(REMINDERS, "reminders.create", input)
    };
    assert_eq!(create().await["result"]["status"], "created");
    assert_eq!(admitted.load(Ordering::SeqCst), 1);

    let grants = [REMINDERS, CONTACTS].map(|ability| rig.grant(ability));
    let changes = rig.changes().clone();
    *rig.helper.during_inspect.lock().unwrap() = Some(Box::new(move || {
        turn_off(&changes);
        turn_on(&changes, &grants);
    }));
    assert_eq!(create().await["outcome"], "withdrawn");
    assert_eq!(admitted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_matching_standing_rule_allows_the_change_until_it_is_removed() {
    let mut rig = rig();
    let rule = rig.save_complete_rule();
    let changes = rig.changes().clone();
    let grant = rig.grant(REMINDERS);
    let id = rule.id.clone();
    rig.finish_with(move |admitted| {
        let changes = changes.clone();
        let Decision::AllowedByStandingRule { .. } = admitted.decision else {
            return Outcome::Refused("asks");
        };
        let mut changes = changes.load(|| true).unwrap();
        let attempt = &admitted.admission.attempt;
        changes.recheck_attempt(attempt, Some(&grant)).unwrap();
        assert!(changes.remove_rule(&id, |_| {}).unwrap());
        assert!(changes.recheck_attempt(attempt, Some(&grant)).is_err());
        Outcome::Created
    });
    rig.list(&[reminder("1", &[])]).await;
    rig.inspect_replies(inspected_task("1"));
    assert_eq!(rig.complete("1").await["result"]["status"], "created");
    rig.assert_refused("1", "asks").await;
}

#[tokio::test]
async fn a_change_that_was_handed_over_is_answered_after_its_access_is_withdrawn() {
    let done = ApplyOutcome::Done {
        id: "task".into(),
        revision: Some("2".into()),
        added_alerts: false,
    };
    for (outcome, status, says) in [
        (done, "done", "saved on this computer"),
        (ApplyOutcome::Uncertain, "uncertain", "Read the item again"),
    ] {
        let mut rig = rig();
        let management = rig.planes.management.clone();
        // The fixture's own planes hold the hook, so it must not hold them.
        let (changes, grants) = (
            management.ability_changes.clone().unwrap(),
            management.ability_grants.clone().unwrap(),
        );
        drop(management);
        rig.finish_with(move |admitted| {
            let grant = grants.snapshot(AGENT, REMINDERS).unwrap().row;
            let locked = changes.load(|| true).unwrap();
            let handed_over = locked.hand_over(admitted.admission.attempt, grant.as_ref());
            assert!(handed_over.is_ok());
            drop(locked);
            turn_off(&changes);
            grants.revoke(AGENT, REMINDERS).unwrap().unwrap();
            applied(Operation::RemindersComplete, outcome.clone(), AsAnswered)
        });
        rig.list(&[reminder("1", &[])]).await;
        rig.inspect_replies(inspected_task("1"));
        let reply = rig.complete("1").await;
        assert_eq!(reply["result"]["status"], status, "{reply}");
        assert!(reply["message"].as_str().unwrap().contains(says), "{reply}");
        assert_eq!(reply["action"], COMPLETE);
        rig.assert_refused("1", "writes_not_allowed").await;
    }
}

/// The worker of a create fails before and after its commit was recorded.
#[tokio::test]
async fn a_create_whose_worker_fails_is_uncertain_only_after_its_commit() {
    for committed in [false, true] {
        let mut rig = rig();
        rig.finish_with(move |admitted| {
            if committed {
                admitted.admission.terminal.witness.mark_committed();
            }
            panic!("the worker failed");
        });
        rig.inspect_replies(inspected(
            json!({"kind": "create", "destination": "reminders"}),
        ));
        let input = json!({"list": "home", "fields": {"title": "private-new"}});
        let reply = rig.change(REMINDERS, "reminders.create", input).await;
        if !committed {
            assert_eq!(reply, json!({"outcome": "internal_error"}));
            continue;
        }
        assert_eq!(reply["result"], json!({"status": "uncertain"}), "{reply}");
        assert_eq!(reply["effect_status"], "effect_indeterminate");
        assert_eq!(reply["recorded"], false);
        let message = reply["message"].as_str().unwrap();
        assert!(message.contains("Look for it in the list"), "{reply}");
    }
}

#[tokio::test]
async fn a_refused_change_is_audited_once_without_content() {
    let rig = rig();
    rig.list(&[reminder("1", &[])]).await;
    rig.inspect_replies(inspected_task("1"));
    let (_, reply) = rig
        .call(
            CHANNEL,
            REMINDERS,
            COMPLETE,
            task("home", "1"),
            Some("admitted"),
        )
        .await;
    // This Approvals service doesn't show complete texts.
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    // The item changed between the read and the inspection.
    rig.inspect_replies(inspected_task("2"));
    rig.assert_refused("1", "item_changed").await;
    assert_eq!(rig.inspections(), 2);

    let Lookup::Own(record) = rig
        .planes
        .calls
        .lookup_exact("reserved:prefrontal", "admitted")
    else {
        panic!("a keyed change has a call record");
    };
    assert_eq!(record.state, CallState::Refused);
    let export = rig.planes.browser.journal_export_for_test().await;
    assert!(!export.contains("private-"), "{export}");
    let rows: Vec<Value> = export
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["detail"].clone())
        .filter(|detail| detail["event"] == "ability_use" && detail["operation"] == COMPLETE)
        .collect();
    assert_eq!(rows.len(), 2);
    for (row, outcome) in rows.iter().zip(["consent_unavailable", "item_changed"]) {
        assert_eq!(row["outcome"], outcome);
        assert_eq!(row["ability"], REMINDERS);
    }
}

#[tokio::test]
async fn a_change_that_asks_has_a_complete_text_and_one_under_a_rule_has_none() {
    let mut rig = rig();
    let shown = Arc::new(Mutex::new(Vec::new()));
    let seen = shown.clone();
    rig.finish_with(move |admitted| {
        assert!(matches!(admitted.expected, ExpectedResult::Present { .. }));
        seen.lock().unwrap().push(admitted.preview);
        Outcome::Created
    });
    rig.list(&[reminder("1", &[])]).await;
    rig.inspect_replies(inspected_task("1"));
    rig.complete("1").await;
    rig.save_complete_rule();
    rig.complete("1").await;
    let shown = shown.lock().unwrap();
    let [Some(asked), None] = shown.as_slice() else {
        panic!("one text for two changes");
    };
    assert!(asked.starts_with("Computer: "), "{asked}");
    let place = "\nList: “private-list” (“private-account”), may be shared with others";
    assert!(
        asked.ends_with(&format!("{place}\nReminder: “private-title”")),
        "{asked}"
    );
}

#[tokio::test]
async fn a_change_too_large_to_show_in_full_is_refused_before_anybody_is_asked() {
    let mut rig = rig();
    rig.finish_with(|_| panic!("the person would be asked"));
    rig.list(&[reminder("1", &[])]).await;
    let mut inspected = inspected_task("1");
    let before = &mut inspected["inspection"]["subject"]["before"]["values"];
    before["notes"] = json!("private-notes ".repeat(6_000));
    rig.inspect_replies(inspected);
    let delete = || rig.change(REMINDERS, "reminders.delete", task("home", "1"));
    assert_eq!(delete().await["outcome"], "preview_too_large");
    let export = rig.planes.browser.journal_export_for_test().await;
    assert!(!export.contains("private-"), "{export}");
}

#[tokio::test]
async fn a_contact_is_changed_only_when_the_card_can_name_all_its_groups() {
    let mut rig = rig();
    let admitted = Arc::new(AtomicUsize::new(0));
    let count = admitted.clone();
    rig.finish_with(move |admitted| {
        let text = admitted.preview.unwrap();
        assert!(text.contains("- The group “private-team”"), "{text}");
        count.fetch_add(1, Ordering::SeqCst);
        Outcome::Created
    });
    let person = json!({"id": "person", "groups": ["family", "team"], "given_name": "Ada",
        "family_name": null, "organization": null, "emails": [], "phones": [],
        "truncated": [], "revision": "1"});
    rig.read(CONTACTS, "contacts.list", json!({"items": [person]}))
        .await;
    for (others, outcome) in [
        // A helper that says nothing about the second group.
        (json!([]), Some("item_unverifiable")),
        (
            json!([{"id": "secret", "name": "private-secret"}]),
            Some("contact_out_of_scope"),
        ),
        (json!([{"id": "team", "name": "private-team"}]), None),
    ] {
        rig.inspect_replies(inspected_person(others));
        let input = json!({"group": "family", "id": "person", "revision": "1"});
        let reply = rig.change(CONTACTS, "contacts.delete", input).await;
        assert_eq!(reply["outcome"].as_str(), outcome, "{reply}");
    }
    assert_eq!(admitted.load(Ordering::SeqCst), 1);
}

/// A contact in the picked groups "family" and "team".
fn inspected_person(other_groups: Value) -> Value {
    let place = |id: &str, kind: &str| {
        json!({"id": id, "resolution": {"unique": {
            "source": "account", "kind": kind, "access": "write", "sharing": "unknown"}}})
    };
    let mut values = json!({"given_name": "Ada", "phones": [], "emails": [], "addresses": [],
        "account_id": "account", "group_ids": ["family", "team"]});
    for empty in [
        "name_prefix",
        "middle_name",
        "family_name",
        "previous_family_name",
        "name_suffix",
        "nickname",
        "phonetic_given_name",
        "phonetic_middle_name",
        "phonetic_family_name",
        "organization",
        "phonetic_organization",
    ] {
        values[empty] = json!("");
    }
    json!({"status": "inspected", "inspection": {
        "store": {"readable": [place("account", "contact_account"),
            place("family", "contact_group"), place("team", "contact_group")]},
        "place": {"name": "private-family", "account": "private-account", "name_unique": "yes"},
        "other_groups": other_groups,
        "subject": {"kind": "existing", "fresh": {
            "place": "family", "item": "person", "revision": "1", "complete": "yes",
            "details": {"contacts": {
                "location": {"owning_account": "account", "memberships": [
                    {"id": "family", "kind": "contact_group"},
                    {"id": "team", "kind": "contact_group"}]},
                "names": {"given_name": "Ada", "family_name": null, "organization": null},
                "linked": "all_in_scope",
                "postal": {"revision_covers_addresses": "yes",
                    "current_addresses_displayable": "yes",
                    "replacement_preserves_other_content": "yes"}}}
        }, "before": {"store": "contact", "values": values}},
    }})
}

#[tokio::test]
async fn a_repeated_member_in_the_original_request_is_refused() {
    let rig = rig();
    let body = format!(
        r#"{{"name":"{ABILITY_USE}","call_key":"twice","arguments":{{"ability":"{REMINDERS}","action":"{COMPLETE}","input":{{"list":"home","id":"other","id":"task","revision":"1"}}}}}}"#
    );
    let flags = crate::control_flags();
    let frame = Frame::build(FrameType::Request, flags, CHANNEL, 1, 7, body.into_bytes()).unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame_for_test(frame, &writer, &rig.planes)
        .await
        .unwrap();
    let reply = outgoing.recv().await.unwrap();
    let reply: Value = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply["outcome"], "ability_input_invalid", "{reply}");
    assert_eq!(
        reply["detail"]["problem"],
        "an object repeats a member name"
    );
    rig.assert_nothing_opened();
}
