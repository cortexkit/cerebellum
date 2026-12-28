//! Apply the answers to approval cards that come after the call that asked.
//!
//! [`own_cards`] reads the answers to all of this module's cards as soon as they
//! are there, if Approvals offers that. With an older Approvals each session's
//! calls read the answers to that session's own cards, as below.
//!
//! Each flow owns its pending records and elects the caller that stores the
//! effect. The drain shares that election through a per-kind adapter, rather
//! than keeping a second pending map that could let two callers act.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::cingulate_client::card::CardKind;
use crate::cingulate_client::desk::{
    AbilityAnswers, Apply, ApplyFailed, ConsentDesk, DeskSession, DrainReport, Enclosures, Ending,
    RaisedCard, RegistryStore,
};
use crate::cingulate_client::live_call::{LiveCall, NotLive, SessionKey};
use crate::cingulate_client::route::{BoxFuture, CallError, CingulateOpener, CingulateRoute};
use crate::cingulate_client::wire::Record;
use crate::fleet_permissions::Enclosed;
use crate::journal::call_records::CallRecords;
use crate::{AcceptedBindFacts, BoundRoute, Frame, Planes};

pub(crate) mod arrivals;
pub(crate) mod own_cards;

/// An elected settlement, whose completion cannot be announced until the desk
/// has finished recording any single-use approval and its applied mark.
pub struct AppliedSettlement {
    pub effect: Apply,
    pub completion: Option<Arc<tokio::sync::watch::Sender<bool>>>,
}

/// A flow's pending-record lookup and settlement election.
///
/// `apply` removes the pending record under the flow's lock, releases that lock,
/// and stores the effect before returning. Only the elected caller returns the
/// record's completion sender; losers leave it to the winner to fire. Holders
/// subscribe to that same watch before awaiting Cingulate. `has_pending` must
/// include a settlement still being stored by a holder; `apply` returns
/// `ApplyFailed` in that case, so the drain cannot ack before the holder's write.
pub trait ConsentEffects: Send + Sync {
    fn has_pending(&self, card: &RaisedCard) -> bool;

    /// Put the record of a card together again from what was saved with it, after a
    /// restart for example. Returns whether there is one now. Without one no answer to
    /// the card can count, and the card is taken back.
    fn restore(&self, _card: &RaisedCard) -> bool {
        false
    }
    #[cfg(windows)]
    fn check_remote_pending(&self, _card: &RaisedCard) -> bool {
        false
    }
    #[cfg(windows)]
    fn discard_pending(&self, _card: &RaisedCard) {}
    fn apply(
        &self,
        card: &RaisedCard,
        record: &Record,
        ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed>;
    /// Take in a signed permission that came with the answer and write down in the
    /// record what became of it. Called before [`Self::apply`], also when no pending
    /// record is left. `waits` says whether a call still waits for this answer.
    fn take_in<'a>(
        &'a self,
        _card: &'a RaisedCard,
        _record: &'a mut Record,
        _waits: bool,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

/// The signed permissions of one pass over the answers feed.
struct Pass<'a> {
    effects: &'a HashMap<CardKind, Arc<dyn ConsentEffects>>,
    desk: &'a ConsentDesk,
    calls: Option<&'a CallRecords>,
}

impl Enclosures for Pass<'_> {
    fn take_in<'a>(&'a self, card: &'a RaisedCard, record: &'a mut Record) -> BoxFuture<'a, ()> {
        let id = &card.elicitation_id;
        let waits =
            self.desk.waited_on(id) || self.calls.is_some_and(|calls| calls.holds_consent(id));
        match self.effects.get(&card.kind) {
            Some(adapter) => adapter.take_in(card, record, waits),
            None => Box::pin(async {}),
        }
    }
}

/// Late login answers need no memory-only pending record: the desk records the
/// approval under the durable subject so a retry can take it exactly once.
struct SingleUseEffects;

impl ConsentEffects for SingleUseEffects {
    fn has_pending(&self, _card: &RaisedCard) -> bool {
        true
    }

    fn apply(
        &self,
        _card: &RaisedCard,
        _record: &Record,
        _ending: &Ending,
    ) -> Result<AppliedSettlement, ApplyFailed> {
        Ok(AppliedSettlement {
            effect: Apply::Applied,
            completion: None,
        })
    }
}

/// Shared by every route and clone of a plane. The desk serializes drains with
/// consent creation so an answer cannot overtake a held call's custody write.
pub struct ConsentDrain {
    effects: Mutex<HashMap<CardKind, Arc<dyn ConsentEffects>>>,
    own: own_cards::Reader,
    pub(crate) history: crate::removal_reports::Reports,
}

impl Default for ConsentDrain {
    fn default() -> Self {
        let login: Arc<dyn ConsentEffects> = Arc::new(SingleUseEffects);
        Self {
            effects: Mutex::new(HashMap::from([
                (CardKind::LoginImport, Arc::clone(&login)),
                (CardKind::LoginCapture, login),
            ])),
            own: own_cards::Reader::default(),
            history: Default::default(),
        }
    }
}

impl ConsentDrain {
    pub(crate) fn production() -> Self {
        Self {
            history: crate::removal_reports::Reports::production(),
            ..Self::default()
        }
    }

    /// Register the flow's adapter before it can raise cards of this kind.
    /// Unregistered kinds are left unapplied and unacknowledged, so a flow wired
    /// later can still receive their answers.
    pub fn register(&self, kind: CardKind, effects: Arc<dyn ConsentEffects>) {
        self.effects.lock().unwrap().insert(kind, effects);
    }

    /// Sweep lost memory-only records before reading the feed, then apply and
    /// acknowledge answers. The session lock covers the entire pass, including
    /// the registry check, so a waiting call opens no second route after a winner.
    pub async fn run(&self, desk: &ConsentDesk, live: &LiveCall) -> Result<DrainReport, Ending> {
        self.run_recording(desk, live, None).await
    }

