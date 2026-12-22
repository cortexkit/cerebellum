use std::{collections::BTreeMap, io, time::Duration};

pub(super) const MODE: &str = "--fixture-input-attended";
pub(super) const FRAME_TITLES: &[&str] = &["Input test"];
pub(super) const MANUAL: Duration = Duration::from_secs(12);
pub(super) const FRAME_FAILURE: &str =
    "UI failure: expected exactly one owned attended fixture window";

pub(super) fn sole_frame(mut owned_visible: impl Iterator<Item = u32>) -> io::Result<Option<u32>> {
    let first = owned_visible.next();
    if owned_visible.next().is_some() {
        return Err(io::Error::other(FRAME_FAILURE));
    }
    Ok(first)
}

pub(super) fn check_owned_window(
    number: u32,
    pid: u32,
    mut owner: impl FnMut(u32) -> Option<(u32, u32)>,
    check: impl FnOnce(u32) -> bool,
) -> bool {
    let Some(identity) = owner(number).filter(|(candidate_pid, _)| *candidate_pid == pid) else {
        return false;
    };
    check(number) && owner(number) == Some(identity)
}

pub(super) fn frame_at([left, top, right, bottom]: [i32; 4], dpi: i32) -> Option<[i32; 4]> {
    let scale = |dip| dip * dpi / 96;
    let area_width = right - left;
    let area_height = bottom - top;
    let width = scale(480).min(area_width);
    let height = scale(245).min(area_height);
    (dpi > 0 && width >= scale(420) && height >= scale(225)).then_some([
        left + (area_width - width) / 2,
        top + (area_height - height) / 2,
        width,
        height,
    ])
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Cue {
    Start = 1,
    Manual,
    Space,
    Lock,
    LockReturn,
    Uac,
    UacReturn,
    Done,
    Failed,
    UiFailed,
}

impl Cue {
    pub(super) fn from_command(command: usize) -> Option<Self> {
        [
            Self::Manual,
            Self::Space,
            Self::Lock,
            Self::LockReturn,
            Self::Uac,
            Self::UacReturn,
            Self::Done,
            Self::Failed,
            Self::UiFailed,
        ]
        .into_iter()
        .find(|cue| *cue as usize == command)
    }

    pub(super) fn allows(self, next: Self, clicked: bool) -> bool {
        use Cue::*;
        match (self, next) {
            (_, Failed | UiFailed) => true,
            (Start, Manual) => clicked,
            (Manual, Space)
            | (Space, Lock)
            | (Lock, LockReturn)
            | (LockReturn, Uac)
            | (Uac, UacReturn)
            | (UacReturn, Done) => true,
            _ => false,
        }
    }

    pub(super) fn text(self, remaining: u64) -> String {
        match self {
            Self::Start => "1. Click here to start",
            Self::Manual if remaining == 0 => {
                "2. Stop typing and moving.\r\nWait for the Space cue."
            }
            Self::Manual => {
                let unit = if remaining == 1 { "second" } else { "seconds" };
                return format!(
                    "2. Type scratch text and move the mouse.\r\n{remaining} {unit} remaining"
                );
            }
            Self::Space => "3. Press Space once now",
            Self::Lock => "4. Lock Windows, then sign back in.\r\nWait for the return cue.",
            Self::LockReturn => "4. Signed back in?\r\nClick this window to continue",
            Self::Uac => "5. Focus the administrator window.\r\nIf prompted, choose No.",
            Self::UacReturn => "5. Administrator check finished.\r\nClick this window to continue",
            Self::Done => "Done. Input test passed.\r\nClick this window to close",
            Self::Failed => "Input test failed.\r\nClick this window to close",
            Self::UiFailed => {
                "Input test failed: could not show a cue.\r\nClick this window to close"
            }
        }
        .into()
    }
}

pub(super) fn seconds_left(elapsed: Duration) -> u64 {
    let remaining = MANUAL.saturating_sub(elapsed);
    remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0)
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Desktop {
    Default,
    Other,
    Unreadable,
}

#[derive(Clone, Copy)]
pub(super) enum Admission {
    UnsafeDesktop,
    Elevated,
    Unconfirmed,
}

#[derive(Clone, Copy)]
pub(super) enum Checkpoint {
    Lock,
    Admin,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Confirmation {
    LockUnsafeDesktop,
    AdminSeparateDesktop,
    AdminElevatedDefault,
}

impl Confirmation {
    pub(super) fn tag(self) -> &'static str {
        match self {
            Self::LockUnsafeDesktop => "unsafe_desktop",
            Self::AdminSeparateDesktop => "separate_desktop",
            Self::AdminElevatedDefault => "elevated_default",
        }
    }
}

#[derive(Default)]
pub(super) struct Refusals {
    pub(super) unsafe_desktop: bool,
    pub(super) elevated_default: bool,
}

impl Refusals {
    pub(super) fn observe(&mut self, before: Desktop, admission: Admission, after: Desktop) {
        match (before, admission, after) {
            (Desktop::Other, Admission::UnsafeDesktop, Desktop::Other) => {
                self.unsafe_desktop = true;
            }
            (Desktop::Default, Admission::Elevated, Desktop::Default) => {
                self.elevated_default = true;
            }
            _ => {}
        }
    }

    pub(super) fn confirm(
        &self,
        checkpoint: Checkpoint,
        desktop_switched: bool,
        lock_round_trip: bool,
    ) -> Option<Confirmation> {
        match checkpoint {
            Checkpoint::Lock if self.unsafe_desktop && lock_round_trip => {
                Some(Confirmation::LockUnsafeDesktop)
            }
            Checkpoint::Admin if self.elevated_default => Some(Confirmation::AdminElevatedDefault),
            Checkpoint::Admin if self.unsafe_desktop && desktop_switched => {
                Some(Confirmation::AdminSeparateDesktop)
            }
            _ => None,
        }
    }
}

/// Sort an input desktop name reading into the three kinds the checkpoints
/// compare. The name itself is never kept or printed.
pub(super) fn classify(name: &io::Result<String>) -> Desktop {
    match name {
        Ok(name) if name == "Default" => Desktop::Default,
        Ok(name) if !name.is_empty() => Desktop::Other,
        _ => Desktop::Unreadable,
    }
}

/// Diagnostic tallies for one checkpoint, printed beside its evidence so a
/// timed-out run shows which readings it did see. Every poll counts one
/// (desktop before, preflight result, desktop after) combination, split by
/// whether a WTS lock notification was outstanding (seen without its unlock).
/// Only enum names, error kinds and counts are kept.
#[derive(Default)]
pub(super) struct Readings {
    combinations: BTreeMap<(bool, Desktop, &'static str, Desktop), u64>,
    first_desktop_error: Option<String>,
    first_locked_desktop_error: Option<String>,
    first_foreground_fault: Option<String>,
}

impl Readings {
    /// Classify one input desktop reading, remembering the first failure kind
    /// of the whole checkpoint and the first one while a lock was outstanding.
    pub(super) fn desktop(&mut self, locked: bool, name: io::Result<String>) -> Desktop {
        let desktop = classify(&name);
        if desktop == Desktop::Unreadable {
            let kind = match &name {
                Err(error) => error_kind(error),
                Ok(_) => "EmptyName".into(),
            };
            if locked && self.first_locked_desktop_error.is_none() {
                self.first_locked_desktop_error = Some(kind.clone());
            }
            self.first_desktop_error.get_or_insert(kind);
        }
        desktop
    }

    pub(super) fn count(
        &mut self,
        locked: bool,
        before: Desktop,
        preflight: &'static str,
        after: Desktop,
    ) {
        *self
            .combinations
            .entry((locked, before, preflight, after))
            .or_default() += 1;
    }

    /// Record why the foreground could not be bound, once per checkpoint. The
    /// reading runs only for the first unreadable-foreground preflight.
    pub(super) fn foreground_fault(&mut self, read: impl FnOnce() -> String) {
        if self.first_foreground_fault.is_none() {
            self.first_foreground_fault = Some(read());
        }
    }

    pub(super) fn summary(&self) -> String {
        let combinations = self
            .combinations
            .iter()
            .map(|((locked, before, preflight, after), count)| {
                let state = if *locked { "locked" } else { "unlocked" };
                format!("{state}.{before:?}.{preflight}.{after:?}:{count}")
            })
            .collect::<Vec<_>>();
        let combinations = if combinations.is_empty() {
            "none".into()
        } else {
            combinations.join(",")
        };
        let or_none = |value: &Option<String>| value.as_deref().unwrap_or("none").to_owned();
        format!(
            "combinations={combinations} desktop_error_first={} desktop_error_locked={} unreadable_foreground_open={}",
            or_none(&self.first_desktop_error),
            or_none(&self.first_locked_desktop_error),
            or_none(&self.first_foreground_fault),
        )
    }
}

/// Name an I/O failure by its kind and Win32 code, for example
/// `PermissionDenied/os5` for ERROR_ACCESS_DENIED.
pub(super) fn error_kind(error: &io::Error) -> String {
    match error.raw_os_error() {
        Some(code) => format!("{:?}/os{code}", error.kind()),
        None => format!("{:?}", error.kind()),
    }
}

pub(super) fn poll<T, E>(
    mut before_deadline: impl FnMut() -> bool,
    mut step: impl FnMut() -> Result<Option<T>, E>,
    mut pause: impl FnMut(),
) -> Result<Option<T>, E> {
    while before_deadline() {
        if let Some(value) = step()? {
            return Ok(before_deadline().then_some(value));
        }
        pause();
    }
    Ok(None)
}

pub(super) fn recover<T, E>(
    confirmation: Option<Confirmation>,
    echo: impl FnOnce(Cue) -> Result<Option<T>, E>,
) -> Result<Option<T>, E> {
    match confirmation {
        Some(Confirmation::LockUnsafeDesktop) => echo(Cue::LockReturn),
        Some(Confirmation::AdminSeparateDesktop | Confirmation::AdminElevatedDefault) => {
            echo(Cue::UacReturn)
        }
        None => Ok(None),
    }
}

pub(super) fn return_step<T, E>(
    cue: &mut Option<Cue>,
    desktop: Desktop,
    fixture: &mut T,
    arm: impl FnOnce(&mut T, Cue) -> Result<(), E>,
    clicked_and_owned: impl FnOnce(&mut T) -> Result<bool, E>,
) -> Result<bool, E> {
    if desktop != Desktop::Default {
        return Ok(false);
    }
    if let Some(cue) = cue.take() {
        // Showing the return cue clears clicks recorded before the cue.
        arm(fixture, cue)?;
        return Ok(false);
    }
    clicked_and_owned(fixture)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn windows_desk_attended_vm_admin_needs_no_desktop_switch() {
        // The administrator window takes focus on Default and produces no switch notification.
        let tick = Cell::new(0);
        let mut refusals = Refusals::default();
        let confirmed = poll(
            || tick.get() < 3,
            || {
                let admission = if tick.get() == 1 {
                    Admission::Elevated
                } else {
                    Admission::Unconfirmed
                };
                refusals.observe(Desktop::Default, admission, Desktop::Default);
                Ok::<_, io::Error>(refusals.confirm(Checkpoint::Admin, false, false))
            },
            || tick.set(tick.get() + 1),
        )
        .unwrap();
        assert_eq!(confirmed.map(Confirmation::tag), Some("elevated_default"));
        assert_eq!(tick.get(), 1, "confirmation must not wait for a switch");
        assert_eq!(refusals.confirm(Checkpoint::Lock, true, true), None);
    }

    #[test]
    fn windows_desk_attended_distinguishes_lock_and_separate_desktop_admin() {
        let mut refusals = Refusals::default();
        assert_eq!(refusals.confirm(Checkpoint::Lock, true, true), None);
        assert_eq!(refusals.confirm(Checkpoint::Admin, true, true), None);
        refusals.observe(Desktop::Other, Admission::UnsafeDesktop, Desktop::Other);
        assert_eq!(refusals.confirm(Checkpoint::Lock, true, false), None);
        assert_eq!(refusals.confirm(Checkpoint::Admin, false, true), None);

        let lock = refusals.confirm(Checkpoint::Lock, false, true);
        let admin = refusals.confirm(Checkpoint::Admin, true, false);
        assert_eq!(lock.map(Confirmation::tag), Some("unsafe_desktop"));
        assert_eq!(admin.map(Confirmation::tag), Some("separate_desktop"));
        for (confirmed, expected_cue) in [(lock, Cue::LockReturn), (admin, Cue::UacReturn)] {
            assert_eq!(
                recover(confirmed, |cue| Ok::<_, io::Error>(Some(cue))).unwrap(),
                Some(expected_cue)
            );
        }
    }

    #[test]
    fn windows_desk_attended_unconfirmed_admin_times_out_without_arming_or_posting() {
        use Admission::{Elevated, Unconfirmed, UnsafeDesktop};
        use Desktop::{Default, Other, Unreadable};
        let samples = [
            (Default, Unconfirmed, Default), // Ordinary focus or unreadable foreground integrity.
            (Unreadable, UnsafeDesktop, Unreadable),
            (Other, Unconfirmed, Other),
            (Default, UnsafeDesktop, Other),
            (Other, Elevated, Default),
            (Default, Elevated, Unreadable),
        ];
        let tick = Cell::new(0);
        let mut refusals = Refusals::default();
        let confirmed = poll(
            || tick.get() < samples.len(),
            || {
                let (before, admission, after) = samples[tick.get()];
                refusals.observe(before, admission, after);
                Ok::<_, io::Error>(refusals.confirm(Checkpoint::Admin, true, true))
            },
            || tick.set(tick.get() + 1),
        )
        .unwrap();
        assert_eq!(tick.get(), samples.len());
        assert_eq!(confirmed, None);
        assert_eq!(refusals.confirm(Checkpoint::Lock, true, true), None);
        let posts = Cell::new(0);
        assert_eq!(
            recover::<(), io::Error>(confirmed, |_| {
                // If armed, the operator's next click would allow an owned echo.
                posts.set(posts.get() + 1);
                Ok(Some(()))
            })
            .unwrap(),
            None
        );
        assert_eq!(posts.get(), 0, "a late click must not arm return or post");
    }

    #[test]
    fn windows_desk_attended_readings_count_combinations_without_desktop_names() {
        let mut readings = Readings::default();
        assert_eq!(
            readings.summary(),
            "combinations=none desktop_error_first=none desktop_error_locked=none unreadable_foreground_open=none"
        );
        let denied = || Err(io::Error::from_raw_os_error(5));
        // A failure before the lock notification counts only as the first error.
        assert_eq!(
            readings.desktop(false, Ok(String::new())),
            Desktop::Unreadable
        );
        assert_eq!(readings.desktop(true, denied()), Desktop::Unreadable);
        assert_eq!(
            readings.desktop(true, Err(io::ErrorKind::InvalidData.into())),
            Desktop::Unreadable
        );
        assert_eq!(
            readings.desktop(true, Ok("Winlogon".into())),
            Desktop::Other
        );
        assert_eq!(
            readings.desktop(false, Ok("Default".into())),
            Desktop::Default
        );
        for _ in 0..3 {
            readings.count(
                true,
                Desktop::Unreadable,
                "UnsafeDesktop",
                Desktop::Unreadable,
            );
        }
        readings.count(false, Desktop::Default, "Allowed", Desktop::Default);
        readings.count(true, Desktop::Other, "UnsafeDesktop", Desktop::Unreadable);
        let mut reads = 0;
        for fault in ["AccessDenied", "Opened"] {
            readings.foreground_fault(|| {
                reads += 1;
                fault.into()
            });
        }
        assert_eq!(reads, 1, "the foreground is read once per checkpoint");
        let summary = readings.summary();
        let os5 = error_kind(&io::Error::from_raw_os_error(5));
        assert!(os5.ends_with("/os5"), "{os5}");
        assert_eq!(
            summary,
            format!(
                "combinations=unlocked.Default.Allowed.Default:1,locked.Other.UnsafeDesktop.Unreadable:1,locked.Unreadable.UnsafeDesktop.Unreadable:3 desktop_error_first=EmptyName desktop_error_locked={os5} unreadable_foreground_open=AccessDenied"
            )
        );
        assert!(!summary.contains("Winlogon"));
    }

    #[test]
    fn windows_desk_attended_evidence_read_finishing_at_deadline_is_too_late() {
        let before_deadline = Cell::new(true);
        assert_eq!(
            poll(
                || before_deadline.get(),
                || {
                    before_deadline.set(false);
                    Ok::<_, io::Error>(Some(Confirmation::AdminElevatedDefault))
                },
                || panic!("evidence that arrived at the deadline must end the wait"),
            )
            .unwrap(),
            None
        );
    }

    #[test]
    fn windows_desk_attended_return_requires_a_fresh_owned_click_on_default() {
        let mut cue = Some(Cue::UacReturn);
        // A click before the cue is cleared when the fixture displays it.
        let mut fixture = (true, true); // clicked, owns foreground
        let step = |cue: &mut Option<Cue>, desktop, fixture: &mut (bool, bool)| {
            return_step(
                cue,
                desktop,
                fixture,
                |fixture: &mut (bool, bool), cue| {
                    assert_eq!(cue, Cue::UacReturn);
                    fixture.0 = false;
                    Ok(())
                },
                |fixture| Ok::<_, io::Error>(fixture.0 && fixture.1),
            )
            .unwrap()
        };
        assert!(!step(&mut cue, Desktop::Other, &mut fixture));
        assert!(!step(&mut cue, Desktop::Unreadable, &mut fixture));
        assert_eq!(cue, Some(Cue::UacReturn));
        assert!(!step(&mut cue, Desktop::Default, &mut fixture));
        assert!(!step(&mut cue, Desktop::Default, &mut fixture));
        fixture = (true, false);
        assert!(!step(&mut cue, Desktop::Default, &mut fixture));
        fixture = (true, true);
        assert!(step(&mut cue, Desktop::Default, &mut fixture));
    }

    #[test]
    fn windows_desk_attended_requires_one_short_titled_frame() {
        // The two old captions are identical in the space available on the scaled desktop.
        let legacy = ["CK Desk Fixture A", "CK Desk Fixture B"];
        assert_eq!(&legacy[0][..11], &legacy[1][..11]);
        let created_numbers = |titles: &[&str]| 41..(41 + titles.len() as u32);
        assert!(sole_frame(created_numbers(&legacy)).is_err());
        assert_eq!(FRAME_TITLES, &["Input test"]);
        assert_eq!(sole_frame(created_numbers(FRAME_TITLES)).unwrap(), Some(41));
        assert_eq!(sole_frame(std::iter::empty()).unwrap(), None);
        assert_eq!(MODE, "--fixture-input-attended");
        assert_eq!(frame_at([0, 0, 1024, 728], 144), Some([152, 180, 720, 367]));
    }

    #[test]
    fn windows_desk_attended_only_inspects_candidates_after_owner_check() {
        let mut inspected = Vec::new();
        let candidates = [41, 42, 43].into_iter().filter(|&number| {
            let mut owners = match number {
                41 => [Some((8, 1)), None], // Unrelated process.
                42 => [Some((7, 2)), Some((7, 2))],
                _ => [Some((7, 3)), Some((8, 3))], // Reused during the check.
            }
            .into_iter();
            check_owned_window(
                number,
                7,
                |_| owners.next().flatten(),
                |number| {
                    inspected.push(number);
                    true
                },
            )
        });
        assert_eq!(sole_frame(candidates).unwrap(), Some(42));
        assert_eq!(inspected, [42, 43]);
    }

    #[test]
    fn windows_desk_attended_cues_wait_for_click_and_advance_in_order() {
        use Cue::*;
        assert!(!Start.allows(Manual, false));
        let steps = [Start, Manual, Space, Lock, LockReturn, Uac, UacReturn, Done];
        assert_eq!(
            steps.map(|cue| cue.text(12)),
            [
                "1. Click here to start",
                "2. Type scratch text and move the mouse.\r\n12 seconds remaining",
                "3. Press Space once now",
                "4. Lock Windows, then sign back in.\r\nWait for the return cue.",
                "4. Signed back in?\r\nClick this window to continue",
                "5. Focus the administrator window.\r\nIf prompted, choose No.",
                "5. Administrator check finished.\r\nClick this window to continue",
                "Done. Input test passed.\r\nClick this window to close",
            ]
        );
        for (index, &cue) in steps.iter().enumerate() {
            for &next in &steps {
                assert_eq!(cue.allows(next, true), steps.get(index + 1) == Some(&next));
            }
            assert!(cue.allows(Failed, false));
            assert!(cue.allows(UiFailed, false));
            assert_eq!(
                Cue::from_command(cue as usize),
                (cue != Start).then_some(cue)
            );
        }
        assert!(UiFailed.text(0).contains("could not show a cue"));
        assert_eq!(Cue::from_command(0xffff), None);
    }

    #[test]
    fn windows_desk_attended_countdown_waits_for_explicit_space_cue() {
        let cues = [0, 999, 1000, 11_001, 12_000, 12_001]
            .map(|ms| Cue::Manual.text(seconds_left(Duration::from_millis(ms))));
        assert!(cues[0].ends_with("12 seconds remaining"));
        assert_eq!(cues[0], cues[1]);
        assert!(cues[2].ends_with("11 seconds remaining"));
        assert!(cues[3].ends_with("1 second remaining"));
        assert!(cues[4].ends_with("Wait for the Space cue."));
        assert_eq!(cues[4], cues[5]);
    }
}
