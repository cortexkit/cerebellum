use cerebellum_computer::dispatch::OBSERVED_DISPATCH_IDLE_MS;
use cerebellum_computer::platform::windows_principal::Principal;
use serde_json::Value;
use std::io::{self, Write};
use std::time::Duration;

type WindowOwner = (u32, u32);
pub(super) const BLOCK_HOLD: Duration = Duration::from_secs(12);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Checkpoint {
    EdgeTextarea,
    FixtureTitleBar,
}

impl Checkpoint {
    fn name(self) -> &'static str {
        match self {
            Self::EdgeTextarea => "Edge textarea selection",
            Self::FixtureTitleBar => "Win32 fixture title-bar click",
        }
    }
}

#[derive(Default)]
pub(super) struct ManualCheckpoints(Vec<(Checkpoint, Option<(String, bool)>)>);

impl ManualCheckpoints {
    pub(super) fn begin(
        &mut self,
        log: &mut impl Write,
        checkpoint: Checkpoint,
        instruction: String,
        bound: Duration,
    ) -> io::Result<usize> {
        writeln!(
            log,
            ">>> ACTION NEEDED: {instruction} (wait up to {} s)",
            bound.as_secs()
        )?;
        log.flush()?;
        let index = self.0.len();
        self.0.push((checkpoint, Some((instruction, false))));
        Ok(index)
    }

    pub(super) fn record(&mut self, index: usize, confirmed: bool) {
        self.0[index].1.as_mut().expect("begun checkpoint").1 = confirmed;
    }

    pub(super) fn skip(
        &mut self,
        log: &mut impl Write,
        checkpoint: Checkpoint,
        reason: std::fmt::Arguments<'_>,
    ) -> io::Result<()> {
        if self.0.iter().any(|(seen, _)| *seen == checkpoint) {
            return Ok(());
        }
        let reason = reason.to_string();
        let reason = reason.split_whitespace().collect::<Vec<_>>().join(" ");
        writeln!(
            log,
            ">>> NO ACTION NEEDED: {} skipped because {reason}",
            checkpoint.name()
        )?;
        log.flush()?;
        self.0.push((checkpoint, None));
        Ok(())
    }

    pub(super) fn summary(&self, log: &mut impl Write) -> io::Result<()> {
        writeln!(log, "Manual checkpoint summary:")?;
        let mut reached = self
            .0
            .iter()
            .filter_map(|(_, reached)| reached.as_ref())
            .peekable();
        if reached.peek().is_none() {
            writeln!(log, "  No manual checkpoints reached.")?;
        }
        for (instruction, confirmed) in reached {
            let result = if *confirmed {
                "CONFIRMED"
            } else {
                "NOT CONFIRMED"
            };
            writeln!(log, "  {result}: {instruction}")?;
        }
        log.flush()
    }
}

pub(super) fn classic_launch_target(listed: &Value) -> Option<&str> {
    if listed["outcome"] != "completed" || listed["installed_list"] != "complete" {
        return None;
    }
    listed["apps"].as_array()?.iter().find_map(|app| {
        let id = app["bundle_identity"].as_str()?;
        let principal = id.parse::<Principal>().ok()?;
        (app["running"] == false
            && matches!(principal, Principal::Signed { .. })
            && principal
                .executable()
                .is_some_and(|name| name.eq_ignore_ascii_case("charmap.exe")))
        .then_some(id)
    })
}

pub(super) fn may_test_foreground(expected: WindowOwner, observed: Option<WindowOwner>) -> bool {
    observed == Some(expected)
}

pub(super) fn bracket_idle_delay(
    cover_is_foreground: bool,
    idle_ms: Option<u64>,
) -> Option<Duration> {
    let idle_ms = idle_ms.filter(|_| cover_is_foreground)?;
    Some(Duration::from_millis(
        OBSERVED_DISPATCH_IDLE_MS.saturating_sub(idle_ms),
    ))
}

