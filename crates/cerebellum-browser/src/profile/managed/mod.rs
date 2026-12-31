//! Management of browser profiles, profile-root questions, and launch recovery.

#[cfg(any(target_os = "macos", all(test, unix)))]
#[doc(hidden)]
pub mod backup;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

#[cfg(any(not(windows), test, browser_fixtures))]
use super::RebindReport;
use super::{ActiveRebindReport, ProfileLifecycle, RebindProvenance, RebindRefusal};
use crate::launch_recovery::{ClearFailure, ClearPreview, LaunchRecoveryRegistry};
use cerebellum_permissions::cingulate_client::desk::{Ending, NoCard};
use cerebellum_permissions::consent_card::offer::{
    ending_from_answer, note_reachability, previous_request_not_put_to_anyone, PreparedQuestion,
    PHONE_CONSENT_DEADLINE,
};

pub struct Profiles {
    pub(crate) profile_lifecycle: Option<Arc<ProfileLifecycle>>,
    isolated_storage: bool,
    pub(crate) pending_profile_root_rebinds: SyncMutex<BTreeMap<String, PendingProfileRootRebind>>,
    /// Where the launch service publishes what startup recovery kept.
    launch_recovery: Arc<LaunchRecoveryRegistry>,
    pub(crate) pending_launch_recovery_clears:
        SyncMutex<BTreeMap<String, PendingLaunchRecoveryClear>>,
    /// The result of answering a question about clearing a stuck launch record,
    /// by project. A later session call applies the answer, and another clear
    /// request reports what that application did.
    launch_recovery_settlements: SyncMutex<BTreeMap<String, Value>>,

    /// Profile-root rebind questions that reached no person, by conversation,
    /// holding the ask id that was never put, so the next rebind request from
    /// that conversation can say the previous question was shown to nobody.
    unreached_profile_root_rebinds: SyncMutex<BTreeMap<String, String>>,
    #[cfg(windows)]
    refused_profile_root_rebinds: SyncMutex<windows_rebind_pending::Refusals>,
    #[cfg(all(windows, any(test, browser_fixtures)))]
    test_windows_rebind_store: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(
    windows,
    derive(serde::Serialize, serde::Deserialize),
    serde(deny_unknown_fields)
)]
#[doc(hidden)]
pub struct PendingProfileRootRebind {
    conversation_key: String,
    preview: ActiveRebindReport,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[doc(hidden)]
pub struct PendingLaunchRecoveryClear {
    pub(crate) preview: ClearPreview,
    /// The module startup that asked. An answer is acted on only by the same
    /// one: after a restart, recovery has run again and the question no
    /// longer describes what it kept.
    incarnation: String,
}

pub struct RebindQuestion {
    pub card: PreparedQuestion,
    #[doc(hidden)]
    pub pending: PendingProfileRootRebind,
}

pub struct ClearQuestion {
    pub card: PreparedQuestion,
    #[doc(hidden)]
    pub pending: PendingLaunchRecoveryClear,
}

impl Profiles {
    #[doc(hidden)]
    pub fn set_profile_lifecycle(&mut self, lifecycle: Arc<ProfileLifecycle>) {
        self.profile_lifecycle = Some(lifecycle);
    }

    #[doc(hidden)]
    pub fn rekey_rebind(&self, old: &str, new: Option<&str>) {
        rekey(&self.pending_profile_root_rebinds, old, new);
    }

    #[doc(hidden)]
    pub fn rekey_recovery_clear(&self, old: &str, new: Option<&str>) {
        rekey(&self.pending_launch_recovery_clears, old, new);
    }

    #[doc(hidden)]
    pub fn pending_rebind_subject(&self, ask_id: &str) -> Option<String> {
        self.pending_profile_root_rebinds
            .lock()
            .unwrap()
            .get(ask_id)
            .map(PendingProfileRootRebind::subject)
    }

    #[doc(hidden)]
    pub fn pending_recovery_clear_subject(&self, ask_id: &str) -> Option<String> {
        self.pending_launch_recovery_clears
            .lock()
            .unwrap()
            .get(ask_id)
            .map(PendingLaunchRecoveryClear::subject)
    }

    #[doc(hidden)]
    pub fn record_rebind(&self, id: &str, pending: &PendingProfileRootRebind) {
        self.pending_profile_root_rebinds
            .lock()
            .unwrap()
            .insert(id.into(), pending.clone());
    }

