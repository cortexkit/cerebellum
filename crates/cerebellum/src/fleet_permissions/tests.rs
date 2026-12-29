//! A computer with its files, its clock and a stand-in for Connected Devices,
//! and records that a made-up phone or computer really signed.

mod addresses;
mod cards;
mod choice;
mod durable;
mod email_card;
mod key_book;
mod mail;
mod mail_page;
mod operations;
mod outbox;
mod questions;
mod records;
mod removal;
pub(crate) mod signed_mail;
mod taps;
mod uncounted;
mod unlisted;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cingulate_grant::{
    resource_label, Action, Decision, GrantInput, GrantPayload, Holder, Resource, ResourceKind,
    RowInput, Subject, SubjectKind,
};
use cortexkit_fleet_guard::cortexkit_fleet_records::{
    encode_container, fingerprint, signing_input, Cancel, Computers, Grant as GrantRecord, Record,
    Revoke, Signer,
};
use ed25519_dalek::Signer as _;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};

use super::approvals::Approvals;
use super::carrier::{Answered, KeyBookWatch, Later, NoAnswer};
use super::levels::DEFINITIONS;
use super::*;
use crate::agent_grants::{
    FilesystemAgentGrantStorage, GrantDemand, GrantHolder, TestWebsiteClock,
};
use crate::browser_standing_grants::ManualWallClock;
use cerebellum_core::backup_exclusion::{BackupExclusion, ToolError};

pub(super) const HERE: &str = "0000000000000000000000000000000a";
pub(super) const ELSEWHERE: &str = "0000000000000000000000000000000b";
pub(super) const FLEET: &str = "fleet-one";
pub(super) const NOW: u64 = 1_800_000_000_000;
pub(super) const DAY: u64 = 24 * 60 * 60 * 1_000;
pub(super) const CEDAR: &str = "agent-cedar";
pub(super) const EXAMPLE: &str = "domain:example.com";

pub(crate) fn id(number: u64) -> String {
    format!("{number:032x}")
}

fn phone() -> SigningKey {
    SigningKey::from_slice(&[7; 32]).unwrap()
}

/// The phone's second key, which signs after a mere tap.
pub(super) fn tap_key() -> SigningKey {
    SigningKey::from_slice(&[6; 32]).unwrap()
}

fn public_key(key: &SigningKey) -> Vec<u8> {
    let point = key.verifying_key().to_encoded_point(false);
    point.as_bytes().to_vec()
}

fn computer_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[9; 32])
}

pub(super) fn action(level: &str) -> Action {
    let definition = DEFINITIONS
        .iter()
        .find(|definition| definition.id == level)
        .unwrap();
    Action {
        id: definition.id.into(),
        definition_digest: definition.digest.into(),
        label: definition.label.into(),
        effect: definition.effect,
    }
}

pub(super) fn site(agent: &str, key: &str, level: &str) -> RowInput {
    RowInput {
        holder: Holder::Agent {
            agent_id: agent.into(),
            workers: None,
        },
        subject: Subject {
            kind: SubjectKind::Ability,
            id: "browser".into(),
            destination: None,
        },
        resource: Some(Resource {
            kind: ResourceKind::Website,
            key: key.into(),
            label: resource_label(ResourceKind::Website, key).unwrap(),
        }),
        actions: vec![action(level)],
        groups: Vec::new(),
        methods: None,
    }
}

pub(super) fn row_key(agent: &str, key: &str) -> String {
    format!("agent:{agent}|ability:browser|website:{key}")
}

/// A permission as the phone signs it. A test changes what it needs first.
pub(super) struct Permission {
    pub(super) number: u64,
    pub(super) rows: Vec<RowInput>,
    pub(super) computers: Vec<String>,
    pub(super) fleet_id: String,
    pub(super) issuer: String,
    pub(super) decision: Decision,
    pub(super) replaces: Vec<String>,
    pub(super) issued_at_ms: u64,
    pub(super) expires_at_ms: Option<i64>,
}

