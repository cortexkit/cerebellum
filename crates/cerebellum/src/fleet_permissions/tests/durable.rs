//! Saving, restarts, restores, and what an older version of the program sees.
//! Whatever happens to the files, a permission that the person has removed never
//! counts again.

use super::*;
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject};
use crate::authorization::COMPOSE;

const SITE: &str = "https://www.example.com";

fn permission(number: u64) -> Vec<u8> {
    Permission::new(number, vec![site(CEDAR, EXAMPLE, "browse")]).sign()
}

fn local(agent: &str, subject: GrantSubject) -> AgentGrant {
    AgentGrant {
        id: String::new(),
        holder: GrantHolder::Head {
            agent_id: agent.into(),
        },
        subject,
        browser_target: Some(BrowserTarget::AgentProfile),
        machine_uuid: "machine".into(),
        granted_at_ms: NOW,
        expires_at_ms: None,
        card_ref: Some("card".into()),
        max_level: 3,
        hazards: Vec::new(),
        team_id: None,
        designated_requirement: None,
    }
}

/// Make every save of the file fail, and return how to undo it.
pub(super) fn block(path: &Path) -> impl FnOnce() {
    let aside = path.with_extension("aside");
    let had = path.exists();
    if had {
        std::fs::rename(path, &aside).unwrap();
    }
    std::fs::create_dir(path).unwrap();
    std::fs::write(path.join("in the way"), b"").unwrap();
    let path = path.to_owned();
    move || {
        std::fs::remove_dir_all(&path).unwrap();
        if had {
            std::fs::rename(&aside, &path).unwrap();
        }
    }
}

#[tokio::test]
async fn a_record_counts_from_its_delivery_on_and_after_a_restart() {
    let mut desk = Desk::ready().await;
    assert!(!desk.allows(SITE, COMPOSE));
    desk.deliver(&permission(1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    // A previous run's proof cannot tell whether the computer is still a member.
    desk.devices.go_silent();
    desk.restart();
    desk.hear().await;
    assert!(!desk.allows(SITE, COMPOSE));
    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE));
    // Losing the watch after this run learned its membership is different.
    desk.devices.go_silent();
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn no_row_of_a_record_ever_reaches_the_file_of_this_computers_answers() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let clean = |desk: &Desk, step: &str| {
        let text = std::fs::read_to_string(desk.local_file()).unwrap();
        assert!(
            !text.contains("fleet:") && !text.contains(CEDAR),
            "{step}: {text}"
        );
    };
    let grants = &desk.grants;
    let marble = |domain: &str| local("agent-marble", GrantSubject::Domain(domain.into()));
    let first = grants.upsert(marble("example.org"), NOW).unwrap();
    clean(&desk, "an answer");
    let second = grants.upsert(marble("example.net"), NOW).unwrap();
    assert!(grants.revoke(&first, NOW).unwrap());
    clean(&desk, "a withdrawal");
    grants.resume_pending_write().unwrap();
    clean(&desk, "a recovery");
    grants
        .remove_agent("agent-marble", &mut Counts::default())
        .await
        .unwrap();
    assert!(!grants.revoke(&second, NOW).unwrap());
    clean(&desk, "a deleted Fonso");
    grants.retry_cleanup_on_shutdown();
    clean(&desk, "the clean-up at the stop");
    desk.restart();
    clean(&desk, "a restart");
    assert!(!desk.allows(SITE, COMPOSE));
    desk.hear().await;
    clean(&desk, "the first membership check");
    assert!(desk.allows(SITE, COMPOSE), "the record still counts");

    // Even a copy of such a row is refused at the file.
    let row = desk.grants.shared_rows()[0].terms().clone();
    let storage = FilesystemAgentGrantStorage::new(desk.local_file());
    let before = std::fs::read(desk.local_file()).unwrap();
    let copied = AgentGrants::open(
        Arc::new(Copied(row)),
        &crate::agent_grants::LegacyGrantStores::beside(storage.path()),
        Some("machine".into()),
    );
    assert!(copied.upsert(marble("example.com"), NOW).is_err());
    assert_eq!(std::fs::read(desk.local_file()).unwrap(), before);
}

/// Only another program can have written such a row. It would count for ever, and
/// the Permissions page would neither show it nor be able to remove it.
#[tokio::test]
async fn a_stored_answer_with_the_id_of_a_shared_permission_makes_the_file_damaged() {
    let mut desk = Desk::ready().await;
    let domain = GrantSubject::Domain("example.com".into());
    desk.grants.upsert(local(CEDAR, domain), NOW).unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    let mut saved: Value =
        serde_json::from_slice(&std::fs::read(desk.local_file()).unwrap()).unwrap();
    saved["grants"][0]["id"] = json!("fleet:x");
    std::fs::write(desk.local_file(), saved.to_string()).unwrap();
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    // This is what health reports for the file.
    assert!(matches!(
        desk.grants.store_error(),
        Some(AgentGrantStoreError::Corrupt { .. })
    ));
}

