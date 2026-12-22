//! The saved grant file never carries this computer's temporary website
//! permissions. A build that reads the file and checks only the wall clock,
//! such as an earlier release after a rollback, must not find any of them.

use super::*;
use crate::agent_grants::browser_answer::{BrowserAnswerAdmission, BrowserAnswerWrite};
use crate::authorization::{Severity, COMPOSE, MUTATE_REVERSIBLE};
use crate::browser_standing_grants::ManualWallClock;
use crate::cingulate_client::answer_time::THIRTY_MINUTES_MS;
use cerebellum_core::format_floor::FormatFloor;
use std::sync::atomic::AtomicBool;

const T: u64 = 10 * THIRTY_MINUTES_MS;
const SITE: &str = "https://example.com";
const OTHER: &str = "https://elsewhere.example";

/// A real grant file in scratch storage whose writes the test can refuse.
struct RefusableFile {
    inner: FilesystemAgentGrantStorage,
    fail: AtomicBool,
    saves: AtomicUsize,
}

impl AgentGrantStorage for RefusableFile {
    fn load(&self) -> Result<Option<AgentGrantStoreState>, AgentGrantStoreError> {
        self.inner.load()
    }

    fn save(&self, state: &AgentGrantStoreState) -> Result<(), AgentGrantStoreError> {
        self.saves.fetch_add(1, Ordering::Relaxed);
        if self.fail.load(Ordering::Relaxed) {
            return Err(AgentGrantStoreError::WriteFailed {
                detail: "refused by the test".into(),
            });
        }
        self.inner.save(state)
    }
}

struct Fixture {
    _scratch: Scratch,
    path: PathBuf,
    storage: Arc<RefusableFile>,
    clock: Arc<ManualWallClock>,
}

impl Fixture {
    fn new() -> Self {
        let scratch = Scratch::new();
        let path = scratch.0.join(AGENT_GRANT_STORE_FILE);
        let storage = Arc::new(RefusableFile {
            inner: FilesystemAgentGrantStorage::new(&path)
                .with_format_floor(FormatFloor::isolated()),
            fail: AtomicBool::new(false),
            saves: AtomicUsize::new(0),
        });
        Self {
            _scratch: scratch,
            path,
            storage,
            clock: Arc::new(ManualWallClock::at(T)),
        }
    }

    /// Open the store the way a newly started service does: nothing held in
    /// memory by an earlier store survives.
    fn open(&self, legacy: &dyn LegacyGrantSource) -> AgentGrants {
        AgentGrants::open(self.storage.clone(), legacy, Some(MACHINE.into()))
            .with_clock(self.clock.clone())
            .with_test_website_clock()
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        fs::read(&self.path).ok()
    }

    /// Every row in the saved bytes, decoded as the version-1 format.
    fn saved(&self) -> Vec<AgentGrant> {
        let bytes = self.bytes().expect("the grant file was written");
        let state: AgentGrantStoreState = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(state.version, 1);
        state.grants
    }

    /// The browser rows of this computer that a version-1 reader checking
    /// only the wall clock would honour at `now_ms`.
    fn wall_only_usable(&self, now_ms: u64) -> Vec<AgentGrant> {
        self.saved()
            .into_iter()
            .filter(|row| row.browser_target.is_some() && row.is_usable(now_ms, Some(MACHINE)))
            .collect()
    }
}

fn head() -> GrantHolder {
    GrantHolder::Head {
        agent_id: "head".into(),
    }
}

fn worker() -> GrantHolder {
    GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "scope-1".into(),
    }
}

fn website(
    holder: GrantHolder,
    subject: GrantSubject,
    target: BrowserTarget,
    card: &str,
) -> AgentGrant {
    AgentGrant {
        id: String::new(),
        holder,
        subject,
        browser_target: Some(target),
        machine_uuid: MACHINE.into(),
        granted_at_ms: 0,
        expires_at_ms: None,
        card_ref: Some(card.into()),
        // An Always row at the Browse level would move the file to version 2,
        // which the earlier releases these tests stand in for refuse to read.
        max_level: MUTATE_REVERSIBLE,
        hazards: Vec::new(),
        team_id: None,
        designated_requirement: None,
    }
}

