//! Tells Connected Devices what this computer decided, until it has taken
//! everything over.
//!
//! On an ordinary day this waits without a timer. A record that came or a
//! removal wakes it. It tries again after a while only when a call or a save failed, and
//! after a restore it asks until every removal was delivered, whenever a minute has
//! passed without a delivery. A record whose signer isn't known yet needs nothing here:
//! every record is looked at again when the key book changes.

use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use cortexkit_fleet_guard::{Answer, AnswerState, CarrierBook, RecordToSign};
use serde_json::{json, Value};

use super::{carrier, random, Problem, Records};
use crate::agent_grants::AgentGrants;

const FIRST_RETRY: Duration = Duration::from_secs(1);
const LAST_RETRY: Duration = Duration::from_secs(10 * 60);
/// The longest wait while something that takes away couldn't be saved: what the person
/// removed or refused still counts here.
const LAST_SAVE_RETRY: Duration = Duration::from_secs(60);
/// While the shared permissions are paused, the Fonsos ask for each of them.
const PAUSED_RETRY: Duration = Duration::from_secs(60);

/// What is left to do.
#[derive(Default)]
struct Todo {
    /// The last look at the records couldn't be saved.
    look_again: bool,
    answers: Vec<Answer>,
    /// The removals of this computer that nobody has signed yet.
    own: Vec<RecordToSign>,
    /// Removals of its group may be missing here, so the shared permissions pause.
    paused: bool,
    /// When time alone changes something: a record that is dated ahead.
    due_at_ms: Option<u64>,
}

/// How long the outbox may rest if nothing wakes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rest {
    UntilWoken,
    /// A call failed. The waits grow.
    Retry,
    /// Something couldn't be saved. The waits grow as well, but only up to a minute.
    RetrySave,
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
    Task(tokio::spawn(async move {
        tokio::join!(
            grants.run_fleet_outbox(),
            grants.run_key_book_watch(),
            grants.run_mark_folder_proof(),
        );
    }))
}

