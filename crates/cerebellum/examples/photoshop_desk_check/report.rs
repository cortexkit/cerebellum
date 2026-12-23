//! The log and the table of one run. They hold outcomes, numbers, times, bundle
//! identifiers and the names of the check's own test documents, and never text
//! from Photoshop.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use cerebellum_macos::photoshop::RecordedEnd;

use crate::table::{Table, Verdict};

const LOGS: &str = "/tmp/cereb-desk";

/// The requests that ended during a call or a read, each with its end.
pub type Ends = Vec<(&'static str, RecordedEnd)>;

/// The error number of an end, from Photoshop or from sending.
pub fn number(end: &RecordedEnd) -> Option<i32> {
    match end {
        RecordedEnd::SendError(number) | RecordedEnd::ReplyError(number) => Some(*number),
        RecordedEnd::Closed | RecordedEnd::TimedOut | RecordedEnd::Result(_) => None,
    }
}

pub fn has_number(ends: &Ends, expected: i32) -> bool {
    ends.iter().any(|(_, end)| number(end) == Some(expected))
}

pub fn describe(ends: &Ends) -> String {
    if ends.is_empty() {
        return "no request ended".to_owned();
    }
    let ends: Vec<_> = ends
        .iter()
        .map(|(request, end)| format!("{request}: {}", describe_end(end)))
        .collect();
    ends.join("; ")
}

pub fn describe_end(end: &RecordedEnd) -> String {
    match end {
        RecordedEnd::Closed => "events are closed".to_owned(),
        RecordedEnd::TimedOut => "no reply in time".to_owned(),
        RecordedEnd::SendError(number) => format!("sending failed with {number}"),
        RecordedEnd::ReplyError(number) => format!("error {number} in the reply"),
        RecordedEnd::Result(shape) => format!("result {shape}"),
    }
}

pub struct Report {
    log: File,
    log_file: PathBuf,
    table: Table,
    table_file: PathBuf,
    /// What the next rows are about.
    case: &'static str,
    /// Checks of this case that passed. They share one row.
    passed: usize,
    looks: Vec<String>,
    /// What the person has to do now.
    tasks: Vec<String>,
}

fn new_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

impl Report {
    /// The log is kept with those of other runs. The table goes to `folder`,
    /// where the script that started the check looks for it.
    pub fn new(step: &str, folder: &Path) -> io::Result<Self> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let name = format!(
            "run-photoshop-{step}-{}-{}.log",
            now.as_secs(),
            std::process::id()
        );
        let log_file = Path::new(LOGS).join(name);
        Ok(Self {
            log: new_file(&log_file)?,
            log_file,
            table: Table::default(),
            table_file: folder.join("table.txt"),
            case: "start",
            passed: 0,
            looks: Vec::new(),
            tasks: Vec::new(),
        })
    }

    pub fn note(&mut self, text: &str) -> io::Result<()> {
        writeln!(self.log, "{text}")
    }

    /// The following rows are about another case.
    pub fn begin(&mut self, case: &'static str) -> io::Result<()> {
        self.end_case()?;
        self.case = case;
        self.note(&format!("== {case}"))
    }

    fn end_case(&mut self) -> io::Result<()> {
        match std::mem::take(&mut self.passed) {
            0 => Ok(()),
            passed => self.add(
                "all other checks",
                &format!("{passed} passed"),
                Verdict::Confirmed,
            ),
        }
    }

    fn add(&mut self, expected: &str, answer: &str, verdict: Verdict) -> io::Result<()> {
        self.table.add(self.case, expected, answer, verdict);
        self.note(&format!("ROW {expected}: {}; {answer}", verdict.text()))
    }

    /// A small check. It gets a row of its own only if it fails.
    pub fn check(&mut self, passed: bool, text: &str) -> io::Result<()> {
        if passed {
            self.passed += 1;
            return self.note(&format!("PASS {text}"));
        }
        self.add(text, "no", Verdict::NotConfirmed)
    }

    /// One expectation of Photoshop's or macOS's answers.
    pub fn row(&mut self, confirmed: bool, expected: &str, seen: &str) -> io::Result<()> {
        let verdict = if confirmed {
            Verdict::Confirmed
        } else {
            Verdict::NotConfirmed
        };
        self.add(expected, seen, verdict)
    }

    pub fn not_measured(&mut self, expected: &str, why: &str) -> io::Result<()> {
        self.add(expected, why, Verdict::NotMeasured)
    }

    /// What only a person can see.
    pub fn look(&mut self, question: String) {
        self.looks.push(question);
    }

    /// What the check couldn't put back.
    pub fn add_task(&mut self, task: String) {
        self.tasks.push(task);
    }

    /// Write the table, and say whether everything that was measured is as
    /// expected.
    pub fn end(mut self) -> io::Result<bool> {
        self.end_case()?;
        let mut text = self.table.text();
        for question in &self.looks {
            text.push_str(&format!("\nOnly you can see this: {question}\n"));
        }
        for task in &self.tasks {
            text.push_str(&format!("\nPlease do this now: {task}\n"));
        }
        text.push_str(&format!("\nLog: {}\n", self.log_file.display()));
        self.note(&text)?;
        new_file(&self.table_file)?.write_all(text.as_bytes())?;
        Ok(self.table.passed())
    }
}