/// Storage that already holds a row of a record, as if something had copied it.
struct Copied(AgentGrant);

impl crate::agent_grants::AgentGrantStorage for Copied {
    fn load(
        &self,
    ) -> Result<Option<crate::agent_grants::AgentGrantStoreState>, AgentGrantStoreError> {
        Ok(Some(crate::agent_grants::AgentGrantStoreState {
            grants: vec![self.0.clone()],
            ..Default::default()
        }))
    }
    fn save(
        &self,
        _: &crate::agent_grants::AgentGrantStoreState,
    ) -> Result<(), AgentGrantStoreError> {
        panic!("a row of a record reached the storage");
    }
}

#[tokio::test]
async fn a_removal_that_comes_first_wins_and_a_second_delivery_changes_nothing() {
    let mut desk = Desk::ready().await;
    desk.deliver(&removal(20, 1)).await.unwrap();
    for _ in 0..2 {
        desk.deliver(&permission(1)).await.unwrap();
        assert!(!desk.allows(SITE, COMPOSE));
        assert_eq!(desk.answer(1), Some(("removed".into(), None)));
    }
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.hear().await;
    assert!(!desk.allows(SITE, COMPOSE));

    desk.deliver(&permission(2)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    let saved = std::fs::read(desk.file()).unwrap();
    desk.deliver(&permission(2)).await.unwrap();
    assert_eq!(std::fs::read(desk.file()).unwrap(), saved);
    assert_eq!(desk.grants.shared_rows().len(), 1);
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert_eq!(std::fs::read(desk.file()).unwrap(), saved);
}

#[tokio::test]
async fn a_save_that_fails_changes_nothing_and_promises_nothing() {
    let desk = Desk::ready().await;
    desk.outbox(false).await;
    let unblock = block(&desk.file());
    let refused = desk.deliver(&permission(1)).await.unwrap_err();
    assert_eq!(refused.code(), "shared_permissions_not_saved");
    assert!(!desk.allows(SITE, COMPOSE));
    desk.outbox(false).await;
    assert!(desk.devices.calls_of(carrier::REPORT).is_empty());
    unblock();
    desk.deliver(&permission(1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));

    // The same for a removal: it's refused, so the person sees that the
    // permission is still there and tries again.
    let unblock = block(&desk.file());
    let id = desk.grants.shared_rows()[0].id().to_owned();
    assert!(desk.grants.remove_shared_row(&id).await.is_err());
    assert!(desk.deliver(&removal(20, 1)).await.is_err());
    assert!(desk.allows(SITE, COMPOSE));
    unblock();
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_stop_between_saving_and_reporting_loses_no_answer() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.deliver(&removal(20, 1)).await.unwrap();
    // The module stops before its outbox ran.
    assert!(desk.devices.calls_of(carrier::REPORT).is_empty());
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.outbox(false).await;
    assert!(!desk.allows(SITE, COMPOSE));
    let mut reported: Vec<_> = desk
        .devices
        .calls_of(carrier::REPORT)
        .into_iter()
        .map(|answer| (answer["record_id"].clone(), answer["state"].clone()))
        .collect();
    reported.sort_by_key(|(id, _)| id.to_string());
    assert_eq!(
        reported,
        [
            (json!(id(1)), json!("removed")),
            (json!(id(20)), json!("applied"))
        ]
    );
}

#[tokio::test]
async fn a_remote_removal_is_not_saved_if_its_note_cannot_be_saved() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let saved = std::fs::read(desk.file()).unwrap();
    let notes = desk.local_file().with_file_name("permission-removals.json");
    let unblock = block(&notes);

    let err = desk.deliver(&removal(20, 1)).await.unwrap_err();
    assert_eq!(err.code(), "shared_permissions_not_saved");
    assert_eq!(std::fs::read(desk.file()).unwrap(), saved);
    assert!(desk.allows(SITE, COMPOSE));

    unblock();
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_remote_removal_saved_just_before_a_stop_holds_back_an_older_answer() {
    use crate::agent_grants::browser_answer::BrowserAnswerAdmission;
    use crate::cingulate_client::answer_time::{applying_card, AnswerTime, Raised};

    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    let row = local(CEDAR, GrantSubject::Domain("example.com".into()));
    desk.clock.advance_ms(1_000);

    desk.grants.fleet.records().stop_after_save = true;
    let grants = Arc::clone(&desk.grants);
    let stopped = tokio::spawn(async move {
        grants
            .deliver_shared(&URL_SAFE_NO_PAD.encode(removal(20, 1)))
            .await
    })
    .await
    .unwrap_err();
    assert_eq!(
        stopped.into_panic().downcast_ref::<&str>(),
        Some(&"stopped after saving fleet records")
    );

    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    applying_card(AnswerTime::Answered(NOW), None, Raised::BeforeStart, || {
        desk.grants
            .apply_browser_answer(
                vec![(row, BrowserAnswerAdmission::Insert)],
                Some(NOW),
                NOW + 1_000,
                None,
            )
            .unwrap();
    });
    assert!(
        !desk.allows(SITE, COMPOSE),
        "the removed permission came back"
    );
    desk.hear().await;
    assert!(
        !desk.allows(SITE, COMPOSE),
        "the late answer survived startup"
    );
}

#[tokio::test]
async fn a_journal_from_a_backup_pauses_until_every_removal_was_delivered_again() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.deliver(&permission(2)).await.unwrap();
    let backup = std::fs::read(desk.file()).unwrap();
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE), "the second one still counts");

    std::fs::write(desk.file(), &backup).unwrap();
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(
        desk.grants.shared_rows().len(),
        2,
        "both can still be removed"
    );
    // Only the group of this computer ends the pause.
    desk.outbox(false).await;
    let name = desk.devices.last_question();
    for group in [Some("fleet-two"), None] {
        let caught_up = desk.grants.shared_caught_up(9, group, name.as_deref());
        caught_up.await.unwrap();
    }
    assert!(!desk.allows(SITE, COMPOSE));
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.caught_up().await;
    assert!(desk.allows(SITE, COMPOSE));
    let left: Vec<_> = desk
        .grants
        .shared_rows()
        .iter()
        .map(|row| row.record().grant_id.clone())
        .collect();
    assert_eq!(left, [id(2)]);
}

