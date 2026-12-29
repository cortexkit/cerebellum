use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use super::*;
use crate::agent_grants::{AgentGrant, GrantDemand, GrantHolder, GrantSubject};

// Revoke and confirmation examples from Cingulate's grant-revoke/v1 contract.
const SAMPLE: &[u8] = br#"{"revoke_id": "rvk_42", "module": "cerebellum", "grant_id": "grt_02",
 "granted_at_ms": 1000000, "requested_at_ms": 1500000}"#;
const SAMPLE_CONFIRMATION: &[u8] = br#"{"revoke_id": "rvk_42", "grant_id": "grt_02", "outcome": "revoked", "applied_at_ms": 1500200}"#;

type ObserveConfirmation = Box<dyn Fn(&Confirmation) + Send + Sync>;

#[derive(Default)]
struct BusState {
    reject_body: bool,
    timeout_empty: bool,
    body: Option<Vec<u8>>,
    offline: bool,
    attach_refused: bool,
    fail_confirm: bool,
    fail_ack: bool,
    stale_after_ack: bool,
    stale_counts: usize,
    before_confirm: Option<ObserveConfirmation>,
    calls: Vec<&'static str>,
    confirms: Vec<Value>,
}

#[derive(Clone, Default)]
pub(crate) struct FakeBus(Arc<Mutex<BusState>>, Arc<tokio::sync::Notify>);

impl FakeBus {
    pub(crate) fn set_offline(&self, offline: bool) {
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

    pub(crate) fn calls(&self) -> Vec<&'static str> {
        self.0.lock().unwrap().calls.clone()
    }

    pub(crate) fn report_outstanding_once(&self) {
        self.0.lock().unwrap().stale_counts = 1;
    }

    pub(crate) fn fail_confirmation(&self, fail: bool) {
        self.0.lock().unwrap().fail_confirm = fail;
    }

    pub(crate) fn fail_acknowledgement(&self, fail: bool) {
        self.0.lock().unwrap().fail_ack = fail;
    }

    #[cfg(unix)]
    pub(crate) fn reject_body(&self, reject: bool) {
        self.0.lock().unwrap().reject_body = reject;
    }

    pub(crate) async fn step(&self, stores: Stores<'_>) -> bool {
        read_one(&mut self.clone(), stores, &Gauges::default())
            .await
            .is_ok()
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
            let timeout = self.0.lock().unwrap().timeout_empty;
            if timeout {
                std::future::pending::<()>().await;
            }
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
            if let Some(observe) = &state.before_confirm {
                observe(confirmation);
            }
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

struct Fixture {
    agents: Arc<AgentGrants>,
    mail: email_rules::Store,
    computers: ComputerGrants,
    lease_clock: Arc<SystemClock>,
}

impl Fixture {
    fn with_agents(agents: AgentGrants, mail: email_rules::Store) -> Arc<Self> {
        let lease_clock = Arc::new(SystemClock::new());
        let agents = Arc::new(agents.with_lease_clock(lease_clock.clone()));
        agents.fleet.publish_mail_to(&mail);
        Arc::new(Self {
            computers: ComputerGrants::in_memory().with_agent_grants(Arc::clone(&agents)),
            agents,
            mail,
            lease_clock,
        })
    }

    fn stores(&self) -> Stores<'_> {
        Stores {
            agents: &self.agents,
            mail: &self.mail,
            computers: &self.computers,
            lease_clock: &self.lease_clock,
        }
    }
}

fn fixture_with_takeover() -> (Arc<Fixture>, GrantHolder, String) {
    let planes = fixture_with_email_store(email_rules::Store::default());
    let (holder, id) = allow_takeover(&planes.agents);
    (planes, holder, id)
}

fn allow_takeover(store: &AgentGrants) -> (GrantHolder, String) {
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
    (holder, id)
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
            outcome: RevokeOutcome::Revoked,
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
        outcome: RevokeOutcome::Revoked,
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
    let planes = fixture_with_email_store(Store::isolated_disk(path.clone()));
    let computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
    let rule = planes
        .mail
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
    let drain = &planes.agents.revoke_drain;
    drain.unapplied(None, 0).unwrap();
    let device_reads = std::cell::Cell::new(0);
    let to = ["Reader@example.org".into()];
    let evaluation = planes
        .mail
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
    planes.mail.remove_review(&review).await;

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
        read_one(&mut bus, planes.stores(), &gauges).await,
        Err(ReadError::Application)
    );
    assert_eq!(drain.held_by().as_ref().unwrap().revoke_id, "mail-revoke");
    {
        let state = bus.0.lock().unwrap();
        assert!(state.calls.is_empty());
        assert_eq!(state.body.as_ref(), Some(&delivery));
    }
    std::fs::write(&path, saved).unwrap();
    read_one(&mut bus, planes.stores(), &gauges).await.unwrap();
    assert!(drain.held_by().is_none());
    assert!(planes.mail.list(None).await.unwrap().is_empty());
    {
        let state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "published", "ack"]);
        assert_eq!(state.confirms[0]["outcome"], "revoked");
        assert!(state.body.is_none());
    }
    bus.0.lock().unwrap().body = Some(delivery);
    read_one(&mut bus, planes.stores(), &gauges).await.unwrap();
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