impl Permission {
    pub(super) fn new(number: u64, rows: Vec<RowInput>) -> Self {
        Self {
            number,
            rows,
            computers: vec![HERE.into(), ELSEWHERE.into()],
            fleet_id: FLEET.into(),
            issuer: "cerebellum".into(),
            decision: Decision::Use,
            replaces: Vec::new(),
            issued_at_ms: NOW - 1_000 + number,
            expires_at_ms: None,
        }
    }

    pub(super) fn sign(&self) -> Vec<u8> {
        self.sign_with(&phone())
    }

    pub(super) fn sign_with(&self, key: &SigningKey) -> Vec<u8> {
        let payload = GrantPayload::encode(
            GrantInput {
                grant_id: id(self.number),
                issuer: self.issuer.clone(),
                decision: self.decision,
                rows: self.rows.clone(),
                computers: self.computers.clone(),
                expires_at_ms: self.expires_at_ms,
                replaces: self.replaces.clone(),
            },
            self.issued_at_ms as i64,
        )
        .unwrap();
        let record = Record::Grant(GrantRecord {
            id: id(self.number),
            fleet_id: self.fleet_id.clone(),
            issuer: self.issuer.clone(),
            computers: Computers::Listed(self.computers.clone()),
            payload_digest: payload.payload_digest(),
            issued_at_ms: self.issued_at_ms,
            deliver_until_ms: self.issued_at_ms + 7 * DAY,
        });
        by_device(&record, key, Some(payload.canonical_bytes()))
    }
}

fn by_device(record: &Record, key: &SigningKey, payload: Option<&[u8]>) -> Vec<u8> {
    let signer = Signer::Device {
        fingerprint: fingerprint(&public_key(key)),
    };
    let signature: Signature = key.sign(&signing_input(record, &signer));
    encode_container(record, &signer, signature.to_der().as_bytes(), payload).unwrap()
}

/// "On all computers", signed by the phone.
pub(super) fn removal(number: u64, grant: u64) -> Vec<u8> {
    removal_at(number, grant, NOW)
}

fn removal_at(number: u64, grant: u64, issued_at_ms: u64) -> Vec<u8> {
    removal_of(number, &id(grant), issued_at_ms)
}

pub(super) fn removal_of(number: u64, grant_id: &str, issued_at_ms: u64) -> Vec<u8> {
    let record = Record::Revoke(Revoke {
        id: id(number),
        fleet_id: FLEET.into(),
        issuer: "cerebellum".into(),
        computers: Computers::Fleet,
        cancels: vec![Cancel::Grant {
            grant_id: grant_id.to_owned(),
            row_key: None,
            action_id: None,
        }],
        issued_at_ms,
    });
    by_device(&record, &phone(), None)
}

/// Signs a removal of this computer the way Connected Devices has it signed.
pub(super) fn signed_by_this_computer(record: &Value) -> Vec<u8> {
    let bytes = cingulate_grant::canonicalize(record.to_string().as_bytes()).unwrap();
    let Ok(Record::Revoke(revoke)) = Record::decode(&bytes) else {
        panic!("not a removal: {record}");
    };
    let signer = Signer::Computer {
        box_id: HERE.into(),
    };
    revoke
        .sign_with(&signer, |text| {
            Ok::<_, std::convert::Infallible>(computer_key().sign(text).to_bytes())
        })
        .unwrap()
}

/// Connected Devices, as far as this module calls it.
pub(super) struct Devices {
    /// What it says about the keys and the group, or that nobody is there.
    pub(super) book: tokio::sync::watch::Sender<Option<Value>>,
    /// Whether it takes answers, removals and the question for everything over.
    pub(super) takes: AtomicBool,
    /// What it replies when it takes the question for everything over.
    pub(super) resync: Mutex<Value>,
    /// Whether it says that it gives the name of that question back with the answer.
    pub(super) names_resync: AtomicBool,
    /// Whether it takes a second to answer.
    pub(super) slow: AtomicBool,
    pub(super) calls: Mutex<Vec<(&'static str, Value)>>,
    /// What it says when it's asked for the names of the computers. `None` is no answer,
    /// ever.
    pub(super) computers: Mutex<Option<Value>>,
}

impl Devices {
    fn new() -> Self {
        Self {
            book: tokio::sync::watch::Sender::new(Some(book())),
            takes: AtomicBool::new(true),
            resync: Mutex::new(json!({})),
            names_resync: AtomicBool::new(true),
            slow: AtomicBool::new(false),
            calls: Mutex::default(),
            computers: Mutex::new(Some(json!({
                "self": {"machine_id": HERE, "fingerprint": "f1", "name": "Desk"},
                "computers": [{"machine_id": ELSEWHERE, "fingerprint": "f2", "name": "Laptop"}],
            }))),
        }
    }

