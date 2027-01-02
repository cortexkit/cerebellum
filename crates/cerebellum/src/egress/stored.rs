//! Final enqueue of retained browser data, screenshot bytes and what an ability
//! read. The private proxy carries a placeholder, not the protected bytes, while
//! the route chooses which reply to deliver.

use super::{ConnectionDeadlines, DeliveryId, FlushAck, TerminalDelivery};
#[cfg(any(test, module_fixtures, mail_source_reviewed))]
use crate::ability_use::release::DeliveryCheck;
use crate::ability_use::release::StoredDelivery;
#[cfg(not(any(test, module_fixtures, mail_source_reviewed)))]
use crate::ability_use::release::UnassignedCheck as DeliveryCheck;
use crate::ability_use::DeliveryGrant;
use crate::grant_enforcement::reply_release::PageProof;
use crate::{ModuleError, Planes, TerminalArbiter};
use std::sync::Arc;
use subc_protocol::{Frame, FrameType};
use tokio::{sync::mpsc, time::Instant};

#[cfg(any(test, module_fixtures, mail_source_reviewed))]
mod assigned;
mod mail;

pub(crate) struct StoredReply {
    pub(crate) frame: Frame,
    pub(crate) check: Disclosure,
}

impl TryFrom<StoredDelivery> for StoredReply {
    type Error = ModuleError;

    fn try_from(delivery: StoredDelivery) -> Result<Self, Self::Error> {
        #[cfg(any(test, module_fixtures, mail_source_reviewed))]
        let (frame, check) = delivery.into_parts();
        #[cfg(not(any(test, module_fixtures, mail_source_reviewed)))]
        let (frame, check) = delivery.into_unassigned_parts().map_err(|_| closed())?;
        let check = match check {
            DeliveryCheck::Ability { grant, fallback } => Disclosure::Ability {
                grant,
                fallback: Some(fallback),
            },
            DeliveryCheck::Mail(mail) => Disclosure::Mail(mail),
            #[cfg(any(test, module_fixtures, mail_source_reviewed))]
            DeliveryCheck::AssignedMail(mail) => Disclosure::AssignedMail(mail),
        };
        Ok(Self { frame, check })
    }
}

/// A proxy gets an opaque marker instead of the frame it must not disclose.
/// The marker's allocation identifies the protected frame without using its
/// contents or trusting a frame sent by the tool.
pub(crate) struct StoredRelay {
    marker: usize,
    pub(crate) reply: StoredReply,
}

impl StoredRelay {
    pub(crate) fn new(reply: StoredReply) -> (Self, Frame) {
        let header = &reply.frame.header;
        let marker = Frame::build_with_version(
            header.ver,
            header.ty,
            header.flags,
            header.channel,
            header.epoch,
            header.corr,
            b"{}".to_vec(),
        )
        .expect("stored reply marker fits");
        (
            Self {
                marker: marker.body.as_ptr() as usize,
                reply,
            },
            marker,
        )
    }

    pub(crate) fn matches(&self, frame: &Frame) -> bool {
        self.marker == frame.body.as_ptr() as usize
    }
}

/// Keyed calls without a route arbiter still pass through the existing call
/// record proxy before reaching the connection.
pub(crate) struct RecordingProxy {
    writer: mpsc::WeakSender<Frame>,
    stored: std::sync::Mutex<Option<StoredRelay>>,
}

tokio::task_local! {
    pub(crate) static RECORDING_PROXY: Arc<RecordingProxy>;
}

impl RecordingProxy {
    pub(crate) fn new(writer: &mpsc::Sender<Frame>) -> Self {
        Self {
            writer: writer.downgrade(),
            stored: Default::default(),
        }
    }

    fn matches(&self, writer: &mpsc::Sender<Frame>) -> bool {
        self.writer
            .upgrade()
            .is_some_and(|proxy| proxy.same_channel(writer))
    }

    async fn relay(
        &self,
        writer: &mpsc::Sender<Frame>,
        reply: StoredReply,
    ) -> Result<(), ModuleError> {
        let place = writer.reserve().await.map_err(|_| closed())?;
        let (relay, marker) = StoredRelay::new(reply);
        assert!(self.stored.lock().unwrap().replace(relay).is_none());
        place.send(marker);
        Ok(())
    }

    pub(crate) fn take(&self, marker: &Frame) -> Option<StoredReply> {
        let mut stored = self.stored.lock().unwrap();
        stored
            .as_ref()
            .is_some_and(|relay| relay.matches(marker))
            .then(|| stored.take().unwrap().reply)
    }
}

pub(crate) enum Disclosure {
    Single {
        proof: PageProof,
        fallback: Option<Frame>,
    },
    Image {
        website: Option<Arc<PageProof>>,
        agent_id: Option<String>,
        fallback: Option<Frame>,
    },
    Late(LatePage),
    Ability {
        grant: DeliveryGrant,
        fallback: Option<Frame>,
    },
    Mail(Box<crate::ability_use::release::mail::Delivery>),
    #[cfg(any(test, module_fixtures, mail_source_reviewed))]
    AssignedMail(Box<crate::mail_address::source::tool::Delivery>),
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