    pub(crate) async fn run_recording(
        &self,
        desk: &ConsentDesk,
        live: &LiveCall,
        calls: Option<&CallRecords>,
    ) -> Result<DrainReport, Ending> {
        self.run_with_ability(desk, live, calls, None).await
    }

    pub(crate) async fn run_with_ability(
        &self,
        desk: &ConsentDesk,
        live: &LiveCall,
        calls: Option<&CallRecords>,
        ability: Option<&dyn AbilityAnswers>,
    ) -> Result<DrainReport, Ending> {
        self.history.look();
        if desk.reads_own_cards() && has_work(desk, live, calls, ability.is_some()) {
            // Approvals can have gone back a version. Then this session reads for
            // itself, below.
            if let Some(report) = Box::pin(self.run_own(desk, Some(live), calls, ability)).await? {
                return Ok(report);
            }
        }
        let lock = desk.settlement_lock(live.session());
        let pass = lock.lock().await;
        // An empty in-memory list does not mean there are no answers if the
        // file couldn't be read on startup.
        desk.require_registry()
            .map_err(|error| Ending::of_refusal(&error))?;
        let mut cards = desk.unapplied_for(live);
        if ability.is_none() {
            cards.retain(|card| card.kind != CardKind::AbilityTurnOn);
        }
        if !has_work(desk, live, calls, ability.is_some()) {
            return Ok(DrainReport::default());
        }
        let owed = owes_look(desk, live, calls, ability.is_some());
        let effects = self.effects.lock().unwrap().clone();
        let mut session = desk
            .session(live)
            .await
            .map_err(|error| Ending::of_refusal(&error))?;
        if desk.reads_own_cards() {
            // The route just said that the module may read for all sessions. From
            // here on only that reader does.
            drop(session);
            drop(pass);
            let report = Box::pin(self.run_own(desk, Some(live), calls, ability)).await?;
            return Ok(report.unwrap_or_default());
        }
        if cards.is_empty() && !owed {
            return Ok(DrainReport::default());
        }
        // Cards whose answer can still have an effect; the others are withdrawn
        // here, or were already settled.
        let mut answerable = Vec::new();
        let mut failed_withdrawals = Vec::new();
        for card in &cards {
            if sweep_card(
                &effects,
                &mut session,
                desk,
                calls,
                card,
                &mut failed_withdrawals,
            )
            .await?
            {
                answerable.push(card.clone());
            }
        }
        if let Some(calls) = calls {
            // Before the feed is read, so a card answered first is applied in
            // this pass and one still open is announced when it is answered.
            session.detach_ended_programs(&answerable, calls).await;
        }
        Pass {
            effects: &effects,
            desk,
            calls,
        }
        .read(&mut session, ability, failed_withdrawals)
        .await
    }
}

/// Whether Approvals owes this session something although none of its cards is
/// open: an acknowledgement, or an answer for a program that is still held.
fn owes_look(
    desk: &ConsentDesk,
    live: &LiveCall,
    calls: Option<&CallRecords>,
    ability: bool,
) -> bool {
    desk.owes_ack_for(live, ability) || calls.is_some_and(CallRecords::has_pending_consents)
}

/// Whether a call of this session has a reason to open a route.
fn has_work(
    desk: &ConsentDesk,
    live: &LiveCall,
    calls: Option<&CallRecords>,
    ability: bool,
) -> bool {
    desk.unapplied_for(live)
        .iter()
        .any(|card| ability || card.kind != CardKind::AbilityTurnOn)
        || desk.has_pending_reports()
        || owes_look(desk, live, calls, ability)
}

/// Whether the answer to this card can still have an effect. A card that lost what
/// it was about is taken back, so that nobody answers it for nothing.
async fn sweep_card(
    effects: &HashMap<CardKind, Arc<dyn ConsentEffects>>,
    session: &mut DeskSession<'_>,
    desk: &ConsentDesk,
    calls: Option<&CallRecords>,
    card: &RaisedCard,
    failed_withdrawals: &mut Vec<String>,
) -> Result<bool, Ending> {
    // A card forgotten here settles the calls suspended on it explicitly, because
    // the desk knows of no call records.
    let settle_forgotten = |id: &str| {
        use crate::journal::call_records::ConsentEnding;
        if let Some(calls) = calls.filter(|_| desk.raised(id).is_none()) {
            let _ = calls.finish_consent(id, ConsentEnding::Withdrawn, crate::wall_clock_ms());
        }
    };
    let Some(adapter) = effects.get(&card.kind) else {
        // Absence of an adapter is not proof of a lost pending record.
        return Ok(false);
    };
    #[cfg(windows)]
    if adapter.check_remote_pending(card) {
        use crate::cingulate_client::wire::CardState;
        // Only an admitted route can check a saved card with Cingulate.
        // An answered grant still needs settlement from the feed.
        match session.get(&card.elicitation_id).await {
            Ok(record)
                if record.elicitation_id == card.elicitation_id
                    && record.state == CardState::Expired =>
            {
                adapter.discard_pending(card)
            }
            Ok(record)
                if record.elicitation_id == card.elicitation_id
                    && record.state == CardState::Withdrawn =>
            {
                adapter.discard_pending(card);
                desk.forget(std::slice::from_ref(&card.elicitation_id));
            }
            Err(Ending::NoAnswer) => {
                adapter.discard_pending(card);
                desk.forget(std::slice::from_ref(&card.elicitation_id));
            }
            _ => {}
        }
        settle_forgotten(&card.elicitation_id);
        return Ok(true);
    }
    #[cfg(target_os = "linux")]
    let accessibility_offer = crate::computer_grants::linux_accessibility::pending_offer(card);
    #[cfg(not(target_os = "linux"))]
    let accessibility_offer = false;
    if card.kind.single_use()
        || card.lifecycle.deferred_use
        || accessibility_offer
        || adapter.has_pending(card)
        || (desk.reads_own_cards() && adapter.restore(card))
    {
        return Ok(true);
    }
    let record = match session.get(&card.elicitation_id).await {
        Ok(record) => record,
        // Cingulate drops a settled card a day after its answer. No
        // answer to it can be read any more, and keeping it here would
        // end this pass before the feed at every later call, so that
        // no other late answer of the conversation would ever count.
        Err(Ending::NoAnswer) => {
            desk.forget(std::slice::from_ref(&card.elicitation_id));
            settle_forgotten(&card.elicitation_id);
            return Ok(false);
        }
        Err(ending) => return Err(ending),
    };
    if !record.is_settled() {
        // If withdrawal races an answer, keep the settled card for the
        // answer feed to acknowledge without minting a permission.
        // withdraw forgets cards refused as NotOwner or NotFound.
        if session.withdraw(&card.elicitation_id).await.is_err()
            && desk.raised(&card.elicitation_id).is_some()
        {
            failed_withdrawals.push(card.elicitation_id.clone());
        }
        settle_forgotten(&card.elicitation_id);
    }
    Ok(false)
}

