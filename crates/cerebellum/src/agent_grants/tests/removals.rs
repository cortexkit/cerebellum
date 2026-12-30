//! A permission that was removed stays removed, whatever the person answered before.

use super::*;
use crate::agent_grants::browser_answer::BrowserAnswerAdmission;
use crate::agent_grants::shared_rows::{RecordOf, SharedRow, SharedTerms};
use crate::browser_standing_grants::{ManualWallClock, WallClock};
use crate::cingulate_client::answer_time::{applying_card, AnswerTime, Moment, Raised};

const MINUTE: u64 = 60_000;
const DAY: u64 = 24 * 60 * MINUTE;
/// Later than today, so that a start never takes a removal for an old one by the real clock.
const WALL: u64 = 4_102_444_800_000;

const OWN: Option<BrowserTarget> = Some(BrowserTarget::AgentProfile);
const CHROME: Option<BrowserTarget> = Some(BrowserTarget::UserBrowser);

/// A computer whose module can be started again on the same files.
struct Computer {
    scratch: Scratch,
    wall: Arc<ManualWallClock>,
    uptime: Arc<TestWebsiteClock>,
}

impl Computer {
    fn new() -> Self {
        let uptime = TestWebsiteClock::new();
        uptime.set_ms(600 * MINUTE);
        Self {
            scratch: Scratch::new(),
            wall: Arc::new(ManualWallClock::at(WALL)),
            uptime,
        }
    }

    fn start(&self) -> AgentGrants {
        let storage = FilesystemAgentGrantStorage::new(self.scratch.0.join(AGENT_GRANT_STORE_FILE));
        AgentGrants::open_filesystem(storage, Some(MACHINE.into()))
            .with_clock(self.wall.clone())
            .with_fixture_clock(self.uptime.clone())
    }

    fn removals(&self) -> PathBuf {
        self.scratch.0.join(REMOVALS_FILE)
    }

    fn pass(&self, ms: u64) {
        self.wall.advance_ms(ms);
        self.uptime.advance_ms(ms);
    }

    /// A minute later than the last reading.
    fn next(&self) -> Moment {
        self.pass(MINUTE);
        Moment {
            uptime_ms: Some(self.uptime.now_ms()),
            wall_ms: self.wall.now_ms(),
        }
    }
}

fn origin(site: &str) -> GrantSubject {
    GrantSubject::Origin(site.into())
}

fn domain(name: &str) -> GrantSubject {
    GrantSubject::Domain(name.into())
}

fn grant(browser: Option<BrowserTarget>, subject: &GrantSubject, card: &str) -> AgentGrant {
    AgentGrant {
        subject: subject.clone(),
        browser_target: browser,
        max_level: 3,
        card_ref: Some(card.into()),
        team_id: None,
        designated_requirement: browser.is_none().then(|| "signed requirement".into()),
        ..row()
    }
}

fn has(store: &AgentGrants, row: &AgentGrant) -> bool {
    let rows = store.live_rows(None, store.now_ms()).unwrap();
    rows.iter().any(|saved| saved.card_ref == row.card_ref)
}

/// Apply an answer that was given at `at`. Returns whether it counts.
fn answer(store: &AgentGrants, row: AgentGrant, at: Moment, raised: Raised) -> bool {
    let time = AnswerTime::Answered(at.wall_ms);
    let now = store.now_ms();
    applying_card(time, at.uptime_ms, raised, || {
        if row.browser_target.is_some() {
            let batch = vec![(row.clone(), BrowserAnswerAdmission::Insert)];
            store
                .apply_browser_answer(batch, Some(at.wall_ms), now, None)
                .unwrap();
        } else {
            store.upsert_app_answer(row.clone(), now).unwrap();
        }
    });
    has(store, &row)
}

fn allow_and_remove(store: &AgentGrants, row: AgentGrant) {
    let id = store.upsert(row, store.now_ms()).unwrap();
    assert!(store.revoke(&id, store.now_ms()).unwrap());
}

