//! Waiting for the person while macOS asks whether Notes may be controlled.

use std::{future::Future, sync::Arc, time::Duration};

use tokio::time::Instant;

use crate::{
    ability::{call::AbilityCall, serving::ReadResult, Refusal},
    ability_helper::STOP_POLL,
    budgets::CONSENT_PARK_LIMIT_MS,
    mail_address::automation::Question,
};

/// Finishes an offer whose first read found no permission. That read ends with
/// its source's turn, after ten seconds, but the person may need longer to
/// read macOS's question. They get as long as for Calendar's question, and
/// nothing else waits for Notes in the meantime.
pub(crate) async fn finish_offer(
    question: &Question,
    gate: &Arc<dyn AbilityCall>,
    read_again: impl Future<Output = ReadResult>,
) -> ReadResult {
    let asked = question.is_pending();
    let end = Instant::now() + Duration::from_millis(CONSENT_PARK_LIMIT_MS);
    while question.is_pending() {
        if gate.stopped() {
            return Ok(None);
        }
        let now = Instant::now();
        if now >= end {
            return Err(Refusal::OfferSetupDeclined);
        }
        question.wait_until_idle(end.min(now + STOP_POLL)).await;
    }
    match read_again.await {
        // macOS doesn't ask twice, so an earlier no is changed in System Settings.
        Err(Refusal::NotesPermission) if asked => Err(Refusal::OfferSetupDeclined),
        Err(Refusal::NotesPermission) => Err(Refusal::Unavailable("setup_needed")),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ability::serving::ReadReply;
    use crate::terminal_arbiter::TerminalArbiter;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use subc_protocol::{Frame, FrameType};
    use tokio::time::sleep;

    const NO: fn() -> ReadResult = || Err(Refusal::NotesPermission);
    const YES: fn() -> ReadResult = || Ok(Some(ReadReply::OfferReady));

    fn gate() -> Arc<dyn AbilityCall> {
        Arc::new(TerminalArbiter::new(
            Frame::build(
                FrameType::Request,
                crate::control_flags(),
                19,
                1,
                7,
                Vec::new(),
            )
            .unwrap(),
        ))
    }

    /// Runs an offer whose question is answered after `answer_after`, and says
    /// how long it took and how often Notes was read again.
    async fn offer(
        answer_after: Option<Duration>,
        then: fn() -> ReadResult,
    ) -> (ReadResult, Duration, usize) {
        let question = Arc::new(Question::default());
        let held = question.check().ok().unwrap();
        held.asking();
        tokio::spawn(async move {
            match answer_after {
                Some(after) => sleep(after).await,
                None => std::future::pending().await,
            }
            drop(held);
        });
        let reads = AtomicUsize::new(0);
        let start = Instant::now();
        let result = finish_offer(&question, &gate(), async {
            reads.fetch_add(1, Ordering::SeqCst);
            then()
        })
        .await;
        (result, start.elapsed(), reads.into_inner())
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_answer_to_the_notes_question_still_lists_the_folders() {
        let (result, took, reads) = offer(Some(Duration::from_secs(90)), YES).await;
        assert!(matches!(result, Ok(Some(ReadReply::OfferReady))));
        assert!(took >= Duration::from_secs(90) && took < Duration::from_secs(91));
        assert_eq!(reads, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_or_unanswered_notes_question_says_so() {
        let (refused, _, reads) = offer(Some(Duration::from_secs(20)), NO).await;
        assert!(matches!(refused, Err(Refusal::OfferSetupDeclined)));
        assert_eq!(reads, 1);
        let (open, took, reads) = offer(None, YES).await;
        assert!(matches!(open, Err(Refusal::OfferSetupDeclined)));
        assert_eq!(took, Duration::from_millis(CONSENT_PARK_LIMIT_MS));
        assert_eq!(reads, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn an_earlier_refusal_for_notes_asks_for_setup() {
        let question = Question::default();
        let result = finish_offer(&question, &gate(), async { NO() }).await;
        assert!(matches!(result, Err(Refusal::Unavailable("setup_needed"))));
    }
}
