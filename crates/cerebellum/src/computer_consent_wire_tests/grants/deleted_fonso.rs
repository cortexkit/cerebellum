use super::app_request;
use crate::computer_grants::tests::cards::deleted_fonso::{allow_once, offered_once, GONE, OTHER};
use crate::{CancelHandle, TerminalArbiter};
use std::sync::Arc;

/// The Fonso is deleted after the person said yes to this one call and before
/// the call is done.
#[tokio::test]
async fn a_call_that_was_allowed_once_ends_with_its_fonso() {
    for (grants, need) in offered_once() {
        let terminal = Arc::new(TerminalArbiter::new(app_request(99)));
        let call = async {
            let admitted = allow_once(&grants, &need, || {}).await.unwrap();
            assert!(admitted.commit());
            assert!(terminal.gate.begin_mutation());

            grants.agent_grants().end_for_test(OTHER);
            assert!(admitted.commit());
            assert!(terminal.gate.begin_mutation());

            grants.agent_grants().end_for_test(GONE);
            assert!(!admitted.commit(), "{need:?}");
            assert!(!terminal.gate.begin_mutation(), "{need:?}");
        };
        crate::terminal_arbiter::scope_call(
            terminal.clone(),
            crate::grant_enforcement::scope(CancelHandle::pending(), call),
        )
        .await;
    }
}
