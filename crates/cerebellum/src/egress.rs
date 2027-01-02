//! Request delivery deadlines and bounded write-and-flush batches.

use std::future::Future;
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use sha2::{Digest, Sha256};
use subc_protocol::{Frame, FrameType};
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::ability_catalog::marker_watch::Triggers;
use crate::budgets::EGRESS_SEND_MS;
use crate::{write_frame, ModuleError, EGRESS_BUFFER};

mod attachment;
mod stored;
use attachment::{Attachments, TerminalDelivery};
pub(crate) use cerebellum_core::flush_receipt::{flush_receipt, FlushAck};
pub(crate) use stored::{
    Disclosure, LatePage, RecordingProxy, StoredRelay, StoredReply, RECORDING_PROXY,
};

pub(crate) use cerebellum_core::call::RequestId;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DeliveryId {
    pub(crate) request: RequestId,
    generation: u64,
}

pub(crate) fn request_id(frame: &Frame) -> RequestId {
    (frame.header.channel, frame.header.epoch, frame.header.corr)
}

#[cfg(target_os = "macos")]
tokio::task_local! {
    pub(crate) static BACKGROUND_REPLY_ENQUEUED: Arc<std::sync::atomic::AtomicBool>;
}

fn enqueue_terminal(permit: mpsc::Permit<'_, Frame>, frame: Frame) {
    // Close can arrive as soon as the writer takes this frame. Mark it here,
    // not when the arbiter chooses it or after an async send returns.
    #[cfg(target_os = "macos")]
    let _ = BACKGROUND_REPLY_ENQUEUED.try_with(|answered| answered.store(true, Ordering::Release));
    permit.send(frame);
}

static WRONG_LENGTHS: AtomicU64 = AtomicU64::new(0);

/// Give a frame another body, and its header that body's length.
pub(crate) fn replace_body(frame: &mut Frame, body: Vec<u8>) {
    frame.header.len = body.len().try_into().expect("wire body fits in u32");
    frame.body = body;
}

/// The transport refuses a frame whose header names another length than its
/// body has, and a refused write ends the connection, and with it the module,
/// for every caller. So the header follows the body here, and the count in
/// health says that some code changed a body without [`replace_body`].
fn with_its_length(mut frame: Frame) -> Frame {
    if usize::try_from(frame.header.len) != Ok(frame.body.len()) {
        WRONG_LENGTHS.fetch_add(1, Ordering::Relaxed);
        let body = std::mem::take(&mut frame.body);
        replace_body(&mut frame, body);
    }
    frame
}

pub(crate) fn add_health_metrics(metrics: &mut serde_json::Map<String, serde_json::Value>) {
    metrics.insert(
        "replyLengthsCorrected".into(),
        WRONG_LENGTHS.load(Ordering::Relaxed).into(),
    );
}

#[derive(Default)]
pub(crate) struct ConnectionDeadlines {
    pub(crate) pending: std::sync::Mutex<std::collections::BTreeMap<DeliveryId, PendingDelivery>>,
    pub(crate) changed: tokio::sync::Notify,
    next: AtomicU64,
    display: OnceLock<Arc<crate::tool_display::Records>>,
    attachments: Attachments,
    #[cfg(any(test, module_fixtures))]
    pub(crate) stored_test_barrier: std::sync::Mutex<Option<StoredTestBarrier>>,
    #[cfg(test)]
    pub(crate) mail_before_queue: std::sync::Mutex<Option<MailBeforeQueue>>,
}

#[cfg(any(test, module_fixtures))]
pub type StoredTestBarrier = Arc<
    dyn Fn(bool) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync,
>;

