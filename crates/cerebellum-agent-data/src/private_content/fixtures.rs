use super::*;
use subc_protocol::scope::ScopeStamp;

pub const MARKER_NAME: &str = super::MARKER_NAME;

pub struct MarkScratch(pub cortexkit_test_support::ScratchDir);

impl MarkScratch {
    pub fn new() -> Self {
        // A Windows build cache may be a junction, which private storage refuses.
        let home = cortexkit_test_support::ScratchDir::new("private-content");
        cerebellum_core::private_fs::create_dir_all(home.path()).unwrap();
        Self(home)
    }

    pub fn marks(&self) -> PathBuf {
        self.0.join(FILE_NAME)
    }
}

impl Default for MarkScratch {
    fn default() -> Self {
        Self::new()
    }
}

pub fn write_restore_marks(folder: &Path, session: &str, at: u64) {
    let mut document = Document::empty();
    document
        .marks_mut(Retention::Head)
        .entry(session.into())
        .or_default()
        .insert(Source::PersonBrowser, Mark::new(at, None));
    let bytes = format::write_document(&document).unwrap();
    write_atomically(&folder.join("private-content").join(FILE_NAME), &bytes).unwrap();
}

pub fn write_restore_marker(path: &Path, now: u64, until: u64, running: bool) -> io::Result<()> {
    write_marker(path, now, until, running)
}

pub struct SavedMarks(Document);

impl SavedMarks {
    pub fn version(&self) -> u64 {
        self.0.version
    }

    pub fn legacy_empty(&self) -> bool {
        self.0.heads.is_empty() && self.0.runs.is_empty()
    }

    pub fn exact_heads_empty(&self) -> bool {
        self.0.sessions.heads.is_empty()
    }

    pub fn exact_head_agent(&self, stamp: &ScopeStamp, source: Source) -> Option<&str> {
        self.0.sessions.heads[&SessionKey::from_stamp(stamp).unwrap()].marks[&source].agent()
    }
}

pub fn read_marks(path: &Path) -> io::Result<Option<SavedMarks>> {
    load(path).map(|result| result.map(SavedMarks))
}

impl PrivateContent {
    pub fn invalidate_activated_for_test(&self) {
        self.publish_activated(None);
    }
}
