use std::collections::BTreeMap;

use super::permission_attribution_matches;

/// A computer-use permission that can be checked for guided setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SetupPermission {
    Accessibility,
    ScreenRecording,
    InputMonitoring,
}

/// A passive reading, not authorization to perform a computer action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupPermissionStatus {
    Granted,
    /// The OS explicitly reported denial.
    Denied,
    /// No grant seen. For a yes-or-no check this says nothing about whether
    /// the person was asked, refused or later took the permission back.
    NotRequested,
    /// The caller did not run the probe off the main thread.
    Unavailable,
    /// The probe could not distinguish the permission state or establish attribution.
    Unknown,
}

impl SetupPermissionStatus {
    pub(super) fn from_boolean_preflight(granted: bool) -> Self {
        // A false Accessibility or Screen Recording preflight means the grant
        // isn't usable now, not that the person declined it.
        if granted {
            Self::Granted
        } else {
            Self::NotRequested
        }
    }
}

pub(super) fn setup_attribution_matches(
    expected: &str,
    observed: Option<&str>,
    off_main: bool,
    responsible_pid: Option<u32>,
    self_pid: u32,
) -> bool {
    responsible_pid == Some(self_pid)
        && observed.is_some_and(|path| permission_attribution_matches(expected, path, off_main))
}

