use super::*;
use crate::ability::{
    for_tests::reader::{call, item, list, Data},
    serving::SourceRead,
};
use cerebellum_ability::{filter::TaggedItem, items::Reminder, page::ScopeChoice, Item};

#[path = "helper_tests.rs"]
pub(super) mod helper_tests;
#[path = "source_admission_tests.rs"]
mod source_admission_tests;

fn setup(data: Data, platform: Platform) -> (Planes, Arc<Data>) {
    let source = Arc::new(data);
    (fixture(source.clone(), platform), source)
}

pub(crate) async fn reserved(planes: &Planes, request_body: Value) -> Frame {
    let method = request_body["method"].as_str().unwrap();
    let route = if method == CALL {
        flow()
    } else {
        facts("prefrontal")
    };
    exchange(planes, &route, request_body).await
}

#[tokio::test]
async fn internal_reader_lists_items_and_choices_on_the_same_source() {
    let (planes, source) = setup(
        Data {
            items: vec![item(Token::Calendar, "one", "bound")],
            ..Default::default()
        },
        Platform::MacOs,
    );
    assert_eq!(
        body(&exchange(&planes, &flow(), list(Token::Calendar, 100)).await)["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let choices = planes
        .management
        .abilities
        .abilities
        .offer_choices(
            &planes.activity,
            &facts("prefrontal"),
            Arc::new(TerminalArbiter::new(request(json!({})))),
            Token::Calendar,
            PickRequest::Grant,
            Vec::new(),
        )
        .await
        .unwrap();
    assert!(choices.is_empty());
    assert_eq!(source.calls.load(Ordering::SeqCst), 4);
    let lines = planes.activity_lines_for_test();
    let [line] = lines.lines().collect::<Vec<_>>()[..] else {
        panic!("{lines}");
    };
    let note: Value = serde_json::from_str(line).unwrap();
    assert_eq!(note["what"], "ability.scope_choices");
    assert_eq!(note["with"]["items"], 0);
}

#[tokio::test]
async fn largest_ability_reply_fits_one_management_frame_using_the_real_serializer() {
    use cerebellum_ability::{
        ids::MAX_ID_BYTES,
        page::{ChoicePage, ItemPage, MAX_PAGE_BYTES},
    };
    // Serde is not const: measure the real management serializer in this test.
    // A NUL requires six JSON bytes, the maximum per UTF-8 input byte. i64::MIN
    // has the longest timestamp spelling. The digest has fixed ASCII length,
    // and the resulting base64url cursor requires no JSON escaping.
    let scope = validate_scope(Token::Reminders, &json!({"list":["bound"]})).unwrap();
    let args = validate_args(Token::Reminders, "reminders.list", &json!({})).unwrap();
    let context =
        CursorContext::for_call(Token::Reminders, "reminders.list", &args, &scope).unwrap();
    let cursor = context
        .mint(&Item::Reminder(Reminder {
            id: "\0".repeat(MAX_ID_BYTES),
            due_ms: Some(i64::MIN),
            ..Default::default()
        }))
        .unwrap();
    assert_eq!(serde_json::to_vec(&cursor).unwrap().len(), cursor.len() + 2);
    let envelopes = [
        serde_json::to_value(ItemPage {
            items: vec![],
            next_cursor: Some(cursor.clone()),
        })
        .unwrap(),
        serde_json::to_value(ChoicePage {
            choices: vec![],
            next_cursor: Some(cursor),
        })
        .unwrap(),
    ];
    for envelope in envelopes {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        crate::send_tool_response(&tx, 1, 19, 1, 7, envelope.clone())
            .await
            .unwrap();
        let frame = rx.recv().await.unwrap();
        assert_eq!(frame.body.as_ref(), serde_json::to_vec(&envelope).unwrap());
        let empty_array_bytes = serde_json::to_vec(&Vec::<Value>::new()).unwrap().len();
        let envelope_bytes = frame.body.len() - empty_array_bytes;
        assert!(MAX_PAGE_BYTES + envelope_bytes <= subc_protocol::MAX_FRAME_BODY_LEN as usize);
    }
}

#[tokio::test(start_paused = true)]
async fn queued_read_taken_just_before_limit_reports_source_timeout() {
    let block = Arc::new(Block::default());
    let release = Release(block.clone());
    let (planes, _) = setup(
        Data {
            block: Some(block.clone()),
            ..Default::default()
        },
        Platform::MacOs,
    );
    let planes = Arc::new(planes);
    let unit = unit_in(&planes, Token::Calendar).unwrap();
    let holder = unit
        .arrive(Arc::new(TerminalArbiter::new(request(
            json!({"method":CALL}),
        ))))
        .unwrap()
        .wait()
        .await
        .unwrap();
    let started = tokio::time::Instant::now();
    let read = {
        let planes = planes.clone();
        tokio::spawn(async move { reserved(&planes, list(Token::Calendar, 100)).await })
    };
    while !unit.has_users_for_test(2) {
        tokio::task::yield_now().await;
    }
    tokio::time::advance(std::time::Duration::from_millis(9_999)).await;
    drop(holder);
    block.started.notified().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    let reply = read.await.unwrap();
    assert_refusal(&reply, "ability_source_timeout");
    assert_eq!(started.elapsed(), std::time::Duration::from_millis(19_999));
    drop(release);
    while unit.quarantined() {
        tokio::task::yield_now().await;
    }
    wait_for_status_to_release(unit).await;
}

#[tokio::test]
async fn fresh_calendar_choices_never_outlive_the_call_that_requested_them() {
    use crate::ability_grants::turn_on::FreshChoices;
    use crate::terminal_arbiter::TerminalCause;
    use crate::test_support::HANG_GUARD;

    #[derive(Clone, Copy, PartialEq)]
    enum Stop {
        Before,
        During,
        AfterRead,
        Never,
    }

    struct Calendar {
        stop: Stop,
        gate: Arc<TerminalArbiter>,
        reads: AtomicUsize,
        block: Arc<Block>,
    }

    impl StatusSource for Calendar {
        fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
            FakeStatus::default().status(tokens)
        }

        fn choices(&self, token: Token) -> Result<Vec<ScopeChoice>, Refusal> {
            assert_eq!(token, Token::Calendar);
            self.reads.fetch_add(1, Ordering::SeqCst);
            if self.stop == Stop::During {
                self.block.started.notify_one();
                let done = self.block.done.lock().unwrap();
                let (done, _) = self
                    .block
                    .wake
                    .wait_timeout_while(done, HANG_GUARD, |done| !*done)
                    .unwrap();
                assert!(*done, "the call never released the calendar read");
            }
            Ok(vec![ScopeChoice {
                id: "one".into(),
                label: "Home".into(),
                kind: None,
                account: None,
                detail: None,
            }])
        }

        fn request(&self, request: ReadRequest) -> ReadResult {
            let result = reader::source_request(self, request);
            if self.stop == Stop::AfterRead {
                // Cancel the enclosing request after the source has returned its choices.
                assert!(
                    matches!(&result, Ok(Some(ReadReply::OfferChoices(rows))) if rows.len() == 1)
                );
                assert!(self.gate.stop(TerminalCause::Cancelled));
            }
            result
        }
    }

    for stop in [Stop::Never, Stop::Before, Stop::During, Stop::AfterRead] {
        let gate = Arc::new(TerminalArbiter::new(request(
            json!({"method": SCOPE_CHOICES}),
        )));
        let source = Arc::new(Calendar {
            stop,
            gate: gate.clone(),
            reads: AtomicUsize::new(0),
            block: Arc::default(),
        });
        let planes = fixture(source.clone(), Platform::MacOs);
        let route = facts("prefrontal");
        let choices = planes.ability_pick_source().for_call(&route, gate.clone());
        if stop == Stop::Before {
            assert!(gate.stop(TerminalCause::Cancelled));
        }
        let release = Release(source.block.clone());
        let interrupt = async {
            if stop == Stop::During {
                source.block.started.notified().await;
                assert!(gate.stop(TerminalCause::Cancelled));
            }
            drop(release);
        };
        let (reply, ()) = tokio::time::timeout(HANG_GUARD, async {
            tokio::join!(choices.list(Token::Calendar), interrupt)
        })
        .await
        .expect("calendar refresh did not settle");
        assert_eq!(
            source.reads.load(Ordering::SeqCst),
            usize::from(stop != Stop::Before)
        );
        if stop == Stop::Never {
            let rows = reply.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, "one");
        } else {
            assert!(matches!(reply, Err(PickError::Stopped)));
        }
    }
}

