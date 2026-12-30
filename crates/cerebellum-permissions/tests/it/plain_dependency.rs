//! What the rules decide in a program: this crate as an ordinary dependency, so
//! without its own `cfg(test)` and without the fixtures that the tests of another
//! crate can ask for. Two rules are written once for Windows and tests and once for
//! macOS and Linux, and every other test sees the Windows form of them.
//!
//! No card is answered with yes here. On Linux a yes can switch on the desktop's
//! accessibility setting, and outside a test build that is the real desktop.

use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cerebellum_core::clock::SystemClock;
use cerebellum_core::dispatch::{DispatchTimingState, InFlightGuard};
use cerebellum_permissions::agent_grants::{
    AgentGrant, AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, AgentGrants,
    GrantHolder, GrantSubject, InMemoryAgentGrantStorage, LegacyGrantSource,
};
use cerebellum_permissions::cancel_handle::CancelHandle;
use cerebellum_permissions::cingulate_client::desk::{ConsentDesk, FileRegistryStore};
use cerebellum_permissions::cingulate_client::features::CingulateFeatures;
use cerebellum_permissions::cingulate_client::live_call::{LiveCall, NotLive};
use cerebellum_permissions::cingulate_client::route::{
    BoxFuture, CallError, CingulateOpener, CingulateRoute,
};
use cerebellum_permissions::cingulate_client::wire;
use cerebellum_permissions::computer_grants::{
    AlwaysOpenRoute, AppCode, AppIdentity, AppIdentityUnreadable, ComputerGrants, ConsentContext,
    ConsentRefusal, GrantCaller, GrantNeed, QuestionCarrier,
};
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
use subc_protocol::Principal;

const COMPUTER: &str = "this-computer";
const EDITOR: &str = "com.example.Editor";
const PAINTER: &str = "com.example.Painter";

/// A running program, signed by the named team.
struct SignedBy(&'static str);

impl SignedBy {
    fn requirement(&self) -> String {
        format!("certificate leaf[subject.OU] = \"{}\"", self.0)
    }
}

impl AppCode for SignedBy {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Ok(AppIdentity {
            team_id: Some(self.0.to_owned()),
            designated_requirement: self.requirement(),
            ad_hoc: false,
            apple_anchored: false,
        })
    }

    fn satisfies(&self, designated_requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(designated_requirement == self.requirement())
    }
}

fn app(bundle: &str, team: &'static str) -> GrantNeed {
    GrantNeed::App {
        bundle_identity: bundle.to_owned(),
        display_name: bundle.rsplit('.').next().unwrap().to_owned(),
        code: Arc::new(SignedBy(team)),
    }
}

fn caller(agent: &str) -> GrantCaller {
    GrantCaller::new(format!("conversation of {agent}"), agent.to_owned(), true)
}

struct NothingOlder;

impl LegacyGrantSource for NothingOlder {
    fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
        Ok(AgentGrantStoreState::default())
    }
}

/// The grants of a computer on which the agent `ada` has this one lasting yes.
fn ada_may_use(subject: GrantSubject) -> Arc<ComputerGrants> {
    let requirement = matches!(subject, GrantSubject::App(_)).then(|| SignedBy("A").requirement());
    let storage = InMemoryAgentGrantStorage::default();
    storage
        .save(&AgentGrantStoreState {
            grants: vec![AgentGrant {
                id: "a-lasting-yes".to_owned(),
                holder: GrantHolder::Head {
                    agent_id: "ada".to_owned(),
                },
                subject,
                browser_target: None,
                machine_uuid: COMPUTER.to_owned(),
                granted_at_ms: 1,
                expires_at_ms: None,
                card_ref: Some("a-card".to_owned()),
                max_level: 4,
                hazards: Vec::new(),
                team_id: requirement.is_some().then(|| "A".to_owned()),
                designated_requirement: requirement,
            }],
            ..AgentGrantStoreState::default()
        })
        .unwrap();
    let grants = AgentGrants::open(Arc::new(storage), &NothingOlder, Some(COMPUTER.to_owned()))
        .with_lease_clock(Arc::new(SystemClock::new()));
    Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(grants)))
}

/// Whether a call that can ask nobody may use the app.
async fn admitted(grants: &Arc<ComputerGrants>, agent: &str, need: &GrantNeed) -> bool {
    let context = ConsentContext::without_carrier(caller(agent));
    let admitted = grants
        .require(need, &context, &CancelHandle::pending())
        .await
        .is_ok_and(|admission| admission.commit());
    assert_eq!(admitted, grants.holds(&context.caller, need));
    admitted
}

#[tokio::test]
async fn a_yes_for_the_whole_computer_covers_an_app_it_never_named() {
    let grants = ada_may_use(GrantSubject::WholeComputer);
    for need in [app(EDITOR, "A"), app(PAINTER, "B")] {
        assert!(admitted(&grants, "ada", &need).await, "{need:?}");
        assert!(!admitted(&grants, "bob", &need).await, "{need:?}");
    }
}

#[tokio::test]
async fn a_yes_for_one_app_covers_no_other_app_and_no_other_signer() {
    let grants = ada_may_use(GrantSubject::App(EDITOR.to_owned()));
    assert!(admitted(&grants, "ada", &app(EDITOR, "A")).await);
    for (agent, need) in [
        ("ada", app(PAINTER, "A")),
        ("ada", app(EDITOR, "B")),
        ("bob", app(EDITOR, "A")),
    ] {
        assert!(!admitted(&grants, agent, &need).await, "{agent} {need:?}");
    }
}

