use super::{request_id, TerminalArbiter};
use crate::egress::StoredReply;
use crate::ModuleError;
use subc_protocol::Frame;
use tokio::sync::mpsc;

pub(super) struct Relay {
    marker: usize,
    pub(super) reply: StoredReply,
}

impl Relay {
    pub(super) fn matches(&self, frame: &Frame) -> bool {
        self.marker == frame.body.as_ptr() as usize
    }
}

impl TerminalArbiter {
    pub(crate) fn bind_stored_proxy(&self, writer: &mpsc::Sender<Frame>) {
        assert!(self.stored_proxy.set(writer.downgrade()).is_ok());
    }

    pub(crate) fn is_stored_proxy(&self, writer: &mpsc::Sender<Frame>) -> bool {
        self.stored_proxy
            .get()
            .and_then(mpsc::WeakSender::upgrade)
            .is_some_and(|proxy| proxy.same_channel(writer))
    }

    pub(crate) async fn relay_stored(
        &self,
        writer: &mpsc::Sender<Frame>,
        reply: StoredReply,
    ) -> Result<(), ModuleError> {
        let permit = writer
            .reserve()
            .await
            .map_err(|_| ModuleError::Message("egress channel closed".into()))?;
        assert_eq!(request_id(&self.request), request_id(&reply.frame));
        let header = &reply.frame.header;
        // Owning an allocation gives this token an identity even among
        // identical replies on this route. It carries no retained data.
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
        let mut state = self.state.lock().unwrap();
        if !state.decided() {
            assert!(state.stored.is_none());
            state.stored = Some(Relay {
                marker: marker.body.as_ptr() as usize,
                reply,
            });
            permit.send(marker);
        }
        Ok(())
    }

    pub(super) fn accept_route_reply(&self, frame: Frame) {
        let protected = self
            .state
            .lock()
            .unwrap()
            .stored
            .as_ref()
            .is_some_and(|relay| relay.matches(&frame));
        if protected {
            // A stop that wins between this check and complete has already
            // discarded the associated body. The marker is not a stop refusal.
            self.complete(frame);
        } else if !self.complete(frame.clone()) {
            self.preserve_stop_refusal(frame);
        }
    }
}
