use std::path::Path;
#[cfg(not(test))]
use std::sync::Arc;
use std::time::Duration;

use cerebellum_ability::permission_sentence::{PermissionSentences, TableEntry};
use cerebellum_macos::{EventSourceStateTable, PermissionWindowEvent};

use super::{Desktop, Report, Reports, Watch};

/// `launchctl` answers in a few milliseconds.
const START_LIMIT: Duration = Duration::from_secs(5);

/// Ends the watch with the module's connection to the daemon.
#[cfg(not(test))]
pub(crate) struct Running(tokio::task::JoinHandle<()>);

#[cfg(not(test))]
impl Drop for Running {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(not(test))]
pub(crate) fn start(
    config: &crate::ModuleConfig,
    notices: &Arc<super::PermissionNotices>,
) -> Running {
    let phone = super::message::AgentCoordination::supervised(
        config.connection_file_path.clone(),
        config.module_id.clone(),
    );
    Running(tokio::spawn(super::run(
        Arc::clone(notices),
        Arc::new(Mac),
        Arc::new(phone),
    )))
}

struct Mac;

impl Desktop for Mac {
    fn permitted(&self) -> bool {
        cerebellum_macos::accessibility_is_permitted()
    }

    fn process(&self) -> Option<u32> {
        cerebellum_macos::permission_window_process()
    }

    fn start_process(&self) {
        // This starts the process without a window. For a process that already
        // runs it does nothing.
        let service = format!(
            "gui/{}/{}",
            cerebellum_macos::effective_user_id(),
            cerebellum_macos::PERMISSION_WINDOW_AGENT
        );
        // Whether it worked shows when the process is looked for.
        let _ = crate::login_capture::run_bounded(
            Path::new("/bin/launchctl"),
            &["kickstart".as_ref(), service.as_ref()],
            START_LIMIT,
        );
    }

    fn watch(&self, process: u32, reports: Reports) -> Option<Watch> {
        let report = move |event| {
            reports(match event {
                PermissionWindowEvent::Appeared { window, first_text } => Report::Appeared {
                    window,
                    text: first_text,
                },
                PermissionWindowEvent::Gone { window } => Report::Gone { window },
                PermissionWindowEvent::Ended => Report::Ended,
            })
        };
        let watch = cerebellum_macos::watch_permission_windows(process, Box::new(report)).ok()?;
        Some(Box::new(watch))
    }

    fn idle(&self) -> Duration {
        // The table of the hardware, so that an agent's own keystrokes to one
        // app don't count as a person. Its input during a takeover does, because
        // it goes the way of the hardware, so a notice waits until that is over.
        // An unreadable time counts as "just now".
        let seconds = cerebellum_macos::seconds_since_last_input(EventSourceStateTable::HidSystem);
        Duration::try_from_secs_f64(seconds).unwrap_or_default()
    }

    fn sentences(&self) -> Option<PermissionSentences> {
        let table = cerebellum_macos::permission_sentences()?
            .into_iter()
            .map(|entry| TableEntry {
                language: entry.language,
                key: entry.key,
                sentence: entry.sentence,
            });
        let sentences = PermissionSentences::new(table, &cerebellum_macos::preferred_languages());
        (!sentences.is_empty()).then_some(sentences)
    }
}
