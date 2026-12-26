use super::*;
use crate::terminal_arbiter::TerminalCause;

async fn entries(planes: &Planes) -> Vec<Value> {
    planes
        .browser
        .journal_export_for_test()
        .await
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

async fn active(planes: &Planes) -> usize {
    planes
        .browser
        .with_ability_journal(|store| {
            Ok(store.map_or(0, |s| s.status().active_reservation_count as usize))
        })
        .await
        .unwrap()
}

async fn fault(planes: &Planes, point: &str, count: usize) {
    planes
        .browser
        .with_ability_journal(|store| {
            store.unwrap().faults.arm(point, count);
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn entries_pin_the_reader_policy_shape_identity_and_counts() {
    let (planes, _) = setup(
        Data {
            items: vec![item(Token::Calendar, "item-secret", "bound")],
            choices: vec![ScopeChoice {
                id: "choice-secret".into(),
                label: "label-secret".into(),
                account: None,
                kind: None,
                detail: None,
            }],
            ..Default::default()
        },
        Platform::MacOs,
    );
    let route = flow();
    assert!(route.identity.agent_project_id.is_empty());
    let reply = exchange(&planes, &route, list(Token::Calendar, 100)).await;
    assert_eq!(body(&reply)["items"].as_array().unwrap().len(), 1);
    let row = &entries(&planes).await[0];
    assert_eq!(row["phase"], "dispatched");
    assert!(row["capability"].is_null());
    assert!(row["outcome"].is_null());
    let identity = crate::journal::JournalIdentity {
        principal: crate::principal_label(&route.principal),
        ..crate::browser::journal_identity(&route.identity)
    };
    assert_eq!(row["identity"], serde_json::to_value(identity).unwrap());
    assert_eq!(
        row["detail"],
        json!({
            "event":"ability.store_read", "token":Token::Calendar.as_str(), "operation":"events.list",
            "bound_count":1, "outcome":"ok", "item_count":1
        })
    );
    let choices = planes
        .management
        .abilities
        .offer_choices(
            &planes.browser,
            &facts("prefrontal"),
            Arc::new(TerminalArbiter::new(request(json!({})))),
            Token::Calendar,
            PickRequest::Grant,
            Vec::new(),
        )
        .await
        .unwrap();
    assert_eq!(choices.len(), 1);
    let rows = entries(&planes).await;
    assert_eq!(
        rows[1]["detail"],
        json!({
            "event":"ability.scope_choices", "token":Token::Calendar.as_str(), "op":null, "key":"calendar",
            "flow_id":null,"run_id":null,"install_id":null,"install_version":null,
            "bound_count":null,"bound_ids":null,"outcome":"ok","item_count":1
        })
    );
    let before = planes.browser.journal_export_for_test().await;
    exchange(&planes, &route, json!({"method":DESCRIBE})).await;
    assert_eq!(planes.browser.journal_export_for_test().await, before);
    assert_eq!(active(&planes).await, 0);
}

#[tokio::test]
async fn planted_content_and_private_container_ids_never_reach_entries() {
    const MARKER: &str = "PLANTED-PRIVATE-MARKER";
    for platform in [Platform::MacOs, Platform::Windows, Platform::Linux] {
        for &token in platform.tokens() {
            let id = MARKER;
            let mut value = item(token, MARKER, id);
            match &mut value {
                Item::Event(v) => {
                    v.title = Some(MARKER.into());
                    v.notes = Some(MARKER.into());
                }
                Item::Reminder(v) => {
                    v.title = Some(MARKER.into());
                    v.notes = Some(MARKER.into());
                }
                Item::Contact(v) => {
                    v.given_name = Some(MARKER.into());
                    v.emails = vec![LabeledValue {
                        label: Some(MARKER.into()),
                        value: MARKER.into(),
                    }];
                }
                Item::Message(v) => {
                    v.text = Some(MARKER.into());
                    v.text_state = TextState::Ok;
                }
                Item::MailSummary(v) => v.subject = Some(MARKER.into()),
                _ => unreachable!(),
            }
            let (planes, _) = setup(
                Data {
                    items: vec![value],
                    containers: [id.to_owned()].into(),
                    choices: vec![ScopeChoice {
                        id: MARKER.into(),
                        label: MARKER.into(),
                        account: None,
                        kind: (token == Token::Contacts).then_some(GroupKind::Group),
                        detail: None,
                    }],
                    ..Default::default()
                },
                platform,
            );
            let mut request = list(token, 100);
            request["params"]["scope"][token.info().scope_key] = json!([id]);
            if matches!(token, Token::Messages | Token::Mail) {
                request["params"]["args"][token.info().scope_key] = json!(id);
            }
            let reply = reserved(&planes, request).await;
            assert!(
                body(&reply)["items"]
                    .as_array()
                    .is_some_and(|v| v.len() == 1),
                "{}",
                body(&reply)
            );
            let choices=reserved(&planes,json!({"method":SCOPE_CHOICES,"params":{"token":token.as_str(),"key":token.info().scope_key}})).await;
            assert!(
                body(&choices).to_string().contains(MARKER),
                "{platform:?} {token:?}: {}",
                body(&choices)
            );
            let export = planes.browser.journal_export_for_test().await;
            assert!(!export.contains(MARKER), "{platform:?} {token:?}: {export}");
            let rows = entries(&planes).await;
            assert_eq!(rows[0]["detail"]["bound_count"], 1);
            assert!(rows[0]["detail"].get("bound_ids").is_none());
        }
    }
}

#[tokio::test]
async fn failed_reservation_never_calls_source_or_leaves_an_entry() {
    let (planes, source) = setup(Data::default(), Platform::MacOs);
    fault(&planes, "advance_allocator", 1).await;
    assert_refusal(
        &reserved(&planes, list(Token::Calendar, 100)).await,
        "journal_unavailable",
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    assert!(entries(&planes).await.is_empty());
    assert_eq!(active(&planes).await, 0);
}

#[tokio::test]
async fn failed_commit_settles_only_its_record_before_the_next_journaled_request() {
    let point = "commit_rejection";
    let (planes, source) = setup(Data::default(), Platform::MacOs);
    let unrelated = planes
        .browser
        .with_ability_journal(|store| {
            store
                .unwrap()
                .reserve_policy_event(&crate::browser::journal_identity(&flow().identity))
        })
        .await
        .unwrap();
    let before = active(&planes).await;
    fault(&planes, point, 1).await;
    assert_refusal(
        &reserved(&planes, list(Token::Calendar, 100)).await,
        "journal_unavailable",
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    assert!(entries(&planes).await.is_empty());
    assert_eq!(active(&planes).await, before + 1);
    fault(&planes, point, 0).await;
    let export = planes.browser.journal_export_for_test().await;
    exchange(&planes, &flow(), json!({"method":DESCRIBE})).await;
    assert_eq!(active(&planes).await, before + 1);
    assert_eq!(planes.browser.journal_export_for_test().await, export);
    fault(&planes, "recover_policy_event", 1).await;
    let calls = source.calls.load(Ordering::SeqCst);
    assert_refusal(
        &reserved(&planes, list(Token::Calendar, 100)).await,
        "journal_unavailable",
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), calls);
    assert_eq!(active(&planes).await, before + 1);
    let reply = reserved(&planes, list(Token::Calendar, 100)).await;
    assert_eq!(body(&reply)["items"], json!([]));
    assert_eq!(active(&planes).await, before);
    // Only the second read: nothing was stored for the first, whose reply was
    // refused.
    assert_eq!(entries(&planes).await.len(), 1);
    planes
        .browser
        .with_ability_journal(|store| {
            assert!(store.unwrap().recover_policy_event(unrelated.sequence()));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(active(&planes).await, 0);
}

#[tokio::test]
async fn a_route_closed_during_a_read_commits_its_actual_outcome_and_count() {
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
        &planes.management.abilities,
        &planes.browser,
        &route,
        CALL,
        request_body.as_object().unwrap(),
        gate.clone(),
    );
    tokio::pin!(run);
    tokio::select! { biased; _=&mut run=>panic!("read did not park"), _=block.started.notified()=>{} }
    assert_eq!(active(&planes).await, 1);
    assert!(gate.stop(TerminalCause::RouteClosed));
    drop(release);
    assert!(matches!(run.await, Ok(None)));
    let rows = entries(&planes).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["detail"]["outcome"], "ok");
    assert_eq!(rows[0]["detail"]["item_count"], 1);
    assert_eq!(active(&planes).await, 0);
}

#[tokio::test]
async fn stop_after_reservation_starts_no_source_and_commits_stopped() {
    let (mut planes, source) = setup(Data::default(), Platform::MacOs);
    let request_body = list(Token::Calendar, 100);
    let gate = Arc::new(TerminalArbiter::new(request(request_body.clone())));
    let stop = gate.clone();
    Arc::get_mut(&mut planes.management)
        .unwrap()
        .abilities
        .after_reserve = Some(Arc::new(move |count| {
        assert_eq!(count, 1);
        assert!(stop.stop(TerminalCause::Cancelled));
    }));
    let result = dispatch(
        &planes.management.abilities,
        &planes.browser,
        &flow(),
        CALL,
        request_body.as_object().unwrap(),
        gate,
    )
    .await;
    assert!(matches!(result, Ok(None)));
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    let rows = entries(&planes).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["detail"]["outcome"], "stopped");
    assert!(rows[0]["detail"]["item_count"].is_null());
    assert_eq!(active(&planes).await, 0);
}

#[tokio::test]
async fn no_journal_mode_serves_without_writing() {
    let (mut planes, source) = setup(Data::default(), Platform::MacOs);
    planes.browser = Arc::new(crate::browser::BrowserPlane::default());
    assert_eq!(
        body(&reserved(&planes, list(Token::Calendar, 100)).await)["items"],
        json!([])
    );
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    assert!(entries(&planes).await.is_empty());
    assert_eq!(
        planes.browser.retained_journal_store_count_for_test().await,
        0
    );
}

#[tokio::test(start_paused = true)]
async fn a_call_stopped_in_the_queue_never_reserves_or_calls_source() {
    let (planes, source) = setup(Data::default(), Platform::MacOs);
    let unit = planes
        .management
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
        &planes.management.abilities,
        &planes.browser,
        &route,
        CALL,
        request_body.as_object().unwrap(),
        gate.clone(),
    );
    tokio::pin!(run);
    tokio::select! {biased; _=&mut run=>panic!("call did not queue"), _=tokio::task::yield_now()=>{} }
    assert!(unit.has_users_for_test(2));
    assert_eq!(active(&planes).await, 0);
    assert!(gate.stop(TerminalCause::Cancelled));
    tokio::time::advance(std::time::Duration::from_millis(250)).await;
    assert!(matches!(run.await, Ok(None)));
    assert!(unit.has_users_for_test(1));
    assert_eq!(source.calls.load(Ordering::SeqCst), 0);
    assert_eq!(active(&planes).await, 0);
    assert!(entries(&planes).await.is_empty());
    drop(holder);
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_read_commits_before_its_quarantined_worker_finishes() {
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
    assert_eq!(active(&planes).await, 1);
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    assert_refusal(&run.await, "ability_source_timeout");
    let rows = entries(&planes).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["detail"]["outcome"], "ability_source_timeout");
    assert!(rows[0]["detail"]["item_count"].is_null());
    assert_eq!(active(&planes).await, 0);
    let unit = planes
        .management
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
    assert_eq!(entries(&planes).await.len(), 1);
    drop(release);
    while unit.quarantined() {
        tokio::task::yield_now().await;
    }
    wait_for_status_to_release(unit).await;
    assert_eq!(entries(&planes).await.len(), 1);
}

#[tokio::test]
async fn source_refusals_record_only_the_code_and_no_item_count() {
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
        let rows = entries(&planes).await;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["detail"]["outcome"], refusal.wire().0);
        assert!(rows[0]["detail"]["item_count"].is_null());
        assert_eq!(active(&planes).await, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn unsupported_os_refuses_before_the_busy_unit_and_status_omits_its_tokens() {
    let source = Arc::new(FakeStatus::default());
    let mut planes = fixture(source.clone(), Platform::MacOs);
    let management = Arc::get_mut(&mut planes.management).unwrap();
    management.abilities = AbilityPlane::new(Platform::MacOs, source.clone(), false);
    let unit = planes
        .management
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
    assert!(entries(&planes).await.is_empty());
    assert_eq!(active(&planes).await, 0);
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
    assert!(entries(&planes).await.is_empty());
}

/// Counted at the storage both share: a read keeps its reservation from before
/// the source is opened, an event of "Your Chrome" is over when it's written.
#[tokio::test]
async fn an_ability_read_is_two_saves_and_an_event_of_the_persons_chrome_one() {
    let (planes, source) = setup(Data::default(), Platform::MacOs);
    let saves = planes
        .browser
        .observe_journal_saves_for_test(Default::default())
        .await;
    saves.count.store(0, Ordering::SeqCst);
    let reply = reserved(&planes, list(Token::Calendar, 100)).await;
    assert_eq!(body(&reply)["items"], json!([]));
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    assert_eq!(saves.count.swap(0, Ordering::SeqCst), 2, "an ability read");

    planes
        .browser
        .journal_user_browser(
            &flow().identity,
            "read_page",
            Some("https://example.com"),
            "read_committed",
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(saves.count.load(Ordering::SeqCst), 1, "an event");
    let rows = entries(&planes).await;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1]["sequence"], 2);
    assert_eq!(rows[1]["detail"]["outcome"], "read_committed");
}

/// On a runtime with one worker, an unrelated timer goes on while a slow disk
/// saves the steps of an ability read and an event of "Your Chrome".
#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_slow_journal_does_not_hold_up_the_runtime_during_a_read_or_an_event() {
    let (planes, _) = setup(Data::default(), Platform::MacOs);
    let planes = Arc::new(planes);
    planes
        .browser
        .observe_journal_saves_for_test(std::time::Duration::from_millis(300))
        .await;
    let beats = Arc::new(AtomicUsize::new(0));
    let heartbeat = tokio::spawn({
        let beats = beats.clone();
        async move {
            loop {
                beats.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }
    });
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Spawned, so that each runs on the worker like a request does.
    let before = beats.load(Ordering::SeqCst);
    let reader = planes.clone();
    tokio::spawn(async move { reserved(&reader, list(Token::Calendar, 100)).await })
        .await
        .unwrap();
    let read = beats.load(Ordering::SeqCst) - before;

    let before = beats.load(Ordering::SeqCst);
    let writer = planes.clone();
    tokio::spawn(async move {
        writer
            .browser
            .journal_user_browser(&flow().identity, "tabs", None, "read_committed", None, None)
            .await
    })
    .await
    .unwrap()
    .unwrap();
    let event = beats.load(Ordering::SeqCst) - before;
    heartbeat.abort();

    assert!(read >= 10, "the timer ran {read} times during a read");
    assert!(event >= 10, "the timer ran {event} times during an event");
}