#[cfg(test)]
pub(crate) type MailBeforeQueue = Box<
    dyn FnOnce(
            crate::ability_grants::mail_limit::RecordedMail,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>
        + Send,
>;

pub(crate) struct PendingDelivery {
    end: tokio::time::Instant,
    display_read: Option<DisplayReadReply>,
    ready_prefetch: Option<([u8; 32], Arc<Triggers>)>,
}

struct DisplayReadReply {
    id: String,
    body_digest: [u8; 32],
}

impl ConnectionDeadlines {
    /// Start the writer for HELLO before the planes exist. Install their
    /// display records before dispatch can arm its first tool reply.
    pub(crate) fn install_display(&self, display: Arc<crate::tool_display::Records>) {
        assert!(
            self.display.set(display).is_ok(),
            "display records already installed"
        );
    }

    pub(crate) fn arm(&self, request: RequestId, end: tokio::time::Instant) -> DeliveryId {
        let id = DeliveryId {
            request,
            generation: self.next.fetch_add(1, Ordering::Relaxed),
        };
        self.pending.lock().unwrap().insert(
            id,
            PendingDelivery {
                end,
                display_read: None,
                ready_prefetch: None,
            },
        );
        self.changed.notify_waiters();
        id
    }

    /// Keep the confirmation with the delivery deadline, so losing a route
    /// also discards unflushed confirmations. Match the body as arbitration
    /// can replace a reply with a refusal on the same correlation.
    pub(crate) fn track_display_read(&self, reply: &Frame, id: String) {
        let Some(delivery) =
            crate::TerminalArbiter::current().and_then(|terminal| terminal.delivery())
        else {
            return;
        };
        let body_digest = Sha256::digest(&reply.body).into();
        if let Some(pending) = self.pending.lock().unwrap().get_mut(&delivery) {
            pending.display_read = Some(DisplayReadReply { id, body_digest });
        }
    }

    fn prepare_display_read(&self, frame: &Frame, delivery: DeliveryId) -> Option<String> {
        if frame.header.ty != FrameType::Response {
            return None;
        }
        let pending = self.pending.lock().unwrap();
        let read = pending.get(&delivery)?.display_read.as_ref()?;
        let digest: [u8; 32] = Sha256::digest(&frame.body).into();
        (digest == read.body_digest).then(|| read.id.clone())
    }

    // The request worker only queues a response. Arbitration or a write error
    // can still prevent it from being sent, so wake reconciliation after flush.
    pub(crate) fn track_ready_prefetch(&self, reply: &Frame, triggers: Arc<Triggers>) {
        let Some(delivery) =
            crate::TerminalArbiter::current().and_then(|terminal| terminal.delivery())
        else {
            return;
        };
        if let Some(pending) = self.pending.lock().unwrap().get_mut(&delivery) {
            pending.ready_prefetch = Some((Sha256::digest(&reply.body).into(), triggers));
        }
    }

    fn prepare_ready_prefetch(&self, frame: &Frame, delivery: DeliveryId) -> Option<Arc<Triggers>> {
        if frame.header.ty != FrameType::Response {
            return None;
        }
        let pending = self.pending.lock().unwrap();
        let (expected, triggers) = pending.get(&delivery)?.ready_prefetch.as_ref()?;
        let digest: [u8; 32] = Sha256::digest(&frame.body).into();
        (digest == *expected).then(|| triggers.clone())
    }

    /// Only the finalized terminal frame can acknowledge this receipt.
    pub(crate) async fn send_terminal(
        &self,
        writer: &mpsc::Sender<Frame>,
        frame: Frame,
        id: Option<DeliveryId>,
        ack: Option<FlushAck>,
    ) -> Result<(), ModuleError> {
        #[cfg(any(test, module_fixtures))]
        self.stored_test_barrier(false).await;
        let Some(id) = id else {
            drop(ack);
            let permit = writer
                .reserve()
                .await
                .map_err(|_| ModuleError::Message("egress channel closed".into()))?;
            enqueue_terminal(permit, frame);
            return Ok(());
        };
        debug_assert!(terminal_frame(&frame, id.request));
        self.attachments
            .send(writer, frame, TerminalDelivery { id, ack })
            .await
    }

    #[cfg(any(test, module_fixtures))]
    async fn stored_test_barrier(&self, rebuilding: bool) {
        let hook = self.stored_test_barrier.lock().unwrap().clone();
        if let Some(hook) = hook {
            hook(rebuilding).await;
        }
    }

    pub(crate) fn delivered(&self, requests: &[DeliveryId]) {
        if requests.is_empty() {
            return;
        }
        let mut pending = self.pending.lock().unwrap();
        for request in requests {
            pending.remove(request);
        }
        self.changed.notify_waiters();
    }

    /// Resolve once no terminal reply is owed on this connection.
    pub(crate) async fn settled(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.pending.lock().unwrap().is_empty() {
                return;
            }
            changed.await;
        }
    }

    pub(crate) async fn expired(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let end = self
                .pending
                .lock()
                .unwrap()
                .values()
                .map(|delivery| delivery.end)
                .min();
            match end {
                Some(end) => tokio::select! {
                    biased;
                    _ = tokio::time::sleep_until(end) => {
                        // A flush ready at the same clock tick must get one
                        // poll before its delivery acknowledgement is checked.
                        tokio::task::yield_now().await;
                        if self.pending.lock().unwrap().values().any(|delivery| delivery.end <= tokio::time::Instant::now()) {
                            return;
                        }
                    },
                    _ = changed => {},
                },
                None => changed.await,
            }
        }
    }
}

