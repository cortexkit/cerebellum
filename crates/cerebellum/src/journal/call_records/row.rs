use std::borrow::Borrow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::ops::{Deref, DerefMut};

use super::*;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Key(pub(super) Word, pub(super) Arc<str>);

impl From<(&str, &str)> for Key {
    fn from((principal, call_key): (&str, &str)) -> Self {
        Self(principal.into(), call_key.into())
    }
}

// Borrow a pair of request strings when checking the table. The trait object
// lets either the stored key or a pair on the stack supply the same exact strings.
pub(super) trait KeyParts {
    fn parts(&self) -> (&str, &str);
}

impl KeyParts for (&str, &str) {
    fn parts(&self) -> (&str, &str) {
        *self
    }
}

impl KeyParts for Key {
    fn parts(&self) -> (&str, &str) {
        (&self.0, &self.1)
    }
}

impl Eq for dyn KeyParts + '_ {}

impl PartialEq for dyn KeyParts + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.parts() == other.parts()
    }
}

impl Hash for dyn KeyParts + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl Hash for Key {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.parts().hash(state);
    }
}

impl<'a> Borrow<dyn KeyParts + 'a> for Key {
    fn borrow(&self) -> &(dyn KeyParts + 'a) {
        self
    }
}

/// A thin pointer to text shared by the rows of one process.
#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct Word(Arc<String>);

impl Deref for Word {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for Word {
    fn borrow(&self) -> &str {
        self
    }
}

impl From<String> for Word {
    fn from(value: String) -> Self {
        Self(Arc::new(value))
    }
}

impl From<&str> for Word {
    fn from(value: &str) -> Self {
        value.to_owned().into()
    }
}

#[derive(Debug)]
pub(super) struct ExactScope(pub(super) ScopeIdentity);

impl PartialEq for ExactScope {
    fn eq(&self, other: &Self) -> bool {
        (&self.0.owner, &self.0.reference, self.0.scope_epoch)
            == (&other.0.owner, &other.0.reference, other.0.scope_epoch)
    }
}

impl Eq for ExactScope {}

impl Hash for ExactScope {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (&self.0.owner, &self.0.reference, self.0.scope_epoch).hash(state);
    }
}

#[derive(Debug, Default)]
pub(super) struct Shared {
    words: HashSet<Word>,
    scopes: HashSet<Arc<ExactScope>>,
    actions: HashSet<Arc<ReplayAction>>,
}

impl Shared {
    pub(super) fn word(&mut self, value: String) -> Word {
        if let Some(word) = self.words.get(value.as_str()) {
            return word.clone();
        }
        let word = Word::from(value);
        self.words.insert(word.clone());
        word
    }

    fn scope(&mut self, scope: ScopeIdentity) -> Arc<ExactScope> {
        // Authorization compares aliases, but serialization must keep the
        // exact owner spelling from each row.
        let scope = ExactScope(scope);
        if let Some(known) = self.scopes.get(&scope) {
            return known.clone();
        }
        let scope = Arc::new(scope);
        self.scopes.insert(scope.clone());
        scope
    }

    pub(super) fn prune(&mut self) {
        self.words.retain(|word| Arc::strong_count(&word.0) > 1);
        self.scopes.retain(|scope| Arc::strong_count(scope) > 1);
        self.actions.retain(|action| Arc::strong_count(action) > 1);
    }
}

/// In-memory form only. The key belongs to the table and the durable wire
/// fields are restored through CallRecord when a row is written.
#[derive(Debug)]
pub(super) struct Row {
    scope: Option<Arc<ExactScope>>,
    pub(super) state: CallState,
    outcome: Option<Word>,
    refusal_reason: Option<Word>,
    effect_status: Option<Word>,
    posts_returned: u64,
    has_posts_returned: bool,
    origin: Option<Box<CallOriginRecord>>,
    pub(super) started_at_ms: u64,
    settled_at_ms: u64,
    settled: bool,
    pub(super) handoff: Option<Box<HeldHandoff>>,
}

