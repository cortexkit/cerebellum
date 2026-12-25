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

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use cortexkit_fleet_guard::{Answer, AnswerState, CarrierBook, OwnKind, RecordToSign};
use serde_json::{json, Value};

use super::{carrier, random, Asked, Problem};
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
    /// The removals and the "Don't allow" of this computer that nobody has signed yet.
    own: Vec<RecordToSign>,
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
    /// Something couldn't be saved. The waits grow as well, but only up to a minute.
    RetrySave,
    For(Duration),
}

/// What became of a record that was handed over for a signature.
enum Handed {
    TakenOver,
    /// Nobody will ever sign it, so it counts on this computer alone.
    NeverSigned,
    NotYet,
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
        tokio::join!(grants.run_fleet_outbox(), grants.run_key_book_watch());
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
        let mut never_signed = Vec::new();
        for own in todo.own {
            match self.hand_over(&own).await {
                Handed::TakenOver => signed.push(own.id),
                Handed::NeverSigned => never_signed.push(own.id),
                Handed::NotYet => failed = true,
            }
        }
        if !(taken.is_empty() && signed.is_empty() && never_signed.is_empty()) {
            let noted = self.note_taken_over(&taken, &signed, &never_signed).await;
            failed |= noted.is_err();
        }
        if let Some(group) = todo.paused_in.as_ref() {
            if self.fleet.may_ask_for_all() {
                self.fleet.ask_for_all(group).await;
            }
        }
        if unsaved {
            Rest::RetrySave
        } else if failed {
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

    async fn hand_over(&self, own: &RecordToSign) -> Handed {
        let Ok(record) = serde_json::from_slice::<Value>(&own.record) else {
            return Handed::NotYet;
        };
        let mut params = json!({"record": record});
        let method = match own.kind {
            OwnKind::Deny => {
                // The record names what it forbids only by a digest.
                let Some(payload) = &own.payload else {
                    return Handed::NotYet;
                };
                params["payload_b64url"] = json!(URL_SAFE_NO_PAD.encode(payload));
                carrier::SIGN_DENY
            }
            _ => carrier::SIGN_REMOVAL,
        };
        match self.fleet.call(method, params).await {
            // It goes on counting here, and nobody can carry it anywhere else.
            Err(carrier::Failed::NeverSigned) if own.kind == OwnKind::Deny => Handed::NeverSigned,
            reply if taken_over(method, &reply) => Handed::TakenOver,
            _ => Handed::NotYet,
        }
    }

    /// Neither what was taken over nor what is never signed is handed over again.
    async fn note_taken_over(
        &self,
        answers: &[Answer],
        signed: &[String],
        never_signed: &[String],
    ) -> Result<(), Problem> {
        let step = self.fleet_step(|work| {
            for answer in answers {
                let step = work.guard.answered(&work.state, answer);
                work.take(step);
            }
            for id in signed.iter().chain(never_signed) {
                let step = work.guard.signed(&work.state, id);
                work.take(step);
            }
            for id in never_signed {
                work.is_never_signed(id);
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
    /// Delivered removals and "Don't allow" that couldn't be saved.
    fn unsaved(&self) -> Vec<Vec<u8>> {
        self.records().unsaved.clone()
    }

    /// Only when a minute has passed since the last question and the last delivery. The
    /// records that come as the answer wake the outbox one by one, and none of them may
    /// start the delivery from the beginning.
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
        let named = self.names_resync().await;
        let asked_at = self.records().group_changes;
        let (asked, params) = if named {
            let Some(name) = self.name_of_question() else {
                return;
            };
            let params = json!({"request": name});
            (Asked::Named(name), params)
        } else {
            (Asked::Unnamed(group.to_owned()), json!({}))
        };
        if !self.ask(carrier::RESYNC, params).await {
            return;
        }
        let mut records = self.records();
        if records.group_changes == asked_at {
            records.asked = Some(asked);
        }
    }

    /// `None` in no group, and when there is no randomness: a name that somebody could know
    /// beforehand would prove nothing. Then it's tried again with the next question.
    fn name_of_question(&self) -> Option<String> {
        let mut records = self.records();
        let failed = Cell::new(false);
        let mut book = CarrierBook::clone(&records.book);
        let name = book.question(&mut random(&failed))?.to_owned();
        if failed.get() {
            return None;
        }
        records.book = Arc::new(book);
        Some(name)
    }

    /// Whether Connected Devices gives the name of a question back, as it says now.
    pub(super) async fn names_resync(&self) -> bool {
        match self.carrier.get() {
            Some(carrier) => carrier.names_resync().await,
            None => false,
        }
    }

    async fn ask(&self, method: &'static str, params: Value) -> bool {
        taken_over(method, &self.call(method, params).await)
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value, carrier::Failed> {
        match self.carrier.get() {
            Some(carrier) => carrier.call(method, params).await,
            None => Err(carrier::Failed::NoAnswer),
        }
    }
}

fn taken_over(method: &str, reply: &Result<Value, carrier::Failed>) -> bool {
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
