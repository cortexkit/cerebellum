use std::sync::Arc;

use cerebellum_core::activity::{ActivityLog, Code, Detail, Place, Who};
use serde_json::{json, Value};
use tokio::time::Instant;

use crate::ability::call::{CallNotes, NoteKey};
use crate::ability_grants::{
    mail_limit::{hold_cutoff, AdmittedCall, RecordedMail, ReplayHold, SafeReply},
    AbilityGrants, GuardRefusal, Stamp,
};
use crate::ability_runtime::{Failure, Progress};

pub fn error_frame(
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    error: subc_protocol::ErrorBody,
) -> Result<crate::Frame, crate::ModuleError> {
    crate::Frame::build_with_version(
        ver,
        subc_protocol::FrameType::Error,
        cerebellum_permissions::permission_scope::correlations::control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&error).map_err(crate::ModuleError::Json)?,
    )
    .map_err(|error| crate::ModuleError::Message(error.to_string()))
}

/// Only fixed or typed facts needed to construct a safe reply, not the reply
/// or the package that happens to be installed now.
#[derive(Clone, Debug)]
pub struct Policy {
    progress: Progress,
    command: Option<CommandSummary>,
    already_refused: Option<GuardRefusal>,
}

impl Policy {
    pub(crate) fn ability(progress: Progress, command: Option<CommandSummary>) -> Self {
        Self {
            progress,
            command,
            already_refused: None,
        }
    }

    /// Withhold Mail data when a restored record has no saved reply policy.
    pub fn without_saved_policy() -> Self {
        Self::ability(Progress::default(), None)
    }

    /// Keep a stopped command's reply and its safe summary on the same rule snapshot.
    pub fn for_stopped_command(
        mut full: Value,
        text: CommandText,
        rule: Option<crate::mail_rule_save::RuleDisclosure>,
    ) -> Self {
        if let Some(rule) = rule {
            rule.disclose(&mut full);
        }
        let summary = CommandSummary::from_typed_reply(&full, text, |safe| {
            if let Some(rule) = rule {
                rule.disclose(safe);
            }
        });
        Self::ability(Progress::default(), Some(summary))
    }

    pub fn is_command(&self) -> bool {
        self.command.is_some()
    }

    pub(crate) fn preserves_refusal(mut self, body: &Value) -> Self {
        let code = body["outcome"].as_str().unwrap_or_default();
        self.already_refused = if code == GuardRefusal::MailLimited.code() {
            Some(GuardRefusal::MailLimited)
        } else if GuardRefusal::is_mail_code(code) {
            Some(GuardRefusal::MailLimitUnknown {
                retryable: body["retryable"] == true,
            })
        } else if code == GuardRefusal::Deadline.code() {
            Some(GuardRefusal::Deadline)
        } else if code == GuardRefusal::GrantChanged.code() {
            Some(GuardRefusal::GrantChanged)
        } else {
            None
        };
        self
    }

    pub fn safe(&self, mut reason: GuardRefusal) -> SafeReply {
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
        let Failure::Reply(mut reply) = reason.into() else {
            unreachable!("grant refusal has a body")
        };
        self.progress.annotate_mail_failure(&mut reply);
        SafeReply::Withheld(reply)
    }
}

pub fn content_v1() -> bool {
    cerebellum_core::reply_notes::RESULT_BIND
        .try_with(|binding| {
            binding.as_ref().is_some_and(|(tool, bind)| {
                crate::ability::operations::answers_in_declared_format(tool)
                    && cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                        bind.consumer_capabilities(),
                    )
            })
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy, Debug, Default)]
pub struct CommandText {
    pub(crate) sentence: Option<&'static str>,
    pub(crate) residual_warning: Option<&'static str>,
    pub(crate) signature_may_remain: bool,
}

impl CommandText {
    pub fn stopped(residual_warning: Option<&'static str>) -> Self {
        Self {
            residual_warning,
            ..Self::default()
        }
    }