/// Copy every file and folder in `from`, as any program does.
fn copy_all(from: &Path, to: &Path) {
    cerebellum_core::private_fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_all(&entry.path(), &to);
        } else {
            std::fs::copy(entry.path(), &to).unwrap();
        }
    }
}

/// A copy of the whole folder has the mark, too. It's from before the removal.
#[tokio::test]
async fn a_copy_of_the_whole_folder_pauses_until_every_removal_was_delivered_again() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Restored {
        InPlaceOfTheFolder,
        IntoTheFolder,
        OnAnotherComputer,
    }
    use Restored::*;
    for restored in [InPlaceOfTheFolder, IntoTheFolder, OnAnotherComputer] {
        let mut desk = Desk::ready().await;
        desk.deliver(&permission(1)).await.unwrap();
        desk.deliver(&permission(2)).await.unwrap();
        let copy = desk.module.with_extension("copy");
        if restored == OnAnotherComputer {
            // Even if everything in the file system were the same.
            desk.machine = "another machine";
        } else {
            copy_all(&desk.module, &copy);
            desk.deliver(&removal(20, 1)).await.unwrap();
            desk.deliver(&removal(21, 2)).await.unwrap();
        }
        match restored {
            InPlaceOfTheFolder => {
                std::fs::remove_dir_all(&desk.module).unwrap();
                std::fs::rename(&copy, &desk.module).unwrap();
            }
            IntoTheFolder => {
                // As most backup programs do it: a new file takes the place of the old one.
                for file in [desk.file(), desk.mark()] {
                    let its = copy.join(file.strip_prefix(&desk.module).unwrap());
                    std::fs::rename(its, file).unwrap();
                }
            }
            OnAnotherComputer => {}
        }
        desk.restart();
        assert_eq!(desk.grants.shared_rows().len(), 2, "{restored:?}");
        assert!(!desk.allows(SITE, COMPOSE), "{restored:?}");
        // Confirming membership ends the startup wait, not the restore pause.
        desk.hear().await;
        assert!(desk.grants.fleet.records().paused, "{restored:?}");
        assert!(!desk.allows(SITE, COMPOSE), "{restored:?}");
        if restored != OnAnotherComputer {
            desk.deliver(&removal(20, 1)).await.unwrap();
            desk.deliver(&removal(21, 2)).await.unwrap();
        }
        desk.caught_up().await;
        assert_eq!(
            desk.allows(SITE, COMPOSE),
            restored == OnAnotherComputer,
            "{restored:?}"
        );
        // One pause is enough.
        desk.restart();
        assert!(!desk.grants.fleet.records().paused, "{restored:?}");
        desk.hear().await;
        assert_eq!(
            desk.allows(SITE, COMPOSE),
            restored == OnAnotherComputer,
            "{restored:?}"
        );
    }
}