fn fixture_with_email_store(store: email_rules::Store) -> Arc<Fixture> {
    Fixture::with_agents(AgentGrants::in_memory(Some("isolated-plane".into())), store)
}

async fn fixture_with_email_rule(
    effect: crate::email_rules::Effect,
    store: crate::email_rules::Store,
) -> (Arc<Fixture>, crate::email_rules::Rule) {
    use crate::email_rules::{Add, ComputerId, RecipientScope, ReviewedAccount};
    let planes = fixture_with_email_store(store);
    let computer = ComputerId::from_connected_devices_self("a".repeat(32)).unwrap();
    let rule = planes
        .mail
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

    for (malformed, readable) in [(false, false), (true, false), (true, true)] {
        let (planes, rule) =
            fixture_with_email_rule(crate::email_rules::Effect::Allow, Default::default()).await;
        let store = &planes.agents;
        let (holder, _) = allow_takeover(store);
        let admitted = || store.authorize(&holder, GrantDemand::Takeover).is_some();
        let handoffs = &planes.mail.handoffs;
        let outstanding = handoffs.register(
            "agent",
            Signal::default(),
            Some(SendHandoff::for_test(&rule, &[&rule.rule_id])),
        );
        let drain = &planes.agents.revoke_drain;
        let mut bus = FakeBus::default();
        let gauges = Gauges::default();
        if malformed {
            let mut state = bus.0.lock().unwrap();
            state.body = Some(if readable {
                SAMPLE.to_vec()
            } else {
                b"{not a revoke".to_vec()
            });
            state.reject_body = true;
        } else {
            drain.begin();
            assert!(!admitted());
            bus.0.lock().unwrap().timeout_empty = true;
            assert_eq!(
                read_one(&mut bus, planes.stores(), &gauges).await,
                Err(ReadError::Transport)
            );
            assert!(!admitted(), "a count timeout is not an empty queue");
            bus.0.lock().unwrap().timeout_empty = false;
        }
        // Every pass waits again; none may treat its cutoff as settled.
        for _ in 0..2 {
            let pass = read_one(&mut bus, planes.stores(), &gauges);
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), pass).await,
                Ok(Err(ReadError::Application)),
                "the feed went on over an outstanding Send"
            );
            assert!(!drain.ready());
            assert!(!admitted());
            assert_eq!(drain.marks().blocking(), malformed);
            assert_eq!(gauges.drained.load(Relaxed), 0);
            let state = bus.0.lock().unwrap();
            assert!(state.calls.is_empty());
            assert_eq!(state.body.is_some(), malformed);
        }
        drop(outstanding);
        if malformed {
            read_one(&mut bus, planes.stores(), &gauges).await.unwrap();
            let state = bus.0.lock().unwrap();
            if readable {
                assert!(state.calls.is_empty());
                assert_eq!(state.body.as_deref(), Some(SAMPLE));
            } else {
                assert_eq!(state.calls, ["term"]);
            }
            assert!(
                !drain.ready(),
                "a malformed revoke keeps covered sends shut"
            );
            assert!(!admitted());
        } else {
            // The feed then waits for the next event, which never comes.
            let next = read_one(&mut bus, planes.stores(), &gauges);
            assert!(tokio::time::timeout(Duration::from_secs(1), next)
                .await
                .is_err());
            assert!(drain.ready());
            assert_eq!(gauges.drained.load(Relaxed), 1);
            assert!(admitted());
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

async fn apply(stores: Stores<'_>, body: Vec<u8>) -> Value {
    let mut bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(body);
    read_one(&mut bus, stores, &Gauges::default())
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
        outcome: RevokeOutcome::CheckRequired,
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
        let (planes, rule) = fixture_with_email_rule(Effect::Block, Store::default()).await;
        let body = revoke_event(CHECKED_DENY_EVENT, &rule.rule_id, check.clone());
        let confirmation = apply(planes.stores(), body).await;
        assert_eq!(
            confirmation,
            json!({
                "revoke_id":"rvk_1","grant_id":rule.rule_id,"outcome":"check_required",
                "applied_at_ms":confirmation["applied_at_ms"],
            }),
            "check {check:?}"
        );
        assert_eq!(
            planes.mail.list(None).await.unwrap(),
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
        fixture_with_email_rule(Effect::Block, Store::isolated_disk(path.clone())).await;
    let body = revoke_event(CHECKED_DENY_EVENT, &rule.rule_id, Some(json!("device")));

    // An unreadable store neither confirms nor acknowledges the revoke.
    let saved = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let mut bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(body.clone());
    assert_eq!(
        read_one(&mut bus, planes.stores(), &Gauges::default()).await,
        Err(ReadError::Application)
    );
    assert!(bus.0.lock().unwrap().calls.is_empty());
    std::fs::write(&path, saved).unwrap();

    let confirmation = apply(planes.stores(), body).await;
    assert_eq!(confirmation["outcome"], "revoked");
    assert_eq!(confirmation["grant_id"], json!(rule.rule_id));
    assert!(planes.mail.list(None).await.unwrap().is_empty());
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
        let (planes, rule) = fixture_with_email_rule(Effect::Allow, Store::default()).await;
        let body = revoke_event(UNCHECKED_EVENT, &rule.rule_id, check.clone());
        let confirmation = apply(planes.stores(), body).await;
        assert_eq!(confirmation["outcome"], "revoked", "check {check:?}");
        assert!(
            planes.mail.list(None).await.unwrap().is_empty(),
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
        fixture_with_email_rule(Effect::Allow, Store::isolated_disk(path.clone())).await;
    let rules = &planes.mail;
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
        read_one(&mut bus, planes.stores(), &gauges).await,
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

    let reopened = fixture_with_email_store(Store::isolated_disk(path.clone()));
    let rules = &reopened.mail;
    assert!(rules.list(None).await.unwrap().is_empty());
    for _ in 0..2 {
        fail_next_directory_sync(&path);
        assert_eq!(
            read_one(&mut bus, reopened.stores(), &gauges).await,
            Err(ReadError::Application),
            "confirmed NotFound before syncing the reopened store's directory"
        );
        assert_unconfirmed(&bus);
    }
    read_one(&mut bus, reopened.stores(), &gauges)
        .await
        .unwrap();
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
    let (planes, holder, id) = fixture_with_takeover();
    let store = &planes.agents;
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_some());
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(
        serde_json::to_vec(&json!({"revoke_id":"rvk_42", "module":"cerebellum",
            "grant_id":id, "requested_at_ms":1_000_000}))
        .unwrap(),
    );
    let gauges = Gauges::default();
    read_one(&mut bus.clone(), planes.stores(), &gauges)
        .await
        .unwrap();

    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "published", "ack"]);
    assert_eq!(state.confirms[0]["grant_id"], id);
    assert_eq!(state.confirms[0]["outcome"], "revoked");
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
}