    pub fn uncertain(sends: bool) -> Self {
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

pub fn cutoff(ready: Instant, deadline: Option<Instant>, command: bool) -> Instant {
    let cutoff = hold_cutoff(ready, deadline);
    if command {
        cutoff.min(ready + crate::ability_catalog::reader::CHECK_READ_BUDGET)
    } else {
        cutoff
    }
}

#[non_exhaustive]
pub struct Delivery {
    pub(in crate::ability_use) store: Arc<AbilityGrants>,
    pub(in crate::ability_use) call: RecordedMail,
    pub(in crate::ability_use) policy: Policy,
    pub(in crate::ability_use) cutoff: Instant,
    pub(in crate::ability_use) grant: Option<(String, Stamp)>,
    pub(in crate::ability_use) grant_precheck: Option<GuardRefusal>,
    pub(in crate::ability_use) record: Option<(Arc<dyn CallNotes>, NoteKey)>,
    pub(in crate::ability_use) activity: Option<Activity>,
    pub(in crate::ability_use) admission: Option<Arc<AdmittedCall>>,
    pub(in crate::ability_use) replay: Option<ReplayHold>,
    /// The format is fixed by the request, even when the full frame is an Error.
    pub(in crate::ability_use) content_v1: bool,
}

impl Delivery {
    /// Keep a replay under the grant of its original read. Commands disclose
    /// what was done and do not release data under an ability grant.
    #[allow(
        clippy::too_many_arguments,
        reason = "each required replay input is explicit"
    )]
    pub fn for_replay(
        store: Arc<AbilityGrants>,
        call: RecordedMail,
        policy: Policy,
        cutoff: Instant,
        kept: Option<&super::KeptGrant>,
        grant_precheck: Option<GuardRefusal>,
        record: (Arc<dyn CallNotes>, NoteKey),
        replay: Option<ReplayHold>,
    ) -> Self {
        let grant = kept.filter(|_| !policy.is_command()).map(|kept| {
            let (ability, stamp) = kept.release_stamp();
            (ability.to_owned(), stamp)
        });
        Self {
            store,
            call,
            policy,
            cutoff,
            grant,
            grant_precheck,
            record: Some(record),
            activity: None,
            admission: None,
            replay,
            content_v1: content_v1(),
        }
    }

    /// Report a stopped command while holding its original Mail admission.
    pub fn for_stopped_command(
        store: Arc<AbilityGrants>,
        call: RecordedMail,
        policy: Policy,
        cutoff: Instant,
        record: Option<(Arc<dyn CallNotes>, NoteKey)>,
        admission: Arc<AdmittedCall>,
    ) -> Self {
        Self {
            store,
            call,
            policy,
            cutoff,
            grant: None,
            grant_precheck: None,
            record,
            activity: None,
            admission: Some(admission),
            replay: None,
            content_v1: false,
        }
    }

    pub fn cutoff(&self) -> Instant {
        self.cutoff
    }

    pub fn call(&self) -> &RecordedMail {
        &self.call
    }

    pub fn policy(&self) -> &Policy {
        &self.policy
    }

    pub fn store(&self) -> &Arc<AbilityGrants> {
        &self.store
    }

    pub fn grant_precheck(&self) -> Option<GuardRefusal> {
        self.grant_precheck
    }

    pub fn grant(&self) -> Option<(&str, Stamp)> {
        self.grant
            .as_ref()
            .map(|(ability, stamp)| (ability.as_str(), *stamp))
    }

    pub fn finish_activity(&mut self, safe: Option<&SafeReply>) {
        if let Some(activity) = &mut self.activity {
            activity.finish(safe);
        }
    }

    pub fn take_record(&mut self) -> Option<(Arc<dyn CallNotes>, NoteKey)> {
        self.record.take()
    }

    pub fn content_v1(&self) -> bool {
        self.content_v1
    }

    /// A relayed reply uses the format negotiated for the destination request.
    pub fn use_negotiated_content_format(&mut self, content_v1: bool) {
        self.content_v1 = content_v1;
    }

    pub fn release_hold(&mut self) {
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