fn permanent_app(app: &str) -> AgentGrant {
    let mut app_row = row();
    app_row.subject = GrantSubject::App(app.into());
    app_row.granted_at_ms = T;
    app_row.expires_at_ms = None;
    app_row
}

/// Every temporary choice: both browsers, head and worker, exact and public
/// scopes.
fn timed_choices() -> Vec<AgentGrant> {
    let mut choices = Vec::new();
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        for holder in [head(), worker()] {
            for subject in [
                GrantSubject::Origin(SITE.into()),
                GrantSubject::Domain("example.com".into()),
                GrantSubject::AllSites,
            ] {
                let card = format!("el-timed-{}", choices.len());
                choices.push(website(holder.clone(), subject, target, &card));
            }
        }
    }
    choices
}

/// Apply a temporary answer as the browser desk does: answered now, with a
/// deadline taken from this process's clocks.
fn answer_timed(
    store: &AgentGrants,
    mut row: AgentGrant,
    admission: BrowserAnswerAdmission<'_>,
) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
    let now = store.now_ms();
    let time = store.observe_website_time();
    let deadline = time
        .deadline(&time, time.arrival_ns(), now, time.accepted_ms())
        .unwrap();
    row.expires_at_ms = Some(deadline.wall_ms);
    store.apply_browser_answer(vec![(row, admission)], Some(now), now, Some(&deadline))
}

fn answer_always(
    store: &AgentGrants,
    row: AgentGrant,
    admission: BrowserAnswerAdmission<'_>,
) -> Result<BrowserAnswerWrite, AgentGrantStoreError> {
    let now = store.now_ms();
    store.apply_browser_answer(vec![(row, admission)], Some(now), now, None)
}

fn prior(row: &AgentGrant, observed_at_ms: u64) -> BrowserAnswerAdmission<'_> {
    BrowserAnswerAdmission::Replace {
        previous: row,
        previous_answer_not_after_ms: observed_at_ms,
    }
}

/// The row this process keeps for the answer's identity, expired or not.
fn kept(store: &AgentGrants, row: &AgentGrant) -> Option<AgentGrant> {
    store
        .browser_answer_row(&row.holder, &row.subject, row.browser_target.unwrap())
        .unwrap()
}

fn demand(target: BrowserTarget, origin: &str) -> GrantDemand {
    GrantDemand::Browser {
        target,
        origin: origin.into(),
        severity: Severity::new(COMPOSE, false, false),
        hazards: Default::default(),
    }
}

fn failed_legacy() -> CountedLegacy {
    CountedLegacy {
        reads: AtomicUsize::new(0),
        fail: true,
    }
}

/// Times inside the thirty minutes after `start`, where a wall-only reader
/// would still honour a saved temporary row.
fn within_thirty_minutes(start: u64) -> [u64; 4] {
    [
        start,
        start + 1,
        start + 29 * 60 * 1000,
        start + THIRTY_MINUTES_MS - 1,
    ]
}

