//! Removing a shared permission that doesn't count just then, because the records pause or
//! because it waits for the person's check. It's a removal like any other: no answer from
//! before brings back a part of it.

use super::mail::{cutoff, here, scope, ACME, ADA};
use super::mail_page::row_id;
use super::signed_mail::sending;
use super::*;
use crate::agent_grants::browser_answer::BrowserAnswerAdmission;
use crate::agent_grants::{AgentGrant, BrowserTarget, GrantSubject};
use crate::cingulate_client::answer_time::{applying_card, AnswerTime, Raised};
use crate::email_rules::matching::{Path as Way, Refusal};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Why {
    Paused,
    Waits,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Route {
    ById,
    GivenUp,
    Everywhere,
    FromElsewhere,
    ReplacedByAnother,
    OnlyPauses,
}

const ROUTES: [Route; 6] = [
    Route::ById,
    Route::GivenUp,
    Route::Everywhere,
    Route::FromElsewhere,
    Route::ReplacedByAnother,
    Route::OnlyPauses,
];

/// A desk with this permission, which doesn't count.
async fn desk_with(row: RowInput, why: Why) -> Desk {
    let mut desk = Desk::ready().await;
    let permission = Permission::new(1, vec![row]);
    if why == Why::Waits {
        desk.setting.say("tap_and_check");
        desk.deliver(&permission.sign_with(&tap_key()))
            .await
            .unwrap();
    } else {
        desk.deliver(&permission.sign()).await.unwrap();
        std::fs::remove_file(desk.mark()).unwrap();
        desk.restart();
        assert!(desk.grants.fleet.records().paused);
    }
    desk
}

fn pass(desk: &Desk, ms: u64) {
    desk.clock.advance_ms(ms);
    desk.uptime.advance_ms(ms);
}

async fn remove(desk: &mut Desk, route: Route, key: &str, row: RowInput) {
    match route {
        Route::ById => {
            let removed = desk.grants.remove_shared_row(&row_id(1, 0)).await;
            assert_eq!(removed.unwrap().count, 1);
        }
        Route::GivenUp => {
            let its = |holder: &GrantHolder, _: &GrantSubject| *holder == cedar();
            let site = GrantSubject::Domain("example.com".into());
            let removed = desk
                .grants
                .remove_shared_here(its, Some((CEDAR, &site)))
                .await;
            assert_eq!(removed.unwrap().count, 1);
        }
        Route::Everywhere => assert!(desk.remove_everywhere(1, key).await.0),
        Route::FromElsewhere => {
            desk.deliver(&removal_at(20, 1, desk.grants.now_ms()))
                .await
                .unwrap();
        }
        Route::ReplacedByAnother => {
            let mut other = Permission::new(2, vec![row]);
            other.replaces = vec![id(1)];
            other.issued_at_ms = desk.grants.now_ms();
            desk.deliver(&other.sign()).await.unwrap();
        }
        Route::OnlyPauses => {
            std::fs::remove_file(desk.mark()).unwrap();
            desk.restart();
        }
    }
}

#[tokio::test]
async fn an_older_answer_doesnt_give_back_a_site_that_was_removed_while_it_didnt_count() {
    for why in [Why::Paused, Why::Waits] {
        for route in ROUTES {
            let case = format!("{why:?} {route:?}");
            let row = site(CEDAR, EXAMPLE, "browse");
            let mut desk = desk_with(row.clone(), why).await;
            if route == Route::OnlyPauses {
                desk.caught_up().await;
            }
            pass(&desk, 60_000);
            let answered = (desk.grants.now_ms(), desk.grants.accepted_uptime_ms());
            pass(&desk, 60_000);
            remove(&mut desk, route, &row_key(CEDAR, EXAMPLE), row).await;
            pass(&desk, 60_000);
            let public = AgentGrant {
                id: String::new(),
                holder: cedar(),
                subject: GrantSubject::AllSites,
                browser_target: Some(BrowserTarget::AgentProfile),
                machine_uuid: "machine".into(),
                granted_at_ms: answered.0,
                expires_at_ms: None,
                card_ref: Some("older".into()),
                max_level: 3,
                hazards: Vec::new(),
                team_id: None,
                designated_requirement: None,
            };
            let batch = vec![(public, BrowserAnswerAdmission::Insert)];
            let time = AnswerTime::Answered(answered.0);
            applying_card(time, answered.1, Raised::AfterRemovals(0), || {
                let now = desk.grants.now_ms();
                desk.grants
                    .apply_browser_answer(batch, Some(answered.0), now, None)
                    .unwrap();
            });
            let rows = desk.grants.live_rows(None, desk.grants.now_ms()).unwrap();
            let counts = rows.iter().any(|row| row.subject == GrantSubject::AllSites);
            let nothing_removed = matches!(route, Route::ReplacedByAnother | Route::OnlyPauses);
            assert_eq!(counts, nothing_removed, "{case}");
        }
    }
}

/// The card about an email is still open. Its answer is from before the removal, so it can't
/// save a rule any more.
#[tokio::test]
async fn an_open_card_about_emails_ends_when_their_permission_is_removed_while_it_doesnt_count() {
    for why in [Why::Paused, Why::Waits] {
        for route in ROUTES {
            if matches!(route, Route::GivenUp | Route::OnlyPauses) {
                // A Fonso gives up websites only, and a pause closes no card by itself here.
                continue;
            }
            let case = format!("{why:?} {route:?}");
            let mut desk = desk_with(sending(CEDAR, ADA, ACME), why).await;
            let to = ["boss@acme.com".to_owned()];
            let drain = crate::grant_revokes::FirstDrain::default();
            let evaluated = desk
                .rules
                .evaluate_with(
                    scope(CEDAR, ADA, &to),
                    || async { Some(here()) },
                    &drain,
                    cutoff(),
                    true,
                )
                .await
                .unwrap();
            let Way::Review(review) = evaluated.path else {
                panic!("{case}: the email asks");
            };
            let key = format!("agent:{CEDAR}|connection:apple-mail:{ADA}|email:{ACME}");
            remove(&mut desk, route, &key, sending(CEDAR, ADA, ACME)).await;
            let approved = desk.rules.approve(&review, cutoff()).await;
            let expected = match route {
                Route::ReplacedByAnother => Ok(()),
                _ => Err(Refusal::Withdrawn),
            };
            assert_eq!(approved, expected, "{case}");
        }
    }
}
