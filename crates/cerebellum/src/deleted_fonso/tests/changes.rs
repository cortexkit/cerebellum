//! A Fonso that may change items: its opt-in and its standing
//! approvals, which have a file of their own beside the ability grants. What
//! becomes of its open cards and running changes is tested with the changes.

use cerebellum_ability::changes::{
    approval::{RuleKey, SaveExpectation},
    target::{Caller, Sharing},
    Operation,
};

use super::*;
use crate::{
    ability_changes::{image::Labels, store::Store, Phase, Step},
    ability_grants::settings_save::{OrganizerItem, SaveItem},
    test_support::HANG_GUARD,
};

/// [`Home::start`] on a computer that can change items.
fn start(home: &Home) -> Planes {
    let mut planes = home.start();
    let folder = home.0.join("abilities");
    let changes = Some(Arc::new(Store::open(&folder)));
    let grants = AbilityGrants::at_data_home(&folder, Some(MACHINE.into()))
        .with_organizer_changes(changes.clone());
    let management = Arc::get_mut(&mut planes.management).unwrap();
    management.ability_grants = Some(Arc::new(grants));
    management.ability_changes = changes;
    planes
}

fn grants(planes: &Planes) -> &AbilityGrants {
    planes.management.ability_grants.as_ref().unwrap()
}

fn changes(planes: &Planes) -> &Store {
    planes.management.ability_changes.as_ref().unwrap()
}

fn changes_file(home: &Home) -> PathBuf {
    cerebellum_core::format_floor::module_directory(&home.0.join("abilities"))
        .join("ability-changes/ability-changes.json")
}

fn save_grant(home: &Home, agent: &str) {
    let planes = home.start();
    let stamp = grants(&planes).snapshot(agent, ABILITY).unwrap().stamp;
    let saved = grants(&planes).compare_and_write(ability_row(agent), stamp);
    assert!(saved.unwrap().is_some());
}

/// Turn changes on for the Fonso's calendar.
fn turn_on(planes: &Planes, agent: &str) {
    turn_on_for(planes, &ability_row(agent));
}

fn turn_on_for(planes: &Planes, grant: &GrantRow) {
    let mut changes = changes(planes).load(|| true).unwrap();
    changes.enable_grants(&[grant], 1).unwrap();
}

/// Always allow it to edit events there.
fn always_allow(planes: &Planes, agent: &str) {
    always_allow_for(planes, &ability_row(agent), Operation::EventsEdit);
}

fn always_allow_for(planes: &Planes, grant: &GrantRow, operation: Operation) {
    let mut changes = changes(planes).load(|| true).unwrap();
    let key = RuleKey::new(
        Caller {
            computer: MACHINE.into(),
            fonso: grant.agent_id.clone(),
        },
        operation.ability(),
        operation,
        "picked".into(),
        changes.live_opt_in(grant).unwrap().unwrap(),
        [("picked".into(), Sharing::Unknown)].into(),
    );
    let labels = Labels {
        place: "A place".into(),
        account: "An account".into(),
    };
    let saved = changes.save_rule(grant, MACHINE, &key, SaveExpectation::Absent, labels, 2);
    assert!(saved.is_ok());
}

/// How many standing approvals work, or `None` if the store allows nothing.
fn live_approvals(planes: &Planes, agent: &str) -> Option<usize> {
    let changes = changes(planes).load(|| true).unwrap();
    let live = changes.live_rules(&ability_row(agent), MACHINE);
    live.ok().map(|rules| rules.len())
}

/// The first Fonso has nothing else, so only this file can name it.
#[tokio::test]
async fn fonso_with_only_an_opt_in_is_found_and_loses_it() {
    let home = Home::empty();
    let planes = start(&home);
    turn_on(&planes, GONE);
    turn_on(&planes, OTHER);
    always_allow(&planes, OTHER);
    let others = home.all_of(OTHER);
    assert_eq!(others.len(), 2);

    sweep(&planes, &Entorhinal::with_gone(false)).await;

    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert_eq!(live_approvals(&planes, OTHER), Some(1));
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(json!({"change_opt_ins": 1}))]
    );
}

#[tokio::test]
async fn opt_ins_and_approvals_of_every_kind_go_with_their_fonso() {
    let home = Home::empty();
    let planes = start(&home);
    for agent in [GONE, OTHER] {
        for (ability, operation) in [
            ("@cortexkit/ability-calendar", Operation::EventsEdit),
            ("@cortexkit/ability-contacts", Operation::ContactsEdit),
            ("@cortexkit/ability-reminders", Operation::RemindersEdit),
        ] {
            let mut grant = ability_row(agent);
            grant.ability = ability.into();
            turn_on_for(&planes, &grant);
            always_allow_for(&planes, &grant, operation);
        }
    }
    let others = home.all_of(OTHER);
    assert_eq!(others.len(), 6);

    sweep(&planes, &Entorhinal::with_gone(false)).await;

    assert_eq!(home.all_of(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(
            json!({"change_opt_ins": 3, "change_approvals": 3})
        )]
    );
}

