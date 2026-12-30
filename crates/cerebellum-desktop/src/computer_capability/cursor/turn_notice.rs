//! Turn notices and the badge activity the listener can observe.

use std::time::Duration;
use tokio::{sync::mpsc, time::Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Started,
    Ended,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Started => "turn_started",
            Self::Ended => "turn_ended",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct ThalamusNotice {
    pub module: &'static str,
    pub agent: String,
    pub session: String,
    pub seq: u64,
    pub kind: Kind,
}

pub enum Notice {
    Thalamus(ThalamusNotice),
    Broca(BrocaNotice),
}

pub type Receive = Box<dyn Fn(Notice) -> usize + Send + Sync>;

pub struct BrocaNotice {
    pub session: String,
    pub epoch: String,
    pub seq: u64,
    pub ended: bool,
}

#[derive(Clone)]
pub struct Listener {
    commands: mpsc::UnboundedSender<Activity>,
    idle: Duration,
}

pub enum Activity {
    Drawn(String, Instant),
    Ended(String),
    Shutdown,
}

impl Listener {
    pub fn new(commands: mpsc::UnboundedSender<Activity>, idle: Duration) -> Self {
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
