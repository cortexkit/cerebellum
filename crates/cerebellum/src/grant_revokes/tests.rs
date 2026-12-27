use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::*;
use crate::agent_grants::{AgentGrant, GrantDemand, GrantHolder, GrantSubject};

// Revoke and confirmation examples from Cingulate's grant-revoke/v1 contract.
const SAMPLE: &[u8] = br#"{"revoke_id": "rvk_42", "module": "cerebellum", "grant_id": "grt_02",
 "granted_at_ms": 1000000, "requested_at_ms": 1500000}"#;
const SAMPLE_CONFIRMATION: &[u8] = br#"{"revoke_id": "rvk_42", "grant_id": "grt_02", "outcome": "revoked", "applied_at_ms": 1500200}"#;

#[derive(Default)]
struct BusState {
    reject_body: bool,
    body: Option<Vec<u8>>,
    offline: bool,
    attach_refused: bool,
    fail_confirm: bool,
    fail_ack: bool,
    stale_after_ack: bool,
    stale_counts: usize,
    calls: Vec<&'static str>,
    confirms: Vec<Value>,
}

#[derive(Clone, Default)]
pub(crate) struct FakeBus(Arc<Mutex<BusState>>, Arc<tokio::sync::Notify>);

impl FakeBus {
    fn set_offline(&self, offline: bool) {
        self.0.lock().unwrap().offline = offline;
        self.1.notify_one();
    }

    /// Put one removal into the queue of a running reader.
    pub(crate) fn ask(&self, grant_id: &str, fleet: Option<Value>) {
        self.0.lock().unwrap().body = Some(event_for(grant_id, fleet));
        self.1.notify_one();
    }

    /// Whether the reader has taken it from the queue.
    pub(crate) fn is_empty(&self) -> bool {
        self.0.lock().unwrap().body.is_none()
    }

    pub(crate) fn confirms(&self) -> Vec<Value> {
        self.0.lock().unwrap().confirms.clone()
    }
}

impl Transport for FakeBus {
    fn open(&self, _deadline: Instant) -> OpenReader<'_> {
        Box::pin(async {
            let state = self.0.lock().unwrap();
            if state.offline {
                Err(Failure::Connection)
            } else if state.attach_refused {
                Err(Failure::Reader)
            } else {
                Ok(Box::new(self.clone()) as Box<dyn Reader>)
            }
        })
    }
}

impl Reader for FakeBus {
    fn empty(&mut self) -> BusFuture<'_, bool> {
        Box::pin(async {
            let mut state = self.0.lock().unwrap();
            if state.stale_counts > 0 {
                state.stale_counts -= 1;
                return Ok(false);
            }
            Ok(state.body.is_none())
        })
    }

    fn next(&mut self) -> BusFuture<'_, Box<dyn Delivery>> {
        Box::pin(async {
            loop {
                {
                    let state = self.0.lock().unwrap();
                    if state.offline {
                        return Err(());
                    }
                    if let Some(body) = state.body.clone() {
                        return Ok(Box::new(Message(body, self.clone())) as Box<dyn Delivery>);
                    }
                }
                self.1.notified().await;
            }
        })
    }

    fn confirm<'a>(&'a mut self, confirmation: &'a Confirmation) -> BusFuture<'a, ()> {
        Box::pin(async move {
            let mut state = self.0.lock().unwrap();
            state.calls.push("publish");
            if state.fail_confirm {
                return Err(());
            }
            state
                .confirms
                .push(serde_json::to_value(confirmation).unwrap());
            state.calls.push("published");
            Ok(())
        })
    }
}

struct Message(Vec<u8>, FakeBus);
impl Delivery for Message {
    fn revoke(&self) -> Option<Revoke> {
        if self.1 .0.lock().unwrap().reject_body {
            None
        } else {
            Revoke::decode(&self.0)
        }
    }

    fn unread_id(&self) -> Option<String> {
        mark::unread_id(&self.0)
    }

    fn ack(&self) -> BusFuture<'_, ()> {
        Box::pin(async {
            let mut state = self.1 .0.lock().unwrap();
            state.calls.push("ack");
            if state.fail_ack {
                return Err(());
            }
            state.body = None;
            state.stale_counts = usize::from(state.stale_after_ack);
            Ok(())
        })
    }

    fn term(&self) -> BusFuture<'_, ()> {
        Box::pin(async {
            let mut state = self.1 .0.lock().unwrap();
            state.calls.push("term");
            state.body = None;
            Ok(())
        })
    }
}

fn planes_with_takeover() -> (Planes, GrantHolder, String) {
    let planes = Planes::new(Arc::new(crate::HealthState::default()));
    let store = planes.management.agent_grants();
    let holder = GrantHolder::Head {
        agent_id: "agent".into(),
    };
    let id = store
        .upsert(
            AgentGrant {
                id: String::new(),
                holder: holder.clone(),
                subject: GrantSubject::WholeComputer,
                browser_target: None,
                machine_uuid: store.machine_uuid().unwrap().into(),
                granted_at_ms: 1_100_000,
                expires_at_ms: None,
                card_ref: Some("fixture-card".into()),
                max_level: 4,
                hazards: vec![],
                team_id: None,
                designated_requirement: None,
            },
            store.now_ms(),
        )
        .unwrap();
    (planes, holder, id)
}

