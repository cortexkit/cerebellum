use cerebellum_core::activity::{Code, Detail, Place, Who};
use subc_protocol::Frame;

use super::*;

pub struct Delivery {
    store: Arc<AbilityGrants>,
    after: AssignedMail,
    before: Arc<AssignedMail>,
    assignment: String,
    owner: String,
    end: Instant,
    fallback: Frame,
    activity: Activity,
    references: Option<memory::Pending>,
}

impl Delivery {
    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn end(&self) -> Instant {
        self.end
    }

    pub fn with_fallback<T>(self, send: impl FnOnce(Frame) -> T) -> T {
        send(self.fallback)
    }

    pub async fn refresh(&mut self) -> bool {
        match read::unchanged(
            &self.store,
            &self.owner,
            &self.assignment,
            self.end,
            &self.before,
        )
        .await
        {
            Ok(after) => {
                self.after = after;
                true
            }
            Err(_) => false,
        }
    }

    pub fn check<T>(
        &mut self,
        enqueue: impl FnOnce(&mut dyn FnMut()) -> T,
    ) -> Result<T, crate::ability_grants::mail_limit::AssignedRefusal> {
        let references = &mut self.references;
        self.after.check(&self.store, || {
            enqueue(&mut || {
                if let Some(references) = references.take() {
                    references.save();
                }
            })
        })
    }

    pub fn record(&mut self, outcome: &'static str) {
        self.activity.record(outcome);
    }
}

struct Activity {
    log: ActivityLog,
    owner: String,
    action: &'static str,
    count: usize,
    recorded: bool,
}

impl Activity {
    fn record(&mut self, outcome: &'static str) {
        if !std::mem::replace(&mut self.recorded, true) {
            note(
                &self.log,
                &self.owner,
                self.action,
                outcome,
                if outcome == "ok" { self.count } else { 0 },
            );
        }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.record("stopped");
    }
}

fn response(
    services: &Services<'_>,
    address: ReplyAddress,
    result: ToolResult,
) -> Result<Frame, ModuleError> {
    (services.build_reply)(
        address,
        serde_json::to_value(result).map_err(ModuleError::Json)?,
    )
}

pub async fn refuse(
    services: &Services<'_>,
    address: ReplyAddress,
    reason: Refusal,
) -> Result<(), ModuleError> {
    (services.send_frame)(response(services, address, reason.reply())?).await
}

pub async fn deliver(
    services: &Services<'_>,
    address: ReplyAddress,
    owner: &str,
    act: &'static str,
    answer: Answer,
) -> Result<(), ModuleError> {
    let reply = response(services, address, answer.result)?;
    let delivery = Delivery {
        store: answer.store,
        before: answer.before,
        after: answer.after,
        assignment: answer.assignment,
        owner: owner.to_owned(),
        end: answer.end,
        fallback: response(services, address, Refusal::SourceUnavailable.reply())?,
        activity: Activity {
            log: services.activity.clone(),
            owner: owner.to_owned(),
            action: act,
            count: answer.count,
            recorded: false,
        },
        references: Some(answer.references),
    };
    (services.send_stored)(StoredDelivery {
        frame: reply,
        check: DeliveryCheck::AssignedMail(Box::new(delivery)),
    })
    .await
}

pub fn activity(log: &ActivityLog, owner: &str, action: &str, outcome: &str, count: usize) {
    note(log, owner, action, outcome, count);
}

fn note(log: &ActivityLog, owner: &str, action: &str, outcome: &str, count: usize) {
    log.note_with(
        Who::module(Some(owner)),
        Code::new(action),
        Place::ability(assigned_tool::NAME),
        Code::new(outcome),
        &[Detail::ItemsRead(count)],
    );
}

#[cfg(all(test, not(mail_source_reviewed)))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_egress_without_the_assigned_check_refuses_and_drops_the_delivery() {
        use crate::ability_use::release::AssignedEgressClosed;
        use crate::mail_restrictions::delivery_store;

        let (store, before, after) = delivery_store().await;
        let on_delivery = Arc::downgrade(&before);
        let frame = |bytes: &[u8]| {
            Frame::build(
                subc_protocol::FrameType::Response,
                crate::control_flags(),
                1,
                1,
                1,
                bytes.to_vec(),
            )
            .unwrap()
        };
        let delivery = StoredDelivery {
            frame: frame(b"protected"),
            check: DeliveryCheck::AssignedMail(Box::new(Delivery {
                store,
                after,
                before,
                assignment: "fixture".into(),
                owner: "fixture".into(),
                end: Instant::now(),
                fallback: frame(b"{}"),
                activity: Activity {
                    log: ActivityLog::off(),
                    owner: "fixture".into(),
                    action: "list",
                    count: 1,
                    recorded: false,
                },
                references: Some(memory::Pending::default()),
            })),
        };
        assert!(on_delivery.upgrade().is_some());
        assert!(matches!(
            delivery.into_unassigned_parts(),
            Err(AssignedEgressClosed)
        ));
        assert!(on_delivery.upgrade().is_none());
    }
}
