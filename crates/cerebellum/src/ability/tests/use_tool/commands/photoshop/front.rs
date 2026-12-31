//! What an export does so that its document is in front inside Photoshop, and
//! how it leaves Photoshop behind.

use super::*;

const NEVER: Sent = SetDialogs(Dialogs::Never);
/// The export of document 5 while the person has document 4 in front.
const EXPORT: Sent = Export(5, PNG);
const BRING: [Sent; 11] = [
    Numbers,
    Current,
    Mode(5),
    BitsPerChannel(5),
    Sent::Dialogs,
    NEVER,
    SetCurrent(5),
    Mode(5),
    BitsPerChannel(5),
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
    with_left(refused("export", code))
}

fn with_left(mut reply: Value) -> Value {
    reply["message"] = json!(format!("{} {LEFT}", reply["message"].as_str().unwrap()));
    reply
}

fn is_as_before(desk: &Desk) -> bool {
    (desk.app.front(), desk.app.dialogs()) == (Some(4), Dialogs::Errors)
}

fn document_kind_refusal(detail: &str) -> Value {
    json!({
        "outcome": "photoshop_failed",
        "message": format!("Only RGB documents with 8 or 16 bits per channel can be exported for now. {detail}")
    })
}

const UNKNOWN: &str = "This one is of a kind this version doesn't know.";

#[tokio::test]
async fn unsupported_modes_are_named_and_refused_before_any_photoshop_change() {
    for (mode, detail) in [
        (b"e081", "This one is grayscale."),
        (b"e083", "This one is CMYK."),
        (b"e084", "This one is Lab."),
        (b"e085", "This one is bitmap."),
        (b"e086", "This one is indexed color."),
        (b"e087", "This one is multichannel."),
        (b"e088", "This one is duotone."),
    ] {
        let desk = two_documents();
        desk.app.set_kind(5, mode, b"Eigt");
        assert_eq!(
            desk.call("export", export()).await,
            document_kind_refusal(detail)
        );
        assert_eq!(
            desk.app.sent(),
            [Numbers, Current, Mode(5), BitsPerChannel(5)]
        );
        assert!(is_as_before(&desk));
        assert!(desk.private_folders().is_empty());
        assert!(desk.pictures().is_empty());
    }
}

#[tokio::test]
async fn an_unknown_or_unreadable_document_kind_is_not_assumed_to_be_rgb() {
    for (mode, bits) in [(b"e999", b"Eigt"), (b"e082", b"????")] {
        let desk = two_documents();
        desk.app.set_kind(5, mode, bits);
        assert_eq!(
            desk.call("export", export()).await,
            document_kind_refusal(UNKNOWN)
        );
        assert_eq!(
            desk.app.sent(),
            [Numbers, Current, Mode(5), BitsPerChannel(5)]
        );
    }
    for read in [Mode(5), BitsPerChannel(5)] {
        let desk = two_documents();
        desk.app.on_request(move |sent| {
            if sent == read {
                Act::Fail(Why::Failed(None), Ended::Replied)
            } else {
                Act::Answer
            }
        });
        assert_eq!(
            desk.call("export", export()).await,
            document_kind_refusal(UNKNOWN)
        );
        assert_eq!(desk.app.sent().last(), Some(&read));
        assert!(is_as_before(&desk));
        assert!(desk.pictures().is_empty());
    }
}

#[tokio::test]
async fn rgb_at_32_bits_is_refused_and_16_bits_is_exportable() {
    for (bits, detail) in [
        (b"One ", "This one has 1 bit per channel."),
        (b"Tty2", "This one has 32 bits per channel."),
    ] {
        let desk = two_documents();
        desk.app.set_kind(5, b"e082", bits);
        assert_eq!(
            desk.call("export", export()).await,
            document_kind_refusal(detail)
        );
        assert_eq!(
            desk.app.sent(),
            [Numbers, Current, Mode(5), BitsPerChannel(5)]
        );
    }
    let desk = two_documents();
    desk.app.set_kind(5, b"e082", b"STen");
    assert_eq!(
        desk.call("export", export()).await["result"],
        desk.saved("poster.png")
    );
}