#[test]
fn decodes_contract_revoke_bytes_with_or_without_informational_time() {
    for (bytes, id) in [
        (SAMPLE, "grt_02"),
        (br#"{"revoke_id":"rvk_42","module":"cerebellum","grant_id":"computer-1","requested_at_ms":1060000}"#.as_slice(), "computer-1"),
    ] {
        let revoke = Revoke::decode(bytes).unwrap();
        assert_eq!(revoke.revoke_id, "rvk_42");
        assert_eq!(revoke.grant_id, id);
        let confirmation = Confirmation {
            revoke_id: revoke.revoke_id,
            grant_id: revoke.grant_id,
            outcome: permissions::RevokeOutcome::Revoked,
            applied_at_ms: 1_500_200,
            fleet_revoke: None,
    };
        if id == "grt_02" {
            assert_eq!(revoke.requested_at_ms, 1_500_000);
            assert_eq!(serde_json::to_value(confirmation).unwrap(), serde_json::from_slice::<Value>(SAMPLE_CONFIRMATION).unwrap());
        }
    }
}

// The addition of grant-revoke-fleet/v1 to the same event and confirmation.
#[test]
fn a_removal_on_all_computers_confirms_the_record_that_was_made_for_it() {
    let event = |fleet: Value| {
        json!({
            "revoke_id": "rvk_7", "module": "cerebellum",
            "grant_id": format!("fleet:{}:0", "0".repeat(32)),
            "requested_at_ms": 1_500_000, "fleet": fleet,
        })
        .to_string()
        .into_bytes()
    };
    let fleet = json!({
        "scope": "all_computers", "grant_id": "0".repeat(32),
        "row_key": "agent:agent-cedar|ability:browser|website:domain:example.com",
    });
    assert!(Revoke::decode(&event(fleet)).unwrap().fleet.is_some());
    // A narrower or newer scope must not be taken for a removal on this computer.
    let unknown = json!({"scope": "some_computers", "grant_id": "0".repeat(32), "row_key": "x"});
    assert!(Revoke::decode(&event(unknown)).is_none());

    let confirmation = Confirmation {
        revoke_id: "rvk_7".into(),
        grant_id: "fleet:1:0".into(),
        outcome: permissions::RevokeOutcome::Revoked,
        applied_at_ms: 1_500_200,
        fleet_revoke: Some(RemovalRecord {
            id: "1".repeat(32),
            digest: "2".repeat(64),
        }),
    };
    let mut expected = json!({
        "revoke_id": "rvk_7", "grant_id": "fleet:1:0", "outcome": "revoked",
        "applied_at_ms": 1_500_200,
        "fleet_revoke": {"id": "1".repeat(32), "digest": "2".repeat(64)},
    });
    assert_eq!(serde_json::to_value(&confirmation).unwrap(), expected);

    let without = Confirmation {
        fleet_revoke: None,
        ..confirmation
    };
    expected.as_object_mut().unwrap().remove("fleet_revoke");
    assert_eq!(serde_json::to_value(without).unwrap(), expected);
}

#[tokio::test]
async fn email_rules_revoke_is_not_confirmed_or_acked_until_the_store_is_readable() {
    use crate::email_rules::matching::{Path, SendScope};
    use crate::email_rules::{Add, ComputerId, Effect, RecipientScope, ReviewedAccount, Store};
    let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-email-rule-revoke");
    let path = scratch.join("journal").join("email-rules.json");
    let mut planes = Planes::new(Arc::new(crate::HealthState::default()));
    let mut management = crate::management::ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ));
    management.abilities.email_rules = Store::isolated_disk(path.clone());
    planes.management = Arc::new(management);
    let computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
    let rule = planes
        .management
        .abilities
        .email_rules
        .add(
            Add {
                agent_id: "agent",
                computer: &computer,
                accounts: &[ReviewedAccount {
                    mail_account_id: "mail-1".into(),
                    addresses: vec!["Sender@example.org".into()],
                }],
                recipients: &RecipientScope::Anyone {},
                effect: Effect::Allow,
            },
            || true,
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    let drain = &planes.management.agent_grants().revoke_drain;
    drain.unapplied(None, 0).unwrap();
    let device_reads = std::cell::Cell::new(0);
    let to = ["Reader@example.org".into()];
    let evaluation = planes
        .management
        .abilities
        .email_rules
        .evaluate(
            SendScope {
                agent_id: "agent",
                mail_account_id: "mail-1",
                sender: "Sender@example.org",
                recipients: &to,
            },
            || {
                device_reads.set(device_reads.get() + 1);
                std::future::ready(Some(computer.clone()))
            },
            drain,
            Instant::now() + BUS_DEADLINE,
        )
        .await
        .unwrap();
    let Path::Review(review) = evaluation.path else {
        panic!("a malformed revoke must stop a card-free send");
    };
    assert_eq!(
        device_reads.get(),
        1,
        "an unapplied delivery cannot finish draining"
    );
    planes
        .management
        .abilities
        .email_rules
        .remove_review(&review)
        .await;

    let delivery = serde_json::to_vec(&json!({
        "revoke_id":"mail-revoke","module":"cerebellum","grant_id":rule.rule_id,
        "requested_at_ms": rule.created_at - 1,
    }))
    .unwrap();
    let mut bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(delivery.clone());
    let gauges = Gauges::default();
    let saved = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        read_one(&mut bus, &planes, &gauges).await,
        Err(ReadError::Application)
    );
    {
        let state = bus.0.lock().unwrap();
        assert!(state.calls.is_empty());
        assert_eq!(state.body.as_ref(), Some(&delivery));
    }
    std::fs::write(&path, saved).unwrap();
    read_one(&mut bus, &planes, &gauges).await.unwrap();
    assert!(planes
        .management
        .abilities
        .email_rules
        .list(None)
        .await
        .unwrap()
        .is_empty());
    {
        let state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "published", "ack"]);
        assert_eq!(state.confirms[0]["outcome"], "revoked");
        assert!(state.body.is_none());
    }
    bus.0.lock().unwrap().body = Some(delivery);
    read_one(&mut bus, &planes, &gauges).await.unwrap();
    assert_eq!(bus.0.lock().unwrap().confirms[1]["outcome"], "not_found");
}