/// The volume or a folder above has another name since. The files are the same ones.
#[tokio::test]
async fn a_start_and_another_name_of_the_volume_dont_pause() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE));
    let renamed = desk.module.with_extension("renamed");
    std::fs::rename(&desk.module, &renamed).unwrap();
    desk.module = renamed;
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_mark_without_the_file_binding_pauses_once_and_cannot_read_as_this_version() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let text = std::fs::read_to_string(desk.mark()).unwrap();
    // Before marks were bound to a file, readers passed the whole file to the library.
    assert_eq!(cortexkit_fleet_guard::Mark::parse(&text), None);
    let (before, _) = text.split_once(' ').unwrap();
    assert!(cortexkit_fleet_guard::Mark::parse(before).is_some());
    std::fs::write(desk.mark(), before).unwrap();
    desk.restart();
    desk.hear().await;
    assert!(!desk.allows(SITE, COMPOSE));
    desk.caught_up().await;
    assert!(desk.allows(SITE, COMPOSE));
    desk.restart();
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn the_same_bound_file_from_before_recovery_needs_one_fresh_replay() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let current = std::fs::read_to_string(desk.mark()).unwrap();
    let (mark, bound) = current.split_once(" v2:").unwrap();
    assert_eq!(bound.len(), 64);
    let old = format!("{mark} {bound}");
    // Write in place. Replacing the file itself would force a replay even
    // if the reader failed to distinguish the two versions.
    std::fs::write(desk.mark(), &old).unwrap();
    desk.restart();
    desk.outbox(true).await;
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    desk.answered(FLEET).await;
    assert!(desk.allows(SITE, COMPOSE));
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.outbox(true).await;
    assert!(desk.allows(SITE, COMPOSE));
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
}

/// Each save puts a new file in the place of the one before.
#[test]
fn a_mark_can_be_read_after_every_save() {
    let desk = Desk::new();
    let place = Place::new(&desk.module, None, Some("machine".into()));
    for digit in ["a", "b", "b", "c"] {
        let mark = cortexkit_fleet_guard::Mark::parse(&digit.repeat(64)).unwrap();
        place.save_mark(&mark).unwrap();
        assert_eq!(place.load_mark(), Some(mark));
    }
    let elsewhere = Place::new(&desk.module, None, Some("another machine".into()));
    assert_eq!(elsewhere.load_mark(), None);
}

