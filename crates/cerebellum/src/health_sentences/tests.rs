use subc_protocol::session::{HealthStatus, HEALTH_SUMMARY_MAX_CHARS};

use super::*;
use crate::control::degrade_health;

/// What the service checks before it passes a sentence on. It drops one that breaks this,
/// and the person then reads nothing.
fn problem(text: &str) -> Option<&'static str> {
    let without_end = text.strip_suffix(['.', '!', '?']).unwrap_or(text);
    let one_command_at_the_end = || {
        let (before, command) = without_end.strip_suffix('`')?.rsplit_once('`')?;
        let named = command.strip_prefix("ck ")?;
        (!before.contains('`') && !named.trim().is_empty()).then_some(())
    };
    if text.trim().is_empty() {
        Some("empty")
    } else if text.chars().count() > HEALTH_SUMMARY_MAX_CHARS {
        Some("too long")
    } else if text.contains(['\u{2028}', '\u{2029}']) || text.chars().any(char::is_control) {
        Some("a line break or a control character")
    } else if text.contains(['{', '[']) {
        Some("looks like JSON")
    } else if text.contains('`') && one_command_at_the_end().is_none() {
        Some("a backtick that isn't around one command at the end")
    } else {
        None
    }
}

#[test]
fn every_sentence_keeps_the_rule_of_the_service() {
    assert!(Sentence::ALL.len() > 30);
    let broken: Vec<_> = Sentence::ALL
        .iter()
        .filter_map(|sentence| {
            let text = sentence.text();
            let length = text.chars().count();
            Some(format!("{sentence:?} ({length}): {}", problem(text)?))
        })
        .collect();
    assert!(broken.is_empty(), "{broken:#?}");

    // The check itself.
    let long = "a".repeat(HEALTH_SUMMARY_MAX_CHARS + 1);
    for text in [
        "",
        &long,
        "Two\nlines",
        "{\"queue\": 3}",
        "Run `ck health` now.",
        "The `work` login",
        "Run `ck health`, then `ck doctor`",
        "Run `rm`",
    ] {
        assert!(problem(text).is_some(), "{text}");
    }
    assert_eq!(problem("Restart it: `ck module restart cerebellum`"), None);
}

/// Words for people who don't program, and no text twice, because its place in the list is
/// found by the text.
#[test]
fn every_sentence_is_plain_and_different() {
    for (place, sentence) in Sentence::ALL.iter().enumerate() {
        let text = sentence.text();
        let words = text.split('`').next().unwrap().to_lowercase();
        for word in ["agent", "module", "cerebellum", "daemon", "queue", "bus "] {
            assert!(!words.contains(word), "{sentence:?} says {word}");
        }
        let twice = Sentence::ALL[..place]
            .iter()
            .any(|other| other.text() == text);
        assert!(!twice, "{sentence:?}");
    }
}

fn report() -> Report {
    ModuleControlResponse::HealthCheck {
        status: HealthStatus::Ok,
        detail: None,
        metrics: None,
        summary: None,
    }
    .into()
}

fn read(report: Report) -> (HealthStatus, Option<String>, Option<String>) {
    let ModuleControlResponse::HealthCheck {
        status,
        detail,
        summary,
        ..
    } = report.into_response()
    else {
        panic!("not a health report");
    };
    (status, detail, summary)
}

fn codes_of(report: &Report) -> Vec<String> {
    let causes = report.causes().into_iter().flatten();
    causes.map(|cause| cause.code).collect()
}

#[test]
fn every_sentence_has_a_code_of_its_own() {
    let codes: BTreeSet<_> = Sentence::ALL
        .iter()
        .map(|sentence| sentence.code().cause().code)
        .collect();
    assert_eq!(codes.len(), Sentence::ALL.len());
}

/// An app that knows the causes shows the first one, and the others show the sentence. Both
/// have to say the same.
#[test]
fn the_causes_are_all_that_is_wrong_and_the_first_is_the_sentence() {
    assert!(report().causes().is_none());
    let mut all = report();
    for (count, sentence) in Sentence::ALL.iter().enumerate().rev() {
        degrade_health(&mut all, "reason", Some(*sentence));
        // Said twice, it's still one trouble.
        all.show(*sentence);
        let causes = all.causes().unwrap();
        assert_eq!(causes.len(), (Sentence::ALL.len() - count).min(8));
        assert_eq!(causes.first(), &sentence.code().cause());
        let (_, _, summary) = read(all.clone());
        assert_eq!(summary.as_deref(), Some(sentence.text()));
    }
    let first: Vec<_> = Sentence::ALL[..8]
        .iter()
        .map(|sentence| sentence.code().cause().code)
        .collect();
    assert_eq!(codes_of(&all), first);
}