#[tokio::test]
async fn stopped_status_preflight_never_starts_read_or_choices() {
    use crate::terminal_arbiter::TerminalCause;

    struct StopDuringStatus {
        gate: Arc<TerminalArbiter>,
        status_calls: AtomicUsize,
        data_calls: AtomicUsize,
    }
    impl StatusSource for StopDuringStatus {
        fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
            self.status_calls.fetch_add(1, Ordering::SeqCst);
            assert!(self.gate.stop(TerminalCause::Cancelled));
            Ok(tokens.iter().map(|&token| (token, available())).collect())
        }

        fn choices(&self, _: Token) -> Result<Vec<ScopeChoice>, Refusal> {
            self.data_calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![])
        }

        fn read(
            &self,
            _: Token,
            _: &str,
            _: &ValidatedArgs,
            _: &BoundScope,
        ) -> Result<SourceRead, Refusal> {
            self.data_calls.fetch_add(1, Ordering::SeqCst);
            Err(Refusal::SourceFailed)
        }
    }

    for request_body in [
        list(Token::Calendar, 100),
        json!({"method":SCOPE_CHOICES,"params":{"token":Token::Calendar.as_str(),"key":"calendar"}}),
    ] {
        let frame = request(request_body.clone());
        let gate = Arc::new(TerminalArbiter::new(frame));
        let source = Arc::new(StopDuringStatus {
            gate: gate.clone(),
            status_calls: AtomicUsize::new(0),
            data_calls: AtomicUsize::new(0),
        });
        let planes = fixture(source.clone(), Platform::MacOs);
        let method = request_body["method"].as_str().unwrap();
        let route = if method == CALL {
            flow()
        } else {
            facts("prefrontal")
        };
        let result = dispatch(
            &planes.management.abilities.abilities,
            &planes.browser,
            &route,
            method,
            request_body.as_object().unwrap(),
            gate,
        )
        .await;
        assert!(
            matches!(result, Ok(None)),
            "stopped closure returned a reply"
        );
        assert_eq!(source.status_calls.load(Ordering::SeqCst), 1);
        assert_eq!(source.data_calls.load(Ordering::SeqCst), 0);
    }
}
