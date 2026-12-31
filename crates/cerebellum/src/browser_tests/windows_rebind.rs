use crate::{
    cingulate_client::{
        desk::{Apply, ConsentDesk, FileRegistryStore, CINGULATE_RAISED_FILE},
        wire, Reply, ScriptedCingulate,
    },
    computer_capability::apps::PlatformResolver,
    consent_drain::ConsentDrain,
    management::ManagementPlane,
    profile::ProfileLifecycle,
};
use cerebellum_browser::for_tests::rebind::{self as pending, Fixture, PROFILE_ROOT_REBINDS_FILE};
use serde_json::json;
use std::{path::Path, sync::Arc};

fn management(fixture: &Fixture) -> ManagementPlane {
    let mut plane = ManagementPlane::with_profile_lifecycle(
        Arc::new(PlatformResolver::new()),
        Arc::new(ProfileLifecycle::open(&fixture.restored).unwrap()),
    );
    plane.profiles = plane.profiles.with_isolated_storage(true);
    pending::with_store(&mut plane.profiles, &fixture.scratch);
    plane
}

async fn open_rebind(
    plane: &ManagementPlane,
    conversation: &str,
) -> (
    serde_json::Value,
    Option<crate::profile::managed::RebindQuestion>,
) {
    let (live, _guard) = pending::live();
    plane
        .profiles
        .open_profile_root_rebind(conversation, true, Some(&live))
        .await
}

async fn save_question_for_restart(fixture: &Fixture) -> u64 {
    let plane = management(fixture);
    let (reply, question) = open_rebind(&plane, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    let question = question.unwrap();
    assert!(question.card.body["params"]["prompt"]
        .as_str()
        .unwrap()
        .ends_with("\nKeeps 2 browser profiles."));
    for basename in fixture.target_basenames() {
        assert!(!question.card.body.to_string().contains(basename));
    }
    pending::save(&fixture.scratch, &question, 1000);
    1000 + u64::try_from(question.card.deadline.as_millis()).unwrap()
}

async fn assert_remote_cleanup(
    directory: &Path,
    plane: ManagementPlane,
    reply: Reply,
    keep_preview: bool,
    keep_card: bool,
) {
    let registry = Arc::new(FileRegistryStore::new(
        directory.join(CINGULATE_RAISED_FILE),
    ));
    let peer = ScriptedCingulate::new();
    peer.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
        no_expiry: true,
        ..Default::default()
    }));
    peer.then(wire::CONSENT_GET, reply)
        .then(
            wire::CONSENT_ANSWERS,
            Reply::Result(json!({"cursor": 1, "records": []})),
        )
        .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    let desk = ConsentDesk::with_store(Arc::new(peer.clone()), registry);
    let drain = ConsentDrain::default();
    let plane = Arc::new(plane);
    crate::browser_consent::register_rebind_fixture(&drain, &plane);
    let (live, _guard) = pending::live();
    assert_eq!(drain.run(&desk, &live).await.unwrap().acked, Some(1));
    assert_eq!(
        peer.methods(),
        [wire::CONSENT_GET, wire::CONSENT_ANSWERS, wire::CONSENT_ACK]
    );
    assert_eq!(pending::preview_exists(directory), keep_preview);
    assert_eq!(desk.raised("assigned-by-cingulate").is_some(), keep_card);
}
#[tokio::test]
async fn windows_rebind_admitted_drain_cleans_only_remote_terminal_previews() {
    use crate::cingulate_client::Reply;
    use serde_json::json;

    let record = |id, state| {
        Reply::Result(json!({
            "elicitation_id": id, "state": state, "answered_choice_id": "allow"
        }))
    };
    let id = "assigned-by-cingulate";
    for (reply, keep_preview, keep_card) in [
        (record(id, "pending"), true, true),
        (record(id, "answered"), true, true),
        (record("other-card", "withdrawn"), true, true),
        (Reply::Transport, true, true),
        (record(id, "expired"), false, true),
        (record(id, "withdrawn"), false, false),
        (Reply::Refused("elicitation_not_found"), false, false),
    ] {
        let fixture = Fixture::new();
        fixture.copy_root();
        save_question_for_restart(&fixture).await;
        let before = fixture.bytes();
        assert_remote_cleanup(
            &fixture.scratch,
            management(&fixture),
            reply,
            keep_preview,
            keep_card,
        )
        .await;
        assert_eq!(fixture.bytes(), before);
        assert!(!fixture.restored.join(PROFILE_ROOT_REBINDS_FILE).exists());
    }
}
async fn seed_deadline_refusal(
    fixture: &Fixture,
    plane: &ManagementPlane,
    conversation: &str,
    live: &crate::cingulate_client::live_call::LiveCall,
    ask_id: &str,
) {
    pending::seed_deadline_refusal(
        &fixture.scratch,
        &plane.profiles,
        conversation,
        live,
        ask_id,
    )
    .await;
}
#[tokio::test]
async fn windows_rebind_refusal_is_cleared_on_conversation_teardown() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::new()));
    planes.management = Arc::new(management(&fixture));
    let plane = &planes.management;
    let (live, _guard) = pending::live();
    let (other, _other_guard) = pending::live_for(&pending::stamp(2, "test-project"));
    seed_deadline_refusal(&fixture, plane, "conversation", &live, "card").await;
    seed_deadline_refusal(&fixture, plane, "other", &other, "other-card").await;

    crate::consent_drain::forget_session(&planes, live.session());
    crate::revoke_scope(&planes, &["conversation".into()].into()).await;

    let (reply, question) = open_rebind(plane, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some());
    let (reply, _) = plane
        .profiles
        .open_profile_root_rebind("other", true, Some(&other))
        .await;
    assert_eq!(reply["reason"], "io");
}

