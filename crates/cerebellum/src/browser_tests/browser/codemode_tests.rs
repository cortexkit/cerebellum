use crate::snapshot_store::{
    self, AxRecord, RefCandidate, RefRecord, RefResolution, SnapshotKind, SnapshotRef,
};
use cerebellum_browser::for_tests::{has_context, insert_context, resolve_context_ref};

#[tokio::test]
async fn run_resolves_head_browser_snapshot_and_ref_not_run_bind_context() {
    let planes = crate::call_mode_tests::bound_run().await;
    let head = planes.routes.get(8, 3).unwrap();
    let run = planes.routes.get(9, 3).unwrap();
    insert_context(&planes.browser, "head-conversation", head.identity.clone()).await;
    planes
        .browser
        .same_document_url(
            &head.identity,
            "https://example.com/page",
            snapshot_store::SameDocumentChange::ReplaceState,
        )
        .await
        .unwrap();
    let record = RefRecord {
        frame_document: None,
        captured: SnapshotRef::new("e1", "button", "Save", 0).unwrap(),
        frame_path: vec![],
        backend_identity: None,
        raw_role: Some("button".into()),
        raw_name: Some("Save".into()),
        shown: None,
        classification: Err(crate::classification::ClassificationUnavailable::NotCaptured),
    };
    let minted = planes
        .browser
        .retain_text_snapshot(
            &head.identity,
            SnapshotKind::Ax,
            &[AxRecord {
                depth: 0,
                role: "button".into(),
                name: "Save".into(),
                value: None,
                reference: Some("e1".into()),
            }],
            None,
            vec![record.clone()],
            4096,
            None,
        )
        .await
        .unwrap();
    let id = minted["snapshot_id"].as_str().unwrap();
    assert_eq!(
        resolve_context_ref(
            &planes.browser,
            &run.identity,
            id,
            "e1",
            &[RefCandidate {
                identity: None,
                frame_path: vec![],
                role: "button".into(),
                name: "Save".into(),
                traversal_index: 0
            }]
        )
        .await
        .expect("run uses the head's actual handle table")
        .unwrap(),
        RefResolution::Resolved(Box::new(record))
    );
    assert!(!has_context(&planes.browser, "misleading-session").await);
}