pub(super) fn bracket_foreground_detail(observed: Option<Option<u32>>) -> String {
    match observed {
        None => "not_sampled".into(),
        Some(None) => "no_foreground".into(),
        Some(Some(hwnd)) => hwnd.to_string(),
    }
}

pub(super) fn expiry_reported_for_late_cleanup(reply: &Value, bound_ms: u64) -> bool {
    reply["fronting"]["fronted"] == true
        && reply["outcome"] == "restore_failed"
        && reply["fronting"]["restore"] == "failed"
        && reply["interval_ms"].as_u64().is_some_and(|ms| ms > bound_ms)
        // The reply records the earlier restore result. A separate cleanup
        // record confirms whether cleanup finished.
        && reply["remedy"].as_str().is_some_and(|remedy| {
            remedy.contains(cerebellum_computer::dispatch::LATE_RESTORE_REMEDY)
        })
}

/// The person's key during the bracket stopped it, and the report says truly
/// which window is in front now. Their key doesn't keep the way back from being
/// tried, and Windows may refuse it, so any of the three endings can be right.
pub(super) fn person_stopped_the_bracket(
    report: &Value,
    (previous, target): (u32, u32),
    after: Option<u32>,
) -> bool {
    let restore = report["restore"].as_str().unwrap_or_default();
    report["input_coverage_unavailable"] == false
        && report["person_input_during_fronting"] == true
        && report["stop"]
            .as_str()
            .is_some_and(|stop| stop.contains("UserSeizedControl"))
        && match restore.split([' ', '{']).next() {
            Some("Restored") => after == Some(previous),
            Some("SkippedPerson" | "Failed") => after == Some(target),
            _ => false,
        }
}

pub(super) fn late_restore_settled(record: &Value) -> bool {
    // The late watch hands over its `RestoreStatus` as Rust prints it.
    record["restore"].as_str().is_some_and(|restore| {
        matches!(
            restore.split([' ', '{']).next(),
            Some("Restored" | "SkippedPerson")
        )
    })
}

#[cfg(any(windows, test))]
pub(super) fn handoff_frame([left, top, right, bottom]: [i32; 4], dpi: i32) -> Option<[i32; 4]> {
    let scaled = |dip| dip * dpi / 96;
    let (available_width, available_height) = (right - left, bottom - top);
    let width = available_width.min(scaled(820));
    let height = available_height.min(scaled(460));
    (dpi > 0 && width >= scaled(600) && height >= scaled(400)).then_some([
        left + (available_width - width) / 2,
        top + (available_height - height) / 2,
        width,
        height,
    ])
}

pub(super) fn handoff_confirmed(
    elapsed_since_click: Option<Duration>,
    expected: WindowOwner,
    observed: Option<WindowOwner>,
) -> bool {
    elapsed_since_click.is_some_and(|age| age <= Duration::from_secs(1))
        && may_test_foreground(expected, observed)
}

pub(super) fn fresh_image_within_budget(
    exact_changed_image: bool,
    marker_seen: bool,
    image_phase: Option<Duration>,
) -> bool {
    exact_changed_image
        && marker_seen
        && image_phase.is_some_and(|elapsed| {
            elapsed <= Duration::from_millis(cerebellum::budgets::CAPTURE_IMAGE_MS)
        })
}

pub(super) fn run_approved(
    approved: bool,
    initialize_display: impl FnOnce(),
    run: impl FnOnce() -> i32,
) -> i32 {
    if approved {
        initialize_display();
        run()
    } else {
        2
    }
}

