use super::*;
use crate::agent_grants::{
    AgentGrantStorage, AgentGrantStoreError, AgentGrantStoreState, AgentGrants, BrowserTarget,
    GrantDemand, InMemoryAgentGrantStorage, LegacyGrantSource,
};
use crate::browser_standing_grants::WallClock;
use crate::computer_grants::{AppCode, AppIdentity, AppIdentityUnreadable};
use crate::fleet_permissions::Problem;
use crate::management;
use crate::permission_revoke::RevokeOutcome;
use crate::test_support::{cause_samples, HANG_GUARD};
use cerebellum_computer::platform::{ProcessGrant, TargetResolution};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use subc_protocol::{FrameType, Principal, RouteTarget};
use tokio::sync::mpsc;

mod app_names;
mod durable;
mod email_rules;
mod labels;
mod mail_withdrawals;
mod retained;
mod routes;
mod samples;
#[cfg(takeover_timed_approval_reviewed)]
mod timed_takeover;

const MACHINE: &str = "fixture-machine";
const NOW: u64 = 1_060_000;
const END: u64 = 2_800_000;

struct Clock(AtomicU64);
impl WallClock for Clock {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}
struct Empty;
impl LegacyGrantSource for Empty {
    fn load(&self) -> Result<AgentGrantStoreState, AgentGrantStoreError> {
        Ok(AgentGrantStoreState::default())
    }
}
/// The code of an application with the signature that the rows store.
struct FixtureCode;
impl AppCode for FixtureCode {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Err(AppIdentityUnreadable::Unsigned)
    }
    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(requirement == "fixture signer")
    }
}
struct Apps;
impl crate::computer_capability::apps::TargetResolver for Apps {
    fn resolve(&self, bundle: &str) -> TargetResolution {
        TargetResolution::Resolved(ProcessGrant {
            pid: 42,
            bundle_identity: bundle.into(),
            process_generation_evidence: "fixture".into(),
        })
    }
    fn display_name(&self, process: &ProcessGrant) -> Option<String> {
        Some(
            match process.bundle_identity.as_str() {
                "com.apple.TextEdit" => "TextEdit",
                "com.apple.Preview" => "Preview",
                _ => "Editor",
            }
            .into(),
        )
    }

    fn app_code(&self, _: &ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(FixtureCode)
    }