#[test]
fn no_timed_website_answer_reaches_the_file_for_any_browser_holder_or_scope() {
    let fixture = Fixture::new();
    let store = Arc::new(fixture.open(&empty_legacy()));
    let always = website(
        head(),
        GrantSubject::Origin(OTHER.into()),
        BrowserTarget::UserBrowser,
        "el-always",
    );
    assert!(matches!(
        answer_always(&store, always, BrowserAnswerAdmission::Insert),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    let app = permanent_app("app.example");
    let mut takeover = app.clone();
    takeover.subject = GrantSubject::WholeComputer;
    takeover.card_ref = Some("el-takeover".into());
    store.upsert(app.clone(), T).unwrap();
    store.upsert(takeover, T).unwrap();
    let permanent = fixture.saved();
    assert_eq!(permanent.len(), 3);
    let always_saved: Vec<_> = permanent
        .iter()
        .filter(|row| row.browser_target.is_some())
        .cloned()
        .collect();

    let choices = timed_choices();
    for choice in &choices {
        assert!(
            matches!(
                answer_timed(&store, choice.clone(), BrowserAnswerAdmission::Insert),
                Ok(BrowserAnswerWrite::Applied(_))
            ),
            "{choice:?}"
        );
        assert_eq!(
            fixture.saved(),
            permanent,
            "a timed answer reached the file"
        );
    }
    // In this process every answer works, and its row stays in memory so
    // later answers for the same identity can tell which answer is newer.
    let live = store.live_rows(None, T).unwrap();
    for choice in &choices {
        let row = kept(&store, choice).expect("in-process ordering evidence");
        assert_eq!(row.card_ref, choice.card_ref);
        assert!(live.contains(&row));
    }
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        for holder in [head(), worker()] {
            assert!(store.authorize(&holder, demand(target, SITE)).is_some());
        }
    }
    for now_ms in within_thirty_minutes(T) {
        assert_eq!(fixture.wall_only_usable(now_ms), always_saved);
    }

    // Unrelated writes save the file again without the timed rows.
    let other_id = store.upsert(permanent_app("app.other"), T).unwrap();
    assert!(!store.revoke("missing", T).unwrap());
    assert!(store.revoke(&other_id, T).unwrap());
    assert_eq!(fixture.saved(), permanent);
    for now_ms in within_thirty_minutes(T) {
        assert_eq!(fixture.wall_only_usable(now_ms), always_saved);
    }
    for choice in &choices {
        assert_eq!(
            kept(&store, choice).and_then(|row| row.card_ref),
            choice.card_ref
        );
    }

    drop(store);
    let legacy = failed_legacy();
    let restarted = Arc::new(fixture.open(&legacy));
    assert!(restarted.store_error().is_none());
    assert_eq!(legacy.reads.load(Ordering::Relaxed), 0);
    assert_eq!(restarted.live_rows(None, T + 1).unwrap(), permanent);
    for choice in &choices {
        assert_eq!(kept(&restarted, choice), None, "{choice:?}");
    }
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        for holder in [head(), worker()] {
            assert!(restarted.authorize(&holder, demand(target, SITE)).is_none());
        }
    }
    assert!(restarted
        .authorize(&head(), demand(BrowserTarget::UserBrowser, OTHER))
        .is_some());
}

