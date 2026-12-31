use super::test_support::*;
use super::*;
use cerebellum_permissions::cingulate_client::desk::ConsentDesk;
use cerebellum_permissions::cingulate_client::live_call::{LiveCall, NotLive};
use cerebellum_permissions::cingulate_client::wire;
use cerebellum_permissions::cingulate_client::{Reply, ScriptedCingulate};
use cerebellum_permissions::computer_grants::{AlwaysOpenRoute, LoginCapability, QuestionCarrier};
use subc_protocol::Principal;

pub fn accepted() -> AcceptedBindFacts {
    let mut facts = AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "test-session".to_string()),
        Some(Principal::Direct),
        None,
        None,
        &subc_protocol::RouteTarget::ManagementSurface {
            module_id: "cerebellum".to_string(),
        },
    );
    facts.identity.witness = cerebellum_core::dispatch_witness::DispatchWitness::armed();
    facts
}

pub fn ollama() -> CaptureRequest {
    CaptureRequest {
        credential_domain: "ollama.com".to_string(),
        account: "work".to_string(),
        fetch_url: "https://ollama.com/settings".to_string(),
        login_url: "https://ollama.com/signin".to_string(),
    }
}

/// The Cingulate id the scripted capture card is raised under, which an
/// approval names as the deposit's consent.
pub const ELICITATION_ID: &str = "el_test_approval_1";