#[tokio::test]
async fn a_lost_file_counts_as_a_restore() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    std::fs::remove_file(desk.file()).unwrap();
    desk.restart();
    assert!(!desk.allows(SITE, COMPOSE));
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    desk.deliver(&permission(1)).await.unwrap();
    assert!(
        !desk.allows(SITE, COMPOSE),
        "a removal may still be missing"
    );
    desk.caught_up().await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_mark_is_written_only_into_a_folder_that_no_backup_holds() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    assert!(desk.mark().exists());
    desk.time_machine.leaves_out.store(false, Ordering::SeqCst);
    desk.restart();
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE));
    desk.deliver(&removal(20, 1)).await.unwrap();
    assert!(!desk.mark().exists(), "neither a new mark nor the old one");
    desk.deliver(&permission(2)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    desk.restart();
    desk.hear().await;
    assert!(!desk.allows(SITE, COMPOSE), "each start waits once");
    desk.caught_up().await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn the_folder_of_the_mark_is_proven_once_for_each_start() {
    let mut desk = Desk::new();
    let asked = |desk: &Desk| desk.time_machine.asked.load(Ordering::SeqCst);
    desk.deliver(&removal(20, 1)).await.unwrap();
    let first = std::fs::read(desk.mark()).unwrap();
    desk.deliver(&removal(21, 2)).await.unwrap();
    assert_ne!(std::fs::read(desk.mark()).unwrap(), first, "two marks");
    assert_eq!(asked(&desk), 1, "one question for both");

    // A folder that is made anew has lost the property.
    std::fs::remove_dir_all(desk.mark().parent().unwrap()).unwrap();
    desk.deliver(&removal(22, 3)).await.unwrap();
    assert!(!desk.mark().exists(), "not before the new proof");
    assert_eq!(asked(&desk), 1);
    desk.grants.prove_mark_folder().await;
    assert!(desk.mark().exists());
    assert_eq!(asked(&desk), 2);
    desk.restart();
    desk.deliver(&removal(23, 4)).await.unwrap();
    assert_eq!(asked(&desk), 3);

    // Without a proof it's asked before and after it tried to leave the folder out, and the
    // next mark that is missing leads to the same again.
    desk.time_machine.leaves_out.store(false, Ordering::SeqCst);
    desk.restart();
    assert_eq!(asked(&desk), 5);
    desk.deliver(&removal(24, 5)).await.unwrap();
    desk.grants.prove_mark_folder().await;
    assert_eq!(asked(&desk), 7);
    assert!(!desk.mark().exists());
    desk.time_machine.leaves_out.store(true, Ordering::SeqCst);
    desk.grants.prove_mark_folder().await;
    assert!(desk.mark().exists());
}

/// Another program can make the folder anew between two marks. It has the same name then,
/// and no longer the property.
#[tokio::test]
async fn a_folder_that_was_replaced_gets_no_mark_before_its_own_proof() {
    let desk = Desk::ready().await;
    desk.deliver(&removal(20, 1)).await.unwrap();
    let folder = desk.mark().parent().unwrap().to_owned();
    // The first one stays there under another name, so that its number isn't given again.
    std::fs::rename(&folder, folder.with_extension("aside")).unwrap();
    cerebellum_core::private_fs::create_dir_all(&folder).unwrap();
    desk.deliver(&removal(21, 2)).await.unwrap();
    assert!(!desk.mark().exists());
    desk.grants.prove_mark_folder().await;
    assert!(desk.mark().exists());
}

/// The program that proves it can take half a minute. An email and a website have to pass
/// their check meanwhile, and no mark may be there yet.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_proof_holds_up_no_email_and_no_website_and_no_mark_comes_before_it() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let time_machine = Arc::clone(&desk.time_machine);
    time_machine.proven_at_start.store(false, Ordering::SeqCst);
    desk.restart();
    let asked = time_machine.asked.load(Ordering::SeqCst);
    let old = std::fs::read(desk.mark()).unwrap();

    // Also after a failed check, or a blocked step would keep this test from ending.
    struct Busy(Arc<TimeMachine>);
    impl Drop for Busy {
        fn drop(&mut self) {
            self.0.busy.store(false, Ordering::SeqCst);
        }
    }
    let busy = Busy(Arc::clone(&time_machine));
    time_machine.busy.store(true, Ordering::SeqCst);
    let grants = Arc::clone(&desk.grants);
    let proof = tokio::spawn(async move { grants.run_mark_folder_proof().await });
    let limit = std::time::Duration::from_secs(20);
    let until = async |what: &dyn Fn() -> bool| {
        let waiting = async {
            while !what() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        };
        tokio::time::timeout(limit, waiting).await.unwrap();
    };
    until(&|| time_machine.asked.load(Ordering::SeqCst) > asked).await;

    // A change needs a new mark. On a task of its own, so that one that waits for the proof
    // ends this test instead of holding it up.
    let grants = Arc::clone(&desk.grants);
    let changes = tokio::spawn(async move {
        grants.take_key_book(book().to_string().as_bytes()).await;
        let container = URL_SAFE_NO_PAD.encode(removal(20, 1));
        grants.deliver_shared(&container).await.unwrap();
    });
    let changed = tokio::time::timeout(limit, changes).await;
    changed.expect("the removal waited for the proof").unwrap();
    let email = super::mail::email_to(&desk, CEDAR, &["ada@acme.com"]);
    let checked = tokio::time::timeout(limit, email).await;
    let checked = checked.expect("the email waited for the proof");
    assert_eq!(checked, super::mail::Verdict::Asks);
    assert!(!desk.allows(SITE, COMPOSE), "the removal counts at once");
    assert!(!desk.mark().exists(), "neither the old mark nor a new one");

    drop(busy);
    until(&|| desk.mark().exists()).await;
    assert_ne!(std::fs::read(desk.mark()).unwrap(), old);
    assert_eq!(time_machine.asked.load(Ordering::SeqCst), asked + 1);
    proof.abort();

    // With the mark intact, confirming membership is enough. Connected
    // Devices does not have to deliver the permissions and removals again.
    desk.deliver(&permission(2)).await.unwrap();
    desk.restart();
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE));
}