pub(super) fn read_setup_permissions(
    needs: &[SetupPermission],
    startup_attribution: Option<&str>,
    self_pid: u32,
    is_off_main: impl FnOnce() -> bool,
    mut responsible_process: impl FnMut() -> Option<String>,
    mut responsible_pid: impl FnMut() -> Option<u32>,
    mut read: impl FnMut(SetupPermission) -> SetupPermissionStatus,
) -> BTreeMap<SetupPermission, SetupPermissionStatus> {
    if needs.is_empty() {
        return BTreeMap::new();
    }
    let uniform = |status| needs.iter().map(|&need| (need, status)).collect();
    let Some(expected) = startup_attribution.filter(|path| !path.is_empty()) else {
        return uniform(SetupPermissionStatus::Unknown);
    };
    let off_main = is_off_main();
    if !off_main {
        return uniform(SetupPermissionStatus::Unavailable);
    }
    let mut attributed = || {
        setup_attribution_matches(
            expected,
            responsible_process().as_deref(),
            off_main,
            responsible_pid(),
            self_pid,
        )
    };
    if !attributed() {
        return uniform(SetupPermissionStatus::Unknown);
    }

    let mut statuses = BTreeMap::new();
    for &need in needs {
        statuses.entry(need).or_insert_with(|| read(need));
    }
    if !attributed() {
        return uniform(SetupPermissionStatus::Unknown);
    }
    statuses
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use SetupPermission::{Accessibility, InputMonitoring, ScreenRecording};
    use SetupPermissionStatus::{Denied, Granted, NotRequested, Unavailable, Unknown};

    const STARTUP: &str = "/fixture/launcher";
    const OTHER: &str = "/fixture/other-launcher";
    const SELF_PID: u32 = 41;
    const OTHER_PID: u32 = 42;

    #[test]
    fn probes_only_the_requested_subset_once_per_permission() {
        let mut probes = Vec::new();
        let statuses = read_setup_permissions(
            &[ScreenRecording, Accessibility, ScreenRecording],
            Some(STARTUP),
            SELF_PID,
            || true,
            || Some(STARTUP.into()),
            || Some(SELF_PID),
            |permission| {
                probes.push(permission);
                match permission {
                    Accessibility => SetupPermissionStatus::from_boolean_preflight(true),
                    ScreenRecording => SetupPermissionStatus::from_boolean_preflight(false),
                    InputMonitoring => panic!("unrequested permission was probed"),
                }
            },
        );

        assert_eq!(probes, [ScreenRecording, Accessibility]);
        assert_eq!(
            statuses,
            BTreeMap::from([(Accessibility, Granted), (ScreenRecording, NotRequested)])
        );
    }

    #[test]
    fn a_negative_reading_is_not_a_failed_permission_check() {
        for (after, expected) in [(SELF_PID, NotRequested), (OTHER_PID, Unknown)] {
            let mut owners = [SELF_PID, after].into_iter();
            let mut probes = Vec::new();
            let readings = read_setup_permissions(
                &[Accessibility, ScreenRecording],
                Some(STARTUP),
                SELF_PID,
                || true,
                || Some(STARTUP.into()),
                || owners.next(),
                |need| {
                    probes.push(need);
                    SetupPermissionStatus::from_boolean_preflight(false)
                },
            );
            assert_eq!(probes, [Accessibility, ScreenRecording]);
            assert_eq!(
                readings,
                BTreeMap::from([(Accessibility, expected), (ScreenRecording, expected)])
            );
        }
    }

    #[test]
    fn an_empty_subset_does_not_even_read_attribution() {
        let statuses = read_setup_permissions(
            &[],
            Some(STARTUP),
            SELF_PID,
            || panic!("no need to check the thread"),
            || panic!("no need to look up attribution"),
            || panic!("no need to look up the responsible pid"),
            |_| panic!("no permission was requested"),
        );
        assert!(statuses.is_empty());
    }

    #[test]
    fn reports_an_attributed_input_monitoring_status_without_coercion() {
        for expected in [Granted, Denied, NotRequested, Unknown] {
            let statuses = read_setup_permissions(
                &[InputMonitoring],
                Some(STARTUP),
                SELF_PID,
                || true,
                || Some(STARTUP.into()),
                || Some(SELF_PID),
                |permission| {
                    assert_eq!(permission, InputMonitoring);
                    expected
                },
            );
            assert_eq!(statuses, BTreeMap::from([(InputMonitoring, expected)]));
        }
    }

    #[test]
    fn absent_invalid_or_mismatched_attribution_prevents_probing() {
        for (startup, current, off_main, expected) in [
            (None, Some(STARTUP), true, Unknown),
            (Some(""), Some(""), true, Unknown),
            (Some(STARTUP), Some(STARTUP), false, Unavailable),
            (Some(STARTUP), None, true, Unknown),
            (Some(STARTUP), Some(OTHER), true, Unknown),
        ] {
            let statuses = read_setup_permissions(
                &[Accessibility, InputMonitoring],
                startup,
                SELF_PID,
                || off_main,
                || current.map(str::to_owned),
                || Some(SELF_PID),
                |_| panic!("permission was probed without valid attribution"),
            );
            assert_eq!(
                statuses,
                BTreeMap::from([(Accessibility, expected), (InputMonitoring, expected)])
            );
        }
    }

    #[test]
    fn changed_or_lost_attribution_during_probing_discards_every_reading() {
        for after in [Some(OTHER), None] {
            let current = Cell::new(Some(STARTUP));
            let statuses = read_setup_permissions(
                &[Accessibility, InputMonitoring],
                Some(STARTUP),
                SELF_PID,
                || true,
                || current.get().map(str::to_owned),
                || Some(SELF_PID),
                |permission| {
                    current.set(after);
                    match permission {
                        Accessibility => Granted,
                        InputMonitoring => Denied,
                        ScreenRecording => panic!("unrequested permission was probed"),
                    }
                },
            );
            assert_eq!(
                statuses,
                BTreeMap::from([(Accessibility, Unknown), (InputMonitoring, Unknown)])
            );
        }
    }

    #[test]
    fn a_matching_path_does_not_excuse_missing_or_other_pid_before_probing() {
        for current_pid in [None, Some(OTHER_PID)] {
            let statuses = read_setup_permissions(
                &[Accessibility],
                Some(STARTUP),
                SELF_PID,
                || true,
                || Some(STARTUP.into()),
                || current_pid,
                |_| panic!("cannot probe permissions attributed to an unverified pid"),
            );
            assert_eq!(statuses, BTreeMap::from([(Accessibility, Unknown)]));
        }
    }

    #[test]
    fn a_matching_path_does_not_excuse_missing_or_other_pid_after_probing() {
        for after in [None, Some(OTHER_PID)] {
            let responsible_pid = Cell::new(Some(SELF_PID));
            let statuses = read_setup_permissions(
                &[InputMonitoring],
                Some(STARTUP),
                SELF_PID,
                || true,
                || Some(STARTUP.into()),
                || responsible_pid.get(),
                |_| {
                    responsible_pid.set(after);
                    Granted
                },
            );
            assert_eq!(statuses, BTreeMap::from([(InputMonitoring, Unknown)]));
        }
    }
}