impl AgentGrants {
    pub(super) async fn run_fleet_outbox(&self) {
        let mut retry = FIRST_RETRY;
        let mut due = false;
        loop {
            let rest = self.clear_fleet_outbox(due).await;
            let wait = match rest {
                Rest::Retry | Rest::RetrySave => {
                    let wait = match rest {
                        Rest::RetrySave => retry.min(LAST_SAVE_RETRY),
                        _ => retry,
                    };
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
        let mut unsaved = false;
        for container in self.fleet.unsaved() {
            unsaved |= matches!(
                self.take_in(&container, None, false).await,
                Err(Problem::NotSaved)
            );
        }
        if due || self.fleet_todo().await.is_some_and(|todo| todo.look_again) {
            match self.look_at_shared_again().await {
                Ok(()) => {}
                // A computer without a group has nothing to tell anybody.
                Err(Problem::Refused(_) | Problem::Unusable(_)) => return Rest::UntilWoken,
                Err(_) => unsaved = true,
            }
        }
        let Some(todo) = self.fleet_todo().await else {
            return if unsaved {
                Rest::RetrySave
            } else {
                Rest::UntilWoken
            };
        };
        unsaved |= todo.look_again;

        // The acknowledgment is independent of the pending removals. A lost
        // reply must not keep those records from reaching the carrier again.
        let held = match self.acknowledge_hold().await {
            Ok(held) => held,
            Err(Rest::RetrySave) => {
                unsaved = true;
                true
            }
            Err(_) => {
                failed = true;
                true
            }
        };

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
        for own in todo.own {
            if self.hand_over(&own).await {
                signed.push(own.id);
            } else {
                failed = true;
            }
        }
        if !(taken.is_empty() && signed.is_empty()) {
            failed |= self.note_taken_over(&taken, &signed).await.is_err();
        }
        if todo.paused && !held && self.fleet.may_ask_for_all() {
            self.fleet.ask_for_all().await;
        }
        if unsaved {
            Rest::RetrySave
        } else if failed {
            Rest::Retry
        } else if todo.paused {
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
        crate::blocking_permits::block_in_place_if_supported(|| {
            let mut records = self.fleet.records();
            if records.unusable.is_some() {
                return None;
            }
            if !records.opened {
                // Without a file there is nothing to do. If something says that there was
                // one, the message that names the group of this computer comes first.
                return (records.saved.is_some() || records.look_again).then(|| Todo {
                    look_again: true,
                    ..Todo::default()
                });
            }
            let mut todo = Todo {
                look_again: records.look_again,
                answers: records.answers.values().cloned().collect(),
                ..Todo::default()
            };
            // Nothing is changed by this step, so it saves nothing.
            let looked = self.fleet_step_locked(&mut mail, &mut records, None, |work| {
                Ok((
                    work.guard.records_to_sign(&work.state, &work.env),
                    work.guard.paused(&work.state, &work.env),
                    work.guard.next_expiry(&work.state, &work.env),
                ))
            });
            if let Ok(looked) = looked {
                let (own, paused, due_at_ms) = looked.reply;
                todo.own = own;
                let saved = records.saved.as_ref();
                todo.paused =
                    paused && saved.is_some_and(|saved| saved.computer.fleet_id.is_some());
                todo.due_at_ms = due_at_ms;
                // No permission that is taken in has an end, so only a record that is
                // dated ahead has a time. The library doesn't say of which kind it is.
                records.dated_ahead = due_at_ms.is_some();
                self.fleet.show_health(&records);
            }
            Some(todo)
        })
    }

    async fn look_at_shared_again(&self) -> Result<(), Problem> {
        let step = self.fleet_step(|work| {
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

    /// Whether Connected Devices took the removal over.
    async fn hand_over(&self, own: &RecordToSign) -> bool {
        let Ok(record) = serde_json::from_slice::<Value>(&own.record) else {
            return false;
        };
        let params = json!({"record": record});
        self.fleet.ask(carrier::SIGN_REMOVAL, params).await
    }

    /// During recovery the guard still returns our own removals and denies
    /// until their signed forms arrive. The carrier may have lost its queue.
    async fn note_taken_over(&self, answers: &[Answer], signed: &[String]) -> Result<(), Problem> {
        let step = self.fleet_step(|work| {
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

    /// Tell Connected Devices that even a restart cannot bring back an old
    /// permission. Never send this on the strength of the in-memory pause.
    async fn acknowledge_hold(&self) -> Result<bool, Rest> {
        let (generation, name, hold) = {
            let mut records = self.fleet.records();
            let Some(hold) = records.book.hold().map(str::to_owned) else {
                return Ok(false);
            };
            if !records.current_group || records.asked.is_some() {
                return Ok(true);
            }
            if !records.opened || !records.paused || records.look_again {
                return Err(Rest::RetrySave);
            }
            let saved = records.saved.as_ref().and_then(|saved| saved.state.mark());
            if let Some(place) = &records.place {
                records.mark = place.load_mark();
                self.save_mark(&mut records);
                if saved.is_none() || records.mark != saved {
                    return Err(Rest::RetrySave);
                }
            }
            let name = name_of_question(&mut records).ok_or(Rest::Retry)?;
            (records.group_changes, name, hold)
        };
        let params = json!({"request": name, "hold": hold});
        if !self.fleet.ask(carrier::RESYNC, params).await {
            return Err(Rest::Retry);
        }
        let mut records = self.fleet.records();
        if records.group_changes == generation {
            records.asked = Some(name);
        }
        Ok(true)
    }
}

impl super::Fleet {
    /// Delivered removals and "Don't allow" that couldn't be saved.
    fn unsaved(&self) -> Vec<Vec<u8>> {
        self.records().unsaved.clone()
    }

    /// Retry after a minute without a question or delivery on this watch. The
    /// records that come as the answer wake the outbox one by one, and none of them may
    /// start the delivery from the beginning.
    fn may_ask_for_all(&self) -> bool {
        let mut records = self.records();
        if records.no_book_since.is_some() || records.book.hold().is_some() {
            return false;
        }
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
    ///
    /// It isn't asked if the name wouldn't come back with the answer: nobody could tell
    /// such an answer from one that was sent before the question. Then the pause stays, and
    /// the next step looks again.
    pub(super) async fn ask_for_all(&self) {
        if !self.names_resync().await {
            return;
        }
        let (asked_at, name) = {
            let mut records = self.records();
            if records.book.hold().is_some() {
                return;
            }
            let Some(name) = name_of_question(&mut records) else {
                return;
            };
            (records.group_changes, name)
        };
        if !self.ask(carrier::RESYNC, json!({"request": name})).await {
            return;
        }
        let mut records = self.records();
        if records.group_changes == asked_at {
            records.asked = Some(name);
        }
    }

    /// Whether Connected Devices gives the name of a question back, as it says now.
    async fn names_resync(&self) -> bool {
        match self.carrier.get() {
            Some(carrier) => carrier.names_resync().await,
            None => false,
        }
    }

    async fn ask(&self, method: &'static str, params: Value) -> bool {
        taken_over(method, &self.call(method, params).await)
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value, carrier::NoAnswer> {
        match self.carrier.get() {
            Some(carrier) => carrier.call(method, params).await,
            None => Err(carrier::NoAnswer),
        }
    }
}

/// A predictable name proves nothing. Don't keep the question on failure.
fn name_of_question(records: &mut Records) -> Option<String> {
    let failed = Cell::new(false);
    let mut book = CarrierBook::clone(&records.book);
    let name = book.question(&mut random(&failed))?.to_owned();
    if failed.get() {
        return None;
    }
    records.book = Arc::new(book);
    Some(name)
}

fn taken_over(method: &str, reply: &Result<Value, carrier::NoAnswer>) -> bool {
    let reply = reply.as_ref();
    // An empty reply says that everything will come. Anything else isn't known to say so,
    // and the pause must not end on it.
    reply.is_ok_and(|reply| match method {
        carrier::RESYNC => *reply == json!({}),
        _ => reply["queued"] == true,
    })
}

/// Never, and without a timer, when there is no wait.
async fn after(wait: Option<Duration>) {
    match wait {
        Some(wait) => tokio::time::sleep(wait).await,
        None => std::future::pending().await,
    }
}
