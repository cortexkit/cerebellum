//! Worker app permission cards use the production frame handler and grant store.

use super::{app_planes, app_request, wire_reply, Running};
use crate::agent_grants::{AgentGrant, GrantHolder, GrantSubject};
use crate::cingulate_client::double::{Reply, ScriptedCingulate};
use crate::cingulate_client::wire;
use crate::computer_grants::{
    ComputerGrants, GrantCaller, GrantNeed, GrantStorage, InMemoryGrantStorage, SignedByFixtureTeam,
};
use crate::{AcceptedBindFacts, Planes};
use serde_json::{json, Value};
use std::sync::Arc;

fn worker_planes(parent: bool) -> (Planes, Arc<InMemoryGrantStorage>, AcceptedBindFacts) {
    let mut planes = app_planes();
    let storage = Arc::new(InMemoryGrantStorage::new());
    let grants = Arc::new(ComputerGrants::open(
        storage.clone(),
        Some("machine-test".into()),
    ));
    planes.management = Arc::new(crate::management::ManagementPlane::with_computer_grants(
        Arc::new(Running),
        grants,
    ));
    let head = planes.routes.get(1, 1).unwrap();
    let mut stamp = crate::cingulate_client::worker_vectors::worker_stamp();
    if !parent {
        stamp.parent = None;
    }
    planes
        .routes
        .insert(1, 1, head.clone().with_scope(Some(stamp)));
    (planes, storage, head)
}

pub(super) fn scripted(planes: Planes, choice: &str) -> (Planes, Arc<ScriptedCingulate>) {
    crate::permission_scope_dispatch::test_support::describe(
        &planes,
        crate::permission_scope_dispatch::test_support::live_head(),
    );
    scripted_consent(planes, choice)
}

pub(super) fn scripted_consent(planes: Planes, choice: &str) -> (Planes, Arc<ScriptedCingulate>) {
    scripted_consent_for(planes, choice, "worker")
}

fn scripted_consent_for(
    planes: Planes,
    choice: &str,
    name: &str,
) -> (Planes, Arc<ScriptedCingulate>) {
    let elicitation_id = format!("el_{name}");
    let script = ScriptedCingulate::new()
        .accept_execution_reports()
        .advertise_answer_uptime();
    script
        .then(
            wire::CONSENT_REQUEST,
            Reply::Result(json!({"elicitation_id":elicitation_id})),
        )
        .then(
            wire::CONSENT_AWAIT,
            Reply::Result(
                json!({"elicitation_id":elicitation_id,"state":"answered","answered_choice_id":choice,
            "answered_uptime_ms":planes.management.agent_grants().accepted_uptime_ms()}),
            ),
        );
    let store = Arc::new(crate::cingulate_client::desk::FileRegistryStore::new(
        planes
            .consent_test
            .as_ref()
            .unwrap()
            .scratch()
            .join(format!("{name}.json")),
    ));
    (
        planes.with_cingulate(Arc::new(script.clone()), store),
        script,
    )
}

async fn call_editor(planes: &Planes, corr: u64) -> Value {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(app_request(corr), &tx, planes)
        .await
        .unwrap();
    wire_reply(&mut rx).await
}

pub(super) async fn approve_timed_head_app(planes: &Planes) -> AgentGrant {
    // Keep the approval card separate from the calls that must reuse or refuse its grant.
    let (setup, script) = scripted_consent_for(planes.clone(), "allow_30m", "head_approval");
    let reply = call_editor(&setup, 2).await;
    assert_eq!(reply["outcome"], "granted", "{reply}");
    assert_eq!(
        script.methods()[..2],
        [wire::CONSENT_REQUEST, wire::CONSENT_AWAIT]
    );
    let row = only_timed_app_grant(planes);
    assert_eq!(
        row.holder,
        GrantHolder::Head {
            agent_id: "test-project".into(),
        }
    );
    assert_app_grant_authorizes(planes, 3).await;
    row
}

fn only_timed_app_grant(planes: &Planes) -> AgentGrant {
    let store = planes.management.agent_grants();
    let [row]: [AgentGrant; 1] = store
        .live_rows(None, store.now_ms())
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(row.subject, GrantSubject::App("com.example.Editor".into()));
    assert_eq!(row.expires_at_ms, Some(row.granted_at_ms + 1_800_000));
    row
}