/// Every pair of scopes, with and without a restart between the removal and the answer.
#[test]
fn an_older_answer_never_gives_back_a_part_of_what_was_removed() {
    let websites = [
        (origin("https://shop.example.com"), "s d a"),
        (origin("https://news.example.com"), "n d a"),
        (domain("example.com"), "s n d a"),
        (domain("example.org"), "o a"),
        (GrantSubject::AllSites, "s n d o a"),
    ];
    let computer = [
        (GrantSubject::App("app.one".into()), "1 w"),
        (GrantSubject::App("app.two".into()), "2 w"),
        (GrantSubject::WholeComputer, "1 2 w"),
    ];
    type Case<'a> = (
        Option<BrowserTarget>,
        &'a [(GrantSubject, &'a str)],
        &'a [&'a str],
    );
    let cases: [Case; 3] = [
        (OWN, &websites, &["s", "n", "d", "o", "a"]),
        (CHROME, &websites, &["s", "n", "d", "o", "a"]),
        (None, &computer, &["1", "2", "w"]),
    ];
    for (browser, scopes, names) in cases {
        for (removed, held_back) in scopes {
            for ((answered, _), name) in scopes.iter().zip(names) {
                for restart in [false, true] {
                    let case = format!("{removed:?}, then {answered:?}, restart: {restart}");
                    let computer = Computer::new();
                    let mut store = computer.start();
                    let older = computer.next();
                    computer.pass(MINUTE);
                    allow_and_remove(&store, grant(browser, removed, "removed"));
                    let newer = computer.next();
                    computer.pass(MINUTE);
                    if restart {
                        store = computer.start();
                    }
                    let raised = match (browser, restart) {
                        // An app's answer comes without a word about its card.
                        (None, _) => Raised::Unsaid,
                        (Some(_), true) => Raised::BeforeStart,
                        (Some(_), false) => Raised::AfterRemovals(0),
                    };
                    let counted = answer(&store, grant(browser, answered, "older"), older, raised);
                    let expected = !held_back.split(' ').any(|held| held == *name);
                    assert_eq!(counted, expected, "{case}");
                    if !counted {
                        let again = grant(browser, answered, "newer");
                        assert!(answer(&store, again, newer, raised), "{case}");
                    }
                }
            }
        }
    }
}

#[test]
fn a_removal_concerns_only_this_browser_and_this_fonso() {
    let computer = Computer::new();
    let store = computer.start();
    let older = computer.next();
    computer.pass(MINUTE);
    let site = domain("example.com");
    allow_and_remove(&store, grant(OWN, &site, "removed"));
    let raised = Raised::AfterRemovals(0);
    assert!(!answer(&store, grant(OWN, &site, "own"), older, raised));
    assert!(answer(
        &store,
        grant(CHROME, &site, "chrome"),
        older,
        raised
    ));
    let mut another = grant(OWN, &site, "another");
    another.holder = GrantHolder::Head {
        agent_id: "another".into(),
    };
    assert!(answer(&store, another, older, raised));
}

/// The module knows by itself that it raised a card after a removal. So the answer counts
/// also if the clocks say otherwise.
#[test]
fn an_answer_on_a_card_that_was_raised_after_the_removal_counts_whatever_the_clock_says() {
    let computer = Computer::new();
    let store = computer.start();
    let site = domain("example.com");
    let known = store.observe_website_time().removals_known;
    allow_and_remove(&store, grant(OWN, &site, "removed"));
    let at = computer.next();
    let behind = Moment {
        uptime_ms: None,
        wall_ms: at.wall_ms - DAY,
    };
    let row = grant(OWN, &site, "answer");
    assert!(!answer(
        &store,
        row.clone(),
        behind,
        Raised::AfterRemovals(known)
    ));
    let known = store.observe_website_time().removals_known;
    assert!(answer(&store, row, behind, Raised::AfterRemovals(known)));
}

