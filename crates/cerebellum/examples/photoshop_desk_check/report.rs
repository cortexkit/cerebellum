//! The log of one step. It holds outcomes, numbers, times and the names of the
//! check's own test documents, and never text from Photoshop.

use std::{
    fs::{File, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use cerebellum_macos::photoshop::RecordedEnd;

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
        .map(|(request, end)| {
            let end = match end {
                RecordedEnd::Closed => "events are closed".to_owned(),
                RecordedEnd::TimedOut => "no reply in time".to_owned(),
                RecordedEnd::SendError(number) => format!("sending failed with {number}"),
                RecordedEnd::ReplyError(number) => format!("error {number} in the reply"),
                RecordedEnd::Result(shape) => format!("result {shape}"),
            };
            format!("{request}: {end}")
        })
        .collect();
    ends.join("; ")
}

pub struct Report {
    log: File,
    failures: usize,
}

impl Report {
    pub fn new(step: &str) -> io::Result<Self> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let name = format!(
            "run-photoshop-{step}-{}-{}.log",
            now.as_secs(),
            std::process::id()
        );
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(Path::new(LOGS).join(name))?;
        Ok(Self { log, failures: 0 })
    }

    pub fn note(&mut self, text: &str) -> io::Result<()> {
        writeln!(self.log, "{text}")
    }

    pub fn check(&mut self, passed: bool, text: &str) -> io::Result<()> {
        self.failures += usize::from(!passed);
        self.note(&format!("{} {text}", if passed { "PASS" } else { "FAIL" }))
    }

    /// One assumption about Photoshop's or macOS's answers. If it isn't
    /// confirmed, the reply table needs a correction.
    pub fn row(&mut self, confirmed: bool, assumption: &str, seen: &str) -> io::Result<()> {
        self.failures += usize::from(!confirmed);
        let verdict = if confirmed {
            "confirmed"
        } else {
            "NOT CONFIRMED"
        };
        self.note(&format!("ROW {assumption}: {verdict}; {seen}"))
    }

    /// What only the person can see.
    pub fn look(&mut self, question: &str) -> io::Result<()> {
        self.note(&format!("LOOK {question}"))
    }

    /// Write the last line, and say whether everything passed.
    pub fn end(mut self) -> io::Result<bool> {
        let failures = self.failures;
        self.note(&match failures {
            0 => "RESULT passed, apart from the LOOK lines".to_owned(),
            _ => format!("RESULT {failures} failed or not confirmed"),
        })?;
        Ok(failures == 0)
    }
}
