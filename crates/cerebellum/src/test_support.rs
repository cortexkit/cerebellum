/// A generous real-clock bound for tests to detect a wait that never finishes.
/// This is a hang detector, not a claim about how quickly work should complete;
/// timing claims belong in tests with a simulated or injected clock.
pub(crate) const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

pub(crate) fn grant_store_fenced_on_open(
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