    #[cfg(takeover_timed_approval_reviewed)]
    fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        (pid == 42).then(|| ProcessGrant {
            pid,
            bundle_identity: "com.apple.TextEdit".into(),
            process_generation_evidence: "fixture".into(),
        })
    }
}
fn head(agent: &str) -> GrantHolder {
    GrantHolder::Head {
        agent_id: agent.into(),
    }
}
fn worker(scope: &str) -> GrantHolder {
    GrantHolder::Worker {
        agent_id: "agent-alf".into(),
        scope_ref: scope.into(),
    }
}
fn row(
    id: &str,
    holder: GrantHolder,
    subject: GrantSubject,
    expires: Option<u64>,
    card: &str,
) -> AgentGrant {
    let browser = matches!(
        subject,
        GrantSubject::Domain(_) | GrantSubject::Origin(_) | GrantSubject::AllSites
    );
    AgentGrant {
        id: id.into(),
        holder,
        subject,
        browser_target: browser.then_some(BrowserTarget::AgentProfile),
        machine_uuid: MACHINE.into(),
        granted_at_ms: 1_000_000,
        expires_at_ms: expires,
        card_ref: Some(card.into()),
        max_level: 3,
        hazards: vec![],
        team_id: None,
        designated_requirement: Some("fixture signer".into()),
    }
}
fn corpus_rows() -> Vec<AgentGrant> {
    vec![
        row(
            "grt_01",
            head("agent-alf"),
            GrantSubject::App("com.apple.TextEdit".into()),
            Some(END),
            "el_1",
        ),
        row(
            "grt_02",
            head("agent-alf"),
            GrantSubject::WholeComputer,
            None,
            "el_2",
        ),
        row(
            "grt_03",
            head("agent-alf"),
            GrantSubject::Domain("github.com".into()),
            None,
            "el_3",
        ),
        row(
            "grt_04",
            head("agent-alf"),
            GrantSubject::AllSites,
            Some(END),
            "el_4",
        ),
        row(
            "grt_05",
            worker("scope:wkr-7f3a"),
            GrantSubject::App("com.apple.Preview".into()),
            Some(END),
            "el_5",
        ),
    ]
}
fn fixture(
    rows: Vec<AgentGrant>,
) -> (
    Planes,
    Arc<AgentGrants>,
    Arc<Clock>,
    Arc<InMemoryAgentGrantStorage>,
) {
    let (planes, store, clock, backend, _) = fixture_with_uptime(rows);
    (planes, store, clock, backend)
}
/// The fixture and the elapsed clock its temporary website leases run on.
fn fixture_with_uptime(
    rows: Vec<AgentGrant>,
) -> (
    Planes,
    Arc<AgentGrants>,
    Arc<Clock>,
    Arc<InMemoryAgentGrantStorage>,
    Arc<crate::agent_grants::TestWebsiteClock>,
) {
    let backend = Arc::new(InMemoryAgentGrantStorage::default());
    backend
        .save(&AgentGrantStoreState {
            grants: rows.clone(),
            ..AgentGrantStoreState::default()
        })
        .unwrap();
    let clock = Arc::new(Clock(AtomicU64::new(NOW)));
    let uptime = crate::agent_grants::TestWebsiteClock::new();
    let store = Arc::new(
        AgentGrants::open(backend.clone(), &Empty, Some(MACHINE.into()))
            .with_clock(clock.clone())
            .with_fixture_clock(uptime.clone()),
    );
    // The listing and revoke tests exercise permissions issued by the running
    // service. Issue the temporary fixtures here with their fixed IDs.
    for row in rows
        .into_iter()
        .filter(|row| row.expires_at_ms.is_some() && row.machine_uuid == MACHINE)
    {
        let id = row.id.clone();
        assert_eq!(store.seed_grant(row, NOW).unwrap(), id);
    }
    let mut planes = Planes::with_browser_config_journaling(
        Arc::new(crate::HealthState::default()),
        None,
        crate::JournalPersistence::Isolated,
    );
    planes.management =
        Arc::new(management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(store.clone()));
    (planes, store, clock, backend, uptime)
}
fn facts(principal: Principal) -> AcceptedBindFacts {
    AcceptedBindFacts::from_bind(
        &subc_protocol::BindIdentity::new("test", "session"),
        Some(principal),
        None,
        None,
        &RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        },
    )
}
fn aggregator() -> AcceptedBindFacts {
    facts(Principal::Reserved {
        module_id: "cingulate".into(),
    })
}
async fn call(
    planes: &Planes,
    facts: AcceptedBindFacts,
    method: &str,
    params: Value,
) -> (FrameType, Value) {
    planes.routes.insert(8, 1, facts);
    let request = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        8,
        1,
        1,
        serde_json::to_vec(&json!({"method":method,"params":params})).unwrap(),
    )
    .unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    crate::handle_route_request(request, &tx, planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, rx.recv())
        .await
        .unwrap()
        .unwrap();
    (
        reply.header.ty,
        serde_json::from_slice(&reply.body).unwrap(),
    )
}

/// The reply without its causes, which the recorded samples check.
pub(crate) async fn operator_revoke_response(planes: &Planes, id: &str) -> Value {
    let (kind, reply) = call(planes, aggregator(), REVOKE, json!({"id": id})).await;
    assert_eq!(kind, FrameType::Response);
    cause_samples::without_causes(reply)
}