    /// The name of the last question for everything, also if nobody took it over.
    pub(super) fn last_question(&self) -> Option<String> {
        let last = self.calls_of(carrier::RESYNC).pop()?;
        let name = last["request"].as_str().expect("a question has a name");
        assert_eq!(last, json!({"request": name}));
        Some(name.to_owned())
    }

    pub(super) fn calls_of(&self, method: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        let mine = calls.iter().filter(|(name, _)| *name == method);
        mine.map(|(_, params)| params.clone()).collect()
    }

    pub(super) fn say(&self, change: impl FnOnce(&mut Value)) {
        let mut book = book();
        change(&mut book);
        self.book.send_replace(Some(book));
    }

    pub(super) fn go_silent(&self) {
        self.book.send_replace(None);
    }
}

pub(super) fn book() -> Value {
    let device = |key: &SigningKey| {
        let key = public_key(key);
        json!({
            "fingerprint": fingerprint(&key),
            "public_key_b64url": URL_SAFE_NO_PAD.encode(&key),
            "registered_at_ms": 1,
        })
    };
    json!({
        "box_id": HERE,
        "fleet_id": FLEET,
        "devices": [device(&phone())],
        "tap_devices": [device(&tap_key())],
        "computers": [{
            "box_id": HERE,
            "public_keys_b64url": [URL_SAFE_NO_PAD.encode(computer_key().verifying_key().to_bytes())],
        }],
    })
}

struct Line(Arc<Devices>);

impl Carrier for Line {
    fn call(&self, method: &'static str, params: Value) -> Answered<'_> {
        Box::pin(async move {
            self.0.calls.lock().unwrap().push((method, params));
            if self.0.slow.load(Ordering::SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            let takes = self.0.takes.load(Ordering::SeqCst);
            match method {
                super::offer::COMPUTERS => {
                    let computers = self.0.computers.lock().unwrap().clone();
                    match computers {
                        Some(computers) => Ok(computers),
                        None => std::future::pending().await,
                    }
                }
                carrier::RESYNC if takes => Ok(self.0.resync.lock().unwrap().clone()),
                _ if takes => Ok(json!({"queued": true})),
                _ => Err(NoAnswer),
            }
        })
    }

    fn names_resync(&self) -> Later<'_, bool> {
        Box::pin(async { self.0.names_resync.load(Ordering::SeqCst) })
    }

    fn watch_key_book(&self) -> Later<'_, Result<Box<dyn KeyBookWatch>, NoAnswer>> {
        Box::pin(async move {
            let opened = (carrier::KEY_BOOK, json!({}));
            self.0.calls.lock().unwrap().push(opened);
            let mut book = self.0.book.subscribe();
            book.mark_changed();
            Ok(Box::new(Watching(book)) as Box<dyn KeyBookWatch>)
        })
    }
}

/// Sends the book at once and at every change, and ends when nobody is there.
struct Watching(tokio::sync::watch::Receiver<Option<Value>>);

impl KeyBookWatch for Watching {
    fn next(&mut self) -> Later<'_, Option<Vec<u8>>> {
        Box::pin(async {
            self.0.changed().await.ok()?;
            let book = self.0.borrow_and_update().clone();
            Some(book?.to_string().into_bytes())
        })
    }
}

/// Approvals, as far as this module asks it.
#[derive(Default)]
pub(super) struct Setting {
    /// The whole reply, or `None` when nobody is there.
    pub(super) reply: Mutex<Option<Value>>,
    /// Never answers.
    pub(super) hangs: AtomicBool,
    pub(super) asked: AtomicUsize,
}

