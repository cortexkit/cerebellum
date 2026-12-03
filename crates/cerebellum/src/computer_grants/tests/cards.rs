use super::*;
use crate::agent_grants::{GrantHolder, GrantSubject};

fn grants() -> Arc<ComputerGrants> {
    Arc::new(ComputerGrants::open(
        Arc::new(InMemoryGrantStorage::new()),
        Some("machine-card".into()),
    ))
}

struct AppProcessFixture {
    pid: u32,
    generation: std::sync::atomic::AtomicU32,
    writable: bool,
}

struct SignerFixture(AppIdentity);

impl AppCode for SignerFixture {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        Ok(self.0.clone())
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(self.0.designated_requirement == requirement)
    }
}

#[tokio::test]
async fn non_process_bound_app_cards_keep_their_pinned_bytes() {
    let golden =
        include_str!("../../../tests/fixtures/cingulate-consent-cards-v1/app-control.json");
    for (case, display, team_id, requirement, ad_hoc, expect_always) in [
        (
            "macOS signed",
            "Editor",
            Some("ABCDE12345"),
            "certificate leaf[subject.OU] = \"ABCDE12345\"",
            false,
            true,
        ),
        (
            "Linux unpackaged",
            "Editor",
            None,
            "unpackaged fixture digest",
            true,
            false,
        ),
        (
            "Windows machine-wide signed",
            "Editor (any program this publisher, Example, signs as editor.exe)",
            None,
            "machine-wide fixture signer",
            false,
            false,
        ),
    ] {
        let service = CardService::new();
        let grants = grants();
        let consent = context(TestCarrier::new(&service));
        let need = GrantNeed::App {
            bundle_identity: "com.example.Editor".into(),
            display_name: display.into(),
            code: Arc::new(SignerFixture(AppIdentity {
                team_id: team_id.map(str::to_owned),
                designated_requirement: requirement.into(),
                ad_hoc,
                apple_anchored: false,
            })),
        };
        let task = tokio::spawn(async move {
            grants
                .require(&need, &consent, &CancelHandle::pending())
                .await
        });
        let card = service.card(1, 1).await;
        let mut expected: Value = serde_json::from_str(golden).unwrap();
        expected.as_object_mut().unwrap().remove("requester_ref");
        if !expect_always {
            expected["scope"] = json!({"app": "com.example.Editor"});
            assert_eq!(
                expected["options"].as_array_mut().unwrap().remove(1)["id"],
                "allow_always"
            );
        }
        if case == "Windows machine-wide signed" {
            expected["options"][0]["label"] = json!(format!("Use {display} for 30 minutes"));
            expected["prompt"] = json!(format!("Allow access to {display}?"));
            expected["target"]["label"] = json!(display);
        }
        let actual = &service.calls()[0].1;
        assert_eq!(
            serde_json::to_string(actual).unwrap(),
            serde_json::to_string(&expected).unwrap(),
            "{case}"
        );
        assert!(service.answer(card.header.corr, ScriptedAnswer::NoAnswer));
        assert!(task.await.unwrap().is_err());
    }
}

impl AppCode for AppProcessFixture {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        SignedByFixtureTeam.identity()
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        SignedByFixtureTeam.satisfies(requirement)
    }

    fn process_approval(
        &self,
    ) -> Result<Option<cerebellum_computer::platform::ProcessGrant>, AppIdentityUnreadable> {
        let generation = self.generation.load(std::sync::atomic::Ordering::Relaxed);
        if generation == 0 {
            return Err(AppIdentityUnreadable::Failed {
                detail: "app exited".into(),
            });
        }
        Ok(self
            .writable
            .then(|| cerebellum_computer::platform::ProcessGrant {
                pid: self.pid,
                bundle_identity: "com.example.Editor".into(),
                process_generation_evidence: generation.to_string(),
            }))
    }
}