#[tokio::test]
async fn delivered_revoke_stops_the_grant_use_without_adding_to_the_confirmation() {
    const NOW: u64 = 1_500_200;
    let agents = AgentGrants::in_memory(Some("machine".into())).with_clock(Arc::new(
        crate::browser_standing_grants::ManualWallClock::at(NOW),
    ));
    let fixture = Fixture::with_agents(agents, email_rules::Store::default());
    let (holder, id) = allow_takeover(&fixture.agents);
    let used = fixture
        .agents
        .authorize(&holder, GrantDemand::Takeover)
        .unwrap();
    let cancel = crate::cancel_handle::CancelHandle::pending();
    let active = tokio::sync::Notify::new();
    let call = crate::grant_enforcement::scope(cancel.clone(), async {
        crate::grant_enforcement::track(&used);
        assert!(fixture.agents.is_in_use(&id));
        assert!(!cancel.is_cancelled());
        active.notify_one();
        cancel.cancelled().await;
        assert!(!crate::grant_enforcement::commit_current());
        assert!(!used.is_live());
    });
    let delivery = async {
        active.notified().await;
        let body = revoke_event(SAMPLE, &id, None);
        let confirmation = apply(fixture.stores(), body).await;
        assert_eq!(
            confirmation,
            json!({
                "revoke_id": "rvk_42", "grant_id": id, "outcome": "revoked", "applied_at_ms": NOW,
            })
        );
    };
    tokio::time::timeout(BUS_DEADLINE, async { tokio::join!(call, delivery) })
        .await
        .expect("the delivered revoke stops the active grant use");
}

