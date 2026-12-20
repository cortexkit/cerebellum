//! Final enqueue of retained Your Chrome data. The route's private proxy
//! never carries the protected body: the winning terminal owns it until egress.

use super::{ConnectionDeadlines, DeliveryId, FlushAck, TerminalDelivery};
use crate::grant_enforcement::reply_release::PageProof;
use crate::{ModuleError, Planes, TerminalArbiter};
use subc_protocol::{Frame, FrameType};
use tokio::{sync::mpsc, time::Instant};

pub(crate) struct StoredReply {
    pub(crate) frame: Frame,
    pub(crate) check: Disclosure,
}

pub(crate) enum Disclosure {
    Single {
        proof: PageProof,
        fallback: Option<Frame>,
    },
    Late(LatePage),
}

impl StoredReply {
    pub(crate) fn single(frame: Frame, proof: PageProof, fallback: Frame) -> Self {
        Self {
            frame,
            check: Disclosure::Single {
                proof,
                fallback: Some(fallback),
            },
        }
    }

    pub(crate) async fn send(
        self,
        writer: &mpsc::Sender<Frame>,
        planes: &Planes,
    ) -> Result<(), ModuleError> {
        if let Some(terminal) = TerminalArbiter::current().filter(|t| t.is_stored_proxy(writer)) {
            return terminal.relay_stored(writer, self).await;
        }
        // Direct plane callers have no route proxy: this is their final queue.
        planes
            .egress_deadlines
            .send_stored(writer, self, planes, None)
            .await
    }
}

impl Disclosure {
    pub(crate) fn finish_arbitrated(&mut self, planes: &Planes, request: &Frame) {
        if let Self::Single { fallback, .. } = self {
            *fallback = fallback.take().map(|frame| {
                crate::tool_result::finish_arbitrated_response(planes, request, frame)
            });
        }
    }
}

pub(crate) struct LatePage {
    prefix: Vec<u8>,
    suffix: &'static [u8],
    entries: Vec<LateEntry>,
}

struct LateEntry {
    durable: Vec<u8>,
    overlay: Option<(PageProof, Vec<u8>)>,
    include_overlay: bool,
}

impl LatePage {
    pub(crate) fn new(cursor: impl serde::Serialize, more: bool) -> Result<Self, ModuleError> {
        let mut prefix = b"{\"cursor\":".to_vec();
        serde_json::to_writer(&mut prefix, &cursor).map_err(ModuleError::Json)?;
        prefix.extend_from_slice(b",\"entries\":[");
        let suffix: &[u8] = if more {
            b"],\"more\":true}"
        } else {
            b"],\"more\":false}"
        };
        Ok(Self {
            prefix,
            suffix,
            entries: Vec::new(),
        })
    }

    pub(crate) fn push(&mut self, durable: Vec<u8>, overlay: Option<(PageProof, Vec<u8>)>) {
        self.entries.push(LateEntry {
            durable,
            include_overlay: overlay.is_some(),
            overlay,
        });
    }

    fn assemble(&self, mut frame: Frame) -> Result<Frame, ModuleError> {
        frame.body.clear();
        frame.body.extend_from_slice(&self.prefix);
        for (index, entry) in self.entries.iter().enumerate() {
            if index != 0 {
                frame.body.push(b',');
            }
            let body = if entry.include_overlay {
                &entry.overlay.as_ref().unwrap().1
            } else {
                &entry.durable
            };
            frame.body.extend_from_slice(body);
        }
        frame.body.extend_from_slice(self.suffix);
        let header = frame.header;
        Frame::build_with_version(
            header.ver,
            FrameType::Response,
            header.flags,
            header.channel,
            header.epoch,
            header.corr,
            frame.body,
        )
        .map_err(|error| ModuleError::Message(error.to_string()))
    }

    pub(crate) fn prepare(self, template: Frame) -> Result<StoredReply, ModuleError> {
        let frame = self.assemble(template)?;
        Ok(StoredReply {
            frame,
            check: Disclosure::Late(self),
        })
    }

    fn remove_ended(&mut self, live: &dyn Fn(&PageProof) -> bool) -> bool {
        let mut removed = false;
        for entry in &mut self.entries {
            if entry.include_overlay && !live(&entry.overlay.as_ref().unwrap().0) {
                entry.include_overlay = false;
                removed = true;
            }
        }
        removed
    }
}

impl ConnectionDeadlines {
    pub(crate) async fn send_stored(
        &self,
        writer: &mpsc::Sender<Frame>,
        mut reply: StoredReply,
        planes: &Planes,
        terminal: Option<(Option<DeliveryId>, Option<FlushAck>, Instant)>,
    ) -> Result<(), ModuleError> {
        #[cfg(test)]
        self.stored_test_barrier(false).await;
        let mut permit = Some(writer.reserve().await.map_err(|_| closed())?);
        let (id, ack, end) =
            terminal.map_or((None, None, None), |(id, ack, end)| (id, ack, Some(end)));
        let mut delivery = id.map(|id| TerminalDelivery { id, ack });
        let mut frame = Some(reply.frame);
        let store = planes.management.agent_grants();
        loop {
            let mut enqueue = |frame: Frame| {
                let permit = permit.take().unwrap();
                if let Some(delivery) = delivery.take() {
                    debug_assert!(super::terminal_frame(&frame, delivery.id.request));
                    self.attachments.enqueue(writer, permit, frame, delivery)
                } else {
                    permit.send(frame);
                    Ok(())
                }
            };
            let sent = {
                let pending = id.map(|_| self.pending.lock().unwrap());
                if id
                    .zip(pending.as_ref())
                    .is_some_and(|(id, pending)| !pending.contains_key(&id))
                {
                    return Err(closed());
                }
                PageProof::with_live_check(store, |live| {
                    if end.is_some_and(|end| Instant::now() >= end) || writer.is_closed() {
                        return Some(Err(closed()));
                    }
                    match &mut reply.check {
                        Disclosure::Single { proof, fallback } if !live(proof) => {
                            Some(enqueue(fallback.take().unwrap()))
                        }
                        Disclosure::Late(page) => {
                            if page.remove_ended(live) {
                                None
                            } else {
                                Some(enqueue(frame.take().unwrap()))
                            }
                        }
                        _ => Some(enqueue(frame.take().unwrap())),
                    }
                })
            };
            if let Some(result) = sent {
                return result;
            }
            let Disclosure::Late(page) = &reply.check else {
                unreachable!()
            };
            // Each retry permanently removes at least one overlay. Reuse the
            // frame allocation and rebuild outside both grant locks.
            #[cfg(test)]
            self.stored_test_barrier(true).await;
            frame = Some(page.assemble(frame.take().unwrap())?);
        }
    }
}

fn closed() -> ModuleError {
    ModuleError::Message("egress writer closed".into())
}