    #[doc(hidden)]
    pub fn record_recovery_clear(&self, id: &str, pending: &PendingLaunchRecoveryClear) {
        self.pending_launch_recovery_clears
            .lock()
            .unwrap()
            .insert(id.into(), pending.clone());
    }
}

fn rekey<T>(map: &SyncMutex<BTreeMap<String, T>>, old: &str, new: Option<&str>) {
    let mut map = map.lock().unwrap();
    if let Some(pending) = map.remove(old) {
        if let Some(new) = new {
            map.insert(new.to_string(), pending);
        }
    }
}

impl PendingLaunchRecoveryClear {
    #[doc(hidden)]
    pub fn subject(&self) -> String {
        cerebellum_permissions::cingulate_client::subject::stuck_profile_clearance(
            &self.preview.agent_project_id,
            self.preview.sequence,
        )
    }
}

/// What one answer to a clear question did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClearSettlement {
    Cleared {
        sequence: u64,
    },
    /// The person chose to keep the record.
    Kept,
    /// The person was asked and did not answer before the deadline.
    NoAnswer,
    /// The question was shown to nobody: the caller's consent route had no
    /// person to put it to, or refused it.
    NotPutToAnyone,
    /// The question could not be sent.
    Undeliverable,
    /// Withdrawn before an answer.
    Withdrawn,
    /// An answer with a word the question did not offer.
    UnrecognizedAnswer,
    /// Answered after the question's deadline.
    Expired,
    /// Asked by an earlier start of this module; nothing was done.
    AskedByEarlierStart,
    /// No question with this identity is pending.
    UnknownAsk,
    /// The re-check at answer time, or a later step, stopped the clear.
    Failed(ClearFailure),
}

impl ClearSettlement {
    pub fn as_json(&self) -> Value {
        match self {
            Self::Cleared { sequence } => json!({"outcome": "cleared", "sequence": sequence}),
            // Each ending that cleared nothing has its own remedy, because they
            // call for opposite next steps: a refusal should not be asked
            // again, silence may be answered next time, and a question nobody
            // was shown will be shown to nobody next time either.
            Self::Kept => json!({
                "outcome": "kept",
                "remedy": "nothing was cleared; the person chose to keep the record. Ask again only if they now want it cleared",
            }),
            Self::NoAnswer => json!({
                "outcome": "no_answer",
                "remedy": "nothing was cleared; the person was asked but did not answer in time. Ask again when they are available",
            }),
            Self::NotPutToAnyone => json!({
                "outcome": "not_put_to_anyone",
                "remedy": "nothing was cleared; the question was shown to no one, and putting it again reaches no one either until the caller's consent route can put it to a person",
            }),
            Self::Undeliverable => json!({
                "outcome": "undeliverable",
                "remedy": "nothing was cleared; the question could not be sent. Retry once; if it fails again, the module needs attention",
            }),
            Self::Withdrawn => json!({"outcome":"question_withdrawn"}),
            Self::UnrecognizedAnswer => json!({
                "outcome": "unrecognized_answer",
                "remedy": "nothing was cleared; the answer was not one this question offered. Ask again",
            }),
            Self::Expired => json!({
                "outcome": "expired",
                "remedy": "the answer arrived after the question's deadline and did nothing; ask again",
            }),
            Self::AskedByEarlierStart => json!({
                "outcome": "stale_incarnation",
                "remedy": "the question was asked before the module restarted and did nothing; ask again",
            }),
            Self::UnknownAsk => json!({"outcome": "unknown_ask"}),
            Self::Failed(ClearFailure::Refused(refusal)) => refusal.as_json(),
            Self::Failed(ClearFailure::Terminalization { sequence }) => json!({
                "outcome": "clear_unfinished",
                "stage": "record_terminalization",
                "sequence": sequence,
                "remedy": "the clear is recorded; the next module start finishes it",
            }),
            Self::Failed(ClearFailure::CustodyRelease { sequence }) => json!({
                "outcome": "clear_unfinished",
                "stage": "custody_release",
                "sequence": sequence,
                "remedy": "the record is cleared but the profile is still held; restarting the module releases it",
            }),
        }
    }
}

impl Profiles {
    #[doc(hidden)]
    pub fn new() -> Self {
        Self {
            profile_lifecycle: None,
            // Only `Planes` opens the real profiles of this computer. A plane made
            // by a test once listed the Fonsos of the person who ran it.
            isolated_storage: true,
            pending_profile_root_rebinds: SyncMutex::new(BTreeMap::new()),
            launch_recovery: Arc::new(LaunchRecoveryRegistry::new()),
            pending_launch_recovery_clears: SyncMutex::new(BTreeMap::new()),
            launch_recovery_settlements: SyncMutex::new(BTreeMap::new()),
            unreached_profile_root_rebinds: SyncMutex::new(BTreeMap::new()),
            #[cfg(windows)]
            refused_profile_root_rebinds: SyncMutex::default(),
            #[cfg(all(windows, any(test, browser_fixtures)))]
            test_windows_rebind_store: None,
        }
    }

    #[doc(hidden)]
    pub fn with_isolated_storage(mut self, isolated: bool) -> Self {
        self.isolated_storage = isolated;
        self
    }