#[tokio::test]
async fn windows_rebind_scope_end_preserves_another_scopes_shared_label_refusal() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::new()));
    planes.management = Arc::new(management(&fixture));
    let (ended, _ended_guard) = pending::live();
    let mut stamp = pending::stamp(1, "test-project");
    stamp.scope_ref = "other-test-ref".into();
    let (still_live, _still_live_guard) = pending::live_for(&stamp);
    let plane = &planes.management;
    seed_deadline_refusal(&fixture, plane, "conversation", &ended, "ended-card").await;
    seed_deadline_refusal(&fixture, plane, "conversation", &still_live, "live-card").await;
    assert!(plane.profiles.has_windows_rebind_refusals(ended.session()));
    assert!(plane
        .profiles
        .has_windows_rebind_refusals(still_live.session()));

    crate::consent_drain::forget_session(&planes, ended.session());
    crate::revoke_scope(&planes, &["conversation".into()].into()).await;

    assert!(!plane.profiles.has_windows_rebind_refusals(ended.session()));
    let (reply, question) = plane
        .profiles
        .open_profile_root_rebind("conversation", true, Some(&still_live))
        .await;
    assert_eq!(reply["reason"], "io");
    assert!(question.is_none());
}

#[tokio::test]
async fn windows_rebind_refusal_is_cleared_on_scope_end_or_epoch_advance() {
    let fixture = Fixture::new();
    fixture.copy_root();
    let mut planes = crate::Planes::new(Arc::new(crate::HealthState::new()));
    planes.management = Arc::new(management(&fixture));
    let (old, _old_guard) = pending::live();
    let stamp = pending::stamp(2, "test-project");
    let (current, _current_guard) = pending::live_for(&stamp);
    let plane = &planes.management;
    seed_deadline_refusal(&fixture, plane, "conversation", &old, "old-card").await;
    seed_deadline_refusal(&fixture, plane, "conversation", &current, "card").await;
    seed_deadline_refusal(&fixture, plane, "other", &current, "other-card").await;

    crate::consent_drain::forget_sessions_before(&planes, &stamp);
    let (reply, question) = open_rebind(plane, "conversation").await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some());
    let (reply, _) = plane
        .profiles
        .open_profile_root_rebind("conversation", true, Some(&current))
        .await;
    assert_eq!(reply["reason"], "io");

    crate::consent_drain::forget_session(&planes, current.session());
    assert!(!plane
        .profiles
        .has_windows_rebind_refusals(current.session()));
    let (reply, question) = plane
        .profiles
        .open_profile_root_rebind("other", true, Some(&current))
        .await;
    assert_eq!(reply["outcome"], "consent_pending");
    assert!(question.is_some());
}