impl Row {
    pub(super) fn from_record(record: CallRecord, shared: &mut Shared) -> Self {
        Self {
            scope: record.scope.map(|scope| shared.scope(scope)),
            state: record.state,
            outcome: record.outcome.map(|word| shared.word(word)),
            refusal_reason: record.refusal_reason.map(|word| shared.word(word)),
            effect_status: record.effect_status.map(|word| shared.word(word)),
            posts_returned: record.posts_returned.unwrap_or_default(),
            has_posts_returned: record.posts_returned.is_some(),
            origin: (!record.origin.is_absent()).then(|| Box::new(record.origin)),
            started_at_ms: record.started_at_ms,
            settled_at_ms: record.settled_at_ms.unwrap_or_default(),
            settled: record.settled_at_ms.is_some(),
            handoff: record.handoff.map(Box::new),
        }
    }

    pub(super) fn to_record(&self, key: &Key) -> CallRecord {
        CallRecord {
            principal: key.0.to_string(),
            call_key: key.1.to_string(),
            scope: self.scope().cloned(),
            state: self.state,
            outcome: self.outcome(),
            refusal_reason: self.refusal_reason(),
            effect_status: self.effect_status.as_deref().map(str::to_owned),
            posts_returned: self.has_posts_returned.then_some(self.posts_returned),
            origin: self.origin.as_deref().cloned().unwrap_or_default(),
            started_at_ms: self.started_at_ms,
            settled_at_ms: self.settled_at_ms(),
            handoff: self.handoff.as_deref().cloned(),
        }
    }

    pub(super) fn scope(&self) -> Option<&ScopeIdentity> {
        self.scope.as_ref().map(|scope| &scope.0)
    }

    pub(super) fn outcome(&self) -> Option<String> {
        self.outcome_text().map(str::to_owned)
    }

    pub(super) fn outcome_text(&self) -> Option<&str> {
        self.outcome.as_deref()
    }

    pub(super) fn refusal_reason(&self) -> Option<String> {
        self.refusal_reason.as_deref().map(str::to_owned)
    }

    pub(super) fn last_written_ms(&self) -> u64 {
        self.settled_at_ms().unwrap_or(self.started_at_ms)
    }

    pub(super) fn settled_at_ms(&self) -> Option<u64> {
        self.settled.then_some(self.settled_at_ms)
    }

    pub(super) fn settle_at(&mut self, now_ms: u64) {
        self.settled_at_ms = now_ms;
        self.settled = true;
    }

    pub(super) fn apply_settlement(
        &mut self,
        settlement: &mut Settlement,
        now_ms: u64,
        shared: &mut Shared,
    ) {
        self.state = settlement.state;
        self.outcome = settlement.outcome.take().map(|word| shared.word(word));
        self.refusal_reason = settlement
            .refusal_reason
            .take()
            .map(|word| shared.word(word));
        self.effect_status = settlement
            .effect_status
            .take()
            .map(|word| shared.word(word));
        self.posts_returned = settlement.posts_returned.unwrap_or_default();
        self.has_posts_returned = settlement.posts_returned.is_some();
        self.settle_at(now_ms);
    }
}

#[derive(Debug)]
pub(super) struct LocalTool {
    pub(super) name: Option<Word>,
    pub(super) agent: Option<Word>,
    pub(super) action: Arc<ReplayAction>,
}

impl LocalTool {
    pub(super) fn new(tool: ReplayTool, shared: &mut Shared) -> Self {
        let action = shared
            .actions
            .get(&tool.action)
            .cloned()
            .unwrap_or_else(|| {
                let action = Arc::new(tool.action);
                shared.actions.insert(action.clone());
                action
            });
        Self {
            name: tool.name.map(|word| shared.word(word)),
            agent: tool.agent.map(|word| shared.word(word)),
            action,
        }
    }