    fn profile_lifecycle_for_lookup(&self) -> Result<Arc<ProfileLifecycle>, &'static str> {
        if let Some(lifecycle) = self.profile_lifecycle.as_ref() {
            return Ok(Arc::clone(lifecycle));
        }
        if self.isolated_storage {
            return Err("profile_registry_unavailable");
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            crate::browser_launch_service::production_profile_lifecycle()
                .map(Arc::new)
                .map_err(|error| error.stage())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            Err("profile_registry_platform_unavailable")
        }
    }

    fn profile_lifecycle_for_rebind(&self) -> Result<Arc<ProfileLifecycle>, Value> {
        let unavailable =
            |stage: &'static str| json!({"outcome": "internal_failure", "stage": stage});
        #[cfg(windows)]
        if self.profile_lifecycle.is_none() && !self.isolated_storage {
            return crate::windows_launch::data_root::open_for_rebind()
                .map_err(|error| rebind_refusal_reply(windows_rebind_pending::open_refusal(error)))?
                .map(Arc::new)
                .ok_or_else(|| unavailable("profile_registry_platform_unavailable"));
        }
        self.profile_lifecycle_for_lookup().map_err(unavailable)
    }

    /// Resolve the existing durable profile selected by the route's project identity.
    pub fn durable_login_profile_location(
        &self,
        project_id: &str,
    ) -> Result<Option<crate::login_import::DurableProfileLocation>, &'static str> {
        self.durable_login_profile_identity(project_id)
            .map(|value| value.map(|(location, _)| location))
    }

    #[doc(hidden)]
    pub fn durable_login_profile_identity(
        &self,
        project_id: &str,
    ) -> Result<Option<(crate::login_import::DurableProfileLocation, String)>, &'static str> {
        let lifecycle = self.profile_lifecycle_for_lookup()?;
        let registry = lifecycle.registry();
        // Login import writes to the profile too. A rebind, in contrast, must
        // remain available to repair a root even if protection failed.
        #[cfg(target_os = "macos")]
        backup::protect(registry.root()).map_err(|_| "profile_backup")?;
        let resolution = registry
            .resolve_durable(project_id)
            .map_err(|_| "profile_registry_unavailable")?;
        match resolution {
            crate::profile::DurableResolution::TrustworthyExisting(record) => {
                let profile = registry
                    .root()
                    .open_target(Path::new(&record.target))
                    .map_err(|_| "profile_registry_unavailable")?;
                Ok(Some((
                    crate::login_import::DurableProfileLocation {
                        managed_root: registry.root().canonical_path().to_path_buf(),
                        profile_directory: profile.canonical_path().to_path_buf(),
                    },
                    record.profile_uuid,
                )))
            }
            crate::profile::DurableResolution::AffirmativeAbsence
            | crate::profile::DurableResolution::Unavailable => Ok(None),
            crate::profile::DurableResolution::Untrustworthy(_) => {
                Err("profile_registry_unavailable")
            }
        }
    }

    /// Preflight a profile-root rebind and prepare an attributed consent question.
    pub async fn open_profile_root_rebind(
        &self,
        conversation_key: &str,
        can_raise_card: bool,
        #[cfg(windows)] live: Option<
            &cerebellum_permissions::cingulate_client::live_call::LiveCall,
        >,
    ) -> (Value, Option<RebindQuestion>) {
        #[cfg(windows)]
        if let Some(reply) =
            live.and_then(|live| self.take_windows_rebind_refusal(conversation_key, live))
        {
            return (reply, None);
        }
        let lifecycle = match self.profile_lifecycle_for_rebind() {
            Ok(lifecycle) => lifecycle,
            Err(reply) => return (reply, None),
        };
        let root_path = lifecycle
            .registry()
            .root()
            .canonical_path()
            .display()
            .to_string();
        let preview = match lifecycle.registry().preview_rebind() {
            Ok(preview) => preview,
            Err(RebindRefusal::AlreadyBound) => {
                return (
                    json!({
                        "outcome": "rebind_not_needed",
                        "root_path": root_path,
                        "remedy": "the registry is already bound to the current browser root; no action is required",
                    }),
                    None,
                )
            }
            Err(refusal) => return (rebind_refusal_reply(refusal), None),
        };

        if !can_raise_card {
            return (
                json!({
                    "outcome": "consent_unavailable",
                    "root_path": root_path,
                    "old_identity": preview.old_identity,
                    "new_identity": preview.new_identity,
                    "generation": preview.generation_before,
                    "record_count": preview.record_count,
                    "detail": {"reason": NoCard::NoAgentSession.reason()},
                    "remedy": NoCard::NoAgentSession.remedy(),
                }),
                None,
            );
        }

        let ask_id = new_profile_root_rebind_ask_id();
        let question = RebindQuestion {
            pending: PendingProfileRootRebind {
                conversation_key: conversation_key.to_string(),
                preview: preview.clone(),
            },
            card: PreparedQuestion {
                ask_id: ask_id.clone(),
                #[cfg(not(windows))]
                body: profile_root_rebind_question(&root_path, &preview),
                #[cfg(windows)]
                body: windows_profile_root_rebind_question(&root_path, &preview),
                deadline: PHONE_CONSENT_DEADLINE,
            },
        };
        let mut reply = json!({
            "outcome": "consent_pending",
            "ask_id": ask_id,
            "root_path": root_path,
            "old_identity": preview.old_identity,
            "new_identity": preview.new_identity,
            "generation": preview.generation_before,
            "record_count": preview.record_count,
            "remedy": "wait for the person to answer before retrying browser launch",
        });
        if let Some(previous) = self
            .unreached_profile_root_rebinds
            .lock()
            .unwrap()
            .get(conversation_key)
        {
            reply["previous_request"] = previous_request_not_put_to_anyone(previous);
        }
        (reply, Some(question))
    }

    /// Apply one answer only when the registry situation still matches the question.
    ///
    /// `None` is a question withdrawn without an ending. For a question that
    /// ended, use [`Self::settle_profile_root_rebind_ending`].
    pub async fn settle_profile_root_rebind(&self, ask_id: &str, answer: Option<&Value>) -> bool {
        let answer = answer.map(ending_from_answer);
        self.settle_profile_root_rebind_ending(ask_id, answer.as_ref())
            .await
    }

    /// Settle a rebind question by how it ended; `None` means it was withdrawn
    /// before it ended. Only an answer of `allow` rebinds anything, and the
    /// ending is noted for the next rebind request from the same conversation.
    pub async fn settle_profile_root_rebind_ending(
        &self,
        ask_id: &str,
        ending: Option<&Ending>,
    ) -> bool {
        self.settle_profile_root_rebind_sync(ask_id, ending)
    }

    #[doc(hidden)]
    pub fn settle_profile_root_rebind_sync(&self, ask_id: &str, ending: Option<&Ending>) -> bool {
        let Some(pending) = self
            .pending_profile_root_rebinds
            .lock()
            .unwrap()
            .remove(ask_id)
        else {
            return false;
        };
        let _ = self.apply_profile_root_rebind_answer(
            ask_id,
            pending,
            ending,
            #[cfg(windows)]
            || true,
        );
        true
    }

    fn apply_profile_root_rebind_answer(
        &self,
        ask_id: &str,
        pending: PendingProfileRootRebind,
        ending: Option<&Ending>,
        #[cfg(windows)] before_deadline: impl Fn() -> bool,
    ) -> Result<bool, Value> {
        note_reachability(
            &self.unreached_profile_root_rebinds,
            pending.conversation_key.clone(),
            ask_id,
            ending,
        );
        if !matches!(ending, Some(Ending::Granted { choice_id }) if choice_id == "allow") {
            return Ok(false);
        }
        let lifecycle = self.profile_lifecycle_for_rebind()?;
        let elapsed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| {
                rebind_refusal_reply(RebindRefusal::Io(std::io::Error::other(error)))
            })?;
        let at_unix_ms = u64::try_from(elapsed.as_millis()).map_err(|error| {
            rebind_refusal_reply(RebindRefusal::Io(std::io::Error::other(error)))
        })?;
        let provenance = RebindProvenance {
            ask_id: ask_id.to_string(),
            conversation_key: pending.conversation_key,
            at_unix_ms,
        };
        let registry = lifecycle.registry();
        #[cfg(windows)]
        let result =
            registry.rebind_windows_from_preview(&provenance, &pending.preview, before_deadline);
        #[cfg(not(windows))]
        let result = registry.rebind_managed_root_from_preview(&provenance, &pending.preview);
        result.map(|_| true).map_err(|refusal| {
            #[cfg(windows)]
            let refusal = windows_rebind_pending::commit_refusal(refusal);
            rebind_refusal_reply(refusal)
        })
    }

    pub async fn profile_root_rebind_pending_count(&self) -> usize {
        self.pending_profile_root_rebinds.lock().unwrap().len()
    }

    /// The registry the launch service publishes its clear into once startup
    /// recovery has finished.
    pub fn launch_recovery_registry(&self) -> Arc<LaunchRecoveryRegistry> {
        Arc::clone(&self.launch_recovery)
    }

    /// Read what startup recovery kept for `agent_project_id` and the evidence
    /// that no browser uses its profile, and prepare the consent question.
    /// Nothing changes until a person answers.
    pub async fn open_launch_recovery_clear(
        &self,
        agent_project_id: &str,
        sequence: Option<u64>,
        can_raise_card: bool,
    ) -> (Value, Option<ClearQuestion>) {
        let previous = self
            .launch_recovery_settlements
            .lock()
            .unwrap()
            .get(agent_project_id)
            .cloned();
        let with_previous = |mut reply: Value| {
            if let Some(previous) = previous.as_ref() {
                reply["previous_answer"] = previous.clone();
            }
            reply
        };
        let preview = match self.launch_recovery.preview(agent_project_id, sequence) {
            Ok(preview) => preview,
            Err(refusal) => return (with_previous(refusal.as_json()), None),
        };
        let described = json!({
            "agent_project_id": preview.agent_project_id,
            "sequence": preview.sequence,
            "reason": preview.reason.as_str(),
            "launched_at": preview.launched_at.map(crate::browser_session::render_rfc3339_millis),
            "evidence": preview.evidence.as_json(),
        });
        if !can_raise_card {
            let mut reply = described;
            reply["outcome"] = json!("consent_unavailable");
            reply["detail"] = json!({"reason": NoCard::NoAgentSession.reason()});
            reply["remedy"] = json!(NoCard::NoAgentSession.remedy());
            return (with_previous(reply), None);
        }

        let incarnation = self.launch_recovery.incarnation().to_string();
        let ask_id = new_launch_recovery_clear_ask_id();
        let question = ClearQuestion {
            pending: PendingLaunchRecoveryClear {
                preview: preview.clone(),
                incarnation,
            },
            card: PreparedQuestion {
                ask_id: ask_id.clone(),
                body: launch_recovery_clear_question(&preview),
                deadline: PHONE_CONSENT_DEADLINE,
            },
        };
        let mut reply = described;
        reply["outcome"] = json!("consent_pending");
        reply["ask_id"] = json!(ask_id);
        reply["remedy"] = json!(
            "wait for the person to answer; the evidence is read again before anything is cleared"
        );
        (with_previous(reply), Some(question))
    }

    /// Apply one answer to a clear question. `None` is read as no answer.
    pub async fn settle_launch_recovery_clear(
        &self,
        ask_id: &str,
        answer: Option<&Value>,
    ) -> ClearSettlement {
        self.settle_launch_recovery_clear_at(ask_id, answer, Instant::now())
            .await
    }

    /// [`Self::settle_launch_recovery_clear`] as if answered at `answered_at`,
    /// so a test can answer after the deadline without waiting for it.
    pub async fn settle_launch_recovery_clear_at(
        &self,
        ask_id: &str,
        answer: Option<&Value>,
        answered_at: Instant,
    ) -> ClearSettlement {
        let ending = answer.map_or(Ending::NoAnswer, ending_from_answer);
        self.settle_launch_recovery_clear_ending_at(ask_id, &ending, answered_at)
            .await
    }

    /// Settle a clear question by how it ended. What the ending did is kept
    /// and reported on the next clear request for the same project, naming
    /// the ending rather than folding every non-answer into `kept`.
    pub async fn settle_launch_recovery_clear_ending(
        &self,
        ask_id: &str,
        ending: &Ending,
    ) -> ClearSettlement {
        self.settle_launch_recovery_clear_ending_at(ask_id, ending, Instant::now())
            .await
    }

    /// [`Self::settle_launch_recovery_clear_ending`] with the time the question
    /// ended given explicitly, so a test can end it after the deadline without
    /// waiting for it.
    pub async fn settle_launch_recovery_clear_ending_at(
        &self,
        ask_id: &str,
        ending: &Ending,
        answered_at: Instant,
    ) -> ClearSettlement {
        self.settle_launch_recovery_clear_sync(ask_id, ending, answered_at)
    }

    #[doc(hidden)]
    pub fn settle_launch_recovery_clear_sync(
        &self,
        ask_id: &str,
        ending: &Ending,
        _answered_at: Instant,
    ) -> ClearSettlement {
        let incarnation = self.launch_recovery.incarnation();
        let pending = self
            .pending_launch_recovery_clears
            .lock()
            .unwrap()
            .remove(ask_id);
        let (settlement, project) = match pending {
            None => return ClearSettlement::UnknownAsk,
            Some(pending) => {
                let project = pending.preview.agent_project_id.clone();
                // The consent service decides whether the card can still be
                // answered. Recheck the retained recovery evidence, not its age.
                let settlement = if pending.incarnation != incarnation {
                    ClearSettlement::AskedByEarlierStart
                } else {
                    match ending {
                        Ending::NoAnswer => ClearSettlement::NoAnswer,
                        Ending::Withdrawn => ClearSettlement::Withdrawn,
                        Ending::NotPutToAnyone => ClearSettlement::NotPutToAnyone,
                        Ending::DeliveryFailed | Ending::NoCard(_) => {
                            ClearSettlement::Undeliverable
                        }
                        Ending::Granted { choice_id } | Ending::Declined { choice_id } => {
                            match Some(choice_id.as_str()) {
                                Some("clear") => {
                                    match self.launch_recovery.clear(&pending.preview, ask_id) {
                                        Ok(()) => ClearSettlement::Cleared {
                                            sequence: pending.preview.sequence,
                                        },
                                        Err(failure) => ClearSettlement::Failed(failure),
                                    }
                                }
                                Some("keep") => ClearSettlement::Kept,
                                _ => ClearSettlement::UnrecognizedAnswer,
                            }
                        }
                    }
                };
                (settlement, project)
            }
        };
        self.launch_recovery_settlements
            .lock()
            .unwrap()
            .insert(project, settlement.as_json());
        settlement
    }

    #[cfg(any(test, browser_fixtures))]
    pub(crate) fn copy_pending_clear_for_test(
        &self,
        source: &Self,
        source_id: &str,
        target_id: &str,
    ) {
        let pending = source
            .pending_launch_recovery_clears
            .lock()
            .unwrap()
            .get(source_id)
            .cloned()
            .unwrap();
        self.pending_launch_recovery_clears
            .lock()
            .unwrap()
            .insert(target_id.to_string(), pending);
    }

    pub async fn launch_recovery_clear_pending_count(&self) -> usize {
        self.pending_launch_recovery_clears.lock().unwrap().len()
    }
}