/// Approvals, as far as an app card needs it: a card stays open until refused.
#[derive(Default)]
struct Approvals {
    cards: Mutex<Vec<Value>>,
    refused: Mutex<HashSet<String>>,
}

impl Approvals {
    fn cards(&self) -> usize {
        self.cards.lock().unwrap().len()
    }

    fn record(&self, card: &str) -> Value {
        if self.refused.lock().unwrap().contains(card) {
            json!({"elicitation_id": card, "state": "answered", "answered_choice_id": "deny"})
        } else {
            json!({"elicitation_id": card, "state": "pending"})
        }
    }
}

struct Opener(Arc<Approvals>);
struct Route(Arc<Approvals>);

impl CingulateOpener for Opener {
    fn open<'a>(
        &'a self,
        _: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async { Ok(Box::new(Route(Arc::clone(&self.0))) as Box<dyn CingulateRoute>) })
    }
}

impl CingulateRoute for Route {
    fn features(&self) -> Option<CingulateFeatures> {
        Some(CingulateFeatures {
            option_group: true,
            ..CingulateFeatures::default()
        })
    }

    fn call<'a>(
        &'a mut self,
        method: &'a str,
        params: Value,
    ) -> BoxFuture<'a, Result<Value, CallError>> {
        Box::pin(async move {
            let card = params["elicitation_id"].as_str().unwrap_or_default();
            match method {
                wire::CONSENT_REQUEST => {
                    let mut cards = self.0.cards.lock().unwrap();
                    cards.push(params);
                    Ok(json!({"elicitation_id": format!("card-{}", cards.len())}))
                }
                wire::CONSENT_AWAIT => {
                    let record = self.0.record(card);
                    if record["state"] == "pending" {
                        let wait = params["timeout_ms"].as_u64().unwrap();
                        tokio::time::sleep(Duration::from_millis(wait)).await;
                    }
                    Ok(record)
                }
                wire::CONSENT_DETACH => {
                    let mut record = self.0.record(card);
                    record["detached"] = json!(record["state"] == "pending");
                    Ok(record)
                }
                wire::CONSENT_GET | wire::CONSENT_REPORT_EXECUTION => Ok(self.0.record(card)),
                _ => panic!("an app card needs no {method}"),
            }
        })
    }
}

/// One running call of an agent.
struct Call {
    desk: Arc<ConsentDesk>,
    guard: Arc<InFlightGuard>,
    session: ScopeStamp,
}

impl QuestionCarrier for Call {
    fn desk(&self) -> Arc<ConsentDesk> {
        Arc::clone(&self.desk)
    }

    fn live(&self) -> Result<LiveCall, NotLive> {
        LiveCall::from_inbound(Some(&self.session), &self.guard, Arc::new(AlwaysOpenRoute))
    }
}

/// Start the module anew, with nothing but the file of its cards, and let `agent` ask
/// for `need`. The call waits only a moment for the answer.
async fn ask_after_a_restart(
    approvals: &Arc<Approvals>,
    cards: &Path,
    agent: &str,
    need: &GrantNeed,
) -> ConsentRefusal {
    let clock = SystemClock::new();
    let owner = Principal::Reserved {
        module_id: "prefrontal".to_owned(),
    };
    let call = Call {
        desk: Arc::new(ConsentDesk::with_store(
            Arc::new(Opener(Arc::clone(approvals))),
            Arc::new(FileRegistryStore::new(cards.to_owned())),
        )),
        guard: Arc::new(Arc::new(DispatchTimingState::new(&clock)).enter(&clock)),
        session: ScopeStamp::new(
            owner,
            format!("chat with {agent}").as_str(),
            1,
            ScopeKind::Head,
        )
        .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent.to_owned())))
        .with_owner_authorized(true),
    };
    let (_running, stops) = tokio::sync::watch::channel(false);
    let context = ConsentContext::new(
        caller(agent),
        Some(Arc::new(call)),
        Arc::new(AlwaysOpenRoute),
        stops,
        None,
    )
    .with_park_limit(Duration::from_millis(20));
    Arc::new(ComputerGrants::in_memory())
        .require(need, &context, &CancelHandle::pending())
        .await
        .expect_err("nobody said yes")
}

fn waits_on(card: &str) -> ConsentRefusal {
    ConsentRefusal::Pending {
        ask_id: card.to_owned(),
    }
}

#[tokio::test]
async fn a_card_that_is_open_after_a_restart_is_joined_instead_of_asking_twice() {
    let folder = ScratchDir::new("cerebellum-permissions-open-card");
    let cards = folder.path().join("cards.json");
    let approvals = Arc::new(Approvals::default());
    let editor = app(EDITOR, "A");

    for _ in 0..2 {
        let asked = ask_after_a_restart(&approvals, &cards, "ada", &editor).await;
        assert_eq!(asked, waits_on("card-1"));
        assert_eq!(approvals.cards(), 1);
    }
    // Another app and another agent each need a card of their own.
    let painter = app(PAINTER, "A");
    let asked = ask_after_a_restart(&approvals, &cards, "ada", &painter).await;
    assert_eq!(asked, waits_on("card-2"));
    let asked = ask_after_a_restart(&approvals, &cards, "bob", &editor).await;
    assert_eq!(asked, waits_on("card-3"));

    // The call that joins gets the answer to the first card.
    approvals
        .refused
        .lock()
        .unwrap()
        .insert("card-1".to_owned());
    let asked = ask_after_a_restart(&approvals, &cards, "ada", &editor).await;
    assert!(matches!(asked, ConsentRefusal::Denied { .. }), "{asked:?}");
    assert_eq!(approvals.cards(), 3);
}
