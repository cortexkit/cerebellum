use super::{closed, ConnectionDeadlines, DeliveryId, FlushAck, TerminalDelivery};
use crate::ability_grants::{mail_limit::ReleaseStep, GuardRefusal};
use crate::ability_use::release::mail::Delivery;
use crate::{Frame, ModuleError, Planes};
use subc_protocol::FrameType;
use tokio::{sync::mpsc, time::Instant};

impl ConnectionDeadlines {
    pub(super) async fn send_mail(
        &self,
        writer: &mpsc::Sender<Frame>,
        mut full: Frame,
        mut mail: Delivery,
        planes: &Planes,
        terminal: Option<(Option<DeliveryId>, Option<FlushAck>, Instant)>,
    ) -> Result<(), ModuleError> {
        let (id, ack, end) =
            terminal.map_or((None, None, None), |(id, ack, end)| (id, ack, Some(end)));
        let mut delivery = id.map(|id| TerminalDelivery { id, ack });
        let cutoff = end.map_or(mail.cutoff(), |end| end.min(mail.cutoff()));
        let enqueue =
            |place: mpsc::Permit<'_, Frame>, frame, delivery: &mut Option<TerminalDelivery>| {
                // The grant and call locks, when needed, precede this delivery lock.
                let pending = id.map(|_| self.pending.lock().unwrap());
                if id
                    .zip(pending.as_ref())
                    .is_some_and(|(id, p)| !p.contains_key(&id))
                    || end.is_some_and(|end| Instant::now() >= end)
                    || writer.is_closed()
                {
                    return Err(closed());
                }
                if let Some(delivery) = delivery.take() {
                    self.attachments.enqueue(writer, place, frame, delivery)
                } else {
                    place.send(frame);
                    Ok(())
                }
            };

        let owner = mail.call().owner();
        let command = mail.policy().is_command();
        let mut fresh = None;
        let mut full_frame = Some(full);
        let mut refusal = None;
        loop {
            if mail.call().safe_reply().is_some() {
                break;
            }
            if Instant::now() >= cutoff {
                refusal = Some(mail.store().mail_refusal(owner));
                break;
            }
            if fresh.is_none() {
                match mail
                    .store()
                    .mail_release_answer(mail.call(), cutoff, !command)
                    .await
                {
                    Ok(answer) => fresh = Some(answer),
                    Err(reason) => {
                        refusal = Some(reason);
                        break;
                    }
                }
            }
            if let Some(reason) = mail.grant_precheck() {
                refusal = Some(reason);
                break;
            }
            #[cfg(test)]
            if let Some(pause) = {
                let mut hooks = self.mail_before_queue.lock().unwrap();
                hooks.take().map(|pause| pause(mail.call().clone()))
            } {
                pause.await;
            }
            let place = tokio::select! {
                biased;
                _ = mail.call().command_reply_invalidated(command) => {
                    refusal = Some(mail.store().mail_refusal(owner));
                    break;
                }
                place = tokio::time::timeout_at(cutoff, writer.reserve()) => place,
            };
            let place = match place {
                Ok(Ok(place)) => place,
                Ok(Err(_)) => return Err(closed()),
                Err(_) => {
                    refusal = Some(mail.store().mail_refusal(owner));
                    break;
                }
            };
            // The callback owns the place. If it is not called, the place is
            // returned before any retry waits for the registry, disk or lock.
            let answer = fresh.as_mut().unwrap();
            match mail.store().try_recorded_mail_release(
                mail.call(),
                answer,
                mail.grant(),
                cutoff,
                !command,
                || enqueue(place, full_frame.take().unwrap(), &mut delivery),
            ) {
                Ok(ReleaseStep::Sent(result)) => {
                    if result.is_ok() {
                        mail.finish_activity(None);
                    }
                    return result;
                }
                Ok(ReleaseStep::Safe) => break,
                Ok(ReleaseStep::Busy) => {
                    #[cfg(test)]
                    self.stored_test_barrier(true).await;
                    tokio::select! {
                        biased;
                        _ = mail.call().command_reply_invalidated(command) => {
                            refusal = Some(mail.store().mail_refusal(owner));
                            break;
                        }
                        () = mail.store().wait_mail_release_lock(cutoff) => {}
                    }
                }
                Ok(ReleaseStep::RefreshWatch) if !command => fresh = None,
                Ok(ReleaseStep::RefreshWatch) => {
                    refusal = Some(mail.store().mail_refusal(owner));
                    break;
                }
                Ok(ReleaseStep::RefreshFiles) => {
                    let renewed = tokio::select! {
                        biased;
                        _ = mail.call().command_reply_invalidated(command) => Err(mail.store().mail_refusal(owner)),
                        renewed = mail.store().renew_release_files(mail.call(), answer, cutoff) => renewed,
                    };
                    if let Err(reason) = renewed {
                        refusal = Some(reason);
                        break;
                    }
                }
                Err(reason) => {
                    refusal = Some(reason);
                    break;
                }
            }
        }

        let safe = mail.call().safe_reply().unwrap_or_else(|| {
            mail.call().choose_reply(
                mail.policy()
                    .safe(refusal.unwrap_or(GuardRefusal::MailLimitUnknown { retryable: true })),
            )
        });
        mail.release_hold();
        mail.finish_activity(Some(&safe));
        full = full_frame.unwrap();
        full.header.ty = FrameType::Response;
        let mut _pack_after_handoff = None;
        if let Some((calls, key)) = mail.take_record() {
            let packing = crate::journal::call_records::PackAfterHandoff::new(&calls);
            let gate = packing.gate();
            _pack_after_handoff = Some(packing);
            let recorded = mail.call().clone();
            let template = Frame {
                header: full.header,
                body: Vec::new(),
            };
            crate::call_record_supervisor::settle_in_order(planes, move |_| {
                calls.keep_safe_mail_reply_after(&key, &recorded, template, Some(gate));
            });
        }
        let body = if mail.content_v1() {
            crate::tool_result::encode(safe.body().clone())?
        } else {
            serde_json::to_vec(safe.body()).map_err(ModuleError::Json)?
        };
        super::super::replace_body(&mut full, body);
        // The cutoff does not reserve a place or extend the connection. At
        // expiry the safe frame either fits immediately or is dropped.
        let place = if Instant::now() >= cutoff {
            writer.try_reserve().ok()
        } else {
            match tokio::time::timeout_at(cutoff, writer.reserve()).await {
                Ok(Ok(place)) => Some(place),
                _ => None,
            }
        };
        match place {
            Some(place) => enqueue(place, full, &mut delivery),
            None if writer.is_closed() => Err(closed()),
            None => Ok(()),
        }
    }
}