#[tokio::test]
async fn converting_the_document_between_reads_refuses_and_restores_both_settings() {
    for (mode, bits, detail) in [
        (b"e083", b"Eigt", "This one is CMYK."),
        (b"e082", b"Tty2", "This one has 32 bits per channel."),
        (b"e082", b"STen", "This one has 16 bits per channel."),
    ] {
        let desk = two_documents();
        let app = Arc::downgrade(&desk.app);
        desk.app.on_request(move |sent| {
            if sent == SetCurrent(5) {
                app.upgrade().unwrap().set_kind(5, mode, bits);
            }
            Act::Answer
        });
        assert_eq!(
            desk.call("export", export()).await,
            document_kind_refusal(detail)
        );
        assert_eq!(desk.app.sent(), [&BRING[..9], &BRING_BACK].concat());
        assert_eq!(
            desk.app.front(),
            Some(4),
            "the previous front document must come back"
        );
        assert_eq!(
            desk.app.dialogs(),
            Dialogs::Errors,
            "the person's dialog setting must come back"
        );
        assert!(desk.private_folders().is_empty());
        assert!(desk.pictures().is_empty());
    }
}

fn disk_refusal(before_changes: bool) -> Value {
    let mut message = "There isn't enough free space to export a picture.".to_owned();
    if before_changes {
        message.push_str(" Nothing was changed in Photoshop.");
    }
    json!({"outcome": "export_invalid", "message": message})
}

#[tokio::test]
async fn insufficient_temporary_space_is_detected_before_any_photoshop_change() {
    let desk = two_documents();
    desk.free_space
        .store(1024 * 1024 * 1024 - 1, Ordering::SeqCst);
    assert_eq!(desk.call("export", export()).await, disk_refusal(true));
    assert_eq!(
        desk.app.sent(),
        [Numbers, Current, Mode(5), BitsPerChannel(5)]
    );
    assert!(desk.private_folders().is_empty());
    assert!(desk.pictures().is_empty());
}

#[tokio::test]
async fn losing_temporary_space_after_the_first_check_refuses_and_restores() {
    let desk = two_documents();
    let free = desk.free_space.clone();
    desk.app.on_request(move |sent| {
        if sent == SetCurrent(5) {
            free.store(0, Ordering::SeqCst);
        }
        Act::Answer
    });
    assert_eq!(desk.call("export", export()).await, disk_refusal(false));
    assert_eq!(desk.app.sent(), [&BRING[..10], &BRING_BACK].concat());
    assert!(is_as_before(&desk));
    assert!(desk.private_folders().is_empty());
    assert!(desk.pictures().is_empty());
}

#[tokio::test]
async fn a_disk_refusal_warns_if_the_previous_front_document_could_not_be_restored() {
    let desk = two_documents();
    let free = desk.free_space.clone();
    desk.app.on_request(move |sent| match sent {
        SetCurrent(5) => {
            free.store(0, Ordering::SeqCst);
            Act::Answer
        }
        SetCurrent(4) => Act::Fail(Why::Failed(None), Ended::Replied),
        _ => Act::Answer,
    });
    assert_eq!(
        desk.call("export", export()).await,
        with_left(disk_refusal(false))
    );
    assert_eq!(desk.app.dialogs(), Dialogs::Errors);
    assert_eq!(desk.app.front(), Some(5));
    assert!(desk.pictures().is_empty());
}

#[tokio::test]
async fn an_unusable_temporary_base_refuses_before_changing_photoshop() {
    let desk = two_documents();
    let temporary = desk.person.join("temporary");
    std::fs::remove_dir(&temporary).unwrap();
    std::fs::write(&temporary, b"not a directory").unwrap();

    assert_eq!(desk.call("export", export()).await, disk_refusal(true));
    assert_eq!(
        desk.app.sent(),
        [Numbers, Current, Mode(5), BitsPerChannel(5)]
    );
    assert!(desk.pictures().is_empty());
}

