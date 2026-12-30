//! Which application is in front during the run.

use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

use cerebellum_macos::{frontmost_process_id, photoshop::bundle_identifier};

/// Looks again and again at which program has the front window.
pub struct FrontWatch {
    over: Arc<AtomicBool>,
    during: Arc<Mutex<&'static str>>,
    looking: JoinHandle<Seen>,
}

#[derive(Default)]
pub struct Seen {
    /// How often it could look.
    pub looks: u32,
    /// Photoshop had the front window at least once.
    pub photoshop: bool,
    pub changes: Vec<Change>,
}

/// Another application came to the front.
pub struct Change {
    pub after: Duration,
    /// What the check was doing.
    pub during: &'static str,
    pub application: String,
}

impl FrontWatch {
    pub fn start(photoshop: i32) -> Self {
        let over = Arc::new(AtomicBool::new(false));
        let during = Arc::new(Mutex::new("start"));
        let (until, step) = (Arc::clone(&over), Arc::clone(&during));
        let looking = std::thread::spawn(move || {
            let began = Instant::now();
            let mut seen = Seen::default();
            let mut before = None;
            loop {
                // Read first, so that the last look comes after the last request.
                let last = until.load(Ordering::Acquire);
                if let Some(front) = frontmost_process_id() {
                    seen.looks += 1;
                    seen.photoshop |= front == photoshop;
                    if before.is_some_and(|before| before != front) {
                        seen.changes.push(Change {
                            after: began.elapsed(),
                            during: *step.lock().unwrap_or_else(PoisonError::into_inner),
                            application: bundle_identifier(front)
                                .unwrap_or_else(|| "no identifier".to_owned()),
                        });
                    }
                    before = Some(front);
                }
                if last {
                    return seen;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self {
            over,
            during,
            looking,
        }
    }

    pub fn begin(&self, part: &'static str) {
        *self.during.lock().unwrap_or_else(PoisonError::into_inner) = part;
    }

    /// No looks if the looking itself failed.
    pub fn end(self) -> Seen {
        self.over.store(true, Ordering::Release);
        self.looking.join().unwrap_or_default()
    }
}
