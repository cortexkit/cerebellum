//! What an export does so that its document is in front inside Photoshop, and
//! how it leaves Photoshop behind.

use super::*;

const NEVER: Sent = SetDialogs(Dialogs::Never);
/// The export of document 5 while the person has document 4 in front.
const EXPORT: Sent = Export(5, PNG);
const BRING: [Sent; 7] = [
    Numbers,
    Current,
    Sent::Dialogs,
    NEVER,
    SetCurrent(5),
    Current,
    EXPORT,
];
const BRING_BACK: [Sent; 5] = [Current, Numbers, SetCurrent(4), Current, PUT_BACK];
const LEFT: &str = "Photoshop shows another document than before. Tell the person.";

/// The person has document 4 in front.
fn two_documents() -> Desk {
    desk(&[(4, "cover.psd"), (5, "poster.psd"), (6, "sketch.psd")])
}

fn export() -> Value {
    json!({"document": 5, "format": "png", "name": "poster"})
}

/// Do `act` at one request, the first being 0, and answer all others.
fn at(desk: &Desk, request: usize, act: impl Fn() -> Act + Send + Sync + 'static) {
    let count = std::sync::atomic::AtomicUsize::new(0);
    desk.app.on_request(
        move |_| match count.fetch_add(1, Ordering::SeqCst) == request {
            true => act(),
            false => Act::Answer,
        },
    );
}

/// A refusal with the added sentence.
fn left(code: &str) -> Value {
    let mut reply = refused("export", code);
    reply["message"] = json!(format!("{} {LEFT}", reply["message"].as_str().unwrap()));
    reply
}

fn is_as_before(desk: &Desk) -> bool {
    (desk.app.front(), desk.app.dialogs()) == (Some(4), Dialogs::Errors)
}

#[tokio::test]
async fn the_document_comes_to_the_front_and_the_persons_goes_back() {
    let desk = two_documents();
    let reply = desk.call("export", export()).await;
    assert_eq!(reply["result"], desk.saved("poster.png"));
    assert!(reply.get("message").is_none(), "{reply}");
    assert_eq!(desk.app.sent(), [&BRING[..], &BRING_BACK].concat());
    assert!(is_as_before(&desk));

    // The setting that the person has comes back, also if it is `never` anyway.
    for (own, changes) in [
        (Dialogs::Always, vec![NEVER, SetDialogs(Dialogs::Always)]),
        (Dialogs::Never, vec![]),
    ] {
        let desk = two_documents();
        *desk.app.dialogs.lock().unwrap() = own;
        desk.call("export", export()).await;
        let mut sent = desk.app.sent();
        sent.retain(|sent| matches!(sent, SetDialogs(_)));
        assert_eq!(sent, changes);
        assert_eq!(desk.app.dialogs(), own);
    }
}

#[tokio::test]
async fn an_error_at_any_step_leaves_photoshop_as_it_was() {
    for step in 0..BRING.len() {
        let desk = two_documents();
        at(&desk, step, || {
            Act::Fail(Why::Failed(Some(-50)), Ended::Replied)
        });
        let reply = desk.call("export", export()).await;
        assert_eq!(reply, photoshop_failed("export", Some(-50)), "{step}");
        assert_eq!(desk.app.sent()[..=step], BRING[..=step]);
        assert!(is_as_before(&desk), "{step}: {:?}", desk.app.sent());
        assert_eq!(desk.pictures(), [""; 0]);
        assert!(desk.private_folders().is_empty());
    }
}