#[tokio::test]
async fn writable_app_approval_only_covers_the_exact_running_process() {
    use std::sync::atomic::Ordering::Relaxed;

    let service = CardService::new();
    let grants = grants();
    let consent = Arc::new(context(TestCarrier::new(&service)));
    let code = Arc::new(AppProcessFixture {
        pid: 23,
        generation: 1.into(),
        writable: true,
    });
    let need = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: code.clone(),
    };
    let require = || {
        let (grants, need, consent) = (grants.clone(), need.clone(), consent.clone());
        tokio::spawn(async move {
            grants
                .require(&need, &consent, &CancelHandle::pending())
                .await
        })
    };
    let task = require();
    let card = service.card(1, 1).await;
    let request = &service.calls()[0].1;
    let choices: Vec<_> = request["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["id"].as_str().unwrap())
        .collect();
    assert_eq!(choices, ["allow_running_app", "deny"]);
    assert_eq!(request["options"][0]["label"], "Allow until the app closes");
    assert_eq!(
        request["options"][0]["detail"],
        "Other programs can change this app's files"
    );
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_always"}))
    ));
    assert!(matches!(
        task.await.unwrap(),
        Err(ConsentRefusal::Unavailable {
            reason: "unrecognized_answer",
            ..
        })
    ));
    assert!(!grants.holds(&consent.caller, &need));

    let task = require();
    let card = service.card(1, 1).await;
    assert!(service.answer(
        card.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
    ));
    let admission = task.await.unwrap().unwrap();
    assert!(admission.commit());
    assert!(grants.holds(&consent.caller, &need));
    assert!(grants
        .agent_grants()
        .live_rows(None, grants.agent_grants().now_ms())
        .unwrap()
        .is_empty());
    let other_conversation = GrantCaller {
        conversation_key: "another".into(),
        ..consent.caller.clone()
    };
    assert!(!grants.holds(&other_conversation, &need));
    code.generation.store(0, Relaxed);
    assert!(!admission.commit());
    code.generation.store(2, Relaxed);
    assert!(!admission.commit());
    assert!(!grants.holds(&consent.caller, &need));

    let task = require();
    let relaunched = service.card(1, 1).await;
    assert_ne!(relaunched.header.corr, card.header.corr);
    assert!(service.answer(
        relaunched.header.corr,
        ScriptedAnswer::Answered(json!({"decision":"allow_running_app"}))
    ));
    let new_admission = task.await.unwrap().unwrap();
    assert!(new_admission.commit());
    grants.forget_conversation_questions(&consent.caller.conversation_key);
    assert!(!new_admission.commit());
    assert!(!grants.holds(&consent.caller, &need));
}

#[tokio::test]
async fn takeover_once_never_writes_a_row_and_the_next_call_asks_again() {
    let service = CardService::new();
    let carrier = TestCarrier::new(&service);
    let grants = grants();
    for number in 1..=2 {
        let task = {
            let grants = grants.clone();
            let context = context(carrier.clone());
            tokio::spawn(async move {
                grants
                    .require(&GrantNeed::Takeover, &context, &CancelHandle::pending())
                    .await
            })
        };
        let card = service.card(1, 1).await;
        assert!(service.answer(
            card.header.corr,
            ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
        ));
        let admission = task.await.unwrap().unwrap();
        assert!(admission.commit());
        assert!(admission.row.is_none());
        assert!(grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap()
            .is_empty());
        assert!(!grants.holds(&context(carrier.clone()).caller, &GrantNeed::Takeover));
        assert_eq!(
            service
                .calls()
                .iter()
                .filter(|(method, _)| method == wire::CONSENT_REQUEST)
                .count(),
            number
        );
    }
}

#[tokio::test]
async fn computer_once_remains_usable_without_a_holder_or_recording_store() {
    for no_holder in [true, false] {
        for need in [
            GrantNeed::Takeover,
            GrantNeed::App {
                bundle_identity: "com.example.Editor".into(),
                display_name: "Editor".into(),
                code: Arc::new(SignedByFixtureTeam),
            },
        ] {
            let service = CardService::new();
            let carrier = TestCarrier::new(&service);
            let grants =
                if no_holder {
                    grants()
                } else {
                    Arc::new(ComputerGrants::in_memory().with_agent_grants(Arc::new(
                        crate::agent_grants::AgentGrants::in_memory(None),
                    )))
                };
            let task = {
                let grants = grants.clone();
                let mut context = context(carrier);
                if no_holder {
                    context.caller.holder = None;
                }
                tokio::spawn(async move {
                    grants
                        .require(&need, &context, &CancelHandle::pending())
                        .await
                })
            };
            let card = service.card(1, 1).await;
            assert!(service.answer(
                card.header.corr,
                ScriptedAnswer::Answered(json!({"decision":"allow_once"}))
            ));
            let admission = task.await.unwrap().unwrap();
            assert!(admission.commit());
            assert!(admission.row.is_none());
            assert!(grants.agent_grants().live_rows(None, 0).unwrap().is_empty());
        }
    }
}

#[test]
fn filtered_computer_card_without_a_grant_choice_has_a_typed_refusal() {
    use crate::permission_cards::{require_grant_choice, GrantCardRefusal};
    for need in [
        GrantNeed::Takeover,
        GrantNeed::App {
            bundle_identity: "com.example.Editor".into(),
            display_name: "Editor".into(),
            code: Arc::new(SignedByFixtureTeam),
        },
    ] {
        let body = question_body(&need, &[DENY], false, None);
        assert_eq!(
            require_grant_choice(&body, None),
            Err(GrantCardRefusal::NoGrantHolder)
        );
        assert_eq!(
            require_grant_choice(
                &body,
                Some(&GrantHolder::Head {
                    agent_id: "head".into()
                })
            ),
            Err(GrantCardRefusal::GrantStoreUnavailable)
        );
    }
}

