use super::{DeliveryId, FlushAck};
use std::collections::BTreeMap;
use std::sync::Mutex;
use subc_protocol::Frame;
use tokio::sync::mpsc;

pub(super) struct TerminalDelivery {
    pub(super) id: DeliveryId,
    pub(super) ack: Option<FlushAck>,
}

#[derive(Default)]
pub(super) struct Attachments(Mutex<State>);

#[derive(Default)]
struct State {
    active: bool,
    stopped: bool,
    sender: Option<mpsc::WeakSender<Frame>>,
    queued: BTreeMap<usize, TerminalDelivery>,
}

impl Attachments {
    pub(super) fn start(&self, sender: Option<mpsc::WeakSender<Frame>>) {
        let mut state = self.0.lock().unwrap();
        state.active = true;
        state.sender = sender;
    }

    /// The reserved permit ties an attachment to the exact owned frame in the
    /// FIFO. A body with allocated capacity owns a distinct allocation even
    /// when empty; moving the frame does not move that allocation. Insert and
    /// transfer ownership without awaiting. The sole writer removes the entry
    /// before writing or dropping the frame, so neither identical bytes nor a
    /// later allocation at the same address can take its attachment. On writer
    /// exit the queue stops accepting attachments and discards all remaining ones.
    pub(super) async fn send(
        &self,
        writer: &mpsc::Sender<Frame>,
        mut frame: Frame,
        delivery: TerminalDelivery,
    ) -> Result<(), crate::ModuleError> {
        let closed = || crate::ModuleError::Message("egress writer closed".into());
        let permit = writer.reserve().await.map_err(|_| closed())?;
        if frame.body.capacity() == 0 {
            frame.body.reserve(1);
        }
        self.enqueue(writer, permit, frame, delivery)
    }

    pub(super) fn enqueue(
        &self,
        writer: &mpsc::Sender<Frame>,
        permit: mpsc::Permit<'_, Frame>,
        frame: Frame,
        delivery: TerminalDelivery,
    ) -> Result<(), crate::ModuleError> {
        let closed = || crate::ModuleError::Message("egress writer closed".into());
        debug_assert_ne!(frame.body.capacity(), 0);
        let mut state = self.0.lock().unwrap();
        if state.stopped {
            return Err(closed());
        }
        if !state.active
            || state.sender.as_ref().is_some_and(|sender| {
                sender
                    .upgrade()
                    .is_none_or(|connection| !connection.same_channel(writer))
            })
        {
            // Private replies do not pass through the connection writer and
            // have no flush receipt. Never attach to a queue we do not drain.
            drop(delivery);
            super::enqueue_terminal(permit, frame);
            return Ok(());
        }
        let previous = state.queued.insert(frame.body.as_ptr() as usize, delivery);
        debug_assert!(previous.is_none());
        super::enqueue_terminal(permit, frame);
        Ok(())
    }

    pub(super) fn take(&self, frame: &Frame) -> Option<TerminalDelivery> {
        self.0
            .lock()
            .unwrap()
            .queued
            .remove(&(frame.body.as_ptr() as usize))
    }

    pub(super) fn stop(&self) {
        let mut state = self.0.lock().unwrap();
        state.stopped = true;
        state.queued.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use subc_protocol::{Flags, FrameType, Priority};

    fn terminal(body: Vec<u8>) -> Frame {
        Frame::build(
            FrameType::Response,
            Flags::new(false, Priority::Interactive, false),
            1,
            1,
            1,
            body,
        )
        .unwrap()
    }

    fn delivery(id: u64) -> TerminalDelivery {
        TerminalDelivery {
            id: DeliveryId {
                request: (1, 1, 1),
                generation: id,
            },
            ack: None,
        }
    }

    #[tokio::test]
    async fn only_exact_queued_frames_take_their_delivery_attachments() {
        let (tx, mut rx) = mpsc::channel(4);
        let attachments = Attachments::default();
        attachments.start(Some(tx.downgrade()));
        attachments
            .send(&tx, terminal(Vec::new()), delivery(1))
            .await
            .unwrap();
        tx.send(terminal(Vec::new())).await.unwrap();
        attachments
            .send(&tx, terminal(Vec::new()), delivery(2))
            .await
            .unwrap();

        let mut first = rx.recv().await.unwrap();
        assert!(first.body.is_empty());
        assert!(first.body.capacity() > 0);
        assert_eq!(attachments.take(&first).unwrap().id.generation, 1);
        let reused = std::mem::take(&mut first.body);
        drop(first);

        let untracked = rx.recv().await.unwrap();
        assert!(attachments.take(&untracked).is_none());
        assert!(
            attachments.take(&terminal(reused)).is_none(),
            "a later frame reused the exact allocation"
        );
        let second = rx.recv().await.unwrap();
        assert_eq!(attachments.take(&second).unwrap().id.generation, 2);
        assert!(attachments.0.lock().unwrap().queued.is_empty());
    }

    #[tokio::test]
    async fn a_closed_queue_and_a_stopped_writer_leave_no_receipt_attached() {
        use super::super::flush_receipt;

        let (tx, mut rx) = mpsc::channel(2);
        let attachments = Attachments::default();
        attachments.start(Some(tx.downgrade()));
        let (queued_ack, queued_receipt) = flush_receipt();
        let deadline = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;

        let mut queued = delivery(1);
        queued.ack = Some(queued_ack);
        attachments
            .send(&tx, terminal(Vec::new()), queued)
            .await
            .unwrap();
        rx.close();
        let (rejected_ack, rejected_receipt) = flush_receipt();
        let mut rejected = delivery(2);
        rejected.ack = Some(rejected_ack);
        assert!(attachments
            .send(&tx, terminal(Vec::new()), rejected)
            .await
            .is_err());
        assert!(!rejected_receipt.flushed_before_cleanup(deadline).await);

        attachments.stop();
        assert!(attachments.0.lock().unwrap().queued.is_empty());
        assert!(!queued_receipt.flushed_before_cleanup(deadline).await);
        assert!(attachments.take(&rx.recv().await.unwrap()).is_none());
    }
}