struct WriterLifetime(Arc<ConnectionDeadlines>);

impl Drop for WriterLifetime {
    fn drop(&mut self) {
        self.0.attachments.stop();
    }
}

struct WriterQueue {
    // Stop attachments before the receiver can discard its queued frames.
    lifetime: WriterLifetime,
    rx: mpsc::Receiver<Frame>,
}

#[cfg(any(test, module_fixtures))]
pub(crate) fn drain_writer<W>(
    write_half: W,
    rx: mpsc::Receiver<Frame>,
    deadlines: Arc<ConnectionDeadlines>,
) -> impl std::future::Future<Output = Result<(), ModuleError>>
where
    W: AsyncWrite + Unpin,
{
    drain_writer_until(write_half, rx, deadlines, std::future::pending(), None)
}

/// [`drain_writer`] for a connection whose shutdown owns its egress. Once
/// `closing` resolves the queue stops admitting frames, even while a detached
/// worker still holds a sender. Draining the queue and completing any pending
/// write or flush share the final [`EGRESS_SEND_MS`] budget.
fn drain_writer_until<W>(
    write_half: W,
    rx: mpsc::Receiver<Frame>,
    deadlines: Arc<ConnectionDeadlines>,
    closing: impl std::future::Future<Output = ()>,
    sender: Option<mpsc::WeakSender<Frame>>,
) -> impl std::future::Future<Output = Result<(), ModuleError>>
where
    W: AsyncWrite + Unpin,
{
    // Drop outstanding receipts even if the writer is aborted before its
    // first poll or before it reaches the reply in the queue.
    deadlines.attachments.start(sender);
    let queue = WriterQueue {
        lifetime: WriterLifetime(deadlines),
        rx,
    };
    async move { drain_writer_inner(write_half, queue, closing).await }
}

async fn drain_writer_inner<W>(
    write_half: W,
    mut queue: WriterQueue,
    closing: impl std::future::Future<Output = ()>,
) -> Result<(), ModuleError>
where
    W: AsyncWrite + Unpin,
{
    let mut writer = BufWriter::new(write_half);
    let closing = pin!(closing);
    let mut drain = WriterDrain::new(&mut queue.rx, closing);
    while let Some(frame) = drain.recv().await? {
        let deadlines = &queue.lifetime.0;
        let delivery = deadlines.attachments.take(&frame);
        write_batch_until(&mut writer, frame, delivery, &mut drain, deadlines).await?;
    }
    drain.io(writer.flush()).await
}

struct WriterDrain<'a, F> {
    rx: &'a mut mpsc::Receiver<Frame>,
    closing: Pin<&'a mut F>,
    end: Option<Instant>,
}

impl<'a, F: Future<Output = ()>> WriterDrain<'a, F> {
    fn new(rx: &'a mut mpsc::Receiver<Frame>, closing: Pin<&'a mut F>) -> Self {
        Self {
            rx,
            closing,
            end: None,
        }
    }

    fn close(&mut self) {
        self.end = Some(Instant::now() + Duration::from_millis(EGRESS_SEND_MS));
        self.rx.close();
    }

    async fn recv(&mut self) -> Result<Option<Frame>, ModuleError> {
        if self.end.is_none() {
            tokio::select! {
                biased;
                () = self.closing.as_mut() => self.close(),
                frame = self.rx.recv() => return Ok(frame),
            }
        }
        // An outstanding permit can keep recv pending even after close.
        let frame = bounded(self.end, self.rx.recv()).await?;
        self.before_next_frame(frame)
    }

    fn try_recv(&mut self) -> Result<Option<Frame>, ModuleError> {
        let frame = self.rx.try_recv().ok();
        self.before_next_frame(frame)
    }

