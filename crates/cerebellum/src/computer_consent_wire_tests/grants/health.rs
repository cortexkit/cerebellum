use crate::computer_grants::{
    note_durable_grant_store_health, preserve_durable_grant_store_health_for_test,
};
use crate::health_sentences::Sentence;

#[cfg(unix)]
#[test]
fn a_person_reads_that_the_saved_permissions_cant_be_read() {
    let _restore = preserve_durable_grant_store_health_for_test();
    note_durable_grant_store_health(false, None);
    let report = crate::with_process_gauges(crate::HealthState::default().report());
    let subc_protocol::session::ModuleControlResponse::HealthCheck { summary, .. } = report else {
        panic!("expected a health report");
    };
    let sentence = Sentence::PermissionsUnreadable;
    assert_eq!(summary.as_deref(), Some(sentence.text()));
}
