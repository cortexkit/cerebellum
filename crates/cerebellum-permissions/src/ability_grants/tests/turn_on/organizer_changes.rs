use cerebellum_core::format_floor::{module_directory, ABILITY_CHANGES_TREE};

use super::*;
use crate::ability_changes::{store::Store, Phase, Step};

#[tokio::test]
async fn answered_access_card_replaces_the_grant_only_after_withdrawing_its_opt_in() {
    // The removal of the old opt-in works, or the store is unreadable, or the
    // removal can't be saved.
    for (corrupt, fails) in [(false, false), (true, false), (false, true)] {
        let home = DataHome::new();
        let changes = Arc::new(Store::open(&home.0));
        let seed = home.store(Some(MACHINE));
        save(&seed, row());
        let previous = snapshot(&seed).row.unwrap();
        changes
            .load(|| true)
            .unwrap()
            .enable_grants(&[&previous], 10)
            .unwrap();
        // A change that waits for its own card when this one is answered.
        let waiting = changes
            .load(|| true)
            .unwrap()
            .begin_attempt(&previous)
            .unwrap()
            .unwrap();
        let changes_path = module_directory(&home.0)
            .join(ABILITY_CHANGES_TREE)
            .join("ability-changes.json");
        if corrupt {
            fs::write(&changes_path, b"unreadable store").unwrap();
        }
        if fails {
            changes.fail_at(&[(Step::Pending, Phase::Before)]);
        }
        let changes_file = fs::read(&changes_path).unwrap();
        drop(seed);
        let grants = home
            .store(Some(MACHINE))
            .with_organizer_changes(Some(changes.clone()));
        let service = cingulate();
        let desk = ConsentDesk::new(Arc::new(service.clone()));
        let caller = live("organizer-card");
        let mut session = desk.session(&caller).await.unwrap();
        let package = package();
        service.then(wire::CONSENT_REQUEST, raised(ASK));
        let filed = file(
            &grants,
            &mut session,
            &package,
            offer(&package, &["replacement"]).await,
        )
        .await;
        let version = AbilityVersion::from_package(&package);
        let seen = Mutex::new(Vec::new());
        let choices = sources(&["replacement"]);
        let settle = TurnOnSettlement {
            grants: &grants,
            resolve: crate::ability_grants::turn_on::OfferLookup::Fixture(&|_| {
                Lookup::Available(version.clone())
            }),
            choices: &choices,
            publish: &|change| seen.lock().unwrap().push(change),
            catalog: None,
        };
        service.then(
            wire::CONSENT_AWAIT,
            Reply::Result(allow(&filed.offered, first(&filed.offered))),
        );
        let answer = settle
            .await_filed(&mut session, &filed, PARK, pending())
            .await;
        let saved = snapshot(&grants).row.unwrap();
        if corrupt || fails {
            assert!(matches!(
                answer,
                CallAnswer::Denied(Some(Settlement::StoreUnavailable))
            ));
            assert_eq!(saved, previous);
            assert!(seen.lock().unwrap().is_empty());
            // Above all, the store wasn't emptied.
            assert_eq!(fs::read(&changes_path).unwrap(), changes_file);
            let loaded = changes.load(|| true).unwrap();
            assert!(loaded.live_opt_in(&previous).is_err());
        } else {
            assert!(matches!(answer, CallAnswer::Covered { .. }));
            assert_eq!(
                saved.picks.stores[Token::Calendar.as_str()],
                ["replacement"]
            );
            assert_eq!(seen.lock().unwrap().len(), 1);
            let loaded = changes.load(|| true).unwrap();
            assert!(loaded.image().unwrap().opt_ins.is_empty());
            drop(loaded);
            let withdrawn = tokio::time::timeout(Duration::ZERO, waiting.withdrawn());
            assert!(withdrawn.await.is_ok());
        }
    }
}
