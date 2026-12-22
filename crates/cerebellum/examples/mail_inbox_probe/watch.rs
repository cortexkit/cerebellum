//! What was seen of Mail on the screen while a case ran.

use std::time::Duration;

/// A window as the window server lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub id: u32,
    pub layer: i32,
    pub width: u32,
    pub height: u32,
    pub transparent: bool,
}

/// One look. `None` stands for a reading that failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Look {
    pub active: Option<bool>,
    pub on_top: Option<bool>,
    pub windows: Option<Vec<Window>>,
}

struct Seen {
    window: Window,
    first: Duration,
    last: Duration,
}

pub struct Watch {
    before: Look,
    looks: usize,
    failed: usize,
    active: Option<Duration>,
    on_top: Option<Duration>,
    new: Vec<Seen>,
}

impl Watch {
    pub fn new(before: Look) -> Self {
        Self {
            before,
            looks: 0,
            failed: 0,
            active: None,
            on_top: None,
            new: Vec::new(),
        }
    }

    /// Add a look taken `at` this time after the start.
    pub fn add(&mut self, at: Duration, look: Look) {
        self.looks += 1;
        let complete = look.active.is_some() && look.on_top.is_some() && look.windows.is_some();
        self.failed += usize::from(!complete);
        if look.active == Some(true) {
            self.active.get_or_insert(at);
        }
        if look.on_top == Some(true) {
            self.on_top.get_or_insert(at);
        }
        let before = self.before.windows.as_deref().unwrap_or_default();
        for window in look.windows.unwrap_or_default() {
            if before.iter().any(|known| known.id == window.id) {
                continue;
            }
            match self.new.iter_mut().find(|seen| seen.window.id == window.id) {
                Some(seen) => seen.last = at,
                None => self.new.push(Seen {
                    window,
                    first: at,
                    last: at,
                }),
            }
        }
    }

    pub fn lines(&self) -> Vec<String> {
        let front = |before: Option<bool>, since: Option<Duration>| {
            let before = match before {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unknown",
            };
            let during = match since {
                Some(at) => format!("yes, first seen after {}", ms(at)),
                None if self.looks == self.failed => "unknown".into(),
                None => "no".into(),
            };
            format!("before the case: {before}; during it: {during}")
        };
        let mut lines = vec![
            format!(
                "Mail was the active app {}",
                front(self.before.active, self.active)
            ),
            format!(
                "Mail had the topmost window {}",
                front(self.before.on_top, self.on_top)
            ),
        ];
        let known = match &self.before.windows {
            Some(windows) => windows.len().to_string(),
            None => "an unknown number".into(),
        };
        lines.push(format!(
            "windows of Mail on the screen before the case: {known}; new during it: {}",
            self.new.len()
        ));
        lines.extend(self.new.iter().map(|seen| {
            let Window {
                layer,
                width,
                height,
                transparent,
                ..
            } = seen.window;
            let clear = if transparent { ", transparent" } else { "" };
            format!(
                "  new window, {width} x {height}, layer {layer}{clear}, seen from {} to {}",
                ms(seen.first),
                ms(seen.last)
            )
        }));
        lines.push(format!(
            "looked {} times, {} of them incomplete",
            self.looks, self.failed
        ));
        lines
    }
}

pub fn ms(time: Duration) -> String {
    format!("{:.0} ms", time.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn look(active: bool, ids: &[u32]) -> Look {
        let window = |id: &u32| Window {
            id: *id,
            layer: 0,
            width: 600,
            height: 400,
            transparent: false,
        };
        Look {
            active: Some(active),
            on_top: Some(active),
            windows: Some(ids.iter().map(window).collect()),
        }
    }

    #[test]
    fn a_window_that_shows_only_briefly_is_reported() {
        let mut watch = Watch::new(look(false, &[1]));
        for (at, seen) in [
            (10, look(false, &[1])),
            (20, look(false, &[1, 7])),
            (30, look(true, &[7, 1])),
            (40, look(false, &[1])),
        ] {
            watch.add(Duration::from_millis(at), seen);
        }
        let lines = watch.lines().join("\n");
        assert!(lines
            .contains("active app before the case: no; during it: yes, first seen after 30 ms"));
        assert!(lines.contains("before the case: 1; new during it: 1"));
        assert!(lines.contains("600 x 400, layer 0, seen from 20 ms to 30 ms"));
        assert!(lines.contains("looked 4 times, 0 of them incomplete"));
    }

    #[test]
    fn a_failed_reading_is_unknown_and_not_a_no() {
        let blind = Look {
            active: None,
            on_top: None,
            windows: None,
        };
        let mut watch = Watch::new(blind.clone());
        watch.add(Duration::from_millis(10), blind);
        let lines = watch.lines().join("\n");
        assert!(lines.contains("active app before the case: unknown; during it: unknown"));
        assert!(lines.contains("before the case: an unknown number"));
        assert!(lines.contains("1 of them incomplete"));
        let mut quiet = Watch::new(look(false, &[]));
        quiet.add(Duration::from_millis(10), look(false, &[]));
        assert!(quiet.lines()[0].ends_with("before the case: no; during it: no"));
    }
}
