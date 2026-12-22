//! Marks for personal-store reads made by builds that did not mark them.
//!
//! Every read of a calendar, reminders, contacts, mail or messages store
//! leaves an `ability.store_read` line in the browser journal. Builds from
//! before the private-content rule covered those stores sent the answer
//! without marking the session, so its content would never count as private.
//! At startup this module marks the sessions such lines name.
//!
//! A line needs marks when it has no `session_marked` field, which this build
//! and later ones write on every line, and comes after the last
//! [`MARKED`] line. That line is added only once the marks are on disk. A
//! crash before then repeats the work, a second start finds nothing left, and
//! lines an older build adds after a rollback come after the line and are
//! found again. Marks the person removes by deleting the marks file stay
//! removed, because the lines behind them are already accounted for.
//!
//! Reads whose lines have been rotated out of the journal or purged from it
//! can't be marked.
//!
//! Until the work is done, and for as long as the journal can't be read,
//! every query answers marked: an unread line could name any session.

use std::collections::BTreeSet;

use cerebellum_core::identity::{flow_conversation_session, runner_conversation_session};

use super::*;
use crate::journal::{
    GoverningObservation, GrantDecision, JournalEntry, JournalIdentity, Phase, SessionKind,
    FORMAT_VERSION,
};

/// The journal event of one personal-store read.
pub(crate) const STORE_READ: &str = "ability.store_read";
/// The journal event saying that every earlier read has been marked.
pub(crate) const MARKED: &str = "ability.earlier_reads_marked";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Progress {
    /// Not finished yet, or its marks could not be written.
    Pending,
    /// The journal could not be read at the last attempt.
    Unreadable,
    Done,
}

/// What one journal line proves about who received the store's answer.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Reader {
    /// A head session a runner carried.
    Head { session: SessionKey, agent: String },
    /// An automation's session. Its mark expires like any other automation
    /// mark; the line has no time, so the day counts from now.
    Flow { session: SessionKey, agent: String },
    /// Only the agent is known. The conversation label of a call relayed by
    /// Prefrontal does not prove a session, and a worker's call carries one
    /// too, so all of the agent's sessions count as having read it.
    Agent(String),
}

/// The unmarked store reads in a journal export, or an error when a line that
/// mentions one can't be decoded.
fn unmarked(export: &str) -> Result<BTreeSet<Reader>, serde_json::Error> {
    let mut found = BTreeSet::new();
    for line in export.lines() {
        // Most lines are browser actions. Decode only possible matches.
        if !line.contains(STORE_READ) && !line.contains(MARKED) {
            continue;
        }
        let entry: Value = serde_json::from_str(line)?;
        let detail = &entry["detail"];
        if detail["event"] == MARKED {
            found.clear();
            continue;
        }
        // Any other text outcome is a refusal or a stop: no store data left.
        let answered = detail["outcome"]
            .as_str()
            .is_none_or(|outcome| outcome == "ok");
        if detail["event"] != STORE_READ || detail["session_marked"] == true || !answered {
            continue;
        }
        found.extend(reader(&entry["identity"]));
    }
    Ok(found)
}

/// `None` when the line names neither a session nor an agent. Queries for a
/// session without an agent always answer marked, so it needs no mark.
fn reader(identity: &Value) -> Option<Reader> {
    let text = |field: &str| identity[field].as_str().unwrap_or_default();
    let (principal, key) = (text("principal"), text("conversation_key"));
    let agent = text("agent_project_id").to_owned();
    // Prefrontal's own calls carry a label it chose, whatever it looks like.
    // Every other caller's key was derived from the daemon's scope stamp.
    if principal != "reserved:prefrontal" {
        if let Some((scope_ref, scope_epoch)) = runner_conversation_session(key) {
            let session = SessionKey {
                owner: cerebellum_core::principal::SESSION_CALLER_MODULE_ID.to_owned(),
                scope_ref: scope_ref.to_owned(),
                scope_epoch,
            };
            return Some(Reader::Head { session, agent });
        }
        if let Some((owner, scope_ref, scope_epoch)) = flow_conversation_session(key) {
            let session = SessionKey {
                owner: owner.to_owned(),
                scope_ref: scope_ref.to_owned(),
                scope_epoch,
            };
            return Some(Reader::Flow { session, agent });
        }
    }
    (!agent.is_empty()).then_some(Reader::Agent(agent))
}

