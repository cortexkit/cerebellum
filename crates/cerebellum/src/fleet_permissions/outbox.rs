//! Tells Connected Devices what this computer decided, until it has taken
//! everything over.
//!
//! On an ordinary day this waits without a timer. A record that came or a
//! removal wakes it. It tries again after a while only when a call failed, and
//! after a restore it asks every minute until every removal was delivered. A record
//! whose signer isn't known yet needs nothing here: Connected Devices delivers it
//! again until it has a final answer, and each delivery looks at it anew.

use std::sync::atomic::Ordering;
use std::time::Duration;

use cortexkit_fleet_guard::{Answer, AnswerState, OwnKind, RecordToSign};
use serde_json::{json, Value};

use super::{carrier, Keys, Problem};
use crate::agent_grants::AgentGrants;

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(10 * 60);
/// While the shared permissions are paused, the Fonsos ask for each of them.
const PAUSED_RETRY: Duration = Duration::from_secs(60);

/// What is left to do.
#[derive(Default)]
struct Todo {
    /// Records wait for keys, or weren't looked at yet with the key book in this
    /// start.
    read_keys: bool,
    answers: Vec<Answer>,
    removals: Vec<RecordToSign>,
    /// The group whose removals may be missing here, so that its permissions pause.
    paused_in: Option<String>,
    /// When time alone changes something: a record that is dated ahead.
    due_at_ms: Option<u64>,
}

/// How long the outbox may rest if nothing wakes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rest {
    UntilWoken,
    /// A call failed. The waits grow.
    Retry,
    For(Duration),
}

/// Stops the work when the module ends.
#[cfg(not(test))]
pub(crate) struct Task(tokio::task::JoinHandle<()>);

#[cfg(not(test))]
impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(not(test))]
pub(crate) fn start(grants: std::sync::Arc<AgentGrants>) -> Task {
    Task(tokio::spawn(async move { grants.run_fleet_outbox().await }))
}

impl AgentGrants {
    pub(super) async fn run_fleet_outbox(&self) {
        let mut retry = FIRST_RETRY;
        let mut due = false;
        loop {
            let rest = self.clear_fleet_outbox(due).await;
            let wait = match rest {
                Rest::Retry => {
                    let wait = retry;
                    retry = (retry * 2).min(LAST_RETRY);
                    Some(wait)
                }
                Rest::For(wait) => {
                    retry = FIRST_RETRY;
                    Some(wait)
                }
                Rest::UntilWoken => {
                    retry = FIRST_RETRY;
                    None
                }
            };
            due = tokio::select! {
                () = self.fleet.work.notified() => false,
                () = after(wait) => true,
            };
        }
    }

    /// One pass over everything that is left. `due` looks at every record again,
    /// because the time for one of them may have come.
    pub(super) async fn clear_fleet_outbox(&self, due: bool) -> Rest {
        let mut failed = false;
        if due || self.fleet_todo().await.is_some_and(|todo| todo.read_keys) {
            match self.look_at_shared_again().await {
                Ok(()) => {}
                // A computer without a group has nothing to tell anybody.
                Err(Problem::Refused(_) | Problem::Unusable(_)) => return Rest::UntilWoken,
                Err(_) => failed = true,
            }
        }
        let Some(todo) = self.fleet_todo().await else {
            return if failed {
                Rest::Retry
            } else {
                Rest::UntilWoken
            };
        };
        failed |= todo.read_keys;

        // "Applied" and "removed" tell the person that something no longer happens
        // here. That isn't so yet while an email that it stops is being handed to
        // Mail.
        let confirms =
            |answer: &Answer| matches!(answer.state, AnswerState::Applied | AnswerState::Removed);
        let settled = !todo.answers.iter().any(confirms) || self.withdrawn_sends_ended().await;
        let mut taken = Vec::new();
        for answer in todo.answers {
            if (settled || !confirms(&answer)) && self.report(&answer).await {
                taken.push(answer);
            } else {
                failed = true;
            }
        }
        let mut signed = Vec::new();
        for removal in todo.removals {
            if self.hand_over(&removal).await {
                signed.push(removal.id);
            } else {
                failed = true;
            }
        }
        if !(taken.is_empty() && signed.is_empty()) {
            failed |= self.note_taken_over(&taken, &signed).await.is_err();
        }
        if let Some(group) = todo.paused_in.as_ref() {
            if self.fleet.may_ask_for_all() {
                self.fleet.ask_for_all(group).await;
            }
        }
        if failed {
            Rest::Retry
        } else if todo.paused_in.is_some() {
            Rest::For(PAUSED_RETRY)
        } else {
            todo.due_at_ms.map_or(Rest::UntilWoken, |due| {
                Rest::For(Duration::from_millis(
                    due.saturating_sub(self.now_ms()).max(1),
                ))
            })
        }
    }