// Published revoke events from Cingulate's permissions-deny-revoke-v1 samples:
// case `revoke-deny-ck` (a checked removal of a denial) and case
// `revoke-allow-ck` (an allow, without `check`). Each test swaps in this
// module and a real rule id.
const CHECKED_DENY_EVENT: &[u8] = br#"{"check":"device","grant_id":"plxr_deny","module":"plexus","requested_at_ms":1060000,"revoke_id":"rvk_1"}"#;
const UNCHECKED_EVENT: &[u8] =
    br#"{"grant_id":"plxr_allow","module":"plexus","requested_at_ms":1060000,"revoke_id":"rvk_1"}"#;
// The confirmation a guard sends when it keeps a denial because the revoke
// carried no device check (case `guard-confirms-check-required`).
const CHECK_REQUIRED_CONFIRMATION: &[u8] = br#"{"applied_at_ms":1060000,"grant_id":"plxr_deny","outcome":"check_required","revoke_id":"rvk_older"}"#;

fn planes_with_email_store(store: crate::email_rules::Store) -> Planes {
    let mut planes = Planes::new(Arc::new(crate::HealthState::default()));
    let mut management = crate::management::ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ));
    management.abilities.email_rules = store;
    planes.management = Arc::new(management);
    planes
}

async fn planes_with_email_rule(
    effect: crate::email_rules::Effect,
    store: crate::email_rules::Store,
) -> (Planes, crate::email_rules::Rule) {
    use crate::email_rules::{Add, ComputerId, RecipientScope, ReviewedAccount};
    let planes = planes_with_email_store(store);
    let computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
    let rule = planes
        .management
        .abilities
        .email_rules
        .add(
            Add {
                agent_id: "agent",
                computer: &computer,
                accounts: &[ReviewedAccount {
                    mail_account_id: "mail-1".into(),
                    addresses: vec!["Sender@example.org".into()],
                }],
                recipients: &RecipientScope::Anyone {},
                effect,
            },
            || true,
        )
        .await
        .unwrap()
        .pop()
        .unwrap();
    (planes, rule)
}

#[cfg(app_commands_reviewed)]
#[tokio::test(start_paused = true)]
async fn an_outstanding_covered_send_keeps_the_startup_drain_and_a_malformed_delivery_open() {
    use crate::{email_rules::matching::SendHandoff, mail_handoffs::Signal};

    for malformed in [false, true] {
        let (planes, rule) =
            planes_with_email_rule(crate::email_rules::Effect::Allow, Default::default()).await;
        let handoffs = &planes.management.abilities.email_rules.handoffs;
        let outstanding = handoffs.register(
            "agent",
            Signal::default(),
            Some(SendHandoff::for_test(&rule, &[&rule.rule_id])),
        );
        let drain = &planes.management.agent_grants().revoke_drain;
        let mut bus = FakeBus::default();
        let gauges = Gauges::default();
        if malformed {
            bus.0.lock().unwrap().body = Some(b"{not a revoke".to_vec());
        } else {
            drain.begin();
        }
        // Every pass waits again; none may treat its cutoff as settled.
        for _ in 0..2 {
            let pass = read_one(&mut bus, &planes, &gauges);
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), pass).await,
                Ok(Err(ReadError::Application)),
                "the feed went on over an outstanding Send"
            );
            assert!(!drain.ready());
            assert_eq!(gauges.drained.load(Relaxed), 0);
            let state = bus.0.lock().unwrap();
            assert!(state.calls.is_empty());
            assert_eq!(state.body.is_some(), malformed);
        }
        drop(outstanding);
        if malformed {
            read_one(&mut bus, &planes, &gauges).await.unwrap();
            assert_eq!(bus.0.lock().unwrap().calls, ["term"]);
            assert!(
                !drain.ready(),
                "a malformed revoke keeps covered sends shut"
            );
        } else {
            // The feed then waits for the next event, which never comes.
            let next = read_one(&mut bus, &planes, &gauges);
            assert!(tokio::time::timeout(Duration::from_secs(1), next)
                .await
                .is_err());
            assert!(drain.ready());
            assert_eq!(gauges.drained.load(Relaxed), 1);
        }
    }
}

/// The sample event addressed to `grant_id` in this module, with `check` set
/// to the given JSON value, or removed when it is `None`.
fn revoke_event(sample: &[u8], grant_id: &str, check: Option<Value>) -> Vec<u8> {
    let mut event: Value = serde_json::from_slice(sample).unwrap();
    event["module"] = json!("cerebellum");
    event["grant_id"] = json!(grant_id);
    match check {
        Some(check) => event["check"] = check,
        None => {
            event.as_object_mut().unwrap().remove("check");
        }
    }
    serde_json::to_vec(&event).unwrap()
}

async fn apply(planes: &Planes, body: Vec<u8>) -> Value {
    let mut bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(body);
    read_one(&mut bus, planes, &Gauges::default())
        .await
        .unwrap();
    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "published", "ack"]);
    assert!(state.body.is_none());
    state.confirms[0].clone()
}

#[test]
fn check_required_confirmation_has_the_contract_sample_shape() {
    let confirmation = Confirmation {
        revoke_id: "rvk_older".into(),
        grant_id: "plxr_deny".into(),
        outcome: permissions::RevokeOutcome::CheckRequired,
        applied_at_ms: 1_060_000,
        fleet_revoke: None,
    };
    assert_eq!(
        serde_json::to_value(confirmation).unwrap(),
        serde_json::from_slice::<Value>(CHECK_REQUIRED_CONFIRMATION).unwrap()
    );
}