/// The computer was started again after the answer, and its elapsed clock began anew. The
/// older answer has the higher reading of it.
#[test]
fn an_answer_from_an_earlier_run_of_the_computer_is_older() {
    let computer = Computer::new();
    let site = domain("example.com");
    let older = computer.next();
    computer.wall.advance_ms(10 * MINUTE);
    computer.uptime.set_ms(MINUTE);
    allow_and_remove(&computer.start(), grant(CHROME, &site, "removed"));
    computer.pass(700 * MINUTE);
    let store = computer.start();
    let row = grant(CHROME, &GrantSubject::AllSites, "older");
    assert!(!answer(&store, row, older, Raised::BeforeStart));
    let newer = computer.next();
    let row = grant(CHROME, &GrantSubject::AllSites, "newer");
    assert!(answer(&store, row, newer, Raised::BeforeStart));
}

/// What was removed before this start isn't known then, for no site and no app.
#[test]
fn without_a_readable_file_no_answer_from_before_the_start_counts() {
    for damaged in ["{", r#"{"version":2,"unknown_until":null,"removals":[]}"#] {
        let computer = Computer::new();
        let before = computer.next();
        fs::write(computer.removals(), damaged).unwrap();
        computer.pass(MINUTE);
        let store = computer.start();
        let site = grant(CHROME, &domain("example.com"), "site");
        let app = grant(None, &GrantSubject::App("app.one".into()), "app");
        let refused = |store: &AgentGrants| {
            assert!(!answer(store, site.clone(), before, Raised::BeforeStart));
            assert!(!answer(store, app.clone(), before, Raised::Unsaid));
        };
        refused(&store);
        assert_eq!(fs::read_to_string(computer.removals()).unwrap(), damaged);

        // An answer from now on counts, and the next removal writes a file again. That one
        // says since when it's complete.
        let between = computer.next();
        assert!(answer(&store, app.clone(), between, Raised::Unsaid));
        let other = domain("example.org");
        allow_and_remove(&store, grant(CHROME, &other, "removed"));
        store.revoke_matching(store.now_ms(), |_| true).unwrap();
        computer.pass(MINUTE);
        let store = computer.start();
        refused(&store);
        assert!(answer(&store, site, between, Raised::BeforeStart));
    }
}

#[test]
fn a_removal_is_deleted_after_a_week_and_brings_nothing_back() {
    let computer = Computer::new();
    let store = computer.start();
    let older = computer.next();
    computer.pass(MINUTE);
    let site = domain("example.com");
    allow_and_remove(&store, grant(CHROME, &site, "removed"));
    let names_the_site = || {
        let saved = fs::read_to_string(computer.removals()).unwrap();
        saved.contains("example.com")
    };
    computer.pass(6 * DAY);
    drop(computer.start());
    assert!(names_the_site());
    computer.pass(2 * DAY);
    let store = computer.start();
    assert!(!names_the_site());
    // Such an answer can't arrive any more, unless the computer's clock was wrong.
    let row = grant(CHROME, &site, "older");
    assert!(!answer(&store, row, older, Raised::BeforeStart));
}

/// The clock shows a month too much for a while.
#[test]
fn a_clock_that_is_ahead_doesnt_delete_what_was_removed_since_the_start() {
    let computer = Computer::new();
    let store = computer.start();
    let older = computer.next();
    computer.pass(MINUTE);
    let site = domain("example.com");
    allow_and_remove(&store, grant(OWN, &site, "removed"));
    computer.wall.advance_ms(30 * DAY);
    allow_and_remove(&store, grant(OWN, &domain("example.org"), "other"));
    computer.pass(MINUTE);
    let row = grant(OWN, &site, "older");
    assert!(!answer(&store, row, older, Raised::AfterRemovals(0)));
}

