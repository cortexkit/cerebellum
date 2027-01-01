//! What couldn't be removed is tried again without a change from outside, and
//! nothing is timed when nothing is left. The clock of these tests goes on only
//! while everything waits, so no test waits for real.

use std::sync::atomic::AtomicBool;

use tokio::{
    sync::watch,
    time::{sleep, Instant},
};

use super::*;
use crate::{
    ability_catalog::reconcile::{tests::hold_commit, Reconciler},
    ability_grants::{turn_on::AbilityVersion, GuardRefusal, InvocationGuard},
    ability_tests::catalog::service_fixture::Home as Abilities,
};

const HOUR: Duration = Duration::from_secs(60 * 60);

/// Runs the work until `script` ends.
async fn while_running(
    planes: &Planes,
    entorhinal: &Entorhinal,
    changes: watch::Receiver<()>,
    script: impl std::future::Future<Output = ()>,
) {
    tokio::select! {
        () = run(planes, entorhinal, changes) => panic!("the work ended"),
        () = script => {}
    }
}

/// A start of the module with installed abilities.
fn start_with_abilities(home: &Home, abilities: &Abilities) -> (Planes, Arc<Reconciler>) {
    let install = abilities.load().install;
    let mut planes = home.start();
    planes.catalog = Some(crate::ability_tests::catalog::service_fixture::consumer(
        &install,
    ));
    (planes, install)
}

#[tokio::test(start_paused = true)]
async fn permission_that_an_update_kept_is_removed_later_without_a_change() {
    let (home, abilities) = (Home::new().await, Abilities::new());
    let (planes, install) = start_with_abilities(&home, &abilities);
    let entorhinal = Entorhinal::with_gone(false);
    let (_changed, changes) = watch::channel(());
    let busy = hold_commit(&install).unwrap();
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(Duration::from_secs(30)).await;
        let left = home.files_naming(GONE);
        assert!(left.contains(&"ability-grants.json".to_owned()), "{left:?}");
        // The other stores don't wait for the update.
        assert!(!left.contains(&"agent-grants.json".to_owned()), "{left:?}");
        // Neither does the end of the permission itself.
        let store = planes.management.abilities.ability_grants.as_ref().unwrap();
        assert_eq!(store.snapshot(GONE, ABILITY).unwrap().row, None);
        drop(busy);

        sleep(Duration::from_secs(60)).await;
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        assert!(!health_says_browser_left(&planes));
        // Nothing is left, so no further pass comes by itself.
        sleep(24 * HOUR).await;
        assert_eq!(entorhinal.listed_after(start), [0, 60]);
    })
    .await;
}

