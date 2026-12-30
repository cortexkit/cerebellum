use std::{
    collections::VecDeque,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};

use super::{new_id, Report};

pub(super) const MAX_REPORTS: usize = 200;
pub(super) const MAX_AGE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
pub(super) const MAX_FILE_BYTES: u64 = 1024 * 1024;
const FORMAT: u32 = 1;

#[derive(Deserialize)]
struct Document {
    format: u32,
    // Older writers omit this on every save. After an undo, assume the queue
    // can contain contact names, even where a name looks like a chat count.
    #[serde(default)]
    chat_counts_only: bool,
    reports: VecDeque<Report>,
}

#[derive(Default)]
pub(super) struct Store {
    path: Option<PathBuf>,
    reports: Mutex<VecDeque<Report>>,
}

impl Store {
    pub(super) fn at(directory: &Path) -> Self {
        // Keep the queue outside the portable journal so a restore on another
        // computer does not announce a removal made on this one.
        let path = directory.join("removal-reports/removal-reports.json");
        let (path, reports, redacted) = match load(&path) {
            Ok((reports, redacted)) => (Some(path), reports, redacted),
            Err(_) => {
                // If the unreadable file can't be put aside, keep reports in
                // memory rather than write over evidence of a bad file.
                let path = new_id()
                    .filter(|id| {
                        fs::rename(&path, path.with_extension(format!("corrupt.{id}"))).is_ok()
                    })
                    .map(|_| path);
                (path, VecDeque::new(), false)
            }
        };
        let store = Self {
            path,
            reports: Mutex::new(reports),
        };
        if redacted {
            store.save(&store.reports.lock().unwrap());
        }
        store
    }

    pub(super) fn append(&self, reports: impl IntoIterator<Item = Report>, now: u64) -> bool {
        let mut reports = reports.into_iter().peekable();
        if reports.peek().is_none() {
            return false;
        }
        let mut saved = self.reports.lock().unwrap();
        saved.extend(reports);
        prune(&mut saved, now);
        self.save(&saved);
        true
    }

    pub(super) fn pending(&self, now: u64) -> VecDeque<Report> {
        let mut saved = self.reports.lock().unwrap();
        let before = saved.len();
        prune(&mut saved, now);
        if saved.len() != before {
            self.save(&saved);
        }
        saved.clone()
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.reports.lock().unwrap().iter().any(|r| r.id == id)
    }

    pub(super) fn finish(&self, id: &str) {
        let mut saved = self.reports.lock().unwrap();
        if let Some(index) = saved.iter().position(|report| report.id == id) {
            saved.remove(index);
            self.save(&saved);
        }
    }

    pub(super) fn discard(&self) {
        let mut saved = self.reports.lock().unwrap();
        saved.clear();
        self.save(&saved);
    }

    fn save(&self, reports: &VecDeque<Report>) {
        if let Some(path) = &self.path {
            #[derive(Serialize)]
            struct Stored<'a> {
                format: u32,
                chat_counts_only: bool,
                reports: &'a VecDeque<Report>,
            }
            let bytes = serde_json::to_vec(&Stored {
                format: FORMAT,
                chat_counts_only: true,
                reports,
            })
            .expect("queued reports always serialize");
            let _ = cerebellum_core::file_replace::write_atomically(path, &bytes);
        }
    }
}

fn load(path: &Path) -> io::Result<(VecDeque<Report>, bool)> {
    let file = match fs::File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok((VecDeque::new(), false))
        }
        opened => opened?,
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::other("removal reports are too large"));
    }
    let mut document: Document = serde_json::from_slice(&bytes)?;
    if document.format != FORMAT {
        return Err(io::Error::other("unknown removal report format"));
    }
    let mut redacted = false;
    if !document.chat_counts_only {
        for report in &mut document.reports {
            redacted |= report.redact_legacy_reduction();
        }
    }
    Ok((document.reports, redacted))
}

fn prune(reports: &mut VecDeque<Report>, now: u64) {
    reports.retain(|report| now.saturating_sub(report.removed_at_ms) < MAX_AGE_MS);
    // Two presses can save in the opposite order while one waits for a check.
    reports
        .make_contiguous()
        .sort_by_key(|report| report.removed_at_ms);
    reports.drain(..reports.len().saturating_sub(MAX_REPORTS));
}