fn all_removed_with_changes() -> Value {
    let mut removed = all_removed();
    removed["change_opt_ins"] = json!(1);
    removed["change_approvals"] = json!(1);
    removed
}

/// Two Fonsos with something in every file, and a standing approval each.
async fn with_approvals() -> (Home, Planes) {
    let home = Home::new().await;
    let planes = start(&home);
    for agent in [GONE, OTHER] {
        turn_on(&planes, agent);
        always_allow(&planes, agent);
    }
    (home, planes)
}

#[tokio::test]
async fn standing_approvals_go_with_their_fonso_and_the_other_keeps_everything() {
    let (home, planes) = with_approvals().await;
    let before = home.files();
    let others = home.all_of(OTHER);
    let entorhinal = Entorhinal::with_gone(false);

    // An archived or moved Fonso is live, and can come back to all of it.
    let (case, live) = replies::not_gone().swap_remove(0);
    assert_eq!(case, "live");
    entorhinal.resolve(live);
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files(), before);

    let entorhinal = Entorhinal::with_gone(false);
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert_eq!(live_approvals(&planes, OTHER), Some(1));
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(all_removed_with_changes())]
    );

    sweep(&planes, &entorhinal).await;
    assert_eq!(entorhinal.count("agent.resolve"), 1);
}

#[tokio::test]
async fn change_file_that_cannot_be_read_is_left_alone_and_still_names_its_fonso_later() {
    let home = Home::empty();
    save_grant(&home, GONE);
    let planes = start(&home);
    turn_on(&planes, GONE);
    always_allow(&planes, GONE);
    let file = changes_file(&home);
    let saved = fs::read(&file).unwrap();
    fs::write(&file, "not a change file").unwrap();
    let entorhinal = Entorhinal::with_gone(false);

    sweep(&planes, &entorhinal).await;
    assert_eq!(fs::read(&file).unwrap(), b"not a change file");
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(json!({"ability_grants": 1}))]
    );

    // The file comes back. What it says about the Fonso still allows nothing.
    fs::write(&file, saved).unwrap();
    assert_eq!(live_approvals(&planes, GONE), None);
    let planes = start(&home);
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(
            json!({"change_opt_ins": 1, "change_approvals": 1})
        )]
    );
}

/// The browser goes last, and only after everything else is gone. So while it
/// is there, the removal isn't finished.
#[tokio::test]
async fn damaged_change_file_leaves_the_removal_unfinished_until_it_is_repaired() {
    let (home, planes) = with_approvals().await;
    let others = home.all_of(OTHER);
    let file = changes_file(&home);
    let saved = fs::read(&file).unwrap();
    fs::write(&file, "damaged").unwrap();
    let entorhinal = Entorhinal::with_gone(false);

    for attempt in 1..=2 {
        sweep(&planes, &entorhinal).await;
        assert_eq!(entorhinal.count("agent.resolve"), attempt);
        assert_eq!(fs::read(&file).unwrap(), b"damaged");
        assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
        assert_eq!(
            journal_rows(&planes).await,
            [gone_row(permissions_removed())]
        );
    }
    // Permissions shows nothing of the Fonso, only that its list has a gap.
    let listed = grants(&planes).standing_rules(None, || true).unwrap();
    assert!(listed.rules.is_empty());
    assert!(listed.incomplete);

    fs::write(&file, saved).unwrap();
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert_eq!(
        journal_rows(&planes).await[1],
        gone_row(json!({"change_opt_ins": 1, "change_approvals": 1,
            "browser_profiles": 1, "signed_in_profiles": 1}))
    );
}

/// A panic while the store was locked closes it until the next start.
#[tokio::test]
async fn change_store_closed_by_a_panic_leaves_the_removal_for_the_next_start() {
    let (home, planes) = with_approvals().await;
    let others = home.all_of(OTHER);
    let file = changes_file(&home);
    let saved = fs::read(&file).unwrap();
    let store = planes.management.ability_changes.clone().unwrap();
    let panicked = std::thread::spawn(move || {
        let _locked = store.load(|| true).unwrap();
        panic!("the test closes the store");
    });
    assert!(panicked.join().is_err());
    let entorhinal = Entorhinal::with_gone(false);

    sweep(&planes, &entorhinal).await;
    assert_eq!(fs::read(&file).unwrap(), saved);
    assert!(home.files_naming(GONE).contains(&"Cookies".to_owned()));
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(permissions_removed())]
    );

    let planes = start(&home);
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(json!({"change_opt_ins": 1, "change_approvals": 1,
            "browser_profiles": 1, "signed_in_profiles": 1}))]
    );
}

