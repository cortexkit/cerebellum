use std::sync::{Arc, Mutex};

use serde_json::Value;
use tokio::time::Instant;

use super::{
    admission::left, AbilityGrants, Flight, GuardRefusal, Permit, RecordedMail, WatchStamp,
};
use crate::ability_grants::{Pair, Stamp};

/// The reply prepared for use if the original payload is no longer authorized.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SafeReply {
    Withheld(Value),
    Redacted(Value),
}

/// A command can accept a newer watch position while it is preparing to act,
/// but the final event and its reply must use the same position.
pub(super) struct ReplyWatch {
    stamp: Option<WatchStamp>,
    fixed: bool,
}

impl ReplyWatch {
    pub(super) fn new(stamp: Option<WatchStamp>) -> Self {
        Self {
            stamp,
            fixed: false,
        }
    }
}

impl SafeReply {
    pub(crate) fn body(&self) -> &Value {
        match self {
            Self::Redacted(body) | Self::Withheld(body) => body,
        }
    }
}

impl RecordedMail {
    #[cfg(test)]
    pub(crate) fn flights_for_test(&self) -> usize {
        self.0.permit.generation.in_flight_for_test()
    }

    pub(crate) fn owner(&self) -> &str {
        &self.0.permit.owner
    }

    pub(crate) fn choose_reply(&self, safe: SafeReply) -> SafeReply {
        self.0.decision.choose(safe)
    }

    pub(crate) fn safe_reply(&self) -> Option<SafeReply> {
        self.0.decision.safe()
    }

    pub(super) fn accept_reply_watch(&self, stamp: Option<WatchStamp>, final_event: bool) {
        let mut baseline = self.0.reply_watch.lock().unwrap();
        if !baseline.fixed {
            baseline.stamp = stamp;
            baseline.fixed = final_event;
        }
    }

    pub(crate) fn freeze_command_reply_watch(&self) {
        self.0.reply_watch.lock().unwrap().fixed = true;
    }

    fn reply_watch(&self) -> Option<WatchStamp> {
        self.0.reply_watch.lock().unwrap().stamp
    }

    /// A command reply cannot wait for new Mail authority after a marker.
    /// This wait uses the original watch without waiting for the grant lock.
    pub(crate) async fn command_reply_invalidated(&self, command: bool) {
        if let Some(mut watch) = self.0.watch.clone().filter(|_| command) {
            let baseline = self.reply_watch();
            let _ = watch.wait_for(|stamp| Some(*stamp) != baseline).await;
        } else {
            std::future::pending::<()>().await;
        }
    }
}

pub(crate) enum ReleaseStep<T> {
    Sent(T),
    Busy,
    RefreshWatch,
    RefreshFiles,
    Safe,
}

/// A replay may take this call's payload only after joining the in-flight
/// count for the Mail decision under which the call ran. A changed decision
/// closes that count to new holds and may have to wait for old ones to finish.
pub(crate) struct ReplayHold {
    call: RecordedMail,
    _flight: Flight,
}

impl ReplayHold {
    pub(crate) fn matches(&self, call: &RecordedMail) -> bool {
        self.call.same_call(call)
    }
}

impl AbilityGrants {
    #[cfg(test)]
    pub(crate) fn try_mail_release<T, R>(
        &self,
        call: &super::AdmittedCall,
        fresh: &Permit,
        full: T,
        enqueue: impl FnOnce(Result<T, &SafeReply>) -> R,
    ) -> Result<Option<R>, GuardRefusal> {
        let recorded = call.recorded();
        let mut enqueue = Some(enqueue);
        match self.try_recorded_mail_release(&recorded, fresh, None, call.cutoff, true, || {
            enqueue.take().unwrap()(Ok(full))
        })? {
            ReleaseStep::Sent(result) => Ok(Some(result)),
            ReleaseStep::Busy => Ok(None),
            ReleaseStep::Safe => Ok(Some(enqueue.take().unwrap()(Err(&recorded
                .safe_reply()
                .expect("chosen Mail reply"))))),
            ReleaseStep::RefreshFiles | ReleaseStep::RefreshWatch => {
                Err(self.mail_refusal(recorded.owner()))
            }
        }
    }

    /// Take a hold before asking the journal for a retained payload. The
    /// generation can't gain new work after a decision has retired it.
    pub(crate) async fn hold_mail_replay(
        self: &Arc<Self>,
        call: &RecordedMail,
        cutoff: Instant,
    ) -> Result<Option<ReplayHold>, GuardRefusal> {
        if call.safe_reply().is_some() {
            return Ok(None);
        }
        let store = Arc::clone(self);
        let replay = call.clone();
        let pending = tokio::task::spawn_blocking(move || {
            let owner = replay.owner();
            let Some(state) = store.grants.lock_within(left(cutoff)) else {
                return Err(store.mail_refusal(owner));
            };
            if state.ended(owner) {
                return Err(ended_refusal(&state.mail, owner));
            }
            if Instant::now() >= cutoff {
                return Err(state.mail.refusal(owner));
            }
            state.mail.still_same_call(&replay.0.permit)?;
            Ok(replay.0.decision.enqueue((), |result| {
                result.ok().map(|()| ReplayHold {
                    call: replay.clone(),
                    _flight: replay.0.permit.generation.hold(),
                })
            }))
        });
        tokio::time::timeout_at(cutoff, pending)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_else(|| Err(self.mail_refusal(call.owner())))
    }