fn vector(name: &str) -> Value {
    serde_json::from_slice(
        &std::fs::read(format!(
            "{}/tests/vectors/permissions-v1/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap(),
    )
    .unwrap()
}

fn served_list_reply() -> Value {
    serde_json::from_str(include_str!(
        "../../tests/goldens/permissions-provider-list.json"
    ))
    .unwrap()
}

fn assert_vector(name: &str, mut expected: Value, ty: FrameType, actual: Value) {
    let field = if expected.get("error").is_some() {
        "error"
    } else {
        "reply"
    };
    assert_eq!(
        ty,
        if field == "error" {
            FrameType::Error
        } else {
            FrameType::Response
        }
    );
    expected[field] = actual;
    let mut canonical = std::fs::read(format!(
        "{}/tests/vectors/permissions-v1/{name}.jcs",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    if name.starts_with("provider-list") {
        // Take only the display fields from the served-reply golden. The frozen
        // examples still pin every other field, including lifetimes and provenance.
        const RENAMED_SCOPES: [(&str, &str, &str); 5] = [
            (
                "grt_01",
                "the app TextEdit",
                "The app com.apple.TextEdit",
            ),
            (
                "grt_02",
                "the whole computer, including your mouse and keyboard",
                "The whole computer, including your mouse and keyboard",
            ),
            ("grt_05", "the app Preview", "The app com.apple.Preview"),
            (
                "grt_03",
                "the site github.com in the agent browser",
                "github.com and its subdomains, in the Fonso's own browser. Only over HTTPS on the standard port (443).",
            ),
            (
                "grt_04",
                "every site in the agent browser",
                "All public websites, in the Fonso's own browser. Ends early if Browser and Computer Use restarts.",
            ),
        ];
        let mut original: Value = serde_json::from_slice(&canonical).unwrap();
        let served = served_list_reply();
        for row in original["reply"]["grants"].as_array_mut().unwrap() {
            let rendered = served["grants"]
                .as_array()
                .unwrap()
                .iter()
                .find(|rendered| rendered["id"] == row["id"])
                .unwrap();
            row["subject_label"] = rendered["subject_label"].clone();
            row["words"] = rendered["words"].clone();
            if let Some((_, frozen, current)) =
                RENAMED_SCOPES.iter().find(|(id, ..)| row["id"] == *id)
            {
                assert_eq!(row["scope_label"], *frozen, "{name}: frozen scope label");
                assert_eq!(
                    rendered["scope_label"], *current,
                    "{name}: served scope label golden"
                );
                row["scope_label"] = rendered["scope_label"].clone();
            }
        }
        canonical = serde_json::to_vec(&original).unwrap();
    }
    if name == "provider-revoke-refused-agent" {
        // Only reserved:cingulate may call the provider. This frozen vector's
        // message still says "or the local operator's direct route", so compare
        // all other bytes and assert the truthful refusal wording separately.
        assert_eq!(
            expected["error"]["message"],
            "permissions operations need reserved:cingulate"
        );
        let mut original: Value = serde_json::from_slice(&canonical).unwrap();
        original["error"].as_object_mut().unwrap().remove("message");
        expected["error"].as_object_mut().unwrap().remove("message");
        canonical = serde_json::to_vec(&original).unwrap();
    }
    assert_eq!(serde_json::to_vec(&expected).unwrap(), canonical, "{name}");
}
async fn run_vector(name: &str) {
    let expected = vector(name);
    let (planes, store, clock, _, uptime) = fixture_with_uptime(corpus_rows());
    // The vector's time passes on both clocks: temporary website permissions
    // end only on the elapsed clock.
    let now_ms = expected["now_ms"].as_u64().unwrap();
    clock.0.store(now_ms, Ordering::SeqCst);
    uptime.advance_ms(now_ms.checked_sub(NOW).unwrap());
    if name.ends_with("after-upgrade") {
        let mut upgraded = corpus_rows().remove(0);
        upgraded.granted_at_ms = clock.now_ms();
        upgraded.expires_at_ms = None;
        upgraded.card_ref = Some("el_6".into());
        assert_eq!(store.upsert(upgraded, clock.now_ms()).unwrap(), "grt_01");
    }
    let caller = if name.ends_with("refused-agent") {
        facts(Principal::Reserved {
            module_id: "plexus".into(),
        })
    } else {
        aggregator()
    };
    let (ty, reply) = call(
        &planes,
        caller,
        expected["method"].as_str().unwrap(),
        expected["request"].clone(),
    )
    .await;
    assert_vector(name, expected, ty, reply);
}
macro_rules! corpus_test {
    ($test:ident, $name:literal) => {
        #[tokio::test]
        async fn $test() {
            run_vector($name).await;
        }
    };
}
corpus_test!(provider_list, "provider-list");
corpus_test!(provider_list_after_expiry, "provider-list-after-expiry");
corpus_test!(provider_list_after_upgrade, "provider-list-after-upgrade");
corpus_test!(provider_revoke_revoked, "provider-revoke-revoked");
corpus_test!(provider_revoke_not_found, "provider-revoke-not-found");
corpus_test!(provider_revoke_expired, "provider-revoke-expired");
corpus_test!(
    provider_revoke_refused_agent,
    "provider-revoke-refused-agent"
);

#[tokio::test]
async fn provider_revoke_stopping() {
    revoke_stopping(false).await;
}

#[tokio::test]
async fn common_revoke_reports_stopping() {
    revoke_stopping(true).await;
}

async fn revoke_stopping(common: bool) {
    let (planes, store, _, _) = fixture(corpus_rows());
    let cancel = crate::CancelHandle::pending();
    let used = store
        .authorize(&head("agent-alf"), GrantDemand::Takeover)
        .unwrap();
    let ready = tokio::sync::Notify::new();
    let work = crate::grant_enforcement::scope(cancel.clone(), async {
        let takeover = planes
            .management
            .apps
            .computer_grants()
            .require_takeover_dispatch(
                cerebellum_core::consent::TakeoverAction::Move,
                &crate::computer_grants::ConsentContext::without_carrier(
                    crate::computer_grants::GrantCaller::new(
                        "conversation".into(),
                        "agent-alf".into(),
                        true,
                    ),
                ),
                &cancel,
            )
            .await
            .unwrap();
        ready.notify_one();
        cancel.cancelled().await;
        assert!(!takeover.admission().commit());
        assert!(!used.is_live());
        assert!(!crate::grant_enforcement::commit_current());
    });
    let revoke = async {
        ready.notified().await;
        if common {
            let result = revoke_without_device_check(&planes, "grt_02", None)
                .await
                .unwrap();
            assert_eq!(result, (RevokeOutcome::Revoked, true));
        } else {
            let expected = vector("provider-revoke-stopping");
            let (ty, reply) =
                call(&planes, aggregator(), REVOKE, expected["request"].clone()).await;
            assert_vector("provider-revoke-stopping", expected, ty, reply);
        }
    };
    tokio::time::timeout(HANG_GUARD, async {
        tokio::join!(work, revoke);
    })
    .await
    .unwrap();
    assert!(!store.is_in_use("grt_02"));
    assert_eq!(
        call(&planes, aggregator(), REVOKE, json!({"id":"grt_02"}))
            .await
            .1,
        json!({"outcome":"not_found"})
    );
}

#[tokio::test]
async fn provider_refuses_direct_and_every_non_aggregator_before_reading_or_mutating() {
    let (planes, _, _, backend) = fixture(corpus_rows());
    for caller in [
        facts(Principal::Direct),
        facts(Principal::Reserved {
            module_id: "callosum".into(),
        }),
        facts(Principal::Reserved {
            module_id: "prefrontal".into(),
        }),
    ] {
        for method in [LIST, REVOKE] {
            let before = backend.load().unwrap();
            let (ty, reply) = call(&planes, caller.clone(), method, json!({"id":"grt_01"})).await;
            assert_eq!(ty, FrameType::Error);
            assert_eq!(reply["code"], "permissions_operator_required");
            assert_eq!(backend.load().unwrap(), before);
        }
    }
}

#[tokio::test]
async fn provider_filters_agent_machine_and_target_labels_without_leaking_worker_keys() {
    let mut rows = corpus_rows();
    rows.push(row(
        "other",
        head("other"),
        GrantSubject::WholeComputer,
        None,
        "card",
    ));
    let mut foreign = row(
        "foreign",
        head("agent-alf"),
        GrantSubject::WholeComputer,
        None,
        "card",
    );
    foreign.machine_uuid = "foreign-machine".into();
    rows.push(foreign);
    let mut user = row(
        "user",
        worker("scope:two"),
        GrantSubject::Domain("github.com".into()),
        Some(END),
        "user-card",
    );
    user.browser_target = Some(BrowserTarget::UserBrowser);
    rows.push(user);
    let (planes, store, _, _) = fixture(rows);
    let (_, reply) = call(&planes, aggregator(), LIST, json!({"agent_id":"agent-alf"})).await;
    assert_eq!(
        reply["grants"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["grt_01", "grt_02", "grt_03", "grt_04", "grt_05", "user"]
    );
    let user = reply["grants"].as_array().unwrap().last().unwrap();
    assert_eq!(
        user["subject_label"],
        "github.com and its subdomains: Edit · Your Chrome"
    );
    assert_eq!(
        user["scope_label"],
        "github.com and its subdomains, in your Chrome. Only over HTTPS on the standard port (443). Ends early if Browser and Computer Use restarts."
    );
    assert_eq!(
        call(&planes, aggregator(), REVOKE, json!({"id":"foreign"}))
            .await
            .1,
        json!({"outcome":"not_found"})
    );
    assert_eq!(store.live_rows(Some("other"), NOW).unwrap().len(), 1);
    assert_eq!(
        call(&planes, aggregator(), LIST, json!({"agent_id":"missing"}))
            .await
            .1,
        json!({"grants":[]})
    );
}

#[tokio::test]
async fn provider_rejects_invalid_parameters_without_writing() {
    let (planes, _, _, backend) = fixture(corpus_rows());
    for (method, params, field, reason) in [
        (LIST, json!(false), "params", "wrong_type"),
        (LIST, json!({"other":1}), "other", "unknown_field"),
        (LIST, json!({"agent_id":""}), "agent_id", "empty_value"),
        (LIST, json!({"agent_id":7}), "agent_id", "wrong_type"),
        (REVOKE, json!({}), "id", "missing_field"),
        (REVOKE, json!({"id":""}), "id", "empty_value"),
        (REVOKE, json!({"id":null}), "id", "wrong_type"),
        (
            REVOKE,
            json!({"id":"grt_01","authority":"operator"}),
            "authority",
            "unknown_field",
        ),
    ] {
        let before = backend.load().unwrap();
        let (_, reply) = call(&planes, aggregator(), method, params).await;
        assert_eq!(reply["outcome"], "invalid_request");
        assert_eq!(reply["detail"]["field"], field);
        assert_eq!(reply["detail"]["reason_code"], reason);
        assert_eq!(backend.load().unwrap(), before);
    }
}

#[test]
fn provider_capability_and_management_kinds_are_declared() {
    let manifest = crate::manifest::build("cerebellum");
    assert!(manifest
        .capabilities
        .unwrap()
        .provides
        .contains(&CAPABILITY.to_string()));
    let subc_protocol::manifest::ProviderRole::ManagementSurface { operations, .. } = manifest
        .provides
        .iter()
        .find(|role| {
            matches!(
                role,
                subc_protocol::manifest::ProviderRole::ManagementSurface { .. }
            )
        })
        .unwrap()
    else {
        unreachable!()
    };
    for (name, kind) in [
        (
            LIST,
            subc_protocol::manifest::ManagementOperationKind::Query,
        ),
        (
            REVOKE,
            subc_protocol::manifest::ManagementOperationKind::Mutate,
        ),
    ] {
        assert_eq!(
            operations.iter().find(|op| op.name == name).unwrap().kind,
            kind
        );
        assert!(crate::dispatchable_management_operation(name));
        assert!(crate::management::call_limits(name).is_some());
        assert!(crate::dispatchable_tool(name).is_none());
    }
}

#[tokio::test]
async fn provider_revoke_stops_only_the_authorizing_app_row() {
    let mut rows = corpus_rows();
    rows[0].designated_requirement = Some("certificate leaf[subject.OU] = \"FIXTURE001\"".into());
    let (planes, store, _, _) = fixture(rows);
    let cancel = crate::CancelHandle::pending();
    let ready = tokio::sync::Notify::new();
    let work = crate::grant_enforcement::scope(cancel.clone(), async {
        let admission = planes
            .management
            .apps
            .computer_grants()
            .require(
                &crate::computer_grants::GrantNeed::App {
                    bundle_identity: "com.apple.TextEdit".into(),
                    display_name: "TextEdit".into(),
                    code: Arc::new(crate::computer_grants::SignedByFixtureTeam),
                },
                &crate::computer_grants::ConsentContext::without_carrier(
                    crate::computer_grants::GrantCaller::new(
                        "conversation".into(),
                        "agent-alf".into(),
                        true,
                    ),
                ),
                &cancel,
            )
            .await
            .unwrap();
        ready.notify_one();
        cancel.cancelled().await;
        assert!(!admission.commit());
        assert!(!crate::grant_enforcement::commit_current());
    });
    let revoke = async {
        ready.notified().await;
        assert!(store.is_in_use("grt_01"));
        assert_eq!(
            call(&planes, aggregator(), REVOKE, json!({"id":"grt_02"}))
                .await
                .1,
            json!({"outcome":"revoked"})
        );
        assert!(
            !cancel.is_cancelled(),
            "the app row still authorizes this action"
        );
        assert_eq!(
            call(&planes, aggregator(), REVOKE, json!({"id":"grt_01"}))
                .await
                .1,
            json!({"outcome":"revoked","stopping":true})
        );
    };
    tokio::time::timeout(HANG_GUARD, async {
        tokio::join!(work, revoke);
    })
    .await
    .unwrap();
    assert!(!store.is_in_use("grt_01"));
}

struct RejectWrites(AgentGrantStoreState);
impl AgentGrantStorage for RejectWrites {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        Ok(Some(self.0.clone()))
    }
    fn save(&self, _: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        Err(AgentGrantStoreError::WriteFailed {
            detail: "fixture read-only directory".into(),
        })
    }
}

#[tokio::test]
async fn provider_reports_unreadable_and_write_failed_stores_as_errors() {
    let (mut planes, _, _, _) = fixture(corpus_rows());
    let unavailable = Arc::new(AgentGrants::unavailable(
        AgentGrantStoreError::UnknownVersion { found: 99 },
    ));
    planes.management =
        Arc::new(management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(unavailable));
    for method in [LIST, REVOKE] {
        let (ty, reply) = call(
            &planes,
            aggregator(),
            method,
            if method == LIST {
                json!({})
            } else {
                json!({"id":"grt_01"})
            },
        )
        .await;
        assert_eq!(ty, FrameType::Error);
        assert_eq!(reply["code"], "permissions_unavailable");
        if method == REVOKE {
            cause_samples::sample("permissions.revoke.unreadable", ty, &reply);
        }
    }
    let store = Arc::new(
        AgentGrants::open(
            Arc::new(RejectWrites(AgentGrantStoreState {
                grants: corpus_rows(),
                ..AgentGrantStoreState::default()
            })),
            &Empty,
            Some(MACHINE.into()),
        )
        .with_clock(Arc::new(Clock(AtomicU64::new(NOW)))),
    );
    planes.management =
        Arc::new(management::ManagementPlane::new(Arc::new(Apps)).with_agent_grants(store.clone()));
    let (ty, reply) = call(&planes, aggregator(), REVOKE, json!({"id":"grt_01"})).await;
    assert_eq!(ty, FrameType::Error);
    assert_eq!(reply["code"], "permissions_unavailable");
    cause_samples::sample("permissions.revoke.not_saved", ty, &reply);
    // The rows with an end ended with the module that saved them.
    let (mut ended, unchanged): (Vec<_>, _) = corpus_rows()
        .into_iter()
        .partition(|row| row.expires_at_ms.is_some());
    let timed = ended.remove(1);
    assert_eq!(timed.id, "grt_04");
    assert_eq!(store.live_rows(None, NOW).unwrap(), unchanged);
    assert_eq!(
        store.browser_answer_row(&timed.holder, &timed.subject, BrowserTarget::AgentProfile),
        Ok(Some(timed)),
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_does_not_report_finished_work_as_stopping_after_a_slow_revoke() {
    struct SlowWrite {
        writing: Arc<tokio::sync::Notify>,
        resume: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl AgentGrantStorage for SlowWrite {
        fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
            Ok(Some(AgentGrantStoreState {
                grants: corpus_rows(),
                ..AgentGrantStoreState::default()
            }))
        }
        fn save(&self, _: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
            self.writing.notify_one();
            self.resume.lock().unwrap().recv().unwrap();
            Ok(())
        }
    }
    let writing = Arc::new(tokio::sync::Notify::new());
    let (resume, receiver) = std::sync::mpsc::channel();
    let store = Arc::new(
        AgentGrants::open(
            Arc::new(SlowWrite {
                writing: writing.clone(),
                resume: std::sync::Mutex::new(receiver),
            }),
            &Empty,
            Some(MACHINE.into()),
        )
        .with_clock(Arc::new(Clock(AtomicU64::new(NOW)))),
    );
    let used = store
        .authorize(&head("agent-alf"), GrantDemand::Takeover)
        .unwrap();
    let (ready, started) = tokio::sync::oneshot::channel();
    let (finish, finished) = tokio::sync::oneshot::channel();
    let action = tokio::spawn(crate::grant_enforcement::scope(
        crate::CancelHandle::pending(),
        async move {
            crate::grant_enforcement::track(&used);
            ready.send(()).unwrap();
            finished.await.unwrap();
        },
    ));
    started.await.unwrap();
    let revoke = std::thread::spawn(move || {
        let mut agent = None;
        let (outcome, stopping) = store
            .revoke_with_stopping("grt_02", NOW, None, |withdrawn| {
                agent = Some(withdrawn.to_owned());
            })
            .unwrap();
        (outcome, stopping, agent)
    });
    tokio::time::timeout(HANG_GUARD, writing.notified())
        .await
        .unwrap();
    finish.send(()).unwrap();
    action.await.unwrap();
    resume.send(()).unwrap();
    assert_eq!(
        revoke.join().unwrap(),
        (RevokeOutcome::Revoked, false, Some("agent-alf".into()))
    );
}

#[tokio::test]
async fn timestamped_revoke_ignores_request_time_from_another_clock() {
    let original = corpus_rows().remove(0);
    let id = original.id.clone();
    let requested = NOW - 10;
    let (planes, store, _, _) = fixture(vec![original.clone()]);

    // Replace a thirty-minute row in place before the operator's revoke.
    let mut upgraded = original;
    upgraded.granted_at_ms = requested;
    upgraded.expires_at_ms = None;
    upgraded.card_ref = Some("upgrade-answer".into());
    assert_eq!(store.upsert(upgraded.clone(), NOW).unwrap(), id);
    assert_eq!(
        revoke_without_device_check(&planes, &id, Some(requested))
            .await
            .unwrap(),
        (RevokeOutcome::Revoked, false)
    );
    assert!(store.live_rows(None, NOW).unwrap().is_empty());
    assert_eq!(
        revoke_without_device_check(&planes, &id, Some(requested))
            .await
            .unwrap(),
        (RevokeOutcome::NotFound, false)
    );

    // A later revoke from another clock can have an earlier numeric stamp.
    let id = store.upsert(upgraded.clone(), NOW).unwrap();
    upgraded.granted_at_ms = requested + 1;
    assert_eq!(store.upsert(upgraded, NOW).unwrap(), id);
    assert_eq!(
        revoke_without_device_check(&planes, &id, Some(requested))
            .await
            .unwrap(),
        (RevokeOutcome::Revoked, false)
    );
    assert!(store.live_rows(None, NOW).unwrap().is_empty());
}

/// Where health says the same, it's the same code. "Try again" is offered only for what is
/// found before anything is removed.
#[test]
fn a_removal_that_failed_says_what_is_wrong() {
    use crate::fleet_permissions::Unusable;
    use cortexkit_fleet_guard::Refusal::{NoCurrentFleet, StateFull};
    let store = AgentGrants::in_memory(Some(MACHINE.into()));
    let shared = StoreError::Shared;
    for (error, code, nothing_changed) in [
        (
            shared(Problem::Unusable(Unusable::Damaged)),
            "shared_permissions_unreadable",
            true,
        ),
        (
            shared(Problem::Unusable(Unusable::Newer)),
            "shared_permissions_newer",
            true,
        ),
        (
            shared(Problem::NotOpened),
            "shared_permissions_not_opened",
            true,
        ),
        (
            shared(Problem::ConnectedDevicesSilent),
            "connected_devices_silent",
            true,
        ),
        (
            shared(Problem::LiftRequired),
            "deny_needs_your_device",
            true,
        ),
        (shared(Problem::NotSaved), "shared_change_not_saved", false),
        (
            shared(Problem::NotRemoved(StateFull)),
            "removal_refused",
            false,
        ),
        (shared(Problem::StillCounts), "removal_unfinished", false),
        (
            shared(Problem::CatchingUp),
            "shared_permissions_paused",
            false,
        ),
        (
            shared(Problem::Refused(NoCurrentFleet)),
            "shared_permission_unusable",
            false,
        ),
        (
            StoreError::Agent(AgentGrantStoreError::NoMachineIdentity),
            "computer_id_missing",
            false,
        ),
    ] {
        let cause = error.cause_of_removal(&store);
        assert_eq!(cause.code, code, "{error:?}");
        assert_eq!(cause.started.is_some(), nothing_changed, "{error:?}");
    }
}
