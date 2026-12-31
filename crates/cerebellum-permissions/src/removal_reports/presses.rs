use std::{
    collections::VecDeque,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    clear_words, new_id,
    store::{MAX_AGE_MS, MAX_FILE_BYTES, MAX_REPORTS},
    words, By, Half, ReportLabel, Row,
};

const FORMAT: u32 = 1;
const MAX_ROWS: usize = 64;
const MAX_LABEL_BYTES: usize = 200;
const FILE: &str = "removal-reports/save-presses.json";

#[derive(Clone, Copy, Deserialize, Serialize)]
pub enum SavePressed {
    #[serde(rename = "ability_on")]
    On,
    #[serde(rename = "ability_widened")]
    Widened,
    #[serde(rename = "ability_reduced")]
    Reduced,
    #[serde(rename = "ability_changed")]
    Changed,
}

#[derive(Default)]
pub struct SaveRows {
    pub given: Vec<(String, ReportLabel)>,
    pub removed: Vec<(String, ReportLabel)>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SavePress {
    pub(super) id: String,
    pressed_at_ms: u64,
    pressed: SavePressed,
    #[serde(skip_serializing_if = "Option::is_none")]
    by: Option<By>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    given: Vec<Row>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    removed: Vec<Row>,
}

impl SavePress {
    pub(crate) fn new(
        agent_id: &str,
        pressed: SavePressed,
        by: By,
        pressed_at_ms: u64,
        rows: SaveRows,
    ) -> Option<Self> {
        let rows_for = |rows: Vec<(String, ReportLabel)>| {
            let mut rows: Vec<_> = rows
                .into_iter()
                .map(|(ability, label)| Row::new(agent_id, &ability, label))
                .collect();
            require_all_words(&mut rows);
            rows
        };
        let press = Self {
            id: new_id()?,
            pressed_at_ms,
            pressed,
            by: by.known().then_some(by),
            given: rows_for(rows.given),
            removed: rows_for(rows.removed),
        };
        press.valid().then_some(press)
    }

    fn valid(&self) -> bool {
        (!self.given.is_empty() || !self.removed.is_empty())
            && [&self.given, &self.removed].into_iter().all(|rows| {
                rows.len() <= MAX_ROWS
                    && rows
                        .iter()
                        .all(|row| row.scope_label.len() <= MAX_LABEL_BYTES)
            })
    }

    fn rows(&self, half: Half) -> &[Row] {
        match half {
            Half::Given => &self.given,
            Half::Removed => &self.removed,
        }
    }

    pub(super) fn has(&self, half: Half) -> bool {
        !self.rows(half).is_empty()
    }

    fn clear(&mut self, half: Half) {
        match half {
            Half::Given => self.given.clear(),
            Half::Removed => self.removed.clear(),
        }
    }

    pub(super) fn params(&self, half: Half) -> Option<Value> {
        if !self.has(half) {
            return None;
        }
        let mut params = json!({
            "id": self.id, "scope": "this_computer", "pressed": self.pressed,
            "rows": self.rows(half),
        });
        let timestamp = match half {
            Half::Given => "given_at_ms",
            Half::Removed => "removed_at_ms",
        };
        params[timestamp] = self.pressed_at_ms.into();
        if let Some(by) = &self.by {
            params["by"] = json!(by);
        }
        if self.rows(half).iter().any(|row| row.words_refused) {
            words::strip_wire_words(&mut params);
        }
        Some(params)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    format: u32,
    presses: VecDeque<SavePress>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            format: FORMAT,
            presses: VecDeque::new(),
        }
    }
}

#[derive(Default)]
pub(super) struct Presses {
    path: Option<PathBuf>,
    document: Mutex<Document>,
}

impl Presses {
    pub(super) fn at(directory: &Path) -> Self {
        // Older versions only read the single-row removal file. Keep its format intact.
        let path = directory.join(FILE);
        let (path, document) = match load(&path) {
            Ok(document) => (Some(path), document),
            Err(_) => {
                let path = new_id()
                    .filter(|id| {
                        fs::rename(&path, path.with_extension(format!("corrupt.{id}"))).is_ok()
                    })
                    .map(|_| path);
                (path, Document::default())
            }
        };
        Self {
            path,
            document: Mutex::new(document),
        }
    }

