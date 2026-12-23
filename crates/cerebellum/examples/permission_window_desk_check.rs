//! Shows what the watch for macOS's permission windows reports, and when.
//!
//! It answers one open question: whether macOS reports the end of a permission
//! window when a person answers it. The module sends a notice about such a window
//! to the person's phone and withdraws it on that report alone.
//!
//! For the test Mac. This program needs the Accessibility permission. It opens
//! no window, asks macOS for nothing and presses nothing. It starts Apple's
//! `UserNotificationCenter`, without a window, when that doesn't run. A person
//! starts another program that asks for a permission, answers its window, and
//! notes the time of the click:
//!
//! ```text
//! install -d -m 700 /tmp/cereb-desk /tmp/cereb-desk/permission-window
//! CK_DESK_PROBE_APPROVED=1 XDG_DATA_HOME=/tmp/cereb-desk/permission-window \
//!   permission_window_desk_check /tmp/cereb-desk/run-permission-window.log 300
//! ```
//!
//! The last argument is the number of seconds to watch. The log holds times,
//! numbers and macOS's name for the kind of permission, never a window's text:
//!
//! ```text
//! 14:03:21.507 UTC      4.812 s  appeared 2, macOS asks for kTCCServiceSystemPolicyDownloadsFolder
//! 14:03:21.530 UTC      4.835 s  the process shows 1 window(s)
//! 14:03:29.944 UTC     13.249 s  gone 2
//! ```
//!
//! "the process shows" comes from reading its window list four times a second.
//! If that says 0 and no "gone" stands near it, the report doesn't come.
//!
//! Workers build it but never run it.

use std::process::ExitCode;

#[cfg(target_os = "macos")]
fn main() -> ExitCode {
    desk::run()
}

#[cfg(not(target_os = "macos"))]
fn main() -> ExitCode {
    eprintln!("REFUSED: only macOS has these windows");
    ExitCode::from(2)
}

