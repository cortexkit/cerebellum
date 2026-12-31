use cerebellum_core::format_floor::{module_directory, ABILITY_CHANGES_TREE};

use super::*;
use crate::ability_changes::{store::Store, Phase, Step};

#[tokio::test]
async fn mixed_organizer_and_mail_settings_check_the_proof_before_writing_either_store() {
    use std::num::NonZeroU64;

    use crate::ability_grants::{settings_save::SettingsSave, GuardRefusal};

    for (with_mail, limited) in [(true, true), (true, false), (false, false)] {
        let home = DataHome::new();
        let changes = Arc::new(Store::open(&home.0));
        let grants = Arc::new(
            home.store(Some(MACHINE))
                .with_organizer_changes(Some(changes.clone())),
        );
        let row_for = |token, pick: &str| {
            let version =
                AbilityVersion::from_package(&parse_builtin(builtin_manifest(token)).unwrap());
            let row = GrantRow {
                agent_id: AGENT.into(),
                ability: version.ability.clone(),
                reach: version.reach.clone(),
                reach_digest: version.reach_digest.clone(),
                acts_allowed: version.acts,
                picks: Picks {
                    stores: [(token.as_str().into(), vec![pick.into()])].into(),
                    apps: vec![],
                    sites: vec![],
                    mail_address: None,
                },
                granted_at_ms: 1,
                machine_uuid: None,
            };
            let stamp = grants.snapshot(AGENT, &row.ability).unwrap().stamp;
            (version, row, stamp)
        };
        let (calendar, calendar_row, calendar_stamp) = row_for(Token::Calendar, "calendar-one");
        let (_, mail_row, mail_stamp) = row_for(Token::Mail, "mailbox-one");
        let opt_in = grants
            .capture_settings_change(&calendar, None, Some(true), || true)
            .unwrap_or_else(|_| panic!("the Calendar opt-in is available"));
        let requests = std::iter::once((calendar_row.clone(), calendar_stamp, opt_in.as_ref()))
            .chain(with_mail.then(|| (mail_row.clone(), mail_stamp, None)));
        let captured = grants.capture_settings_save(requests).unwrap();
        let proof = if with_mail {
            grants.enable_unrestricted_mail_fixture(AGENT);
            Some(
                grants
                    .settings_mail_proof(AGENT, tokio::time::Instant::now() + HANG_GUARD)
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        if limited {
            grants.observe_mail_limit(AGENT, NonZeroU64::MIN).unwrap();
        }
        let changes_file = module_directory(&home.0)
            .join(ABILITY_CHANGES_TREE)
            .join("ability-changes.json");
        let before = (fs::read(home.path()).ok(), fs::read(&changes_file).ok());
        let result = grants
            .commit_settings_save(
                captured,
                proof.as_ref(),
                || true,
                |stale, reasons| {
                    assert!(stale.iter().all(|stale| !stale));
                    if limited {
                        assert_eq!(reasons, [None, Some(GuardRefusal::MailLimited)]);
                    } else {
                        assert!(reasons.iter().all(Option::is_none));
                    }
                    // The library must reject a stale Mail proof even if the caller admits.
                    true
                },
                None,
            )
            .unwrap();
        if limited {
            assert!(result.is_none());
            assert_eq!(
                (fs::read(home.path()).ok(), fs::read(&changes_file).ok()),
                before
            );
            assert!(grants
                .snapshot(AGENT, &calendar_row.ability)
                .unwrap()
                .row
                .is_none());
            assert!(grants
                .snapshot(AGENT, &mail_row.ability)
                .unwrap()
                .row
                .is_none());
        } else {
            assert!(matches!(result, Some(SettingsSave::Saved(_))));
            let saved = grants
                .snapshot(AGENT, &calendar_row.ability)
                .unwrap()
                .row
                .unwrap();
            assert!(changes
                .load(|| true)
                .unwrap()
                .live_opt_in(&saved)
                .unwrap()
                .is_some());
            assert_eq!(
                grants
                    .snapshot(AGENT, &mail_row.ability)
                    .unwrap()
                    .row
                    .is_some(),
                with_mail
            );
        }
    }
}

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