    /// `None` before anything was ever shared here, and while the file can't be
    /// read.
    async fn fleet_todo(&self) -> Option<Todo> {
        // The email rules first, then the records, as for every step.
        let mut mail = self.fleet.mail().lock().await;
        crate::journal::off_worker(|| {
            let mut records = self.fleet.records();
            if records.unusable.is_some() {
                return None;
            }
            if !records.opened {
                // Without a file there is nothing to do, except when its mark says
                // that there was one.
                return (records.saved.is_some() || records.mark.is_some()).then(|| Todo {
                    read_keys: true,
                    ..Todo::default()
                });
            }
            let mut todo = Todo {
                // This computer may have left its group while nobody told this
                // program, and then no removal can arrive any more.
                read_keys: records.keys_missing || !records.book_read,
                answers: records.answers.values().cloned().collect(),
                ..Todo::default()
            };
            // Nothing is changed by this step, so it saves nothing.
            let looked = self.fleet_step_locked(&mut mail, &mut records, Keys::Without, |work| {
                Ok((
                    work.guard.records_to_sign(&work.state, &work.env),
                    work.guard.paused(&work.state, &work.env),
                    work.guard.next_expiry(&work.state, &work.env),
                ))
            });
            if let Ok(looked) = looked {
                let (own, paused, due_at_ms) = looked.reply;
                // This version makes no "Don't allow" of its own.
                let removals = own.into_iter().filter(|own| own.kind == OwnKind::Removal);
                todo.removals = removals.collect();
                if paused {
                    let saved = records.saved.as_ref();
                    todo.paused_in = saved.and_then(|saved| saved.computer.fleet_id.clone());
                }
                todo.due_at_ms = due_at_ms;
                // No permission that is taken in has an end, so only a record that is
                // dated ahead has a time. The library doesn't say of which kind it is.
                records.dated_ahead = due_at_ms.is_some();
                self.fleet.show_health(&records);
            }
            Some(todo)
        })
    }

    /// With the keys as they are now, also after a start or a restore.
    async fn look_at_shared_again(&self) -> Result<(), Problem> {
        let book = self
            .fleet
            .read_book()
            .await
            .ok_or(Problem::ConnectedDevicesSilent)?;
        let step = self.fleet_step(Keys::Read(&book), |work| {
            work.recheck();
            Ok(())
        });
        step.await.map(|_| ())
    }

    /// Whether Connected Devices took the answer over.
    async fn report(&self, answer: &Answer) -> bool {
        let Ok(mut params) = serde_json::to_value(answer) else {
            return false;
        };
        params["seq"] = json!(self.fleet.reports.fetch_add(1, Ordering::Relaxed) + 1);
        self.fleet.ask(carrier::REPORT, params).await
    }

    async fn hand_over(&self, removal: &RecordToSign) -> bool {
        let Ok(record) = serde_json::from_slice::<Value>(&removal.record) else {
            return false;
        };
        self.fleet
            .ask(carrier::SIGN_REMOVAL, json!({"record": record}))
            .await
    }

    async fn note_taken_over(&self, answers: &[Answer], signed: &[String]) -> Result<(), Problem> {
        let step = self.fleet_step(Keys::Without, |work| {
            for answer in answers {
                let step = work.guard.answered(&work.state, answer);
                work.take(step);
            }
            for id in signed {
                let step = work.guard.signed(&work.state, id);
                work.take(step);
            }
            Ok(())
        });
        step.await?;
        let mut records = self.fleet.records();
        for answer in answers {
            // A newer answer about the same record still has to go out.
            if records.answers.get(&answer.record_id) == Some(answer) {
                records.answers.remove(&answer.record_id);
            }
        }
        Ok(())
    }
}

impl super::Fleet {
    /// At most once a minute. The records that come as the answer wake the outbox
    /// one by one, and none of them may start the delivery from the beginning.
    fn may_ask_for_all(&self) -> bool {
        let mut records = self.records();
        let may = records
            .asked_for_all
            .is_none_or(|asked| asked.elapsed() >= PAUSED_RETRY);
        if may {
            records.asked_for_all = Some(tokio::time::Instant::now());
        }
        may
    }

    /// Ask Connected Devices to deliver every record again. The answer comes as
    /// deliveries and a call of its own, and that call counts only if Connected
    /// Devices has taken this question over.
    pub(super) async fn ask_for_all(&self, group: &str) {
        if self.ask(carrier::RESYNC, json!({})).await {
            self.records().asked_about = Some(group.to_owned());
        }
    }

    async fn ask(&self, method: &'static str, params: Value) -> bool {
        let Some(carrier) = self.carrier.get() else {
            return false;
        };
        match carrier.call(method, params).await {
            Ok(reply) => method == carrier::RESYNC || reply["queued"] == true,
            Err(carrier::NoAnswer) => false,
        }
    }
}

/// Never, and without a timer, when there is no wait.
async fn after(wait: Option<Duration>) {
    match wait {
        Some(wait) => tokio::time::sleep(wait).await,
        None => std::future::pending().await,
    }
}