    /// Wait off the async runtime and without a queue place. The caller must
    /// reserve again and check again, as the lock is not handed back to it.
    pub(crate) async fn wait_mail_release_lock(self: &Arc<Self>, cutoff: Instant) {
        let store = Arc::clone(self);
        let pending = tokio::task::spawn_blocking(move || {
            drop(store.grants.lock_within(left(cutoff)));
        });
        let _ = tokio::time::timeout_at(cutoff, pending).await;
    }

    pub(crate) async fn renew_release_files(
        self: &Arc<Self>,
        call: &RecordedMail,
        answer: &mut Permit,
        cutoff: Instant,
    ) -> Result<(), GuardRefusal> {
        answer.disk = Some(self.refresh_read_proof(call.owner(), cutoff).await?);
        Ok(())
    }

    pub(crate) async fn mail_release_answer(
        &self,
        call: &RecordedMail,
        cutoff: Instant,
        renew_watch: bool,
    ) -> Result<Permit, GuardRefusal> {
        tokio::select! {
            biased;
            _ = call.command_reply_invalidated(!renew_watch) => Err(self.mail_refusal(call.owner())),
            result = self.fresh_mail_answer(call.owner(), cutoff) => result,
        }
    }

    /// Called only with a queue place ready. The grant check and Mail check
    /// both linearize before enqueue, while the call's choice is still open.
    pub(crate) fn try_recorded_mail_release<T>(
        &self,
        call: &RecordedMail,
        fresh: &Permit,
        grant: Option<(&str, Stamp)>,
        cutoff: Instant,
        renew_watch: bool,
        enqueue: impl FnOnce() -> T,
    ) -> Result<ReleaseStep<T>, GuardRefusal> {
        let Some(state) = self.grants.try_lock() else {
            return Ok(ReleaseStep::Busy);
        };
        let owner = call.owner();
        if state.ended(owner) {
            return Err(ended_refusal(&state.mail, owner));
        }
        state.mail.check_observation(owner, &call.0.permit)?;
        state.mail.check_observation(owner, fresh)?;
        let watch = state.mail.watch.as_ref().map(|watch| watch.borrow());
        let current = watch.as_deref().copied();
        if call.0.permit.watch.map(|stamp| stamp.hard_end) != current.map(|stamp| stamp.hard_end)
            || current.is_some_and(|stamp| !stamp.open)
            || (!renew_watch && call.reply_watch() != current)
        {
            return Err(state.mail.refusal(owner));
        }
        if fresh.watch != current {
            return Ok(ReleaseStep::RefreshWatch);
        }
        if state.mail.disk.proof(owner) != fresh.disk
            || (fresh.disk.is_none() && !state.mail.fixture(owner))
        {
            return Ok(ReleaseStep::RefreshFiles);
        }
        if let Some((ability, stamp)) = grant {
            let pair = Pair::new(owner, ability);
            if state.stamp(&pair) != stamp || !state.row_counts(&pair) {
                return Err(GuardRefusal::GrantChanged);
            }
        }
        call.0.decision.enqueue((), |choice| match choice {
            Err(_) => Ok(ReleaseStep::Safe),
            Ok(()) if Instant::now() >= cutoff => Err(state.mail.refusal(owner)),
            Ok(()) => Ok(ReleaseStep::Sent(enqueue())),
        })
    }
}

fn ended_refusal(limits: &super::Limits, owner: &str) -> GuardRefusal {
    if limits.refusal(owner) == GuardRefusal::MailLimited {
        GuardRefusal::MailLimited
    } else {
        GuardRefusal::GrantChanged
    }
}

#[derive(Default)]
pub(super) struct DeliveryDecision(Mutex<Option<SafeReply>>);

impl DeliveryDecision {
    /// An expiry or drop may choose the reply without waiting for the store.
    /// The same choice belongs to the call for as long as it is retained.
    pub(super) fn choose(&self, reply: SafeReply) -> SafeReply {
        self.0.lock().unwrap().get_or_insert(reply).clone()
    }

    pub(super) fn safe(&self) -> Option<SafeReply> {
        self.0.lock().unwrap().clone()
    }

    /// Called only with the store locked and a queue place already available.
    /// Neither callback may wait. Sending a full reply does not latch a choice.
    pub(super) fn enqueue<T, R>(
        &self,
        full: T,
        send: impl FnOnce(Result<T, &SafeReply>) -> R,
    ) -> R {
        let decision = self.0.lock().unwrap();
        match decision.as_ref() {
            Some(safe) => send(Err(safe)),
            None => send(Ok(full)),
        }
    }
}