fn profile_root_rebind_card(
    root_path: &str,
    record_count: usize,
    prompt: cerebellum_permissions::consent_card::Said,
    scope: cerebellum_permissions::consent_card::Scope,
) -> Value {
    use cerebellum_permissions::consent_card::*;
    ConsentCard {
        title: Phrase::BrowserProfilesMoved.into(),
        prompt,
        target: Target {
            kind: TargetKind::Machine,
            label: Phrase::TheFonsoBrowserProfiles.into(),
        },
        facts: vec![
            Fact::new(Phrase::Location, Said::as_written(root_path)),
            Fact::new(
                Phrase::ProfilesAffected,
                Phrase::NumberOfProfiles {
                    count: record_count as u64,
                },
            ),
            Fact::new(Phrase::Limit, Phrase::OnlyFonsoProfiles),
        ],
        grants: vec![ConsentOption::grant("allow", Phrase::UseThemHere)],
        decline: ConsentOption::decline("deny", Phrase::DontAllow),
        expires_in: PHONE_CONSENT_DEADLINE,
        material_damage: true,
        late_execution: LateExecution::Execute,
        // Asked ahead: the management call replies consent_pending without
        // waiting for the answer, so no tool call is blocked on the person.
        urgency: Urgency::Normal,
        scope,
    }
    .render()
}