/// The module ended before the proof was done.
#[tokio::test]
async fn a_start_after_one_without_a_proof_pauses() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.time_machine
        .proven_at_start
        .store(false, Ordering::SeqCst);
    desk.restart();
    desk.hear().await;
    assert!(desk.allows(SITE, COMPOSE), "the old mark still fits");
    desk.deliver(&removal(20, 5)).await.unwrap();
    assert!(!desk.mark().exists());
    desk.restart();
    desk.hear().await;
    assert!(!desk.allows(SITE, COMPOSE));
    desk.caught_up().await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_file_that_cant_be_read_allows_nothing_and_stays_as_it_is() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let good: Value = serde_json::from_slice(&std::fs::read(desk.file()).unwrap()).unwrap();
    let changed = |change: fn(&mut Value)| {
        let mut value = good.clone();
        change(&mut value);
        serde_json::to_vec(&value).unwrap()
    };
    for (case, bytes, advice) in [
        ("damaged", b"{\"version\":1".to_vec(), "ask for help"),
        ("not ours", b"{}".to_vec(), "ask for help"),
        (
            "an unknown member",
            changed(|file| file["new"] = json!(1)),
            "ask for help",
        ),
        (
            "a newer file",
            changed(|file| file["version"] = json!(2)),
            "Update",
        ),
        (
            "a newer state",
            changed(|file| {
                file["state"]["format"] = json!(cortexkit_fleet_guard::STATE_FORMAT + 1);
            }),
            "Update",
        ),
    ] {
        std::fs::write(desk.file(), &bytes).unwrap();
        desk.restart();
        assert!(!desk.allows(SITE, COMPOSE), "{case}");
        assert!(desk.grants.shared_rows().is_empty(), "{case}");
        let code = "shared_permissions_unreadable";
        assert_eq!(
            desk.grants.held_shared(None).await.unwrap_err().code(),
            code
        );
        assert_eq!(desk.deliver(&permission(2)).await.unwrap_err().code(), code);
        assert_eq!(
            desk.grants
                .shared_caught_up(1, Some(FLEET), None)
                .await
                .unwrap_err()
                .code(),
            code
        );
        desk.grants
            .remove_agent(CEDAR, &mut Counts::default())
            .await
            .unwrap();
        desk.ended = EndedAgents::default();
        assert_eq!(
            desk.outbox(false).await,
            super::super::outbox::Rest::UntilWoken
        );
        assert_eq!(std::fs::read(desk.file()).unwrap(), bytes, "{case}");
        assert!(desk.grants.fleet.unknown().is_some(), "{case}");
        let health = desk.health();
        assert_eq!(health.len(), 1, "{case}: {health:?}");
        assert!(health[0].contains(advice), "{case}: {health:?}");
    }
}

#[tokio::test]
async fn a_deleted_fonso_loses_its_shared_permissions_for_good() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.deliver(&Permission::new(2, vec![site("agent-marble", EXAMPLE, "browse")]).sign())
        .await
        .unwrap();
    assert!(desk.grants.agents_with_rows().contains(CEDAR));
    let mut counts = Counts::default();
    desk.grants.remove_agent(CEDAR, &mut counts).await.unwrap();
    let mut expected = Counts::default();
    expected.add("shared_permissions", 1);
    assert_eq!(counts, expected);
    assert_eq!(
        desk.answer(1),
        Some(("refused".into(), Some("agent_deleted".into())))
    );
    let agents = |desk: &Desk| {
        let rows = desk.grants.shared_rows();
        rows.iter()
            .map(|row| row.agent_id().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(agents(&desk), ["agent-marble"]);
    desk.restart();
    desk.deliver(&permission(1)).await.unwrap();
    assert_eq!(agents(&desk), ["agent-marble"]);
    assert!(!desk.allows(SITE, COMPOSE));
}

#[tokio::test]
async fn a_deletion_that_cant_be_saved_is_tried_again_and_counts_at_once() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let unblock = block(&desk.file());
    assert!(desk
        .grants
        .remove_agent(CEDAR, &mut Counts::default())
        .await
        .is_err());
    assert!(!desk.allows(SITE, COMPOSE));
    unblock();
    desk.grants
        .remove_agent(CEDAR, &mut Counts::default())
        .await
        .unwrap();
    assert!(desk.grants.agents_with_rows().is_empty());
}