    fn before_next_frame(&self, frame: Option<Frame>) -> Result<Option<Frame>, ModuleError> {
        // EOF can proceed to a ready final flush at the cutoff, but a queue
        // with ready frames must not keep starting writes past the deadline.
        if frame.is_some() && self.end.is_some_and(|end| Instant::now() >= end) {
            return Err(final_flush_deadline());
        }
        Ok(frame)
    }

    async fn io<E: std::fmt::Display>(
        &mut self,
        work: impl Future<Output = Result<(), E>>,
    ) -> Result<(), ModuleError> {
        // Closing must not cancel an in-flight write or flush. Keep polling
        // the same future, now under the same cutoff used for recv.
        let mut work = pin!(work);
        if self.end.is_none() {
            tokio::select! {
                biased;
                () = self.closing.as_mut() => self.close(),
                result = &mut work => return result.map_err(|e| ModuleError::Message(e.to_string())),
            }
        }
        bounded(self.end, work)
            .await?
            .map_err(|e| ModuleError::Message(e.to_string()))
    }
}

async fn bounded<T>(end: Option<Instant>, work: impl Future<Output = T>) -> Result<T, ModuleError> {
    let Some(end) = end else {
        return Ok(work.await);
    };
    tokio::time::timeout_at(end, work)
        .await
        .map_err(|_| final_flush_deadline())
}

fn final_flush_deadline() -> ModuleError {
    ModuleError::Message("final egress flush exceeded its deadline".into())
}

#[cfg(test)]
async fn write_batch<W>(
    writer: &mut BufWriter<W>,
    frame: Frame,
    delivery: Option<TerminalDelivery>,
    rx: &mut mpsc::Receiver<Frame>,
    deadlines: &ConnectionDeadlines,
) -> Result<(), ModuleError>
where
    W: AsyncWrite + Unpin,
{
    let closing = pin!(std::future::pending());
    let mut drain = WriterDrain::new(rx, closing);
    write_batch_until(writer, frame, delivery, &mut drain, deadlines).await
}

async fn write_batch_until<W, F>(
    writer: &mut BufWriter<W>,
    frame: Frame,
    delivery: Option<TerminalDelivery>,
    drain: &mut WriterDrain<'_, F>,
    deadlines: &ConnectionDeadlines,
) -> Result<(), ModuleError>
where
    W: AsyncWrite + Unpin,
    F: Future<Output = ()>,
{
    let mut delivered = Vec::new();
    let mut displays = Vec::new();
    let mut display_reads = Vec::new();
    let mut ready_prefetches = Vec::new();
    let mut reply_flushes = Vec::new();
    let mut prepare = |frame: &Frame, delivery: Option<TerminalDelivery>| {
        if matches!(frame.header.ty, FrameType::Response | FrameType::Error) {
            if let Some(TerminalDelivery { id, ack }) = delivery {
                reply_flushes.extend(ack);
                delivered.push(id);
                ready_prefetches.extend(deadlines.prepare_ready_prefetch(frame, id));
                display_reads.extend(deadlines.prepare_display_read(frame, id));
            }
            if let Some(display) = deadlines.display.get() {
                displays.extend(display.prepare(frame));
            }
        }
    };
    let frame = with_its_length(frame);
    prepare(&frame, delivery);
    drain.io(write_frame(writer, &frame)).await?;
    // Flush after at most one buffer's worth of frames, even if producers
    // continuously replenish the queue. A terminal reply that holds a slot
    // waits behind at most this batch plus one channel buffer.
    for _ in 1..EGRESS_BUFFER {
        let Some(frame) = drain.try_recv()? else {
            break;
        };
        let frame = with_its_length(frame);
        let delivery = deadlines.attachments.take(&frame);
        prepare(&frame, delivery);
        drain.io(write_frame(writer, &frame)).await?;
    }
    drain
        .io(cerebellum_core::flush_receipt::flush(writer, reply_flushes))
        .await?;
    deadlines.delivered(&delivered);
    for triggers in ready_prefetches {
        triggers.prefetch_sent();
    }
    if let Some(records) = deadlines.display.get() {
        for id in display_reads {
            records.confirm_read(id);
        }
        for display in displays {
            records.delivered(display);
        }
    }
    Ok(())
}

