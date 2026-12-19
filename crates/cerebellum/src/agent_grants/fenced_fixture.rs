//! A grant store fixture whose next open finds an unreadable pending marker,
//! so the store starts fenced. It lives here rather than in `test_support`,
//! because integration test binaries include `test_support.rs` by path and
//! have no `agent_grants` or `cingulate_client` modules.

pub(crate) fn store_fenced_on_open(
    service: &crate::cingulate_client::ScriptedCingulate,
) -> (
    cortexkit_test_support::ScratchDir,
    std::sync::Arc<crate::agent_grants::AgentGrants>,
) {
    use crate::agent_grants::{
        AgentGrantStorage, AgentGrants, FilesystemAgentGrantStorage, LegacyGrantStores,
        AGENT_GRANT_STORE_FILE, PENDING_GRANT_RECOVERY_REMEDY,
    };
    use std::sync::Arc;

    let scratch = cortexkit_test_support::ScratchDir::new("grant-fence-on-open");
    let path = scratch.path().join(AGENT_GRANT_STORE_FILE);
    let storage = Arc::new(
        FilesystemAgentGrantStorage::new(&path)
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated()),
    );
    let store = Arc::new(AgentGrants::open(
        storage.clone(),
        &LegacyGrantStores::beside(&path),
        Some("machine-test".into()),
    ));
    let opened = store.clone();
    service.on_next_open(move || {
        assert!(opened.can_record());
        std::fs::write(path.with_extension("json.pending"), b"corrupt marker").unwrap();
        assert!(storage.load().is_err());
        assert_eq!(
            opened.pending_recovery_remedy(),
            Some(PENDING_GRANT_RECOVERY_REMEDY)
        );
    });
    (scratch, store)
}
