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
    ability_catalog::reconcile::{
        tests::{set_committing, Home as Abilities},
        Reconciler,
    },
    ability_grants::{turn_on::AbilityVersion, GuardRefusal, InvocationGuard},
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
    let install = abilities.load();
    let mut planes = home.start();
    planes.catalog = Some(abilities.consumer(&install));
    (planes, install)
}

#[tokio::test(start_paused = true)]
async fn permission_that_an_update_kept_is_removed_later_without_a_change() {
    let (home, abilities) = (Home::new().await, Abilities::new());
    let (planes, install) = start_with_abilities(&home, &abilities);
    let entorhinal = Entorhinal::with_gone(false);
    let (_changed, changes) = watch::channel(());
    set_committing(&install, true);
    let start = Instant::now();
    while_running(&planes, &entorhinal, changes, async {
        sleep(Duration::from_secs(30)).await;
        let left = home.files_naming(GONE);
        assert!(left.contains(&"ability-grants.json".to_owned()), "{left:?}");
        // The other stores don't wait for the update.
        assert!(!left.contains(&"agent-grants.json".to_owned()), "{left:?}");
        // Neither does the end of the permission itself.
        let store = planes.management.ability_grants.as_ref().unwrap();
        assert_eq!(store.snapshot(GONE, ABILITY).unwrap().row, None);
        set_committing(&install, false);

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
    let store = planes.management.ability_grants.as_ref().unwrap();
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
    set_committing(&install, true);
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
    set_committing(&install, true);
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
        set_committing(&install, false);
        sleep(9 * HOUR).await;
        minutes.push(216);
        assert_eq!(seen(), minutes);
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
        set_committing(&install, true);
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
    let leave: [fn(&mut State); 5] = [
        |state| state.unanswered = true,
        |state| state.unfinished = [GONE.to_owned()].into(),
        |state| state.browsers_left = [GONE.to_owned()].into(),
        |state| state.folders_left = true,
        |state| state.unjournaled = [(GONE.to_owned(), Counts::default())].into(),
    ];
    for leave in leave {
        let ended = Ended::default();
        leave(&mut ended.state());
        assert!(ended.has_something_left());
    }
}
