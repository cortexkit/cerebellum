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
use tokio::time::{sleep_until, Instant};

use super::message::{Message, Phone};
use super::watcher::on_desktop;
use super::{Desktop, OpenQuestion, PermissionNotices, Report};
use crate::login_capture::vault::BoxFuture;

/// How long a question has to be open, and how long nobody may have used the
/// Mac. Somebody who is typing sees the window anyway.
const QUIET: Duration = Duration::from_secs(20);
/// The pause before the one repeated try. After that the message is dropped:
/// the window is still on the Mac.
const SECOND_TRY: Duration = Duration::from_secs(30);

struct Waiting {
    window: u64,
    question: OpenQuestion,
    client_id: String,
    /// When to look next whether the person is away.
    due: Instant,
    /// Its notice was sent, or given up.
    handled: bool,
}

/// Whose notice may be open in Agent Coordination. A notice stays open when
/// this module ends, and nothing about it is written to disk.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OnPhone {
    Nothing,
    /// Perhaps one from before this module started.
    Earlier,
    Window(u64),
}

enum Sending {
    Nothing,
    UnderWay {
        message: Message,
        answer: BoxFuture<'static, bool>,
        last_try: bool,
    },
    /// The first try failed.
    Again {
        message: Message,
        at: Instant,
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
        if self.sentences.is_none() {
            // Read with the first window, and again with the next one if that
            // failed.
            self.sentences = on_desktop(&self.desktop, |desktop| desktop.sentences()).await;
        }
        let question = self.sentences.as_ref()?.read(&text)?;
        Some(OpenQuestion {
            program: question.program,
            sentence: question.sentence,
            since_ms,
        })
    }

    fn open(&self, window: u64) -> bool {
        self.waiting.iter().any(|open| open.window == window)
    }

    /// Send what has to be sent now.
    fn decide(&mut self, allowed: bool) {
        match &self.sending {
            Sending::UnderWay { .. } => return,
            Sending::Again { message, at } => {
                let obsolete = matches!(message, Message::Post { window, .. }
                    if !allowed || !self.open(*window));
                if !obsolete {
                    if *at <= Instant::now() {
                        let message = message.clone();
                        self.send(message, true);
                    }
                    return;
                }
                self.sending = Sending::Nothing;
            }
            Sending::Nothing => {}
        }
        let over = match self.on_phone {
            OnPhone::Nothing => false,
            OnPhone::Earlier => self.watching && self.waiting.is_empty(),
            OnPhone::Window(window) => !allowed || !self.open(window),
        };
        if over {
            self.send(Message::Resolve, false);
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
        if self.on_phone == OnPhone::Earlier {
            // An open notice of an earlier start would only change its text.
            self.send(Message::Resolve, false);
            return;
        }
        next.handled = true;
        self.on_phone = OnPhone::Window(next.window);
        let post = Message::Post {
            window: next.window,
            client_id: next.client_id.clone(),
            sentence: next.question.sentence.clone(),
        };
        self.send(post, false);
    }

    fn send(&mut self, message: Message, last_try: bool) {
        self.sending = Sending::UnderWay {
            answer: self.phone.send(&message),
            message,
            last_try,
        };
    }

    fn answered(&mut self, taken: bool) {
        let Sending::UnderWay {
            message, last_try, ..
        } = std::mem::replace(&mut self.sending, Sending::Nothing)
        else {
            return;
        };
        if !taken && !last_try {
            self.sending = Sending::Again {
                message,
                at: Instant::now() + SECOND_TRY,
            };
        } else if message == Message::Resolve {
            self.on_phone = OnPhone::Nothing;
        }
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