#[tokio::test]
async fn a_block_rule_revoke_without_the_device_check_keeps_the_rule_and_confirms_check_required() {
    use crate::email_rules::{Effect, Store};
    // Absent, a different spelling, a boolean and null all count as no check.
    for check in [
        None,
        Some(json!("Device")),
        Some(json!(true)),
        Some(Value::Null),
    ] {
        let (planes, rule) = planes_with_email_rule(Effect::Block, Store::default()).await;
        let body = revoke_event(CHECKED_DENY_EVENT, &rule.rule_id, check.clone());
        let confirmation = apply(&planes, body).await;
        assert_eq!(
            confirmation,
            json!({
                "revoke_id":"rvk_1","grant_id":rule.rule_id,"outcome":"check_required",
                "applied_at_ms":confirmation["applied_at_ms"],
            }),
            "check {check:?}"
        );
        assert_eq!(
            planes
                .management
                .abilities
                .email_rules
                .list(None)
                .await
                .unwrap(),
            [rule],
            "check {check:?}"
        );
    }
}

#[tokio::test]
async fn a_block_rule_revoke_with_the_device_check_removes_it_once_the_store_is_readable() {
    use crate::email_rules::{Effect, Store};
    let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-email-block-revoke");
    let path = scratch.join("journal").join("email-rules.json");
    let (planes, rule) =
        planes_with_email_rule(Effect::Block, Store::isolated_disk(path.clone())).await;
    let body = revoke_event(CHECKED_DENY_EVENT, &rule.rule_id, Some(json!("device")));

    // An unreadable store neither confirms nor acknowledges the revoke.
    let saved = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(body.clone());
    assert_eq!(
        read_one(&mut bus, &planes, &Gauges::default()).await,
        Err(ReadError::Application)
    );
    assert!(bus.0.lock().unwrap().calls.is_empty());
    std::fs::write(&path, saved).unwrap();

    let confirmation = apply(&planes, body).await;
    assert_eq!(confirmation["outcome"], "revoked");
    assert_eq!(confirmation["grant_id"], json!(rule.rule_id));
    assert!(planes
        .management
        .abilities
        .email_rules
        .list(None)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn an_allow_rule_revoke_applies_with_or_without_the_device_check() {
    use crate::email_rules::{Effect, Store};
    for check in [
        None,
        Some(json!("device")),
        Some(json!("Device")),
        Some(json!(true)),
    ] {
        let (planes, rule) = planes_with_email_rule(Effect::Allow, Store::default()).await;
        let body = revoke_event(UNCHECKED_EVENT, &rule.rule_id, check.clone());
        let confirmation = apply(&planes, body).await;
        assert_eq!(confirmation["outcome"], "revoked", "check {check:?}");
        assert!(
            planes
                .management
                .abilities
                .email_rules
                .list(None)
                .await
                .unwrap()
                .is_empty(),
            "check {check:?}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn mail_allow_withdrawal_waits_for_directory_sync_before_confirming_or_acking() {
    use crate::email_rules::matching::{Path, Refusal, SendScope};
    use crate::email_rules::{fail_next_directory_sync, Effect, Store};

    let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-mail-revoke-sync");
    let path = scratch.join("journal").join("email-rules.json");
    let (planes, rule) =
        planes_with_email_rule(Effect::Allow, Store::isolated_disk(path.clone())).await;
    let rules = &planes.management.abilities.email_rules;
    let drain = FirstDrain::default();
    let to = ["Reader@example.org".into()];
    let scope = SendScope {
        agent_id: &rule.agent_id,
        mail_account_id: &rule.account.mail_account_id,
        sender: &rule.account.address,
        recipients: &to,
    };
    let deadline = || Instant::now() + BUS_DEADLINE;
    let covered = rules
        .evaluate(
            scope,
            || std::future::ready(Some(rule.computer.clone())),
            &drain,
            deadline(),
        )
        .await
        .unwrap();
    assert!(matches!(
        &covered.path,
        Path::Covered(ids) if ids.as_slice() == std::slice::from_ref(&rule.rule_id)
    ));

    let delivery = revoke_event(UNCHECKED_EVENT, &rule.rule_id, None);
    let mut bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(delivery.clone());
    let gauges = Gauges::default();
    let assert_unconfirmed = |bus: &FakeBus| {
        let state = bus.0.lock().unwrap();
        assert!(state.calls.is_empty());
        assert!(state.confirms.is_empty());
        assert_eq!(state.body.as_ref(), Some(&delivery));
    };
    fail_next_directory_sync(&path);
    assert_eq!(
        read_one(&mut bus, &planes, &gauges).await,
        Err(ReadError::Application),
        "confirmed a visible Mail withdrawal before syncing its directory"
    );
    assert_unconfirmed(&bus);
    assert!(rules.list(None).await.unwrap().is_empty());
    assert_eq!(
        rules
            .with_commit_rules(deadline(), |rules| {
                rules
                    .authorize(scope, &covered, Some(&rule.computer), &drain)
                    .map(drop)
            })
            .await,
        Ok(Err(Refusal::Withdrawn))
    );
    drop(planes);

    let reopened = planes_with_email_store(Store::isolated_disk(path.clone()));
    let rules = &reopened.management.abilities.email_rules;
    assert!(rules.list(None).await.unwrap().is_empty());
    for _ in 0..2 {
        fail_next_directory_sync(&path);
        assert_eq!(
            read_one(&mut bus, &reopened, &gauges).await,
            Err(ReadError::Application),
            "confirmed NotFound before syncing the reopened store's directory"
        );
        assert_unconfirmed(&bus);
    }
    read_one(&mut bus, &reopened, &gauges).await.unwrap();
    {
        let state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "published", "ack"]);
        assert!(state.body.is_none());
        assert_eq!(state.confirms.len(), 1);
        assert_eq!(state.confirms[0]["grant_id"], rule.rule_id);
        assert_eq!(state.confirms[0]["outcome"], "not_found");
    }
    assert!(rules.list(None).await.unwrap().is_empty());
    let evaluation = rules
        .evaluate(
            scope,
            || std::future::ready(Some(rule.computer.clone())),
            &drain,
            deadline(),
        )
        .await
        .unwrap();
    let Path::Review(review) = evaluation.path else {
        panic!("a new Mail send must ask after the standing Allow was withdrawn");
    };
    rules.remove_review(&review).await;
}

#[tokio::test(start_paused = true)]
async fn timestamped_revoke_confirms_removal_even_when_the_request_stamp_is_earlier() {
    let (planes, holder, id) = planes_with_takeover();
    let store = planes.management.agent_grants();
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(
        serde_json::to_vec(&json!({"revoke_id":"rvk_42", "module":"cerebellum",
            "grant_id":id, "requested_at_ms":1_000_000}))
        .unwrap(),
    );
    let gauges = Gauges::default();
    read_one(&mut bus.clone(), &planes, &gauges).await.unwrap();

    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "published", "ack"]);
    assert_eq!(state.confirms[0]["grant_id"], id);
    assert_eq!(state.confirms[0]["outcome"], "revoked");
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
}