/// Taking a permission away comes first. That the file can't be written is said, and the
/// next attempt writes it.
#[test]
fn a_removal_that_cant_be_saved_still_removes_and_is_saved_later() {
    let computer = Computer::new();
    let store = computer.start();
    let older = computer.next();
    computer.pass(MINUTE);
    let site = domain("example.com");
    let id = store
        .upsert(grant(OWN, &site, "removed"), store.now_ms())
        .unwrap();
    fs::create_dir(computer.removals()).unwrap();
    assert!(matches!(
        store.revoke(&id, store.now_ms()),
        Err(AgentGrantStoreError::WriteFailed { .. })
    ));
    assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), []);
    let row = grant(OWN, &site, "older");
    assert!(!answer(
        &store,
        row.clone(),
        older,
        Raised::AfterRemovals(0)
    ));

    fs::remove_dir(computer.removals()).unwrap();
    assert!(!store.revoke(&id, store.now_ms()).unwrap());
    computer.pass(MINUTE);
    assert!(!answer(&computer.start(), row, older, Raised::BeforeStart));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(computer.removals())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

fn shared(record: &str, subject: GrantSubject) -> SharedRow {
    let terms = SharedTerms {
        index: 0,
        agent_id: "head".into(),
        subject,
        severity: crate::authorization::Severity::new(3, false, false),
        hazards: &[],
        granted_at_ms: WALL,
    };
    let record = RecordOf {
        grant_id: record.into(),
        record_digest: "digest".into(),
        row_key: "key".into(),
        computers: vec![],
    };
    SharedRow::new(MACHINE, terms, record, false).unwrap()
}

/// A permission for several computers that was removed is one, too. One that a new
/// permission replaces wasn't removed.
#[test]
fn a_removed_shared_permission_holds_back_older_answers_and_a_replaced_one_doesnt() {
    for replaced in [false, true] {
        let computer = Computer::new();
        let store = computer.start();
        let older = computer.next();
        computer.pass(MINUTE);
        store.publish_shared(Some(vec![shared("first", domain("example.com"))]), &[]);
        let next: Vec<_> = replaced
            .then(|| shared("second", GrantSubject::AllSites))
            .into_iter()
            .collect();
        store
            .note_removed(store.shared_taken_away(Some(&next), &[]))
            .unwrap();
        store.publish_shared(Some(next), &[]);
        let row = grant(OWN, &GrantSubject::AllSites, "older");
        let counted = answer(&store, row, older, Raised::AfterRemovals(0));
        assert_eq!(counted, replaced);
    }
}

fn is_unread(store: &AgentGrants, row: AgentGrant, at: Moment) -> bool {
    let now = store.now_ms();
    let raised = Raised::AfterRemovals(0);
    let error = applying_card(
        AnswerTime::Answered(at.wall_ms),
        at.uptime_ms,
        raised,
        || match row.browser_target {
            Some(_) => {
                let batch = vec![(row, BrowserAnswerAdmission::Insert)];
                store
                    .apply_browser_answer(batch, Some(at.wall_ms), now, None)
                    .err()
            }
            None => store.upsert_app_answer(row, now).err(),
        },
    );
    error == Some(AgentGrantStoreError::RemovalsUnread)
}

/// Every kind of answer that lasts, whoever applies it.
#[tokio::test]
async fn while_removals_wait_in_the_queue_no_answer_writes_a_row() {
    let computer = Computer::new();
    let store = computer.start();
    let at = computer.next();
    for (browser, subject) in [
        (OWN, domain("example.com")),
        (OWN, GrantSubject::AllSites),
        (CHROME, origin("https://example.com")),
        (CHROME, GrantSubject::AllSites),
        (None, GrantSubject::App("app.one".into())),
        (None, GrantSubject::WholeComputer),
    ] {
        store.revoke_drain.begin();
        let row = grant(browser, &subject, "answer");
        assert!(is_unread(&store, row.clone(), at), "{subject:?}");
        // For 30 minutes, too.
        if browser.is_none() {
            let timed = AgentGrant {
                granted_at_ms: at.wall_ms,
                expires_at_ms: Some(at.wall_ms + 30 * MINUTE),
                ..row.clone()
            };
            assert!(is_unread(&store, timed, at), "{subject:?}");
        }
        assert_eq!(store.live_rows(None, store.now_ms()).unwrap(), []);
        crate::grant_revokes::tests::read_empty_queue(&store).await;
        let raised = Raised::AfterRemovals(0);
        assert!(answer(&store, row, at, raised), "{subject:?}");
        store.revoke_matching(store.now_ms(), |_| true).unwrap();
        computer.uptime.advance_ms(MINUTE);
        computer.wall.advance_ms(MINUTE);
        return_to_unknown(&store);
    }
}