impl Pass<'_> {
    /// Apply the answers that this route may read, and acknowledge them.
    async fn read(
        &self,
        session: &mut DeskSession<'_>,
        ability: Option<&dyn AbilityAnswers>,
        failed_withdrawals: Vec<String>,
    ) -> Result<DrainReport, Ending> {
        let Self {
            effects,
            desk,
            calls,
        } = *self;
        let mut completions = Vec::new();
        let result = session
            .drain_answers_with_ability(
                &mut |card, record, ending| {
                    let adapter = effects.get(&card.kind).ok_or_else(|| {
                        ApplyFailed("the card's flow has not registered a consent adapter".into())
                    })?;
                    if !card.kind.single_use()
                        && !adapter.has_pending(card)
                        && !(desk.reads_own_cards() && adapter.restore(card))
                    {
                        // A signed permission needs nothing from before a restart.
                        crate::browser_consent::note_enclosed(desk, record);
                        return Ok(match record.enclosed {
                            Some(Enclosed::InForce(_)) => Apply::Applied,
                            _ => Apply::NoRecord,
                        });
                    }
                    let applied = adapter.apply(card, record, ending)?;
                    if let Some(completion) = applied.completion {
                        completions.push(completion);
                    }
                    Ok(applied.effect)
                },
                &mut |card, ending| {
                    use crate::journal::call_records::ConsentEnding;
                    let ending = match ending {
                        Ending::Granted { .. } => ConsentEnding::Approved,
                        Ending::Declined { .. } => ConsentEnding::Denied,
                        Ending::Withdrawn => ConsentEnding::Withdrawn,
                        Ending::NoAnswer => ConsentEnding::Expired,
                        _ => {
                            return Err(ApplyFailed(
                                "the consent card has no terminal answer".into(),
                            ))
                        }
                    };
                    if let Some(calls) = calls {
                        calls
                            .finish_consent(&card.elicitation_id, ending, crate::wall_clock_ms())
                            .map_err(|error| ApplyFailed(error.to_string()))?;
                    }
                    Ok(())
                },
                ability,
                Some(self),
            )
            .await;
        // A caller that lost the settlement election may now use the stored
        // permission or single-use approval. Release its completion watch even
        // if acknowledging the answer feed failed; the effect is already stored.
        for completion in completions {
            completion.send_replace(true);
        }
        result.map(|mut report| {
            report.failed.extend(failed_withdrawals);
            report
        })
    }
}

/// How long a withdrawal waits for the consent service before it answers its
/// caller anyway.
const PROGRAM_DETACH_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Detach the open cards of this session whose programs' calls have all ended.
/// Opens no route when no such card is left. A failure, or a consent service
/// that does not answer in time, is retried by the drain that the session's
/// next call runs.
pub(crate) async fn detach_ended_programs(planes: &Planes, live: &LiveCall) {
    let detach = async {
        let lock = planes.consent.settlement_lock(live.session());
        let _pass = lock.lock().await;
        if !planes.consent.owes_program_detach(live, &planes.calls) {
            return;
        }
        if let Ok(mut session) = planes.consent.session(live).await {
            let cards = planes.consent.unapplied_for(live);
            session.detach_ended_programs(&cards, &planes.calls).await;
        }
    };
    let _ = tokio::time::timeout(PROGRAM_DETACH_LIMIT, detach).await;
}

pub(crate) fn forget_session(planes: &Planes, session: &SessionKey) {
    let _ = planes.consent.forget_session(session);
    // Some of its cards have to be taken back.
    planes.consent_drain.look();
    #[cfg(windows)]
    planes
        .management
        .profiles
        .end_windows_rebind_sessions(|owner| owner == session);
}

pub(crate) fn forget_sessions_before(planes: &Planes, stamp: &subc_protocol::scope::ScopeStamp) {
    let owner = serde_json::to_string(&stamp.owner).unwrap_or_default();
    let _ = planes
        .consent
        .forget_sessions_before(&owner, &stamp.scope_ref, stamp.scope_epoch);
    planes.consent_drain.look();
    #[cfg(windows)]
    planes
        .management
        .profiles
        .end_windows_rebind_sessions(|session| {
            session.precedes(&owner, &stamp.scope_ref, stamp.scope_epoch)
        });
}

/// Require the same admitted head or worker session as consent-raising calls.
/// An operator's direct route cannot borrow
/// the agent's permission to reach Cingulate merely by copying its scope stamp.
pub fn live_call(
    frame: &Frame,
    facts: &AcceptedBindFacts,
    planes: &Planes,
) -> Result<LiveCall, NotLive> {
    live_call_with_routes(frame, facts, &planes.routes)
}

pub(crate) fn live_call_with_routes(
    frame: &Frame,
    facts: &AcceptedBindFacts,
    routes: &Arc<crate::RouteBindings>,
) -> Result<LiveCall, NotLive> {
    live_call_for_route(facts, routes, (frame.header.channel, frame.header.epoch))
}

/// [`live_call`] for the call being served on this route.
pub(crate) fn live_call_on(
    facts: &AcceptedBindFacts,
    planes: &Planes,
    route: (u16, u32),
) -> Result<LiveCall, NotLive> {
    live_call_for_route(facts, &planes.routes, route)
}

