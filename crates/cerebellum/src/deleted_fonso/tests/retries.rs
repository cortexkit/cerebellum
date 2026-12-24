//! What couldn't be removed is tried again without a change from outside, and
//! nothing is timed when nothing is left. The clock of these tests goes on only
//! while everything waits, so no test waits for real.

use tokio::{
    sync::watch,
    time::{sleep, Instant},
};

use super::*;
use crate::ability_catalog::reconcile::{
    tests::{set_committing, Home as Abilities},
    Reconciler,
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
    let (_changed, changes) = watch::channel(());
    while_running(&planes, &entorhinal, changes, async {
        sleep(2 * HOUR).await;
        assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
        entorhinal.list(vec![replies::page(&[OTHER], &[GONE], None)]);
        sleep(HOUR).await;
        assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    })
    .await;
}

#[tokio::test]
async fn everything_that_can_be_left_leads_to_another_attempt() {
    let ended = Ended::default();
    assert!(!ended.has_something_left());
    let leave: [fn(&mut State); 4] = [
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
