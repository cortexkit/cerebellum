use super::super::storage::{fail_grant_write_after, fail_grant_write_at, FaultPoint};
use super::*;
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::authorization::{Severity, COMPOSE, OBSERVE};

const SITE: &str = "https://example.com";

fn website(level: u8, card: &str) -> AgentGrant {
    AgentGrant {
        subject: GrantSubject::Origin(SITE.into()),
        browser_target: Some(BrowserTarget::UserBrowser),
        max_level: level,
        card_ref: Some(card.into()),
        expires_at_ms: None,
        team_id: None,
        designated_requirement: None,
        ..row()
    }
}

fn reopen(path: &std::path::Path) -> AgentGrants {
    open(
        Arc::new(FilesystemAgentGrantStorage::new(path)),
        &empty_legacy(),
    )
}

fn answer(
    store: &AgentGrants,
    grant: AgentGrant,
    previous: Option<&AgentGrant>,
) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
    let admission = previous.map_or(BrowserAnswerAdmission::Insert, |previous| {
        BrowserAnswerAdmission::Replace {
            previous,
            previous_answer_not_after_ms: previous.granted_at_ms,
        }
    });
    store.apply_browser_answer(vec![(grant, admission)], Some(NOW + 1), NOW + 1, None)
}

#[test]
fn failed_always_insert_is_not_active_after_reopen() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    fail_next_grant_directory_sync();
    assert!(matches!(
        answer(&store, website(COMPOSE, "el-insert"), None),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert!(store.live_rows(None, NOW + 1).unwrap().is_empty());
    drop(store);

    assert!(reopen(&path).live_rows(None, NOW + 1).unwrap().is_empty());
    assert!(!path.exists(), "restore absence, not an empty migration");
}

#[test]
fn failed_always_upgrade_does_not_broaden_after_reopen() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    store.upsert(website(OBSERVE, "el-original"), NOW).unwrap();
    let previous = store.live_rows(None, NOW).unwrap().remove(0);
    fail_next_grant_directory_sync();
    assert!(matches!(
        answer(&store, website(COMPOSE, "el-upgrade"), Some(&previous)),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert_eq!(
        store.live_rows(None, NOW + 1).unwrap(),
        std::slice::from_ref(&previous)
    );
    drop(store);

    let reopened = Arc::new(reopen(&path));
    assert_eq!(
        reopened.live_rows(None, NOW + 1).unwrap(),
        std::slice::from_ref(&previous)
    );
    assert!(reopened
        .authorize(
            &previous.holder,
            GrantDemand::Browser {
                target: BrowserTarget::UserBrowser,
                origin: SITE.into(),
                severity: Severity::new(COMPOSE, false, false),
                hazards: Default::default(),
            },
        )
        .is_none());
}

#[test]
fn failed_revoke_is_gone_in_memory_and_after_reopen() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    let id = store.upsert(website(OBSERVE, "el-withdraw"), NOW).unwrap();
    fail_next_grant_directory_sync();
    assert!(matches!(
        store.revoke(&id, NOW + 1),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert!(store.live_rows(None, NOW + 1).unwrap().is_empty());
    drop(store);
    assert!(reopen(&path).live_rows(None, NOW + 1).unwrap().is_empty());
}

#[test]
fn recovered_whole_computer_withdrawal_still_notifies_its_cascade() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    let id = store
        .upsert(
            AgentGrant {
                subject: GrantSubject::WholeComputer,
                ..row()
            },
            NOW,
        )
        .unwrap();
    let mut withdrawn = None;
    fail_next_grant_directory_sync();
    assert!(matches!(
        store.revoke_with_stopping(&id, NOW + 1, None, &mut Vec::new(), |agent| withdrawn =
            Some(agent.to_owned())),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert_eq!(withdrawn.as_deref(), Some("head"));
    assert!(store.live_rows(None, NOW + 1).unwrap().is_empty());
}

/// An older answer must not bring back what the person saw disappear, also when
/// the file couldn't be written. A removal that failed removed nothing.
#[test]
fn a_removal_is_remembered_exactly_when_the_permission_is_gone() {
    use crate::cingulate_client::answer_time::{applying, AnswerTime};

    for subject in [
        GrantSubject::App("app.new".into()),
        GrantSubject::WholeComputer,
    ] {
        for gone in [true, false] {
            let scratch = Scratch::new();
            let store = reopen(&scratch.0.join(AGENT_GRANT_STORE_FILE));
            let grant = AgentGrant {
                subject: subject.clone(),
                ..row()
            };
            let id = store.upsert(grant.clone(), NOW).unwrap();
            if gone {
                fail_next_grant_directory_sync();
            } else {
                fail_grant_write_at(&[FaultPoint::Marker]);
            }
            assert!(store.revoke(&id, NOW + 1).is_err());
            assert_eq!(store.live_rows(None, NOW + 1).unwrap().is_empty(), gone);
            let older = AgentGrant {
                card_ref: Some("el-older".into()),
                ..grant
            };
            applying(AnswerTime::Unknown, None, || {
                store.upsert_app_answer(older, NOW + 1)
            })
            .unwrap();
            let rows = store.live_rows(None, NOW + 1).unwrap();
            let cards: Vec<_> = rows
                .iter()
                .filter_map(|row| row.card_ref.as_deref())
                .collect();
            let expected: &[&str] = if gone { &[] } else { &["el-older"] };
            assert_eq!(cards, expected, "{subject:?}");
        }
    }
}

#[test]
fn intervening_write_does_not_save_unconfirmed_inserts_or_upgrades() {
    for upgrade in [false, true] {
        let scratch = Scratch::new();
        let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
        let store = reopen(&path);
        let original = upgrade.then(|| {
            store.upsert(website(OBSERVE, "el-original"), NOW).unwrap();
            store.live_rows(None, NOW).unwrap().remove(0)
        });
        fail_next_grant_directory_sync();
        assert!(answer(&store, website(COMPOSE, "el-failed"), original.as_ref()).is_err());
        let app_id = store.upsert(row(), NOW + 1).unwrap();
        drop(store);

        let rows = reopen(&path).live_rows(None, NOW + 1).unwrap();
        assert_eq!(
            rows.iter().find(|row| row.browser_target.is_some()),
            original.as_ref()
        );
        assert!(rows.iter().any(|row| row.id == app_id));
    }
}

#[test]
fn retry_recovers_the_store_before_recording_a_fresh_write() {
    let _health = crate::computer_grants::preserve_durable_grant_store_health_for_test();
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let id = reopen(&path).upsert(row(), NOW).unwrap();
    let mut store = reopen(&path);
    store.reports_durable_health = true;
    store.note_durable_store_health();
    let previous = store.live_rows(None, NOW).unwrap().remove(0);
    let marker = FilesystemAgentGrantStorage::new(&path).marker_path();
    fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
    assert!(matches!(
        answer(&store, website(COMPOSE, "el-failed"), None),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert!(marker.is_file());
    assert!(store.store_error().is_some());
    assert_eq!(
        crate::computer_grants::durable_grant_store_health(),
        "unreadable"
    );
    assert!(!store.can_record());
    assert!(matches!(
        store.live_rows(None, NOW + 1),
        Err(AgentGrantStoreError::Unreadable { .. })
    ));
    assert!(store
        .browser_answer_row(
            &previous.holder,
            &GrantSubject::Origin(SITE.into()),
            BrowserTarget::UserBrowser
        )
        .is_err());

    fail_grant_write_at(&[FaultPoint::RecoveryBefore]);
    assert!(answer(&store, website(COMPOSE, "el-retry"), None).is_err());
    assert!(
        store.store_error().is_some(),
        "retry must remain fenced on another failure"
    );
    assert!(matches!(
        answer(&store, website(COMPOSE, "el-retry"), None),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    assert!(store.store_error().is_none());
    assert_eq!(
        crate::computer_grants::durable_grant_store_health(),
        "loaded"
    );
    assert!(!marker.exists());
    drop(store);
    let rows = reopen(&path).live_rows(None, NOW + 1).unwrap();
    assert!(rows.iter().any(|row| row.id == id));
    assert!(rows
        .iter()
        .any(|row| row.card_ref.as_deref() == Some("el-retry")));
    assert!(!rows
        .iter()
        .any(|row| row.card_ref.as_deref() == Some("el-failed")));
}

#[test]
fn startup_must_recover_before_serving_the_first_lookup() {
    let _health = crate::computer_grants::preserve_durable_grant_store_health_for_test();
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
    assert!(answer(&reopen(&path), website(COMPOSE, "el-failed"), None).is_err());
    assert!(path.is_file(), "the failed replace installed the new bytes");

    fail_grant_write_at(&[FaultPoint::RecoveryBefore]);
    let unavailable = reopen(&path);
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
    assert!(reopen(&path).live_rows(None, NOW + 1).unwrap().is_empty());
    assert!(!path.exists());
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
        let scratch = Scratch::new();
        let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
        let marker = FilesystemAgentGrantStorage::new(&path).marker_path();
        fail_grant_write_at(&[FaultPoint::Cleanup]);
        assert!(matches!(
            answer(&reopen(&path), website(COMPOSE, "el-grant"), None),
            Ok(BrowserAnswerWrite::Applied(_))
        ));
        let mut bytes = fs::read(&marker).unwrap();
        if damage_bytes {
            let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let first = value["after"]["bytes"][0].as_u64().unwrap();
            value["after"]["bytes"][0] = serde_json::json!(first ^ 1);
            bytes = serde_json::to_vec(&value).unwrap();
        } else {
            bytes.truncate(bytes.len() / 2);
        }
        fs::write(&marker, &bytes).unwrap();
        let live_bytes = fs::read(&path).unwrap();
        let store = reopen(&path);
        assert!(matches!(
            store.live_rows(None, NOW + 1),
            Err(AgentGrantStoreError::Corrupt { .. })
        ));
        assert!(!store.can_record());
        assert_marker_remedy(store.pending_recovery_remedy().unwrap());
        let error = store.shown_rows(Some("head"), NOW + 1).unwrap_err();
        assert_marker_remedy(&store.store_error_detail(&error));
        let refusal = crate::management::retained_browser_ops::revoke_rows(
            &store,
            BrowserTarget::UserBrowser,
            &crate::browser_standing_grants::RevokeTarget::Everything,
            |_| true,
        )
        .await;
        assert_eq!(refusal["outcome"], "store_unavailable");
        assert_eq!(refusal["remedy"], PENDING_GRANT_RECOVERY_REMEDY);
        assert!(store.upsert(row(), NOW + 1).is_err());
        assert_eq!(fs::read(&path).unwrap(), live_bytes);
        assert_eq!(fs::read(&marker).unwrap(), bytes);
    }
}

#[test]
fn outer_checksum_covers_direction_and_before_image() {
    for changed_field in ["direction", "before"] {
        let scratch = Scratch::new();
        let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
        let marker = FilesystemAgentGrantStorage::new(&path).marker_path();
        let store = reopen(&path);
        store.upsert(row(), NOW).unwrap();
        fail_grant_write_at(&[FaultPoint::Cleanup]);
        assert!(matches!(
            answer(&store, website(COMPOSE, "el-confirmed"), None),
            Ok(BrowserAnswerWrite::Applied(_))
        ));
        drop(store);

        let live_bytes = fs::read(&path).unwrap();
        let mut pending: serde_json::Value =
            serde_json::from_slice(&fs::read(&marker).unwrap()).unwrap();
        assert_eq!(pending["direction"], "Widening");
        assert!(pending["before"].is_object());
        pending[changed_field] = if changed_field == "direction" {
            serde_json::json!("Narrowing")
        } else {
            serde_json::Value::Null
        };
        let pending = serde_json::to_vec(&pending).unwrap();
        fs::write(&marker, &pending).unwrap();

        let store = reopen(&path);
        assert!(
            matches!(
                store.live_rows(None, NOW + 1),
                Err(AgentGrantStoreError::Corrupt { .. })
            ),
            "{changed_field}"
        );
        assert!(!store.can_record());
        assert_eq!(fs::read(&path).unwrap(), live_bytes);
        assert_eq!(fs::read(&marker).unwrap(), pending);
    }
}

#[test]
fn marker_file_and_directory_syncs_must_succeed_before_replacing_grants() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    store.upsert(website(OBSERVE, "el-original"), NOW).unwrap();
    let old = store.live_rows(None, NOW).unwrap();
    let bytes = fs::read(&path).unwrap();
    for point in [FaultPoint::MarkerFileSync, FaultPoint::Marker] {
        fail_grant_write_at(&[point]);
        assert!(answer(&store, website(COMPOSE, "el-failed"), old.first()).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert!(!FilesystemAgentGrantStorage::new(&path)
            .marker_path()
            .exists());
        assert_eq!(store.live_rows(None, NOW + 1).unwrap(), old);
    }
    assert_eq!(reopen(&path).live_rows(None, NOW + 1).unwrap(), old);
}

#[test]
fn startup_completes_pending_withdrawal_even_if_the_old_file_survived() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    let id = store.upsert(website(COMPOSE, "el-withdraw"), NOW).unwrap();
    let before = fs::read(&path).unwrap();
    fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
    assert!(store.revoke(&id, NOW + 1).is_err());
    assert!(store.live_rows(None, NOW + 1).is_err());
    drop(store);

    // Model a crash that leaves the durable marker but loses the rename whose
    // directory sync failed. The first lookup must not see the original row.
    fs::write(&path, before).unwrap();
    assert!(reopen(&path).live_rows(None, NOW + 1).unwrap().is_empty());
}

#[test]
fn mixed_write_keeps_withdrawal_when_widening_fails() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    store.upsert(website(COMPOSE, "el-original"), NOW).unwrap();
    let narrowed = website(OBSERVE, "el-narrowed");
    let mut added = website(COMPOSE, "el-added");
    added.subject = GrantSubject::Origin("https://other.example".into());
    fail_grant_write_after(FaultPoint::Grant, 1);
    assert!(matches!(
        store.upsert_all(vec![narrowed, added], NOW + 1),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    let rows = store.live_rows(None, NOW + 1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].card_ref.as_deref(), Some("el-narrowed"));
    assert_eq!(rows[0].max_level, OBSERVE);
    drop(store);
    assert_eq!(reopen(&path).live_rows(None, NOW + 1).unwrap(), rows);
}

#[test]
fn leftover_marker_can_drop_confirmed_widening_but_cannot_undo_withdrawal() {
    for narrowing in [false, true] {
        let scratch = Scratch::new();
        let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
        let marker = FilesystemAgentGrantStorage::new(&path).marker_path();
        let store = reopen(&path);
        if narrowing {
            let id = store.upsert(website(COMPOSE, "el-original"), NOW).unwrap();
            fail_grant_write_at(&[FaultPoint::Cleanup]);
            assert_eq!(store.revoke(&id, NOW + 1), Ok(true));
            assert!(store.live_rows(None, NOW + 1).unwrap().is_empty());
        } else {
            fail_grant_write_at(&[FaultPoint::Cleanup]);
            assert!(matches!(
                answer(&store, website(COMPOSE, "el-confirmed"), None),
                Ok(BrowserAnswerWrite::Applied(_))
            ));
            assert_eq!(store.live_rows(None, NOW + 1).unwrap().len(), 1);
        }
        assert!(marker.is_file());
        drop(store);

        assert!(reopen(&path).live_rows(None, NOW + 1).unwrap().is_empty());
        assert!(!marker.exists());
        assert_eq!(path.is_file(), narrowing);
    }
}

#[test]
fn cleanup_retries_before_next_write_without_undoing_confirmation() {
    for cleanup in [FaultPoint::Cleanup, FaultPoint::CleanupSync] {
        let scratch = Scratch::new();
        let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
        let store = reopen(&path);
        fail_grant_write_at(&[cleanup]);
        assert!(matches!(
            answer(&store, website(COMPOSE, "el-confirmed"), None),
            Ok(BrowserAnswerWrite::Applied(_))
        ));
        fail_grant_write_at(&[FaultPoint::CleanupSync]);
        assert!(matches!(
            store.upsert(row(), NOW + 1),
            Err(AgentGrantStoreError::WriteFailed { .. })
        ));
        assert_eq!(store.live_rows(None, NOW + 1).unwrap().len(), 1);
        store.upsert(row(), NOW + 1).unwrap();
        assert_eq!(store.live_rows(None, NOW + 1).unwrap().len(), 2);
        drop(store);
        let rows = reopen(&path).live_rows(None, NOW + 1).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows
            .iter()
            .any(|row| row.card_ref.as_deref() == Some("el-confirmed")));
    }
}

#[test]
fn replayed_widening_clears_pending_cleanup_without_saving_grants() {
    let _health = crate::computer_grants::preserve_durable_grant_store_health_for_test();
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let marker = FilesystemAgentGrantStorage::new(&path).marker_path();
    let mut store = reopen(&path);
    store.reports_durable_health = true;
    store.note_durable_store_health();

    fail_grant_write_at(&[FaultPoint::Cleanup]);
    assert!(matches!(
        answer(&store, website(COMPOSE, "el-confirmed"), None),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    assert!(marker.is_file());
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

    let confirmed_bytes = fs::read(&path).unwrap();
    fail_grant_write_at(&[FaultPoint::MarkerFileSync]);
    assert_eq!(
        answer(&store, website(COMPOSE, "el-confirmed"), None).unwrap(),
        BrowserAnswerWrite::AlreadyApplied
    );
    assert!(!marker.exists());
    assert_eq!(fs::read(&path).unwrap(), confirmed_bytes);
    let reply = module_health();
    assert!(
        matches!(
            reply,
            subc_protocol::session::ModuleControlResponse::HealthCheck { ref detail, .. }
                if !detail.as_deref().is_some_and(|text| text.contains("grant cleanup pending"))
        ),
        "{reply:?}"
    );
    assert_eq!(reopen(&path).live_rows(None, NOW + 1).unwrap().len(), 1);
}

#[tokio::test]
async fn normal_shutdown_removes_a_confirmed_widening_marker() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let marker = FilesystemAgentGrantStorage::new(&path).marker_path();
    let store = Arc::new(reopen(&path));
    fail_grant_write_at(&[FaultPoint::Cleanup]);
    assert!(matches!(
        answer(&store, website(COMPOSE, "el-confirmed"), None),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    assert!(marker.is_file());

    serve_until_peer_closes(store).await;

    assert!(!marker.exists());
    assert_eq!(reopen(&path).live_rows(None, NOW + 1).unwrap().len(), 1);
}

#[tokio::test]
async fn normal_shutdown_keeps_the_marker_when_compensation_failed() {
    let scratch = Scratch::new();
    let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
    let marker = FilesystemAgentGrantStorage::new(&path).marker_path();
    let store = Arc::new(reopen(&path));
    store.upsert(website(OBSERVE, "el-original"), NOW).unwrap();
    let old = store.live_rows(None, NOW).unwrap();
    let old_bytes = fs::read(&path).unwrap();

    fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
    assert!(matches!(
        answer(&store, website(COMPOSE, "el-unconfirmed"), old.first()),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert!(store.live_rows(None, NOW + 1).is_err());
    let marker_bytes = fs::read(&marker).unwrap();
    let unconfirmed_bytes = fs::read(&path).unwrap();
    assert_ne!(unconfirmed_bytes, old_bytes);

    serve_until_peer_closes(store).await;

    assert_eq!(fs::read(&marker).unwrap(), marker_bytes);
    assert_eq!(fs::read(&path).unwrap(), unconfirmed_bytes);
    assert_eq!(reopen(&path).live_rows(None, NOW + 1).unwrap(), old);
    assert!(!marker.exists());
    assert_eq!(fs::read(&path).unwrap(), old_bytes);
}

async fn serve_until_peer_closes(store: Arc<AgentGrants>) {
    use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};

    let mut planes = crate::isolated_test_planes(&Arc::new(crate::HealthState::new()));
    let management = crate::management::ManagementPlane::new(Arc::new(
        crate::management::PlatformResolver::new(),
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

#[test]
fn failed_first_directory_barrier_never_writes_a_grant_and_can_be_retried() {
    let scratch = Scratch::new();
    let parent = scratch.0.join("new/journal");
    let path = parent.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&path);
    fail_grant_write_at(&[FaultPoint::FirstDirectory]);
    assert!(store.upsert(row(), NOW).is_err());
    assert!(!parent.exists());
    assert!(store.live_rows(None, NOW).unwrap().is_empty());
    store.upsert(row(), NOW).unwrap();
    assert_eq!(reopen(&path).live_rows(None, NOW).unwrap().len(), 1);
}

#[cfg(not(windows))]
#[test]
fn failed_journal_parent_sync_prevents_the_first_grant_save() {
    use cerebellum_core::journal::{FilesystemJournalStorage, StorageError};
    use cerebellum_core::private_fs::durable_directory_test::with_failed_sync;

    let scratch = Scratch::new();
    let journal = scratch.0.join("journal");
    let browser_path = journal.join("browser.json");
    let grant_path = journal.join(AGENT_GRANT_STORE_FILE);
    let store = reopen(&grant_path);

    with_failed_sync(&scratch.0, || {
        let prepared = FilesystemJournalStorage::prepare(&browser_path);
        let saved = store.upsert(row(), NOW);
        assert!(
            matches!(&saved, Err(AgentGrantStoreError::WriteFailed { detail })
                if detail.contains("injected directory sync failure")),
            "the first grant save must report the parent sync failure: {saved:?}"
        );
        assert!(matches!(
            prepared,
            Err(StorageError::CreateDirectory { .. })
        ));
        assert!(!journal.exists());
        assert!(store.live_rows(None, NOW).unwrap().is_empty());
    });

    FilesystemJournalStorage::prepare(browser_path).unwrap();
    store.upsert(row(), NOW).unwrap();
    assert_eq!(reopen(&grant_path).live_rows(None, NOW).unwrap().len(), 1);
}
