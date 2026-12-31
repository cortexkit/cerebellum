use cerebellum_core::activity::{Code, Detail, Place, Who};
use subc_protocol::Frame;

use super::*;

pub(crate) struct Delivery {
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
    pub(crate) fn owner(&self) -> &str {
        &self.owner
    }

    pub(crate) fn end(&self) -> Instant {
        self.end
    }

    pub(crate) fn with_fallback<T>(self, send: impl FnOnce(Frame) -> T) -> T {
        send(self.fallback)
    }

    pub(crate) async fn refresh(&mut self) -> bool {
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

    pub(crate) fn check<T>(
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

    pub(crate) fn record(&mut self, outcome: &'static str) {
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

pub(crate) async fn refuse(
    services: &Services<'_>,
    address: ReplyAddress,
    reason: Refusal,
) -> Result<(), ModuleError> {
    (services.send_frame)(response(services, address, reason.reply())?).await
}

pub(crate) async fn deliver(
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

pub(crate) fn activity(log: &ActivityLog, owner: &str, action: &str, outcome: &str, count: usize) {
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
