use subc_protocol::session::{HealthStatus, ModuleControlResponse};

use super::{collected_health, degrade_health, send_control_response};
use crate::health_sentences::{Report, Sentence};

#[test]
fn activity_log_failure_and_recovery_only_change_health_after_the_reported_threshold() {
    use cerebellum_core::activity::{ActivityLog, Code, Place, Who};
    use std::{
        io,
        sync::{
            atomic::{AtomicBool, Ordering},
            Arc,
        },
        time::Duration,
    };

    struct Disk(Arc<AtomicBool>);
    impl io::Write for Disk {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if self.0.load(Ordering::Relaxed) {
                Err(io::Error::from(io::ErrorKind::StorageFull))
            } else {
                Ok(bytes.len())
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let full = Arc::new(AtomicBool::new(true));
    let health = Arc::new(crate::HealthState::new());
    let mut planes = crate::isolated_test_planes(&health);
    planes.activity = ActivityLog::with_test_writer(Disk(Arc::clone(&full)));
    let write = || {
        planes.activity.note(
            Who::module(None),
            Code::new("test"),
            Place::unknown(),
            Code::new("ok"),
        );
        assert!(planes.activity.flush(Duration::from_secs(2)));
    };
    let report = || {
        let ModuleControlResponse::HealthCheck {
            status,
            detail,
            summary,
            ..
        } = collected_health(&health, &planes.routes, Some(&planes)).response
        else {
            panic!("not a health report");
        };
        (status, detail, summary)
    };
    write();
    assert_eq!(report().0, HealthStatus::Ok);
    write();
    let (status, _, summary) = report();
    assert_eq!(status, HealthStatus::Degraded);
    assert_eq!(
        summary.as_deref(),
        Some(Sentence::ActivityLogUnavailable.text())
    );
    full.store(false, Ordering::Relaxed);
    write();
    assert_eq!(report(), (HealthStatus::Ok, None, None));
}

/// A client that doesn't know the causes can still read the status, detail and summary.
#[tokio::test]
async fn the_health_reply_has_the_causes_beside_the_sentence() {
    let (writer, mut replies) = tokio::sync::mpsc::channel(1);
    let request = subc_protocol::Frame::build(
        subc_protocol::FrameType::Request,
        crate::control_flags(),
        0,
        0,
        7,
        br#"{"op":"health.check"}"#.to_vec(),
    )
    .unwrap();
    let report = || {
        Report::from(ModuleControlResponse::HealthCheck {
            status: HealthStatus::Ok,
            detail: None,
            metrics: None,
            summary: None,
        })
    };
    let mut wrong = report();
    for sentence in [Sentence::SavesSlowly, Sentence::RemovalRefused] {
        degrade_health(&mut wrong, "reason", Some(sentence));
    }
    let answer = wrong.clone().into_answer();
    send_control_response(&request, &writer, answer)
        .await
        .unwrap();
    let body = replies.recv().await.unwrap().body;
    let sent: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        sent["causes"],
        serde_json::json!([
            {"code": "removal_refused", "group": "permission"},
            {"code": "saves_slowly", "group": "disk"},
        ])
    );
    let old: ModuleControlResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(old, wrong.response);
    assert_eq!(
        serde_json::to_vec(&report().into_answer()).unwrap(),
        serde_json::to_vec(&report().response).unwrap(),
        "nothing wrong: no new member"
    );
}
