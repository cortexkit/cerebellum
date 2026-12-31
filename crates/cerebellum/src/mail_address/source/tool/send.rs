use cerebellum_core::activity::{ActivityLog, Code, Detail, Place, Who};

use super::*;

pub(crate) struct Delivery {
    store: Arc<AbilityGrants>,
    after: AssignedMail,
    before: Arc<AssignedMail>,
    assignment: String,
    pub(crate) owner: String,
    pub(crate) end: Instant,
    pub(crate) fallback: Frame,
    activity: Activity,
    references: Option<memory::Pending>,
}

impl Delivery {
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

fn response(frame: &Frame, result: ToolResult) -> Result<Frame, ModuleError> {
    let h = &frame.header;
    crate::tool_response_frame(
        h.ver,
        h.channel,
        h.epoch,
        h.corr,
        serde_json::to_value(result).map_err(ModuleError::Json)?,
    )
}

pub(super) async fn refuse(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    reason: Refusal,
) -> Result<(), ModuleError> {
    crate::send(writer, response(frame, reason.reply())?).await
}

pub(super) async fn deliver(
    planes: &Planes,
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    owner: &str,
    act: &'static str,
    answer: Answer,
) -> Result<(), ModuleError> {
    let reply = response(frame, answer.result)?;
    let delivery = Delivery {
        store: answer.store,
        before: answer.before,
        after: answer.after,
        assignment: answer.assignment,
        owner: owner.to_owned(),
        end: answer.end,
        fallback: response(frame, Refusal::SourceUnavailable.reply())?,
        activity: Activity {
            log: planes.activity.clone(),
            owner: owner.to_owned(),
            action: act,
            count: answer.count,
            recorded: false,
        },
        references: Some(answer.references),
    };
    crate::egress::StoredReply {
        frame: reply,
        check: crate::egress::Disclosure::AssignedMail(Box::new(delivery)),
    }
    .send(writer, planes)
    .await
}

pub(super) fn activity(planes: &Planes, owner: &str, action: &str, outcome: &str, count: usize) {
    note(&planes.activity, owner, action, outcome, count);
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