fn live_call_for_route(
    facts: &AcceptedBindFacts,
    routes: &Arc<crate::RouteBindings>,
    (channel, epoch): (u16, u32),
) -> Result<LiveCall, NotLive> {
    let stamp = crate::permission_scope::card_stamp(facts);
    let guard = crate::call_context::ROUTE_GUARD
        .try_with(Arc::clone)
        .map_err(|_| NotLive::CallEnded)?;
    LiveCall::from_inbound(
        stamp,
        &guard,
        Arc::new(BoundRoute {
            routes: Arc::clone(routes),
            channel,
            epoch,
            conversation_key: facts.identity.conversation_key.clone(),
        }),
    )
    .map(|live| {
        live.with_authorizing_agent(
            crate::permission_scope::authorizing_holder(facts)
                .map(|holder| holder.agent_id().to_string()),
        )
    })
}

/// Plane constructors without daemon configuration cannot open a route to
/// Cingulate. Before serving calls, `run` installs the opener that authenticates
/// with the supervised module identity and the daemon's connection file.
pub(crate) struct UnconfiguredCingulate;

impl CingulateOpener for UnconfiguredCingulate {
    fn open<'a>(
        &'a self,
        _live: &'a LiveCall,
    ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
        Box::pin(async { Err(CallError::Transport { code: None }) })
    }
}

/// Failure to resolve the production registry path is an unreadable registry,
/// not permission to replace durable consent state with an empty memory store.
pub(crate) struct UnavailableRegistry(pub String);

pub(crate) fn production_registry(real_module: bool) -> Arc<dyn RegistryStore> {
    #[cfg(not(windows))]
    let _ = real_module;
    match crate::cingulate_client::desk::FileRegistryStore::production() {
        Ok(store) => {
            #[cfg(windows)]
            if real_module {
                let cards = store.load().ok();
                crate::profile::managed::windows_rebind_pending::sweep_at_startup(cards.as_deref());
            }
            Arc::new(store)
        }
        Err(error) => Arc::new(UnavailableRegistry(error)),
    }
}

impl RegistryStore for UnavailableRegistry {
    fn load(&self) -> Result<Vec<RaisedCard>, String> {
        Err(self.0.clone())
    }