/// An older version has no idea of the new file. It works on the old one as
/// before, asks for what only a record allowed, and leaves the new one alone.
#[tokio::test]
async fn an_older_version_beside_the_new_file_works_as_before() {
    let mut desk = Desk::ready().await;
    desk.grants
        .upsert(
            local(CEDAR, GrantSubject::Domain("example.org".into())),
            NOW,
        )
        .unwrap();
    desk.deliver(&permission(1)).await.unwrap();
    let saved = std::fs::read(desk.file()).unwrap();
    let mark = std::fs::read(desk.mark()).unwrap();
    {
        let storage = FilesystemAgentGrantStorage::new(desk.local_file())
            .with_format_floor(cerebellum_core::format_floor::FormatFloor::isolated());
        let older = Arc::new(
            AgentGrants::open_filesystem(storage, Some("machine".into()))
                .with_clock(desk.clock.clone()),
        );
        let allows = |origin| older.authorize(&cedar(), browse(origin, COMPOSE)).is_some();
        assert!(allows("https://example.org"));
        assert!(!allows(SITE));
        older
            .upsert(
                local(CEDAR, GrantSubject::Domain("example.net".into())),
                NOW,
            )
            .unwrap();
    }
    assert_eq!(std::fs::read(desk.file()).unwrap(), saved);
    assert_eq!(std::fs::read(desk.mark()).unwrap(), mark);
    desk.restart();
    assert!(desk.allows("https://example.org", COMPOSE));
    assert!(desk.allows("https://example.net", COMPOSE));
    assert!(!desk.allows(SITE, COMPOSE));
    desk.hear().await;
    for origin in ["https://example.org", "https://example.net", SITE] {
        assert!(desk.allows(origin, COMPOSE), "{origin}");
    }
}

#[tokio::test]
async fn another_group_pauses_the_records_and_no_group_ends_them_here() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.devices
        .say(|book| book["fleet_id"] = json!("fleet-two"));
    let refused = desk.deliver(&permission(2)).await.unwrap_err();
    assert_eq!(refused.code(), "fleet_mismatch");
    assert!(!desk.allows(SITE, COMPOSE));
    // A key book that doesn't say anything about the group changes nothing.
    desk.devices.say(|_| {});
    desk.caught_up().await;
    assert!(desk.allows(SITE, COMPOSE));
    desk.devices.say(|book| {
        book.as_object_mut().unwrap().remove("fleet_id");
    });
    desk.deliver(&permission(2)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    let refused = desk.deliver(&permission(3)).await.unwrap_err();
    assert_eq!(refused.code(), "no_current_fleet");
    assert!(!desk.allows(SITE, COMPOSE));
}

/// Two permissions, and the removal of the first one is lost with a restore.
pub(super) async fn restored() -> Desk {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let backup = std::fs::read(desk.file()).unwrap();
    desk.deliver(&removal(20, 1)).await.unwrap();
    std::fs::write(desk.file(), &backup).unwrap();
    desk.restart();
    desk
}

async fn says_caught_up(desk: &Desk) {
    desk.hear().await;
    let name = desk.devices.last_question();
    let reply = desk
        .grants
        .shared_caught_up(7, Some(FLEET), name.as_deref())
        .await;
    assert_eq!(reply.unwrap(), json!({}));
}

/// Connected Devices doesn't know of the restore before this start has asked: by its
/// own books this computer has everything, the lost removal included.
#[tokio::test(start_paused = true)]
async fn a_catch_up_that_this_start_didnt_ask_for_ends_no_pause() {
    let desk = restored().await;
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "it came before the outbox ran");

    // A question that nobody has taken over is none.
    let minute = std::time::Duration::from_secs(60);
    desk.devices.takes.store(false, Ordering::SeqCst);
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "the question got lost");

    desk.devices.takes.store(true, Ordering::SeqCst);
    desk.outbox(false).await;
    let asked = desk.devices.calls_of(carrier::RESYNC).len();
    assert_eq!(asked, 1, "not again within a minute");
    tokio::time::advance(minute).await;
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 2);

    desk.devices.go_silent();
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "nobody could read the keys");

    // Connected Devices was away, so the question from before counts no more.
    desk.devices.say(|_| {});
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "it can be from before that");
    tokio::time::advance(minute).await;
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 3);
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

/// Only the empty reply says that everything will come.
#[tokio::test(start_paused = true)]
async fn a_question_that_was_answered_in_another_form_ends_no_pause() {
    let desk = restored().await;
    for other in [
        json!({"outcome": "refused"}),
        json!({"result": {}}),
        Value::Null,
    ] {
        *desk.devices.resync.lock().unwrap() = other.clone();
        desk.outbox(false).await;
        says_caught_up(&desk).await;
        assert!(!desk.allows(SITE, COMPOSE), "{other}");
        tokio::time::advance(std::time::Duration::from_secs(60)).await;
    }
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 3);
    *desk.devices.resync.lock().unwrap() = json!({});
    desk.outbox(false).await;
    says_caught_up(&desk).await;
    assert!(!desk.grants.fleet.records().paused);
}