pub(super) fn may_transfer_foreground(
    foreground: impl FnOnce() -> Option<u32>,
    source: WindowOwner,
    cover: WindowOwner,
    owner: impl Fn(u32) -> Option<u32>,
) -> bool {
    source != cover
        && owner(source.0) == Some(source.1)
        && owner(cover.0) == Some(cover.1)
        && foreground() == Some(source.0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_desk_handoff_frame_is_readable_and_centered_on_its_monitor() {
        assert_eq!(
            super::handoff_frame([-1600, 40, 0, 900], 144),
            Some([-1415, 125, 1230, 690]),
        );
        assert_eq!(
            super::handoff_frame([0, 0, 760, 420], 96),
            Some([0, 0, 760, 420]),
        );
        assert_eq!(super::handoff_frame([0, 0, 800, 600], 144), None);
    }
    use super::*;
    use std::cell::Cell;

    #[test]
    fn windows_desk_manual_checkpoint_summary_lists_each_wait_in_order() {
        let mut checkpoints = ManualCheckpoints::default();
        let mut log = Vec::new();
        checkpoints.summary(&mut log).unwrap();
        assert_eq!(
            String::from_utf8(std::mem::take(&mut log)).unwrap(),
            "Manual checkpoint summary:\n  No manual checkpoints reached.\n"
        );

        let bound = Duration::from_secs(90);
        let edge = checkpoints
            .begin(
                &mut log,
                Checkpoint::EdgeTextarea,
                "Select the owned Edge textarea".into(),
                bound,
            )
            .unwrap();
        checkpoints.record(edge, true);
        // An interrupted wait must still appear in the summary as unconfirmed.
        checkpoints
            .begin(
                &mut log,
                Checkpoint::FixtureTitleBar,
                "Click the owned fixture title bar".into(),
                bound,
            )
            .unwrap();

        checkpoints.summary(&mut log).unwrap();
        assert_eq!(
            String::from_utf8(log).unwrap(),
            concat!(
                ">>> ACTION NEEDED: Select the owned Edge textarea (wait up to 90 s)\n",
                ">>> ACTION NEEDED: Click the owned fixture title bar (wait up to 90 s)\n",
                "Manual checkpoint summary:\n",
                "  CONFIRMED: Select the owned Edge textarea\n",
                "  NOT CONFIRMED: Click the owned fixture title bar\n",
            )
        );
    }

    #[test]
    fn windows_desk_skipped_checkpoint_reports_once_without_marking_it_reached() {
        let mut checkpoints = ManualCheckpoints::default();
        let mut log = Vec::new();
        checkpoints
            .begin(
                &mut log,
                Checkpoint::EdgeTextarea,
                "Select Edge textarea".into(),
                Duration::from_secs(90),
            )
            .unwrap();
        for (checkpoint, reason) in [
            (
                Checkpoint::FixtureTitleBar,
                "fixture identity read\ntimed out",
            ),
            (
                Checkpoint::EdgeTextarea,
                "Edge check failed after the prompt",
            ),
            (Checkpoint::FixtureTitleBar, "probe subsequently aborted"),
        ] {
            checkpoints
                .skip(&mut log, checkpoint, format_args!("{reason}"))
                .unwrap();
        }
        checkpoints.summary(&mut log).unwrap();
        assert_eq!(String::from_utf8(log).unwrap(), concat!(
            ">>> ACTION NEEDED: Select Edge textarea (wait up to 90 s)\n",
            ">>> NO ACTION NEEDED: Win32 fixture title-bar click skipped because fixture identity read timed out\n",
            "Manual checkpoint summary:\n  NOT CONFIRMED: Select Edge textarea\n",
        ));
    }

    #[test]
    fn windows_desk_inventory_warmup_requires_a_complete_snapshot_and_stopped_fixture() {
        let principal = Principal::Signed {
            root: [7; 32],
            cn: "Fixture signer".into(),
            organization: "Fixture organization".into(),
            program: "charmap.exe".into(),
        }
        .to_string();
        let mut reply = serde_json::json!({
            "outcome": "completed",
            "installed_list": "partial",
            "apps": [{ "bundle_identity": principal, "running": false }],
        });
        assert_eq!(
            classic_launch_target(&reply),
            None,
            "a partial snapshot can hide another match"
        );
        reply["installed_list"] = "complete".into();
        assert_eq!(classic_launch_target(&reply), Some(principal.as_str()));
        reply["apps"][0]["running"] = true.into();
        assert_eq!(classic_launch_target(&reply), None);
    }

    #[test]
    fn windows_desk_bracket_waits_for_idle_before_dispatch() {
        assert_eq!(
            bracket_idle_delay(true, Some(OBSERVED_DISPATCH_IDLE_MS - 32)),
            Some(Duration::from_millis(32)),
            "recent console input is a setup condition, not a fronting result"
        );
        assert_eq!(
            bracket_idle_delay(true, Some(OBSERVED_DISPATCH_IDLE_MS)),
            Some(Duration::ZERO)
        );
        assert_eq!(bracket_idle_delay(true, None), None);
        assert_eq!(
            bracket_idle_delay(false, Some(OBSERVED_DISPATCH_IDLE_MS)),
            None
        );
    }

    #[test]
    fn windows_desk_bracket_distinguishes_no_callback_from_no_foreground() {
        assert_eq!(bracket_foreground_detail(None), "not_sampled");
        assert_eq!(bracket_foreground_detail(Some(None)), "no_foreground");
        assert_eq!(bracket_foreground_detail(Some(Some(8))), "8");
    }

    #[test]
    fn windows_desk_bracket_expiry_requires_a_missed_deadline_and_late_cleanup_remedy() {
        let reply = serde_json::json!({
            "fronting": {"fronted": true, "restore": "failed"},
            "interval_ms": 679,
            "outcome": "restore_failed",
            "stop": "None",
            "remedy": cerebellum_computer::dispatch::LATE_RESTORE_REMEDY
        });
        assert!(expiry_reported_for_late_cleanup(&reply, 500));

        let mut no_handoff = reply.clone();
        no_handoff["remedy"] = serde_json::json!(
            "Mail was left in front; switch back to the application you were using"
        );
        assert!(!expiry_reported_for_late_cleanup(&no_handoff, 500));

        let mut early = reply.clone();
        early["fronting"]["restore"] = serde_json::json!("restored");
        assert!(!expiry_reported_for_late_cleanup(&early, 500));
        assert!(
            !expiry_reported_for_late_cleanup(&reply, 679),
            "no measured overrun"
        );

        let mut unfronted = reply;
        unfronted["fronting"]["fronted"] = false.into();
        assert!(!expiry_reported_for_late_cleanup(&unfronted, 500));
    }

    #[test]
    fn windows_desk_person_row_needs_the_stop_and_the_true_window_in_front() {
        let report = |restore: &str, stop: &str| {
            serde_json::json!({
                "input_coverage_unavailable": false,
                "person_input_during_fronting": true,
                "restore": restore,
                "stop": stop,
            })
        };
        let stop = "Some(Aborted(AbortDecision { reason: UserSeizedControl }))";
        let windows = (10, 20);
        let failed = report("Failed { left_in_front: Some(7) }", stop);
        let skipped = report("SkippedPerson { now_front: Some(7) }", stop);
        let restored = report("Restored", stop);
        assert!(person_stopped_the_bracket(&failed, windows, Some(20)));
        assert!(person_stopped_the_bracket(&skipped, windows, Some(20)));
        assert!(person_stopped_the_bracket(&restored, windows, Some(10)));
        for (wrong, after) in [
            (&failed, Some(10)),
            (&restored, Some(20)),
            (&skipped, None),
            (&report("Restored", "None"), Some(10)),
            (&report("NotNeeded", stop), Some(20)),
        ] {
            assert!(
                !person_stopped_the_bracket(wrong, windows, after),
                "{wrong}"
            );
        }
        for field in ["input_coverage_unavailable", "person_input_during_fronting"] {
            let mut wrong = failed.clone();
            wrong[field] = serde_json::json!(field == "input_coverage_unavailable");
            assert!(!person_stopped_the_bracket(&wrong, windows, Some(20)));
        }
    }

    #[test]
    fn windows_desk_bracket_expiry_requires_a_definite_late_restore_decision() {
        use cerebellum_computer::dispatch::RestoreStatus;
        let settled = |restore: RestoreStatus| {
            late_restore_settled(&serde_json::json!({"restore": format!("{restore:?}")}))
        };
        assert!(settled(RestoreStatus::Restored));
        assert!(settled(RestoreStatus::SkippedPerson { now_front: Some(7) }));
        assert!(!settled(RestoreStatus::Failed {
            left_in_front: Some(7)
        }));
        assert!(!settled(RestoreStatus::NotNeeded));
        assert!(!late_restore_settled(&Value::Null));
    }

    #[test]
    fn windows_desk_skips_the_foreground_arm_before_reading_without_exact_ownership() {
        let owned = (10, 100);
        assert!(may_test_foreground(owned, Some(owned)));
        for observed in [None, Some((10, 200)), Some((20, 100)), Some((20, 200))] {
            assert!(!may_test_foreground(owned, observed));
        }
    }

    #[test]
    fn windows_desk_handoff_requires_a_recent_click_and_exact_foreground() {
        let owned = (10, 100);
        let recent = Some(Duration::from_millis(20));
        assert!(handoff_confirmed(recent, owned, Some(owned)));
        assert!(!handoff_confirmed(recent, owned, Some((10, 200))));
        assert!(!handoff_confirmed(recent, owned, Some((20, 100))));
        assert!(!handoff_confirmed(None, owned, Some(owned)));
        assert!(!handoff_confirmed(
            Some(Duration::from_secs(2)),
            owned,
            Some(owned)
        ));
    }

    #[test]
    fn windows_desk_block_hold_outlasts_two_uia_windows() {
        let uia = cerebellum_computer::app_state::source::ReadBounds::default().timeout;
        assert!(
            BLOCK_HOLD > 2 * uia,
            "hold must outlast the action and readback bounds"
        );
    }

    #[test]
    fn windows_desk_freshness_uses_measured_image_phase_not_whole_read() {
        let image = Some(Duration::from_secs(2));
        assert!(fresh_image_within_budget(true, true, image));
        assert!(!fresh_image_within_budget(false, true, image));
        assert!(!fresh_image_within_budget(true, false, image));
        assert!(!fresh_image_within_budget(true, true, None));
        assert!(!fresh_image_within_budget(
            true,
            true,
            Some(Duration::from_millis(2001))
        ));
    }

    #[test]
    fn windows_desk_initializes_display_before_running_approved_probe() {
        let initialized = Cell::new(false);
        let init = || initialized.set(true);
        assert_eq!(run_approved(false, init, || panic!("not approved")), 2);
        assert!(!initialized.get());
        assert_eq!(
            run_approved(true, init, || {
                assert!(initialized.get());
                7
            }),
            7
        );
    }

    #[test]
    fn windows_desk_activation_requires_both_owners_and_foreground_source() {
        let (source, cover) = ((10, 100), (20, 200));
        let owner = |id| match id {
            10 => Some(100),
            20 => Some(200),
            30 => Some(300),
            _ => None,
        };
        for foreground in [None, Some(20), Some(30)] {
            assert!(!may_transfer_foreground(
                || foreground,
                source,
                cover,
                owner
            ));
        }
        let foreground = || Some(10);
        assert!(!may_transfer_foreground(
            foreground,
            (10, 999),
            cover,
            owner
        ));
        assert!(!may_transfer_foreground(
            foreground,
            source,
            (20, 999),
            owner
        ));
        assert!(!may_transfer_foreground(foreground, source, source, owner));
        assert!(may_transfer_foreground(foreground, source, cover, owner));
    }
}