/// Forget what was removed so far, so that the next case starts afresh.
fn return_to_unknown(store: &AgentGrants) {
    store.state.write().removals.remove_agent("head").unwrap();
}

/// Carry out a removal that was asked for at `asked_ms`. Returns the cards of the rows that
/// are left.
fn remove_late(store: &AgentGrants, id: &str, asked_ms: u64) -> Vec<String> {
    let now = store.now_ms();
    store
        .revoke_with_stopping(id, now, Some(asked_ms), |_| {})
        .unwrap();
    let left = store.live_rows(None, now).unwrap();
    left.into_iter().filter_map(|row| row.card_ref).collect()
}

/// The queue can't be reached for a while, so the removal comes long after the person
/// asked for it. The row that it names is a site. The other one is for all public sites.
#[test]
fn a_late_removal_takes_what_an_older_answer_wrote_since() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        OlderAnswerWrittenSince,
        WrittenSinceWhileTheClockWasSetBack,
        OnThePageAlready,
        AnsweredAfterwards,
        AnotherBrowser,
        AnotherFonso,
    }
    use Case::*;
    for case in [
        OlderAnswerWrittenSince,
        WrittenSinceWhileTheClockWasSetBack,
        OnThePageAlready,
        AnsweredAfterwards,
        AnotherBrowser,
        AnotherFonso,
    ] {
        let computer = Computer::new();
        let store = computer.start();
        let site = grant(CHROME, &domain("example.com"), "site");
        let id = store.upsert(site, store.now_ms()).unwrap();
        let mut other = grant(CHROME, &GrantSubject::AllSites, "other");
        match case {
            AnotherBrowser => other.browser_target = OWN,
            AnotherFonso => {
                other.holder = GrantHolder::Head {
                    agent_id: "another".into(),
                }
            }
            _ => {}
        }
        let write = |at| assert!(answer(&store, other.clone(), at, Raised::AfterRemovals(0)));
        let older = computer.next();
        if case == OnThePageAlready {
            write(older);
        }
        let asked = computer.next();
        match case {
            OnThePageAlready => {}
            AnsweredAfterwards => write(computer.next()),
            WrittenSinceWhileTheClockWasSetBack => {
                computer.pass(MINUTE);
                // Later than the answer, so that it's accepted, and before the removal.
                computer.wall.set_ms_for_test(asked.wall_ms - 1);
                write(older);
            }
            _ => {
                computer.pass(MINUTE);
                write(older);
            }
        }
        computer.pass(10 * MINUTE);
        let left = remove_late(&store, &id, asked.wall_ms);
        let goes = matches!(
            case,
            OlderAnswerWrittenSince | WrittenSinceWhileTheClockWasSetBack
        );
        let expected: &[&str] = if goes { &[] } else { &["other"] };
        assert_eq!(left, expected, "{case:?}");
        if goes {
            let again = grant(CHROME, &GrantSubject::AllSites, "again");
            assert!(!answer(&store, again, older, Raised::AfterRemovals(0)));
        }
    }
}

/// The module was started again since. The rows from before tell only when their file was
/// written last.
#[test]
fn after_a_start_a_late_removal_leaves_what_was_on_the_page() {
    for written_since in [false, true] {
        let computer = Computer::new();
        let store = computer.start();
        let app = grant(None, &GrantSubject::App("app.one".into()), "app");
        let id = store
            .upsert(
                grant(CHROME, &domain("example.com"), "site"),
                store.now_ms(),
            )
            .unwrap();
        store.upsert(app, store.now_ms()).unwrap();
        let older = computer.next();
        let public = grant(CHROME, &GrantSubject::AllSites, "public");
        assert!(answer(&store, public, older, Raised::AfterRemovals(0)));
        drop(store);
        let asked = computer.next();
        let saved = if written_since {
            computer.next().wall_ms
        } else {
            older.wall_ms
        };
        let file = computer.scratch.0.join(AGENT_GRANT_STORE_FILE);
        let file = fs::File::options().write(true).open(file).unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_millis(saved))
            .unwrap();
        // Windows can't replace a file that is still open.
        drop(file);
        computer.pass(MINUTE);
        let left = remove_late(&computer.start(), &id, asked.wall_ms);
        if written_since {
            assert_eq!(left, ["app"]);
        } else {
            assert_eq!(left, ["app", "public"]);
        }
    }
}