#[cfg(target_os = "macos")]
mod desk {
    use std::fs::{File, OpenOptions};
    use std::io::{self, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::ExitCode;
    use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use cerebellum_ability::permission_sentence::{PermissionSentences, TableEntry};
    use cerebellum_macos::PermissionWindowEvent;

    const REPORTS: &str = "/tmp/cereb-desk";
    const REFUSED: u8 = 2;
    const LONGEST: u64 = 3600;
    const LIST_EVERY: Duration = Duration::from_millis(250);

    type Seen = (Instant, SystemTime, PermissionWindowEvent);

    struct Log {
        file: File,
        began: Instant,
    }

    impl Log {
        fn line(&mut self, at: Instant, clock: SystemTime, text: &str) -> io::Result<()> {
            let day = clock.duration_since(UNIX_EPOCH).unwrap_or_default();
            let seconds = day.as_secs() % 86_400;
            writeln!(
                self.file,
                "{:02}:{:02}:{:02}.{:03} UTC {:>10.3} s  {text}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60,
                day.subsec_millis(),
                at.saturating_duration_since(self.began).as_secs_f64(),
            )
        }

        fn now(&mut self, text: &str) -> io::Result<()> {
            self.line(Instant::now(), SystemTime::now(), text)
        }
    }

    pub fn run() -> ExitCode {
        let refuse = |text: &str| {
            eprintln!("REFUSED: {text}");
            ExitCode::from(REFUSED)
        };
        if !cerebellum::mail_desk::attended_run_ready() {
            return refuse("set CK_DESK_PROBE_APPROVED=1 and a private XDG_DATA_HOME");
        }
        let arguments: Vec<String> = std::env::args().skip(1).collect();
        let [report, seconds] = &arguments[..] else {
            return refuse(
                "usage: permission_window_desk_check /tmp/cereb-desk/run-NAME.log SECONDS",
            );
        };
        let path = Path::new(report);
        let named = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("run-") && name.ends_with(".log"));
        if path.parent() != Some(Path::new(REPORTS)) || !named {
            return refuse("the report must be /tmp/cereb-desk/run-NAME.log");
        }
        let Some(seconds) = seconds.parse().ok().filter(|s| (1..=LONGEST).contains(s)) else {
            return refuse("SECONDS must be a number from 1 to 3600");
        };
        if !cerebellum_macos::accessibility_is_permitted() {
            return refuse(
                "this program has no Accessibility permission, and it doesn't ask for it",
            );
        }
        let watched = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .and_then(|file| {
                let began = Instant::now();
                watch(
                    &mut Log { file, began },
                    began + Duration::from_secs(seconds),
                )
            });
        match watched {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("FAILED: {error}");
                ExitCode::FAILURE
            }
        }
    }

    fn sentences() -> PermissionSentences {
        let table = cerebellum_macos::permission_sentences().unwrap_or_default();
        PermissionSentences::new(
            table.into_iter().map(|entry| TableEntry {
                language: entry.language,
                key: entry.key,
                sentence: entry.sentence,
            }),
            &cerebellum_macos::preferred_languages(),
        )
    }

    fn watch(log: &mut Log, end: Instant) -> io::Result<()> {
        let sentences = sentences();
        log.now(if sentences.is_empty() {
            "macOS's sentences could not be read"
        } else {
            "macOS's sentences were read"
        })?;
        let (reports, seen) = channel();
        while Instant::now() < end {
            follow(log, end, &sentences, &reports, &seen)?;
        }
        log.now("end")
    }

    /// Watch one process until it ends.
    fn follow(
        log: &mut Log,
        end: Instant,
        sentences: &PermissionSentences,
        reports: &Sender<Seen>,
        seen: &Receiver<Seen>,
    ) -> io::Result<()> {
        if cerebellum_macos::permission_window_process().is_none() {
            log.now("the process isn't there; starting it")?;
            let service = format!(
                "gui/{}/{}",
                cerebellum_macos::effective_user_id(),
                cerebellum_macos::PERMISSION_WINDOW_AGENT
            );
            let started = cerebellum::login_capture::run_bounded(
                Path::new("/bin/launchctl"),
                &["kickstart".as_ref(), service.as_ref()],
                Duration::from_secs(5),
            );
            log.now(if started.is_ok() {
                "launchctl started it"
            } else {
                "launchctl failed"
            })?;
        }
        let Some(process) = cerebellum_macos::permission_window_process() else {
            std::thread::sleep(Duration::from_secs(1));
            return Ok(());
        };
        let reports = reports.clone();
        let watch = cerebellum_macos::watch_permission_windows(
            process,
            Box::new(move |event| {
                let _ = reports.send((Instant::now(), SystemTime::now(), event));
            }),
        );
        let _watch = match watch {
            Ok(watch) => watch,
            Err(code) => {
                log.now(&format!("process {process} refused the watch: {code}"))?;
                std::thread::sleep(Duration::from_secs(1));
                return Ok(());
            }
        };
        log.now(&format!("watching process {process}"))?;
        let mut shown = None;
        while Instant::now() < end {
            match seen.recv_timeout(LIST_EVERY) {
                Ok((at, clock, event)) => {
                    let ended = matches!(event, PermissionWindowEvent::Ended);
                    log.line(at, clock, &describe(event, sentences))?;
                    if ended {
                        return Ok(());
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            let count = cerebellum_macos::permission_window_count_for_probe(process);
            if count.is_some() && count != shown {
                shown = count;
                log.now(&format!(
                    "the process shows {} window(s)",
                    count.unwrap_or_default()
                ))?;
            }
        }
        Ok(())
    }

    fn describe(event: PermissionWindowEvent, sentences: &PermissionSentences) -> String {
        match event {
            PermissionWindowEvent::Appeared { window, first_text } => {
                let what = match first_text.map(|text| sentences.read(&text)) {
                    Some(Some(question)) => format!("macOS asks for {}", question.service),
                    Some(None) => "its text is none of macOS's sentences".into(),
                    None => "without a text".into(),
                };
                format!("appeared {window}, {what}")
            }
            PermissionWindowEvent::Gone { window } => format!("gone {window}"),
            PermissionWindowEvent::Ended => "the process has ended".into(),
        }
    }
}