/// The update keeps the row, so nothing else tells the call.
#[tokio::test(start_paused = true)]
async fn running_ability_call_ends_at_once_although_an_update_keeps_the_permission() {
    let (home, abilities) = (Home::new().await, Abilities::new());
    let (planes, install) = start_with_abilities(&home, &abilities);
    let store = planes.management.abilities.ability_grants.as_ref().unwrap();
    let saved = store.snapshot(GONE, ABILITY).unwrap();
    let row = saved.row.unwrap();
    let version = AbilityVersion {
        ability: ABILITY.into(),
        reach_digest: row.reach_digest.clone(),
        reach: row.reach.clone(),
        acts: row.acts_allowed,
    };
    let call = InvocationGuard::bind(store, &row, saved.stamp, version, None, None).unwrap();
    let (_changed, changes) = watch::channel(());
    let _busy = hold_commit(&install).unwrap();
    while_running(&planes, &Entorhinal::with_gone(false), changes, async {
        let refusal = tokio::time::timeout(Duration::from_secs(30), call.wait_for_refusal()).await;
        assert_eq!(refusal.unwrap(), GuardRefusal::GrantChanged);
        let left = home.files_naming(GONE);
        assert!(left.contains(&"ability-grants.json".to_owned()), "{left:?}");
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn attempts_come_after_1_5_30_and_then_every_60_minutes() {
    let (home, abilities) = (Home::new().await, Abilities::new());
    let (planes, install) = start_with_abilities(&home, &abilities);
    let entorhinal = Entorhinal::with_gone(false);
    let (changed, changes) = watch::channel(());
    let busy = hold_commit(&install).unwrap();
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(3 * HOUR).await;
        let mut minutes = vec![0, 1, 6, 36, 96, 156];
        let seen = || -> Vec<u64> {
            let seconds = entorhinal.listed_after(start);
            seconds.into_iter().map(|at| at / 60).collect()
        };
        assert_eq!(seen(), minutes);

        // The next one leaves nothing, and the waits start over.
        drop(busy);
        sleep(9 * HOUR).await;
        minutes.push(216);
        assert_eq!(seen(), minutes);
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        let _busy = hold_commit(&install).unwrap();
        planes
            .deleted_fonsos
            .state()
            .unfinished
            .insert(GONE.to_owned());
        changed.send_replace(());
        sleep(Duration::from_secs(5 * 60)).await;
        minutes.extend([12 * 60, 12 * 60 + 1]);
        assert_eq!(seen(), minutes);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn browser_that_was_left_is_removed_later_without_a_change() {
    let home = Home::new().await;
    let planes = home.start();
    let mut locks = ProfileCustodyLocks::open_filesystem(home.0.join("browser")).unwrap();
    let holder = locks.mint_holder().unwrap();
    let ProfileCustodyAcquisition::Acquired(claim) = locks
        .acquire(ProfileCustodyKey::durable(GONE), holder)
        .unwrap()
    else {
        panic!("the profile was already held")
    };
    let entorhinal = Entorhinal::with_gone(false);
    let (_changed, changes) = watch::channel(());
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(Duration::from_secs(30)).await;
        assert!(health_says_browser_left(&planes));
        locks.release_exact(&claim).unwrap();
        sleep(24 * HOUR).await;
        assert!(!health_says_browser_left(&planes));
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        assert_eq!(entorhinal.listed_after(start), [0, 60]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn card_whose_withdrawal_could_not_be_saved_is_withdrawn_later_without_a_change() {
    /// Can't be written until `writable` is set.
    struct Registry(FileRegistryStore, AtomicBool);
    impl RegistryStore for Registry {
        fn load(&self) -> Result<Vec<RaisedCard>, String> {
            self.0.load()
        }
        fn save(&self, cards: &[RaisedCard]) -> Result<(), String> {
            if self.1.load(Ordering::SeqCst) {
                self.0.save(cards)
            } else {
                Err("not writable".into())
            }
        }
    }
    let home = Home::new().await;
    let file = FileRegistryStore::new(home.0.join("journal/raised.json"));
    file.save(&[card(GONE), card(OTHER)]).unwrap();
    let registry = Arc::new(Registry(file, AtomicBool::new(false)));
    let planes = home
        .start()
        .with_cingulate(Arc::new(ScriptedCingulate::new()), registry.clone());
    let entorhinal = Entorhinal::with_gone(false);
    let (_changed, changes) = watch::channel(());
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(Duration::from_secs(30)).await;
        // Only the card is left.
        assert_eq!(home.files_naming(GONE), ["raised.json"]);
        registry.1.store(true, Ordering::SeqCst);
        sleep(24 * HOUR).await;
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        assert_eq!(registry.load().unwrap().len(), 1);
        assert_eq!(entorhinal.listed_after(start), [0, 60]);
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn sign_in_record_that_could_not_be_removed_is_removed_later_without_a_change() {
    let home = Home::new().await;
    let planes = home.start();
    // A folder in its place keeps the file from being written.
    let file = home.0.join("browser/signed-in-domains.json");
    fs::remove_file(&file).unwrap();
    fs::create_dir(&file).unwrap();
    let entorhinal = Entorhinal::with_gone(false);
    let (_changed, changes) = watch::channel(());
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(Duration::from_secs(30)).await;
        assert!(planes.signed_in.agents().contains(GONE));
        assert!(!health_says_browser_left(&planes));
        fs::remove_dir(&file).unwrap();
        sleep(24 * HOUR).await;
        assert_eq!(planes.signed_in.agents(), [OTHER.to_owned()].into());
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        assert_eq!(entorhinal.listed_after(start), [0, 60]);
    })
    .await;
}

/// When the passes of the first hour come, in seconds.
const FIRST_HOUR: [u64; 4] = [0, 60, 6 * 60, 36 * 60];

/// The question about the Fonso gets no answer once, and the registry doesn't
/// change again.
#[tokio::test(start_paused = true)]
async fn deletion_is_not_missed_when_the_question_about_it_got_no_answer() {
    for silence in [Answer::Transport, Answer::Never] {
        let home = Home::new().await;
        let planes = home.start();
        let entorhinal = Entorhinal::with_gone(false);
        let retired = Answer::Reply(replies::retired(GONE));
        entorhinal.resolve_about(GONE, vec![silence, retired]);
        let (_changed, changes) = watch::channel(());
        while_running(&planes, &entorhinal, changes, async {
            sleep(Duration::from_secs(30)).await;
            assert!(!planes.deleted_fonsos.has_ended(GONE));
            // Nothing says that a Fonso was deleted, so neither does health.
            assert!(!health_says_browser_left(&planes));
            sleep(2 * HOUR).await;
            assert_eq!(home.files_naming(GONE), Vec::<String>::new());
            sleep(24 * HOUR).await;
            // Everything was answered then, so no further pass came by itself.
            assert_eq!(entorhinal.count("agent.list"), 2);
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn deletion_is_not_missed_when_a_page_of_the_list_got_no_answer() {
    let first_page = replies::page(&[OTHER], &[], Some("next"));
    for unread in [
        vec![Answer::Transport],
        vec![Answer::Never],
        vec![Answer::Refused("invalid_cursor")],
        vec![first_page.clone(), Answer::Transport],
        vec![first_page.clone(), Answer::Reply(json!({"agents": 3}))],
        // The same cursor again.
        vec![first_page.clone(), first_page.clone()],
    ] {
        let home = Home::new().await;
        let planes = home.start();
        let entorhinal = Entorhinal::with_gone(false);
        let case = format!("{unread:?}");
        entorhinal.list(unread);
        let (_changed, changes) = watch::channel(());
        while_running(&planes, &entorhinal, changes, async {
            sleep(Duration::from_secs(30)).await;
            assert!(!planes.deleted_fonsos.has_ended(GONE), "{case}");
            assert!(!health_says_browser_left(&planes), "{case}");
            entorhinal.list(vec![replies::page(&[OTHER], &[GONE], None)]);
            sleep(2 * HOUR).await;
            assert_eq!(home.files_naming(GONE), Vec::<String>::new(), "{case}");
        })
        .await;
    }
}

#[tokio::test(start_paused = true)]
async fn unanswered_questions_are_asked_again_at_the_same_times_as_leftovers_are_tried() {
    let home = Home::new().await;
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![Answer::Transport]);
    let (_changed, changes) = watch::channel(());
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(HOUR).await;
        assert_eq!(entorhinal.listed_after(start), FIRST_HOUR);
        entorhinal.list(vec![replies::page(&[GONE, OTHER], &[], None)]);
        sleep(24 * HOUR).await;
        // An answered pass ends the timer although no Fonso was deleted.
        assert_eq!(entorhinal.listed_after(start).len(), FIRST_HOUR.len() + 1);
    })
    .await;
}

/// Without anything saved there is nothing that a deletion would remove.
#[tokio::test(start_paused = true)]
async fn unanswered_question_sets_no_timer_when_nothing_is_saved_here() {
    let planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![Answer::Transport]);
    let (_changed, changes) = watch::channel(());
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(24 * HOUR).await;
        assert_eq!(entorhinal.listed_after(start), [0]);
    })
    .await;
}

/// An earlier start knew that the Fonso is gone and stopped. Agents and
/// Projects can't be reached for a while.
#[tokio::test(start_paused = true)]
async fn removal_of_an_earlier_start_is_finished_when_agents_and_projects_answers() {
    let home = Home::new().await;
    let planes = home.start();
    planes.deleted_fonsos.remember(GONE);
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    entorhinal.list(vec![Answer::Transport]);
    entorhinal.resolve(Answer::Transport);
    let (_changed, changes) = watch::channel(());
    while_running(&planes, &entorhinal, changes, async {
        sleep(2 * HOUR).await;
        assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
        entorhinal.list(vec![replies::page(&[OTHER], &[GONE], None)]);
        entorhinal.resolve(Answer::Reply(replies::retired(GONE)));
        sleep(HOUR).await;
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    })
    .await;
}

/// Everything of the Fonso is gone, but not even a restart may forget that it
/// was deleted. Nobody has to be asked again for that.
#[tokio::test(start_paused = true)]
async fn id_that_could_not_be_saved_is_saved_later_without_a_change() {
    let home = Home::new().await;
    // A folder in its place keeps the file from being written.
    let file = home.0.join("journal").join(ENDED_FILE);
    fs::create_dir(&file).unwrap();
    let planes = home.start();
    let entorhinal = Entorhinal::with_gone(false);
    let (_changed, changes) = watch::channel(());
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(Duration::from_secs(30)).await;
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        fs::remove_dir(&file).unwrap();
        entorhinal.list(vec![Answer::Transport]);
        sleep(Duration::from_secs(60)).await;
        assert!(home.start().deleted_fonsos.has_ended(GONE));
        assert_eq!(entorhinal.count("agent.resolve"), 1);
        entorhinal.list(vec![replies::page(&[OTHER], &[GONE], None)]);
        sleep(24 * HOUR).await;
        assert_eq!(entorhinal.listed_after(start), [0, 60, 6 * 60]);
    })
    .await;
}

#[tokio::test]
async fn everything_that_can_be_left_leads_to_another_attempt() {
    let ended = Ended::default();
    assert!(!ended.has_something_left());
    ended.agents().insert(GONE);
    assert!(ended.has_something_left(), "the id isn't saved");
    ended.save_ended();
    assert!(!ended.has_something_left());
    let leave: [fn(&mut State); 4] = [
        |state| state.unanswered = true,
        |state| state.unfinished = [GONE.to_owned()].into(),
        |state| state.browsers_left = [GONE.to_owned()].into(),
        |state| state.folders_left = true,
    ];
    for leave in leave {
        let ended = Ended::default();
        leave(&mut ended.state());
        assert!(ended.has_something_left());
    }
}

/// Two questions in a row without an answer end the questions of that pass,
/// while an answer that is still fresh still leads to its removal.
#[tokio::test(start_paused = true)]
async fn two_silent_answers_in_a_row_stop_questions_but_not_fresh_removals() {
    const THIRD: &str = "agent_00000000000000cc";
    const FOURTH: &str = "agent_00000000000000dd";
    let home = Home::new().await;
    let planes = home.start();
    let entorhinal = Entorhinal::default();
    entorhinal.list(vec![replies::page(
        &[],
        &[GONE, OTHER, THIRD, FOURTH],
        None,
    )]);
    entorhinal.resolve_about(GONE, vec![Answer::Reply(replies::retired(GONE))]);
    // A transport failure is `NoAnswer` too, and unlike `Never` it doesn't use
    // up the wait budget: the answer about `GONE` is still fresh afterwards.
    entorhinal.resolve_about(OTHER, vec![Answer::Transport]);
    entorhinal.resolve_about(THIRD, vec![Answer::Transport]);
    entorhinal.resolve_about(FOURTH, vec![Answer::Reply(replies::retired(FOURTH))]);

    sweep(&planes, &entorhinal).await;

    assert_eq!(entorhinal.resolved(), [GONE, OTHER, THIRD]);
    assert_eq!(entorhinal.count("agent.resolve"), 3);
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert!(!home.files_naming(OTHER).is_empty());
    assert!(planes.deleted_fonsos.has_ended(GONE));
    assert!(!planes.deleted_fonsos.has_ended(OTHER));
    assert!(planes.deleted_fonsos.has_something_left());
}

/// Only two unanswered questions in a row stop a pass. An answer that says
/// anything — gone, live or unclear — breaks the row.
#[tokio::test(start_paused = true)]
async fn one_silent_answer_between_two_real_ones_does_not_end_the_questions() {
    const THIRD: &str = "agent_00000000000000cc";
    const FOURTH: &str = "agent_00000000000000dd";
    for between in [
        Answer::Reply(replies::retired(OTHER)),
        Answer::Reply(replies::live(OTHER)),
        Answer::Refused("invalid_request"),
    ] {
        let case = format!("{between:?}");
        let planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
        let entorhinal = Entorhinal::default();
        entorhinal.list(vec![replies::page(
            &[],
            &[GONE, OTHER, THIRD, FOURTH],
            None,
        )]);
        entorhinal.resolve_about(GONE, vec![Answer::Never]);
        entorhinal.resolve_about(OTHER, vec![between]);
        entorhinal.resolve_about(THIRD, vec![Answer::Transport]);
        entorhinal.resolve_about(FOURTH, vec![Answer::Reply(replies::retired(FOURTH))]);

        sweep(&planes, &entorhinal).await;

        assert_eq!(
            entorhinal.resolved(),
            [GONE, OTHER, THIRD, FOURTH],
            "{case}"
        );
        assert!(planes.deleted_fonsos.has_ended(FOURTH), "{case}");
        // Nothing is saved here, yet the unanswered questions keep the timer.
        assert!(planes.deleted_fonsos.state().unanswered, "{case}");
        assert!(planes.deleted_fonsos.has_something_left(), "{case}");
    }
}

/// Fonsos that gave no answer are asked after the others in the next pass, and
/// an answer in any way — here "live" — takes a Fonso out of that group again.
#[tokio::test(start_paused = true)]
async fn silent_fonsos_are_asked_last_next_pass_and_leave_that_when_answered() {
    const THIRD: &str = "agent_00000000000000cc";
    const FOURTH: &str = "agent_00000000000000dd";
    let home = Home::new().await;
    let planes = home.start();
    let entorhinal = Entorhinal::default();
    entorhinal.list(vec![replies::page(
        &[],
        &[GONE, OTHER, THIRD, FOURTH],
        None,
    )]);
    entorhinal.resolve_about(
        GONE,
        vec![
            Answer::Never,
            Answer::Reply(replies::live(GONE)),
            Answer::Reply(replies::retired(GONE)),
        ],
    );
    entorhinal.resolve_about(
        OTHER,
        vec![
            Answer::Transport,
            Answer::Never,
            Answer::Reply(replies::retired(OTHER)),
        ],
    );
    entorhinal.resolve_about(THIRD, vec![Answer::Refused("invalid_request")]);
    entorhinal.resolve_about(FOURTH, vec![Answer::Reply(replies::live(FOURTH))]);

    // Pass 1: `GONE` and `OTHER` don't answer, so `THIRD` and `FOURTH` aren't asked.
    sweep(&planes, &entorhinal).await;
    assert_eq!(entorhinal.resolved(), [GONE, OTHER]);
    assert!(!home.files_naming(GONE).is_empty());

    // Pass 2: `THIRD` and `FOURTH` haven't given no answer, so they go first.
    // `GONE` answers "live" and leaves the silent group; `OTHER` doesn't answer.
    sweep(&planes, &entorhinal).await;
    assert_eq!(
        entorhinal.resolved(),
        [GONE, OTHER, THIRD, FOURTH, GONE, OTHER]
    );
    assert!(!home.files_naming(GONE).is_empty());

    // Pass 3: only `OTHER` is still in the silent group, so it goes last.
    sweep(&planes, &entorhinal).await;
    assert_eq!(
        entorhinal.resolved(),
        [GONE, OTHER, THIRD, FOURTH, GONE, OTHER, GONE, THIRD, FOURTH, OTHER]
    );
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.files_naming(OTHER), Vec::<String>::new());
    assert!(!planes.deleted_fonsos.has_something_left());
}

