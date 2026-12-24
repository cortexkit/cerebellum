//! Decides when a notice goes to the phone and when it is taken back.
//!
//! One message is under way at a time. The next one waits until that one was
//! answered or given up, so a new window's notice can never overtake the end
//! of the last one.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use cerebellum_ability::permission_sentence::PermissionSentences;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::{sleep_until, timeout, Instant};

use super::message::{Message, Phone};
use super::watcher::on_desktop;
use super::{Desktop, OpenQuestion, PermissionNotices, Report};
use crate::login_capture::vault::BoxFuture;

/// How long a question has to be open, and how long nobody may have used the
/// Mac. Somebody who is typing sees the window anyway.
const QUIET: Duration = Duration::from_secs(20);
/// The pauses between the tries of a message that wasn't taken. The last one
/// repeats. Agent Coordination can be away for a while, for example when it is
/// being updated, and the window waits until somebody answers it.
const PAUSES: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(2 * 60),
    Duration::from_secs(5 * 60),
];
/// How long to wait for macOS's sentences. A computer whose permission checks
/// stand still can keep a program waiting for a file for minutes.
const READ_LIMIT: Duration = Duration::from_secs(5);

struct Waiting {
    window: u64,
    question: OpenQuestion,
    client_id: String,
    /// When to look next whether the person is away.
    due: Instant,
    /// Its notice was sent, or is being sent.
    handled: bool,
}

/// Whose notice may be open in Agent Coordination. A notice stays open when
/// this module ends, and nothing about it is written to disk.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnPhone {
    Nothing,
    /// Perhaps one from before this module started.
    Earlier,
    /// Perhaps one that couldn't be taken back.
    Left,
    Window(u64),
}

enum Sending {
    Nothing,
    UnderWay {
        message: Message,
        answer: BoxFuture<'static, bool>,
        /// How often it failed before.
        failed: usize,
    },
    /// It wasn't taken, `failed` times by now.
    Again {
        message: Message,
        at: Instant,
        failed: usize,
    },
}

struct Desk<'a> {
    notices: &'a PermissionNotices,
    desktop: Arc<dyn Desktop>,
    phone: Arc<dyn Phone>,
    sentences: Option<PermissionSentences>,
    waiting: Vec<Waiting>,
    /// Whether the open windows are known.
    watching: bool,
    on_phone: OnPhone,
    sending: Sending,
}

pub(super) async fn serve(
    notices: &PermissionNotices,
    desktop: Arc<dyn Desktop>,
    phone: Arc<dyn Phone>,
    mut reports: UnboundedReceiver<Report>,
) {
    let mut enabled = notices.enabled.subscribe();
    let mut desk = Desk {
        notices,
        desktop,
        phone,
        sentences: None,
        waiting: Vec::new(),
        watching: false,
        on_phone: OnPhone::Earlier,
        sending: Sending::Nothing,
    };
    loop {
        let allowed = *enabled.borrow_and_update();
        desk.decide(allowed);
        let wake = desk.wake_at(allowed);
        tokio::select! {
            biased;
            report = reports.recv() => match report {
                Some(report) => desk.take(report).await,
                None => return,
            },
            taken = answer(&mut desk.sending) => desk.answered(taken),
            // The sender lives as long as `notices`.
            _ = enabled.changed() => {}
            () = sleep_until(wake.unwrap_or_else(Instant::now)), if wake.is_some() => {}
        }
    }
}

/// The answer to the message that is under way, and never without one.
fn answer(sending: &mut Sending) -> impl Future<Output = bool> + '_ {
    std::future::poll_fn(move |context| match sending {
        Sending::UnderWay { answer, .. } => answer.as_mut().poll(context),
        _ => std::task::Poll::Pending,
    })
}

