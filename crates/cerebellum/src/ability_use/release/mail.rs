use std::sync::Arc;

use cerebellum_core::activity::{ActivityLog, Code, Detail, Place, Who};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::ability_grants::{
    mail_limit::{hold_cutoff, AdmittedCall, RecordedMail, ReplayHold, SafeReply},
    AbilityGrants, GuardRefusal, Stamp,
};
use crate::{
    ability_runtime::{Failure, Progress},
    journal::call_records::CallRecords,
};

pub(crate) fn error_frame(
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    error: subc_protocol::ErrorBody,
) -> Result<crate::Frame, crate::ModuleError> {
    crate::Frame::build_with_version(
        ver,
        subc_protocol::FrameType::Error,
        crate::control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&error).map_err(crate::ModuleError::Json)?,
    )
    .map_err(|error| crate::ModuleError::Message(error.to_string()))
}

/// Only fixed or typed facts needed to construct a safe reply, not the reply
/// or the package that happens to be installed now.
#[derive(Clone, Debug, Default)]
pub(crate) struct Policy {
    progress: Progress,
    command: Option<CommandSummary>,
    notice: bool,
    notice_timed_out: bool,
    already_refused: Option<GuardRefusal>,
}

impl Policy {
    pub(crate) fn ability(progress: Progress, command: Option<CommandSummary>) -> Self {
        Self {
            progress,
            command,
            ..Self::default()
        }
    }

    pub(crate) fn notice() -> Self {
        Self {
            notice: true,
            ..Self::default()
        }
    }

    pub(crate) fn is_command(&self) -> bool {
        self.command.is_some()
    }

    pub(crate) fn preserves_refusal(mut self, body: &Value) -> Self {
        let code = body["outcome"].as_str().unwrap_or_default();
        self.notice_timed_out =
            self.notice && code == "mail_unavailable" && body["reason"] == "timeout";
        self.already_refused = if code == GuardRefusal::MailLimited.code() {
            Some(GuardRefusal::MailLimited)
        } else if GuardRefusal::is_mail_code(code) {
            Some(GuardRefusal::MailLimitUnknown {
                retryable: body["retryable"] == true,
            })
        } else if code == GuardRefusal::Deadline.code() {
            Some(GuardRefusal::Deadline)
        } else if code == GuardRefusal::GrantChanged.code()
            || (self.notice && code == "mail_address_off")
        {
            Some(GuardRefusal::GrantChanged)
        } else {
            None
        };
        self
    }

    pub(crate) fn safe(&self, mut reason: GuardRefusal) -> SafeReply {
        if let Some(command) = &self.command {
            return SafeReply::Redacted(command.body());
        }
        if let Some(already) = self.already_refused {
            if already == GuardRefusal::Deadline
                || already == GuardRefusal::MailLimited
                || (reason != GuardRefusal::MailLimited
                    && already != (GuardRefusal::MailLimitUnknown { retryable: true }))
            {
                reason = already;
            }
        }
        let mut reply = if self.notice && reason == GuardRefusal::GrantChanged {
            json!({"outcome": "mail_address_off"})
        } else if self.notice_timed_out
            && reason == (GuardRefusal::MailLimitUnknown { retryable: true })
        {
            // The source itself reported a timeout, not a reading that ran
            // out of time while waiting for permission to leave.
            crate::mail_address::SourceError::Deadline.reply()
        } else {
            let Failure::Reply(reply) = reason.into() else {
                unreachable!("grant refusal has a body")
            };
            reply
        };
        self.progress.annotate_mail_failure(&mut reply);
        SafeReply::Withheld(reply)
    }
}

