use std::{io, time::Duration};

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
            Self::Lock => "4. Lock Windows, sign back in\r\nand click this window",
            Self::LockReturn => "4. Signed back in?\r\nClick this window to continue",
            Self::Uac => "5. Open an administrator prompt,\r\nchoose No and click this window",
            Self::UacReturn => "5. Back from the prompt?\r\nClick this window to continue",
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

#[cfg(test)]
mod tests {
    use super::*;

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
                "4. Lock Windows, sign back in\r\nand click this window",
                "4. Signed back in?\r\nClick this window to continue",
                "5. Open an administrator prompt,\r\nchoose No and click this window",
                "5. Back from the prompt?\r\nClick this window to continue",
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