/// What was asked for one group says nothing about another one.
#[tokio::test(start_paused = true)]
async fn a_catch_up_counts_only_for_the_group_that_was_asked_about() {
    let desk = Desk::ready().await;
    desk.devices
        .say(|book| book["fleet_id"] = json!("fleet-two"));
    desk.hear().await;
    let paused = || desk.grants.fleet.records().paused;
    desk.answered("fleet-two").await;
    assert!(paused());
    tokio::time::advance(std::time::Duration::from_secs(60)).await;
    desk.outbox(false).await;
    desk.answered("fleet-two").await;
    assert!(!paused());
}

/// The computer leaves its group and comes back to it.
pub(super) async fn goes_away_and_comes_back(desk: &Desk) {
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    desk.devices.say(|_| {});
    desk.hear().await;
}

/// While it was away, nobody brought it the removals of its group.
#[tokio::test(start_paused = true)]
async fn a_computer_that_comes_back_to_its_group_waits_for_a_new_catch_up() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    assert!(desk.allows(SITE, COMPOSE));
    goes_away_and_comes_back(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE));
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE), "nobody has asked since then");

    // It asks at once, also if it asked for something else less than a minute ago.
    desk.outbox(false).await;
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

#[tokio::test(start_paused = true)]
async fn a_question_from_before_the_computer_was_away_answers_nothing() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.devices.slow.store(true, Ordering::SeqCst);
    tokio::join!(
        desk.grants.fleet.ask_for_all(),
        goes_away_and_comes_back(&desk)
    );
    assert_eq!(desk.devices.calls_of(carrier::RESYNC).len(), 1);
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE));
}

/// The disk was full just while the computer was away.
#[tokio::test(start_paused = true)]
async fn being_away_counts_although_it_couldnt_be_saved() {
    let desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    let unblock = block(&desk.file());
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    unblock();
    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(!desk.allows(SITE, COMPOSE));
    desk.outbox(false).await;
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

/// The same while the first look of a start couldn't be saved. The mark still fits then,
/// so nothing else would start the pause.
#[tokio::test]
async fn being_away_counts_before_the_first_look_of_a_start_was_saved() {
    let mut desk = Desk::ready().await;
    desk.deliver(&permission(1)).await.unwrap();
    desk.deliver(&Permission::new(2, vec![site("agent-marble", EXAMPLE, "browse")]).sign())
        .await
        .unwrap();
    // A Fonso that was deleted meanwhile gives the first look something to save.
    desk.ended.insert("agent-marble");
    let mut undo = None;
    desk.reopen(|file| {
        undo = Some(block(file));
        Box::new(|| {})
    });
    assert!(!desk.allows(SITE, COMPOSE));
    desk.devices.say(|book| book["fleet_id"] = Value::Null);
    desk.hear().await;
    undo.unwrap()();
    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(desk.grants.fleet.records().opened);
    assert!(!desk.allows(SITE, COMPOSE), "a removal may be missing");
    desk.outbox(false).await;
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}

/// The removal was acknowledged, so it doesn't come again. It has to count before
/// the permissions do.
#[tokio::test]
async fn a_removal_that_waits_for_the_keys_counts_in_the_step_that_ends_the_pause() {
    let desk = restored().await;
    desk.outbox(false).await;
    desk.devices.go_silent();
    desk.deliver(&removal(20, 1)).await.unwrap();
    says_caught_up(&desk).await;
    assert!(!desk.allows(SITE, COMPOSE));
    assert_eq!(desk.grants.shared_rows().len(), 1, "nobody has checked it");

    desk.devices.say(|_| {});
    desk.caught_up().await;
    assert!(!desk.grants.fleet.records().paused);
    assert!(desk.grants.shared_rows().is_empty());
    assert!(!desk.allows(SITE, COMPOSE));
}

/// Its answer is final, so nothing would ever end a pause that waits for it.
#[tokio::test]
async fn a_record_of_a_removed_device_doesnt_keep_the_pause_alive() {
    let desk = restored().await;
    desk.outbox(false).await;
    let old_phone = SigningKey::from_slice(&[8; 32]).unwrap();
    let public = public_key(&old_phone);
    desk.devices.say(|book| {
        book["devices"].as_array_mut().unwrap().push(json!({
            "fingerprint": fingerprint(&public),
            "public_key_b64url": URL_SAFE_NO_PAD.encode(&public),
            "registered_at_ms": 1,
            "removed_after": NOW,
        }));
    });
    let late = Permission::new(5, vec![site(CEDAR, EXAMPLE, "browse")]).sign_with(&old_phone);
    desk.deliver(&late).await.unwrap();
    assert_eq!(
        desk.answer(5),
        Some(("refused".into(), Some("signer_removed".into())))
    );
    desk.deliver(&permission(2)).await.unwrap();
    says_caught_up(&desk).await;
    assert!(desk.allows(SITE, COMPOSE));
}
