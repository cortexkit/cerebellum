//! Tells an absent person that macOS waits for a permission.
//!
//! macOS asks questions such as "“Notes” would like to access files in your
//! Downloads folder." in a window on the Mac. Until somebody answers, the
//! program that asked stands still, and so does every program that waits for
//! it. So this part watches for such a window. When one has been open for 20
//! seconds and nobody has used the Mac for 20 seconds, it sends one notice
//! through Agent Coordination, which brings it to the person's phone. The
//! notice is taken back as soon as the window is gone.
//!
//! - [`watcher`] keeps a watch on the process that shows these windows.
//! - `cerebellum_ability::permission_sentence` recognises macOS's sentences.
//! - [`waiting`] decides when a notice is sent and taken back.
//! - [`message`] has the texts and the way to Agent Coordination.
//!
//! The same process shows windows of other programs with any text in them. A
//! text that isn't one of macOS's sentences is dropped here: it is never sent,
//! written down, counted or logged. The types that carry it have no `Debug`.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use cerebellum_ability::permission_sentence::PermissionSentences;
use serde::Serialize;
use tokio::sync::{mpsc, watch, Notify};

#[cfg(target_os = "macos")]
mod macos;
mod message;
#[cfg(test)]
mod tests;
mod waiting;
mod watcher;

#[cfg(all(target_os = "macos", not(test)))]
pub(crate) use macos::start;

/// A window with one of macOS's questions that is open now.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(Debug))]
pub(crate) struct OpenQuestion {
    /// The program that asks, or `null` for the few sentences without a name.
    program: Option<String>,
    sentence: String,
    /// Since when it has been open, in Unix milliseconds.
    since_ms: u64,
}

/// What the rest of the module reads and changes.
#[derive(Default)]
pub(crate) struct PermissionNotices {
    /// The setting. Off until the person's settings have arrived.
    enabled: watch::Sender<bool>,
    open: Mutex<Vec<OpenQuestion>>,
    look: Notify,
}

impl PermissionNotices {
    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.enabled.send_replace(enabled);
    }

    /// The questions that wait now, with or without a notice.
    pub(crate) fn open_questions(&self) -> Vec<OpenQuestion> {
        self.questions().clone()
    }

    fn questions(&self) -> MutexGuard<'_, Vec<OpenQuestion>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Try to watch again, if there is no watch now. Without the Accessibility
    /// permission there is none, and macOS doesn't say when it is given. So
    /// this is called when somebody asks for the state of the permissions.
    pub(crate) fn look_again(&self) {
        self.look.notify_one();
    }
}

/// What the watched process reports.
enum Report {
    /// This program may watch, and is about to.
    Permitted,
    /// The watch runs, and every window that was open has been reported.
    Watching,
    /// A window has appeared, with its first text. Any program may have
    /// written that text.
    Appeared {
        window: u64,
        text: Option<String>,
    },
    Gone {
        window: u64,
    },
    /// The process has ended.
    Ended,
}

type Reports = Arc<dyn Fn(Report) + Send + Sync>;

/// A running watch. It ends when this is dropped.
type Watch = Box<dyn std::any::Any + Send>;

/// The Mac. All calls may take a moment, except [`Desktop::idle`].
trait Desktop: Send + Sync {
    /// Whether this program has the Accessibility permission. Asks the person
    /// for nothing.
    fn permitted(&self) -> bool;
    /// The process that shows the windows.
    fn process(&self) -> Option<u32>;
    fn start_process(&self);
    /// Watch that process. The windows that are open now are reported before
    /// this returns. It can fail while the process is starting.
    fn watch(&self, process: u32, reports: Reports) -> Option<Watch>;
    /// How long nobody has used the Mac.
    fn idle(&self) -> Duration;
    /// macOS's own sentences, or `None` when they can't be read.
    fn sentences(&self) -> Option<PermissionSentences>;
}

/// Runs for the life of the module.
async fn run(
    notices: Arc<PermissionNotices>,
    desktop: Arc<dyn Desktop>,
    phone: Arc<dyn message::Phone>,
) {
    let (reports, received) = mpsc::unbounded_channel();
    tokio::join!(
        watcher::keep_watching(Arc::clone(&desktop), reports, &notices.look),
        waiting::serve(&notices, desktop, phone, received),
    );
}