    pub(super) fn append(&self, press: SavePress, now: u64) {
        let mut document = self.document.lock().unwrap();
        document.presses.push_back(press);
        prune(&mut document.presses, now);
        let bytes = encode(&*document);
        let mut size = bytes.len() as u64;
        if size <= MAX_FILE_BYTES {
            self.write(&bytes);
            return;
        }
        // Keep the reports before keeping their translations. Try the most recent
        // press first; it is the one that may have made the queue too large.
        for press in document.presses.iter_mut().rev() {
            if size <= MAX_FILE_BYTES {
                break;
            }
            let before = encode(press).len();
            if clear_words(&mut press.given) | clear_words(&mut press.removed) {
                size -= (before - encode(press).len()) as u64;
            }
        }
        // A press is the unit of eviction, even if both halves still wait.
        while size > MAX_FILE_BYTES {
            let Some(oldest) = document.presses.pop_front() else {
                break;
            };
            size -= encode(&oldest).len() as u64 + u64::from(!document.presses.is_empty());
        }
        self.write(&encode(&*document));
    }

    pub(super) fn pending(&self, now: u64) -> VecDeque<SavePress> {
        let mut document = self.document.lock().unwrap();
        let before = document.presses.len();
        prune(&mut document.presses, now);
        if before != document.presses.len() {
            self.write(&encode(&*document));
        }
        document.presses.clone()
    }

    pub(super) fn contains(&self, id: &str, half: Half) -> bool {
        self.document
            .lock()
            .unwrap()
            .presses
            .iter()
            .any(|press| press.id == id && press.has(half))
    }

    pub(super) fn finish(&self, id: &str, half: Half) {
        self.clear(half, |press| press.id == id);
    }

    pub(super) fn stop_words(&self, id: &str, half: Half) {
        let mut document = self.document.lock().unwrap();
        if let Some(press) = document.presses.iter_mut().find(|p| p.id == id) {
            let rows = match half {
                Half::Given => &mut press.given,
                Half::Removed => &mut press.removed,
            };
            for row in rows {
                row.words_refused = true;
            }
        }
    }

    pub(super) fn discard(&self, half: Half) {
        self.clear(half, |_| true);
    }

    fn clear(&self, half: Half, select: impl Fn(&SavePress) -> bool) {
        let mut document = self.document.lock().unwrap();
        let mut changed = false;
        document.presses.retain_mut(|press| {
            if select(press) && press.has(half) {
                press.clear(half);
                changed = true;
            }
            !press.given.is_empty() || !press.removed.is_empty()
        });
        if changed {
            self.write(&encode(&*document));
        }
    }

    fn write(&self, bytes: &[u8]) {
        if let Some(path) = &self.path {
            let _ = cerebellum_core::file_replace::write_atomically(path, bytes);
        }
    }
}

fn encode(value: &impl Serialize) -> Vec<u8> {
    serde_json::to_vec(value).expect("queued presses always serialize")
}

fn load(path: &Path) -> io::Result<Document> {
    let file = match fs::File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Document::default()),
        opened => opened?,
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(io::Error::other("save presses are too large"));
    }
    let mut document: Document = serde_json::from_slice(&bytes)?;
    if document.format != FORMAT || !document.presses.iter().all(SavePress::valid) {
        return Err(io::Error::other("invalid save presses"));
    }
    for press in &mut document.presses {
        require_all_words(&mut press.given);
        require_all_words(&mut press.removed);
    }
    Ok(document)
}

fn require_all_words(rows: &mut [Row]) {
    if rows.iter().any(|row| row.words.is_none()) {
        clear_words(rows);
    }
}

fn prune(presses: &mut VecDeque<SavePress>, now: u64) {
    presses.retain(|press| now.saturating_sub(press.pressed_at_ms) < MAX_AGE_MS);
    presses
        .make_contiguous()
        .sort_by_key(|press| press.pressed_at_ms);
    presses.drain(..presses.len().saturating_sub(MAX_REPORTS));
}