/// When two silences stop the pass, an earlier answer that has got old by then
/// is neither used for a removal nor asked for again in this pass. It waits for
/// the next pass, where answering Fonsos are asked before silent ones.
#[tokio::test(start_paused = true)]
async fn a_stale_answer_after_two_silences_waits_for_the_next_pass_without_a_question() {
    const THIRD: &str = "agent_00000000000000cc";
    const FOURTH: &str = "agent_00000000000000dd";
    let home = Home::new().await;
    let planes = home.start();
    let entorhinal = Entorhinal::default();
    entorhinal.list(vec![replies::page(
        &[],
        &[GONE, OTHER, THIRD, FOURTH],
        None,
    )]);
    entorhinal.resolve_about(GONE, vec![Answer::Reply(replies::retired(GONE))]);
    entorhinal.resolve_about(
        OTHER,
        vec![Answer::Never, Answer::Reply(replies::live(OTHER))],
    );
    entorhinal.resolve_about(
        THIRD,
        vec![Answer::Never, Answer::Reply(replies::retired(THIRD))],
    );
    entorhinal.resolve_about(FOURTH, vec![Answer::Reply(replies::retired(FOURTH))]);

    sweep(&planes, &entorhinal).await;

    // Two timeouts of 19 s each make the answer about `GONE` older than
    // `ANSWER_LASTS`, and the pass has stopped asking.
    assert_eq!(entorhinal.resolved(), [GONE, OTHER, THIRD]);
    assert_eq!(entorhinal.count("agent.resolve"), 3);
    assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
    assert!(!home.files_naming(OTHER).is_empty());
    assert!(planes.deleted_fonsos.has_ended(GONE));
    assert!(planes.deleted_fonsos.state().unanswered);
    assert!(planes.deleted_fonsos.has_something_left());

    sweep(&planes, &entorhinal).await;

    assert_eq!(
        entorhinal.resolved(),
        [GONE, OTHER, THIRD, GONE, FOURTH, OTHER, THIRD]
    );
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert!(!home.files_naming(OTHER).is_empty());
    assert!(!planes.deleted_fonsos.has_ended(OTHER));
    assert!(!planes.deleted_fonsos.has_something_left());
}