    pub(super) fn runs_under_grant(&self) -> bool {
        crate::ability_use::runs_under_grant(self.name.as_deref())
    }
}

/// Process-local data only. Ordinary calls need one box; a held browser
/// request has large bind facts that only the calls holding one allocate.
#[derive(Debug)]
pub(super) struct Local {
    pub(super) replay_tool: Option<LocalTool>,
    pub(super) ability_grant: Option<Box<KeptGrant>>,
    pub(super) mail_admission: Option<MailAdmission>,
    pub(super) mail_reply_policy: Option<Box<MailReplyPolicy>>,
    pub(super) ability_withheld: bool,
    pub(super) browser_resume: Option<Box<BrowserResume>>,
    pub(super) browser_hold: Option<Box<BrowserHold>>,
    pub(super) resumed_result: bool,
    pub(super) consent_ended: bool,
    // Captures can start depositing after their held reply. On restart a
    // pending capture becomes handoff_interrupted, without a dispatch mark.
    pub(super) held_dispatched: bool,
    pub(super) conversation_key: Option<Word>,
    pub(super) ask_id: Option<String>,
    // Cancel detached the card. Do not persist it: a restart before the
    // matching Stop can leave the card open like any other detach.
    pub(super) cancelled_wait: Option<String>,
    pub(super) reply: Option<CachedReply>,
    pub(super) reply_bytes: usize,
    pub(super) cached_at: Option<Instant>,
}

impl Local {
    const EMPTY: Self = Self {
        replay_tool: None,
        ability_grant: None,
        mail_admission: None,
        mail_reply_policy: None,
        ability_withheld: false,
        browser_resume: None,
        browser_hold: None,
        resumed_result: false,
        consent_ended: false,
        held_dispatched: false,
        conversation_key: None,
        ask_id: None,
        cancelled_wait: None,
        reply: None,
        reply_bytes: 0,
        cached_at: None,
    };

    pub(super) fn mail(&self) -> Option<&RecordedMail> {
        self.mail_admission.as_ref()?.get()
    }

    pub(super) fn is_conversation(&self, conversation: &str) -> bool {
        self.conversation_key.as_deref().unwrap_or_default() == conversation
    }

    pub(super) fn discard_if_unused(&self) -> bool {
        self.replay_tool.is_none()
            && self.mail_admission.is_none()
            && self.conversation_key.is_none()
            && self.browser_hold.is_none()
            && self.browser_resume.is_none()
            && !self.resumed_result
            && !self.consent_ended
            && !self.held_dispatched
            && self.ask_id.is_none()
            && self.cancelled_wait.is_none()
            && self.reply.is_none()
    }
}

impl Default for Local {
    fn default() -> Self {
        Self::EMPTY
    }
}

#[derive(Debug)]
pub(super) struct Entry {
    pub(super) record: Row,
    local: Option<Box<Local>>,
    pub(super) late_seq: Option<std::num::NonZeroU64>,
}

impl Entry {
    pub(super) fn new(record: Row, local: Option<Box<Local>>) -> Self {
        Self {
            record,
            local,
            late_seq: None,
        }
    }

    pub(super) fn local_mut(&mut self) -> &mut Local {
        self.local.get_or_insert_with(Default::default)
    }

    pub(super) fn compact_local(&mut self) {
        let Some(local) = self.local.as_deref_mut() else {
            return;
        };
        if self.record.state != CallState::Started && local.mail().is_none() {
            local.mail_admission = None;
        }
        if local.discard_if_unused() {
            self.local = None;
        }
    }
}

impl Deref for Entry {
    type Target = Local;

    fn deref(&self) -> &Local {
        static EMPTY: Local = Local::EMPTY;
        self.local.as_deref().unwrap_or(&EMPTY)
    }
}

impl DerefMut for Entry {
    fn deref_mut(&mut self) -> &mut Local {
        self.local_mut()
    }
}