async fn assert_app_grant_authorizes(planes: &Planes, corr: u64) {
    let (check, script) = scripted_consent_for(planes.clone(), "deny", "grant_check");
    let reply = call_editor(&check, corr).await;
    assert_eq!(reply["outcome"], "granted", "{reply}");
    assert_eq!(script.opens(), 0, "an existing grant needs no card");
    assert!(script.calls().is_empty());
}

fn caller(planes: &Planes) -> GrantCaller {
    let facts = planes.routes.get(1, 1).unwrap();
    GrantCaller {
        holder: Some(GrantHolder::Worker {
            agent_id: "test-project".into(),
            scope_ref: facts.scope.as_ref().unwrap().scope_ref.clone(),
        }),
        conversation_key: facts.identity.conversation_key,
        agent_project_id: facts.identity.agent_project_id,
        scope: None,
        durable_identity_attested: false,
    }
}

fn need() -> GrantNeed {
    GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(SignedByFixtureTeam),
    }
}

#[tokio::test]
async fn worker_app_card_grants_only_the_calling_holder_across_conversations() {
    let (planes, _, mut head_facts) = worker_planes(true);
    let worker_facts = planes.routes.get(1, 1).unwrap();
    let (planes, script) = scripted(planes, "allow_30m");
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(app_request(1), &tx, &planes)
        .await
        .unwrap();
    assert_eq!(wire_reply(&mut rx).await["outcome"], "granted");
    assert_eq!(
        script.calls()[0].1["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["allow_30m", "computer_30m", "deny"]
    );
    let worker = caller(&planes);
    let head = GrantCaller {
        holder: Some(GrantHolder::Head {
            agent_id: worker.agent_project_id.clone(),
        }),
        conversation_key: "head-conversation".into(),
        ..worker.clone()
    };
    let grants = planes.management.apps.computer_grants();
    assert!(grants.holds(&worker, &need()));
    assert_app_grant_authorizes(&planes, 4).await;
    assert!(!grants.holds(&head, &need()));
    grants.end_conversation(&worker.conversation_key);
    assert!(
        grants.holds(&worker, &need()),
        "conversation closure cannot revoke an agent grant"
    );
    let store = grants.agent_grants();
    let worker_row = only_timed_app_grant(&planes);
    assert_eq!(Some(&worker_row.holder), worker.holder.as_ref());
    assert!(store.revoke(&worker_row.id, store.now_ms()).unwrap());
    assert!(
        !grants.holds(&worker, &need()),
        "the worker grant was revoked"
    );

    head_facts
        .identity
        .conversation_key
        .clone_from(&head.conversation_key);
    planes.routes.insert(1, 1, head_facts);
    let head_row = approve_timed_head_app(&planes).await;
    assert_eq!(head_row.team_id, worker_row.team_id);
    assert_eq!(
        head_row.designated_requirement,
        worker_row.designated_requirement
    );
    assert!(grants.holds(&head, &need()), "the head has a usable grant");
    assert!(
        !grants.holds(&worker, &need()),
        "the worker cannot use the head's grant"
    );
    planes.routes.insert(1, 1, worker_facts);
    let (refusal, _) = scripted_consent_for(planes, "deny", "other_holder_check");
    let reply = call_editor(&refusal, 5).await;
    assert_eq!(reply["outcome"], "consent_denied", "{reply}");
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn worker_app_card_never_offers_or_applies_always() {
    // Inherited bind facts can still name the head agent. The stamped worker
    // scope, not those facts, must withhold durable authority.
    let (planes, storage, _) = worker_planes(true);
    let (planes, script) = scripted(planes, "allow_always");
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(app_request(1), &tx, &planes)
        .await
        .unwrap();
    let reply = wire_reply(&mut rx).await;
    assert_eq!(reply["reason"], "unrecognized_answer", "{reply}");
    assert_eq!(
        script.calls()[0].1["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["allow_30m", "computer_30m", "deny"]
    );
    assert!(storage.load().unwrap().records.is_empty());
    assert!(!planes
        .management
        .apps
        .computer_grants()
        .holds(&caller(&planes), &need()));
}

#[tokio::test]
async fn worker_without_parent_is_refused_before_any_route_opens() {
    let (planes, _, _) = worker_planes(false);
    let (planes, script) = scripted(planes, "allow_30m");
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    crate::handle_frame(app_request(1), &tx, &planes)
        .await
        .unwrap();
    let reply = wire_reply(&mut rx).await;
    assert_eq!(reply["reason"], "no_agent_session", "{reply}");
    assert_eq!(script.opens(), 0);
    assert!(script.calls().is_empty());
}