#[cfg(unix)]
struct DiskRevoke {
    root: std::path::PathBuf,
    bus: FakeBus,
}

#[cfg(unix)]
impl DiskRevoke {
    fn new() -> Self {
        use crate::agent_grants::{AgentGrantStorage, AgentGrantStoreState, BrowserTarget};

        static NEXT: AtomicU64 = AtomicU64::new(0);
        crate::agent_grants::clear_grant_write_faults();
        let root = std::env::temp_dir().join(format!(
            "grant-revoke-durability-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed),
        ));
        cerebellum_core::private_fs::create_dir(&root).unwrap();
        let bus = FakeBus::default();
        bus.0.lock().unwrap().body = Some(SAMPLE.to_vec());
        let fixture = Self { root, bus };
        fixture
            .storage()
            .save(&AgentGrantStoreState {
                grants: vec![AgentGrant {
                    id: "grt_02".into(),
                    holder: GrantHolder::Head {
                        agent_id: "agent".into(),
                    },
                    subject: GrantSubject::Origin("https://example.org".into()),
                    browser_target: Some(BrowserTarget::AgentProfile),
                    machine_uuid: "machine".into(),
                    granted_at_ms: 1_100_000,
                    expires_at_ms: None,
                    card_ref: Some("fixture-card".into()),
                    max_level: 3,
                    hazards: vec![],
                    team_id: None,
                    designated_requirement: None,
                }],
                ..Default::default()
            })
            .unwrap();
        fixture
    }

    fn storage(&self) -> crate::agent_grants::FilesystemAgentGrantStorage {
        crate::agent_grants::FilesystemAgentGrantStorage::new(self.root.join("agent-grants.json"))
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated())
    }

    fn open(&self) -> Planes {
        self.open_with_drain(FirstDrain::default())
    }

    fn open_with_drain(&self, drain: FirstDrain) -> Planes {
        use crate::agent_grants::AgentGrants;
        use crate::computer_capability::apps::PlatformResolver;
        use crate::management::ManagementPlane;

        let mut store = AgentGrants::open_filesystem(self.storage(), Some("machine".into()));
        store.revoke_drain = drain;
        let mut planes = Planes::new(Arc::new(crate::HealthState::default()));
        planes.management = Arc::new(
            ManagementPlane::new(Arc::new(PlatformResolver::new()))
                .with_agent_grants(Arc::new(store)),
        );
        planes
    }

    fn assert_pending(&self) {
        let state = self.bus.0.lock().unwrap();
        assert!(
            state.calls.is_empty(),
            "published or acked: {:?}",
            state.calls
        );
        assert!(state.body.is_some());
    }

    fn assert_confirmed(&self, outcome: &str) {
        let state = self.bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "published", "ack"]);
        assert_eq!(state.confirms[0]["outcome"], outcome);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn an_identified_unread_removal_is_applied_by_the_next_build() {
    let fixture = DiskRevoke::new();
    let mark_path = fixture.root.join("grant-revokes-unread.json");
    let for_build =
        |revision| FirstDrain::with_marks(mark::Marks::for_test(mark_path.clone(), revision));
    let old = fixture.open_with_drain(for_build("first-reader"));
    let old_drain = &old.management.agent_grants().revoke_drain;
    old_drain.begin();
    fixture.bus.0.lock().unwrap().reject_body = true;
    let gauges = Gauges::default();

    read_one(&mut fixture.bus.clone(), &old, &gauges)
        .await
        .unwrap();
    fixture.assert_pending();
    let mark = std::fs::read(&mark_path).unwrap();
    tokio::time::advance(HEALTH_WAIT + Duration::from_secs(1)).await;
    read_one(&mut fixture.bus.clone(), &old, &gauges)
        .await
        .unwrap();
    fixture.assert_pending();
    assert_eq!(std::fs::read(&mark_path).unwrap(), mark);
    let said = |drain: &FirstDrain| drain.health_message().map(|(_, sentence)| sentence);
    assert_eq!(said(old_drain), Some(Sentence::RemovalNewer));
    drop(old);

    let updated = fixture.open_with_drain(for_build("updated-reader"));
    let store = updated.management.agent_grants();
    assert!(!store.revoke_drain.ready());
    assert_eq!(
        store.live_rows(None, store.now_ms()).unwrap()[0].id,
        "grt_02"
    );
    fixture.bus.0.lock().unwrap().reject_body = false;
    read_one(&mut fixture.bus.clone(), &updated, &gauges)
        .await
        .unwrap();
    fixture.assert_confirmed("revoked");
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
    assert!(!mark_path.exists());
}

