//! The card's answer that saves a rule for the sender and the one recipient,
//! and then sends the email.

use super::{
    review::{cancel, filed, requester_approve, scripted_file, start, vector, OPTION_PRESENCE},
    *,
};
use crate::{
    email_rules::{Rule, Store},
    management::ManagementPlane,
};
use cortexkit_test_support::ScratchDir;
use std::path::PathBuf;

mod everywhere;
mod offer;
mod races;
mod restart;
mod save;

const TO_ZOE: &str = r#"{"from":"From@example.net","to":["zoe@example.com"],"subject":"private-message-marker","body":"private-body-marker"}"#;
const ALWAYS: &str = "always_exact";
const SAVED_NOT_SENT: &str = "The rule was saved, but the email wasn't sent.";
const DRAFT_LEFT: &str = "A draft of it may be in Drafts in Apple Mail.";
const SAVED_UNCERTAIN: &str = "The rule was saved, but it isn't certain that the email was sent.";

/// Approvals knows a choice with its own device check, and only one account
/// has the sender's address.
fn rig_with(fake: &Fake) -> Fixture {
    let f = rig_for(fake, true);
    f.service.report_features(Some(CingulateFeatures {
        transient_preview_once: true,
        option_presence: true,
        ..Default::default()
    }));
    f
}

/// Keep the rules on disk, as the production store does.
struct Disk {
    _scratch: ScratchDir,
    rules: PathBuf,
}

impl Disk {
    fn new() -> Self {
        let scratch = ScratchDir::new("cerebellum-mail-card-rules");
        let rules = scratch.join("email-rules.json");
        Self {
            _scratch: scratch,
            rules,
        }
    }

    fn install(&self, f: &mut Fixture) {
        Arc::get_mut(&mut f.planes.management)
            .unwrap()
            .abilities
            .email_rules = Arc::new(self.open());
    }

    fn open(&self) -> Store {
        Store::isolated_disk(self.rules.clone())
    }

    fn beside(&self, suffix: &str) -> PathBuf {
        let mut name = self.rules.clone().into_os_string();
        name.push(suffix);
        name.into()
    }

    fn floor(&self) -> PathBuf {
        self.rules
            .with_file_name(cerebellum_core::format_floor::FORMAT_FLOOR_FILE)
    }
}

/// An open card, and what the test needs to answer it.
struct Asked {
    card: Value,
    approval: oneshot::Sender<Value>,
    writer: mpsc::Sender<Frame>,
    outgoing: mpsc::Receiver<Frame>,
}

impl Asked {
    fn answer(self, record: Value) -> (mpsc::Sender<Frame>, mpsc::Receiver<Frame>) {
        self.approval.send(record).unwrap();
        (self.writer, self.outgoing)
    }
}

async fn ask(f: &Fixture, input: &str) -> Asked {
    let (waiting, approval) = scripted_file(f);
    let (writer, outgoing) = start(f, input).await;
    entered(waiting).await;
    Asked {
        card: filed(f),
        approval,
        writer,
        outgoing,
    }
}

/// What the requester read back in the sample, bound to the card filed here.
fn always(card: &Value, surface: &str) -> Value {
    let mut record = vector(OPTION_PRESENCE, surface)["requester_get"]["reply"]["result"].clone();
    assert_eq!(record["answered_choice_id"], ALWAYS);
    assert_eq!(record["presence"], "verified");
    record["requester_ref"] = card["requester_ref"].clone();
    record
}

async fn reply_to_always(f: &Fixture, input: &str) -> Value {
    let asked = ask(f, input).await;
    let record = always(&asked.card, "local-desktop.json");
    let (_writer, mut outgoing) = asked.answer(record);
    receive(&mut outgoing).await.1
}

/// A successful reply without the members that name the call.
fn result_of(reply: &Value) -> Value {
    let mut reply = reply.clone();
    for (member, value) in [
        ("ability", MAIL_DRAFTS),
        ("action", "send"),
        ("version", "1.0.0"),
    ] {
        let named = reply.as_object_mut().unwrap().remove(member);
        assert_eq!(named, Some(json!(value)), "{reply}");
    }
    reply
}

async fn rules(f: &Fixture) -> Vec<Rule> {
    f.planes
        .management
        .abilities
        .email_rules
        .list(None)
        .await
        .unwrap()
}

/// The audit row of the one call so far. It never names an address.
async fn audited(f: &Fixture) -> Value {
    let rows = tokio::time::timeout(HANG_GUARD, async {
        loop {
            let rows = audit(f).await;
            if !rows.is_empty() {
                return rows;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let journal = f.planes.activity_lines_for_test();
    for address in ["zoe@example.com", "example.net", "Always allow"] {
        assert!(!journal.contains(address), "{address} in the journal");
    }
    rows[0].clone()
}

/// Stop the worker at the given pass of `step`, counted from 1.
fn pause_at_pass(step: Step, pass: usize) -> Paused {
    let entering = Arc::new(tokio::sync::Notify::new());
    let (release, pause) = std::sync::mpsc::channel();
    let pause = Mutex::new(pause);
    let mut fake = Fake::sole_owner();
    let ready = Arc::clone(&entering);
    let passes = AtomicUsize::new(0);
    fake.hook = Some(Arc::new(move |actual| {
        if actual == step && passes.fetch_add(1, Ordering::SeqCst) + 1 == pass {
            ready.notify_one();
            pause.lock().unwrap().recv_timeout(HANG_GUARD).unwrap();
        }
        None
    }));
    (fake, entering, release)
}

/// Make one change at the given pass of `step`, counted from 1.
fn change_at_pass(step: Step, pass: usize, change: Change) -> Fake {
    let mut fake = Fake::sole_owner();
    let passes = AtomicUsize::new(0);
    fake.hook = Some(Arc::new(move |actual| {
        (actual == step && passes.fetch_add(1, Ordering::SeqCst) + 1 == pass).then_some(change)
    }));
    fake
}
