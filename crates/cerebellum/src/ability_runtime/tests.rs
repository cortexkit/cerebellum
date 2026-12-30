use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use serde_json::json;
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeParent, ScopeStamp};
use subc_protocol::{BindIdentity, Principal, RouteTarget};

use super::inner::{AdmissionRefusal, AdmittedBlock, InvocationMarks, Kind};
use super::plane::{InnerChecks, SeamResult};
use super::{PlaneCall, SeamOutcome};
use crate::ability_grants::{
    turn_on::AbilityVersion, AbilityGrants, GrantRow, GuardRefusal, InvocationGuard, Picks, Reach,
};
use crate::computer_grants::ExpectedApp;
use crate::private_content::{PrivateContent, ReplyPlane};
use crate::{AcceptedBindFacts, CallObservation, HealthState, Planes};

#[cfg(all(ability_package_host_reviewed, target_os = "macos"))]
mod app_consent;
#[cfg(ability_package_host_reviewed)]
mod own_browser;

const REQUEST: (u16, u32, u64) = (7, 1, 25);
const OUTER: &str = "fixture-conversation";
const DERIVED: &str = "fixture-conversation/ability/example";
const TARGET: &str = "fixture-ability-scope";
const PARENT: &str = "fixture-head";
const ORIGIN: &str = "https://example.com";
const UNPICKED_SITE: &str = "https://example.net";

fn facts(observation: &CallObservation) -> AcceptedBindFacts {
    let principal = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let mut facts = AcceptedBindFacts::from_bind(
        &BindIdentity::new("fixture-ability-agent", OUTER),
        Some(principal.clone()),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(principal.clone(), TARGET, 1, ScopeKind::Ephemeral)
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_agent_id(Some("fixture-ability-agent".into()))
                    .with_delegates(true),
            )
            .with_parent(Some(ScopeParent::new(principal, PARENT, 1))),
    ));
    facts.identity.witness = observation.dispatch.clone();
    facts.effective_capability_scope = Some(vec![crate::flat_tools::ABILITY_USE_CAPABILITY.into()]);
    facts
}

pub(crate) fn guard() -> Arc<InvocationGuard> {
    guard_with_store().0
}

pub(super) fn guard_with_store() -> (Arc<InvocationGuard>, Arc<AbilityGrants>) {
    let store = Arc::new(AbilityGrants::in_memory());
    (bind_site_guard(&store, None), store)
}