#[cfg(unix)]
impl Drop for DiskRevoke {
    fn drop(&mut self) {
        crate::agent_grants::clear_grant_write_faults();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn grant_directory_sync_failure_leaves_revoke_unconfirmed_and_unacked() {
    use crate::agent_grants::fail_next_grant_directory_sync;

    let fixture = DiskRevoke::new();
    let planes = fixture.open();
    let store = planes.management.agent_grants();
    assert_eq!(
        store.live_rows(None, store.now_ms()).unwrap()[0].id,
        "grt_02"
    );
    let gauges = Gauges::default();
    fail_next_grant_directory_sync();
    let result = read_one(&mut fixture.bus.clone(), &planes, &gauges).await;
    assert_eq!(
        result,
        Err(ReadError::Application),
        "the revoke succeeded despite a directory sync failure"
    );
    fixture.assert_pending();
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
    read_one(&mut fixture.bus.clone(), &planes, &gauges)
        .await
        .unwrap();
    fixture.assert_confirmed("not_found");
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn an_unfinished_removal_closes_a_previously_read_queue_to_new_answers() {
    use crate::agent_grants::{fail_next_grant_directory_sync, AgentGrantStoreError};
    use crate::cingulate_client::answer_time::{applying_card, AnswerTime, Raised};

    let fixture = DiskRevoke::new();
    let planes = fixture.open();
    let store = planes.management.agent_grants();
    let mut reader = fixture.bus.clone();
    let gauges = Gauges::default();
    let queued = reader.0.lock().unwrap().body.take();
    store.revoke_drain.begin();
    let read = read_one(&mut reader, &planes, &gauges);
    assert!(tokio::time::timeout(STARTUP_READ_WINDOW * 2, read)
        .await
        .is_err());
    assert!(store.revoke_drain.ready());

    let mut row = store.live_rows(None, store.now_ms()).unwrap().remove(0);
    row.id.clear();
    row.holder = GrantHolder::Head {
        agent_id: "another-agent".into(),
    };
    row.card_ref = Some("new-answer".into());
    row.granted_at_ms = store.now_ms();
    let answer = || {
        applying_card(
            AnswerTime::Answered(row.granted_at_ms),
            None,
            Raised::AfterRemovals(0),
            || store.upsert_app_answer(row.clone(), store.now_ms()),
        )
    };

    reader.0.lock().unwrap().body = queued;
    fail_next_grant_directory_sync();
    assert_eq!(
        read_one(&mut reader, &planes, &gauges).await,
        Err(ReadError::Application)
    );
    fixture.assert_pending();
    assert_eq!(answer(), Err(AgentGrantStoreError::RemovalsUnread));

    read_one(&mut reader, &planes, &gauges).await.unwrap();
    fixture.assert_confirmed("not_found");
    let read = read_one(&mut reader, &planes, &gauges);
    assert!(tokio::time::timeout(STARTUP_READ_WINDOW * 2, read)
        .await
        .is_err());
    assert!(store.revoke_drain.ready());
    assert!(answer().is_ok());
    assert_eq!(
        store.live_rows(None, store.now_ms()).unwrap()[0].card_ref,
        row.card_ref
    );
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn grant_directory_sync_failure_leaves_revoke_unacked_after_reopening_replaced_file() {
    use crate::agent_grants::fail_next_grant_directory_sync;
    use crate::email_rules::DenialCheck;

    let fixture = DiskRevoke::new();
    let original = fixture.open();
    fail_next_grant_directory_sync();
    let first = permissions::revoke(&original, "grt_02", None, DenialCheck::Absent).await;
    drop(original);
    // Narrowing recovery keeps the withdrawal without confirming the failed
    // save. Reopen the store and redeliver the exact same ID.
    let reopened = fixture.open();
    let store = reopened.management.agent_grants();
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
    let gauges = Gauges::default();
    fail_next_grant_directory_sync();
    assert_eq!(
        read_one(&mut fixture.bus.clone(), &reopened, &gauges).await,
        Err(ReadError::Application),
        "NotFound was confirmed without a durable save",
    );
    assert!(first.is_err(), "the original save reported success");
    fixture.assert_pending();

    read_one(&mut fixture.bus.clone(), &reopened, &gauges)
        .await
        .unwrap();
    fixture.assert_confirmed("not_found");
}

#[tokio::test(start_paused = true)]
async fn publish_failure_leaves_the_revoke_unacked_then_redelivery_drains() {
    let (planes, holder, id) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let mut body: Value = serde_json::from_slice(SAMPLE).unwrap();
    body["grant_id"] = json!(id);
    let bus = FakeBus::default();
    {
        let mut state = bus.0.lock().unwrap();
        state.body = Some(serde_json::to_vec(&body).unwrap());
        state.fail_confirm = true;
    }
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::task::yield_now().await;
    {
        let mut state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish"]);
        assert!(state.body.is_some());
        assert!(!store.revoke_drain.ready());
        assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
        state.fail_confirm = false;
    }
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "publish", "published", "ack"]);
    assert_eq!(state.confirms[0]["revoke_id"], "rvk_42");
    assert_eq!(state.confirms[0]["grant_id"], id);
    assert_eq!(state.confirms[0]["outcome"], "not_found");
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
    assert_eq!(gauges.failures.load(Relaxed), 1);
    reader.abort();
}

#[tokio::test(start_paused = true)]
async fn a_removal_that_cannot_be_saved_leaves_the_reader_open_for_the_next_removal() {
    use crate::email_rules::{Effect, Store};
    let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-removals-continue");
    let path = scratch.join("journal").join("email-rules.json");
    let (planes, rule) =
        planes_with_email_rule(Effect::Allow, Store::isolated_disk(path.clone())).await;
    std::fs::remove_file(path).unwrap();
    let first = revoke_event(UNCHECKED_EVENT, &rule.rule_id, None);
    let drain = &planes.management.agent_grants().revoke_drain;
    drain.begin();
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(first.clone());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(gauges.failures.load(Relaxed), 1);
    {
        let mut bus = bus.0.lock().unwrap();
        assert_eq!(bus.body.as_ref(), Some(&first));
        assert!(
            bus.calls.is_empty(),
            "the failed removal was acknowledged or confirmed"
        );
        // The current reader can still receive a delivery, but it would not
        // be possible to open a new reader between these removals.
        bus.attach_refused = true;
    }
    bus.ask("missing-computer-grant", None);
    tokio::time::advance(INITIAL_BACKOFF).await;
    tokio::task::yield_now().await;
    let confirms = bus.confirms();
    assert_eq!(confirms.len(), 1);
    assert_eq!(confirms[0]["grant_id"], "missing-computer-grant");
    reader.abort();
    let _ = reader.await;
}

#[tokio::test(start_paused = true)]
async fn a_long_startup_drain_names_each_reason_earlier_approvals_cannot_count() {
    let drain = FirstDrain::default();
    drain.begin();
    tokio::time::advance(HEALTH_WAIT).await;
    assert_eq!(drain.health_message(), None);
    tokio::time::advance(Duration::from_millis(1)).await;
    let said = || drain.health_message().map(|(_, sentence)| sentence);
    assert_eq!(said(), Some(Sentence::RemovalsStillChecked));
    drain.queue_unavailable.store(true, Relaxed);
    assert_eq!(said(), Some(Sentence::RemovalsUnreachable));
    drain.queue_unavailable.store(false, Relaxed);
    drain.unfinished("failed-removal", Why::NotSaved);
    assert_eq!(said(), Some(Sentence::RemovalNotSaved));
    drain.unapplied(None, 0).unwrap();
    assert_eq!(said(), Some(Sentence::RemovalNewer));
}

#[tokio::test(start_paused = true)]
async fn malformed_revoke_never_makes_the_startup_drain_clean() {
    let (planes, holder, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(b"{corrupt revoke".to_vec());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::time::sleep(STARTUP_WAIT * 2).await;
    assert_eq!(bus.0.lock().unwrap().calls, ["term"]);
    assert_eq!(gauges.invalid.load(Relaxed), 1);
    assert_eq!(gauges.drained.load(Relaxed), 0);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
    // Terminating the corrupt record does not prevent applying later valid revokes.
    bus.0.lock().unwrap().body = Some(SAMPLE.to_vec());
    bus.1.notify_one();
    tokio::task::yield_now().await;
    assert_eq!(
        bus.0.lock().unwrap().calls,
        ["term", "publish", "published", "ack"]
    );
    assert!(!store.revoke_drain.ready());
    reader.abort();
}

#[tokio::test(start_paused = true)]
async fn last_revoke_acked_while_counts_settle_opens_the_drain_without_a_new_delivery() {
    let (planes, holder, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    {
        let mut state = bus.0.lock().unwrap();
        state.body = Some(SAMPLE.to_vec());
        // The immediate check after ack still sees one outstanding delivery.
        state.stale_after_ack = true;
    }
    let reader = tokio::spawn({
        let (bus, planes) = (bus.clone(), planes.clone());
        async move { run(bus, planes, &Gauges::default()).await }
    });
    tokio::task::yield_now().await;
    assert_eq!(bus.0.lock().unwrap().calls, ["publish", "published", "ack"]);
    assert!(!store.revoke_drain.ready());
    let started = tokio::time::Instant::now();
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    assert!(started.elapsed() < STARTUP_WAIT);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    reader.abort();
}

#[tokio::test(start_paused = true)]
async fn ack_failure_retries_a_published_confirmation_and_keeps_startup_gated() {
    let (planes, _, id) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let mut body: Value = serde_json::from_slice(SAMPLE).unwrap();
    body["grant_id"] = json!(id);
    let bus = FakeBus::default();
    {
        let mut state = bus.0.lock().unwrap();
        state.body = Some(serde_json::to_vec(&body).unwrap());
        state.fail_ack = true;
    }
    let reader = tokio::spawn({
        let (bus, planes) = (bus.clone(), planes.clone());
        async move { run(bus, planes, &Gauges::default()).await }
    });
    tokio::task::yield_now().await;
    assert!(!store.revoke_drain.ready());
    {
        let mut state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "published", "ack"]);
        assert!(state.body.is_some());
        state.fail_ack = false;
    }
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    let state = bus.0.lock().unwrap();
    assert_eq!(
        state.calls,
        ["publish", "published", "ack", "publish", "published", "ack"]
    );
    assert_eq!(state.confirms[0]["outcome"], "revoked");
    assert_eq!(state.confirms[1]["outcome"], "not_found");
    reader.abort();
}

pub(crate) fn offline(planes: &Planes) -> tokio::task::JoinHandle<()> {
    startup_bus(planes, false)
}

pub(crate) fn recovering(planes: &Planes) -> tokio::task::JoinHandle<()> {
    startup_bus(planes, true)
}

#[tokio::test(start_paused = true)]
async fn counts_durable_attach_refusals_but_not_shared_connection_failures() {
    let (planes, _, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    bus.set_offline(true);
    bus.0.lock().unwrap().attach_refused = true;
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::time::sleep(INITIAL_BACKOFF / 2).await;
    assert_eq!(gauges.failures.load(Relaxed), 0);
    assert!(!store.revoke_drain.ready());

    bus.set_offline(false);
    tokio::time::sleep(INITIAL_BACKOFF).await;
    assert_eq!(gauges.failures.load(Relaxed), 1);
    assert!(!store.revoke_drain.ready());
    bus.0.lock().unwrap().attach_refused = false;
    store.revoke_drain.wait().await;
    assert!(store.revoke_drain.ready());
    reader.abort();
}

fn startup_bus(planes: &Planes, recover: bool) -> tokio::task::JoinHandle<()> {
    let bus = FakeBus::default();
    bus.set_offline(true);
    planes.management.agent_grants().revoke_drain.begin();
    let planes = planes.clone();
    tokio::spawn(async move {
        let reconnect = async {
            if recover {
                tokio::time::sleep(INITIAL_BACKOFF / 2).await;
                bus.set_offline(false);
            }
        };
        let gauges = Gauges::default();
        tokio::join!(run(bus.clone(), planes, &gauges), reconnect);
    })
}

#[tokio::test(start_paused = true)]
async fn completing_first_drain_unblocks_the_waiter_and_keeps_grants_available() {
    let (planes, holder, _) = planes_with_takeover();
    let store = planes.management.agent_grants();
    let bus = FakeBus::default();
    bus.set_offline(true);
    store.revoke_drain.begin();
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes, &gauges).await }
    });
    tokio::task::yield_now().await;
    let started = tokio::time::Instant::now();
    tokio::join!(store.revoke_drain.wait(), async {
        tokio::time::sleep(INITIAL_BACKOFF / 2).await;
        bus.set_offline(false);
    });
    assert!(started.elapsed() < STARTUP_WAIT);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    let before_outage = gauges.failures.load(Relaxed);
    bus.set_offline(true);
    tokio::task::yield_now().await;
    assert!(gauges.failures.load(Relaxed) > before_outage);
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    reader.abort();
}