/// A row for 30 minutes ends with the module, so after a start nobody can say what the
/// removal was about.
#[test]
fn after_the_removal_of_a_row_that_is_gone_no_older_answer_counts() {
    let computer = Computer::new();
    let store = computer.start();
    let older = computer.next();
    let asked = computer.next();
    computer.pass(MINUTE);
    let store_now = store.now_ms();
    let gone = store
        .revoke_with_stopping("grt_gone", store_now, Some(asked.wall_ms), |_| {})
        .unwrap();
    assert_eq!(gone.0, crate::permission_revoke::RevokeOutcome::NotFound);
    drop(store);
    let store = computer.start();
    let site = grant(CHROME, &domain("example.com"), "older");
    assert!(!answer(&store, site.clone(), older, Raised::BeforeStart));
    let newer = computer.next();
    assert!(answer(&store, site, newer, Raised::BeforeStart));
}

/// The person brings a backup of this computer back that is older than some removals.
#[test]
fn what_was_removed_since_a_backup_doesnt_come_back_with_it() {
    let computer = Computer::new();
    let store = computer.start();
    let row = |name: &str, at: Moment| AgentGrant {
        granted_at_ms: at.wall_ms,
        ..grant(OWN, &domain(name), name)
    };
    let allow = |store: &AgentGrants, name: &str| {
        let row = row(name, computer.next());
        (store.upsert(row.clone(), store.now_ms()).unwrap(), row)
    };
    let (removed_id, removed) = allow(&store, "example.com");
    let (_, kept) = allow(&store, "example.org");
    let (first, _) = allow(&store, "example.net");
    computer.next();
    assert!(store.revoke(&first, store.now_ms()).unwrap());
    let (_, again) = allow(&store, "example.net");
    drop(store);

    let backup = Scratch::new();
    for file in [AGENT_GRANT_STORE_FILE, REMOVALS_FILE] {
        std::fs::copy(computer.scratch.0.join(file), backup.0.join(file)).unwrap();
    }
    let store = computer.start();
    computer.next();
    assert!(store.revoke(&removed_id, store.now_ms()).unwrap());
    drop(store);
    // The backup stands where the data was, and that is set aside.
    let earlier = Scratch::new();
    for file in [AGENT_GRANT_STORE_FILE, REMOVALS_FILE] {
        std::fs::rename(computer.scratch.0.join(file), earlier.0.join(file)).unwrap();
        std::fs::copy(backup.0.join(file), computer.scratch.0.join(file)).unwrap();
    }
    assert!(has(&computer.start(), &removed), "in the backup it's there");
    crate::agent_grants::take_over_restored(&computer.scratch.0, &earlier.0).unwrap();

    let store = computer.start();
    assert!(!has(&store, &removed));
    assert!(has(&store, &kept));
    assert!(has(&store, &again), "allowed again after that removal");
    drop(store);

    // Without the earlier list everything is as it was at the time of the backup.
    std::fs::copy(
        backup.0.join(AGENT_GRANT_STORE_FILE),
        computer.scratch.0.join(AGENT_GRANT_STORE_FILE),
    )
    .unwrap();
    std::fs::remove_file(earlier.0.join(REMOVALS_FILE)).unwrap();
    crate::agent_grants::take_over_restored(&computer.scratch.0, &earlier.0).unwrap();
    assert!(has(&computer.start(), &removed));
}