pub(crate) fn content_v1() -> bool {
    cerebellum_core::reply_notes::RESULT_BIND
        .try_with(|binding| {
            binding.as_ref().is_some_and(|(tool, bind)| {
                crate::flat_tools::answers_in_declared_format(tool)
                    && cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                        bind.consumer_capabilities(),
                    )
            })
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CommandText {
    pub(crate) sentence: Option<&'static str>,
    pub(crate) residual_warning: Option<&'static str>,
    pub(crate) signature_may_remain: bool,
}

impl CommandText {
    pub(crate) fn uncertain(sends: bool) -> Self {
        Self {
            sentence: Some(if sends {
                "The email may have gone out from Apple Mail."
            } else {
                "A draft may exist in Apple Mail."
            }),
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CommandSummary(Value);

impl CommandSummary {
    pub(crate) fn from_typed_reply(
        full: &Value,
        text: CommandText,
        disclose_rule: impl FnOnce(&mut Value),
    ) -> Self {
        let mut safe = json!({});
        for field in [
            "ability",
            "version",
            "action",
            "outcome",
            "effect_status",
            "retryable",
            "residual_message",
            "ability_progress",
            "rule_saved",
            "rule_pending",
        ] {
            if let Some(value) = full.get(field) {
                safe[field] = value.clone();
            }
        }
        if let Some(status) = full.pointer("/result/status").and_then(Value::as_str) {
            safe["result"] = json!({"status": status});
        }
        let mut sentences = Vec::new();
        if let Some(sentence) = text.sentence {
            sentences.push(sentence);
        }
        if full["residual_message"] == true {
            sentences.push(
                text.residual_warning
                    .unwrap_or("A draft may be left in Apple Mail."),
            );
        }
        if text.signature_may_remain {
            sentences.push(
                "An email's text may still be in Mail's list of signatures. Tell the person.",
            );
        }
        if !sentences.is_empty() {
            safe["message"] = json!(sentences.join(" "));
        }
        disclose_rule(&mut safe);
        Self(safe)
    }

    fn body(&self) -> Value {
        self.0.clone()
    }
}

pub(crate) fn cutoff(ready: Instant, deadline: Option<Instant>, command: bool) -> Instant {
    let cutoff = hold_cutoff(ready, deadline);
    if command {
        cutoff.min(ready + crate::ability_catalog::reader::CHECK_READ_BUDGET)
    } else {
        cutoff
    }
}

pub(crate) struct Delivery {
    pub(crate) store: Arc<AbilityGrants>,
    pub(crate) call: RecordedMail,
    pub(crate) policy: Policy,
    pub(crate) cutoff: Instant,
    pub(crate) grant: Option<(String, Stamp)>,
    pub(crate) grant_precheck: Option<GuardRefusal>,
    pub(crate) record: Option<(Arc<CallRecords>, (String, String))>,
    pub(crate) activity: Option<Activity>,
    pub(crate) admission: Option<Arc<AdmittedCall>>,
    pub(crate) replay: Option<ReplayHold>,
    /// The format is fixed by the request, even when the full frame is an Error.
    pub(crate) content_v1: bool,
}

impl Delivery {
    pub(crate) fn release_hold(&mut self) {
        self.admission.take();
        self.replay.take();
    }
}

pub(crate) struct Activity {
    log: ActivityLog,
    who: Who,
    what: Code,
    place: Place,
    full: String,
    count: Option<usize>,
    finished: bool,
}

impl Activity {
    pub(crate) fn new(
        log: &ActivityLog,
        who: Who,
        what: &str,
        place: Place,
        full: &str,
        count: Option<usize>,
    ) -> Self {
        Self {
            log: log.clone(),
            who,
            what: Code::new(what),
            place,
            full: full.into(),
            count,
            finished: false,
        }
    }

    pub(crate) fn finish(&mut self, safe: Option<&SafeReply>) {
        match safe {
            Some(safe) => self.write(
                Code::new(safe.body()["outcome"].as_str().unwrap_or("stopped")),
                None,
            ),
            None => self.write(Code::new(&self.full), self.count),
        }
    }

    fn write(&mut self, outcome: Code, count: Option<usize>) {
        if !std::mem::replace(&mut self.finished, true) {
            self.log.note_with(
                self.who.clone(),
                self.what.clone(),
                self.place.clone(),
                outcome,
                count.map(Detail::ItemsRead).as_slice(),
            );
        }
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.write(Code::new("stopped"), None);
    }
}