/// The question on the Windows card, which has a second line.
#[cfg(any(windows, test, browser_fixtures))]
fn windows_rebind_prompt(record_count: usize) -> cerebellum_permissions::consent_card::Said {
    use cerebellum_permissions::consent_card::{Phrase, Said};
    let count = record_count as u64;
    Said::lines([
        Phrase::AskToUseProfilesHere.into(),
        Phrase::KeepsProfiles { count }.into(),
    ])
}

/// The card about moved profiles as either system makes it, for tests of cards.
#[cfg(any(test, browser_fixtures))]
#[doc(hidden)]
pub fn sample_rebind_question(root_path: &str, record_count: usize, windows: bool) -> Value {
    let prompt = if windows {
        windows_rebind_prompt(record_count)
    } else {
        cerebellum_permissions::consent_card::Phrase::AskToUseProfilesHere.into()
    };
    let scope = cerebellum_permissions::consent_card::Scope::new()
        .with("old_identity", json!({"digest": "a1b2c3"}))
        .with("new_identity", json!({"formula": 2, "inode": 42}))
        .with("generation", 7);
    profile_root_rebind_card(root_path, record_count, prompt, scope)
}

#[cfg(any(not(windows), test, browser_fixtures))]
#[doc(hidden)]
pub fn profile_root_rebind_question(root_path: &str, preview: &RebindReport) -> Value {
    profile_root_rebind_card(
        root_path,
        preview.record_count,
        cerebellum_permissions::consent_card::Phrase::AskToUseProfilesHere.into(),
        profile_root_rebind_scope(preview),
    )
}

