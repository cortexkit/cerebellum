//! What the picture-text desk driver and its disposable window program tell
//! each other through files in the run's private state folder. Both examples
//! include this file, so the two sides cannot drift apart.
//!
//! The window program writes `ready` once its windows are on screen and
//! rewrites `counter` after every click, key press or scroll it receives.
//! The driver creates `quit` to ask the program to close its windows and exit.
//! Each file is written whole to a temporary name and then renamed, so a
//! reader never sees half of one.

use std::path::Path;

pub const READY_FILE: &str = "ready";
pub const COUNTER_FILE: &str = "counter";
pub const QUIT_FILE: &str = "quit";

/// The three window contents the program can draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// "Save copy" inside a drawn rectangle.
    A,
    /// "Cancel" inside a drawn rectangle.
    B,
    /// Nothing at all.
    Blank,
}

impl Mode {
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "a" => Some(Self::A),
            "b" => Some(Self::B),
            "blank" => Some(Self::Blank),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::B => "b",
            Self::Blank => "blank",
        }
    }

    /// The window's title. The program keeps it out of the drawn title bar,
    /// so text recognition sees only the drawn label.
    pub fn title(self) -> &'static str {
        match self {
            Self::A => "Picture text test A",
            Self::B => "Picture text test B",
            Self::Blank => "Picture text test blank",
        }
    }

    /// The label drawn inside a rectangle, if any.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::A => Some("Save copy"),
            Self::B => Some("Cancel"),
            Self::Blank => None,
        }
    }
}

/// Parse `a,b`-style window lists. The last window is created last, so it
/// is the program's frontmost window. Duplicates and empty lists are refused.
pub fn parse_modes(spec: &str) -> Option<Vec<Mode>> {
    let modes = spec
        .split(',')
        .map(Mode::parse)
        .collect::<Option<Vec<_>>>()?;
    let unique = modes
        .iter()
        .enumerate()
        .all(|(index, mode)| !modes[..index].contains(mode));
    (!modes.is_empty() && modes.len() <= 3 && unique).then_some(modes)
}

/// The program's command line: `--state-dir <dir> --windows <list>`.
pub struct WindowArgs {
    pub state_dir: std::path::PathBuf,
    pub modes: Vec<Mode>,
}

pub fn parse_window_args(args: &[String]) -> Option<WindowArgs> {
    match args {
        [flag, dir, windows_flag, spec] if flag == "--state-dir" && windows_flag == "--windows" => {
            Some(WindowArgs {
                state_dir: dir.into(),
                modes: parse_modes(spec)?,
            })
        }
        _ => None,
    }
}

/// What the program reports once its windows are shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub pid: u32,
    /// Each window's mode and platform number (macOS window number, or the
    /// Windows window handle as a number).
    pub windows: Vec<(Mode, u64)>,
}

impl Ready {
    pub fn text(&self) -> String {
        let mut text = format!("pid {}\n", self.pid);
        for (mode, number) in &self.windows {
            text.push_str(&format!("window {} {number}\n", mode.word()));
        }
        text
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        let pid = lines.next()?.strip_prefix("pid ")?.parse().ok()?;
        let mut windows = Vec::new();
        for line in lines {
            let mut words = line.split(' ');
            let (Some("window"), Some(mode), Some(number), None) =
                (words.next(), words.next(), words.next(), words.next())
            else {
                return None;
            };
            windows.push((Mode::parse(mode)?, number.parse().ok()?));
        }
        (!windows.is_empty()).then_some(Self { pid, windows })
    }

    pub fn window(&self, mode: Mode) -> Option<u64> {
        self.windows
            .iter()
            .find(|(each, _)| *each == mode)
            .map(|(_, number)| *number)
    }
}

/// Everything the program received from a person or a synthetic event.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counter {
    pub clicks: u64,
    pub keys: u64,
    pub scrolls: u64,
}

impl Counter {
    pub fn text(&self) -> String {
        format!(
            "clicks {}\nkeys {}\nscrolls {}\n",
            self.clicks, self.keys, self.scrolls
        )
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut values = [None; 3];
        for line in text.lines() {
            let (name, value) = line.split_once(' ')?;
            let slot = match name {
                "clicks" => 0,
                "keys" => 1,
                "scrolls" => 2,
                _ => return None,
            };
            if values[slot].replace(value.parse().ok()?).is_some() {
                return None;
            }
        }
        let [Some(clicks), Some(keys), Some(scrolls)] = values else {
            return None;
        };
        Some(Self {
            clicks,
            keys,
            scrolls,
        })
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::default()
    }
}

/// Write `text` to `dir/name` through a temporary file and a rename.
pub fn write_whole(dir: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let temporary = dir.join(format!("{name}.tmp"));
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, dir.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_lists_name_each_mode_once_and_keep_their_order() {
        assert_eq!(parse_modes("a,b"), Some(vec![Mode::A, Mode::B]));
        assert_eq!(parse_modes("b,a"), Some(vec![Mode::B, Mode::A]));
        assert_eq!(parse_modes("blank"), Some(vec![Mode::Blank]));
        assert_eq!(parse_modes("a,a"), None);
        assert_eq!(parse_modes(""), None);
        assert_eq!(parse_modes("a,c"), None);
    }

    #[test]
    fn the_window_program_accepts_only_its_exact_command_line() {
        let args = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let parsed =
            parse_window_args(&args(&["--state-dir", "/tmp/x", "--windows", "a,b"])).unwrap();
        assert_eq!(parsed.state_dir, std::path::PathBuf::from("/tmp/x"));
        assert_eq!(parsed.modes, vec![Mode::A, Mode::B]);
        assert!(parse_window_args(&args(&["--windows", "a", "--state-dir", "/tmp/x"])).is_none());
        assert!(parse_window_args(&args(&["--state-dir", "/tmp/x"])).is_none());
    }

    #[test]
    fn ready_and_counter_files_round_trip_and_refuse_damage() {
        let ready = Ready {
            pid: 42,
            windows: vec![(Mode::A, 7), (Mode::B, 9)],
        };
        assert_eq!(Ready::parse(&ready.text()), Some(ready.clone()));
        assert_eq!(ready.window(Mode::B), Some(9));
        assert_eq!(ready.window(Mode::Blank), None);
        assert_eq!(Ready::parse("pid 42\n"), None);
        assert_eq!(Ready::parse("pid 42\nwindow a 7 extra\n"), None);

        let counter = Counter {
            clicks: 1,
            keys: 2,
            scrolls: 3,
        };
        assert_eq!(Counter::parse(&counter.text()), Some(counter));
        assert!(Counter::parse(&Counter::default().text())
            .unwrap()
            .is_zero());
        assert_eq!(Counter::parse("clicks 0\nkeys 0\n"), None);
        assert_eq!(
            Counter::parse("clicks 0\nclicks 0\nkeys 0\nscrolls 0\n"),
            None
        );
    }

    #[test]
    fn only_the_two_labelled_windows_draw_text() {
        assert_eq!(Mode::A.label(), Some("Save copy"));
        assert_eq!(Mode::B.label(), Some("Cancel"));
        assert_eq!(Mode::Blank.label(), None);
    }
}