/// Take one removal through the feed until it's confirmed, and return what was
/// confirmed. `fleet` asks for a removal on all computers.
pub(crate) async fn confirmed(planes: &Planes, grant_id: &str, fleet: Option<Value>) -> Value {
    let bus = asking_for(grant_id, fleet);
    read_one(&mut bus.clone(), planes, &Gauges::default())
        .await
        .unwrap();
    let mut state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "published", "ack"]);
    state.confirms.remove(0)
}

/// The same removal while it can't be carried out: nobody is told anything, and it
/// comes again.
pub(crate) async fn comes_again(planes: &Planes, grant_id: &str, fleet: Option<Value>) {
    let bus = asking_for(grant_id, fleet);
    let read = read_one(&mut bus.clone(), planes, &Gauges::default()).await;
    assert_eq!(read, Err(ReadError::Application));
    let state = bus.0.lock().unwrap();
    assert!(state.calls.is_empty() && state.confirms.is_empty() && state.body.is_some());
}

/// The same removal while this computer isn't in the group of the permission: it's taken from
/// the queue, and nobody is told anything.
pub(crate) async fn put_aside(planes: &Planes, grant_id: &str, fleet: Option<Value>) {
    let bus = asking_for(grant_id, fleet);
    read_one(&mut bus.clone(), planes, &Gauges::default())
        .await
        .unwrap();
    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["ack"]);
    assert!(state.confirms.is_empty());
}