#[tokio::test]
async fn whatever_ends_the_call_leaves_photoshop_as_it_was() {
    for (step, last) in BRING.iter().enumerate() {
        for cause in ["permission", "stop", "connection", "worker"] {
            let desk = two_documents();
            let (reached_step, at_step) = blocking::channel();
            let (release, held) = blocking::channel::<()>();
            let held = Mutex::new(held);
            at(&desk, step, move || {
                let _ = reached_step.send(());
                let _ = held.lock().unwrap().recv_timeout(HANG_GUARD);
                Act::Answer
            });
            let (writer, mut outgoing) = mpsc::channel(8);
            let frame = raw(CHANNEL, 7, request("export", &export()));
            crate::handle_frame_for_test(frame, &writer, &desk.f.planes)
                .await
                .unwrap();
            reached(at_step).await;
            if cause == "worker" {
                desk.lose_worker.notify_one();
                // Its end is the only answer to this call.
                receive(&mut outgoing).await;
            } else {
                desk.end(cause).await;
            }
            drop(release);
            desk.file_work_ended().await;
            assert_eq!(desk.app.sent()[..=step], BRING[..=step]);
            let case = format!("{cause} at {last:?}");
            assert!(is_as_before(&desk), "{case}: {:?}", desk.app.sent());
            assert_eq!(desk.pictures(), [""; 0], "{case}");
        }
    }
}

/// Only a picture of the right document is ever saved: the pretend app exports
/// none but the front one.
#[tokio::test]
async fn a_click_of_the_person_ends_the_export_or_comes_after_it() {
    let steps = [&BRING[..], &BRING_BACK].concat();
    for (step, request) in steps.iter().enumerate() {
        let desk = two_documents();
        let app = Arc::downgrade(&desk.app);
        // The click comes just before Photoshop gets this request, and brings
        // Photoshop to the front like every click in it.
        at(&desk, step, move || {
            let app = app.upgrade().unwrap();
            app.click_on(6);
            app.in_front.store(true, Ordering::SeqCst);
            Act::Answer
        });
        let reply = desk.call("export", export()).await;
        let case = format!("before {step}: {request:?}: {reply}");
        let refusal = match step {
            0..=3 => Some("photoshop_in_use"),
            5 | 6 => Some("document_not_in_front"),
            _ => None,
        };
        match refusal {
            Some(code) => {
                assert_eq!(reply, refused("export", code), "{case}");
                assert_eq!(desk.pictures(), [""; 0], "{case}");
            }
            None => {
                assert_eq!(reply["result"], desk.saved("poster.png"), "{case}");
                assert!(reply.get("message").is_none(), "{case}");
            }
        }
        let sent = desk.app.sent();
        let mut exports = sent.iter().filter(|sent| matches!(sent, Export(..)));
        assert!(exports.all(|sent| *sent == EXPORT), "{case}");
        // The person's choice stays. Only a click between our last look and the
        // change that follows it is overtaken by that change.
        let overtaken = [4, 8, 9].contains(&step);
        let front = if overtaken { 4 } else { 6 };
        assert_eq!(desk.app.front(), Some(front), "{case}");
        assert_eq!(desk.app.dialogs(), Dialogs::Errors, "{case}");
        assert!(desk.private_folders().is_empty(), "{case}");
    }
}

#[tokio::test]
async fn while_the_person_works_in_another_document_nothing_is_changed() {
    let desk = two_documents();
    desk.app.in_front.store(true, Ordering::SeqCst);
    let reply = desk.call("export", export()).await;
    assert_eq!(reply, refused("export", "photoshop_in_use"));
    assert_eq!(desk.app.sent(), [Numbers, Current]);

    // The document they are looking at can be exported.
    let shown = json!({"document": 4, "format": "png"});
    let reply = desk.call("export", shown).await;
    assert_eq!(reply["result"], desk.saved("cover.png"));

    // They turn to Photoshop during the last read before the change.
    for step in [2, 3] {
        let desk = two_documents();
        let app = Arc::downgrade(&desk.app);
        at(&desk, step, move || {
            app.upgrade()
                .unwrap()
                .in_front
                .store(true, Ordering::SeqCst);
            Act::Answer
        });
        let reply = desk.call("export", export()).await;
        assert_eq!(reply, refused("export", "photoshop_in_use"));
        assert_eq!(desk.app.sent(), [&BRING[..4], &[PUT_BACK]].concat());
        assert!(is_as_before(&desk));
    }
}