fn bind_site_guard(
    store: &Arc<AbilityGrants>,
    deadline: Option<tokio::time::Instant>,
) -> Arc<InvocationGuard> {
    let row = GrantRow {
        agent_id: "fixture-ability-agent".into(),
        ability: "@fixture/read-test".into(),
        reach: Reach {
            mail_address: false,
            app_commands: vec![],
            apps: vec![],
            sites: vec![ORIGIN.into(), UNPICKED_SITE.into()],
            stores: vec![],
        },
        reach_digest: "sha256:test".into(),
        acts_allowed: true,
        picks: Picks {
            mail_address: None,
            apps: vec![],
            sites: vec![ORIGIN.into()],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let snapshot = || store.snapshot(&row.agent_id, &row.ability).unwrap();
    store
        .compare_and_write(row.clone(), snapshot().stamp)
        .unwrap()
        .unwrap();
    let version = AbilityVersion {
        ability: row.ability.clone(),
        reach: row.reach.clone(),
        reach_digest: row.reach_digest.clone(),
        acts: row.acts_allowed,
    };
    InvocationGuard::bind(store, &row, snapshot().stamp, version, deadline, None).unwrap()
}

fn planes() -> Planes {
    Planes::new(Arc::new(HealthState::new())).with_synthetic_browser_dispatch()
}

/// The approval of a saved login can cover a press only for a Fonso and its
/// workers. An ability's call, an automation and a program that isn't bound to
/// their chat get none.
#[tokio::test]
async fn only_a_fonso_acts_in_its_own_chat() {
    use crate::browser::login_press::{in_own_chat, may_press};
    let principal = crate::session_caller_principal_for_test().unwrap();
    let agent = "fixture-ability-agent";
    let own = AcceptedBindFacts::from_bind(
        &BindIdentity::new(agent, OUTER),
        Some(principal.clone()),
        Some(&json!({"agentProjectId":agent,"sessionKind":"primary","effectiveCapabilityScope":["*"]})),
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(principal, PARENT, 1, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(ScopeAttributes::new().with_agent_id(Some(agent.into()))),
    ));
    assert!(in_own_chat(&own) && may_press(&own));

    let mut automation = own.clone();
    automation.flow_id = Some("fixture-flow".into());
    assert!(!in_own_chat(&automation) && !may_press(&automation));

    let mut run = own.clone();
    run.call_mode = subc_protocol::call_mode::CallMode::Codemode;
    assert!(!in_own_chat(&run) && !may_press(&run));
    assert!(
        in_own_chat(&run.with_codemode_head(&own)),
        "a program that the Fonso runs in its own chat"
    );

    let mut worker = own.clone();
    let stamp = worker.scope.as_mut().unwrap();
    stamp.kind = ScopeKind::Worker;
    assert!(!may_press(&worker), "a worker of nobody");
    let stamp = worker.scope.as_mut().unwrap();
    stamp.parent = Some(ScopeParent::new(stamp.owner.clone(), PARENT, 1));
    assert!(!in_own_chat(&worker) && may_press(&worker));
    let mut automation = worker.clone();
    automation.flow_id = Some("fixture-flow".into());
    assert!(!may_press(&automation), "a worker of an automation");
    let mut run = worker.clone();
    run.call_mode = subc_protocol::call_mode::CallMode::Codemode;
    assert!(!may_press(&run));

    let planes = planes();
    let cancel = planes.cancellations.register(REQUEST);
    crate::grant_enforcement::scope(cancel.handle().clone(), async {
        assert!(in_own_chat(&own));
        crate::grant_enforcement::track_invocation(&guard());
        assert!(!in_own_chat(&own) && !may_press(&own), "an ability's call");
        assert!(!may_press(&worker), "a worker's ability");
    })
    .await;
}

#[tokio::test]
async fn only_the_direct_computer_carrier_takes_late_reply_custody() {
    let planes = planes();
    let observation = CallObservation::new();
    let facts = facts(&observation);
    let guard = guard();
    let expected_app = ExpectedApp::Process(cerebellum_computer::platform::ProcessGrant {
        pid: 7,
        bundle_identity: "fixture.app".into(),
        process_generation_evidence: "fixture-generation".into(),
    });
    crate::call_context::CALL_KEY
        .scope("outer-key".into(), async {
            let direct = PlaneCall::direct(&planes, &facts, REQUEST, &observation);
            let direct_consent = direct.computer_consent();
            assert_eq!(
                direct_consent.carrier.unwrap().requester_ref().as_deref(),
                Some("outer-key")
            );
            assert!(direct_consent.expected_app.is_none());

            let inner = PlaneCall {
                inner: Some(InnerChecks {
                    guard: &guard,
                    expected_app: Some(expected_app.clone()),
                }),
                ..direct
            };
            let inner_consent = inner.computer_consent();
            assert_eq!(inner_consent.carrier.unwrap().requester_ref(), None);
            let app = inner_consent.expected_app.unwrap();
            assert_eq!(app.check(Some(&expected_app)), Ok(()));
            assert_eq!(
                app.check(None),
                Err(crate::ability_grants::invocation::CommitRefused::OutOfReach)
            );
        })
        .await;
}

#[tokio::test]
async fn inner_dispatch_uses_outer_route_liveness_and_distinguishes_guard_refusal() {
    let planes = planes();
    let observation = CallObservation::new();
    let facts = facts(&observation);
    assert!(!facts.allows_capability(crate::flat_tools::BROWSER_USE));
    let block = AdmittedBlock::admit(
        &crate::tool_dispatch::inner::host(&planes),
        &facts,
        Kind::OwnBrowser,
        &json!({"action":"snapshot"}),
    )
    .unwrap();
    let mut derived = facts.clone();
    derived.identity.conversation_key = DERIVED.into();
    let call = || PlaneCall {
        conversation_key: OUTER,
        ..PlaneCall::direct(&planes, &derived, REQUEST, &observation)
    };
    let guard = guard();
    let unbound = block.dispatch_for_test(call(), &guard, None).await;
    assert!(!unbound.result.dispatched);
    assert!(matches!(unbound.result.outcome, SeamOutcome::Suppressed));

    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let refused = block.dispatch_for_test(call(), &guard, None).await;
    assert!(!refused.result.dispatched);
    assert!(matches!(refused.result.outcome, SeamOutcome::Reply { .. }));
    assert_eq!(refused.identity.conversation_key, DERIVED);

    guard.end("fixture-ended");
    let ended = block.dispatch_for_test(call(), &guard, None).await;
    assert!(!ended.result.dispatched);
    assert!(matches!(
        ended.result.outcome,
        SeamOutcome::GuardRefused(GuardRefusal::Ended("fixture-ended"))
    ));
}

#[test]
fn inner_admission_keeps_catalog_and_translation_refusals() {
    let observation = CallObservation::new();
    let facts = facts(&observation);
    let disabled = Planes::with_browser_config_journaling(
        Arc::new(HealthState::new()),
        None,
        crate::JournalPersistence::Isolated,
    );
    assert!(matches!(
        AdmittedBlock::admit(&crate::tool_dispatch::inner::host(&disabled), &facts, Kind::OwnBrowser, &json!({"action":"snapshot"})),
        Err(AdmissionRefusal::Seam(SeamOutcome::RouteError(error))) if error.code == "tool_disabled"
    ));
    let planes = planes();
    assert!(matches!(
        AdmittedBlock::admit(&crate::tool_dispatch::inner::host(&planes), &facts, Kind::OwnBrowser, &json!({"action":"press_key"})),
        Err(AdmissionRefusal::Invalid(error)) if error.field == "key" && error.reason == "missing_field"
    ));
    assert!(matches!(
        AdmittedBlock::admit(
            &crate::tool_dispatch::inner::host(&planes),
            &facts,
            Kind::OwnBrowser,
            &json!({"browser":"user","action":"snapshot"})
        ),
        Err(AdmissionRefusal::ActionNotAllowed)
    ));
}

#[tokio::test]
async fn desktop_and_signed_in_browser_marks_are_written_once_at_invocation_end() {
    use crate::private_content_marks_tests::{
        bind_tool_scope, exact_scope, head_stamp, store_cases,
    };

    for (seed, (desktop, browser, guest_error, sources)) in store_cases([
        (true, false, false, &["desktop_app"][..]),
        (false, true, false, &["signed_in_site"][..]),
        (true, true, false, &["desktop_app", "signed_in_site"][..]),
        (true, false, true, &["desktop_app"][..]),
    ]) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let directory = std::env::temp_dir().join(format!(
            "ability-marks-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        let _scratch = Scratch(directory.clone());
        let path = directory.join("marks.json");
        if let Some(seed) = seed {
            std::fs::write(&path, seed).unwrap();
        }
        let mut planes = planes();
        planes.private_content = Arc::new(PrivateContent::open(path.clone()));
        planes
            .private_content
            .set_write_deadline(crate::test_support::HANG_GUARD);
        let writes = Arc::new(AtomicUsize::new(0));
        *planes.private_content.write_hook.lock().unwrap() = Some(Arc::new({
            let writes = Arc::clone(&writes);
            move || {
                writes.fetch_add(1, Ordering::SeqCst);
            }
        }));

        // A parent reference alone cannot establish that both sessions have
        // the same agent ID. Bind the head independently of the link.
        let mut facts = facts(&CallObservation::new());
        let head = head_stamp(PARENT, "fixture-ability-agent");
        let child = facts.scope.as_mut().unwrap();
        child.parent_state = Some(subc_protocol::scope::ParentState::Linked);
        assert_eq!(child.parent.as_ref(), Some(&exact_scope(&head)));
        assert_eq!(child.owner, head.owner);
        assert_ne!(child.scope_ref, head.scope_ref);
        assert!(child.attributes.flow_id.is_none());
        let head_facts = bind_tool_scope(&head);
        assert!(crate::codemode::admitted_head_scope(&head_facts).is_some());
        planes.routes.insert(2, 1, head_facts);
        let mut browser_identity = facts.identity.clone();
        browser_identity.conversation_key = DERIVED.into();
        browser_identity.profile_disposition =
            cerebellum_core::identity::ProfileDisposition::Disposable;
        let profile = crate::browser_signed_in::SignedInDomains::profile_name(&browser_identity);
        planes
            .signed_in
            .initialize_profile(
                &browser_identity.agent_project_id,
                &profile,
                "signed-in-fixture",
                true,
            )
            .unwrap();
        planes
            .signed_in
            .record(&browser_identity.agent_project_id, &profile, ORIGIN)
            .unwrap();
        let snapshot = json!({"outcome":"ok","state_text":"fixture page"});

        let mut marks = InvocationMarks::default();
        if desktop {
            marks.delivered(
                &crate::tool_dispatch::inner::host(&planes),
                &facts.identity,
                ReplyPlane::DesktopApp,
                &json!({"outcome":"ok","state_text":"fixture app"}),
            );
        }
        if browser {
            marks.delivered(
                &crate::tool_dispatch::inner::host(&planes),
                &browser_identity,
                ReplyPlane::OwnBrowser,
                &snapshot,
            );
            marks.delivered(
                &crate::tool_dispatch::inner::host(&planes),
                &browser_identity,
                ReplyPlane::OwnBrowser,
                &snapshot,
            );
        } else {
            // Evidence on the derived profile does not mark a read served by
            // another profile for the same agent project.
            let mut other_profile = browser_identity.clone();
            other_profile.conversation_key = OUTER.into();
            let profile = crate::browser_signed_in::SignedInDomains::profile_name(&other_profile);
            planes
                .signed_in
                .initialize_profile(
                    &other_profile.agent_project_id,
                    &profile,
                    "clean-fixture",
                    true,
                )
                .unwrap();
            marks.delivered(
                &crate::tool_dispatch::inner::host(&planes),
                &other_profile,
                ReplyPlane::OwnBrowser,
                &snapshot,
            );
        }
        assert_eq!(writes.load(Ordering::SeqCst), 0);
        match seed {
            Some(raw) => assert_eq!(std::fs::read(&path).unwrap(), raw.as_bytes()),
            None => assert!(!path.exists()),
        }
        let result = if guest_error {
            Err("guest failure")
        } else {
            Ok("guest success")
        };
        assert_eq!(
            marks
                .finish(&crate::tool_dispatch::inner::host(&planes), &facts, result)
                .await,
            result
        );

        assert_eq!(writes.load(Ordering::SeqCst), 1);
        let document: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(document["version"], 4);
        assert_eq!(document["heads"], json!({}));
        assert_eq!(document["runs"], json!({}));
        let sessions = document["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);
        let child = facts.scope.as_ref().unwrap();
        for ((stamp, retention), row) in [(&head, "head"), (child, "run")].into_iter().zip(sessions)
        {
            assert_eq!(row["owner"], "prefrontal");
            assert_eq!(row["ref"], stamp.scope_ref);
            assert_eq!(row["scope_epoch"], stamp.scope_epoch);
            assert_eq!(row["retention"], retention);
            assert_eq!(row["vetoes"], json!([]));
            assert_eq!(row["marks"].as_object().unwrap().len(), sources.len());
            for &source in sources {
                assert_eq!(row["marks"][source]["agent_id"], "fixture-ability-agent");
            }
            assert_eq!(
                planes
                    .private_content
                    .answer_exact_at(stamp, crate::wall_clock_ms()),
                json!({"private_content":true,"sources":sources}),
                "the {} delivery mark",
                stamp.scope_ref
            );
        }
        for scope in [DERIVED, OUTER] {
            let stamp = head_stamp(scope, "fixture-ability-agent");
            assert_eq!(
                planes
                    .private_content
                    .answer_exact_at(&stamp, crate::wall_clock_ms())["private_content"],
                false
            );
        }
    }
}

#[tokio::test]
async fn an_invocation_never_copies_marks_to_an_unlinked_or_foreign_head() {
    use crate::private_content_marks_tests::{bind_tool_scope, head_stamp};
    use subc_protocol::scope::ParentState;

    for (state, agent) in [
        (None, "fixture-ability-agent"),
        (Some(ParentState::Ended), "fixture-ability-agent"),
        (Some(ParentState::Linked), "different-fonso"),
    ] {
        let planes = planes();
        let mut facts = facts(&CallObservation::new());
        facts.scope.as_mut().unwrap().parent_state = state;
        let head = head_stamp(PARENT, agent);
        let head_facts = bind_tool_scope(&head);
        assert!(crate::codemode::admitted_head_scope(&head_facts).is_some());
        planes.routes.insert(2, 1, head_facts);
        let mut marks = InvocationMarks::default();
        marks.delivered(
            &crate::tool_dispatch::inner::host(&planes),
            &facts.identity,
            ReplyPlane::DesktopApp,
            &json!({"outcome":"ok","state_text":"fixture app"}),
        );
        marks
            .finish(&crate::tool_dispatch::inner::host(&planes), &facts, ())
            .await;
        let now = crate::wall_clock_ms();
        assert_eq!(
            planes
                .private_content
                .answer_exact_at(facts.scope.as_ref().unwrap(), now),
            json!({"private_content":true,"sources":["desktop_app"]})
        );
        assert_eq!(
            planes.private_content.answer_exact_at(&head, now),
            json!({"private_content":false,"sources":[]}),
            "{state:?} for {agent}"
        );
    }
}

struct Scratch(std::path::PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[tokio::test]
async fn browser_read_then_refusal_reports_dispatch_per_block() {
    let mut planes = planes();
    let observation = CallObservation::new();
    let facts = facts(&observation);
    let guard = guard();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let mut derived = facts.clone();
    derived.identity.conversation_key = DERIVED.into();
    ready_browser(&mut planes, &derived.identity).await;
    let snapshot = AdmittedBlock::admit(
        &crate::tool_dispatch::inner::host(&planes),
        &facts,
        Kind::OwnBrowser,
        &json!({"action":"snapshot"}),
    )
    .unwrap();
    let click = AdmittedBlock::admit(
        &crate::tool_dispatch::inner::host(&planes),
        &facts,
        Kind::OwnBrowser,
        &json!({"action":"click","ref":"e1","snapshot_id":"none","intent":"press it",
            "severity":{"tier":1,"credential":false,"financial":false}}),
    )
    .unwrap();
    let cancel = crate::CancelHandle::pending();
    crate::grant_enforcement::scope(cancel, async {
        let call = |facts| PlaneCall {
            conversation_key: OUTER,
            ..PlaneCall::direct(&planes, facts, REQUEST, &observation)
        };
        let mut read_facts = derived.clone();
        read_facts.identity.witness = derived.identity.witness.linked();
        let read = snapshot.dispatch_for_test(call(&read_facts), &guard, None).await;
        assert!(read.result.dispatched);
        let SeamOutcome::Reply { value, plane: Some(ReplyPlane::OwnBrowser) } = read.result.outcome else {
            panic!("expected a browser reply, got {:?}", read.result.outcome);
        };
        assert_eq!(value["outcome"], "ok");
        assert!(value["state_text"].as_str().unwrap().contains("Fixture page"));

        derived.identity.witness = derived.identity.witness.linked();
        let action = click.dispatch_for_test(call(&derived), &guard, None).await;
        assert!(!action.result.dispatched);
        assert!(matches!(action.result.outcome, SeamOutcome::Reply { value, .. } if value["outcome"] == "invalid_request"));
        assert!(observation.dispatch.committed());
    }).await;
}

#[tokio::test]
async fn blocking_input_check_can_prove_no_input_after_the_journal_commit() {
    let (result, outer_committed) = commit_then_fail_in_browser_worker("https://example.net").await;
    assert!(matches!(result.outcome, SeamOutcome::OutOfReach));
    assert!(!result.dispatched);
    assert!(outer_committed);
}

#[tokio::test]
async fn an_ordinary_browser_error_after_commit_still_reports_possible_dispatch() {
    let (result, outer_committed) = commit_then_fail_in_browser_worker(ORIGIN).await;
    assert!(
        matches!(result.outcome, SeamOutcome::RouteError(error) if error.code == "fixture_worker_error")
    );
    assert!(result.dispatched);
    assert!(outer_committed);
}

#[tokio::test]
async fn nested_plane_puts_the_first_refusal_and_mutation_in_the_existing_block() {
    use crate::ability_grants::invocation::{
        commit::{self, CommitFacts, BLOCK_COMMIT},
        CommitRefused,
    };

    let planes = planes();
    let observation = CallObservation::new();
    let mut facts = facts(&observation);
    facts.identity.witness = observation.dispatch.linked();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let guard = guard();
    let call = PlaneCall {
        inner: Some(InnerChecks {
            guard: &guard,
            expected_app: None,
        }),
        ..PlaneCall::direct(&planes, &facts, REQUEST, &observation)
    };
    let block = Arc::new(CommitFacts::default());
    BLOCK_COMMIT
        .scope(block.clone(), async {
            let result = call
                .dispatch_with(async {
                    facts.identity.witness.mark_committed();
                    let refusals = commit::current();
                    tokio::task::spawn_blocking(move || {
                        refusals.record_mutation_commit();
                        refusals.record_before_input(CommitRefused::OutOfReach);
                        refusals
                            .record_before_input(CommitRefused::Guard(GuardRefusal::GrantChanged));
                    })
                    .await
                    .unwrap();
                    SeamOutcome::error(
                        "fixture_worker_error",
                        "an error after the last input check",
                    )
                })
                .await;
            assert!(matches!(result.outcome, SeamOutcome::OutOfReach));
            assert!(
                result.dispatched,
                "earlier committed input cannot be unmarked"
            );
            assert_eq!(block.refusal(), Some(CommitRefused::OutOfReach));
            assert!(block.mutation_committed());
            assert!(BLOCK_COMMIT.with(|current| Arc::ptr_eq(current, &block)));
        })
        .await;
    assert!(BLOCK_COMMIT.try_with(|_| ()).is_err());
}

async fn commit_then_fail_in_browser_worker(origin: &'static str) -> (SeamResult, bool) {
    let planes = planes();
    let observation = CallObservation::new();
    let mut facts = facts(&observation);
    facts.identity.witness = observation.dispatch.linked();
    planes.routes.insert(REQUEST.0, REQUEST.1, facts.clone());
    let guard = guard();
    let call = PlaneCall {
        inner: Some(InnerChecks {
            guard: &guard,
            expected_app: None,
        }),
        ..PlaneCall::direct(&planes, &facts, REQUEST, &observation)
    };
    let result = call
        .dispatch_with(async {
            facts.identity.witness.mark_committed();
            let refusals = cerebellum_permissions::ability_grants::invocation::commit::current();
            let guard = Arc::clone(&guard);
            tokio::task::spawn_blocking(move || {
                if let Err(refusal) = guard.check_origin(Some(origin)) {
                    refusals.record_before_input(refusal);
                    return SeamOutcome::Reply {
                        value: json!({"outcome": "authorization_denied", "reason": refusal.code()}),
                        plane: Some(ReplyPlane::OwnBrowser),
                    };
                }
                SeamOutcome::error(
                    "fixture_worker_error",
                    "an error after the last input check",
                )
            })
            .await
            .unwrap()
        })
        .await;
    (result, observation.dispatch.committed())
}

async fn ready_browser(planes: &mut Planes, identity: &crate::RouteIdentity) {
    use crate::authorization::{ActionGrant, GrantStore, Severity};
    use crate::browser_session::LaunchSlot;

    let key = &identity.conversation_key;
    assert!(matches!(
        planes.sessions.acquire_launch_slot(key),
        LaunchSlot::Acquired { .. }
    ));
    planes
        .sessions
        .establish_ready(
            key,
            identity.profile_disposition,
            &Planes::short_test_browser_config(),
            planes.lease_clock.as_ref(),
            Box::new(ReadOnlyBrowser),
            Box::new(ReadOnlyBrowser),
        )
        .unwrap();
    planes.browser = Arc::new(
        crate::browser::BrowserPlane::with_session_gate(
            planes.sessions.clone(),
            planes.lease_clock.clone(),
            1000,
        )
        .with_grants_installed(GrantStore::new([ActionGrant::for_conversation(
            "fixture",
            1,
            key.clone(),
            Severity::new(1, false, false),
            [ORIGIN],
        )]))
        .with_activity(cerebellum_core::activity::ActivityLog::in_memory()),
    );
    planes.browser.open_context(identity.clone()).await.unwrap();
}

struct ReadOnlyBrowser;

impl crate::browser_session::SessionCleanup for ReadOnlyBrowser {
    fn after_reap(
        &mut self,
    ) -> Result<crate::browser_session::SessionCleanupOutcome, crate::browser_session::CleanupStage>
    {
        Ok(crate::browser_session::SessionCleanupOutcome::Complete)
    }
}

impl crate::browser_session::OwnedBrowserProcess for ReadOnlyBrowser {
    fn generation_matches(&self) -> bool {
        true
    }
    fn request_graceful_termination(
        &mut self,
    ) -> Result<(), crate::browser_session::ProcessControlFailure> {
        Ok(())
    }
    fn wait_for_exit(
        &mut self,
        _: std::time::Duration,
    ) -> Result<bool, crate::browser_session::ProcessControlFailure> {
        Ok(true)
    }
    fn force_terminate(&mut self) -> Result<(), crate::browser_session::ProcessControlFailure> {
        Ok(())
    }
    fn wait_until_reaped(&mut self) -> Result<(), crate::browser_session::ProcessControlFailure> {
        Ok(())
    }

    fn committed_document(
        &mut self,
        _: &str,
        _: u64,
    ) -> Result<
        crate::snapshot_store::CommittedDocument,
        crate::browser_session::NavigationDriveError,
    > {
        let mut document = crate::snapshot_store::CommittedDocument::new(
            "https://example.com/",
            1,
            "fixture-loader",
        );
        document.security_origin = ORIGIN.into();
        Ok(document)
    }

    fn snapshot_classified(
        &mut self,
        _: &str,
        _: crate::snapshot_store::SnapshotKind,
        _: u64,
        _: &str,
        _: u64,
    ) -> Result<
        crate::browser::navigation::BrowserSnapshotObservation,
        crate::browser_session::NavigationDriveError,
    > {
        Ok(crate::browser::navigation::BrowserSnapshotObservation {
            documents: Some(vec![crate::snapshot_store::FrameDocument {
                network: Default::default(),
                navigation_revision: 0,
                frame_id: "fixture-main".into(),
                parent_id: None,
                session_id: "fixture-session".into(),
                loader_id: "fixture-loader".into(),
                url: "https://example.com/".into(),
                origin: ORIGIN.into(),
            }]),
            records: vec![crate::snapshot_store::AxRecord {
                depth: 0,
                role: "StaticText".into(),
                name: "Fixture page".into(),
                value: None,
                reference: None,
            }],
            dom_text: None,
            refs: Vec::new(),
            ax_truncated: false,
            refs_truncated: false,
            facts: Default::default(),
        })
    }
}

#[test]
fn inner_replies_strip_host_fields_at_every_level() {
    let mut reply = json!({
        "outcome": "ok",
        "image": {"data_b64": "inline"},
        "image_handle": "handle",
        "browser_session_id": "host-only",
        "read_page": {"state_text": "page", "image": "nested"},
        "steps": [{"image_handle": "nested", "browser_session_id": "host-only", "value": "text"}],
    });
    super::inner::strip_host_fields(&mut reply);
    assert_eq!(
        reply,
        json!({
            "outcome": "ok",
            "read_page": {"state_text": "page"},
            "steps": [{"value": "text"}],
        })
    );
}
