//! In-memory recording and lookup. The file format is chosen only by the writer.

use super::format::{SessionMarks, Sessions};
use super::*;
use subc_protocol::scope::ScopeStamp;
use subc_protocol::Principal;

impl SessionKey {
    pub(super) fn from_stamp(stamp: &ScopeStamp) -> Option<Self> {
        Self::new(&stamp.owner, &stamp.scope_ref, stamp.scope_epoch)
    }

    pub(super) fn new(owner: &Principal, scope_ref: &str, scope_epoch: u64) -> Option<Self> {
        let Principal::Reserved { module_id } = owner else {
            return None;
        };
        (!module_id.is_empty() && !scope_ref.is_empty()).then(|| Self {
            owner: module_id.clone(),
            scope_ref: scope_ref.to_owned(),
            scope_epoch,
        })
    }

    pub(super) fn matches(&self, stamp: &ScopeStamp) -> bool {
        matches!(&stamp.owner, Principal::Reserved { module_id } if *module_id == self.owner)
            && stamp.scope_ref == self.scope_ref
            && stamp.scope_epoch == self.scope_epoch
    }

    fn renamed(&self) -> Option<Self> {
        let other = match self.owner.as_str() {
            "prefrontal" => "prefrontal-core",
            "prefrontal-core" => "prefrontal",
            _ => return None,
        };
        Some(Self {
            owner: other.into(),
            ..self.clone()
        })
    }
}

impl Sessions {
    fn rows(&self, retention: Retention) -> &BTreeMap<SessionKey, SessionMarks> {
        match retention {
            Retention::Head => &self.heads,
            Retention::Run => &self.runs,
        }
    }

    fn rows_mut(&mut self, retention: Retention) -> &mut BTreeMap<SessionKey, SessionMarks> {
        match retention {
            Retention::Head => &mut self.heads,
            Retention::Run => &mut self.runs,
        }
    }

    fn at(&self, key: &SessionKey) -> impl Iterator<Item = &SessionMarks> {
        self.heads.get(key).into_iter().chain(self.runs.get(key))
    }
}

#[derive(Default)]
struct Hits {
    concrete: BTreeSet<Source>,
    transferable_veto: bool,
    rename_veto: bool,
}

impl Document {
    fn hits(&self, key: &SessionKey, agent: &str) -> Hits {
        let mut hits = Hits {
            transferable_veto: self.legacy_hit(&key.scope_ref),
            rename_veto: key
                .renamed()
                .is_some_and(|alias| self.sessions.at(&alias).next().is_some()),
            ..Hits::default()
        };
        for row in self.sessions.at(key) {
            hits.transferable_veto |= !row.vetoes.is_empty();
            for (&source, mark) in &row.marks {
                if mark.agent() == Some(agent) {
                    hits.concrete.insert(source);
                } else {
                    hits.transferable_veto = true;
                }
            }
        }
        hits
    }
}

pub(super) fn closed_answer() -> Value {
    json!({"private_content":true,"sources":SOURCES})
}

fn write_due(saved: Option<&Mark>, current: &Mark, retention: Retention, now: u64) -> bool {
    // A repeat refreshes memory immediately. Only a new mark, changed
    // attribution or an hour-old saved run mark needs to wait for the disk.
    saved.is_none_or(|saved| {
        saved.agent() != current.agent()
            || retention == Retention::Run && now.saturating_sub(saved.time()) >= REFRESH_MS
    })
}

impl State {
    pub(super) fn schedule_write(&mut self) -> u64 {
        self.unpersisted = true;
        self.write_generation += 1;
        self.failures
    }

    fn write_if_needed(&mut self, durable: bool, needed: bool) -> Option<u64> {
        (durable && (needed || self.write_failed || self.marker_missing || self.load_failed))
            .then(|| self.schedule_write())
    }

    fn record_exact(
        &mut self,
        key: &SessionKey,
        retention: Retention,
        sources: impl IntoIterator<Item = Source>,
        mark: &Mark,
    ) -> bool {
        let saved = self.persisted.sessions.rows(retention).get(key);
        let row = self
            .document
            .sessions
            .rows_mut(retention)
            .entry(key.clone())
            .or_default();
        let mut needed = false;
        for source in sources {
            if source == Source::Unattributed {
                let agent = mark.agent().map(str::to_owned);
                let veto = row
                    .vetoes
                    .entry(agent.clone())
                    .or_insert_with(|| mark.clone());
                if mark.time() > veto.time() {
                    *veto = mark.clone();
                }
                needed |= write_due(
                    saved.and_then(|row| row.vetoes.get(&agent)),
                    veto,
                    retention,
                    mark.time(),
                );
            } else {
                merge_mark(&mut row.marks, source, mark);
                needed |= write_due(
                    saved.and_then(|row| row.marks.get(&source)),
                    &row.marks[&source],
                    retention,
                    mark.time(),
                );
            }
            if source == Source::Unattributed || mark.agent().is_some() {
                self.document.version = self.document.version.max(3);
            }
        }
        needed
    }

