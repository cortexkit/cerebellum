use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Mutex,
};
use std::time::Duration;

use subc_protocol::{peer::OperatorApp, BindIdentity, FrameType, Principal, RouteTarget};
use tokio::sync::Notify;

use crate::test_support::HANG_GUARD;

use super::{accounts::MailAccount, *};

const CHANNEL: u16 = 19;
const EPOCH: u32 = 1;
pub(crate) const AGENT: &str = "settings-agent";
pub(crate) const SELF_ID: &str = "11111111111111111111111111111111";
const REVIEWED: &str = "Alias@example.org";

pub(crate) struct Setup {
    pub(crate) planes: Planes,
    accounts: Arc<Mutex<Result<Vec<MailAccount>, &'static str>>>,
    reads: Arc<AtomicUsize>,
    /// For each reading, whether macOS was allowed to ask the person.
    may_ask: Arc<Mutex<Vec<bool>>>,
}

impl Setup {
    fn new(reviewed: Option<bool>, computer: bool) -> Self {
        let planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
        Self::on(planes, reviewed, computer)
    }

    /// The page of a module that a test has set up. `planes` may have no clone, because
    /// Mail's accounts are put into it here.
    pub(crate) fn on(mut planes: Planes, reviewed: Option<bool>, computer: bool) -> Self {
        let accounts = Arc::new(Mutex::new(Ok(vec![account(
            "a",
            true,
            &["unselected@example.org", REVIEWED, "not an address"],
        )])));
        let reads = Arc::new(AtomicUsize::new(0));
        let may_ask = Arc::<Mutex<Vec<bool>>>::default();
        Arc::get_mut(&mut planes.management).unwrap().email_fixture = Fixture {
            reviewed,
            self_now: Default::default(),
            self_id: computer.then(|| {
                email_rules::ComputerId::from_connected_devices_self(SELF_ID.into()).unwrap()
            }),
            read: Some(Arc::new({
                let (accounts, reads) = (accounts.clone(), reads.clone());
                let asked = may_ask.clone();
                move |may_ask| {
                    reads.fetch_add(1, Ordering::SeqCst);
                    asked.lock().unwrap().push(may_ask);
                    let result = accounts.lock().unwrap().clone();
                    Box::pin(async move { result })
                }
            })),
        };
        planes.routes.insert(CHANNEL, EPOCH, desktop());
        Self {
            planes,
            accounts,
            reads,
            may_ask,
        }
    }

    pub(crate) async fn start(&self, writer: &mpsc::Sender<Frame>, method: &str, params: Value) {
        crate::handle_frame(
            frame(
                FrameType::Request,
                CHANNEL,
                EPOCH,
                7,
                json!({"method":method,"params":params}),
            ),
            writer,
            &self.planes,
        )
        .await
        .unwrap();
    }

    /// What Mail has now: the id of each account, whether it's switched on, and its
    /// addresses.
    pub(crate) fn has_accounts(&self, accounts: &[(&str, bool, &[&str])]) {
        let accounts = accounts.iter();
        let accounts = accounts.map(|(id, enabled, addresses)| account(id, *enabled, addresses));
        *self.accounts.lock().unwrap() = Ok(accounts.collect());
    }

    pub(crate) async fn save(&self, params: Value) -> Value {
        self.call(RULES_ADD, params).await
    }

    /// Save an "Always allow" of this computer. The person confirms it.
    pub(crate) async fn save_after_the_question(&self, params: Value) -> Value {
        let (writer, mut outgoing) = mpsc::channel(8);
        self.start(&writer, RULES_ADD, params).await;
        self.approve(confirmation(&mut outgoing).await);
        reply(&mut outgoing).await
    }

    /// Save a rule in place of a "Don't allow" of this computer. The person confirms it.
    pub(crate) async fn save_over_a_no(&self, params: Value) -> Value {
        self.answer_over_a_no(params, true).await
    }

    /// The same, but the person can say no to the question. It comes exactly once.
    pub(crate) async fn answer_over_a_no(&self, params: Value, yes: bool) -> Value {
        let (writer, mut outgoing) = mpsc::channel(8);
        self.start(&writer, RULES_ADD, params).await;
        let question = unblock_confirmation(&mut outgoing).await;
        if yes {
            self.approve(question);
        } else {
            let declined = json!({"code":"operator_declined","message":"refused"});
            self.answer(question, FrameType::Error, declined);
        }
        let reply = reply(&mut outgoing).await;
        assert!(outgoing.try_recv().is_err());
        reply
    }