#[cfg(windows)]
fn windows_profile_root_rebind_question(root_path: &str, preview: &ActiveRebindReport) -> Value {
    let facts_without_path = |pin: &crate::profile::WindowsDirectoryPin| json!({"volume_serial": pin.volume_serial, "file_id": pin.file_id, "creation_time": pin.creation_time});
    let scope = cerebellum_permissions::consent_card::Scope::new()
        .with("old_identity", facts_without_path(&preview.old_identity))
        .with("new_identity", facts_without_path(&preview.new_identity))
        .with("generation", preview.generation_before);
    profile_root_rebind_card(
        root_path,
        preview.record_count,
        windows_rebind_prompt(preview.record_count),
        scope,
    )
}

/// The registry transition an allowing answer applies only if it still holds:
/// the stored identity, the identity recorded in its place, and the registry
/// generation. The root's path is left out of both identities; the rest of
/// each is what the registry compares, and the reply already discloses them.
#[cfg(any(not(windows), test, browser_fixtures))]
fn profile_root_rebind_scope(
    preview: &RebindReport,
) -> cerebellum_permissions::consent_card::Scope {
    let facts_without_path = |facts: &crate::profile::RootIdentityFacts| {
        json!({
            "formula": facts.formula,
            "inode": facts.inode,
            "birth_time": facts.birth_time,
        })
    };
    let old_identity = match &preview.old_identity {
        crate::profile::ManagedRootIdentity::HashOnly(digest) => json!({ "digest": digest }),
        crate::profile::ManagedRootIdentity::Facts(facts) => facts_without_path(facts),
    };
    cerebellum_permissions::consent_card::Scope::new()
        .with("old_identity", old_identity)
        .with("new_identity", facts_without_path(&preview.new_identity))
        .with("generation", preview.generation_before)
}