#[test]
fn a_trouble_without_a_sentence_of_its_own_in_the_report_still_has_its_cause() {
    let mut report = report();
    report.show(Sentence::PermissionsUnsafe);
    report.also(Sentence::PermissionsCantBeSaved);
    let codes = ["permission_files_unsafe", "computer_id_missing"];
    assert_eq!(codes_of(&report), codes);
    let (_, _, summary) = read(report);
    assert_eq!(summary.as_deref(), Some(Sentence::PermissionsUnsafe.text()));
}

/// Whichever is found first, the person reads the one that matters most and operators read
/// all of them.
#[test]
fn of_several_reasons_the_person_reads_the_one_that_matters_most() {
    let most_first = [
        // Something that was removed or refused still happens.
        Sentence::RemovalRefused,
        Sentence::DenyUnread,
        Sentence::BusUnreachable,
        // Something that was allowed doesn't count.
        Sentence::PermissionsUnsafe,
        Sentence::SharedPaused,
        Sentence::EmailStillHandedOver,
        // Something was left behind.
        Sentence::BrowserLeft,
        Sentence::MailTextLeft,
        // Something doesn't work.
        Sentence::CortexKitTooOld,
        Sentence::SettingsRefused,
        Sentence::CardsUnreadable,
        Sentence::MailLimitsDamaged,
        Sentence::MailLimitsNewer,
        Sentence::ChromeNotListened,
        Sentence::SharedNearlyFull,
        // Something is slow.
        Sentence::ActionDoesntEnd,
        Sentence::SavesSlowly,
        Sentence::ActivityLogUnavailable,
    ];
    for (place, more) in most_first.iter().enumerate() {
        for less in &most_first[place + 1..] {
            for order in [[more, less], [less, more]] {
                let mut report = report();
                for sentence in order {
                    degrade_health(&mut report, &format!("{sentence:?}"), Some(*sentence));
                }
                let (status, detail, summary) = read(report);
                assert_eq!(status, HealthStatus::Degraded);
                assert_eq!(detail, Some(format!("{:?}; {:?}", order[0], order[1])));
                assert_eq!(summary.as_deref(), Some(more.text()), "{more:?} {less:?}");
            }
        }
    }
}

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
        read(crate::control::collected_health(
            &health,
            &planes.routes,
            Some(&planes),
        ))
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

#[test]
fn a_reason_that_nobody_notices_is_only_for_operators() {
    let mut unnoticed = report();
    degrade_health(&mut unnoticed, "startup_in_progress", None);
    let expected = Some("startup_in_progress".to_owned());
    assert_eq!(read(unnoticed), (HealthStatus::Degraded, expected, None));

    let mut both = report();
    degrade_health(&mut both, "one", Some(Sentence::MailTextLeft));
    degrade_health(&mut both, "two", None);
    let (_, detail, summary) = read(both);
    assert_eq!(detail.as_deref(), Some("one; two"));
    assert_eq!(summary.as_deref(), Some(Sentence::MailTextLeft.text()));
}

/// The report of the core crate has its own three sentences and their order.
#[test]
fn a_reason_of_this_crate_takes_the_place_of_a_slow_action() {
    let state = crate::HealthState::new();
    let _worker = state.enter_detached_worker();
    let mut report = Report::of(&state);
    assert_eq!(
        read(report.clone()).2.as_deref(),
        Some(Sentence::ActionDoesntEnd.text())
    );
    degrade_health(&mut report, "left", Some(Sentence::BrowserLeft));
    report.show(Sentence::SavesSlowly);
    let codes = [
        "deleted_fonso_browser_left",
        "action_doesnt_end",
        "saves_slowly",
    ];
    assert_eq!(codes_of(&report), codes);
    let (_, detail, summary) = read(report);
    assert_eq!(
        detail.as_deref(),
        Some("1 detached workers still running; left")
    );
    assert_eq!(summary.as_deref(), Some(Sentence::BrowserLeft.text()));
}

/// What the service gets on the wire. One that doesn't know the causes still reads the state,
/// the note and the sentence.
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
    let mut wrong = report();
    for sentence in [Sentence::SavesSlowly, Sentence::RemovalRefused] {
        degrade_health(&mut wrong, "reason", Some(sentence));
    }
    let answer = wrong.clone().into_answer();
    crate::control::send_control_response(&request, &writer, answer)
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
    assert_eq!(old, wrong.into_response());
    assert_eq!(
        serde_json::to_vec(&report().into_answer()).unwrap(),
        serde_json::to_vec(&report().into_response()).unwrap(),
        "nothing wrong: no new member"
    );
}
