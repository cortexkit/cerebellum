use cerebellum_computer::dispatch::OBSERVED_DISPATCH_IDLE_MS;
use cerebellum_computer::platform::windows_principal::Principal;
use serde_json::Value;
use std::io::{self, Write};
use std::time::Duration;

type WindowOwner = (u32, u32);
pub(super) const BLOCK_HOLD: Duration = Duration::from_secs(12);

#[derive(Default)]
pub(super) struct ManualCheckpoints(Vec<(String, bool)>);

impl ManualCheckpoints {
    pub(super) fn begin(
        &mut self,
        log: &mut impl Write,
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
        self.0.push((instruction, false));
        Ok(index)
    }

    pub(super) fn record(&mut self, index: usize, confirmed: bool) {
        self.0[index].1 = confirmed;
    }

    pub(super) fn summary(&self, log: &mut impl Write) -> io::Result<()> {
        writeln!(log, "Manual checkpoint summary:")?;
        if self.0.is_empty() {
            writeln!(log, "  No manual checkpoints reached.")?;
        }
        for (instruction, confirmed) in &self.0 {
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
            .begin(&mut log, "Select the owned Edge textarea".into(), bound)
            .unwrap();
        checkpoints.record(edge, true);
        // An interrupted wait must still appear in the summary as unconfirmed.
        checkpoints
            .begin(&mut log, "Click the owned fixture title bar".into(), bound)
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
