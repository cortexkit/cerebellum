//! The order of the whole run, and that it always cleans up.

use std::panic::{catch_unwind, AssertUnwindSafe};

/// The parts of the whole run. Removing the test documents isn't one of them,
/// because it happens in any case.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Part {
    /// macOS's question, and the person's click.
    Permission,
    NoneOpen,
    /// Make and open the test documents.
    Documents,
    Exports,
    Front,
    /// Requests while a script keeps Photoshop busy.
    Script,
    Actions,
    // From here on, each part does something that nobody has tried while Photoshop
    // may not show windows. If one opens in spite of that, it spoils nothing that
    // was to be measured before.
    /// A document in a mode that save for web may not take.
    OtherMode,
    /// A number that no document has.
    WrongNumber,
    ReadOnly,
    FullDisk,
}

impl Part {
    pub const ORDER: [Self; 11] = [
        Self::Permission,
        Self::NoneOpen,
        Self::Documents,
        Self::Exports,
        Self::Front,
        Self::Script,
        Self::Actions,
        Self::OtherMode,
        Self::WrongNumber,
        Self::ReadOnly,
        Self::FullDisk,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Permission => "permission",
            Self::NoneOpen => "none open",
            Self::Documents => "documents",
            Self::Exports => "exports",
            Self::Front => "front",
            Self::Script => "busy script",
            Self::OtherMode => "other mode",
            Self::WrongNumber => "wrong number",
            Self::ReadOnly => "read-only folder",
            Self::FullDisk => "full disk",
            Self::Actions => "Actions",
        }
    }
}

/// Why a part ended early.
#[derive(Debug)]
pub struct Stop {
    pub why: String,
    /// The parts after it make no sense either.
    pub whole_run: bool,
}

pub trait Run {
    /// The person has pressed Ctrl-C.
    fn stop_wanted(&self) -> bool;
    fn begin(&mut self, part: Part);
    fn part(&mut self, part: Part) -> Result<(), Stop>;
    /// The part ended early. A part that the person stopped isn't a failure.
    fn ended_early(&mut self, part: Part, why: &str);
    fn not_reached(&mut self, part: Part, why: &str);
    /// Remove everything of the check, whatever happened before.
    fn clean_up(&mut self);
}

pub fn whole_run(run: &mut impl Run) {
    let mut over: Option<String> = None;
    for part in Part::ORDER {
        if over.is_none() && run.stop_wanted() {
            over = Some("the person stopped the check".to_owned());
        }
        if let Some(why) = &over {
            run.not_reached(part, why);
            continue;
        }
        run.begin(part);
        let ended = catch_unwind(AssertUnwindSafe(|| run.part(part)));
        let stop = match ended {
            Ok(Ok(())) => continue,
            Ok(Err(stop)) => stop,
            Err(_) => Stop {
                why: "the check itself failed".to_owned(),
                whole_run: true,
            },
        };
        run.ended_early(part, &stop.why);
        if stop.whole_run {
            over = Some(stop.why);
        }
    }
    run.clean_up();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Pretend {
        steps: Vec<String>,
        /// The part that ends in this way.
        ends: Option<(Part, End)>,
        stop_wanted: bool,
    }

    #[derive(Clone, Copy, PartialEq)]
    enum End {
        Early,
        WholeRun,
        Panic,
        CtrlC,
    }

    impl Run for Pretend {
        fn stop_wanted(&self) -> bool {
            self.stop_wanted
        }

        fn begin(&mut self, part: Part) {
            self.steps.push(part.name().to_owned());
        }

        fn part(&mut self, part: Part) -> Result<(), Stop> {
            let Some((_, end)) = self.ends.filter(|(at, _)| *at == part) else {
                return Ok(());
            };
            assert!(end != End::Panic, "made to fail");
            self.stop_wanted = end == End::CtrlC;
            if end == End::CtrlC {
                return Ok(());
            }
            Err(Stop {
                why: "why".to_owned(),
                whole_run: end == End::WholeRun,
            })
        }

        fn ended_early(&mut self, _: Part, why: &str) {
            self.steps.push(format!("early: {why}"));
        }

        fn not_reached(&mut self, part: Part, _: &str) {
            self.steps.push(format!("not {}", part.name()));
        }

        fn clean_up(&mut self) {
            self.steps.push("clean up".to_owned());
        }
    }

    fn steps(end: Option<(Part, End)>) -> Vec<String> {
        let mut run = Pretend {
            ends: end,
            ..Pretend::default()
        };
        whole_run(&mut run);
        run.steps
    }

    #[test]
    fn the_parts_run_in_order_and_the_documents_are_removed_last() {
        let expected = [
            "permission",
            "none open",
            "documents",
            "exports",
            "front",
            "busy script",
            "Actions",
            "other mode",
            "wrong number",
            "read-only folder",
            "full disk",
            "clean up",
        ];
        assert_eq!(steps(None), expected);
    }

    #[test]
    fn every_way_to_end_early_still_cleans_up_once_and_at_the_end() {
        for part in Part::ORDER {
            for end in [End::Early, End::WholeRun, End::Panic, End::CtrlC] {
                let steps = steps(Some((part, end)));
                let cleaned: Vec<_> = steps.iter().filter(|step| *step == "clean up").collect();
                assert_eq!(cleaned.len(), 1);
                assert_eq!(steps.last().map(String::as_str), Some("clean up"));
                let after = Part::ORDER.len() - 1 - part as usize;
                let left_out = steps.iter().filter(|step| step.starts_with("not ")).count();
                let expected = if end == End::Early { 0 } else { after };
                assert_eq!(left_out, expected, "{part:?}");
            }
        }
    }
}
