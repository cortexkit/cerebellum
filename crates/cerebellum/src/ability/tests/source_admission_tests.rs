use super::*;
use crate::TerminalCause;

#[tokio::test]
async fn a_mail_dispatch_gives_back_its_hold_on_error_panic_and_cancellation() {
    use crate::{
        ability_grants::{turn_on::AbilityVersion, AbilityGrants, GrantRow, Picks, Stamp},
        test_support::HANG_GUARD,
    };
    use cerebellum_ability::package::{builtin_manifest, parse_builtin};

    enum Ending {
        Error,
        Panic,
        Cancel(Arc<Block>),
    }
    struct MailSource(Ending);
    impl StatusSource for MailSource {
        fn status(&self, _: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
            Ok(vec![(
                Token::Mail,
                Availability {
                    unavailable_reason: None,
                },
            )])
        }

        fn read(
            &self,
            _: Token,
            _: &str,
            _: &ValidatedArgs,
            _: &BoundScope,
        ) -> Result<SourceRead, Refusal> {
            match &self.0 {
                Ending::Error => Err(Refusal::ScopeStale),
                Ending::Panic => panic!("synthetic reader stopped"),
                Ending::Cancel(block) => {
                    block.started.notify_one();
                    let mut done = block.done.lock().unwrap();
                    while !*done {
                        done = block.wake.wait(done).unwrap();
                    }
                    Err(Refusal::ScopeStale)
                }
            }
        }
    }

    for (ending, expected) in [
        (Ending::Error, Some(Refusal::ScopeStale)),
        (Ending::Panic, Some(Refusal::SourceFailed)),
        (Ending::Cancel(Arc::new(Block::default())), None),
    ] {
        let cancel = match &ending {
            Ending::Cancel(block) => Some(Release(Arc::clone(block))),
            _ => None,
        };
        let store = Arc::new(AbilityGrants::in_memory());
        let owner = "synthetic-mail-reader";
        store.enable_unrestricted_mail_fixture(owner);
        let version =
            AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Mail)).unwrap());
        let row = GrantRow {
            agent_id: owner.into(),
            ability: version.ability.clone(),
            reach: version.reach.clone(),
            reach_digest: version.reach_digest.clone(),
            acts_allowed: version.acts,
            granted_at_ms: 0,
            machine_uuid: None,
            picks: Picks {
                apps: vec![],
                sites: vec![],
                mail_address: None,
                stores: [(Token::Mail.as_str().into(), vec!["fixture-mailbox".into()])].into(),
            },
        };
        store
            .compare_and_write(row.clone(), Stamp::default())
            .unwrap()
            .unwrap();
        let stamp = store.snapshot(owner, &row.ability).unwrap().stamp;
        let guard = InvocationGuard::bind(&store, &row, stamp, version, None, None).unwrap();
        let call = guard.mail_call().unwrap();
        let reader =
            AbilityPlane::with_readers(Platform::MacOs, Arc::new(MailSource(ending)), true);
        let waiting = Arc::clone(&guard);
        let dispatch = tokio::spawn(async move {
            let args = json!({});
            let read = StoreCall::prepare(Token::Mail, "mailboxes.list", &args, None).unwrap();
            let gate = Arc::new(TerminalArbiter::new(request(json!({}))));
            reader
                .read_guarded(gate, read, &waiting, || {
                    assert_eq!(waiting.mail_call().unwrap().in_flight_for_test(), 2);
                })
                .await
        });
        if let Some(release) = cancel {
            tokio::time::timeout(HANG_GUARD, release.0.started.notified())
                .await
                .unwrap();
            assert_eq!(call.in_flight_for_test(), 2);
            dispatch.abort();
            assert!(tokio::time::timeout(HANG_GUARD, dispatch)
                .await
                .unwrap()
                .unwrap_err()
                .is_cancelled());
            assert_eq!(
                call.in_flight_for_test(),
                2,
                "the worker still owns the question"
            );
            drop(release);
            tokio::time::timeout(HANG_GUARD, async {
                while call.in_flight_for_test() != 1 {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();
        } else {
            assert_eq!(
                tokio::time::timeout(HANG_GUARD, dispatch)
                    .await
                    .unwrap()
                    .unwrap(),
                Err(expected.unwrap().wire())
            );
        }
        assert_eq!(call.in_flight_for_test(), 1);
    }
}

#[tokio::test]
async fn contact_choice_names_and_private_ids_do_not_enter_the_log() {
    const MARKER: &str = "marked-private-contact-name";
    let (planes, source) = setup(
        Data {
            choices: vec![ScopeChoice {
                id: MARKER.into(),
                label: MARKER.into(),
                account: Some(MARKER.into()),
                kind: Some(GroupKind::Group),
                detail: None,
            }],
            ..Default::default()
        },
        Platform::MacOs,
    );
    let choices = planes
        .management
        .abilities
        .abilities
        .offer_choices(
            &planes.activity,
            &facts("prefrontal"),
            Arc::new(TerminalArbiter::new(request(json!({})))),
            Token::Contacts,
            PickRequest::Grant,
            Vec::new(),
        )
        .await
        .unwrap();
    let contains = |line: &str| line.contains(MARKER);
    assert!(contains(&json!({"contact": choices[0].label}).to_string()));
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    let log = planes.activity_lines_for_test();
    assert!(!contains(&log));
    let row: Value = serde_json::from_str(log.trim()).unwrap();
    assert_eq!(row["with"]["items"], 1);
}

#[tokio::test]
async fn a_route_closed_during_a_read_delivers_nothing() {
    let block = Arc::new(Block::default());
    let release = Release(block.clone());
    let (planes, _) = setup(
        Data {
            block: Some(block.clone()),
            items: vec![item(Token::Calendar, "one", "bound")],
            ..Default::default()
        },
        Platform::MacOs,
    );
    let request_body = list(Token::Calendar, 100);
    let gate = Arc::new(TerminalArbiter::new(request(request_body.clone())));
    let route = flow();
    let run = dispatch(
        &planes.management.abilities.abilities,
        &planes.browser,
        &route,
        CALL,
        request_body.as_object().unwrap(),
        gate.clone(),
    );
    tokio::pin!(run);
    tokio::select! { biased; _=&mut run=>panic!("read did not park"), _=block.started.notified()=>{} }
    assert!(gate.stop(TerminalCause::RouteClosed));
    drop(release);
    assert!(matches!(run.await, Ok(None)));
}

#[tokio::test]
async fn stop_before_read_starts_no_source() {
    let (mut planes, source) = setup(Data::default(), Platform::MacOs);
    let request_body = list(Token::Calendar, 100);
    let gate = Arc::new(TerminalArbiter::new(request(request_body.clone())));
    let stop = gate.clone();
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .abilities
        .before_read = Some(Arc::new(move || {
        assert!(stop.stop(TerminalCause::Cancelled));
    }));
    let result = dispatch(
        &planes.management.abilities.abilities,
        &planes.browser,
        &flow(),
        CALL,
        request_body.as_object().unwrap(),
        gate,
    )
    .await;
    assert!(matches!(result, Ok(None)));
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_call_stopped_in_the_queue_never_calls_source() {
    let (planes, source) = setup(Data::default(), Platform::MacOs);
    let unit = planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap();
    let holder = unit
        .arrive(Arc::new(TerminalArbiter::new(request(
            json!({"method":CALL}),
        ))))
        .unwrap()
        .wait()
        .await
        .unwrap();
    let request_body = list(Token::Calendar, 100);
    let route = flow();
    let gate = Arc::new(TerminalArbiter::new(request(request_body.clone())));
    let run = dispatch(
        &planes.management.abilities.abilities,
        &planes.browser,
        &route,
        CALL,
        request_body.as_object().unwrap(),
        gate.clone(),
    );
    tokio::pin!(run);
    tokio::select! {biased; _=&mut run=>panic!("call did not queue"), _=tokio::task::yield_now()=>{} }
    assert!(unit.has_users_for_test(2));
    assert!(gate.stop(TerminalCause::Cancelled));
    tokio::time::advance(std::time::Duration::from_millis(250)).await;
    assert!(matches!(run.await, Ok(None)));
    assert!(unit.has_users_for_test(1));
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    drop(holder);
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_read_replies_before_its_quarantined_worker_finishes() {
    let block = Arc::new(Block::default());
    let release = Release(block.clone());
    let (planes, source) = setup(
        Data {
            block: Some(block.clone()),
            ..Default::default()
        },
        Platform::Linux,
    );
    let route = flow();
    let run = exchange(&planes, &route, list(Token::Calendar, 100));
    tokio::pin!(run);
    tokio::select! {biased; _=&mut run=>panic!("read did not park"), _=block.started.notified()=>{} }
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    assert_refusal(&run.await, "ability_source_timeout");
    let unit = planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap();
    assert!(unit.quarantined());
    assert_refusal(
        &reserved(&planes, list(Token::Calendar, 100)).await,
        "ability_source_timeout",
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    drop(release);
    while unit.quarantined() {
        tokio::task::yield_now().await;
    }
    wait_for_status_to_release(unit).await;
}

#[tokio::test]
async fn source_refusals_keep_their_reply_codes() {
    for refusal in [
        Refusal::Unavailable("permission_missing"),
        Refusal::ScopeStale,
        Refusal::ItemNotFound,
        Refusal::Unavailable("ability_recurrence_unsupported"),
        Refusal::SourceTimeout,
        Refusal::SourceFailed,
    ] {
        struct Failed(Refusal);
        impl StatusSource for Failed {
            fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
                Ok(tokens
                    .iter()
                    .map(|&t| {
                        (
                            t,
                            Availability {
                                unavailable_reason: None,
                            },
                        )
                    })
                    .collect())
            }
            fn read(
                &self,
                _: Token,
                _: &str,
                _: &ValidatedArgs,
                _: &BoundScope,
            ) -> Result<SourceRead, Refusal> {
                Err(self.0)
            }
        }
        let planes = fixture(Arc::new(Failed(refusal)), Platform::MacOs);
        assert_refusal(
            &reserved(&planes, list(Token::Calendar, 100)).await,
            refusal.wire().0,
        );
    }
}

#[tokio::test(start_paused = true)]
async fn unsupported_os_refuses_before_the_busy_unit_and_status_omits_its_tokens() {
    let source = Arc::new(FakeStatus::default());
    let mut planes = fixture(source.clone(), Platform::MacOs);
    let management = Arc::get_mut(&mut planes.management).unwrap();
    management.abilities.abilities = AbilityPlane::new(Platform::MacOs, source.clone(), false);
    let unit = planes
        .management
        .abilities
        .abilities
        .units
        .for_token(Token::Calendar)
        .unwrap();
    let holder = unit
        .arrive(Arc::new(TerminalArbiter::new(request(
            json!({"method":CALL}),
        ))))
        .unwrap()
        .wait()
        .await
        .unwrap();
    let started = tokio::time::Instant::now();
    for token in [Token::Calendar, Token::Reminders] {
        for request in [
            list(token, 100),
            json!({"method":SCOPE_CHOICES,"params":{"token":token.as_str(),"key":token.info().scope_key}}),
            json!({"method":SETUP,"params":{"token":token.as_str()}}),
        ] {
            assert_refusal(&reserved(&planes, request).await, "os_unsupported");
            assert!(unit.has_users_for_test(1));
        }
    }
    assert_eq!(started.elapsed(), std::time::Duration::ZERO);
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    drop(holder);
    let reply = exchange(&planes, &facts("prefrontal"), json!({"method":DESCRIBE})).await;
    let tokens = body(&reply)["tokens"].as_array().unwrap().clone();
    for token in [Token::Calendar, Token::Reminders] {
        let row = tokens
            .iter()
            .find(|row| row["token"] == token.as_str())
            .unwrap();
        assert_eq!(row["available"], false);
        assert_eq!(row["unavailable_reason"], "os_unsupported");
    }
    {
        let seen = source.seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert!(seen.contains(&vec![Token::Contacts]));
        assert!(seen.contains(&vec![Token::Messages, Token::Mail]));
    }
}
