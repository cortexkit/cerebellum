//! A computer with its files, its clock and a stand-in for Connected Devices,
//! and records that a made-up phone or computer really signed.

mod addresses;
mod durable;
mod key_book;
mod mail;
mod mail_page;
mod operations;
mod outbox;
mod records;
mod removal;
pub(crate) mod signed_mail;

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

use super::carrier::{Answered, NoAnswer};
use super::levels::DEFINITIONS;
use super::*;
use crate::agent_grants::{FilesystemAgentGrantStorage, GrantDemand, GrantHolder};
use crate::browser_standing_grants::ManualWallClock;
use crate::login_capture::{BackupExclusion, ToolError};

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
    let record = Record::Revoke(Revoke {
        id: id(number),
        fleet_id: FLEET.into(),
        issuer: "cerebellum".into(),
        computers: Computers::Fleet,
        cancels: vec![Cancel::Grant {
            grant_id: id(grant),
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
    /// What it says about the group, or that nobody answers.
    pub(super) book: Mutex<Option<Value>>,
    /// Whether it takes answers, removals and the question for everything over.
    pub(super) takes: AtomicBool,
    pub(super) calls: Mutex<Vec<(&'static str, Value)>>,
}

impl Devices {
    fn new() -> Self {
        Self {
            book: Mutex::new(Some(book())),
            takes: AtomicBool::new(true),
            calls: Mutex::default(),
        }
    }

    pub(super) fn calls_of(&self, method: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap();
        let mine = calls.iter().filter(|(name, _)| *name == method);
        mine.map(|(_, params)| params.clone()).collect()
    }

    pub(super) fn say(&self, change: impl FnOnce(&mut Value)) {
        let mut book = book();
        change(&mut book);
        *self.book.lock().unwrap() = Some(book);
    }

    pub(super) fn go_silent(&self) {
        *self.book.lock().unwrap() = None;
    }
}

pub(super) fn book() -> Value {
    let key = public_key(&phone());
    json!({
        "box_id": HERE,
        "fleet_id": FLEET,
        "devices": [{
            "fingerprint": fingerprint(&key),
            "public_key_b64url": URL_SAFE_NO_PAD.encode(&key),
            "registered_at_ms": 1,
        }],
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
            let takes = self.0.takes.load(Ordering::SeqCst);
            match method {
                carrier::KEY_BOOK => self.0.book.lock().unwrap().clone().ok_or(NoAnswer),
                carrier::RESYNC if takes => Ok(json!({})),
                _ if takes => Ok(json!({"queued": true})),
                _ => Err(NoAnswer),
            }
        })
    }
}

/// What Time Machine says about the folder of the mark.
pub(super) struct TimeMachine {
    pub(super) leaves_out: AtomicBool,
    pub(super) asked: AtomicUsize,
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
        Ok(self.0.leaves_out.load(Ordering::SeqCst))
    }
}

pub(super) struct Desk {
    _scratch: cortexkit_test_support::ScratchDir,
    module: PathBuf,
    pub(super) clock: Arc<ManualWallClock>,
    pub(super) devices: Arc<Devices>,
    pub(super) time_machine: Arc<TimeMachine>,
    pub(super) ended: EndedAgents,
    pub(super) grants: Arc<AgentGrants>,
    pub(super) rules: Arc<EmailRules>,
}

use crate::deleted_fonso::EndedAgents;

impl Desk {
    /// A computer that is in a group but holds no record yet.
    pub(super) fn new() -> Self {
        let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-shared");
        let module = scratch.path().join("cortexkit").join("cerebellum");
        cerebellum_core::private_fs::create_dir_all(&module.join("journal")).unwrap();
        let clock = Arc::new(ManualWallClock::at(NOW));
        let devices = Arc::new(Devices::new());
        let ended = EndedAgents::default();
        let time_machine = Arc::new(TimeMachine {
            leaves_out: AtomicBool::new(true),
            asked: AtomicUsize::new(0),
        });
        let (grants, rules) = start(&module, &clock, &devices, &ended, &time_machine, || {});
        Self {
            _scratch: scratch,
            module,
            clock,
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
        };
        let done = self.grants.remove_shared_everywhere(request).await;
        let (removed, record) = done.unwrap();
        self.grants.clear_fleet_outbox(false).await;
        let asked = self.devices.calls_of(carrier::SIGN_REMOVAL);
        let unsigned = &asked.last().unwrap()["record"];
        assert_eq!(unsigned["id"], record.unwrap().id);
        (removed, signed_by_this_computer(unsigned))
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
            &self.module,
            &self.clock,
            &self.devices,
            &self.ended,
            &self.time_machine,
            || after = between(&self.file()),
        );
        after();
    }

    pub(super) async fn deliver(&self, container: &[u8]) -> Result<Value, Problem> {
        self.grants
            .deliver_shared(&URL_SAFE_NO_PAD.encode(container))
            .await
    }

    /// Connected Devices has delivered everything, and this start has asked for it.
    pub(super) async fn caught_up(&self) {
        let asked = self.grants.fleet.records().asked_about.is_some();
        if !asked {
            self.grants.fleet.ask_for_all(FLEET).await;
        }
        self.grants.shared_caught_up(1, Some(FLEET)).await.unwrap();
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
        self.grants.fleet.health_messages().collect()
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
    module: &Path,
    clock: &Arc<ManualWallClock>,
    devices: &Arc<Devices>,
    ended: &EndedAgents,
    time_machine: &Arc<TimeMachine>,
    between: impl FnOnce(),
) -> (Arc<AgentGrants>, Arc<EmailRules>) {
    let rules = EmailRules::isolated_disk(module.join("journal").join(crate::email_rules::FILE))
        .with_ended_agents(ended.clone());
    let storage =
        FilesystemAgentGrantStorage::new(module.join("journal").join("agent-grants.json"))
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated());
    let fleet = Fleet::open(module, Some(Box::new(Tool(time_machine.clone()))));
    between();
    let grants = AgentGrants::open_filesystem(storage, Some("machine".into()))
        .with_clock(clock.clone())
        .with_ended_agents(ended.clone())
        .with_fleet(fleet, &rules);
    grants.fleet.set_carrier(Arc::new(Line(devices.clone())));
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
