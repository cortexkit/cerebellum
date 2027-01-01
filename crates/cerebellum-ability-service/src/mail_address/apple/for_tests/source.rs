use super::{
    assigned::{account, trial_with, Trial},
    Fake, Letter, ADDRESS,
};
use crate::mail_address::batches::{Handoff, Progress};
use crate::{
    mail_address::{
        assigned::accounts::{Inventory, Loopback},
        batches,
        source::task::Task,
        MailWorker,
    },
    mail_restrictions::SourceRegistry as Registry,
};
use serde_json::{json, Value as Json};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};
use subc_protocol::MachineId;
use tokio::time::Instant as AsyncInstant;

pub async fn confirmed_batch(registry: &Registry, letters: Vec<Letter>, now: u64) -> String {
    let checker = setup(registry, letters, now);
    let checked = checker.task.check_now(ONE, 2, by()).await.unwrap();
    let file = &checked.file;
    let scope = file.scope(2);
    let Handoff::Proposed(new) = Progress::new(scope)
        .next_batch(scope, null_request(2), checked.observation(), now)
        .unwrap()
    else {
        panic!("expected a batch");
    };
    let (
        progress,
        batches::Reply::Batch {
            batch_ref,
            position,
            ..
        },
    ) = new.commit(file).unwrap()
    else {
        panic!("expected a batch reply");
    };
    let accepted = batches::Request {
        accepted_position: Some(&position),
        ..null_request(2)
    };
    let Handoff::Proposed(confirm) = progress
        .next_batch(scope, accepted, checked.observation(), now)
        .unwrap()
    else {
        panic!("expected a confirmation");
    };
    let (_, confirmed) = confirm.commit(file).unwrap();
    assert!(matches!(confirmed, batches::Reply::Nothing { .. }));
    drop(checker);
    batch_ref
}

pub const ONE: &str = "first-assignment";
pub const TWO: &str = "second-assignment";
pub const A: &str = Registry::FIRST;
pub const B: &str = Registry::SECOND;
pub const OTHER: &str = "receipts@example.com";

pub fn row(owner: &str, id: &str, account_id: &str, address: &str, revision: u64) -> Json {
    let machine = MachineId::parse(Registry::MACHINE).unwrap();
    let inventory = Inventory::new(vec![account(account_id, address)], Loopback::Refuse).unwrap();
    let picker = inventory.picker_reply(&machine).unwrap();
    json!({
        "agent_id": owner, "assignment_id": id, "revision": revision.to_string(),
        "address_id": picker["addresses"][0]["address_id"], "address": address,
        "rule": {"all_new": true}, "effective_ms": 1700,
        "history": [], "state": "active", "source": "apple_mail", "module_id": "cerebellum",
        "computer_id": Registry::MACHINE,
    })
}

pub fn reply(position: u64, row: Json) -> Json {
    Registry::reply(position, 1, "here", 0, vec![row])
}

pub(crate) struct Setup {
    pub(crate) task: Arc<Task>,
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "the source tests inspect the simulated worker, clock and hints"
        )
    )]
    pub(crate) worker: Arc<MailWorker>,
    #[cfg_attr(
        not(test),
        allow(
            dead_code,
            reason = "the source tests inspect the simulated Apple Mail events"
        )
    )]
    pub(crate) raw: Arc<Fake>,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "the source tests advance the simulated clock")
    )]
    pub(crate) now: Arc<AtomicU64>,
    #[cfg_attr(
        not(test),
        allow(dead_code, reason = "only the source tests receive the hints")
    )]
    pub(crate) hints: tokio::sync::mpsc::UnboundedReceiver<(String, u64, [u8; 16])>,
}

pub(crate) fn setup(registry: &Registry, letters: Vec<Letter>, now: u64) -> Setup {
    let Trial { raw, worker, .. } = trial_with(letters);
    let worker = Arc::new(worker);
    let now = Arc::new(AtomicU64::new(now));
    let clock = Arc::clone(&now);
    let (publish, hints) = tokio::sync::mpsc::unbounded_channel();
    let task = Arc::new(Task::simulated(
        registry,
        Arc::clone(&worker),
        move || Some(clock.load(Ordering::Acquire)),
        move |hint| {
            let _ = publish.send((hint.assignment.to_owned(), hint.revision, hint.change_id));
        },
    ));
    Setup {
        raw,
        worker,
        task,
        hints,
        now,
    }
}

pub async fn first() -> Registry {
    Registry::new(
        &[(A, 1, true)],
        &[(A, reply(1, row(A, ONE, "a", ADDRESS, 2)))],
    )
    .await
}

pub(crate) fn by() -> AsyncInstant {
    AsyncInstant::now() + Duration::from_secs(8)
}

pub(crate) fn null_request(revision: u64) -> batches::Request<'static> {
    batches::Request {
        revision,
        accepted_position: None,
        discard_batch_ref: None,
        settle_previous: None,
    }
}