/// Evidence is checked again before clearing; consent is not proof the browser exited.
#[doc(hidden)]
pub fn launch_recovery_clear_question(preview: &ClearPreview) -> Value {
    use cerebellum_permissions::consent_card::*;
    ConsentCard {
        title: Phrase::FixTheFonsoBrowser.into(),
        prompt: Phrase::AskToClearTheRecord.into(),
        target: Target {
            kind: TargetKind::Machine,
            label: Phrase::TheFonsoBrowserProfile.into(),
        },
        facts: vec![
            Fact::new(
                Phrase::BrowserLaunched,
                preview
                    .launched_at
                    .map_or(Phrase::TimeNotRecorded, |at| Phrase::LaunchedAt { at }),
            ),
            Fact::new(Phrase::Checked, clearance_checks(&preview.evidence)),
            Fact::new(Phrase::Why, Phrase::LastBrowserNotConfirmedClosed),
            Fact::new(Phrase::BeforeClearing, Phrase::ChecksRunAgain),
        ],
        grants: vec![ConsentOption::grant("clear", Phrase::ClearIt)],
        decline: ConsentOption::decline("keep", Phrase::KeepItLocked),
        expires_in: PHONE_CONSENT_DEADLINE,
        material_damage: true,
        late_execution: LateExecution::Execute,
        // Asked ahead: the management call replies consent_pending without
        // waiting for the answer, so no tool call is blocked on the person.
        urgency: Urgency::Normal,
        // An allowing answer clears exactly the launch-journal record with
        // this sequence number: the one launch of this profile that startup
        // recovery kept active.
        scope: Scope::new()
            .with("profile_uuid", preview.profile_uuid.as_str())
            .with("sequence", preview.sequence),
    }
    .render()
}

fn clearance_checks(
    evidence: &crate::launch_recovery::ProfileEvidence,
) -> cerebellum_permissions::consent_card::Phrase {
    use crate::launch_recovery::{ProcessReading, SingletonLockReading};
    use cerebellum_permissions::consent_card::words::{LockCheck, Phrase, ProgramCheck};
    Phrase::BrowserChecks {
        programs: match evidence.processes {
            ProcessReading::NoneNamesDirectory { .. } => ProgramCheck::NoneUsesIt,
            ProcessReading::NamedBy { .. } => ProgramCheck::OneUsesIt,
            ProcessReading::Unreadable => ProgramCheck::NotAllChecked,
        },
        lock: match evidence.singleton_lock {
            SingletonLockReading::Absent => LockCheck::Gone,
            SingletonLockReading::PidNotAlive { .. } => LockCheck::ClosedProgram,
            // The program is still running; it just isn't a browser, so the lock is stale.
            SingletonLockReading::PidNotABrowser { .. } => LockCheck::OtherProgram,
            SingletonLockReading::LiveBrowser { .. } => LockCheck::RunningBrowser,
            SingletonLockReading::OtherHost => LockCheck::OtherComputer,
            SingletonLockReading::Unreadable => LockCheck::Unreadable,
        },
    }
}

fn rebind_refusal_reply(refusal: RebindRefusal) -> Value {
    match refusal {
        RebindRefusal::RegistryMissing => json!({
            "outcome": "refused",
            "reason": "registry_missing",
            "remedy": "there is no browser profile registry to re-identify; launch once to mint one or restore the registry together with its profiles",
        }),
        RebindRefusal::MalformedRegistry => json!({
            "outcome": "refused",
            "reason": "malformed_registry",
            "remedy": "restore a parseable registry from backup; this operation will not rewrite malformed registry data",
        }),
        RebindRefusal::UnsupportedRegistrySchema => json!({
            "outcome": "refused",
            "reason": "unsupported_registry_schema",
            "remedy": "use a cerebellum build that supports the stored registry schema",
        }),
        RebindRefusal::IntegrityMismatch => json!({
            "outcome": "refused",
            "reason": "integrity_mismatch",
            "remedy": "restore the registry exactly as written; this operation will not heal an edited or swapped registry",
        }),
        RebindRefusal::AlreadyBound => json!({
            "outcome": "rebind_not_needed",
            "remedy": "the registry is already bound to the current browser root; no action is required",
        }),
        RebindRefusal::PossiblyManagedPath { unaccounted } => json!({
            "outcome": "refused",
            "reason": "possibly_managed_path",
            "unaccounted": unaccounted,
            "remedy": "the operator must move or account for these directories before the root can be re-identified; rebind_profile_root will never adopt them",
        }),
        #[cfg(windows)]
        RebindRefusal::ProfileDirectoryMismatch {
            missing,
            unaccounted,
            record_count,
        } => {
            let mut reply =
                rebind_refusal_reply(RebindRefusal::PossiblyManagedPath { unaccounted });
            reply["missing"] = json!(missing);
            reply["record_count"] = json!(record_count);
            reply
        }
        RebindRefusal::RootUnstable => json!({
            "outcome": "refused",
            "reason": "root_unstable",
            "remedy": "stop modifying or replacing the browser root, then retry the rebind preflight",
        }),
        RebindRefusal::BirthTimeUnavailable { root_path } => json!({
            "outcome": "refused",
            "reason": "birth_time_unavailable",
            "root_path": root_path.display().to_string(),
            "remedy": "the filesystem holding this browser root cannot report a directory birth time, so the root cannot be identified; move the browser root to a filesystem that reports birth time (APFS, ext4, btrfs, xfs)",
        }),
        RebindRefusal::Io(error) => json!({
            "outcome": "refused",
            "reason": "io",
            "detail": error.to_string(),
            "remedy": "restore filesystem access to the browser root and retry",
        }),
    }
}