/// What the reader confirms while nothing is in the queue.
pub(crate) async fn confirmed_by_itself(planes: &Planes) -> Vec<Value> {
    let bus = FakeBus::default();
    let reading = async {
        loop {
            read_one(&mut bus.clone(), planes, &Gauges::default())
                .await
                .unwrap();
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(50), reading).await;
    bus.confirms()
}

/// The reader as it runs in the module, from its start on.
pub(crate) fn running(planes: &Planes) -> (FakeBus, tokio::task::JoinHandle<()>) {
    planes.management.agent_grants().revoke_drain.begin();
    let bus = FakeBus::default();
    let (reads, planes) = (bus.clone(), planes.clone());
    let reader = tokio::spawn(async move { run(reads, planes, &Gauges::default()).await });
    (bus, reader)
}

fn asking_for(grant_id: &str, fleet: Option<Value>) -> FakeBus {
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(event_for(grant_id, fleet));
    bus
}

fn event_for(grant_id: &str, fleet: Option<Value>) -> Vec<u8> {
    let mut event = json!({
        "revoke_id": format!("rvk_{}", fleet.is_some()),
        "module": "cerebellum",
        "grant_id": grant_id,
        "requested_at_ms": 1_900_000_000_000_u64,
    });
    if let Some(fleet) = fleet {
        event["fleet"] = fleet;
    }
    event.to_string().into_bytes()
}

/// The request is dated ahead of this computer's clock, so nothing can be compared with
/// it, and the app that the same Fonso may use goes as well.
#[tokio::test]
async fn a_removal_from_the_queue_takes_an_overlapping_row_that_cant_be_ordered() {
    let (planes, holder, whole) = planes_with_takeover();
    let store = planes.management.agent_grants();
    let app = AgentGrant {
        id: String::new(),
        holder,
        subject: GrantSubject::App("app.one".into()),
        browser_target: None,
        machine_uuid: store.machine_uuid().unwrap().into(),
        granted_at_ms: 1_100_000,
        expires_at_ms: None,
        card_ref: Some("app-card".into()),
        max_level: 4,
        hazards: vec![],
        team_id: None,
        designated_requirement: Some("signed requirement".into()),
    };
    store.upsert(app, store.now_ms()).unwrap();
    let confirmed = confirmed(&planes, &whole, None).await;
    assert_eq!(confirmed["outcome"], "revoked");
    assert_eq!(confirmed["grant_id"], whole);
    assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), []);
}