#[tokio::test(start_paused = true)]
async fn confirmation_failure_leaves_only_check_required_marked_unread() {
    for (first, replay) in [
        (RevokeOutcome::Revoked, RevokeOutcome::NotFound),
        (RevokeOutcome::NotFound, RevokeOutcome::NotFound),
        (RevokeOutcome::CheckRequired, RevokeOutcome::CheckRequired),
    ] {
        let (fixture, rule) =
            fixture_with_email_rule(email_rules::Effect::Block, Default::default()).await;
        let check_required = first == RevokeOutcome::CheckRequired;
        let grant = match first {
            RevokeOutcome::Revoked => allow_takeover(&fixture.agents).1,
            RevokeOutcome::NotFound => "missing-grant".into(),
            RevokeOutcome::CheckRequired => rule.rule_id.clone(),
        };
        let body = revoke_event(SAMPLE, &grant, None);
        let mut bus = FakeBus::default();
        bus.0.lock().unwrap().body = Some(body.clone());
        bus.0.lock().unwrap().reject_body = true;
        let gauges = Gauges::default();
        read_one(&mut bus, fixture.stores(), &gauges).await.unwrap();
        let drain = &fixture.agents.revoke_drain;
        assert!(drain.marks().blocking());
        drain.unfinished("rvk_42", Why::NotSaved);

        {
            let mut state = bus.0.lock().unwrap();
            state.reject_body = false;
            state.fail_confirm = true;
            state.before_confirm = Some(Box::new({
                let fixture = fixture.clone();
                move |confirmation| {
                    let drain = &fixture.agents.revoke_drain;
                    assert_eq!(confirmation.outcome, first);
                    assert_eq!(drain.marks().blocking(), check_required);
                    assert!(drain.held_by().is_none());
                    assert!(fixture
                        .agents
                        .live_rows(None, fixture.agents.now_ms())
                        .unwrap()
                        .is_empty());
                }
            }));
        }
        assert_eq!(
            read_one(&mut bus, fixture.stores(), &gauges).await,
            Err(ReadError::Transport)
        );
        assert_eq!(drain.marks().blocking(), check_required);
        {
            let mut state = bus.0.lock().unwrap();
            assert_eq!(state.body.as_ref(), Some(&body));
            assert_eq!(state.calls, ["publish"]);
            state.before_confirm = None;
            state.fail_confirm = false;
        }
        read_one(&mut bus, fixture.stores(), &gauges).await.unwrap();
        let state = bus.0.lock().unwrap();
        assert_eq!(state.calls, ["publish", "publish", "published", "ack"]);
        assert_eq!(
            state.confirms[0]["outcome"],
            serde_json::to_value(replay).unwrap()
        );
        assert!(state.body.is_none());
        assert_eq!(drain.marks().blocking(), check_required);
    }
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

    fn open(&self) -> Arc<Fixture> {
        self.open_with_drain(FirstDrain::default())
    }

    fn open_with_drain(&self, drain: FirstDrain) -> Arc<Fixture> {
        let mut store = AgentGrants::open_filesystem(self.storage(), Some("machine".into()));
        store.revoke_drain = drain;
        Fixture::with_agents(store, email_rules::Store::default())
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
    let old_drain = &old.agents.revoke_drain;
    old_drain.begin();
    fixture.bus.0.lock().unwrap().reject_body = true;
    let gauges = Gauges::default();

    read_one(&mut fixture.bus.clone(), old.stores(), &gauges)
        .await
        .unwrap();
    fixture.assert_pending();
    let mark = std::fs::read(&mark_path).unwrap();
    tokio::time::advance(HEALTH_WAIT + Duration::from_secs(1)).await;
    read_one(&mut fixture.bus.clone(), old.stores(), &gauges)
        .await
        .unwrap();
    fixture.assert_pending();
    assert_eq!(std::fs::read(&mark_path).unwrap(), mark);
    let said = |drain: &FirstDrain| drain.health_message().map(|(_, sentence)| sentence);
    assert_eq!(said(old_drain), Some(Sentence::RemovalNewer));
    drop(old);

    let updated = fixture.open_with_drain(for_build("updated-reader"));
    let store = &updated.agents;
    assert!(!store.revoke_drain.ready());
    assert_eq!(
        store.live_rows(None, store.now_ms()).unwrap()[0].id,
        "grt_02"
    );
    fixture.bus.0.lock().unwrap().reject_body = false;
    read_one(&mut fixture.bus.clone(), updated.stores(), &gauges)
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
pub(crate) fn isolated_disk_drain(path: std::path::PathBuf) -> FirstDrain {
    FirstDrain::with_marks(mark::Marks::for_test(path, "fixture-reader"))
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn ordinary_revoke_cannot_finish_until_its_unread_mark_is_cleared() {
    let fixture = DiskRevoke::new();
    let mark_path = fixture.root.join("grant-revokes-unread.json");
    let stores = fixture.open_with_drain(isolated_disk_drain(mark_path.clone()));
    let drain = &stores.agents.revoke_drain;
    let bus = &fixture.bus;
    bus.reject_body(true);
    assert!(bus.step(stores.stores()).await);
    drain.unfinished("rvk_42", Why::NotSaved);
    let saved_path = mark_path.with_extension("saved");
    std::fs::rename(&mark_path, &saved_path).unwrap();
    cerebellum_core::private_fs::create_dir(&mark_path).unwrap();

    bus.reject_body(false);
    assert!(!bus.step(stores.stores()).await);
    fixture.assert_pending();
    assert!(stores
        .agents
        .live_rows(None, stores.agents.now_ms())
        .unwrap()
        .is_empty());
    assert!(drain.marks().blocking());
    assert_eq!(drain.held_by().as_ref().unwrap().revoke_id, "rvk_42");

    std::fs::remove_dir(&mark_path).unwrap();
    std::fs::rename(&saved_path, &mark_path).unwrap();
    assert!(bus.step(stores.stores()).await);
    assert!(!mark_path.exists());
    assert!(drain.held_by().is_none());
    fixture.assert_confirmed("not_found");
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn grant_directory_sync_failure_leaves_revoke_unconfirmed_and_unacked() {
    use crate::agent_grants::fail_next_grant_directory_sync;

    let fixture = DiskRevoke::new();
    let planes = fixture.open();
    let store = &planes.agents;
    assert_eq!(
        store.live_rows(None, store.now_ms()).unwrap()[0].id,
        "grt_02"
    );
    let gauges = Gauges::default();
    fail_next_grant_directory_sync();
    let result = read_one(&mut fixture.bus.clone(), planes.stores(), &gauges).await;
    assert_eq!(
        result,
        Err(ReadError::Application),
        "the revoke succeeded despite a directory sync failure"
    );
    fixture.assert_pending();
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
    read_one(&mut fixture.bus.clone(), planes.stores(), &gauges)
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
    let store = &planes.agents;
    let mut reader = fixture.bus.clone();
    let gauges = Gauges::default();
    let queued = reader.0.lock().unwrap().body.take();
    store.revoke_drain.begin();
    let read = read_one(&mut reader, planes.stores(), &gauges);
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
        read_one(&mut reader, planes.stores(), &gauges).await,
        Err(ReadError::Application)
    );
    fixture.assert_pending();
    assert_eq!(answer(), Err(AgentGrantStoreError::RemovalsUnread));

    read_one(&mut reader, planes.stores(), &gauges)
        .await
        .unwrap();
    fixture.assert_confirmed("not_found");
    let read = read_one(&mut reader, planes.stores(), &gauges);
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

    let fixture = DiskRevoke::new();
    let original = fixture.open();
    fail_next_grant_directory_sync();
    let stores = original.stores();
    let first = revoke(
        stores.agents,
        stores.mail,
        stores.computers,
        stores.lease_clock,
        "grt_02",
        None,
        email_rules::DenialCheck::Absent,
    )
    .await;
    drop(original);
    // Narrowing recovery keeps the withdrawal without confirming the failed
    // save. Reopen the store and redeliver the exact same ID.
    let reopened = fixture.open();
    let store = &reopened.agents;
    assert!(store.live_rows(None, store.now_ms()).unwrap().is_empty());
    let gauges = Gauges::default();
    fail_next_grant_directory_sync();
    assert_eq!(
        read_one(&mut fixture.bus.clone(), reopened.stores(), &gauges).await,
        Err(ReadError::Application),
        "NotFound was confirmed without a durable save",
    );
    assert!(first.is_err(), "the original save reported success");
    fixture.assert_pending();

    read_one(&mut fixture.bus.clone(), reopened.stores(), &gauges)
        .await
        .unwrap();
    fixture.assert_confirmed("not_found");
}

#[tokio::test(start_paused = true)]
async fn publish_failure_leaves_the_revoke_unacked_then_redelivery_drains() {
    let (planes, holder, id) = fixture_with_takeover();
    let store = &planes.agents;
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
        async move { run(bus, planes.stores(), &gauges).await }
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
        fixture_with_email_rule(Effect::Allow, Store::isolated_disk(path.clone())).await;
    std::fs::remove_file(path).unwrap();
    let first = revoke_event(UNCHECKED_EVENT, &rule.rule_id, None);
    let drain = &planes.agents.revoke_drain;
    drain.begin();
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(first.clone());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes.stores(), &gauges).await }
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
    let (planes, holder, _) = fixture_with_takeover();
    let store = &planes.agents;
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    bus.0.lock().unwrap().body = Some(b"{corrupt revoke".to_vec());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes.stores(), &gauges).await }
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
    let (planes, holder, _) = fixture_with_takeover();
    let store = &planes.agents;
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
        async move { run(bus, planes.stores(), &Gauges::default()).await }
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
    let (planes, _, id) = fixture_with_takeover();
    let store = &planes.agents;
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
        async move { run(bus, planes.stores(), &Gauges::default()).await }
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