impl Setting {
    pub(super) fn say(&self, card_check: &str) {
        let reply = json!({"result": {"card_check": card_check}});
        *self.reply.lock().unwrap() = Some(reply);
    }
}

struct Settings(Arc<Setting>);

impl Approvals for Settings {
    fn card_check(&self) -> Later<'_, Option<Value>> {
        Box::pin(async move {
            self.0.asked.fetch_add(1, Ordering::SeqCst);
            if self.0.hangs.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            self.0.reply.lock().unwrap().clone()
        })
    }
}

/// What Time Machine says about the folder of the mark.
pub(super) struct TimeMachine {
    pub(super) leaves_out: AtomicBool,
    pub(super) asked: AtomicUsize,
    /// Whether a start has its proof at once. If not, the test lets the task run that proves
    /// it in the background.
    pub(super) proven_at_start: AtomicBool,
    /// While this is set, no question gets an answer.
    pub(super) busy: AtomicBool,
}

struct Tool(Arc<TimeMachine>);

impl BackupExclusion for Tool {
    fn tool_name(&self) -> &'static str {
        "fixture"
    }
    fn add_exclusion(&self, _: &Path) -> Result<(), ToolError> {
        Ok(())
    }
    fn is_excluded(&self, _: &Path) -> Result<bool, ToolError> {
        self.0.asked.fetch_add(1, Ordering::SeqCst);
        while self.0.busy.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(self.0.leaves_out.load(Ordering::SeqCst))
    }
}

#[test]
fn module_assembly_requires_backup_exclusion_for_the_mark_only_on_macos() {
    static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
    struct Fails;
    impl BackupExclusion for Fails {
        fn tool_name(&self) -> &'static str {
            "fixture"
        }
        fn add_exclusion(&self, _: &Path) -> Result<(), ToolError> {
            ATTEMPTS.fetch_add(1, Ordering::SeqCst);
            Err(ToolError::Failed)
        }
        fn is_excluded(&self, _: &Path) -> Result<bool, ToolError> {
            Err(ToolError::Failed)
        }
    }

    let scratch = cortexkit_test_support::ScratchDir::new("fleet-assembly");
    let fleet = crate::planes::assemble_fleet(Some(scratch.path()), Some("machine".into()), || {
        Box::new(Fails)
    });
    let folder = fleet.mark_folder.as_ref().unwrap();
    let proof = folder.prove();
    let records = fleet.records();
    let place = records.place.as_ref().unwrap();
    let mark = Mark::parse(&"a".repeat(64)).unwrap();
    if cfg!(target_os = "macos") {
        assert_eq!(
            proof.unwrap_err().to_string(),
            "the folder would be backed up"
        );
        assert_eq!(ATTEMPTS.load(Ordering::SeqCst), 1);
        assert!(place.save_mark(&mark).is_err());
        assert_eq!(place.load_mark(), None);
    } else {
        proof.unwrap();
        assert_eq!(ATTEMPTS.load(Ordering::SeqCst), 0);
        place.save_mark(&mark).unwrap();
        assert_eq!(place.load_mark(), Some(mark));
    }
}

pub(super) struct Desk {
    _scratch: cortexkit_test_support::ScratchDir,
    module: PathBuf,
    /// The id of its hardware.
    machine: &'static str,
    pub(super) clock: Arc<ManualWallClock>,
    pub(super) uptime: Arc<TestWebsiteClock>,
    pub(super) devices: Arc<Devices>,
    pub(super) setting: Arc<Setting>,
    pub(super) time_machine: Arc<TimeMachine>,
    pub(super) ended: EndedAgents,
    pub(super) grants: Arc<AgentGrants>,
    pub(super) rules: Arc<EmailRules>,
}

use crate::deleted_fonso::EndedAgents;

impl Desk {
    /// A computer that is in a group but holds no record yet.
    pub(super) fn new() -> Self {
        Self::with_time_machine(TimeMachine {
            leaves_out: AtomicBool::new(true),
            asked: AtomicUsize::new(0),
            proven_at_start: AtomicBool::new(true),
            busy: AtomicBool::new(false),
        })
    }

