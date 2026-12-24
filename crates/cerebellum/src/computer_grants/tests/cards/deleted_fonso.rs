//! "Allow until the app closes" is kept in memory only, so no file says that a
//! Fonso has it. It ends with the Fonso, also for a session that still runs.

use super::*;

const GONE: &str = "test-project";
const OTHER: &str = "another-project";

fn app() -> GrantNeed {
    GrantNeed::App {
        bundle_identity: PROCESS_BUNDLE.into(),
        display_name: "Editor".into(),
        code: writable_code(),
    }
}

/// A session of `agent` with a service and a scope of its own.
fn session(agent: &str) -> (Arc<CardService>, Arc<ConsentContext>) {
    let service = CardService::new();
    let mut scope = stamp(agent);
    scope.scope_ref = format!("session of {agent}");
    let mut consent = context(TestCarrier::with_scope(&service, scope.clone()));
    consent.caller = GrantCaller::new(format!("chat of {agent}"), agent.into(), true);
    consent.caller.scope = Some(crate::scope_watch::ScopeKey::from_stamp(&scope));
    (service, Arc::new(consent))
}

type Asked = tokio::task::JoinHandle<Result<GrantAdmission, ConsentRefusal>>;

fn ask(grants: &Arc<ComputerGrants>, consent: &Arc<ConsentContext>) -> Asked {
    let (grants, consent) = (grants.clone(), consent.clone());
    tokio::spawn(async move {
        grants
            .require(&app(), &consent, &CancelHandle::pending())
            .await
    })
}

async fn allow(service: &CardService) {
    let card = service.card(1, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"})),
    ));
}

/// What the removal does to the permissions, in its order.
fn remove(grants: &ComputerGrants, agent: &str) {
    grants
        .agent_grants()
        .remove_agent(agent, &mut crate::deleted_fonso::Counts::default())
        .unwrap();
    grants.revoke_process_approvals_for_agent(agent);
}

#[tokio::test]
async fn removing_a_fonso_ends_its_process_approvals_and_no_other() {
    let grants = grants();
    let mut admitted = Vec::new();
    for agent in [GONE, OTHER] {
        let (service, consent) = session(agent);
        let asked = ask(&grants, &consent);
        allow(&service).await;
        admitted.push((asked.await.unwrap().unwrap(), consent, service));
    }
    assert_eq!(
        grants.agents_with_process_approvals(),
        [GONE, OTHER].map(String::from).into()
    );

    remove(&grants, GONE);

    assert!(!admitted[0].0.commit(), "a call under way sends no more");
    assert!(!grants.holds(&admitted[0].1.caller, &app()));
    assert!(admitted[1].0.commit());
    assert!(grants.holds(&admitted[1].1.caller, &app()));
    assert_eq!(
        grants.agents_with_process_approvals(),
        [OTHER.to_owned()].into()
    );
}

/// The person answers just after the removal: to a card that was open, and to
/// one that was still on its way.
#[tokio::test]
async fn an_answer_that_arrives_after_the_removal_allows_nothing() {
    for on_its_way in [false, true] {
        let grants = grants();
        let (service, consent) = session(GONE);
        service.hold_receipt.send_replace(on_its_way);
        let asked = ask(&grants, &consent);
        let card = service.card(1, 1).await.header.corr;
        if !on_its_way {
            until(|| !lock(&grants.state).questions.is_empty()).await;
        }
        assert_eq!(
            grants.agents_with_process_approvals(),
            [GONE.to_owned()].into(),
            "a Fonso that is only being asked is found too"
        );

        remove(&grants, GONE);

        if !on_its_way {
            assert!(
                grants.agents_with_process_approvals().is_empty(),
                "the open question ends with the removal, not with its answer"
            );
        }
        assert!(service.answer(
            card,
            ScriptedAnswer::Answered(json!({"decision":"allow_running_app"})),
        ));
        service.hold_receipt.send_replace(false);
        let Err(refusal) = asked.await.unwrap() else {
            panic!("allowed; the card was on its way: {on_its_way}");
        };
        if on_its_way {
            // The card is dropped as it arrives, not only its answer.
            assert!(
                matches!(
                    refusal,
                    ConsentRefusal::Unavailable {
                        reason: "scope_ended",
                        ..
                    }
                ),
                "{refusal:?}"
            );
        }
        assert!(!grants.holds(&consent.caller, &app()));
        assert!(grants.agents_with_process_approvals().is_empty());
    }
}

/// A session that outlives its Fonso can still raise a card.
#[tokio::test]
async fn a_card_raised_after_the_removal_allows_nothing() {
    let grants = grants();
    let (service, consent) = session(GONE);
    remove(&grants, GONE);
    let asked = ask(&grants, &consent);
    allow(&service).await;
    assert!(matches!(
        asked.await.unwrap(),
        Err(ConsentRefusal::Unavailable {
            reason: "grant_not_recorded",
            ..
        })
    ));
    assert!(!grants.holds(&consent.caller, &app()));
    assert!(
        grants.agents_with_process_approvals().is_empty(),
        "an answered question names nobody"
    );
}

/// The approval is still there, because the removal hasn't come to it yet.
#[tokio::test]
async fn an_approval_that_is_still_there_allows_a_deleted_fonso_nothing() {
    let grants = grants();
    let (service, consent) = session(GONE);
    let asked = ask(&grants, &consent);
    allow(&service).await;
    let admitted = asked.await.unwrap().unwrap();
    assert!(admitted.commit());

    grants.agent_grants().end_for_test(GONE);

    assert!(!admitted.commit(), "a call under way sends no more");
    assert!(!grants.holds(&consent.caller, &app()));
    assert!(!grants.has_live_process_approvals(consent.caller.scope.as_ref().unwrap()));
}

/// The removal must find it all the same.
#[tokio::test]
async fn an_approval_of_a_deleted_fonso_is_still_found_for_its_removal() {
    let grants = grants();
    let (service, consent) = session(GONE);
    let asked = ask(&grants, &consent);
    allow(&service).await;
    let _admitted = asked.await.unwrap().unwrap();
    grants.agent_grants().end_for_test(GONE);
    assert_eq!(
        grants.agents_with_process_approvals(),
        [GONE.to_owned()].into()
    );
}