/// How Photoshop is left when it shows a window at one of the requests, and what
/// it does after the person has closed it.
#[tokio::test]
async fn after_a_request_without_an_answer_nothing_more_is_sent() {
    let steps = [&BRING[..], &BRING_BACK].concat();
    for (step, request) in steps.iter().enumerate() {
        let desk = two_documents();
        desk.give(Duration::from_millis(600));
        *desk.app.read_limit.lock().unwrap() = Duration::from_millis(200);
        at(&desk, step, || Act::Window);
        let began = Clock::now();
        // Putting back has its own time, which is longer. The person closes the
        // window only after that.
        let reply = desk.call("export", export()).await;
        let case = format!("{step}: {request:?} after {:?}: {reply}", began.elapsed());
        let sent = desk.app.sent();
        assert_eq!(sent, steps[..=step], "{case}");
        assert!(desk.app.window_is_open(), "{case}");
        let reads = matches!(request, Numbers | Current | Sent::Dialogs);
        let code = if reads { "photoshop_busy" } else { "expired" };
        match step {
            0..=3 => assert_eq!(reply, refused("export", code), "{case}"),
            4..=6 => assert_eq!(reply, left(code), "{case}"),
            // The picture exists, unless its own time is over by now.
            7..=10 => assert!(reply["message"].as_str().unwrap().ends_with(LEFT), "{case}"),
            _ => assert!(!reply.to_string().contains(LEFT), "{case}"),
        }

        assert!(desk.app.close_window());
        assert_eq!(desk.app.sent(), sent, "{case}");
        // The one late request that the person notices is the change to the
        // export's document. A late change back does what was wanted.
        let front = if (4..=8).contains(&step) { 5 } else { 4 };
        assert_eq!(desk.app.front(), Some(front), "{case}");
        let never = (3..=10).contains(&step);
        assert_eq!(desk.app.dialogs() == Dialogs::Never, never, "{case}");
        let pictures = desk.pictures();

        // The next export puts the setting back, and hides nothing else.
        desk.app.on_request(|_| Act::Answer);
        desk.give(PLENTY);
        desk.app.click_on(4);
        let reply = desk.call("export", export()).await;
        assert!(reply.get("result").is_some(), "{case}, then {reply}");
        assert!(is_as_before(&desk), "{case}");
        assert_eq!(desk.pictures().len(), pictures.len() + 1, "{case}");
    }
}