impl Desk<'_> {
    async fn take(&mut self, report: Report) {
        match report {
            Report::Permitted => self.read_sentences().await,
            Report::Watching => self.watching = true,
            Report::Appeared { window, text } => {
                let opened = Instant::now();
                let since_ms = crate::wall_clock_ms();
                if let Some(question) = self.question(text, since_ms).await {
                    self.waiting.push(Waiting {
                        window,
                        question,
                        client_id: client_id(),
                        due: opened + QUIET,
                        handled: false,
                    });
                }
            }
            Report::Gone { window } => self.waiting.retain(|open| open.window != window),
            Report::Ended => self.waiting.clear(),
        }
        *self.notices.questions() = self
            .waiting
            .iter()
            .map(|open| open.question.clone())
            .collect();
    }

    /// The question in a window's text. The text itself ends here.
    async fn question(&mut self, text: Option<String>, since_ms: u64) -> Option<OpenQuestion> {
        let text = text?;
        // Known already, unless the reading before the watch failed.
        self.read_sentences().await;
        let question = self.sentences.as_ref()?.read(&text)?;
        Some(OpenQuestion {
            program: question.program,
            sentence: question.sentence,
            since_ms,
        })
    }

    /// Read macOS's sentences, once. This happens before there is a window,
    /// because the window may be the sign that macOS stands still.
    async fn read_sentences(&mut self) {
        if self.sentences.is_none() {
            let read = on_desktop(&self.desktop, |desktop| desktop.sentences());
            self.sentences = timeout(READ_LIMIT, read).await.unwrap_or_default();
        }
    }

    fn open(&self, window: u64) -> bool {
        self.waiting.iter().any(|open| open.window == window)
    }

    /// Send what has to be sent now.
    fn decide(&mut self, allowed: bool) {
        match &self.sending {
            Sending::UnderWay { .. } => return,
            Sending::Again {
                message,
                at,
                failed,
            } => {
                let window = match message {
                    Message::Post { window, .. } => Some(*window),
                    Message::Resolve => None,
                };
                if window.is_none_or(|window| allowed && self.open(window)) {
                    let now = Instant::now();
                    if *at <= now {
                        let (message, failed) = (message.clone(), *failed);
                        if window.is_some() && self.desktop.idle() < QUIET {
                            // Somebody is back and sees the window.
                            let at = now + QUIET;
                            self.sending = Sending::Again {
                                message,
                                at,
                                failed,
                            };
                        } else {
                            self.send(message, failed);
                        }
                    }
                    return;
                }
                self.sending = Sending::Nothing;
            }
            Sending::Nothing => {}
        }
        let over = match self.on_phone {
            OnPhone::Nothing | OnPhone::Left => false,
            OnPhone::Earlier => self.watching && self.waiting.is_empty(),
            OnPhone::Window(window) => !allowed || !self.open(window),
        };
        if over {
            self.send(Message::Resolve, 0);
        } else if allowed && !matches!(self.on_phone, OnPhone::Window(_)) {
            self.look_for_an_absent_person();
        }
    }

    fn look_for_an_absent_person(&mut self) {
        let now = Instant::now();
        let Some(next) = self.waiting.iter_mut().find(|open| !open.handled) else {
            return;
        };
        if next.due > now {
            return;
        }
        if self.desktop.idle() < QUIET {
            next.due = now + QUIET;
            return;
        }
        if matches!(self.on_phone, OnPhone::Earlier | OnPhone::Left) {
            // A notice that is still open would only change its text.
            self.send(Message::Resolve, 0);
            return;
        }
        next.handled = true;
        self.on_phone = OnPhone::Window(next.window);
        let post = Message::Post {
            window: next.window,
            client_id: next.client_id.clone(),
            sentence: next.question.sentence.clone(),
        };
        self.send(post, 0);
    }

    fn send(&mut self, message: Message, failed: usize) {
        self.sending = Sending::UnderWay {
            answer: self.phone.send(&message),
            message,
            failed,
        };
    }

    fn answered(&mut self, taken: bool) {
        let Sending::UnderWay {
            message, failed, ..
        } = std::mem::replace(&mut self.sending, Sending::Nothing)
        else {
            return;
        };
        let resolve = message == Message::Resolve;
        if taken {
            if resolve {
                self.on_phone = OnPhone::Nothing;
            }
            return;
        }
        if resolve && failed >= PAUSES.len() && self.waiting.is_empty() {
            // No window waits for this. The next one asks for it again.
            self.on_phone = OnPhone::Left;
            return;
        }
        self.sending = Sending::Again {
            message,
            at: Instant::now() + PAUSES[failed.min(PAUSES.len() - 1)],
            failed: failed + 1,
        };
    }

    /// When to decide again if nothing happens before.
    fn wake_at(&self, allowed: bool) -> Option<Instant> {
        match &self.sending {
            Sending::UnderWay { .. } => None,
            Sending::Again { at, .. } => Some(*at),
            Sending::Nothing if allowed && !matches!(self.on_phone, OnPhone::Window(_)) => self
                .waiting
                .iter()
                .find(|open| !open.handled)
                .map(|open| open.due),
            Sending::Nothing => None,
        }
    }
}

fn client_id() -> String {
    let mut random = [0; 16];
    getrandom::getrandom(&mut random).expect("a notice id requires OS randomness");
    format!("{:032x}", u128::from_ne_bytes(random))
}
