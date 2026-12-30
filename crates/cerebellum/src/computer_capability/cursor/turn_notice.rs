//! Turn notices and the badge activity the listener can observe.

use std::time::Duration;
use tokio::{sync::mpsc, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Started,
    Ended,
}

impl Kind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Started => "turn_started",
            Self::Ended => "turn_ended",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ThalamusNotice {
    pub(crate) module: &'static str,
    pub(crate) agent: String,
    pub(crate) session: String,
    pub(crate) seq: u64,
    pub(crate) kind: Kind,
}

pub(crate) enum Notice {
    Thalamus(ThalamusNotice),
    Broca(BrocaNotice),
}

pub(crate) type Receive = Box<dyn Fn(Notice) -> usize + Send + Sync>;

pub(crate) struct BrocaNotice {
    pub(crate) session: String,
    pub(crate) epoch: String,
    pub(crate) seq: u64,
    pub(crate) ended: bool,
}

#[derive(Clone)]
pub(crate) struct Listener {
    commands: mpsc::UnboundedSender<Activity>,
    idle: Duration,
}

pub(crate) enum Activity {
    Drawn(String, Instant),
    Ended(String),
    Shutdown,
}

impl Listener {
    pub(crate) fn new(commands: mpsc::UnboundedSender<Activity>, idle: Duration) -> Self {
        Self { commands, idle }
    }

    pub(crate) fn drawn(&self, agent: &str) {
        let _ = self.commands.send(Activity::Drawn(
            agent.to_owned(),
            Instant::now() + self.idle,
        ));
    }

    pub(crate) fn ended(&self, agent: &str) {
        let _ = self.commands.send(Activity::Ended(agent.to_owned()));
    }

    pub(crate) fn shutdown(&self) {
        let _ = self.commands.send(Activity::Shutdown);
    }
}