/// Questions right before a removal count towards two silences in a row too.
/// Once that second silence comes, later stale answers are left unasked and
/// unremoved, while a fresh answer still leads to its removal without asking.
#[tokio::test(start_paused = true)]
async fn pre_removal_silences_stop_questions_and_leave_stale_but_not_fresh_removals() {
    const STALE_A: &str = "agent_0000000000000a01";
    const SILENT_1: &str = "agent_0000000000000a02";
    const STALE_B: &str = "agent_0000000000000a03";
    const SILENT_2: &str = "agent_0000000000000a04";
    const STALE_C: &str = "agent_0000000000000a05";
    const SILENT_3: &str = "agent_0000000000000a06";
    const FRESH_D: &str = "agent_0000000000000a07";
    let planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    let entorhinal = Entorhinal::default();
    let order = [
        STALE_A, SILENT_1, STALE_B, SILENT_2, STALE_C, SILENT_3, FRESH_D,
    ];
    entorhinal.list(vec![replies::page(&[], &order, None)]);
    entorhinal.resolve_about(
        STALE_A,
        vec![Answer::Reply(replies::retired(STALE_A)), Answer::Transport],
    );
    entorhinal.resolve_about(SILENT_1, vec![Answer::Never]);
    entorhinal.resolve_about(
        STALE_B,
        vec![Answer::Reply(replies::retired(STALE_B)), Answer::Transport],
    );
    entorhinal.resolve_about(SILENT_2, vec![Answer::Never]);
    entorhinal.resolve_about(STALE_C, vec![Answer::Reply(replies::retired(STALE_C))]);
    entorhinal.resolve_about(SILENT_3, vec![Answer::Never]);
    entorhinal.resolve_about(FRESH_D, vec![Answer::Reply(replies::retired(FRESH_D))]);

    sweep(&planes, &entorhinal).await;

    // The three timeouts never come twice in a row, so all seven are asked in
    // the first round. At 57 s, A (0 s), B (19 s) and C (38 s) are older than
    // `ANSWER_LASTS`, and D (57 s) is fresh. Re-asking A and then B gets two
    // `Transport` silences in a row: C must not be asked again, and D is fresh.
    assert_eq!(
        entorhinal.resolved(),
        [STALE_A, SILENT_1, STALE_B, SILENT_2, STALE_C, SILENT_3, FRESH_D, STALE_A, STALE_B]
    );
    {
        let state = planes.deleted_fonsos.state();
        assert!(state.unfinished.contains(STALE_A));
        assert!(state.unfinished.contains(STALE_B));
        assert!(state.unfinished.contains(STALE_C));
        assert!(!state.unfinished.contains(FRESH_D));
        assert!(state.unanswered);
    }
    assert!(planes.deleted_fonsos.has_something_left());
}

/// An unanswered question about one named Fonso keeps the timer even when
/// nothing of any Fonso is saved on this computer. Once the registry answers,
/// the timer stops.
#[tokio::test(start_paused = true)]
async fn an_unanswered_question_with_nothing_saved_keeps_the_timer_until_answered() {
    let planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
    let entorhinal = Entorhinal::default();
    entorhinal.list(vec![replies::page(&[], &[GONE], None)]);
    entorhinal.resolve_about(
        GONE,
        vec![Answer::Transport, Answer::Reply(replies::retired(GONE))],
    );
    let (_changed, changes) = watch::channel(());
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(24 * HOUR).await;
        assert_eq!(entorhinal.listed_after(start), [0, 60]);
        assert_eq!(entorhinal.count("agent.resolve"), 2);
        assert!(planes.deleted_fonsos.has_ended(GONE));
        assert!(!planes.deleted_fonsos.has_something_left());
    })
    .await;
}
