#[cfg(unix)]
use crate::agent_grants::{GrantHolder, GrantSubject};
#[cfg(unix)]
use crate::cingulate_client::ScriptedAnswer;
#[cfg(unix)]
use crate::computer_grants::tests::cards::{reopen_settings_fixture_grants, AppProcessFixture};
#[cfg(unix)]
use crate::computer_grants::tests::{context, CardService, TestCarrier};
#[cfg(unix)]
use crate::CancelHandle;
use serde_json::json;
use std::sync::Arc;

fn fenced_grant_store_for_reply_tests(root: &std::path::Path) -> crate::agent_grants::AgentGrants {
    use crate::agent_grants::{
        AgentGrants, FilesystemAgentGrantStorage, LegacyGrantStores, AGENT_GRANT_STORE_FILE,
    };

    let path = root.join(AGENT_GRANT_STORE_FILE);
    std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
    let store = AgentGrants::open(
        Arc::new(
            FilesystemAgentGrantStorage::new(&path)
                .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
        ),
        &LegacyGrantStores::beside(&path),
        Some("machine-card".into()),
    );
    assert!(store.pending_recovery_remedy().is_some());
    store
}

#[test]
fn fenced_reply_strips_each_grant_detail_without_relying_on_remedy_wording() {
    let scratch = cortexkit_test_support::ScratchDir::new("fenced-reply-finalizer");
    let store = fenced_grant_store_for_reply_tests(scratch.path());
    for (field, value) in [
        ("grant_request", json!({"origins":["https://example.com"]})),
        ("grant", json!({"id":"example"})),
        ("grant_label", json!(null)),
    ] {
        let mut reply = json!({
            "outcome":"refused",
            "detail":{"decision":"declined"},
            "remedy":"Contact the operator before retrying.",
        });
        reply["detail"][field] = value;

        assert!(
            crate::permission_cards::apply_pending_grant_recovery_remedy(&mut reply, &store),
            "{field} alone must select the recovery remedy"
        );
        assert_eq!(
            reply,
            json!({
                "outcome":"refused",
                "detail":{"decision":"declined"},
                "remedy":crate::agent_grants::PENDING_GRANT_RECOVERY_REMEDY,
            }),
            "{field} must be stripped without changing other details"
        );
    }
}

#[test]
fn fenced_reply_without_grant_markers_keeps_its_original_bytes() {
    let scratch = cortexkit_test_support::ScratchDir::new("fenced-reply-finalizer");
    let store = fenced_grant_store_for_reply_tests(scratch.path());
    let mut reply = json!({
        "outcome":"refused",
        "reason":"invalid_arguments",
        "detail":{"field":"limit"},
        "remedy":"Correct the arguments and ask again.",
    });
    let before = serde_json::to_vec(&reply).unwrap();

    assert!(!crate::permission_cards::apply_pending_grant_recovery_remedy(&mut reply, &store));
    assert_eq!(serde_json::to_vec(&reply).unwrap(), before);
}

#[cfg(unix)]
#[tokio::test]
async fn fenced_app_card_decline_uses_recovery_and_unfenced_reply_is_unchanged() {
    use crate::agent_grants::{
        clear_grant_write_faults, fail_grant_write_at, FaultPoint, PENDING_GRANT_RECOVERY_REMEDY,
    };

    const DECLINED: &str = "The person declined access to this application for this conversation. \
         Ask them in chat before trying this application again.";
    for fenced in [false, true] {
        clear_grant_write_faults();
        let scratch = cortexkit_test_support::ScratchDir::new("fenced-app-card-decline");
        let grants = reopen_settings_fixture_grants(scratch.path());
        let store = Arc::clone(grants.agent_grants());
        let plane = crate::management::ManagementPlane::with_computer_grants(
            Arc::new(super::process::ProcessResolver(Arc::new(
                AppProcessFixture {
                    pid: 42,
                    generation: Arc::new(std::sync::atomic::AtomicU32::new(1)),
                    writable: false,
                },
            ))),
            grants,
        );
        let service = CardService::new();
        let consent = context(TestCarrier::new(&service));
        let answer = async {
            let card = service.card(1, 1).await;
            if fenced {
                fail_grant_write_at(&[FaultPoint::Grant, FaultPoint::RecoveryBefore]);
                let now = store.now_ms();
                assert!(store
                    .upsert(
                        crate::agent_grants::AgentGrant {
                            id: String::new(),
                            holder: GrantHolder::Head {
                                agent_id: "head".into(),
                            },
                            subject: GrantSubject::App("fixture.unrelated".into()),
                            browser_target: None,
                            machine_uuid: "machine-card".into(),
                            granted_at_ms: now,
                            expires_at_ms: None,
                            card_ref: Some("unrelated-fence".into()),
                            max_level: 4,
                            hazards: Vec::new(),
                            team_id: None,
                            designated_requirement: None,
                        },
                        now,
                    )
                    .is_err());
                assert!(store.pending_recovery_remedy().is_some());
            }
            assert!(service.answer(
                card.header.corr,
                ScriptedAnswer::Answered(json!({"decision":"deny"}))
            ));
        };
        let cancel = CancelHandle::pending();
        let (mut reply, ()) = tokio::join!(
            plane.apps.open_target("fixture.signed", &consent, &cancel),
            answer,
        );
        clear_grant_write_faults();
        assert_eq!(store.pending_recovery_remedy().is_some(), fenced);
        assert_eq!(reply["outcome"], "consent_denied", "{reply}");
        if fenced {
            assert_eq!(reply["remedy"], PENDING_GRANT_RECOVERY_REMEDY, "{reply}");
        } else {
            assert_eq!(reply["remedy"], DECLINED, "{reply}");
            let before = serde_json::to_vec(&reply).unwrap();
            assert!(
                !crate::permission_cards::apply_pending_grant_recovery_remedy(&mut reply, &store)
            );
            assert_eq!(serde_json::to_vec(&reply).unwrap(), before);
        }
    }
}