    pub(crate) fn image(
        frame: Frame,
        website: Option<Arc<PageProof>>,
        agent_id: Option<String>,
        fallback: Frame,
    ) -> Self {
        Self {
            frame,
            check: Disclosure::Image {
                website,
                agent_id,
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
        if matches!(self.check, Disclosure::Mail(_)) {
            if let Some(proxy) = RECORDING_PROXY
                .try_with(Arc::clone)
                .ok()
                .filter(|p| p.matches(writer))
            {
                return proxy.relay(writer, self).await;
            }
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
        if let Self::Mail(delivery) = self {
            delivery.use_negotiated_content_format(
                crate::tool_result::route_negotiates_tool_result(planes, request),
            );
        }
        if let Self::Single { fallback, .. }
        | Self::Image { fallback, .. }
        | Self::Ability { fallback, .. } = self
        {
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
        #[cfg(any(test, module_fixtures))]
        self.stored_test_barrier(false).await;
        if let Disclosure::Mail(mail) = reply.check {
            return Box::pin(self.send_mail(writer, reply.frame, *mail, planes, terminal)).await;
        }
        #[cfg(any(test, module_fixtures, mail_source_reviewed))]
        if let Disclosure::AssignedMail(mail) = reply.check {
            return Box::pin(self.send_assigned_mail(writer, reply.frame, *mail, planes, terminal))
                .await;
        }
        let mut permit = Some(writer.reserve().await.map_err(|_| closed())?);
        let (id, ack, end) =
            terminal.map_or((None, None, None), |(id, ack, end)| (id, ack, Some(end)));
        let mut delivery = id.map(|id| TerminalDelivery { id, ack });
        let mut frame = Some(reply.frame);
        let store = planes.management.agent_grants();
        let ability = match &reply.check {
            Disclosure::Ability { grant, .. } => Some(grant.clone()),
            _ => None,
        };
        loop {
            let mut enqueue = |frame: Frame| {
                let permit = permit.take().unwrap();
                if let Some(delivery) = delivery.take() {
                    debug_assert!(super::terminal_frame(&frame, delivery.id.request));
                    self.attachments.enqueue(writer, permit, frame, delivery)
                } else {
                    super::enqueue_terminal(permit, frame);
                    Ok(())
                }
            };
            let mut attempt = |ability_live: bool| {
                let pending = id.map(|_| self.pending.lock().unwrap());
                if id
                    .zip(pending.as_ref())
                    .is_some_and(|(id, pending)| !pending.contains_key(&id))
                {
                    return Some(Err(closed()));
                }
                let needs_website_check = !matches!(
                    &reply.check,
                    Disclosure::Image { website: None, .. } | Disclosure::Ability { .. }
                );
                let mut check = |live: &dyn Fn(&PageProof) -> bool| {
                    if end.is_some_and(|end| Instant::now() >= end) || writer.is_closed() {
                        return Some(Err(closed()));
                    }
                    match &mut reply.check {
                        Disclosure::Single { proof, fallback } if !live(proof) => {
                            Some(enqueue(fallback.take().unwrap()))
                        }
                        Disclosure::Image {
                            website,
                            agent_id,
                            fallback,
                        } => {
                            // Read the import view only once a queue slot is ready.
                            // A move may have parked the agent's labels while the reply waited.
                            let allowed = website.as_deref().is_none_or(live)
                                && agent_id.as_deref().is_none_or(|agent| {
                                    planes.agent_data.image_disclosure_allowed(agent)
                                });
                            let send = if allowed { &mut frame } else { fallback };
                            Some(enqueue(send.take().unwrap()))
                        }
                        Disclosure::Late(page) => {
                            if page.remove_ended(live) {
                                None
                            } else {
                                Some(enqueue(frame.take().unwrap()))
                            }
                        }
                        Disclosure::Ability { fallback, .. } => {
                            let send = if ability_live { &mut frame } else { fallback };
                            Some(enqueue(send.take().unwrap()))
                        }
                        Disclosure::Single { .. } => Some(enqueue(frame.take().unwrap())),
                        Disclosure::Mail(_) => unreachable!("Mail has a separate queue cutoff"),
                        #[cfg(any(test, module_fixtures, mail_source_reviewed))]
                        Disclosure::AssignedMail(_) => {
                            unreachable!("assigned Mail has its own queue check")
                        }
                    }
                };
                if needs_website_check {
                    PageProof::with_live_check(store, check)
                } else {
                    check(&|_| false)
                }
            };
            // Taking the grant store's lock can wait for a withdrawal to reach
            // the disk. Take it before the delivery lock, so other replies
            // don't wait for that write.
            let mut ended = false;
            let sent = match &ability {
                Some(grant) => grant.with_live_check(|live| {
                    ended = !live;
                    attempt(live)
                }),
                None => attempt(true),
            };
            if let Some(grant) = ability.as_ref().filter(|_| ended) {
                // The reply was withheld, so its call record must not keep it either.
                if let Some((principal, key)) = grant.record() {
                    // Taking the record lock can wait for a disk write.
                    crate::call_record_supervisor::settle_in_order(planes, move |calls| {
                        calls.withhold_ability_reply(principal, key);
                    });
                }
            }
            if let Some(result) = sent {
                return result;
            }
            let Disclosure::Late(page) = &reply.check else {
                unreachable!()
            };
            // Each retry permanently removes at least one overlay. Reuse the
            // frame allocation and rebuild outside both grant locks.
            #[cfg(any(test, module_fixtures))]
            self.stored_test_barrier(true).await;
            frame = Some(page.assemble(frame.take().unwrap())?);
        }
    }
}

fn closed() -> ModuleError {
    ModuleError::Message("egress writer closed".into())
}