pub(crate) fn terminal_frame(frame: &Frame, request: RequestId) -> bool {
    matches!(frame.header.ty, FrameType::Response | FrameType::Error)
        && request_id(frame) == request
}

/// Serve one daemon connection: `run_loop` gets the egress sender, and the
/// connection ends when it returns and the writer has finished.
pub(crate) async fn drive_connection<W, F, Fut>(
    write_half: W,
    deadlines: Arc<ConnectionDeadlines>,
    run_loop: F,
) -> Result<(), ModuleError>
where
    W: AsyncWrite + Unpin + Send + 'static,
    F: FnOnce(mpsc::Sender<Frame>) -> Fut,
    Fut: std::future::Future<Output = Result<(), ModuleError>>,
{
    let (tx, rx) = mpsc::channel::<Frame>(EGRESS_BUFFER);
    // Shutdown owns egress: once the loop has ended and no terminal reply is
    // owed, close it even if a detached route worker still holds a sender.
    let (close, closed) = tokio::sync::oneshot::channel::<()>();
    let owed = Arc::clone(&deadlines);
    let closing = async move {
        let _ = closed.await;
        owed.settled().await
    };
    let mut writer = tokio::spawn(drain_writer_until(
        write_half,
        rx,
        Arc::clone(&deadlines),
        closing,
        Some(tx.downgrade()),
    ));
    let mut loop_task = Box::pin(run_loop(tx.clone()));

    let loop_result = tokio::select! {
        // Preserve the existing diagnostic precedence when both sides become
        // ready together: a concrete loop error is more specific than the
        // writer shutdown it can induce.
        biased;
        loop_result = &mut loop_task => loop_result,
        writer_result = &mut writer => {
            return crate::report_writer_first(crate::normalize_writer_task_result(writer_result));
        }
        _ = deadlines.expired() => {
            writer.abort();
            let _ = writer.await;
            return Err(ModuleError::Message("terminal delivery deadline exceeded".into()));
        }
    };

    drop(loop_task);
    drop(tx);
    let _ = close.send(());
    let writer_result = tokio::select! {
        result = &mut writer => crate::normalize_writer_task_result(result),
        _ = deadlines.expired() => {
            writer.abort();
            let _ = writer.await;
            Err(ModuleError::Message("terminal delivery deadline exceeded".into()))
        }
    };
    crate::reconcile_connection_results(loop_result, writer_result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Poll, Waker};
    use subc_protocol::{Flags, Priority};
    use tokio::io::AsyncReadExt;
    use tokio::sync::oneshot;
    use tokio::time::{advance, timeout};

    const SHUTDOWN_BUDGET: Duration = Duration::from_millis(EGRESS_SEND_MS);

    fn poll_once<F: Future>(future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(Waker::noop()))
    }

    fn assert_final_flush_deadline(result: Result<(), ModuleError>) {
        assert!(
            matches!(&result, Err(ModuleError::Message(message)) if message == "final egress flush exceeded its deadline"),
            "expected the final egress flush deadline, got {result:?}"
        );
    }

    fn frame(ty: FrameType, corr: u64) -> Frame {
        Frame::build(
            ty,
            Flags::new(false, Priority::Interactive, false),
            9,
            1,
            corr,
            Vec::new(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_reply_with_a_wrong_length_ends_neither_itself_nor_the_connection() {
        for wrong_first in [true, false] {
            let mut wrong = frame(FrameType::Response, 1);
            wrong.body = b"{\"outcome\":\"cancelled\"}".to_vec();
            let right = frame(FrameType::Response, 2);
            let (tx, rx) = mpsc::channel(EGRESS_BUFFER);
            let frames = if wrong_first {
                [wrong.clone(), right]
            } else {
                [right, wrong.clone()]
            };
            for outgoing in frames.clone() {
                tx.try_send(outgoing).unwrap();
            }
            drop(tx);
            let mut wire = Vec::new();
            drain_writer_until(&mut wire, rx, Arc::default(), std::future::pending(), None)
                .await
                .unwrap();
            let mut wire = wire.as_slice();
            for sent in frames {
                let received = subc_transport::read_frame(&mut wire)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(received.header.corr, sent.header.corr);
                assert_eq!(received.body, sent.body);
            }
        }
    }

    #[tokio::test]
    async fn identical_wire_terminals_settle_only_their_own_request_generation() {
        let deadlines = ConnectionDeadlines::default();
        let end = tokio::time::Instant::now() + crate::test_support::HANG_GUARD;
        let first = deadlines.arm((9, 1, 1), end);
        let second = deadlines.arm((9, 1, 1), end);
        let (tx, mut rx) = mpsc::channel(4);
        deadlines.attachments.start(Some(tx.downgrade()));
        let (first_ack, first_receipt) = flush_receipt();
        let (second_ack, second_receipt) = flush_receipt();
        let terminal = || frame(FrameType::Response, 1);
        deadlines
            .send_terminal(&tx, terminal(), Some(first), Some(first_ack))
            .await
            .unwrap();

        let (_unused, mut empty) = mpsc::channel(1);
        let mut writer = BufWriter::new(tokio::io::sink());
        let untracked = terminal();
        let attachment = deadlines.attachments.take(&untracked);
        write_batch(&mut writer, untracked, attachment, &mut empty, &deadlines)
            .await
            .unwrap();
        assert_eq!(deadlines.pending.lock().unwrap().len(), 2);

        let queued = rx.recv().await.unwrap();
        let attachment = deadlines.attachments.take(&queued);
        write_batch(&mut writer, queued, attachment, &mut empty, &deadlines)
            .await
            .unwrap();
        assert!(!deadlines.pending.lock().unwrap().contains_key(&first));
        assert!(deadlines.pending.lock().unwrap().contains_key(&second));
        assert!(first_receipt.flushed_before_cleanup(end).await);

        tx.send(terminal()).await.unwrap();
        deadlines
            .send_terminal(&tx, terminal(), Some(second), Some(second_ack))
            .await
            .unwrap();
        let queued = rx.recv().await.unwrap();
        let attachment = deadlines.attachments.take(&queued);
        write_batch(&mut writer, queued, attachment, &mut rx, &deadlines)
            .await
            .unwrap();
        assert!(deadlines.pending.lock().unwrap().is_empty());
        assert!(second_receipt.flushed_before_cleanup(end).await);
    }

    /// A route worker detached past its terminal deadline keeps a sender to
    /// forward progress frames. When the connection loop ends, shutdown must
    /// still close egress and return, flushing what was already queued,
    /// instead of waiting for that worker to let go.
    #[tokio::test]
    async fn shutdown_closes_egress_without_waiting_for_a_detached_sender() {
        let (mut peer, socket) = tokio::io::duplex(1 << 16);
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        let parked = Arc::clone(&gate);
        let deadlines = Arc::new(ConnectionDeadlines::default());
        let connection = drive_connection(socket, deadlines, |tx| async move {
            let detached = tx.clone();
            tokio::spawn(async move {
                let _sender = detached;
                let _ = parked.acquire().await;
            });
            tx.send(frame(FrameType::Push, 1)).await.unwrap();
            Ok(())
        });
        tokio::time::timeout(Duration::from_secs(5), connection)
            .await
            .expect("shutdown waited for a detached worker's sender")
            .unwrap();
        let flushed = subc_transport::read_frame(&mut peer)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(flushed.header.corr, 1);
        gate.add_permits(1);
    }

    /// Closing waits for terminal replies still owed on the connection, so a
    /// worker finishing just after the loop ends still delivers its reply.
    #[tokio::test]
    async fn shutdown_still_delivers_an_owed_terminal_reply() {
        let (mut peer, socket) = tokio::io::duplex(1 << 16);
        let deadlines = Arc::new(ConnectionDeadlines::default());
        let delivery = deadlines.arm(
            (9, 1, 2),
            tokio::time::Instant::now() + crate::test_support::HANG_GUARD,
        );
        let connection = drive_connection(socket, Arc::clone(&deadlines), |tx| async move {
            let worker = tx.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(20)).await;
                deadlines
                    .send_terminal(&worker, frame(FrameType::Response, 2), Some(delivery), None)
                    .await
                    .unwrap();
            });
            Ok(())
        });
        tokio::time::timeout(crate::test_support::HANG_GUARD, connection)
            .await
            .expect("the owed reply was delivered")
            .unwrap();
        let reply = subc_transport::read_frame(&mut peer)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.header.corr, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_bounds_receive_with_a_held_permit() {
        let (tx, rx) = mpsc::channel(EGRESS_BUFFER);
        let permit = tx.try_reserve().unwrap();
        let start = Instant::now();
        let writer = drain_writer_until(tokio::io::sink(), rx, Arc::default(), async {}, None);

        let result = timeout(2 * SHUTDOWN_BUDGET, writer)
            .await
            .expect("a held permit kept the closed writer waiting past its shutdown deadline");
        assert_final_flush_deadline(result);
        assert_eq!(start.elapsed(), SHUTDOWN_BUDGET);
        drop(permit);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_bounds_a_write_blocked_before_close() {
        let (mut peer, socket) = tokio::io::duplex(1);
        let (tx, rx) = mpsc::channel(EGRESS_BUFFER);
        let (close, closing) = oneshot::channel();
        tx.try_send(frame(FrameType::Push, 3)).unwrap();
        let mut writer = pin!(drain_writer_until(
            socket,
            rx,
            Arc::default(),
            async { closing.await.unwrap() },
            None,
        ));

        assert!(poll_once(writer.as_mut()).is_pending());
        // The socket has accepted the first byte, but not the rest of the frame.
        assert!(matches!(
            poll_once(pin!(peer.read_u8())),
            Poll::Ready(Ok(_))
        ));
        advance(2 * SHUTDOWN_BUDGET).await;
        assert!(poll_once(writer.as_mut()).is_pending());
        assert!(!tx.is_closed());

        let start = Instant::now();
        close.send(()).unwrap();
        let result = timeout(2 * SHUTDOWN_BUDGET, writer)
            .await
            .expect("a write already in progress was not bounded by shutdown");
        assert_final_flush_deadline(result);
        assert_eq!(start.elapsed(), SHUTDOWN_BUDGET);
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_drains_a_partial_write_without_restarting_it() {
        let (mut peer, socket) = tokio::io::duplex(1);
        let (tx, rx) = mpsc::channel(EGRESS_BUFFER);
        let (close, closing) = oneshot::channel();
        let outgoing = frame(FrameType::Push, 4);
        let mut expected = Vec::new();
        write_frame(&mut expected, &outgoing).await.unwrap();
        tx.try_send(outgoing).unwrap();
        let mut writer = pin!(drain_writer_until(
            socket,
            rx,
            Arc::default(),
            async { closing.await.unwrap() },
            None,
        ));

        assert!(poll_once(writer.as_mut()).is_pending());
        close.send(()).unwrap();
        assert!(poll_once(writer.as_mut()).is_pending());
        assert!(
            tx.is_closed(),
            "closing must stop admission during the write"
        );

        let mut received = Vec::new();
        let (result, read) = timeout(2 * SHUTDOWN_BUDGET, async {
            tokio::join!(writer, peer.read_to_end(&mut received))
        })
        .await
        .expect("draining with a live peer must succeed");
        result.unwrap();
        read.unwrap();
        assert_eq!(received, expected);
    }

    async fn release_last_sender_at_shutdown_deadline(
        socket: impl AsyncWrite + Unpin,
    ) -> Result<(), ModuleError> {
        let (tx, rx) = mpsc::channel(EGRESS_BUFFER);
        let permit = tx.try_reserve_owned().unwrap();
        let mut writer = pin!(drain_writer_until(
            socket,
            rx,
            Arc::default(),
            async {},
            None
        ));

        let start = Instant::now();
        assert!(poll_once(writer.as_mut()).is_pending());
        advance(SHUTDOWN_BUDGET).await;
        // The writer is not spawned, so its next poll sees both EOF and the
        // elapsed deadline together.
        drop(permit);
        let result = timeout(SHUTDOWN_BUDGET, writer)
            .await
            .expect("the final flush got more time after EOF at the deadline");
        assert_eq!(start.elapsed(), SHUTDOWN_BUDGET);
        result
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_deadline_allows_ready_eof_and_flush() {
        release_last_sender_at_shutdown_deadline(tokio::io::sink())
            .await
            .unwrap();
    }

    struct PendingFlush;

    impl AsyncWrite for PendingFlush {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            bytes: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Pending
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_deadline_bounds_pending_flush_after_ready_eof() {
        assert_final_flush_deadline(release_last_sender_at_shutdown_deadline(PendingFlush).await);
    }
}