#[tokio::test(start_paused = true)]
async fn counts_durable_attach_refusals_but_not_shared_connection_failures() {
    let (planes, _, _) = fixture_with_takeover();
    let store = &planes.agents;
    store.revoke_drain.begin();
    let bus = FakeBus::default();
    bus.set_offline(true);
    bus.0.lock().unwrap().attach_refused = true;
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes.stores(), &gauges).await }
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

pub(crate) async fn run_fake(bus: FakeBus, stores: Stores<'_>, recover: bool) {
    let reconnect = async {
        if recover {
            tokio::time::sleep(INITIAL_BACKOFF / 2).await;
            bus.set_offline(false);
        }
    };
    let gauges = Gauges::default();
    tokio::join!(run(bus.clone(), stores, &gauges), reconnect);
}

#[tokio::test(start_paused = true)]
async fn completing_first_drain_unblocks_the_waiter_and_keeps_grants_available() {
    let (planes, holder, _) = fixture_with_takeover();
    let store = &planes.agents;
    let bus = FakeBus::default();
    bus.set_offline(true);
    store.revoke_drain.begin();
    assert!(store.authorize(&holder, GrantDemand::Takeover).is_none());
    let gauges = Arc::new(Gauges::default());
    let reader = tokio::spawn({
        let (bus, planes, gauges) = (bus.clone(), planes.clone(), gauges.clone());
        async move { run(bus, planes.stores(), &gauges).await }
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
pub(crate) async fn confirmed(stores: Stores<'_>, grant_id: &str, fleet: Option<Value>) -> Value {
    let bus = asking_for(grant_id, fleet);
    read_one(&mut bus.clone(), stores, &Gauges::default())
        .await
        .unwrap();
    let mut state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["publish", "published", "ack"]);
    state.confirms.remove(0)
}

/// The same removal while it can't be carried out: nobody is told anything, and it
/// comes again.
pub(crate) async fn comes_again(stores: Stores<'_>, grant_id: &str, fleet: Option<Value>) {
    let bus = asking_for(grant_id, fleet);
    let read = read_one(&mut bus.clone(), stores, &Gauges::default()).await;
    assert_eq!(read, Err(ReadError::Application));
    let state = bus.0.lock().unwrap();
    assert!(state.calls.is_empty() && state.confirms.is_empty() && state.body.is_some());
}

/// The same removal while this computer isn't in the group of the permission: it's taken from
/// the queue, and nobody is told anything.
pub(crate) async fn put_aside(stores: Stores<'_>, grant_id: &str, fleet: Option<Value>) {
    let bus = asking_for(grant_id, fleet);
    read_one(&mut bus.clone(), stores, &Gauges::default())
        .await
        .unwrap();
    let state = bus.0.lock().unwrap();
    assert_eq!(state.calls, ["ack"]);
    assert!(state.confirms.is_empty());
}

/// What the reader confirms while nothing is in the queue.
pub(crate) async fn confirmed_by_itself(stores: Stores<'_>) -> Vec<Value> {
    let bus = FakeBus::default();
    let reading = async {
        loop {
            read_one(&mut bus.clone(), stores, &Gauges::default())
                .await
                .unwrap();
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(50), reading).await;
    bus.confirms()
}

/// Report an empty queue with no outstanding sends in an isolated consent fixture.
pub(crate) async fn read_empty_queue(store: &AgentGrants) {
    read_queue(
        &mut FakeBus::default(),
        &store.revoke_drain,
        &Registry::default(),
        || store.now_ms(),
        &Gauges::default(),
    )
    .await
    .unwrap();
    assert!(store.revoke_drain.ready());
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
    let (planes, holder, whole) = fixture_with_takeover();
    let store = &planes.agents;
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
    let confirmed = confirmed(planes.stores(), &whole, None).await;
    assert_eq!(confirmed["outcome"], "revoked");
    assert_eq!(confirmed["grant_id"], whole);
    assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), []);
}
