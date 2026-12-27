//! Best-effort action records. Nothing consults them to decide whether to act.

mod call;
mod disk;
mod fields;
#[cfg(test)]
mod tests;
mod worker;

pub use call::CallLog;
pub use fields::{Code, Detail, Place, Who};

use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    io,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use disk::{Disk, FileDisk};
type Memory = Arc<Mutex<String>>;
// Absorb bursts without allowing a stuck writer to retain unlimited records.
const CAPACITY: usize = 1_024;
// Leave space and I/O time for other work when the disk cannot write the log.
const RETRY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Trouble {
    WriterUnavailable,
    WriteFailed(io::ErrorKind),
}
pub const TROUBLE_SENTENCE: &str = "The log of what your Fonsos do in browsers and apps can't be written. They can go on working. Free some space on the disk. To see what's wrong: `ck doctor`";

impl std::fmt::Display for Trouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(TROUBLE_SENTENCE)
    }
}

#[derive(Clone)]
pub struct ActivityLog(Option<Arc<Writer>>);
impl ActivityLog {
    /// Start a writer for `data_dir/activity`. An unavailable writer is not a startup error.
    pub fn open(data_dir: &Path) -> Self {
        Self::start(FileDisk::new(data_dir), None, CAPACITY, RETRY)
    }
    pub fn in_memory() -> Self {
        let memory = Arc::new(Mutex::new(String::new()));
        Self::start(memory.clone(), Some(memory), CAPACITY, RETRY)
    }

    /// Run the normal queue and writer thread against a test sink instead of the filesystem.
    #[doc(hidden)]
    pub fn with_test_writer(writer: impl io::Write + Send + 'static) -> Self {
        Self::start(disk::TestWriter(writer), None, CAPACITY, Duration::ZERO)
    }
    pub fn off() -> Self {
        Self(None)
    }

    /// Snapshot a test log after flushing; other logs return an empty string.
    pub fn lines(&self) -> String {
        let memory = self.0.as_ref().and_then(|w| w.memory.as_ref());
        memory.map_or_else(String::new, |text| {
            text.lock().unwrap_or_else(|e| e.into_inner()).clone()
        })
    }

    fn start(disk: impl Disk, memory: Option<Memory>, capacity: usize, retry: Duration) -> Self {
        let (send, receive) = mpsc::sync_channel(capacity);
        let state = Arc::new(State::default());
        let worker = state.clone();
        let builder = std::thread::Builder::new().name("activity-log".into());
        let thread = builder
            .spawn(move || worker::run(receive, worker, disk, capacity, retry))
            .ok();
        Self(Some(Arc::new(Writer {
            send,
            state,
            thread,
            memory,
            // RandomState does not incorporate host or user identifiers into the word.
            run: RandomState::new().hash_one(()),
            next: AtomicU64::new(1),
        })))
    }

    pub fn begin(&self, who: Who, what: Code, place: Place) -> Begun {
        let live = self.0.as_ref().map(|writer| {
            let id = (writer.run, writer.next.fetch_add(1, Relaxed));
            let start = Instant::now();
            writer.line(Line::Begin(id, who, what, place));
            (writer.clone(), id, start)
        });
        Begun {
            live,
            details: Details::default(),
            how: None,
        }
    }
    pub fn note(&self, who: Who, what: Code, place: Place, how: Code) {
        self.note_with(who, what, place, how, &[]);
    }
    pub fn note_with(&self, who: Who, what: Code, place: Place, how: Code, details: &[Detail]) {
        if let Some(writer) = &self.0 {
            let mut fields = Box::<Details>::default();
            for detail in details {
                set_detail(&mut fields, detail.clone());
            }
            writer.line(Line::Note(who, what, place, how, fields));
        }
    }

    /// Wait for preceding queued records to be handled, not synced. Returns
    /// false if the queue cannot accept the barrier, the writer dies, or time runs out.
    pub fn flush(&self, limit: Duration) -> bool {
        let Some(writer) = &self.0 else {
            return true;
        };
        let (answer, done) = mpsc::channel();
        writer.send.try_send(Message::Flush(answer)).is_ok() && done.recv_timeout(limit).is_ok()
    }
    pub fn trouble(&self) -> Option<Trouble> {
        let writer = self.0.as_ref()?;
        if writer.thread.as_ref().is_none_or(|t| t.is_finished()) {
            return Some(Trouble::WriterUnavailable);
        }
        *writer
            .state
            .trouble
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
}

#[derive(Default)]
struct State {
    trouble: Mutex<Option<Trouble>>,
    lost: AtomicU64,
}
impl State {
    fn set_trouble(&self, trouble: Option<Trouble>) {
        *self.trouble.lock().unwrap_or_else(|e| e.into_inner()) = trouble;
    }
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |time| time.as_millis() as u64)
}

struct Writer {
    send: mpsc::SyncSender<Message>,
    state: Arc<State>,
    thread: Option<std::thread::JoinHandle<()>>,
    memory: Option<Memory>,
    run: u64,
    next: AtomicU64,
}
impl Writer {
    fn line(&self, line: Line) {
        if self.send.try_send(Message::Line(now_ms(), line)).is_err() {
            self.state.lost.fetch_add(1, Relaxed);
        }
    }
}

type Id = (u64, u64);
#[must_use = "keep the guard until the action finishes"]
pub struct Begun {
    live: Option<(Arc<Writer>, Id, Instant)>,
    details: Details,
    how: Option<Code>,
}
impl Begun {
    /// Attach an end fact. The last fact of each kind wins.
    pub fn with(&mut self, detail: Detail) {
        set_detail(&mut self.details, detail);
    }
    pub fn end(mut self, how: Code) {
        self.how = Some(how);
    }
}
impl Drop for Begun {
    fn drop(&mut self) {
        if let Some((writer, id, start)) = &self.live {
            writer.line(Line::End(
                *id,
                self.how.take(),
                start.elapsed().as_millis() as u64,
                Box::new(std::mem::take(&mut self.details)),
            ));
        }
    }
}

type Details = [Option<Detail>; 6];
fn set_detail(details: &mut Details, detail: Detail) {
    let index = match detail {
        Detail::Key(_) => 0,
        Detail::Element(_) => 1,
        Detail::Fronting(_) => 2,
        Detail::ItemsRead(_) => 3,
        Detail::Reason(_) => 4,
        Detail::Cause(_) => 5,
    };
    details[index] = Some(detail);
}

enum Line {
    Begin(Id, Who, Code, Place),
    Note(Who, Code, Place, Code, Box<Details>),
    End(Id, Option<Code>, u64, Box<Details>),
}
enum Message {
    Line(u64, Line),
    Flush(mpsc::Sender<()>),
}