#[test]
fn app_and_takeover_card_answers_replace_in_place_and_worker_always_is_refused() {
    let grants = grants();
    let mut open = AnsweredQuestion {
        holder: Some(GrantHolder::Head {
            agent_id: "head".into(),
        }),
        card_ref: "card-one".into(),
        subject: Subject::App {
            conversation_key: "one".into(),
            bundle_identity: "com.example.Editor".into(),
        },
        offered: vec![ALLOW_30M, ALLOW_ALWAYS, COMPUTER_30M, COMPUTER_ALWAYS],
        identity: Some(SignedByFixtureTeam.identity().unwrap()),
    };
    for (temporary, permanent, subject) in [
        (
            ALLOW_30M,
            ALLOW_ALWAYS,
            GrantSubject::App("com.example.Editor".into()),
        ),
        (COMPUTER_30M, COMPUTER_ALWAYS, GrantSubject::WholeComputer),
    ] {
        let before = grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap()
            .len();
        assert!(matches!(
            grants.apply_answer(
                &open,
                &CardEnding::Granted {
                    choice_id: temporary.into()
                }
            ),
            Settlement::Allowed { .. }
        ));
        let first = grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap()
            .into_iter()
            .find(|row| row.subject == subject)
            .unwrap();
        assert_eq!(first.expires_at_ms, Some(first.granted_at_ms + 1_800_000));
        open.card_ref = "card-upgrade".into();
        assert!(matches!(
            grants.apply_answer(
                &open,
                &CardEnding::Granted {
                    choice_id: permanent.into()
                }
            ),
            Settlement::Allowed { .. }
        ));
        let rows = grants
            .agent_grants()
            .live_rows(None, grants.agent_grants().now_ms())
            .unwrap();
        assert_eq!(rows.len(), before + 1);
        let replaced = rows.into_iter().find(|row| row.subject == subject).unwrap();
        assert_eq!(replaced.id, first.id);
        assert_eq!(replaced.expires_at_ms, None);
        assert_eq!(replaced.card_ref.as_deref(), Some("card-upgrade"));
    }
    open.holder = Some(GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "worker".into(),
    });
    assert!(matches!(
        grants.apply_answer(
            &open,
            &CardEnding::Granted {
                choice_id: COMPUTER_ALWAYS.into()
            }
        ),
        Settlement::Ended {
            reason: "grant_not_recorded",
            ..
        }
    ));
}

#[test]
fn computer_offers_follow_holder_storage_and_signer_without_making_danger_the_only_grant() {
    let grants = grants();
    let mut caller = GrantCaller::new("conversation".into(), "head".into(), true);
    let need = GrantNeed::App {
        bundle_identity: "com.example.Editor".into(),
        display_name: "Editor".into(),
        code: Arc::new(SignedByFixtureTeam),
    };
    let identity = SignedByFixtureTeam.identity().unwrap();
    assert_eq!(
        grants.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_30M, ALLOW_ALWAYS, COMPUTER_30M, COMPUTER_ALWAYS, DENY]
    );
    assert_eq!(
        grants.offered_choices(&caller, &GrantNeed::Takeover, None),
        [ALLOW_ONCE, COMPUTER_30M, COMPUTER_ALWAYS, DENY]
    );
    let unreadable = ComputerGrants::in_memory().with_agent_grants(Arc::new(
        crate::agent_grants::AgentGrants::unavailable(
            crate::agent_grants::AgentGrantStoreError::NoMachineIdentity,
        ),
    ));
    assert_eq!(
        unreadable.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_ONCE, DENY]
    );
    caller.holder = Some(GrantHolder::Worker {
        agent_id: "head".into(),
        scope_ref: "worker".into(),
    });
    assert_eq!(
        grants.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_30M, COMPUTER_30M, DENY]
    );
    assert_eq!(
        grants.offered_choices(&caller, &GrantNeed::Takeover, None),
        [ALLOW_ONCE, COMPUTER_30M, DENY]
    );
    caller.holder = None;
    assert_eq!(
        grants.offered_choices(&caller, &need, Some(&identity)),
        [ALLOW_ONCE, DENY]
    );
}

#[test]
fn a_stripped_computer_danger_answer_never_mints_a_row() {
    let grants = grants();
    let open = AnsweredQuestion {
        holder: Some(GrantHolder::Head {
            agent_id: "head".into(),
        }),
        card_ref: "card".into(),
        subject: Subject::Takeover {
            conversation_key: "conversation".into(),
        },
        offered: vec![ALLOW_ONCE, COMPUTER_30M, COMPUTER_ALWAYS, DENY],
        identity: None,
    };
    assert!(matches!(
        grants.apply_answer(
            &open,
            &CardEnding::Declined {
                choice_id: COMPUTER_30M.into()
            }
        ),
        Settlement::Ended {
            reason: "unrecognized_answer",
            ..
        }
    ));
    assert!(grants
        .agent_grants()
        .live_rows(None, grants.agent_grants().now_ms())
        .unwrap()
        .is_empty());
}