/// Marks the earlier reads if that has not been done. Safe to call at any
/// time and to abandon at any point: unfinished work is found again.
pub(crate) async fn settle(planes: &Planes) {
    let marks = &planes.private_content;
    if marks.earlier_reads() == Progress::Done {
        return;
    }
    let _turn = marks.earlier_reads_turn.lock().await;
    if marks.earlier_reads() == Progress::Done {
        return;
    }
    let export = planes
        .browser
        .with_ability_journal(|store| Ok(store.map(|store| store.export())))
        .await;
    let Some(found) = export
        .ok()
        .and_then(|export| unmarked(&export.unwrap_or_default()).ok())
    else {
        marks.set_earlier_reads(Progress::Unreadable);
        return;
    };
    if !found.is_empty() {
        let now = marks.delivery_now();
        if let Some(failures) = marks.record_earlier(&found, now) {
            if !marks.write(failures, now).await {
                marks.set_earlier_reads(Progress::Pending);
                return;
            }
        }
        // If this fails, the marks still hold and the next start only repeats
        // the work.
        let _ = planes
            .browser
            .with_ability_journal(|store| {
                store.map_or(Ok(()), |store| store.commit_policy_event(marked_line()))
            })
            .await;
    }
    marks.set_earlier_reads(Progress::Done);
}

fn marked_line() -> JournalEntry {
    JournalEntry {
        format_version: FORMAT_VERSION.into(),
        sequence: 0,
        phase: Phase::PolicyEvent,
        // The module's own bookkeeping, made in no conversation.
        identity: JournalIdentity {
            principal: "first_party".into(),
            conversation_key: String::new(),
            agent_project_id: String::new(),
            session_kind: SessionKind::Primary,
            profile_uuid: None,
            profile_name: None,
            origin: Default::default(),
            witness: Default::default(),
        },
        capability: None,
        intent_redacted: None,
        requested_severity: None,
        effective_severity: None,
        grant_decision: GrantDecision::not_reached(),
        governing_observation: GoverningObservation::observation_not_required(),
        action: None,
        locator: None,
        snapshot_ids: Vec::new(),
        outcome: None,
        payload: None,
        detail: Some(json!({ "event": MARKED })),
    }
}

impl PrivateContent {
    /// Answer every query marked until [`settle`] has read the journal.
    pub(crate) fn expect_earlier_reads(&self) {
        self.set_earlier_reads(Progress::Pending);
    }

    fn earlier_reads(&self) -> Progress {
        self.state.lock().unwrap().earlier_reads
    }

    fn set_earlier_reads(&self, progress: Progress) {
        self.state.lock().unwrap().earlier_reads = progress;
    }

    /// Records the marks in memory. Returns the failure count to write
    /// against, `None` when this store has no file.
    fn record_earlier(&self, found: &BTreeSet<Reader>, now: u64) -> Option<u64> {
        let mut state = self.state.lock().unwrap();
        prune(&mut state.document, now);
        for reader in found {
            let (session, retention, agent) = match reader {
                Reader::Head { session, agent } => (session, Retention::Head, agent),
                Reader::Flow { session, agent } => (session, Retention::Run, agent),
                Reader::Agent(agent) => {
                    let document = &mut state.document;
                    document.version = document.version.max(3);
                    let labels = document.agents.entry(agent.clone()).or_default();
                    labels.insert(Source::DesktopApp);
                    continue;
                }
            };
            let mark = Mark::new(now, Some(agent));
            state.record_exact(session, retention, [Source::DesktopApp], &mark);
        }
        // Always write: a mark already in memory may not be on disk yet.
        self.path.is_some().then(|| state.schedule_write())
    }
}

#[cfg(test)]
mod tests;