    fn save(&self, _cards: &[RaisedCard]) -> Result<(), String> {
        Err(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cingulate_client::desk::FileRegistryStore;
    use crate::cingulate_client::live_call::SessionKey;
    use crate::cingulate_client::wire;
    use crate::cingulate_client::{Reply, ScriptedCingulate};
    use crate::terminal_arbiter::{TerminalArbiter, TerminalCause};
    use crate::test_support::HANG_GUARD;
    use cerebellum_core::health::HealthState;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
    use subc_protocol::{BindIdentity, FrameType, Principal, RouteTarget};
    use tokio::sync::mpsc;

    fn stamp() -> ScopeStamp {
        ScopeStamp::new(
            Principal::Reserved {
                module_id: "prefrontal".into(),
            },
            "head",
            3,
            ScopeKind::Head,
        )
        .with_attributes(ScopeAttributes::new().with_agent_id(Some("test-project".into())))
        .with_owner_authorized(true)
    }

    fn facts() -> AcceptedBindFacts {
        AcceptedBindFacts::from_bind(
            &BindIdentity::new("test", "test-session"),
            Some(Principal::Reserved {
                module_id: "prefrontal".into(),
            }),
            Some(
                &json!({"agentProjectId":"test-project", "sessionKind":"primary",
                "effectiveCapabilityScope":["*"]}),
            ),
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(stamp()))
    }

    fn card(kind: CardKind) -> RaisedCard {
        let stamp = stamp();
        RaisedCard {
            elicitation_id: "el_1".into(),
            session: SessionKey {
                owner: serde_json::to_string(&stamp.owner).unwrap(),
                scope_ref: stamp.scope_ref,
                scope_epoch: stamp.scope_epoch,
            },
            kind,
            subject: "test-subject".into(),
            grant_ids: vec!["allow".into()],
            decline_id: "deny".into(),
            next_steps: Default::default(),
            applied: false,
            lifecycle: Default::default(),
        }
    }

    static SCRATCH_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "cerebellum-consent-drain-{}-{}",
                std::process::id(),
                SCRATCH_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn planes(
        cards: &[RaisedCard],
        opener: Arc<dyn CingulateOpener>,
    ) -> (Planes, Scratch, Arc<FileRegistryStore>) {
        let dir = Scratch::new();
        let store = Arc::new(FileRegistryStore::new(dir.0.join("raised.json")));
        store.save(cards).unwrap();
        let planes = Planes::with_cingulate_for_test(
            Arc::new(HealthState::new()),
            None,
            opener,
            store.clone(),
        );
        planes.routes.insert(1, 1, facts());
        planes.routes.insert(2, 1, facts());
        (planes, dir, store)
    }

    fn request(channel: u16) -> Frame {
        Frame::build(
            FrameType::Request,
            crate::control_flags(),
            channel,
            1,
            1,
            serde_json::to_vec(&json!({"method":"test.unknown", "params":{}})).unwrap(),
        )
        .unwrap()
    }

    async fn invoke(planes: &Planes, channel: u16) -> Frame {
        let (writer, mut rx) = mpsc::channel(16);
        crate::handle_frame_for_test(request(channel), &writer, planes)
            .await
            .unwrap();
        tokio::time::timeout(HANG_GUARD, rx.recv())
            .await
            .unwrap()
            .unwrap()
    }

    fn ordinary_reply(frame: &Frame) {
        assert_eq!(frame.header.ty, FrameType::Error);
        let body: Value = serde_json::from_slice(&frame.body).unwrap();
        assert_eq!(body["code"], "unknown_method");
    }

    fn record(state: &str) -> Value {
        json!({"elicitation_id":"el_1", "state":state, "answered_choice_id":"allow"})
    }

    fn feed(cingulate: &Arc<ScriptedCingulate>) {
        cingulate
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[record("answered")], "cursor":1})),
            )
            .then(wire::CONSENT_ACK, Reply::Result(json!({})));
    }

    struct Effects {
        present: bool,
        applied: AtomicUsize,
        completion: Arc<tokio::sync::watch::Sender<bool>>,
    }

    impl Effects {
        fn new(present: bool) -> Arc<Self> {
            Arc::new(Self {
                present,
                applied: AtomicUsize::new(0),
                completion: Arc::new(tokio::sync::watch::channel(false).0),
            })
        }
    }

    impl ConsentEffects for Effects {
        fn has_pending(&self, _card: &RaisedCard) -> bool {
            self.present
        }
        fn apply(
            &self,
            _card: &RaisedCard,
            _record: &Record,
            _ending: &Ending,
        ) -> Result<AppliedSettlement, ApplyFailed> {
            assert!(self.present, "a missing record must never mint an effect");
            self.applied.fetch_add(1, Ordering::SeqCst);
            Ok(AppliedSettlement {
                effect: Apply::Applied,
                completion: Some(Arc::clone(&self.completion)),
            })
        }
    }

    #[tokio::test]
    async fn no_unapplied_card_opens_no_route() {
        for cards in [
            vec![],
            vec![RaisedCard {
                applied: true,
                ..card(CardKind::AppControl)
            }],
        ] {
            let cingulate = ScriptedCingulate::new();
            let (planes, _dir, _store) = planes(&cards, Arc::new(cingulate.clone()));
            ordinary_reply(&invoke(&planes, 1).await);
            assert_eq!(cingulate.opens(), 0);
        }
    }

    #[tokio::test]
    async fn copied_stamp_on_a_direct_route_opens_no_route() {
        let cingulate = ScriptedCingulate::new();
        let (planes, _dir, _store) =
            planes(&[card(CardKind::LoginImport)], Arc::new(cingulate.clone()));
        let mut direct = facts();
        direct.principal = Some(Principal::Direct);
        // Keep the daemon-attested agent project and the agent's scope stamp.
        // Changing only the caller to Direct must still forbid opening Cingulate
        // under that session, regardless of the copied identity metadata.
        planes.routes.insert(1, 1, direct);
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.opens(), 0);
    }

    #[tokio::test]
    async fn unscoped_unattested_and_flow_routes_open_no_route() {
        let cingulate = ScriptedCingulate::new();
        let (planes, _dir, _store) =
            planes(&[card(CardKind::LoginImport)], Arc::new(cingulate.clone()));
        let mut unscoped = facts();
        unscoped.scope = None;
        let mut unattested = facts();
        unattested.agent_project_id_attested = false;
        let mut flow = facts();
        flow.flow_id = Some("background-flow".into());
        for facts in [unscoped, unattested, flow] {
            planes.routes.insert(1, 1, facts);
            ordinary_reply(&invoke(&planes, 1).await);
        }
        assert_eq!(cingulate.opens(), 0);
    }

    #[tokio::test]
    async fn drain_open_failure_preserves_reply_and_registry() {
        let cingulate = ScriptedCingulate::new();
        *cingulate.refuse_open.lock().unwrap() = Some("scope_not_carrier");
        let (planes, _dir, store) =
            planes(&[card(CardKind::LoginImport)], Arc::new(cingulate.clone()));
        let before = std::fs::read(store.path()).unwrap();
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.opens(), 1);
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
        assert!(!planes.consent.raised("el_1").unwrap().applied);
    }

    #[tokio::test]
    async fn unreadable_registry_preserves_reply_and_file() {
        let cingulate = ScriptedCingulate::new();
        let (planes, _dir, store) = planes(&[], Arc::new(cingulate.clone()));
        let before = b"{\"version\":999,\"cards\":[]}";
        std::fs::write(store.path(), before).unwrap();
        let planes = planes.with_cingulate(Arc::new(cingulate.clone()), store.clone());
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.opens(), 0);
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
    }

    #[tokio::test]
    async fn handler_without_a_live_guard_opens_no_route() {
        let cingulate = ScriptedCingulate::new();
        let (planes, _dir, _store) =
            planes(&[card(CardKind::LoginImport)], Arc::new(cingulate.clone()));
        let (writer, mut rx) = mpsc::channel(16);
        crate::handle_route_request(request(1), &writer, &planes)
            .await
            .unwrap();
        ordinary_reply(&rx.recv().await.unwrap());
        assert_eq!(cingulate.opens(), 0);
    }

    #[tokio::test]
    async fn feed_transport_failure_preserves_reply_and_registry() {
        let cingulate = ScriptedCingulate::new();
        cingulate.then(wire::CONSENT_ANSWERS, Reply::Transport);
        let (planes, _dir, store) =
            planes(&[card(CardKind::LoginImport)], Arc::new(cingulate.clone()));
        let before = std::fs::read(store.path()).unwrap();
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.methods(), [wire::CONSENT_ANSWERS]);
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
        assert!(!planes.consent.raised("el_1").unwrap().applied);
    }

    struct FailingEffects;

    impl ConsentEffects for FailingEffects {
        fn has_pending(&self, _card: &RaisedCard) -> bool {
            true
        }
        fn apply(
            &self,
            _card: &RaisedCard,
            _record: &Record,
            _ending: &Ending,
        ) -> Result<AppliedSettlement, ApplyFailed> {
            Err(ApplyFailed("effect store refused the write".into()))
        }
    }

    #[tokio::test]
    async fn apply_failure_preserves_reply_and_registry() {
        let cingulate = ScriptedCingulate::new();
        feed(&cingulate);
        let (planes, _dir, store) =
            planes(&[card(CardKind::AppControl)], Arc::new(cingulate.clone()));
        planes
            .consent_drain
            .register(CardKind::AppControl, Arc::new(FailingEffects));
        let before = std::fs::read(store.path()).unwrap();
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.methods(), [wire::CONSENT_ANSWERS]);
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
        assert!(!planes.consent.raised("el_1").unwrap().applied);
    }

    #[tokio::test]
    async fn a_failed_withdrawal_does_not_hide_another_cards_answer() {
        let cingulate = ScriptedCingulate::new();
        let abandoned = RaisedCard {
            elicitation_id: "el_abandoned".into(),
            ..card(CardKind::AppControl)
        };
        cingulate
            .then(
                wire::CONSENT_GET,
                Reply::Result(json!({"elicitation_id":"el_abandoned", "state":"pending"})),
            )
            .then(wire::CONSENT_WITHDRAW, Reply::Transport);
        feed(&cingulate);
        let (planes, _dir, store) = planes(
            &[abandoned, card(CardKind::LoginImport)],
            Arc::new(cingulate.clone()),
        );
        planes
            .consent_drain
            .register(CardKind::AppControl, Effects::new(false));
        planes
            .consent_drain
            .register(CardKind::LoginImport, Effects::new(true));
        ordinary_reply(&invoke(&planes, 1).await);
        let cards = store.load().unwrap();
        assert!(cards
            .iter()
            .any(|card| card.elicitation_id == "el_1" && card.applied));
        assert!(cards
            .iter()
            .any(|card| card.elicitation_id == "el_abandoned" && !card.applied));
        assert_eq!(cingulate.methods().last().unwrap(), wire::CONSENT_ACK);
    }

    #[tokio::test]
    async fn unadapted_answer_is_not_applied_or_acked() {
        let cingulate = ScriptedCingulate::new();
        feed(&cingulate);
        let (mut planes, _dir, store) = planes(
            &[card(CardKind::WebsiteAccessInCall)],
            Arc::new(cingulate.clone()),
        );
        // This test deliberately leaves the card's kind without an adapter,
        // independent of the adapters installed by production constructors.
        planes.consent_drain = Arc::new(ConsentDrain::default());
        let before = std::fs::read(store.path()).unwrap();
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.methods(), [wire::CONSENT_ANSWERS]);
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
        assert!(!planes.consent.raised("el_1").unwrap().applied);
    }

    #[tokio::test]
    async fn memory_only_pending_card_is_withdrawn_before_feed() {
        for refusal in [
            None,
            Some("elicitation_not_owner"),
            Some("elicitation_not_found"),
        ] {
            let cingulate = ScriptedCingulate::new();
            cingulate
                .then(wire::CONSENT_GET, Reply::Result(record("pending")))
                .then(
                    wire::CONSENT_WITHDRAW,
                    refusal.map_or_else(|| Reply::Result(record("withdrawn")), Reply::Refused),
                );
            feed(&cingulate);
            let (planes, _dir, store) =
                planes(&[card(CardKind::AppControl)], Arc::new(cingulate.clone()));
            let effects = Effects::new(false);
            planes
                .consent_drain
                .register(CardKind::AppControl, effects.clone());
            ordinary_reply(&invoke(&planes, 1).await);
            assert_eq!(
                cingulate.methods(),
                [
                    wire::CONSENT_GET,
                    wire::CONSENT_WITHDRAW,
                    wire::CONSENT_ANSWERS,
                    wire::CONSENT_ACK
                ]
            );
            assert!(store
                .load()
                .unwrap()
                .iter()
                .all(|card| card.applied && card.lifecycle.acked));
            assert_eq!(effects.applied.load(Ordering::SeqCst), 0);
        }
    }

    #[tokio::test]
    async fn a_card_that_cingulate_no_longer_knows_does_not_hold_back_the_others() {
        for gone in ["elicitation_not_found", "elicitation_not_owner"] {
            let cingulate = ScriptedCingulate::new();
            cingulate
                .then(wire::CONSENT_GET, Reply::Refused(gone))
                .then(
                    wire::CONSENT_ANSWERS,
                    Reply::Result(json!({"records":[
                        {"elicitation_id":"el_2", "state":"answered", "answered_choice_id":"allow"}
                    ], "cursor":1})),
                )
                .then(wire::CONSENT_ACK, Reply::Result(json!({})));
            let later = RaisedCard {
                elicitation_id: "el_2".into(),
                ..card(CardKind::WebsiteAccessInCall)
            };
            let (planes, _dir, store) = planes(
                &[card(CardKind::AppControl), later],
                Arc::new(cingulate.clone()),
            );
            let later_effects = Effects::new(true);
            planes
                .consent_drain
                .register(CardKind::AppControl, Effects::new(false));
            planes
                .consent_drain
                .register(CardKind::WebsiteAccessInCall, later_effects.clone());
            ordinary_reply(&invoke(&planes, 1).await);
            assert_eq!(later_effects.applied.load(Ordering::SeqCst), 1, "{gone}");
            let kept = store.load().unwrap();
            assert!(kept.iter().all(|card| card.elicitation_id == "el_2"));
        }
    }

    #[tokio::test]
    async fn missing_settled_record_is_acked_without_effect() {
        for settled_at_get in [true, false] {
            let cingulate = ScriptedCingulate::new();
            cingulate.then(
                wire::CONSENT_GET,
                Reply::Result(record(if settled_at_get {
                    "answered"
                } else {
                    "pending"
                })),
            );
            if !settled_at_get {
                cingulate.then(wire::CONSENT_WITHDRAW, Reply::Result(record("answered")));
            }
            feed(&cingulate);
            let (planes, _dir, store) =
                planes(&[card(CardKind::AppControl)], Arc::new(cingulate.clone()));
            let effects = Effects::new(false);
            planes
                .consent_drain
                .register(CardKind::AppControl, effects.clone());
            ordinary_reply(&invoke(&planes, 1).await);
            assert_eq!(cingulate.methods().last().unwrap(), wire::CONSENT_ACK);
            assert!(store
                .load()
                .unwrap()
                .iter()
                .all(|card| card.applied && card.lifecycle.acked));
            assert_eq!(effects.applied.load(Ordering::SeqCst), 0);
            assert!(!*effects.completion.borrow());
        }
    }

    #[tokio::test]
    async fn sweep_transport_failure_preserves_reply_and_registry() {
        let cingulate = ScriptedCingulate::new();
        cingulate.then(wire::CONSENT_GET, Reply::Transport);
        let (planes, _dir, store) =
            planes(&[card(CardKind::AppControl)], Arc::new(cingulate.clone()));
        planes
            .consent_drain
            .register(CardKind::AppControl, Effects::new(false));
        let before = std::fs::read(store.path()).unwrap();
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.methods(), [wire::CONSENT_GET]);
        assert_eq!(std::fs::read(store.path()).unwrap(), before);
    }

    struct ProbeOpener {
        cingulate: Arc<ScriptedCingulate>,
        opens: AtomicUsize,
        delay_first: bool,
        completion: Option<Arc<tokio::sync::watch::Sender<bool>>>,
    }

    impl CingulateOpener for ProbeOpener {
        fn open<'a>(
            &'a self,
            live: &'a LiveCall,
        ) -> BoxFuture<'a, Result<Box<dyn CingulateRoute>, CallError>> {
            Box::pin(async move {
                let first = self.opens.fetch_add(1, Ordering::SeqCst) == 0;
                if self.delay_first && first {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let route = self.cingulate.open(live).await?;
                Ok(Box::new(ProbeRoute {
                    route,
                    completion: self.completion.clone(),
                }) as Box<dyn CingulateRoute>)
            })
        }
    }

    struct ProbeRoute {
        route: Box<dyn CingulateRoute>,
        completion: Option<Arc<tokio::sync::watch::Sender<bool>>>,
    }

    impl CingulateRoute for ProbeRoute {
        fn call<'a>(
            &'a mut self,
            method: &'a str,
            params: Value,
        ) -> BoxFuture<'a, Result<Value, CallError>> {
            Box::pin(async move {
                if method == wire::CONSENT_ACK {
                    if let Some(completion) = &self.completion {
                        assert!(
                            !*completion.borrow(),
                            "completion fired before drain_answers returned"
                        );
                    }
                }
                self.route.call(method, params).await
            })
        }
    }

    /// A failed acknowledgement of an applied answer is retried by the
    /// session's next ordinary call, without applying the answer again.
    #[tokio::test]
    async fn a_failed_ack_is_retried_by_the_next_call() {
        let cingulate = ScriptedCingulate::new();
        cingulate
            .then(
                wire::CONSENT_ANSWERS,
                Reply::Result(json!({"records":[record("answered")], "cursor":1})),
            )
            .then(wire::CONSENT_ACK, Reply::Transport);
        feed(&cingulate);
        let (planes, _dir, store) =
            planes(&[card(CardKind::AppControl)], Arc::new(cingulate.clone()));
        let effects = Effects::new(true);
        planes
            .consent_drain
            .register(CardKind::AppControl, effects.clone());
        ordinary_reply(&invoke(&planes, 1).await);
        let card = planes.consent.raised("el_1").unwrap();
        assert!(card.applied && !card.lifecycle.acked);
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(
            cingulate.methods(),
            [
                wire::CONSENT_ANSWERS,
                wire::CONSENT_ACK,
                wire::CONSENT_ANSWERS,
                wire::CONSENT_ACK
            ]
        );
        assert_eq!(effects.applied.load(Ordering::SeqCst), 1);
        assert!(store
            .load()
            .unwrap()
            .iter()
            .all(|card| card.applied && card.lifecycle.acked && !card.lifecycle.ack_owed));
        // Nothing is owed any more, so a third call opens no route.
        ordinary_reply(&invoke(&planes, 1).await);
        assert_eq!(cingulate.opens(), 2);
    }

    #[tokio::test]
    async fn concurrent_session_calls_share_one_drain() {
        let cingulate = ScriptedCingulate::new();
        feed(&cingulate);
        feed(&cingulate);
        let opener = Arc::new(ProbeOpener {
            cingulate: cingulate.clone(),
            opens: AtomicUsize::new(0),
            delay_first: true,
            completion: None,
        });
        let (planes, _dir, store) = planes(&[card(CardKind::AppControl)], opener);
        let effects = Effects::new(true);
        planes
            .consent_drain
            .register(CardKind::AppControl, effects.clone());
        let cloned = planes.clone();
        let (first, second) = tokio::join!(invoke(&planes, 1), invoke(&cloned, 2));
        ordinary_reply(&first);
        ordinary_reply(&second);
        assert_eq!(
            cingulate.opens(),
            1,
            "the second call must recheck under the session lock"
        );
        assert_eq!(effects.applied.load(Ordering::SeqCst), 1);
        assert!(store
            .load()
            .unwrap()
            .iter()
            .all(|card| card.applied && card.lifecycle.acked));
    }

    #[tokio::test]
    async fn drain_winner_fires_completion_after_approval_and_ack() {
        let cingulate = ScriptedCingulate::new();
        feed(&cingulate);
        let effects = Effects::new(true);
        let opener = Arc::new(ProbeOpener {
            cingulate: cingulate.clone(),
            opens: AtomicUsize::new(0),
            delay_first: false,
            completion: Some(effects.completion.clone()),
        });
        let (planes, _dir, store) = planes(&[card(CardKind::LoginImport)], opener);
        planes
            .consent_drain
            .register(CardKind::LoginImport, effects.clone());
        ordinary_reply(&invoke(&planes, 1).await);
        assert!(*effects.completion.borrow());
        assert_eq!(effects.applied.load(Ordering::SeqCst), 1);
        assert_eq!(
            planes
                .consent
                .take_single_use_approval(&card(CardKind::LoginImport).session, "test-subject"),
            Some(("el_1".into(), "allow".into()))
        );
        assert!(store
            .load()
            .unwrap()
            .iter()
            .all(|card| card.applied && card.lifecycle.acked));
    }

    #[tokio::test]
    async fn rebuilt_login_desk_records_a_single_use_approval() {
        for kind in [CardKind::LoginImport, CardKind::LoginCapture] {
            let cingulate = ScriptedCingulate::new().accept_execution_reports();
            feed(&cingulate);
            let (planes, _dir, store) = planes(&[card(kind)], Arc::new(cingulate.clone()));
            ordinary_reply(&invoke(&planes, 1).await);
            assert_eq!(
                planes
                    .consent
                    .take_single_use_approval(&card(kind).session, "test-subject"),
                Some(("el_1".into(), "allow".into()))
            );
            assert_eq!(
                planes
                    .consent
                    .take_single_use_approval(&card(kind).session, "test-subject"),
                None
            );
            let rebuilt = Planes::with_cingulate_for_test(
                Arc::new(HealthState::new()),
                None,
                Arc::new(cingulate.clone()),
                store.clone(),
            );
            rebuilt.routes.insert(1, 1, facts());
            ordinary_reply(&invoke(&rebuilt, 1).await);
            assert_eq!(cingulate.opens(), 2);
            assert_eq!(
                cingulate.calls().last().unwrap().1["execution"],
                "approved_not_executed"
            );
            assert_eq!(
                rebuilt
                    .consent
                    .take_single_use_approval(&card(kind).session, "test-subject"),
                None
            );
        }
    }

    #[tokio::test]
    async fn superseded_scope_is_refused_before_drain() {
        let cingulate = ScriptedCingulate::new();
        let (planes, _dir, _store) =
            planes(&[card(CardKind::LoginImport)], Arc::new(cingulate.clone()));
        let mut newer = stamp();
        newer.scope_epoch += 1;
        planes.scopes.note_bind(&newer, Some("test-conversation"));
        let reply = invoke(&planes, 1).await;
        let body: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(body["code"], "scope_ended");
        assert_eq!(cingulate.opens(), 0);
    }

    #[tokio::test]
    async fn missing_record_report_lists_without_effect() {
        let cingulate = ScriptedCingulate::new();
        cingulate.then(wire::CONSENT_GET, Reply::Result(record("answered")));
        feed(&cingulate);
        let (planes, _dir, _store) =
            planes(&[card(CardKind::AppControl)], Arc::new(cingulate.clone()));
        planes
            .consent_drain
            .register(CardKind::AppControl, Effects::new(false));
        let guard = Arc::new(planes.health.enter_request());
        crate::call_context::ROUTE_GUARD
            .scope(guard, async {
                let live = live_call(&request(1), &facts(), &planes).unwrap();
                let report = planes
                    .consent_drain
                    .run(&planes.consent, &live)
                    .await
                    .unwrap();
                assert_eq!(report.without_effect, ["el_1"]);
                assert!(report.applied.is_empty());
                assert_eq!(report.acked, Some(1));
            })
            .await;
    }

    #[tokio::test]
    async fn consumed_profile_rebind_refusal_is_not_reported_as_executed() {
        struct RefusedRebind;
        impl ConsentEffects for RefusedRebind {
            fn has_pending(&self, _: &RaisedCard) -> bool {
                true
            }
            fn apply(
                &self,
                _: &RaisedCard,
                _: &Record,
                _: &Ending,
            ) -> Result<AppliedSettlement, ApplyFailed> {
                Ok(AppliedSettlement {
                    effect: Apply::RefusedAtDispatch,
                    completion: None,
                })
            }
        }

        let cingulate = ScriptedCingulate::new().accept_execution_reports();
        cingulate.report_features(Some(crate::cingulate_client::features::CingulateFeatures {
            no_expiry: true,
            ..Default::default()
        }));
        feed(&cingulate);
        let (planes, _dir, store) = planes(
            &[card(CardKind::ProfileReidentification)],
            Arc::new(cingulate.clone()),
        );
        planes
            .consent_drain
            .register(CardKind::ProfileReidentification, Arc::new(RefusedRebind));
        ordinary_reply(&invoke(&planes, 1).await);
        let card = store.load().unwrap().pop().unwrap();
        assert!(card.applied && card.lifecycle.acked);
        assert_eq!(
            card.lifecycle.final_report,
            Some(crate::cingulate_client::desk::ExecutionReport {
                execution: wire::Execution::ApprovedNotExecuted,
                reason: Some(wire::ExecutionReason::RefusedAtDispatch),
            })
        );
        assert!(cingulate.calls().iter().any(|(method, params)| {
            method == wire::CONSENT_REPORT_EXECUTION
                && params["execution"] == "approved_not_executed"
                && params["reason"] == "refused_at_dispatch"
        }));
    }

    async fn deadline_in_wait(hold: bool) {
        let cingulate = ScriptedCingulate::new();
        cingulate.then(wire::CONSENT_AWAIT, Reply::Hang);
        let (planes, _dir, _store) =
            planes(&[card(CardKind::AppControl)], Arc::new(cingulate.clone()));
        let terminal = Arc::new(TerminalArbiter::new(request(1)));
        let guard = Arc::new(planes.health.enter_request());
        crate::call_context::ROUTE_GUARD
            .scope(
                guard,
                crate::terminal_arbiter::scope_call(terminal.clone(), async {
                    let live = live_call(&request(1), &facts(), &planes).unwrap();
                    let mut session = planes.consent.session(&live).await.unwrap();
                    let wait = async {
                        if hold {
                            session
                                .hold("el_1", Duration::from_secs(120), std::future::pending())
                                .await
                        } else {
                            session
                                .park("el_1", Duration::from_secs(120), std::future::pending())
                                .await
                        }
                    };
                    tokio::select! {
                        _ = wait => panic!("scripted await must remain pending"),
                        _ = tokio::time::sleep(Duration::from_millis(5)) => {},
                    }
                    terminal.stop(TerminalCause::Deadline);
                    let chosen = terminal.state.lock().unwrap().chosen.clone().unwrap();
                    let body: Value = serde_json::from_slice(&chosen.body).unwrap();
                    assert_eq!(body["detail"]["step"], "consent");
                }),
            )
            .await;
        assert_eq!(cingulate.methods(), [wire::CONSENT_AWAIT]);
    }

    #[tokio::test]
    async fn park_deadline_reports_consent_step() {
        deadline_in_wait(false).await;
    }

    #[tokio::test]
    async fn hold_deadline_reports_consent_step() {
        deadline_in_wait(true).await;
    }
}