    fn exact_answer(&self, agent: &str, now: u64, child: Hits, parent: Hits) -> Value {
        let imported = self.document.agents.get(agent);
        if self.fails_closed(now)
            || child.transferable_veto
            || child.rename_veto
            || parent.transferable_veto
            || parent.rename_veto
            || imported.is_some_and(|marks| marks.contains(&Source::Unattributed))
        {
            return closed_answer();
        }
        let mut sources = child.concrete;
        sources.extend(parent.concrete);
        sources.extend(imported.into_iter().flatten());
        json!({"private_content": !sources.is_empty(), "sources": sources})
    }
}

impl PrivateContent {
    pub(super) fn record_exact(
        &self,
        key: &SessionKey,
        retention: Retention,
        sources: &[Source],
        now: u64,
        agent: Option<&str>,
    ) -> Option<u64> {
        let mut state = self.state.lock().unwrap();
        prune(&mut state.document, now);
        let needed = state.record_exact(
            key,
            retention,
            sources.iter().copied(),
            &Mark::new(now, agent),
        );
        state.write_if_needed(self.path.is_some(), needed)
    }

    pub(super) fn record_legacy(
        &self,
        scope: &str,
        retention: Retention,
        sources: &[Source],
        now: u64,
        agent: Option<&str>,
    ) -> Option<u64> {
        let mut state = self.state.lock().unwrap();
        if scope.is_empty() {
            state.keyless = true;
            return None;
        }
        prune(&mut state.document, now);
        let incoming = Mark::new(now, agent);
        let state = &mut *state;
        if incoming.agent().is_some() || sources.contains(&Source::Unattributed) {
            state.document.version = state.document.version.max(3);
        }
        let saved = state.persisted.marks(retention).get(scope);
        let row = state
            .document
            .marks_mut(retention)
            .entry(scope.to_owned())
            .or_default();
        let mut needed = false;
        for &source in sources {
            merge_mark(row, source, &incoming);
            needed |= write_due(
                saved.and_then(|row| row.get(&source)),
                &row[&source],
                retention,
                now,
            );
        }
        state.write_if_needed(self.path.is_some(), needed)
    }

    /// The caller prevents epoch changes and route updates until this read
    /// and any resulting head mutation are complete.
    pub(super) fn read_exact(
        &self,
        child: &SessionKey,
        parent: Option<&SessionKey>,
        agent: &str,
        now: u64,
    ) -> (Value, Option<u64>) {
        let mut state = self.state.lock().unwrap();
        prune(&mut state.document, now);
        let child_hits = state.document.hits(child, agent);
        let mut pending = None;
        let parent_hits = parent.map_or_else(Hits::default, |parent| {
            if child_hits.transferable_veto || !child_hits.concrete.is_empty() {
                let carry = child_hits
                    .concrete
                    .iter()
                    .copied()
                    .chain(child_hits.transferable_veto.then_some(Source::Unattributed));
                let needed = state.record_exact(
                    parent,
                    Retention::Head,
                    carry,
                    &Mark::new(now, Some(agent)),
                );
                pending = state.write_if_needed(self.path.is_some(), needed);
            }
            state.document.hits(parent, agent)
        });
        (
            state.exact_answer(agent, now, child_hits, parent_hits),
            pending,
        )
    }

    #[cfg(test)]
    pub(crate) fn answer_exact_at(&self, stamp: &ScopeStamp, now: u64) -> Value {
        self.read_exact(
            &SessionKey::from_stamp(stamp).unwrap(),
            None,
            stamp.attributes.agent_id.as_deref().unwrap(),
            now,
        )
        .0
    }

    #[cfg(test)]
    pub(crate) async fn mark_exact_at(
        self: &Arc<Self>,
        stamp: &ScopeStamp,
        retention: Retention,
        source: Source,
        now: u64,
    ) {
        if let Some(failures) = self.record_exact(
            &SessionKey::from_stamp(stamp).unwrap(),
            retention,
            &[source],
            now,
            stamp.attributes.agent_id.as_deref(),
        ) {
            self.write(failures, now).await;
        }
    }
}
