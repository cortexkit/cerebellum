use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use crate::agent_grants::{
    AgentGrantStoreError, AgentGrants, BrowserTarget, PendingGrantFiles,
    PENDING_GRANT_RECOVERY_REMEDY,
};

const NOW: u64 = PendingGrantFiles::NOW;

#[test]
fn startup_must_recover_before_serving_the_first_lookup() {
    let _health = crate::computer_grants::preserve_durable_grant_store_health_for_test();
    let files = PendingGrantFiles::new();
    let unavailable = files.reopen_with_failed_recovery();
    assert!(unavailable.store_error().is_some());
    assert!(unavailable.live_rows(None, NOW + 1).is_err());
    unavailable.note_durable_store_health();
    assert_eq!(
        crate::computer_grants::durable_grant_store_health(),
        "unreadable"
    );
    let crate::ModuleControlResponse::HealthCheck {
        detail: Some(detail),
        ..
    } = module_health()
    else {
        panic!("expected a health detail for the unavailable store");
    };
    assert_marker_remedy(&detail);
    let grants = crate::computer_grants::ComputerGrants::in_memory()
        .with_agent_grants(Arc::new(unavailable));
    assert_marker_remedy(grants.list()["store"]["detail"].as_str().unwrap());
    let refusal = grants.revoke("head", "app.new", false);
    assert_eq!(refusal["outcome"], "store_unavailable");
    assert_marker_remedy(refusal["remedy"].as_str().unwrap());
    assert!(files.reopen().live_rows(None, NOW + 1).unwrap().is_empty());
    assert!(!files.grant_path().exists());
}

fn assert_marker_remedy(detail: &str) {
    let remedy = "Restart to retry recovery of agent-grants.json.pending. If grants are still \
        unavailable after restart, keep the grant store and its marker as they are and ask for help.";
    assert!(detail.contains(remedy), "{detail}");
}

fn module_health() -> crate::ModuleControlResponse {
    crate::control::health_report(
        &crate::HealthState::new(),
        &crate::RouteBindings::default(),
        None,
    )
}

#[tokio::test]
async fn corrupt_pending_marker_blocks_loading_even_valid_live_grants() {
    for damage_bytes in [false, true] {
        let files = PendingGrantFiles::new();
        let (store, live_bytes, bytes) = files.reopen_with_corrupt_marker(damage_bytes);
        assert!(matches!(
            store.live_rows(None, NOW + 1),
            Err(AgentGrantStoreError::Corrupt { .. })
        ));
        assert!(!store.can_record());
        assert_marker_remedy(store.pending_recovery_remedy().unwrap());
        let error = store.shown_rows(Some("head"), NOW + 1).unwrap_err();
        assert_marker_remedy(&store.store_error_detail(&error));
        let refusal = cerebellum_permissions::retained_browser_ops::revoke_rows(
            &store,
            BrowserTarget::UserBrowser,
            &crate::browser_standing_grants::RevokeTarget::Everything,
            |_| true,
        )
        .await;
        assert_eq!(refusal["outcome"], "store_unavailable");
        assert_eq!(refusal["remedy"], PENDING_GRANT_RECOVERY_REMEDY);
        assert!(store.upsert(PendingGrantFiles::app_row(), NOW + 1).is_err());
        assert_eq!(fs::read(files.grant_path()).unwrap(), live_bytes);
        assert_eq!(fs::read(files.marker_path()).unwrap(), bytes);
    }
}

#[test]
fn replayed_widening_clears_pending_cleanup_without_saving_grants() {
    let _health = crate::computer_grants::preserve_durable_grant_store_health_for_test();
    let files = PendingGrantFiles::new();
    let _store = files.replay_confirmed_widening(|| {
        let reply = module_health();
        assert!(
            matches!(
                reply,
                subc_protocol::session::ModuleControlResponse::HealthCheck {
                    status: subc_protocol::session::HealthStatus::Degraded,
                    detail: Some(ref detail),
                    ..
                } if detail.contains("grant cleanup pending")
            ),
            "{reply:?}"
        );
        assert_eq!(
            crate::computer_grants::durable_grant_store_health(),
            "loaded"
        );
    });
    let reply = module_health();
    assert!(
        matches!(
            reply,
            subc_protocol::session::ModuleControlResponse::HealthCheck { ref detail, .. }
                if !detail.as_deref().is_some_and(|text| text.contains("grant cleanup pending"))
        ),
        "{reply:?}"
    );
    assert_eq!(files.reopen().live_rows(None, NOW + 1).unwrap().len(), 1);
}

#[tokio::test]
async fn normal_shutdown_removes_a_confirmed_widening_marker() {
    let files = PendingGrantFiles::new();
    let marker = files.marker_path();
    let store = Arc::new(files.open_with_confirmed_widening());
    assert!(marker.is_file());

    serve_until_peer_closes(store).await;

    assert!(!marker.exists());
    assert_eq!(files.reopen().live_rows(None, NOW + 1).unwrap().len(), 1);
}

#[tokio::test]
async fn normal_shutdown_keeps_the_marker_when_compensation_failed() {
    let files = PendingGrantFiles::new();
    let path = files.grant_path();
    let marker = files.marker_path();
    let (store, old, old_bytes) = files.open_after_failed_compensation();
    assert!(store.live_rows(None, NOW + 1).is_err());
    let marker_bytes = fs::read(marker).unwrap();
    let unconfirmed_bytes = fs::read(path).unwrap();
    assert_ne!(unconfirmed_bytes, old_bytes);

    serve_until_peer_closes(Arc::new(store)).await;

    assert_eq!(fs::read(marker).unwrap(), marker_bytes);
    assert_eq!(fs::read(path).unwrap(), unconfirmed_bytes);
    assert_eq!(files.reopen().live_rows(None, NOW + 1).unwrap(), old);
    assert!(!marker.exists());
    assert_eq!(fs::read(path).unwrap(), old_bytes);
}

async fn serve_until_peer_closes(store: Arc<AgentGrants>) {
    use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};

    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    let management = crate::management::ManagementPlane::new(Arc::new(
        crate::computer_capability::apps::PlatformResolver::new(),
    ));
    planes.management = Arc::new(management.with_agent_grants(store));
    let config = crate::ModuleConfig {
        connection_file_path: PathBuf::new(),
        module_id: crate::DEFAULT_MODULE_ID.into(),
        health: Default::default(),
        agent_cursor: false,
        browser: crate::browser_choice::BrowserSettings::default(),
    };
    let (mut daemon, module) = tokio::io::duplex(64 * 1024);
    let (mut module_read, module_write) = tokio::io::split(module);
    let peer = async move {
        let hello = subc_transport::read_frame(&mut daemon)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(hello.header.ty, FrameType::Hello);
        let ack = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::HelloAck,
            Flags::new(false, Priority::Passive, false),
            0,
            0,
            hello.header.corr,
            serde_json::to_vec(&serde_json::json!({
                "negotiated_ver": PROTOCOL_VERSION,
                "subc_ops": [],
                "subc_capabilities": [],
            }))
            .unwrap(),
        )
        .unwrap();
        subc_transport::write_frame(&mut daemon, &ack)
            .await
            .unwrap();
        // A serving connection ends normally when its peer closes the stream.
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(
            crate::serve_until_disconnect(
                &mut module_read,
                module_write,
                &config,
                planes,
                None,
                None
            ),
            peer,
        )
    })
    .await
    .expect("the module finished teardown after EOF");
    result.unwrap();
}
