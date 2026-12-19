//! The package check's step trace, printed when a native packaged-app check
//! fails, so a hosted run names the step that failed and its error code.
//!
//! The steps come from the `desk_step!` and `desk_note!` records in the
//! Windows identity readers, which are compiled only with the `desk-probe`
//! feature in a debug build. The hosted job builds the test binary that way.
//! Without the feature the trace is empty and says how to get it.
//!
//! Lines that can carry Start-menu titles or program names are left out.
//! What remains names steps, error codes, package names and the paths of
//! Windows' own package folders.

/// Details that can carry Start-menu titles or the names of programs.
#[cfg(all(feature = "desk-probe", debug_assertions))]
const WITHHELD: &[&str] = &["title=", "target_filename=", "image_basename="];

/// The most distinct lines one print shows.
#[cfg(all(feature = "desk-probe", debug_assertions))]
const MAX_LINES: usize = 400;

#[cfg(all(feature = "desk-probe", debug_assertions))]
pub(super) struct StepTrace(cerebellum_windows::desk_trace::Trace);

#[cfg(all(feature = "desk-probe", debug_assertions))]
impl StepTrace {
    pub(super) fn new() -> Self {
        Self(cerebellum_windows::desk_trace::Trace::default())
    }

    pub(super) fn observe<T>(&self, label: &'static str, work: impl FnOnce() -> T) -> T {
        self.0.observe(label, work)
    }

    pub(super) async fn scope<T>(
        &self,
        label: &'static str,
        work: impl std::future::Future<Output = T>,
    ) -> T {
        self.0.scope(label, work).await
    }

    /// Print the steps recorded since the last print, each distinct step and
    /// detail once with how often it was seen, in the order first seen.
    pub(super) fn print(&self, heading: &str) {
        let (omitted, events) = self.0.drain();
        let mut lines: Vec<(String, usize)> = Vec::new();
        let mut withheld = 0;
        for event in &events {
            if WITHHELD.iter().any(|word| event.detail().contains(word)) {
                withheld += 1;
                continue;
            }
            let line = format!("{}: {}", event.step(), event.detail());
            match lines.iter_mut().find(|(seen, _)| *seen == line) {
                Some((_, count)) => *count += 1,
                None => lines.push((line, 1)),
            }
        }
        println!(
            "--- package trace: {heading} ({} steps, {} distinct, {withheld} withheld, {omitted} dropped by the buffer)",
            events.len(),
            lines.len()
        );
        for (line, count) in lines.iter().take(MAX_LINES) {
            println!("package trace {count}x {line}");
        }
        if lines.len() > MAX_LINES {
            println!("package trace: {} more lines", lines.len() - MAX_LINES);
        }
        println!("--- end of package trace");
    }
}

#[cfg(not(all(feature = "desk-probe", debug_assertions)))]
pub(super) struct StepTrace;

#[cfg(not(all(feature = "desk-probe", debug_assertions)))]
impl StepTrace {
    pub(super) fn new() -> Self {
        Self
    }

    pub(super) fn observe<T>(&self, _label: &'static str, work: impl FnOnce() -> T) -> T {
        work()
    }

    pub(super) async fn scope<T>(
        &self,
        _label: &'static str,
        work: impl std::future::Future<Output = T>,
    ) -> T {
        work.await
    }

    pub(super) fn print(&self, heading: &str) {
        println!(
            "--- package trace: {heading}: not recorded; build the test binary with --features desk-probe"
        );
    }
}