#[tokio::test]
async fn losing_a_writable_private_folder_refuses_and_restores() {
    use std::os::unix::fs::PermissionsExt;

    let desk = two_documents();
    let temporary = desk.person.join("temporary");
    desk.app.on_request(move |sent| {
        if sent == SetCurrent(5) {
            let folders = entries(&temporary);
            assert_eq!(folders.len(), 1);
            std::fs::set_permissions(&folders[0], std::fs::Permissions::from_mode(0o500)).unwrap();
        }
        Act::Answer
    });
    assert_eq!(desk.call("export", export()).await, disk_refusal(false));
    assert_eq!(desk.app.sent(), [&BRING[..7], &BRING_BACK].concat());
    assert!(is_as_before(&desk));
    assert!(desk.private_folders().is_empty());
    assert!(desk.pictures().is_empty());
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
        let expected = if matches!(BRING[step], Mode(_) | BitsPerChannel(_)) {
            let mut refused = document_kind_refusal(UNKNOWN);
            refused["error"] = json!(-50);
            refused
        } else {
            photoshop_failed("export", Some(-50))
        };
        assert_eq!(reply, expected, "{step}");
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
            0..=5 => Some("photoshop_in_use"),
            7..=10 => Some("document_not_in_front"),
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
        let overtaken = [6, 12, 13].contains(&step);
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
    for step in [4, 5] {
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
        assert_eq!(desk.app.sent(), [&BRING[..6], &[PUT_BACK]].concat());
        assert!(is_as_before(&desk));
    }
}

/// How Photoshop is left when it shows a window at one of the requests, and what
/// it does after the person has closed it.
#[tokio::test]
async fn after_a_request_without_an_answer_nothing_more_is_sent() {
    let steps = [&BRING[..], &BRING_BACK].concat();
    for (step, request) in steps.iter().enumerate() {
        let mut time = Duration::from_millis(600);
        let (desk, began, reply) = loop {
            let desk = two_documents();
            desk.give(time);
            *desk.app.read_limit.lock().unwrap() = Duration::from_millis(200);
            at(&desk, step, || Act::Window);
            let began = Clock::now();
            // Putting back has its own time, which is longer. The person closes the
            // window only after that.
            let reply = desk.call("export", export()).await;
            // On a busy computer the time can end before this request is reached.
            // Then the case hasn't happened yet, and needs more of it.
            if desk.app.window_is_open() || time > Duration::from_secs(5) {
                break (desk, began, reply);
            }
            time *= 3;
        };
        let case = format!("{step}: {request:?} after {:?}: {reply}", began.elapsed());
        let sent = desk.app.sent();
        assert_eq!(sent, steps[..=step], "{case}");
        assert!(desk.app.window_is_open(), "{case}");
        let reads = matches!(
            request,
            Numbers | Current | Mode(_) | BitsPerChannel(_) | Sent::Dialogs
        );
        let code = if reads { "photoshop_busy" } else { "expired" };
        match step {
            0..=5 => assert_eq!(reply, refused("export", code), "{case}"),
            6..=9 => assert_eq!(reply, left(code), "{case}"),
            10 => assert_eq!(reply, with_left(export_timed_out()), "{case}"),
            // The picture exists, unless its own time is over by now.
            11..=14 => assert!(reply["message"].as_str().unwrap().ends_with(LEFT), "{case}"),
            _ => assert!(!reply.to_string().contains(LEFT), "{case}"),
        }

        assert!(desk.app.close_window());
        assert_eq!(desk.app.sent(), sent, "{case}");
        // The one late request that the person notices is the change to the
        // export's document. A late change back does what was wanted.
        let front = if (6..=12).contains(&step) { 5 } else { 4 };
        assert_eq!(desk.app.front(), Some(front), "{case}");
        let never = (5..=14).contains(&step);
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
    for step in [5, 6, 10] {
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
    for step in [4, 5, 6, 10] {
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
    at(&desk, 10, move || {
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
    at(&desk, 6, move || {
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
    at(&desk, 10, move || {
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
