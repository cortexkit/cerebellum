use super::*;
use agent_grants::{
    AgentGrantStorage, AgentGrants, FilesystemAgentGrantStorage, LegacyGrantStores,
    AGENT_GRANT_STORE_FILE, PENDING_GRANT_RECOVERY_REMEDY,
};

fn install_store(planes: &mut Planes, path: &std::path::Path) -> Arc<FilesystemAgentGrantStorage> {
    let storage = Arc::new(
        FilesystemAgentGrantStorage::new(path)
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
    );
    let store = AgentGrants::open(
        storage.clone(),
        &LegacyGrantStores::beside(path),
        Some("machine-test".into()),
    )
    .with_lease_clock(planes.lease_clock.clone());
    planes.management =
        Arc::new(ManagementPlane::new(Arc::new(NothingRunning)).with_agent_grants(Arc::new(store)));
    storage
}

#[tokio::test]
async fn asked_ahead_open_grant_fence_on_open_prevents_consent_request() {
    use cingulate_client::{wire::CONSENT_REQUEST, Reply, ScriptedCingulate};

    let service = ScriptedCingulate::new().advertise_answer_uptime();
    service.then(CONSENT_REQUEST, Reply::Transport);
    let (_scratch, store) = crate::agent_grants::fenced_fixture::store_fenced_on_open(&service);
    let mut planes = open_grant_planes().with_cingulate(
        Arc::new(service.clone()),
        Arc::new(BrowserApprovalRegistry::default()),
    );
    planes.management =
        Arc::new(ManagementPlane::new(Arc::new(NothingRunning)).with_agent_grants(store));

    let reply = asked_ahead_device_check_call(&planes).await;
    assert_eq!(service.opens(), 1);
    assert!(
        service.methods().is_empty(),
        "sent consent calls: {:?}",
        service.methods()
    );
    assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
    assert_eq!(reply["remedy"], PENDING_GRANT_RECOVERY_REMEDY, "{reply}");
    assert!(reply.get("ask_id").is_none(), "{reply}");
}

#[tokio::test]
async fn asked_ahead_open_grant_finalizes_again_if_fenced_while_its_card_is_open() {
    use cingulate_client::wire::{CONSENT_DETACH, CONSENT_REQUEST, CONSENT_WITHDRAW};
    use cingulate_client::{Reply, ScriptedCingulate};

    let mut failures = Vec::new();
    for detached in [true, false] {
        let service = ScriptedCingulate::new().accept_execution_reports();
        service.advertise_answer_uptime();
        let scratch = cortexkit_test_support::ScratchDir::new("fence-while-grant-card-is-open");
        let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
        let mut planes = open_grant_planes().with_cingulate(
            Arc::new(service.clone()),
            Arc::new(BrowserApprovalRegistry::default()),
        );
        let storage = install_store(&mut planes, &path);
        let (detaching, started) = tokio::sync::oneshot::channel();
        let (release, reply) = tokio::sync::oneshot::channel();
        service
            .then(
                CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id":"fenced-ahead"})),
            )
            .then(
                CONSENT_DETACH,
                Reply::Controlled {
                    called: detaching,
                    reply,
                },
            );
        if !detached {
            service.then(
                CONSENT_WITHDRAW,
                Reply::Result(json!({"elicitation_id":"fenced-ahead","state":"withdrawn"})),
            );
        }

        let fence_during_detach = async {
            started.await.unwrap();
            assert!(planes.consent.raised("fenced-ahead").is_some());
            let store = planes.management.agent_grants();
            assert!(store.pending_recovery_remedy().is_none());
            std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
            assert!(storage.load().is_err());
            assert_eq!(
                store.pending_recovery_remedy(),
                Some(PENDING_GRANT_RECOVERY_REMEDY)
            );
            release
                .send(
                    json!({"elicitation_id":"fenced-ahead","state":"pending","detached":detached}),
                )
                .unwrap();
        };
        let (reply, ()) = tokio::time::timeout(HANG_GUARD, async {
            tokio::join!(asked_ahead_device_check_call(&planes), fence_during_detach)
        })
        .await
        .expect("the request must raise a card and reach detach before replying");
        if detached {
            assert_eq!(reply["outcome"], "consent_pending", "{reply}");
            assert_eq!(reply["ask_id"], "fenced-ahead", "{reply}");
        } else {
            assert_eq!(reply["outcome"], "consent_unavailable", "{reply}");
            assert_eq!(reply["detail"]["reason"], "undeliverable", "{reply}");
            assert!(reply.get("ask_id").is_none(), "{reply}");
        }
        if reply["remedy"] != PENDING_GRANT_RECOVERY_REMEDY {
            failures.push(format!("detached={detached}: {reply}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[tokio::test]
async fn legacy_import_login_keeps_its_route_refusal_while_the_grant_store_is_fenced() {
    let scratch = cortexkit_test_support::ScratchDir::new("fenced-legacy-import-login");
    let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
    let mut planes = open_grant_planes();
    let mut facts = planes.routes.get(4, 1).unwrap();
    facts.call_mode = subc_protocol::call_mode::CallMode::Codemode;
    assert!(crate::codemode::legacy_run(&facts));
    planes.routes.insert(4, 1, facts);

    let request = || {
        Frame::build_with_version(
            subc_protocol::PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            4,
            1,
            71,
            serde_json::to_vec(&json!({"method":management::IMPORT_LOGIN,"params":{"origin":"https://requested.example"}})).unwrap(),
        )
        .unwrap()
    };
    let (writer, mut rx) = mpsc::channel(8);
    handle_frame(request(), &writer, &planes).await.unwrap();
    let before = next_frame(&mut rx).await;
    let refusal: Value = serde_json::from_slice(&before.body).unwrap();
    assert_eq!(refusal["outcome"], "consent_unavailable", "{refusal}");
    assert_eq!(refusal["reason"], "agent_run", "{refusal}");
    assert_eq!(
        refusal["remedy"],
        "This run can't ask the person. Stop here and report which permission is missing, so that the person can give it beforehand.",
    );

    std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
    install_store(&mut planes, &path);
    assert_eq!(
        planes.management.agent_grants().pending_recovery_remedy(),
        Some(PENDING_GRANT_RECOVERY_REMEDY)
    );
    handle_frame(request(), &writer, &planes).await.unwrap();
    let fenced = next_frame(&mut rx).await;
    assert_eq!(
        String::from_utf8_lossy(&fenced.body),
        String::from_utf8_lossy(&before.body),
    );
}