    pub(super) fn with_time_machine(time_machine: TimeMachine) -> Self {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-shared");
        let module = scratch.path().join("cortexkit").join("cerebellum");
        cerebellum_core::private_fs::create_dir_all(&module.join("journal")).unwrap();
        let clock = Arc::new(ManualWallClock::at(NOW));
        let uptime = TestWebsiteClock::new();
        let devices = Arc::new(Devices::new());
        let ended = EndedAgents::default();
        let time_machine = Arc::new(time_machine);
        let (grants, rules) = start(
            (&module, "machine"),
            (&clock, &uptime),
            &devices,
            &ended,
            &time_machine,
            |_| {},
        );
        let setting = Arc::new(Setting::default());
        let approvals = Arc::new(Settings(Arc::clone(&setting)));
        grants.fleet.set_approvals(approvals);
        Self {
            setting,
            _scratch: scratch,
            module,
            machine: "machine",
            clock,
            uptime,
            devices,
            time_machine,
            ended,
            grants,
            rules,
        }
    }

    /// Also caught up, so that permissions count.
    pub(super) async fn ready() -> Self {
        let desk = Self::new();
        desk.caught_up().await;
        desk.devices.calls.lock().unwrap().clear();
        desk
    }

    /// Another computer of the same group.
    pub(super) async fn elsewhere() -> Self {
        let desk = Self::new();
        desk.devices.say(|book| book["box_id"] = json!(ELSEWHERE));
        desk.caught_up().await;
        desk.devices.calls.lock().unwrap().clear();
        desk
    }

    /// Say "on all computers" here. Returns whether the reviewed row was here, and
    /// the removal as it arrives on the other computers.
    pub(super) async fn remove_everywhere(&self, grant: u64, row_key: &str) -> (bool, Vec<u8>) {
        let request = EverywhereRequest {
            revoke_id: "rvk_1",
            grant_id: &id(grant),
            row_key,
            row_id: "fleet:reviewed:0",
        };
        let done = self.grants.remove_shared_everywhere(request).await;
        let (removed, record) = done.unwrap();
        self.outbox(false).await;
        let asked = self.devices.calls_of(carrier::SIGN_REMOVAL);
        let unsigned = &asked.last().unwrap()["record"];
        assert_eq!(unsigned["id"], record.unwrap().id);
        (removed, signed_by_this_computer(unsigned))
    }

    /// `ck restore` has put a backup in place, and the next start has taken its note over.
    /// Returns our own note, which stays until the pause is saved.
    pub(super) fn restored(&self) -> std::path::PathBuf {
        std::fs::write(self.module.join("restored.json"), b"{}").unwrap();
        crate::restored::take_over(&self.module, 0).unwrap();
        assert!(!crate::restored::waits(&self.module));
        self.module.join("journal").join(RESTORED)
    }

    /// The module ends and starts again on the same files.
    pub(super) fn restart(&mut self) {
        self.reopen(|_| Box::new(|| {}));
    }

    /// The same, but `between` happens after the file was read and before the
    /// records are looked at. What it returns runs once the module has started.
    pub(super) fn reopen(&mut self, between: impl FnOnce(&Path) -> Box<dyn FnOnce()>) {
        let mut after: Box<dyn FnOnce()> = Box::new(|| {});
        (self.grants, self.rules) = start(
            (&self.module, self.machine),
            (&self.clock, &self.uptime),
            &self.devices,
            &self.ended,
            &self.time_machine,
            |_| after = between(&self.file()),
        );
        let approvals = Arc::new(Settings(Arc::clone(&self.setting)));
        self.grants.fleet.set_approvals(approvals);
        after();
    }

    /// The watch has brought what Connected Devices says now, or has ended. Everything
    /// below that needs the keys begins with this. The tests of the watch itself let it
    /// run instead.
    pub(super) async fn hear(&self) {
        let book = self.devices.book.borrow().clone();
        match book {
            Some(book) => {
                let message = book.to_string();
                self.grants.take_key_book(message.as_bytes()).await;
            }
            None => self.grants.fleet.key_book_lost(),
        }
    }

