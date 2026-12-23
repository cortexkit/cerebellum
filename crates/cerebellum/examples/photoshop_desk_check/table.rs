//! The table at the end of a run.

/// What became of one expectation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Confirmed,
    NotConfirmed,
    NotMeasured,
}

impl Verdict {
    pub fn text(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::NotConfirmed => "NOT CONFIRMED",
            Self::NotMeasured => "not measured",
        }
    }
}

#[derive(Debug)]
struct Row {
    case: &'static str,
    expected: String,
    answer: String,
    verdict: Verdict,
}

#[derive(Default, Debug)]
pub struct Table(Vec<Row>);

const HEADS: [&str; 4] = ["Case", "Expected", "Answer", "Result"];
const WIDTHS: [usize; 4] = [16, 40, 46, 13];

impl Table {
    pub fn add(&mut self, case: &'static str, expected: &str, answer: &str, verdict: Verdict) {
        self.0.push(Row {
            case,
            expected: expected.to_owned(),
            answer: answer.to_owned(),
            verdict,
        });
    }

    pub fn count(&self, verdict: Verdict) -> usize {
        self.0.iter().filter(|row| row.verdict == verdict).count()
    }

    /// Whether everything that could be measured is confirmed. A run that
    /// confirmed nothing has shown nothing.
    pub fn passed(&self) -> bool {
        self.count(Verdict::NotConfirmed) == 0 && self.count(Verdict::Confirmed) > 0
    }

    pub fn text(&self) -> String {
        let mut text = String::new();
        add_line(&mut text, HEADS);
        let rule = WIDTHS.map(|width| "-".repeat(width));
        add_line(&mut text, rule.each_ref().map(String::as_str));
        for row in &self.0 {
            let cells = [row.case, &row.expected, &row.answer, row.verdict.text()];
            add_line(&mut text, cells);
        }
        text.push_str(&format!(
            "\n{} confirmed, {} not confirmed, {} not measured\n",
            self.count(Verdict::Confirmed),
            self.count(Verdict::NotConfirmed),
            self.count(Verdict::NotMeasured),
        ));
        text
    }
}

/// One row, over as many lines as its longest cell needs.
fn add_line(text: &mut String, cells: [&str; 4]) {
    let mut index = 0;
    let columns = cells.map(|cell| {
        index += 1;
        wrapped(cell, WIDTHS[index - 1])
    });
    let height = columns.iter().map(Vec::len).max().unwrap_or(0);
    for line in 0..height {
        let mut whole = String::new();
        for (column, width) in columns.iter().zip(WIDTHS) {
            let cell = column.get(line).map_or("", String::as_str);
            whole.push_str(&format!("{cell:width$}  "));
        }
        text.push_str(whole.trim_end());
        text.push('\n');
    }
}

fn wrapped(cell: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in cell.split_whitespace() {
        let mut word: Vec<char> = word.chars().collect();
        // A word that fits no line is cut.
        while !word.is_empty() {
            let used = lines.last().map_or(width, |line| line.chars().count() + 1);
            if used + word.len() <= width {
                let line = lines.last_mut().expect("a line with room");
                line.push(' ');
                line.extend(word.drain(..));
            } else {
                let rest = word.split_off(word.len().min(width));
                lines.push(word.into_iter().collect());
                word = rest;
            }
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_passes_only_with_something_confirmed_and_nothing_against_it() {
        use Verdict::{Confirmed, NotConfirmed, NotMeasured};
        for (verdicts, passed) in [
            (&[][..], false),
            (&[NotMeasured], false),
            (&[Confirmed], true),
            (&[Confirmed, NotMeasured], true),
            (&[Confirmed, NotConfirmed], false),
        ] {
            let mut table = Table::default();
            for verdict in verdicts {
                table.add("case", "expected", "answer", *verdict);
            }
            assert_eq!(table.passed(), passed, "{verdicts:?}");
        }
    }

    #[test]
    fn long_cells_wrap_and_every_line_keeps_its_columns() {
        let mut table = Table::default();
        let long = "x".repeat(60);
        let expected = format!("{} {long}", "a few words ".repeat(5));
        table.add("full disk", &expected, "-1713", Verdict::NotConfirmed);
        let text = table.text();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[2].starts_with("full disk         a few words"));
        assert!(lines[2].ends_with("NOT CONFIRMED"));
        assert!(lines.iter().all(|line| line.chars().count() <= 121));
        assert_eq!(text.matches('x').count(), 60 + 2, "{text}");
        assert!(text.ends_with("\n0 confirmed, 1 not confirmed, 0 not measured\n"));
    }
}