#[tokio::test]
async fn a_window_that_is_closed_in_time_only_delays_the_export() {
    for step in [3, 4, 6] {
        let desk = two_documents();
        let app = Arc::clone(&desk.app);
        let person = std::thread::spawn(move || {
            let end = Clock::now() + HANG_GUARD;
            while !app.close_window() {
                assert!(Clock::now() < end);
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        at(&desk, step, || Act::Window);
        let reply = desk.call("export", export()).await;
        assert_eq!(reply["result"], desk.saved("poster.png"));
        assert!(is_as_before(&desk));
        person.join().unwrap();
    }
}

#[tokio::test]
async fn photoshop_is_never_asked_for_a_document_that_is_not_in_its_list() {
    let desk = two_documents();
    let missing = json!({"document": 9, "format": "png"});
    let reply = desk.call("export", missing).await;
    assert_eq!(reply, refused("export", "document_not_open"));
    assert_eq!(desk.app.sent(), [Numbers]);

    // It is closed between the list and the change, or just before the export.
    for step in [2, 3, 4, 6] {
        let desk = two_documents();
        let app = Arc::downgrade(&desk.app);
        at(&desk, step, move || {
            app.upgrade().unwrap().close(5);
            Act::Answer
        });
        let reply = desk.call("export", export()).await;
        assert_eq!(reply, refused("export", "document_not_open"), "{step}");
        assert!(!desk.app.window_is_open(), "{step}");
        assert!(is_as_before(&desk), "{step}");
    }

    // The person's document is closed meanwhile. It is never asked for either.
    let desk = two_documents();
    let app = Arc::downgrade(&desk.app);
    at(&desk, 6, move || {
        app.upgrade().unwrap().close(4);
        Act::Answer
    });
    let reply = desk.call("export", export()).await;
    assert_eq!(reply["result"], desk.saved("poster.png"));
    assert!(reply.get("message").is_none(), "{reply}");
    assert!(!desk.app.sent().contains(&SetCurrent(4)));
    assert_eq!(desk.app.dialogs(), Dialogs::Errors);
}

/// The pretend app opens a window for an error like the real one, so the tests
/// above would hang if an export left the setting as it is.
#[tokio::test]
async fn without_never_an_error_opens_a_window_in_the_pretend_app() {
    let desk = two_documents();
    desk.give(Duration::from_millis(300));
    let app = Arc::downgrade(&desk.app);
    at(&desk, 4, move || {
        let app = app.upgrade().unwrap();
        *app.dialogs.lock().unwrap() = Dialogs::Errors;
        app.close(5);
        Act::Answer
    });
    assert_eq!(desk.call("export", export()).await, left("expired"));
    assert!(desk.app.window_is_open());
}

#[tokio::test]
async fn a_document_that_does_not_come_back_is_reported_with_every_outcome() {
    for exported in [true, false] {
        let desk = two_documents();
        desk.app.on_request(move |sent| match sent {
            SetCurrent(4) => Act::Fail(Why::NotAvailable(8800), Ended::Replied),
            EXPORT if !exported => Act::Fail(Why::WindowClosed, Ended::Replied),
            _ => Act::Answer,
        });
        let reply = desk.call("export", export()).await;
        if exported {
            assert_eq!(reply["result"], desk.saved("poster.png"));
            assert_eq!(reply["message"], LEFT);
        } else {
            assert_eq!(reply, left("photoshop_window_closed"));
        }
        // Photoshop still answers, so the setting goes back.
        assert_eq!(desk.app.dialogs(), Dialogs::Errors);
        let outcome = if exported {
            "ok"
        } else {
            "photoshop_window_closed"
        };
        assert_eq!(desk.outcomes(1).await, [outcome]);
    }

    // With Photoshop itself, its front document is gone too.
    let desk = two_documents();
    let app = Arc::downgrade(&desk.app);
    at(&desk, 6, move || {
        app.upgrade().unwrap().gone.store(true, Ordering::SeqCst);
        Act::Hang
    });
    desk.give(Duration::from_millis(300));
    let reply = desk.call("export", export()).await;
    assert_eq!(reply, refused("export", "photoshop_restarted"));
}

#[tokio::test]
async fn each_measured_error_number_has_its_meaning() {
    for (why, code, number) in [
        (Why::NotInFront, "document_not_in_front", None),
        (Why::WindowClosed, "photoshop_window_closed", None),
        (Why::NotAvailable(8800), "photoshop_failed", Some(8800)),
        (Why::NoFolder(-120), "export_invalid", Some(-120)),
        (Why::DocumentNotOpen, "document_not_open", None),
        (
            Why::AutomationRefused,
            "automation_permission_required",
            None,
        ),
    ] {
        let desk = two_documents();
        desk.app.on_request(move |sent| match sent {
            EXPORT => Act::Fail(why, Ended::Replied),
            _ => Act::Answer,
        });
        let mut expected = refused("export", code);
        if let Some(number) = number {
            expected["error"] = json!(number);
        }
        assert_eq!(desk.call("export", export()).await, expected);
        assert!(is_as_before(&desk), "{why:?}");
        assert!(desk.private_folders().is_empty(), "{why:?}");
    }
}
