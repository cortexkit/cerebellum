use std::pin::Pin;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;
use tokio::time::Instant;

const PENDING: u8 = 0;
const FLUSHED: u8 = 1;
const CLEANUP: u8 = 2;

pub(crate) struct FlushAck {
    state: Arc<State>,
    wake: oneshot::Sender<()>,
}

pub(crate) struct FlushReceipt {
    state: Arc<State>,
    wake: oneshot::Receiver<()>,
}

#[derive(Default)]
struct State {
    choice: AtomicU8,
    poll: Mutex<()>,
}

pub(crate) fn flush_receipt() -> (FlushAck, FlushReceipt) {
    let (wake, wait) = oneshot::channel();
    let state = Arc::new(State::default());
    (
        FlushAck {
            state: Arc::clone(&state),
            wake,
        },
        FlushReceipt { state, wake: wait },
    )
}

pub(super) async fn flush<W: AsyncWrite + Unpin>(
    writer: &mut W,
    acks: Vec<FlushAck>,
) -> std::io::Result<()> {
    flush_and_mark(writer, &acks).await?;
    for ack in acks {
        let _ = ack.wake.send(());
    }
    Ok(())
}

async fn flush_and_mark<W: AsyncWrite + Unpin>(
    writer: &mut W,
    acks: &[FlushAck],
) -> std::io::Result<()> {
    std::future::poll_fn(|cx| {
        // A ready flush poll and its acknowledgements must not straddle a
        // cleanup claim. Release these per-receipt locks on Pending, not when
        // the flush future completes; no lock is held while the writer waits.
        let _polls: Vec<_> = acks
            .iter()
            .map(|ack| {
                ack.state
                    .poll
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
            })
            .collect();
        let result = Pin::new(&mut *writer).poll_flush(cx);
        if matches!(result, Poll::Ready(Ok(()))) {
            for ack in acks {
                let _ = ack.state.choice.compare_exchange(
                    PENDING,
                    FLUSHED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        }
        result
    })
    .await
}

impl FlushReceipt {
    /// Acknowledge and claim compete on the same state. The channel only wakes
    /// the waiter, so it need not have received the notification when time runs out.
    pub(crate) async fn flushed_before_cleanup(self, cleanup_at: Instant) -> bool {
        let _ = tokio::time::timeout_at(cleanup_at, self.wake).await;
        let _poll = self
            .state
            .poll
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.state
            .choice
            .compare_exchange(PENDING, CLEANUP, Ordering::AcqRel, Ordering::Acquire)
            == Err(FLUSHED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_ready_flush_beats_cleanup_even_before_the_writer_notifies() {
        let (ack, receipt) = flush_receipt();
        let acks = [ack];
        flush_and_mark(&mut tokio::io::sink(), &acks).await.unwrap();

        // The channel is deliberately still pending at the cutoff.
        assert!(receipt.flushed_before_cleanup(Instant::now()).await);
    }

    #[tokio::test(start_paused = true)]
    async fn cleanup_claimed_before_flush_cannot_be_undone_by_the_writer() {
        let (ack, receipt) = flush_receipt();
        let state = Arc::clone(&ack.state);
        assert!(!receipt.flushed_before_cleanup(Instant::now()).await);
        flush(&mut tokio::io::sink(), vec![ack]).await.unwrap();
        assert_eq!(state.choice.load(Ordering::Acquire), CLEANUP);
    }
}