    pub(super) async fn outbox(&self, due: bool) -> super::outbox::Rest {
        self.hear().await;
        self.grants.clear_fleet_outbox(due).await
    }

    pub(super) async fn deliver(&self, container: &[u8]) -> Result<(), Problem> {
        self.hear().await;
        self.grants
            .deliver_shared(&URL_SAFE_NO_PAD.encode(container))
            .await
    }

    /// Connected Devices is asked for everything and has delivered it.
    pub(super) async fn caught_up(&self) {
        self.hear().await;
        self.grants.fleet.ask_for_all().await;
        self.answered(FLEET).await;
    }

    /// Connected Devices says that everything was delivered, with the name of the last
    /// question.
    pub(super) async fn answered(&self, group: &str) {
        let name = self.devices.last_question();
        let caught_up = self
            .grants
            .shared_caught_up(1, Some(group), name.as_deref());
        caught_up.await.unwrap();
    }

    pub(super) fn file(&self) -> PathBuf {
        self.module.join("journal").join(FILE)
    }

    pub(super) fn local_file(&self) -> PathBuf {
        self.module.join("journal").join("agent-grants.json")
    }

    pub(super) fn rules_file(&self) -> PathBuf {
        self.module.join("journal").join(crate::email_rules::FILE)
    }

    pub(super) fn mark(&self) -> PathBuf {
        self.module.join("fleet-guard").join("fleet-guard.mark")
    }

    /// Whether Cedar may do this on the page, without being asked about.
    pub(super) fn allows(&self, origin: &str, tier: u8) -> bool {
        self.grants
            .authorize(&cedar(), browse(origin, tier))
            .is_some()
    }

    pub(super) fn health(&self) -> Vec<&'static str> {
        let messages = self.grants.fleet.health_messages();
        messages.map(|(message, _)| message).collect()
    }

    /// The last answer about this record that is still to be reported.
    pub(super) fn answer(&self, number: u64) -> Option<(String, Option<String>)> {
        let records = self.grants.fleet.records();
        records.answers.get(&id(number)).map(|answer| {
            let state = serde_json::to_value(answer.state).unwrap();
            (state.as_str().unwrap().to_owned(), answer.reason.clone())
        })
    }
}

fn start(
    (module, machine): (&Path, &str),
    (clock, uptime): (&Arc<ManualWallClock>, &Arc<TestWebsiteClock>),
    devices: &Arc<Devices>,
    ended: &EndedAgents,
    time_machine: &Arc<TimeMachine>,
    between: impl FnOnce(&Fleet),
) -> (Arc<AgentGrants>, Arc<EmailRules>) {
    let rules = EmailRules::isolated_disk(module.join("journal").join(crate::email_rules::FILE))
        .with_ended_agents(ended.clone());
    let storage =
        FilesystemAgentGrantStorage::new(module.join("journal").join("agent-grants.json"))
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated());
    let exclusion = Box::new(Tool(time_machine.clone()));
    let fleet = Fleet::open(
        module,
        Some(exclusion),
        Some(machine.to_owned()),
        crate::restored::waits,
    );
    between(&fleet);
    let grants = AgentGrants::open_filesystem(storage, Some(machine.to_owned()))
        .with_clock(clock.clone())
        .with_lease_clock(uptime.clone())
        .with_ended_agents(ended.clone())
        .with_fleet(fleet, &rules);
    grants.fleet.set_carrier(Arc::new(Line(devices.clone())));
    let folder = grants.fleet.mark_folder.as_ref().unwrap();
    if time_machine.proven_at_start.load(Ordering::SeqCst) && folder.prove().is_ok() {
        grants.mark_folder_is_proven();
    }
    (Arc::new(grants), Arc::new(rules))
}

pub(super) fn cedar() -> GrantHolder {
    GrantHolder::Head {
        agent_id: CEDAR.into(),
    }
}

pub(super) fn browse(origin: &str, tier: u8) -> GrantDemand {
    GrantDemand::Browser {
        target: crate::agent_grants::BrowserTarget::AgentProfile,
        origin: origin.into(),
        severity: crate::authorization::Severity::new(tier, false, false),
        hazards: Default::default(),
    }
}