    /// Take back the request that `start` has made.
    pub(crate) async fn cancel(&self, writer: &mpsc::Sender<Frame>) {
        let cancel = frame(FrameType::Cancel, CHANNEL, EPOCH, 7, Value::Null);
        crate::handle_frame(cancel, writer, &self.planes)
            .await
            .unwrap();
    }

    pub(crate) async fn nothing_runs(&self) {
        tokio::time::timeout(HANG_GUARD, async {
            while self.planes.health.oldest_in_flight_instant().is_some() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    /// How often Mail's accounts were read.
    pub(crate) fn times_read(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// Connected Devices says from now on that this is that computer.
    pub(crate) fn is_computer(&self, id: &str) {
        let id = email_rules::ComputerId::from_connected_devices_self(id.into()).unwrap();
        *self
            .planes
            .management
            .email_fixture
            .self_now
            .lock()
            .unwrap() = Some(Some(id));
    }

    /// The answer, without any question to the person before it.
    pub(crate) async fn call(&self, method: &str, params: Value) -> Value {
        let (writer, mut outgoing) = mpsc::channel(8);
        self.start(&writer, method, params).await;
        let value = reply(&mut outgoing).await;
        assert!(outgoing.try_recv().is_err());
        value
    }

    async fn rows(&self) -> Vec<email_rules::Rule> {
        self.planes
            .management
            .email_rules
            .list(Some(AGENT))
            .await
            .unwrap()
    }

    async fn seed(&self) -> Value {
        self.call(RULES_ADD, add("block")).await["result"]["rules"][0].clone()
    }

    fn answer(&self, corr: u64, ty: FrameType, answer: Value) {
        assert!(crate::deliver_control_reply(
            &frame(ty, 0, 0, corr, answer),
            &self.planes
        ));
    }

    fn approve(&self, corr: u64) {
        self.answer(
            corr,
            FrameType::Response,
            json!({"op":"operator.confirm","outcome":"confirmed"}),
        );
    }
}

fn facts(principal: Principal) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &BindIdentity::new("test", "settings"),
        Some(principal),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}

fn reserved(module: &str) -> AcceptedBindFacts {
    facts(Principal::Reserved {
        module_id: module.into(),
    })
}

/// A paired device as Connected Devices binds it: the carrier principal plus
/// the device kind the daemon classified.
fn paired(device: cerebellum_core::identity::PairedDevice) -> AcceptedBindFacts {
    let mut facts = reserved(cerebellum_core::identity::PAIRED_DEVICE_CARRIER);
    facts.paired_device = Some(device);
    facts
}

fn desktop() -> AcceptedBindFacts {
    let mut facts = facts(Principal::Direct);
    facts.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    facts
}

fn account(id: &str, enabled: bool, addresses: &[&str]) -> MailAccount {
    MailAccount {
        mail_account_id: id.into(),
        enabled,
        addresses: addresses.iter().map(|address| (*address).into()).collect(),
    }
}

fn add(effect: &str) -> Value {
    json!({"agent_id":AGENT,"accounts":[{"mail_account_id":"a","addresses":[REVIEWED]}],
        "recipients":{"kind":"exact","value":"right@example.net"},"effect":effect})
}

fn frame(ty: FrameType, channel: u16, epoch: u32, corr: u64, body: Value) -> Frame {
    Frame::build(
        ty,
        crate::control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .unwrap()
}

async fn recv(outgoing: &mut mpsc::Receiver<Frame>) -> Frame {
    tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap()
}

async fn reply(outgoing: &mut mpsc::Receiver<Frame>) -> Value {
    let f = recv(outgoing).await;
    assert_eq!(
        (f.header.ty, f.header.channel, f.header.epoch, f.header.corr),
        (FrameType::Response, CHANNEL, EPOCH, 7)
    );
    serde_json::from_slice(&f.body).unwrap()
}

async fn confirmation(outgoing: &mut mpsc::Receiver<Frame>) -> u64 {
    confirmation_request(
        outgoing,
        json!({
            "op":"operator.confirm", "summary":"Change Apple Mail sending permissions for this Fonso",
            "route_channel":CHANNEL, "route_epoch":EPOCH
        }),
    )
    .await
}

/// The device check for a save that removes a Block rule: the permissions/v1
/// denial summary and the operation the daemon never confirms on its own.
async fn unblock_confirmation(outgoing: &mut mpsc::Receiver<Frame>) -> u64 {
    confirmation_request(
        outgoing,
        json!({
            "op":"operator.confirm",
            "summary":"Remove the \"Don't allow\" rule \"Block email from this account\" in Browser and Computer Use",
            "route_channel":CHANNEL, "route_epoch":EPOCH,
            "kind":"operation", "operation":"permissions.unblock"
        }),
    )
    .await
}

async fn confirmation_request(outgoing: &mut mpsc::Receiver<Frame>, expected: Value) -> u64 {
    let f = recv(outgoing).await;
    assert_eq!(
        (f.header.ty, f.header.channel, f.header.epoch),
        (FrameType::Request, 0, 0)
    );
    assert_eq!(serde_json::from_slice::<Value>(&f.body).unwrap(), expected);
    f.header.corr
}

#[tokio::test]
async fn only_desktops_and_production_phones_can_list_or_add() {
    let f = Setup::new(Some(true), true);
    let simulated = paired(cerebellum_core::identity::PairedDevice::UnprovenPhone);
    let mut agent = desktop();
    agent.acts_as_agent = true;
    let mut flow = desktop();
    flow.flow_id = Some("flow".into());
    for denied in [
        simulated,
        reserved("prefrontal"),
        facts(Principal::Direct),
        agent,
        flow,
    ] {
        f.planes.routes.insert(CHANNEL, EPOCH, denied);
        for (method, params) in [
            (SENDERS_LIST, json!({"agent_id":AGENT})),
            (RULES_ADD, add("block")),
            (RULES_PREPARE, add("allow")),
        ] {
            assert_eq!(
                f.call(method, params).await,
                refusal("operator_authority_required")
            );
        }
    }
    assert_eq!(f.reads.load(Ordering::SeqCst), 0);
    assert!(f.rows().await.is_empty());

    let phone = paired(cerebellum_core::identity::PairedDevice::ProductionPhone);
    // A paired Alfonso app on another computer may change access like the
    // local Desktop, as for abilities.
    let app = paired(cerebellum_core::identity::PairedDevice::App);
    for admitted in [desktop(), phone, app] {
        f.planes.routes.insert(CHANNEL, EPOCH, admitted);
        assert_eq!(
            f.call(SENDERS_LIST, json!({"agent_id":AGENT})).await,
            json!({"result":{"accounts":[
                {"mail_account_id":"a","enabled":true,"addresses":["unselected@example.org", REVIEWED]}
            ]}})
        );
        let row = f.seed().await;
        assert_eq!(row["computer"], SELF_ID);
        assert_eq!(
            row["account"],
            json!({"mail_account_id":"a","address":REVIEWED})
        );
        assert_eq!(row["from"], json!([REVIEWED]));
        assert_eq!(row["effect"], "block");
    }
    // Two Mail reads per admitted caller: the list and the seeded add.
    assert_eq!(f.reads.load(Ordering::SeqCst), 6);
}

/// The page reads the senders by itself when it opens. On a phone nobody may sit at the
/// computer that macOS would ask on.
#[tokio::test]
async fn only_the_desktop_app_here_lets_the_list_of_senders_make_macos_ask() {
    use cerebellum_core::identity::PairedDevice;

    let f = Setup::new(Some(true), true);
    for (caller, may_ask) in [
        (desktop(), true),
        (paired(PairedDevice::ProductionPhone), false),
        (paired(PairedDevice::App), false),
    ] {
        f.planes.routes.insert(CHANNEL, EPOCH, caller);
        f.call(SENDERS_LIST, json!({"agent_id":AGENT})).await;
        assert_eq!(*f.may_ask.lock().unwrap(), [may_ask]);
        f.may_ask.lock().unwrap().clear();
    }
    // What macOS answers when it may not ask.
    *f.accounts.lock().unwrap() = Err("automation_permission_required");
    assert_eq!(
        f.call(SENDERS_LIST, json!({"agent_id":AGENT})).await,
        refusal("automation_permission_required")
    );
}

/// The person can save a rule on a phone while nobody sits at the computer.
#[tokio::test]
async fn only_the_desktop_app_here_lets_the_save_of_a_rule_make_macos_ask() {
    use cerebellum_core::identity::PairedDevice;

    let f = Setup::new(Some(true), true);
    for (caller, may_ask) in [
        (desktop(), true),
        (paired(PairedDevice::ProductionPhone), false),
        (paired(PairedDevice::App), false),
    ] {
        f.planes.routes.insert(CHANNEL, EPOCH, caller);
        f.seed().await;
        f.call(RULES_PREPARE, add("allow")).await;
        assert_eq!(*f.may_ask.lock().unwrap(), [may_ask; 2]);
        f.may_ask.lock().unwrap().clear();
    }
    let before = f.rows().await;
    *f.accounts.lock().unwrap() = Err("automation_permission_required");
    assert_eq!(
        f.call(RULES_ADD, add("block")).await,
        refusal("automation_permission_required")
    );
    assert_eq!(f.rows().await, before);
}

#[tokio::test]
async fn unreviewed_build_refuses_without_reading_mail() {
    let f = Setup::new(None, true);
    if !cfg!(all(target_os = "macos", app_commands_reviewed)) {
        assert_eq!(
            f.call(SENDERS_LIST, json!({"agent_id":AGENT})).await,
            refusal("route_not_reviewed")
        );
        assert_eq!(
            f.call(RULES_ADD, add("block")).await,
            refusal("route_not_reviewed")
        );
        assert_eq!(
            f.call(RULES_PREPARE, add("allow")).await,
            refusal("route_not_reviewed")
        );
        assert_eq!(f.reads.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn malformed_structure_public_domain_and_computer_checks_precede_mail() {
    let f = Setup::new(Some(true), false);
    let mut params = add("allow");
    params["all_enabled"] = json!(true);
    params["accounts"] = json!([]);
    assert_eq!(
        f.call(RULES_ADD, params.clone()).await,
        ability_access::invalid("/all_enabled", "unknown_field")
    );
    params.as_object_mut().unwrap().remove("all_enabled");
    params["effect"] = json!("other");
    assert_eq!(
        f.call(RULES_ADD, params).await,
        ability_access::invalid("/effect", "invalid_value")
    );

    for accounts in [
        json!([]),
        json!([{"mail_account_id":"a","addresses":[]}]),
        json!([{"mail_account_id":"a","addresses":[REVIEWED]}, {"mail_account_id":"a","addresses":["different@example.org"]}]),
        json!([{"mail_account_id":"a","addresses":[REVIEWED]}, {"mail_account_id":"b","addresses":["Alias@EXAMPLE.ORG"]}]),
    ] {
        let mut params = add("allow");
        params["accounts"] = accounts;
        params["recipients"] = json!({"kind":"domain","value":"gmail.com"});
        assert_eq!(f.call(RULES_ADD, params).await, refusal("accounts_invalid"));
    }
    for (recipients, outcome) in [
        (json!({"kind":"domain","value":""}), "recipients_invalid"),
        (
            json!({"kind":"anyone","value":"unexpected"}),
            "recipients_invalid",
        ),
        (
            json!({"kind":"domain","value":"mail.GMAIL.com"}),
            "domain_public",
        ),
        (json!({"kind":"anyone"}), "computer_unknown"),
    ] {
        let mut params = add("allow");
        params["recipients"] = recipients;
        assert_eq!(f.call(RULES_ADD, params).await, refusal(outcome));
    }
    assert_eq!(f.reads.load(Ordering::SeqCst), 0);
    assert!(f.rows().await.is_empty());
}

#[tokio::test]
async fn mail_read_failures_are_not_empty_successes() {
    let f = Setup::new(Some(true), true);
    for outcome in [
        "mail_not_running",
        "mail_failed",
        "mail_identity_refused",
        "automation_permission_required",
    ] {
        *f.accounts.lock().unwrap() = Err(outcome);
        let expected = if outcome == "automation_permission_required" {
            json!({"outcome":outcome,"message":"Alfonso needs permission to control Mail. If macOS asks, choose Allow. Otherwise, check System Settings → Privacy & Security → Automation. If Mail is listed under Browser and Computer Use or ck-cerebellum, turn it on."})
        } else {
            json!({"outcome":outcome})
        };
        assert_eq!(
            f.call(SENDERS_LIST, json!({"agent_id":AGENT})).await,
            expected
        );
        assert_eq!(f.call(RULES_ADD, add("allow")).await, expected);
    }
    assert_eq!(f.reads.load(Ordering::SeqCst), 8);
    assert!(f.rows().await.is_empty());
}

mod recordings;
mod saves;
#[cfg(app_commands_reviewed)]
mod withdrawals;