#[test]
fn a_timed_answer_replacing_always_empties_the_file_and_stale_answers_cannot_return() {
    let fixture = Fixture::new();
    let store = fixture.open(&empty_legacy());
    let always = website(
        head(),
        GrantSubject::Origin(SITE.into()),
        BrowserTarget::UserBrowser,
        "el-always",
    );
    assert!(matches!(
        answer_always(&store, always.clone(), BrowserAnswerAdmission::Insert),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    let [saved_always] = store.live_rows(None, T).unwrap().try_into().unwrap();
    assert_eq!(fixture.saved(), std::slice::from_ref(&saved_always));

    fixture.clock.advance_ms(1);
    let timed = website(
        head(),
        GrantSubject::Origin(SITE.into()),
        BrowserTarget::UserBrowser,
        "el-timed",
    );
    assert_eq!(
        answer_timed(&store, timed.clone(), prior(&saved_always, T)),
        Ok(BrowserAnswerWrite::Applied(vec![saved_always.id.clone()]))
    );
    // The file is written even with no rows left, so the replaced Always
    // row cannot come back from it.
    assert_eq!(fixture.saved(), Vec::new());
    for now_ms in within_thirty_minutes(T + 1) {
        assert!(fixture.wall_only_usable(now_ms).is_empty());
    }
    assert_eq!(
        kept(&store, &timed).and_then(|row| row.card_ref),
        timed.card_ref
    );

    // The delayed Always answer can't displace the newer answer, and
    // repeating the timed answer writes nothing.
    let bytes = fixture.bytes();
    let saves = fixture.storage.saves.load(Ordering::Relaxed);
    for admission in [
        BrowserAnswerAdmission::Insert,
        prior(&saved_always, T),
        BrowserAnswerAdmission::Unproven,
    ] {
        assert_eq!(
            answer_always(&store, always.clone(), admission),
            Ok(BrowserAnswerWrite::NotApplied)
        );
    }
    assert_eq!(
        answer_timed(&store, timed.clone(), BrowserAnswerAdmission::Unproven),
        Ok(BrowserAnswerWrite::AlreadyApplied)
    );
    assert_eq!(fixture.storage.saves.load(Ordering::Relaxed), saves);
    assert_eq!(fixture.bytes(), bytes);

    let before_restart = {
        let time = store.observe_website_time();
        time.deadline(&time, time.arrival_ns(), T + 1, time.accepted_ms())
            .unwrap()
    };
    drop(store);
    let legacy = failed_legacy();
    let restarted = fixture.open(&legacy);
    assert!(restarted.store_error().is_none());
    assert_eq!(
        legacy.reads.load(Ordering::Relaxed),
        0,
        "an empty file still marks the legacy stores as migrated"
    );
    assert!(restarted.live_rows(None, T + 1).unwrap().is_empty());
    assert_eq!(kept(&restarted, &timed), None);
    // Neither the delayed Always answer nor the timed answer with its
    // deadline from before the restart can write.
    for admission in [prior(&saved_always, T), BrowserAnswerAdmission::Unproven] {
        assert_eq!(
            answer_always(&restarted, always.clone(), admission),
            Ok(BrowserAnswerWrite::NotApplied)
        );
    }
    let mut replay = timed;
    replay.expires_at_ms = Some(before_restart.wall_ms);
    assert_eq!(
        restarted.apply_browser_answer(
            vec![(replay, BrowserAnswerAdmission::Insert)],
            Some(T + 1),
            T + 1,
            Some(&before_restart),
        ),
        Ok(BrowserAnswerWrite::NotApplied)
    );
    assert_eq!(fixture.bytes(), bytes);
    assert!(restarted.live_rows(None, T + 1).unwrap().is_empty());
}

#[test]
fn a_failed_save_publishes_no_timed_answer_and_later_saves_still_omit_it() {
    let fixture = Fixture::new();
    let store = Arc::new(fixture.open(&empty_legacy()));
    let always = website(
        head(),
        GrantSubject::Origin(SITE.into()),
        BrowserTarget::UserBrowser,
        "el-always",
    );
    assert!(matches!(
        answer_always(&store, always, BrowserAnswerAdmission::Insert),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    let [saved_always] = store.live_rows(None, T).unwrap().try_into().unwrap();
    let earlier = website(
        worker(),
        GrantSubject::AllSites,
        BrowserTarget::AgentProfile,
        "el-earlier",
    );
    assert!(matches!(
        answer_timed(&store, earlier.clone(), BrowserAnswerAdmission::Insert),
        Ok(BrowserAnswerWrite::Applied(_))
    ));
    let bytes = fixture.bytes();

    fixture.storage.fail.store(true, Ordering::Relaxed);
    fixture.clock.advance_ms(1);
    let replacement = website(
        head(),
        GrantSubject::Origin(SITE.into()),
        BrowserTarget::UserBrowser,
        "el-failed",
    );
    let fresh = website(
        head(),
        GrantSubject::Domain("example.com".into()),
        BrowserTarget::AgentProfile,
        "el-fresh",
    );
    assert!(matches!(
        answer_timed(&store, replacement.clone(), prior(&saved_always, T)),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert!(matches!(
        answer_timed(&store, fresh.clone(), BrowserAnswerAdmission::Insert),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert_eq!(fixture.bytes(), bytes);
    assert_eq!(kept(&store, &replacement), Some(saved_always.clone()));
    assert_eq!(kept(&store, &fresh), None);
    let used = store
        .authorize(&head(), demand(BrowserTarget::UserBrowser, SITE))
        .unwrap();
    assert_eq!(used.row(), &saved_always);
    assert!(store
        .authorize(&head(), demand(BrowserTarget::AgentProfile, SITE))
        .is_none());

    fixture.storage.fail.store(false, Ordering::Relaxed);
    store.upsert(permanent_app("app.example"), T + 1).unwrap();
    let saved = fixture.saved();
    assert_eq!(saved.len(), 2);
    assert!(saved.contains(&saved_always));
    assert!(saved.iter().all(|row| !row.temporary_website()));
    assert_eq!(
        kept(&store, &earlier).and_then(|row| row.card_ref),
        earlier.card_ref
    );
}

#[test]
fn legacy_timed_rows_stay_out_of_the_file_but_other_computers_rows_stay() {
    let mut timed = browser(MACHINE);
    timed.granted_at_ms = T;
    timed.expires_at_ms = Some(T + 60_000);
    let mut foreign = timed.clone();
    foreign.machine_uuid = "foreign".into();
    foreign.consent_ref = "el-foreign".into();
    let mut permanent = browser(MACHINE);
    permanent.subject = StandingSubject::Origin(OTHER.into());
    permanent.consent_ref = "el-permanent".into();
    let source = legacy(
        vec![timed.clone(), foreign.clone(), permanent],
        vec![timed],
        Vec::new(),
    );
    let fixture = Fixture::new();
    let store = fixture.open(&source);
    let before = store.live_rows(None, T).unwrap();
    assert_eq!(before.len(), 1, "a legacy timed row never authorizes");
    assert!(!store.revoke("unrelated", T).unwrap());

    let saved = fixture.saved();
    assert_eq!(saved.len(), 2);
    assert!(saved.contains(&before[0]));
    let [kept_foreign] = saved
        .iter()
        .filter(|row| row.machine_uuid == "foreign")
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    assert_eq!(kept_foreign.expires_at_ms, foreign.expires_at_ms);
    assert_eq!(kept_foreign.card_ref.as_deref(), Some("el-foreign"));
    for now_ms in within_thirty_minutes(T) {
        assert_eq!(fixture.wall_only_usable(now_ms), before);
    }
    let site = GrantSubject::Origin(SITE.into());
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        let row = store.browser_answer_row(&head(), &site, target).unwrap();
        assert!(row.is_some_and(|row| row.temporary_website()));
    }

    let legacy = failed_legacy();
    let reopened = fixture.open(&legacy);
    assert_eq!(legacy.reads.load(Ordering::Relaxed), 0);
    assert_eq!(reopened.live_rows(None, T).unwrap(), before);
    for target in [BrowserTarget::AgentProfile, BrowserTarget::UserBrowser] {
        assert_eq!(
            reopened.browser_answer_row(&head(), &site, target).unwrap(),
            None
        );
    }
}

#[test]
fn interleaved_rows_keep_their_order_even_on_a_failed_write() {
    let fixture = Fixture::new();
    let store = fixture.open(&empty_legacy());
    let mut choices = timed_choices().into_iter();
    let mut state = AgentGrantStoreState::default();
    for (i, timed) in [true, false, false, true, true, false, true, false]
        .into_iter()
        .enumerate()
    {
        let mut row = if timed {
            let mut row = choices.next().unwrap();
            row.granted_at_ms = T;
            row.expires_at_ms = Some(T + THIRTY_MINUTES_MS);
            row
        } else {
            permanent_app(&format!("app.example{i}"))
        };
        row.id = i.to_string();
        state.grants.push(row);
    }
    state.check().unwrap();
    let original = state.clone();
    for refuse in [true, false] {
        fixture.storage.fail.store(refuse, Ordering::Relaxed);
        let result = store.save_without_temporary_websites(
            &store.state.write(),
            &mut state,
            GrantWriteDirection::Widening,
        );
        assert_eq!(state, original);
        assert_eq!(result.is_err(), refuse);
        if refuse {
            assert!(!fixture.path.exists());
        } else {
            let ids: Vec<_> = fixture.saved().into_iter().map(|row| row.id).collect();
            assert_eq!(ids, ["1", "2", "5", "7"]);
        }
    }
}

#[test]
fn without_a_machine_identity_no_timed_website_row_is_saved() {
    let mut timed = browser(MACHINE);
    timed.granted_at_ms = T;
    timed.expires_at_ms = Some(T + 60_000);
    let mut permanent = browser(MACHINE);
    permanent.subject = StandingSubject::Origin(OTHER.into());
    permanent.consent_ref = "el-permanent".into();
    let source = legacy(vec![timed.clone(), permanent], vec![timed], Vec::new());
    let fixture = Fixture::new();
    let store =
        AgentGrants::open(fixture.storage.clone(), &source, None).with_clock(fixture.clock.clone());
    assert!(!store.revoke("unrelated", T).unwrap());
    let saved = fixture.saved();
    let [row] = saved.as_slice() else {
        panic!("expected only the permanent row, found {saved:?}");
    };
    assert_eq!(row.card_ref.as_deref(), Some("el-permanent"));
    assert_eq!(row.expires_at_ms, None);
}