#[tokio::test]
async fn change_file_that_cannot_be_written_keeps_the_fonso_for_the_next_pass() {
    let (home, planes) = with_approvals().await;
    let others = home.all_of(OTHER);
    let entorhinal = Entorhinal::with_gone(false);
    changes(&planes).fail_at(&[(Step::Pending, Phase::Before)]);

    sweep(&planes, &entorhinal).await;
    let left = home.files_naming(GONE);
    assert!(left.contains(&"ability-changes.json".to_owned()));
    assert!(!left.contains(&"ability-grants.json".to_owned()));
    // Like every permission that is left, it keeps the browser too.
    assert!(left.contains(&"Cookies".to_owned()));
    assert_eq!(live_approvals(&planes, GONE), None);
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(permissions_removed())]
    );

    changes(&planes).fail_at(&[]);
    sweep(&planes, &entorhinal).await;
    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(home.all_of(OTHER), others);
    assert_eq!(
        journal_rows(&planes).await[1],
        gone_row(json!({"change_opt_ins": 1, "change_approvals": 1,
            "browser_profiles": 1, "signed_in_profiles": 1}))
    );
}

/// The interrupted write is finished in the same pass, and the rows are counted.
#[tokio::test]
async fn removal_that_was_interrupted_once_is_finished_and_counted() {
    let (home, planes) = with_approvals().await;
    changes(&planes).fail_at(&[(Step::Cleanup, Phase::Before)]);

    sweep(&planes, &Entorhinal::with_gone(false)).await;

    assert_eq!(home.files_naming(GONE), Vec::<String>::new());
    assert_eq!(live_approvals(&planes, OTHER), Some(1));
    assert_eq!(
        journal_rows(&planes).await,
        [gone_row(all_removed_with_changes())]
    );
}

/// The files are copied while the removal is about to write the ability grants.
/// That is what a computer that stops there finds at its next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_before_the_grants_are_removed_leaves_no_standing_approval() {
    let home = Home::empty();
    save_grant(&home, GONE);
    let planes = start(&home);
    turn_on(&planes, GONE);
    always_allow(&planes, GONE);
    let (reached, go_on) = grants(&planes).pause_next_publication_for_test();
    let removing = planes.clone();
    let removal =
        tokio::spawn(async move { sweep(&removing, &Entorhinal::with_gone(false)).await });
    tokio::task::block_in_place(|| reached.recv_timeout(HANG_GUARD)).unwrap();

    let stopped = Home::empty();
    for (path, bytes) in home.files() {
        use std::io::Write;
        let copy = stopped.0.join(path.strip_prefix(&home.0).unwrap());
        cerebellum_core::private_fs::create_dir_all(copy.parent().unwrap()).unwrap();
        let mut copy = cerebellum_core::private_fs::create_new_file(&copy).unwrap();
        copy.write_all(&bytes).unwrap();
    }
    drop(go_on);
    removal.await.unwrap();

    assert_eq!(stopped.files_naming(GONE), ["ability-grants.json"]);
    let planes = start(&stopped);
    assert_eq!(live_approvals(&planes, GONE), Some(0));
    sweep(&planes, &Entorhinal::with_gone(false)).await;
    assert_eq!(stopped.files_naming(GONE), Vec::<String>::new());
}

/// The person confirmed in Settings that the Fonso may make changes, and the
/// save comes after the deletion or between its steps.
#[tokio::test]
async fn confirmed_settings_save_cannot_turn_changes_on_after_the_deletion() {
    let home = Home::empty();
    save_grant(&home, GONE);
    let planes = start(&home);
    // The file exists, so its state is the same before and after.
    turn_on(&planes, OTHER);
    let mut never_granted = ability_row(GONE);
    never_granted.ability = "@cortexkit/ability-contacts".into();
    let state = changes(&planes).load(|| true).unwrap().state();
    let saves = [ability_row(GONE), never_granted].map(|row| SaveItem {
        stamp: grants(&planes).snapshot(GONE, &row.ability).unwrap().stamp,
        row,
        organizer: Some(OrganizerItem {
            changes: true,
            generation: None,
        }),
    });
    let goes_through = |item: &SaveItem| {
        let items = vec![item.clone()];
        let checked =
            grants(&planes).recheck_settings_save(None, Some(state), items, || true, |_| true);
        checked.unwrap().is_some()
    };
    assert!(saves.iter().all(goes_through));

    let (removed, _) = grants(&planes).remove_changes_of(GONE);
    removed.unwrap();
    assert!(!saves.iter().any(goes_through));
    let (_, ()) = grants(&planes).remove_agent(GONE, || ()).unwrap();
    assert!(!saves.iter().any(goes_through));
}