impl PendingProfileRootRebind {
    #[doc(hidden)]
    pub fn subject(&self) -> String {
        #[cfg(not(windows))]
        return cerebellum_permissions::cingulate_client::subject::profile_reidentification(
            &self.conversation_key,
        );
        #[cfg(windows)]
        windows_rebind_pending::subject(self)
    }
}

fn new_profile_root_rebind_ask_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "browser-profile-root-rebind-consent-{}",
        NEXT.fetch_add(1, Ordering::Relaxed) + 1
    )
}

/// A local preflight/failure correlation token. The returned card id and the
/// module startup identifier are tracked separately when the question is filed.
fn new_launch_recovery_clear_ask_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "browser-launch-recovery-clear-{}",
        NEXT.fetch_add(1, Ordering::Relaxed) + 1
    )
}

mod existing_profiles;
#[cfg(any(test, browser_fixtures, windows))]
#[doc(hidden)]
pub const WINDOWS_REBIND_PENDING_FORMAT: cerebellum_core::format_floor::DurableFormat =
    cerebellum_core::format_floor::DurableFormat::new("windows-profile-root-rebind-pending", 1);
#[cfg(windows)]
#[doc(hidden)]
pub mod windows_rebind_pending;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearance_evidence_uses_plain_sentences_for_every_reading() {
        use crate::launch_recovery::{
            ProcessReading as P, ProfileEvidence, SingletonLockReading as L,
        };

        for (reading, expected) in [
            (
                P::NoneNamesDirectory { examined: 137 },
                "No running program is using the Fonso browser profile",
            ),
            (
                P::NamedBy { pid: 12345 },
                "A running program is using the Fonso browser profile",
            ),
            (
                P::Unreadable,
                "The running programs could not all be checked",
            ),
        ] {
            let evidence = ProfileEvidence {
                processes: reading,
                singleton_lock: L::Absent,
            };
            assert_eq!(
                clearance_checks(&evidence).english(),
                format!("{expected}; The browser's lock file is gone")
            );
        }
        for (reading, expected) in [
            (L::Absent, "The browser's lock file is gone"),
            (
                L::PidNotAlive { pid: 12345 },
                "The browser's lock points to a program that has closed",
            ),
            (
                L::PidNotABrowser { pid: 12345 },
                "The browser's lock points to a program that isn't a browser",
            ),
            (
                L::LiveBrowser { pid: 12345 },
                "The browser's lock points to a running browser",
            ),
            (
                L::OtherHost,
                "The browser's lock was created on another computer",
            ),
            (L::Unreadable, "The browser's lock could not be read"),
        ] {
            let evidence = ProfileEvidence {
                processes: P::NoneNamesDirectory { examined: 137 },
                singleton_lock: reading,
            };
            assert_eq!(
                clearance_checks(&evidence).english(),
                format!("No running program is using the Fonso browser profile; {expected}")
            );
        }
    }

    /// Agents call the flat `browser_use` tool: no agent tool is named
    /// `browser.<x>`. Every rebind refusal they can read must therefore name
    /// the operation in plain words instead of the granular capability id.
    #[test]
    fn every_rebind_refusal_remedy_names_no_granular_browser_id() {
        fn has_granular_id(remedy: &str) -> bool {
            let mut rest = remedy;
            while let Some(at) = rest.find("browser.") {
                rest = &rest[at + "browser.".len()..];
                if rest
                    .chars()
                    .next()
                    .is_some_and(|next| next.is_ascii_lowercase())
                {
                    return true;
                }
            }
            false
        }

        // One refusal per variant; the match in `rebind_refusal_reply` has no
        // catch-all, so a new variant does not compile until it is answered
        // there, and this list then refuses to pass until it is sampled here.
        let refusals = [
            RebindRefusal::RegistryMissing,
            RebindRefusal::MalformedRegistry,
            RebindRefusal::UnsupportedRegistrySchema,
            RebindRefusal::IntegrityMismatch,
            RebindRefusal::AlreadyBound,
            RebindRefusal::PossiblyManagedPath {
                unaccounted: vec!["profiles/alien".to_string()],
            },
            RebindRefusal::RootUnstable,
            RebindRefusal::BirthTimeUnavailable {
                root_path: std::path::PathBuf::from("/example/root"),
            },
            RebindRefusal::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "probe",
            )),
        ];
        let mut checked = 0;
        for refusal in refusals {
            let reply = rebind_refusal_reply(refusal);
            if let Some(remedy) = reply.get("remedy").and_then(Value::as_str) {
                assert!(
                    !has_granular_id(remedy),
                    "{reply}: the remedy names a granular browser id no agent tool provides"
                );
                checked += 1;
            }
        }
        assert!(checked > 5, "only {checked} remedies scanned");
    }
}