/// How the scripted Cingulate ends the capture card.
pub enum Answer {
    /// The person chose this option on the card raised as [`ELICITATION_ID`].
    Chose(&'static str),
    /// The person chose this option on a card Cingulate raised under this id.
    ChoseOn(String, &'static str),
    /// The card expired unanswered.
    Expired,
    /// Cingulate refused to raise the card, with this refusal code.
    Refused(&'static str),
    /// The route to Cingulate failed while the card was being raised.
    Transport,
}

pub fn allow() -> Answer {
    Answer::Chose("allow")
}

impl Answer {
    /// A scripted Cingulate whose replies end one capture card as `self`
    /// says. For `Refused` and `Transport` the `consent.request` itself fails
    /// and no card is raised; otherwise the card is raised and the capture
    /// call's wait on it (`consent.await`) returns its ending at once.
    pub fn script(self) -> Arc<ScriptedCingulate> {
        let script = ScriptedCingulate::new().accept_execution_reports();
        let (id, mut record) = match self {
            Answer::Refused(code) => {
                script.then(wire::CONSENT_REQUEST, Reply::Refused(code));
                return script;
            }
            Answer::Transport => {
                script.then(wire::CONSENT_REQUEST, Reply::Transport);
                return script;
            }
            Answer::Chose(choice) => (
                ELICITATION_ID.to_string(),
                json!({"state":"answered","answered_choice_id":choice}),
            ),
            Answer::ChoseOn(id, choice) => {
                (id, json!({"state":"answered","answered_choice_id":choice}))
            }
            Answer::Expired => (ELICITATION_ID.to_string(), json!({"state":"expired"})),
        };
        record["elicitation_id"] = json!(id);
        script
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id": id})),
            )
            .then(wire::CONSENT_AWAIT, Reply::Result(record));
        script
    }
}

/// The agent call the capture card is raised under: a live call from an
/// admitted agent session, or, when `scoped` is false, a call that carries no
/// agent session and so can raise no card.
struct Carrier {
    desk: Arc<ConsentDesk>,
    guard: Arc<cerebellum_core::dispatch::InFlightGuard>,
    scoped: bool,
}

impl QuestionCarrier for Carrier {
    fn desk(&self) -> Arc<ConsentDesk> {
        Arc::clone(&self.desk)
    }
    fn live(&self) -> Result<LiveCall, NotLive> {
        let stamp = cerebellum_permissions::computer_grants::tests::stamp("test-project");
        LiveCall::from_inbound(
            self.scoped.then_some(&stamp),
            &self.guard,
            Arc::new(AlwaysOpenRoute),
        )
    }
}

/// The consent request of one capture call: its card goes to `script`, and
/// `scoped` says whether the call comes from an agent session (see
/// [`Carrier`]).
pub fn consent(
    script: &Arc<ScriptedCingulate>,
    request: &CaptureRequest,
    scoped: bool,
) -> LoginConsentRequest {
    let clock = cerebellum_core::clock::FakeClock::new();
    let timing = Arc::new(cerebellum_core::dispatch::DispatchTimingState::new(&clock));
    let carrier = Arc::new(Carrier {
        desk: Arc::new(ConsentDesk::new(Arc::new(Arc::clone(script)))),
        guard: Arc::new(timing.enter(&clock)),
        scoped,
    });
    // The module never drains during these tests. The sender is kept alive
    // on purpose: a wait on a closed drain signal ends at once, which the
    // consent wait would read as the module draining.
    let (drain_signal, drain) = tokio::sync::watch::channel(false);
    std::mem::forget(drain_signal);
    LoginConsentRequest {
        conversation_key: "conversation".into(),
        capability: LoginCapability::CaptureLogin,
        parameters: request.consent_parameters(),
        carrier,
        cancel: None,
        drain,
        route: Arc::new(AlwaysOpenRoute),
        park_guard: None,
    }
}

/// The header the fake browser's default cookies make.
pub fn planted_header() -> String {
    format!("session={PLANTED_VALUE}; csrf=t0k3n")
}

/// Run one capture, its card ending as `answer`. Returns the outcome and the
/// card (`consent.request` params) that was raised, if one was.
pub async fn capture(
    fixture: &Fixture,
    request: &CaptureRequest,
    answer: Answer,
) -> (CaptureOutcome, Option<Value>) {
    capture_cancelling(fixture, request, answer, || false).await
}

pub async fn capture_cancelling(
    fixture: &Fixture,
    request: &CaptureRequest,
    answer: Answer,
    cancelled: impl Fn() -> bool,
) -> (CaptureOutcome, Option<Value>) {
    capture_with(fixture, request, &answer.script(), true, cancelled).await
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub async fn run_approved_for_launch_test(
    module: &CaptureModule,
    accepted: &AcceptedBindFacts,
    cancelled: impl Fn() -> bool,
) -> CaptureOutcome {
    let request = CaptureRequest {
        credential_domain: "example.test".into(),
        account: "fixture".into(),
        fetch_url: "https://example.test/fixture".into(),
        login_url: "https://example.test/fixture".into(),
    };
    run_approved(module, accepted, &request, cancelled).await
}

/// Run one capture on `module` whose card the person approves.
#[cfg(any(
    target_os = "macos",
    target_os = "linux",
    all(windows, windows_agent_browser_reviewed)
))]
pub async fn run_approved(
    module: &CaptureModule,
    accepted: &AcceptedBindFacts,
    request: &CaptureRequest,
    cancelled: impl Fn() -> bool,
) -> CaptureOutcome {
    let grants = Arc::new(ComputerGrants::in_memory());
    module
        .run(
            request,
            CaptureCall {
                accepted,
                grants: &grants,
                consent: consent(&allow().script(), request, true),
                cancelled,
            },
        )
        .await
}

pub async fn capture_with(
    fixture: &Fixture,
    request: &CaptureRequest,
    script: &Arc<ScriptedCingulate>,
    scoped: bool,
    cancelled: impl Fn() -> bool,
) -> (CaptureOutcome, Option<Value>) {
    let grants = Arc::new(ComputerGrants::in_memory());
    let facts = accepted();
    let outcome = fixture
        .module
        .run(
            request,
            CaptureCall {
                accepted: &facts,
                grants: &grants,
                consent: consent(script, request, scoped),
                cancelled,
            },
        )
        .await;
    let question = script
        .calls()
        .into_iter()
        .find(|(method, _)| method == wire::CONSENT_REQUEST)
        .map(|(_, params)| params);
    (outcome, question)
}

/// Nothing was written to disk and nothing was sent to the vault.
pub fn nothing_captured(fixture: &Fixture) {
    assert!(
        fixture.fs.files().is_empty(),
        "a file was written: {:?}",
        fixture.fs.contents()
    );
    assert_eq!(fixture.vault.calls(), 0, "a deposit was made");
}
