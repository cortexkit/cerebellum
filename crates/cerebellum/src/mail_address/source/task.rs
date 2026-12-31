//! Connection-owned scheduling and the page's view of checked assignments.

mod drive;
pub(super) use drive::initial;
pub(super) mod run;
#[cfg(test)]
mod tests;

use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
    time::Duration,
};

use subc_protocol::MachineId;
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::{timeout_at, Instant},
};

use super::{
    super::{assigned::MissingPermission, batches, MailWorker},
    checks::{self, Clock},
    index::{Index, Route},
    progress::{Fault, ProgressFile},
};
use crate::{ability_grants::AbilityGrants, mail_restrictions};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum State {
    Starting,
    Ok,
    MailClosed,
    PermissionMissing(Option<MissingPermission>),
    SignInNeeded,
    FonsoElsewhere,
    Pending,
    ClockWrong,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Gap {
    pub(crate) id: String,
    pub(crate) from_ms: Option<u64>,
    pub(crate) to_ms: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PageState {
    pub(crate) revision: u64,
    pub(crate) state: State,
    pub(crate) last_checked_ms: Option<u64>,
    pub(crate) next_check_ms: Option<u64>,
    pub(crate) gap: Option<Gap>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NotChecked {
    NotCurrent,
    Unavailable(State),
    ClockReset,
}

pub(crate) struct Complete {
    #[cfg(test)]
    pub(in crate::mail_address) file: Arc<ProgressFile>,
    pub(in crate::mail_address) checked_at_ms: u64,
    pub(in crate::mail_address) proof_lost: bool,
    pub(in crate::mail_address) eligible: Vec<batches::Item>,
    oldest_undecided: Option<u64>,
}

impl Complete {
    /// Before answering with a count, the notice route must read the selected
    /// group again and verify that the assignment still authorizes the reply.
    pub(in crate::mail_address) fn observation(&self) -> batches::Observation<'_> {
        if self.proof_lost {
            batches::Observation::ProofLost
        } else {
            batches::Observation::Complete(batches::Scan {
                checked_at_ms: self.checked_at_ms,
                eligible: &self.eligible,
                oldest_undecided: self.oldest_undecided,
            })
        }
    }
}

pub(crate) struct MatchesChanged<'a> {
    pub(crate) change_id: [u8; 16],
    pub(crate) assignment: &'a str,
    pub(crate) revision: u64,
}

// The permission store is locked while a checked hint is enqueued, so the
// callback must not wait, read the registry, or reenter the store.
type Publisher = Arc<dyn Fn(MatchesChanged<'_>) + Send + Sync>;
type Outcome = Result<Arc<Complete>, NotChecked>;

enum Request {
    Check {
        assignment: String,
        revision: u64,
        deadline: Instant,
        reply: oneshot::Sender<Outcome>,
    },
    Addresses([u8; 32]),
    ProgressChanged {
        assignment: String,
        revision: u64,
    },
    Recheck {
        assignment: String,
        revision: u64,
        clock_reset: bool,
    },
}

struct Services {
    grants: Arc<AbilityGrants>,
    mail: Arc<MailWorker>,
    machine: Arc<MachineId>,
    data_home: PathBuf,
    publisher: Publisher,
    wall: Clock,
    ended: Arc<AtomicBool>,
}

impl Services {
    fn file(&self, assignment: &str, route: &Route) -> Result<ProgressFile, Fault> {
        ProgressFile::new(
            &self.data_home,
            assignment,
            checks::binding(&self.machine, &route.owner, route.address),
        )
    }
}

#[derive(Clone)]
struct Page {
    counter: u64,
    states: BTreeMap<String, PageState>,
    index: Option<Arc<Index>>,
    complete: bool,
}

pub(crate) struct Task {
    ended: Arc<AtomicBool>,
    send: mpsc::Sender<Request>,
    page: watch::Receiver<Page>,
    worker: JoinHandle<()>,
}

impl Drop for Task {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Task {
    pub(super) fn stop(&self) {
        // A running blocking call can outlive the async task, but cannot
        // start another Mail question or publish what it read.
        self.ended.store(true, Ordering::Release);
        self.worker.abort();
    }

    pub(super) fn open(&self) -> bool {
        !self.ended.load(Ordering::Acquire)
    }

    /// Start one reader for the restriction reader's service connection.
    /// Drop it with that connection. The publisher may enqueue without waiting.
    #[cfg(not(test))]
    pub(crate) fn start(
        restrictions: &Arc<mail_restrictions::Task>,
        grants: Arc<AbilityGrants>,
        mail: Arc<MailWorker>,
        machine: MachineId,
        data_home: &std::path::Path,
        publisher: impl Fn(MatchesChanged<'_>) + Send + Sync + 'static,
    ) -> Option<Self> {
        Self::spawn(
            restrictions,
            Services {
                grants,
                mail,
                machine: Arc::new(machine),
                data_home: data_home.to_owned(),
                publisher: Arc::new(publisher),
                wall: Arc::new(checks::clock),
                ended: Arc::default(),
            },
        )
    }

    fn spawn(restrictions: &Arc<mail_restrictions::Task>, services: Services) -> Option<Self> {
        let counter = u64::from_le_bytes(nonce()?[..8].try_into().ok()?);
        let (page, view) = watch::channel(Page {
            counter,
            states: BTreeMap::new(),
            index: None,
            complete: false,
        });
        let (send, receive) = mpsc::channel(32);
        let ended = Arc::clone(&services.ended);
        let updates = restrictions.assignment_updates();
        let restrictions = Arc::downgrade(restrictions);
        let worker = tokio::spawn(drive::run(services, restrictions, updates, page, receive));
        Some(Self {
            ended,
            send,
            page: view,
            worker,
        })
    }

    #[cfg(test)]
    pub(in crate::mail_address) fn simulated(
        registry: &mail_restrictions::SourceRegistry,
        mail: Arc<MailWorker>,
        wall: impl Fn() -> Option<u64> + Send + Sync + 'static,
        publisher: impl Fn(MatchesChanged<'_>) + Send + Sync + 'static,
    ) -> Self {
        Self::spawn(
            &registry.task,
            Services {
                grants: registry.store(),
                mail,
                machine: Arc::new(
                    MachineId::parse(mail_restrictions::SourceRegistry::MACHINE).unwrap(),
                ),
                data_home: registry.home().to_owned(),
                publisher: Arc::new(publisher),
                wall: Arc::new(wall),
                ended: Arc::default(),
            },
        )
        .unwrap()
    }

    pub(crate) async fn check_now(
        &self,
        assignment: &str,
        revision: u64,
        deadline: Instant,
    ) -> Outcome {
        timeout_at(deadline, async {
            let (reply, result) = oneshot::channel();
            self.send
                .send(Request::Check {
                    assignment: assignment.to_owned(),
                    revision,
                    deadline,
                    reply,
                })
                .await
                .map_err(|_| NotChecked::Unavailable(State::Unknown))?;
            result
                .await
                .unwrap_or(Err(NotChecked::Unavailable(State::Unknown)))
        })
        .await
        .unwrap_or(Err(NotChecked::Unavailable(State::Unknown)))
    }

    #[cfg(test)]
    pub(crate) fn state(&self, assignment: &str, revision: u64) -> Option<PageState> {
        let page = self.page.borrow();
        page.states
            .get(assignment)
            .filter(|state| state.revision == revision)
            .cloned()
    }

    pub(super) fn cached_page(
        &self,
        assignment: &str,
        revision: u64,
    ) -> Result<(Arc<Index>, Route, PageState), NotChecked> {
        let page = self.page.borrow();
        let unknown = NotChecked::Unavailable(State::Unknown);
        let index = page.index.as_ref().ok_or(unknown)?;
        let route = index.route(assignment, revision)?;
        let state = page
            .states
            .get(assignment)
            .filter(|state| state.revision == revision)
            .cloned()
            .ok_or(unknown)?;
        Ok((Arc::clone(index), route, state))
    }

    pub(crate) fn watch(&self) -> StateWatch {
        StateWatch(self.page.clone())
    }

    pub(crate) async fn addresses_changed(&self, digest: [u8; 32]) {
        let _ = self.send.send(Request::Addresses(digest)).await;
    }

    /// Refresh the state after the notice route or the operator saves progress.
    /// This does not start a check or grant permission to write a file.
    pub(crate) async fn progress_changed(&self, assignment: &str, revision: u64) {
        let _ = self
            .send
            .send(Request::ProgressChanged {
                assignment: assignment.to_owned(),
                revision,
            })
            .await;
    }

    pub(super) async fn recheck(&self, assignment: &str, revision: u64, clock_reset: bool) {
        let _ = self
            .send
            .send(Request::Recheck {
                assignment: assignment.into(),
                revision,
                clock_reset,
            })
            .await;
    }
}

pub(crate) struct StateWatch(watch::Receiver<Page>);

impl StateWatch {
    pub(crate) fn counter(&mut self) -> u64 {
        self.0.borrow_and_update().counter
    }

    pub(crate) async fn changed(&mut self) -> Option<u64> {
        self.0.changed().await.ok()?;
        Some(self.counter())
    }
}

fn nonce() -> Option<[u8; 16]> {
    let mut random = [0; 16];
    getrandom::getrandom(&mut random).ok()?;
    Some(random)
}

fn pause(elapsed: Duration) -> Duration {
    (elapsed.saturating_mul(20)).clamp(Duration::from_secs(60), Duration::from_secs(600))
}
