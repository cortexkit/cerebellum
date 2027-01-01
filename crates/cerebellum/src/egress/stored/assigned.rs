use super::*;
use crate::{mail_address::source::tool::Delivery, tool_dispatch::assigned_mail::caller};

impl ConnectionDeadlines {
    pub(super) async fn send_assigned_mail(
        &self,
        writer: &mpsc::Sender<Frame>,
        frame: Frame,
        mut mail: Delivery,
        planes: &Planes,
        terminal: Option<(Option<DeliveryId>, Option<FlushAck>, Instant)>,
    ) -> Result<(), ModuleError> {
        let request = super::super::request_id(&frame);
        let (id, ack, end) = terminal.unwrap_or((None, None, mail.end()));
        let mut delivery = id.map(|id| TerminalDelivery { id, ack });
        let mut frame = Some(frame);
        let mut authorized = true;
        let cancel = planes.cancellations.get(request);
        loop {
            let permit = tokio::time::timeout_at(end, writer.reserve())
                .await
                .map_err(|_| closed())?
                .map_err(|_| closed())?;
            let Some(facts) = planes.routes.get(request.0, request.1) else {
                if let Some(id) = id {
                    self.delivered(&[id]);
                }
                mail.record("stopped");
                return Ok(());
            };
            let stopped = || cancel.as_ref().is_some_and(|handle| handle.is_cancelled());
            let mut permit = Some(permit);
            let mut enqueue = |frame| {
                let permit = permit.take().unwrap();
                if let Some(delivery) = delivery.take() {
                    self.attachments.enqueue(writer, permit, frame, delivery)
                } else {
                    permit.send(frame);
                    Ok(())
                }
            };
            let present = || {
                let pending = self.pending.lock().unwrap();
                id.is_none_or(|id| pending.contains_key(&id))
                    && !writer.is_closed()
                    && Instant::now() < end
            };
            if !present() {
                return Err(closed());
            }
            if !authorized
                || stopped()
                || caller(planes, &facts) != Some(mail.owner())
                || Instant::now() >= mail.end()
            {
                mail.record(if stopped() {
                    "stopped"
                } else {
                    "source_unavailable"
                });
                return mail.with_fallback(enqueue);
            }
            let mail_end = mail.end();
            let sent = mail.check(|release| {
                let pending = self.pending.lock().unwrap();
                if id.is_some_and(|id| !pending.contains_key(&id))
                    || writer.is_closed()
                    || Instant::now() >= end
                {
                    return Err(closed());
                }
                let routes = planes.routes.inner.read().unwrap();
                if !routes.contains_key(&(request.0, request.1))
                    || stopped()
                    || Instant::now() >= mail_end
                {
                    return Ok(false);
                }
                release();
                enqueue(frame.take().unwrap()).map(|()| true)
            });
            if let Ok(result) = sent {
                if result? {
                    mail.record("ok");
                    return Ok(());
                }
                authorized = false;
            }
            drop(permit);
            // A registry change for another Fonso can end the watch stamp
            // without changing this assignment. Refresh without holding a slot.
            if authorized {
                authorized = mail.refresh().await;
            }
        }
    }
}
