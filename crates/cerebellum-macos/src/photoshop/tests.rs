//! Requests and replies written out from `dictionary.md`. Every event is built
//! or decoded here and never sent, and no test looks for the real Photoshop.

use std::cell::RefCell;

use super::requests::event;
use super::*;
use crate::apple_events::native::code;

const PID: i32 = 172;
const FOLDER: &str = "/private/tmp/alfonso-photoshop-export-00112233445566778899aabbccddeeff";

fn assert_event(event: &Desc, class: &[u8; 4], kind: &[u8; 4], entries: std::ffi::c_long) {
    for (attribute, expected) in [(b"evcl", class), (b"evid", kind)] {
        let value = event.attribute(code(attribute)).unwrap();
        assert_eq!(value.as_code(code(b"type")), Some(code(expected)));
    }
    let address = event.attribute(code(b"addr")).unwrap();
    assert_eq!(address.fixed_data(code(b"kpid")), Some(PID.to_ne_bytes()));
    assert_eq!(event.entries(), Ok(entries));
}

/// Check an object's class and key form, and return its key and container.
fn object(value: &Desc, class: &[u8; 4], form: &[u8; 4]) -> (Desc, Desc) {
    assert_eq!(value.kind(), code(b"obj "));
    let want = value.get(code(b"want")).unwrap();
    assert_eq!(want.as_code(code(b"type")), Some(code(class)));
    let key_form = value.get(code(b"form")).unwrap();
    assert_eq!(key_form.as_code(code(b"enum")), Some(code(form)));
    (
        value.get(code(b"seld")).unwrap(),
        value.get(code(b"from")).unwrap(),
    )
}

fn property(value: &Desc, field: &[u8; 4]) -> Desc {
    let (key, container) = object(value, b"prop", b"prop");
    assert_eq!(key.as_code(code(b"type")), Some(code(field)));
    container
}

fn assert_document(value: &Desc, number: i32) {
    let (key, container) = object(value, b"docu", b"ID  ");
    assert_eq!(key.as_i32(), Some(number));
    assert_eq!(container.kind(), code(b"null"));
}

#[test]
fn reads_name_the_application_or_a_document_by_its_number() {
    let numbers = event(PID, &Request::DocumentNumbers).unwrap();
    assert_event(&numbers, b"core", b"getd", 1);
    let every = property(&numbers.get(code(b"----")).unwrap(), b"ID  ");
    let (key, container) = object(&every, b"docu", b"indx");
    assert_eq!(key.as_code(code(b"abso")), Some(code(b"all ")));
    assert_eq!(container.kind(), code(b"null"));

    let current = event(PID, &Request::CurrentDocument).unwrap();
    assert_event(&current, b"core", b"getd", 1);
    let document = property(&current.get(code(b"----")).unwrap(), b"ID  ");
    assert_eq!(property(&document, b"pADc").kind(), code(b"null"));

    for document in [1, i32::MAX] {
        let name = event(PID, &Request::Name { document }).unwrap();
        assert_event(&name, b"core", b"getd", 1);
        assert_document(
            &property(&name.get(code(b"----")).unwrap(), b"pnam"),
            document,
        );
    }
    assert!(event(PID, &Request::Name { document: 0 }).is_err());
}

#[test]
fn mode_and_depth_are_read_only_properties_of_the_numbered_document() {
    for (request, field) in [
        (Request::Mode { document: 23 }, b"OMde"),
        (Request::BitsPerChannel { document: 23 }, b"DBch"),
    ] {
        let event = event(PID, &request).unwrap();
        assert_event(&event, b"core", b"getd", 1);
        assert_document(&property(&event.get(code(b"----")).unwrap(), field), 23);
    }
}

#[test]
fn a_property_reply_must_be_an_enumeration_with_exactly_four_bytes() {
    let value = Desc::tagged(code(b"enum"), code(b"One ")).unwrap();
    assert_eq!(
        replies::answer(&reply(None, Some(value)), replies::enumeration),
        Ok(*b"One ")
    );
    for value in [
        None,
        Some(Desc::tagged(code(b"type"), code(b"e082")).unwrap()),
        Some(Desc::data(code(b"enum"), b"e08").unwrap()),
    ] {
        assert_eq!(
            replies::answer(&reply(None, value), replies::enumeration),
            Err(failed(Reason::Failed(None), Ended::Replied))
        );
    }
}

fn export(document: i32, format: ExportFormat, folder: &str) -> Result<Desc, i32> {
    let folder = folder.into();
    let request = Request::Export {
        document,
        format,
        folder,
    };
    event(PID, &request)
}

/// Check everything that the two formats share, and return the options.
fn exported(event: &Desc, document: i32, file: &str, web_format: &[u8; 4]) -> Desc {
    assert_event(event, b"8BIM", b"Expr", 4);
    assert_document(&event.get(code(b"----")).unwrap(), document);
    let target = event.get(code(b"kfil")).unwrap();
    assert_eq!(target.kind(), code(b"furl"));
    let url = format!("file://{FOLDER}/{file}");
    assert_eq!(target.bytes(1_024), Some(url.into_bytes()));
    let kind = event.get(code(b"fltp")).unwrap();
    assert_eq!(kind.as_code(code(b"enum")), Some(code(b"e643")));

    let options = event.get(code(b"FmOp")).unwrap();
    assert_eq!(options.kind(), code(b"S4WC"));
    assert_eq!(options.entries(), Ok(4));
    let format = options.get(code(b"S4WB")).unwrap();
    assert_eq!(format.as_code(code(b"enum")), Some(code(web_format)));
    for (key, value) in [(b"S4W2", false), (b"S4W9", true)] {
        assert_eq!(options.get(code(key)).unwrap().as_bool(), Some(value));
    }
    options
}

#[test]
fn an_export_is_one_save_for_web_of_a_numbered_document() {
    let png = export(23, ExportFormat::Png, FOLDER).unwrap();
    let options = exported(&png, 23, "export.png", b"e013");
    assert_eq!(options.get(code(b"Trpc")).unwrap().as_bool(), Some(true));

    for quality in [1, 80, 100] {
        let jpeg = export(7, ExportFormat::Jpeg { quality }, FOLDER).unwrap();
        let options = exported(&jpeg, 7, "export.jpg", b"e006");
        assert_eq!(
            options.get(code(b"Qlty")).unwrap().as_i32(),
            Some(quality.into())
        );
    }

    for refused in [
        export(0, ExportFormat::Png, FOLDER),
        export(-1, ExportFormat::Png, FOLDER),
        export(1, ExportFormat::Jpeg { quality: 0 }, FOLDER),
        export(1, ExportFormat::Jpeg { quality: 101 }, FOLDER),
        export(1, ExportFormat::Png, "relative/folder"),
    ] {
        assert!(refused.is_err());
    }
}

#[test]
fn a_folder_cannot_end_the_file_url_or_reach_photoshop_unescaped() {
    let event = export(1, ExportFormat::Png, "/tmp/Zoë's \"a\"?b#c%2F").unwrap();
    let url = event.get(code(b"kfil")).unwrap();
    let expected = "file:///tmp/Zo%C3%AB%27s%20%22a%22%3Fb%23c%252F/export.png";
    assert_eq!(url.bytes(1_024), Some(expected.into()));
}

#[test]
fn only_the_front_document_and_the_dialog_setting_are_ever_set() {
    for document in [1, i32::MAX] {
        let set = event(PID, &Request::SetCurrentDocument { document }).unwrap();
        assert_event(&set, b"core", b"setd", 2);
        let field = property(&set.get(code(b"----")).unwrap(), b"pADc");
        assert_eq!(field.kind(), code(b"null"));
        assert_document(&set.get(code(b"data")).unwrap(), document);
    }
    for document in [0, -1] {
        assert!(event(PID, &Request::SetCurrentDocument { document }).is_err());
    }

    let read = event(PID, &Request::Dialogs).unwrap();
    assert_event(&read, b"core", b"getd", 1);
    let field = property(&read.get(code(b"----")).unwrap(), b"AUiL");
    assert_eq!(field.kind(), code(b"null"));
    for (dialogs, value) in [
        (Dialogs::Always, b"e051"),
        (Dialogs::Errors, b"e052"),
        (Dialogs::Never, b"Nevr"),
    ] {
        let set = event(PID, &Request::SetDialogs(dialogs)).unwrap();
        assert_event(&set, b"core", b"setd", 2);
        let field = property(&set.get(code(b"----")).unwrap(), b"AUiL");
        assert_eq!(field.kind(), code(b"null"));
        let new = set.get(code(b"data")).unwrap();
        assert_eq!(new.as_code(code(b"enum")), Some(code(value)));
        // What is read can be written back.
        assert_eq!(
            replies::answer(&reply(None, Some(new)), replies::dialogs),
            Ok(dialogs)
        );
    }
    for unknown in [
        Desc::tagged(code(b"enum"), code(b"e053")).unwrap(),
        Desc::text("never").unwrap(),
    ] {
        assert_eq!(
            replies::answer(&reply(None, Some(unknown)), replies::dialogs),
            Err(failed(Reason::Failed(None), Ended::Replied))
        );
    }
}

fn reply(error: Option<i32>, body: Option<Desc>) -> Desc {
    let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
    if let Some(error) = error {
        reply.put(code(b"errn"), &integer(error)).unwrap();
    }
    if let Some(body) = body {
        reply.put(code(b"----"), &body).unwrap();
    }
    reply
}

fn integer(number: i32) -> Desc {
    Desc::data(code(b"long"), &number.to_ne_bytes()).unwrap()
}

fn list(items: &[Desc]) -> Option<Desc> {
    Some(Desc::list(items).unwrap())
}

fn failed(reason: Reason, ended: Ended) -> PhotoshopError {
    PhotoshopError { reason, ended }
}

#[test]
fn replies_are_read_only_in_the_expected_form() {
    let unreadable = failed(Reason::Failed(None), Ended::Replied);
    let numbers = |body| replies::answer(&reply(None, body), replies::numbers);
    assert_eq!(
        numbers(list(&[integer(9), integer(2), integer(5)])),
        Ok(vec![9, 2, 5])
    );
    assert_eq!(numbers(list(&[])), Ok(vec![]));
    for body in [
        None,
        Some(integer(9)),
        list(&[integer(9), integer(0)]),
        list(&[integer(9), Desc::text("2").unwrap()]),
    ] {
        assert_eq!(numbers(body), Err(unreadable));
    }

    let number = |body| replies::answer(&reply(None, body), replies::number);
    assert_eq!(number(Some(integer(4))), Ok(4));
    assert_eq!(number(Some(integer(-4))), Err(unreadable));

    let text = |body| replies::answer(&reply(None, body), replies::text);
    let name = "Titelbild – Zoë.psd";
    let utf16: Vec<u8> = name.encode_utf16().flat_map(u16::to_ne_bytes).collect();
    for body in [
        Desc::text(name).unwrap(),
        Desc::data(code(b"utxt"), &utf16).unwrap(),
    ] {
        assert_eq!(text(Some(body)).as_deref(), Ok(name));
    }
    assert_eq!(text(Some(integer(4))), Err(unreadable));

    // Not a reply at all.
    assert_eq!(replies::answer(&integer(0), |_| Some(())), Err(unreadable));
}

#[test]
fn error_numbers_have_fixed_reasons_and_unknown_ones_keep_their_number() {
    for (number, reason) in [
        (-1728, Reason::DocumentNotOpen),
        (-1713, Reason::Busy),
        (-1743, Reason::AutomationRefused),
        (-1744, Reason::AutomationRefused),
        (-1712, Reason::Failed(Some(-1712))),
        (-600, Reason::Failed(Some(-600))),
        (8100, Reason::NotInFront),
        (8007, Reason::WindowClosed),
        (8800, Reason::NotAvailable(8800)),
        (-120, Reason::NoFolder(-120)),
        (8801, Reason::Failed(Some(8801))),
    ] {
        let body = Some(Desc::text("text from Photoshop").unwrap());
        assert_eq!(
            replies::answer(&reply(Some(number), body), replies::text),
            Err(failed(reason, Ended::Replied))
        );
        if number != -1712 {
            assert_eq!(
                replies::send_error(SendError::Status(number)),
                failed(reason, Ended::SendFailed)
            );
        }
    }
    assert_eq!(
        replies::send_error(SendError::TimedOut).ended,
        Ended::TimedOut
    );
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_recorded_end_has_numbers_and_types_but_never_text() {
    use replies::end;
    let text = || Desc::text("text from Photoshop").unwrap();
    for (error, body, expected) in [
        (Some(-1713), Some(text()), RecordedEnd::ReplyError(-1713)),
        (None, Some(text()), RecordedEnd::Result("utf8".into())),
        (None, None, RecordedEnd::Result("no result (-1701)".into())),
        (
            None,
            list(&[integer(9), text(), integer(2)]),
            RecordedEnd::Result("list of 3 (long, utf8)".into()),
        ),
    ] {
        assert_eq!(end(Ok(&reply(error, body))), expected);
    }
    let not_a_reply = RecordedEnd::Result("not a readable reply".into());
    assert_eq!(end(Ok(&integer(0))), not_a_reply);
    for (error, expected) in [
        (SendError::Closed, RecordedEnd::Closed),
        (SendError::TimedOut, RecordedEnd::TimedOut),
        (SendError::Status(-1744), RecordedEnd::SendError(-1744)),
    ] {
        assert_eq!(end(Err(error)), expected);
    }
}

#[cfg(feature = "desk-probe")]
fn plain_text(value: &Desc) -> String {
    assert_eq!(value.kind(), code(b"utxt"));
    value.as_text().unwrap()
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_desk_script_is_sent_unchanged_with_its_three_texts_beside_it() {
    use super::desk::script_event;
    let scripts = [
        DeskScript::Make,
        DeskScript::Open,
        DeskScript::State,
        DeskScript::Front,
        DeskScript::Busy,
        DeskScript::Close,
        DeskScript::CountActions,
        DeskScript::LoadActions,
        DeskScript::OwnActions,
        DeskScript::CleanupStatus,
    ];
    for script in scripts {
        let input = DeskInput {
            folder: Path::new("/private/tmp/cereb-desk/run/documents"),
            made: &[12, 15],
            about: "one/desk-a.psd",
        };
        let event = script_event(PID, script, input).unwrap();
        assert_event(&event, b"misc", b"DjxM", 2);
        let sent = plain_text(&event.get(code(b"----")).unwrap());
        assert_eq!(sent, script.text(), "{script:?}");
        let beside = event.get(code(b"JArg")).unwrap();
        let beside: Vec<_> = beside
            .items()
            .unwrap()
            .map(|text| plain_text(&text.unwrap()))
            .collect();
        let expected = [input.folder.to_str().unwrap(), "12,15", input.about];
        assert_eq!(beside, expected);
        // The program's own text is all there is to it.
        assert!(!sent.contains("12,15") && !sent.contains("cereb-desk/run"));
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_desk_action_is_sent_with_its_exact_name_and_set() {
    use super::desk::action_event;
    for action in [
        DeskAction::OneStep,
        DeskAction::ManySteps,
        DeskAction::MissingSet,
        DeskAction::MissingAction,
        DeskAction::WrongCase,
    ] {
        let event = action_event(PID, action).unwrap();
        assert_event(&event, b"misc", b"DoAc", 2);
        let sent = [b"from", b"----"].map(|key| plain_text(&event.get(code(key)).unwrap()));
        let (set, name) = action.names();
        assert_eq!(sent, [set, name]);
    }
    let (right, wrong) = (DeskAction::OneStep, DeskAction::WrongCase);
    assert_eq!(right.names().0, wrong.names().0);
    assert_ne!(right.names().1, wrong.names().1);
    assert!(right.names().1.eq_ignore_ascii_case(wrong.names().1));
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_test_build_sends_no_desk_request() {
    let own = std::process::id() as i32;
    let gone = PhotoshopProcess(RunningProcess::fixture("test.photoshop", own, 0));
    let input = DeskInput {
        folder: Path::new("/tmp/cereb-desk/run/documents"),
        made: &[],
        about: "0",
    };
    let script = gone.run_desk_script(DeskScript::Close, input, MINUTE);
    assert_eq!(script, Err(Reason::Restarted));
    let action = gone.run_desk_action(DeskAction::OneStep, MINUTE);
    assert_eq!(action, Err(Reason::Restarted));
}

#[test]
fn no_open_document_is_an_empty_result_but_other_errors_stay() {
    let answer = |number| replies::answer(&reply(Some(number), None), replies::numbers);
    assert_eq!(replies::unless_none_open(answer(-1728), vec![]), Ok(vec![]));
    for number in [-1713, -1743, -1700] {
        let error = answer(number);
        assert!(error.is_err());
        assert_eq!(replies::unless_none_open(answer(number), vec![]), error);
    }
}

#[test]
fn a_request_gets_only_the_time_that_is_left() {
    let now = Instant::now();
    let seconds = Duration::from_secs;
    let read = Some(READ_TIMEOUT);
    for (time, most, expected) in [
        (
            RequestTime::until(now + seconds(10)),
            read,
            Some((seconds(5), Reason::Busy)),
        ),
        (
            RequestTime::until(now + seconds(5)),
            read,
            Some((seconds(5), Reason::Expired)),
        ),
        (
            RequestTime::until(now + seconds(60)),
            None,
            Some((seconds(60), Reason::Expired)),
        ),
        (RequestTime::until(now), read, None),
        (
            RequestTime::while_macos_asks(now + seconds(10)),
            read,
            Some((seconds(9), Reason::Expired)),
        ),
        (
            RequestTime::while_macos_asks(now + seconds(60)),
            None,
            Some((seconds(59), Reason::Expired)),
        ),
        (RequestTime::while_macos_asks(now + seconds(1)), read, None),
    ] {
        assert_eq!(
            time.limit(now, most),
            expected.map(|(length, reason)| (now + length, reason)),
            "{time:?}"
        );
    }
}

const MINUTE: Duration = Duration::from_secs(60);

#[test]
fn the_copy_then_the_caller_then_the_time_are_checked_before_sending() {
    let steps = RefCell::new(Vec::new());
    let run = |running: bool, wanted: bool, time: bool| {
        steps.borrow_mut().clear();
        let (sent, was_sent) = mpsc::channel();
        let result = checked_exchange(
            || {
                steps.borrow_mut().push("copy");
                running
            },
            || {
                steps.borrow_mut().push("caller");
                wanted
            },
            |now| {
                steps.borrow_mut().push("time");
                time.then_some((now + MINUTE, Reason::Expired))
            },
            move |_| {
                sent.send(()).unwrap();
                Ok(12)
            },
        );
        (result, steps.borrow().clone(), was_sent.recv().is_ok())
    };
    let not_sent = |reason| Err(PhotoshopError::not_sent(reason));
    assert_eq!(
        run(false, true, true),
        (not_sent(Reason::Restarted), vec!["copy"], false)
    );
    assert_eq!(
        run(true, false, true),
        (not_sent(Reason::Stopped), vec!["copy", "caller"], false)
    );
    assert_eq!(
        run(true, true, false),
        (
            not_sent(Reason::Expired),
            vec!["copy", "caller", "time"],
            false
        )
    );
    assert_eq!(
        run(true, true, true),
        (Ok(12), vec!["copy", "caller", "time"], true)
    );
}

#[test]
fn a_send_that_does_not_return_ends_at_its_limit_like_the_sends_own_timeout() {
    let (release, blocked) = mpsc::channel::<()>();
    let result: Result<(), _> = checked_exchange(
        || true,
        || true,
        |now| Some((now + Duration::from_millis(50), Reason::Busy)),
        move |_| {
            let _ = blocked.recv();
            Ok(())
        },
    );
    // The fake system call is still waiting here.
    drop(release);
    let timed_out = Err(failed(Reason::Busy, Ended::TimedOut));
    assert_eq!(result, timed_out);

    let own_timeout: Result<(), _> = checked_exchange(
        || true,
        || true,
        |now| Some((now + MINUTE, Reason::Busy)),
        |_| Err(replies::send_error(SendError::TimedOut)),
    );
    assert_eq!(own_timeout, timed_out);
}

#[test]
fn a_copy_that_is_gone_after_a_request_without_a_reply_counts_as_restarted() {
    let run = |error: PhotoshopError| {
        let checks = RefCell::new(0);
        let result: Result<(), _> = checked_exchange(
            || {
                *checks.borrow_mut() += 1;
                *checks.borrow() == 1
            },
            || true,
            |now| Some((now + MINUTE, Reason::Expired)),
            move |_| Err(error),
        );
        result.unwrap_err()
    };
    for ended in [Ended::TimedOut, Ended::SendFailed] {
        assert_eq!(
            run(failed(Reason::Failed(Some(-609)), ended)),
            failed(Reason::Restarted, ended)
        );
    }
    let replied = failed(Reason::DocumentNotOpen, Ended::Replied);
    assert_eq!(run(replied), replied);
}

#[test]
fn a_refused_write_hold_prevents_sending() {
    let own = std::process::id() as i32;
    let deadline = Instant::now() + Duration::from_secs(5);
    let request = Request::SetDialogs(Dialogs::Never);
    assert_eq!(
        send(own, &request, deadline, |_| Some(()), Some(|| None), false),
        Err(PhotoshopError::not_sent(Reason::Stopped))
    );
}

#[test]
fn a_test_build_neither_looks_for_photoshop_nor_sends_it_a_request() {
    crate::apple_events::open_events_for_module();
    let deadline = Instant::now() + Duration::from_secs(5);
    let closed = PhotoshopError::not_sent(Reason::EventsClosed);
    assert_eq!(PhotoshopProcess::running(deadline).err(), Some(closed));
    // Addressed to this process, so a missing refusal can't reach an app.
    let own = std::process::id() as i32;
    assert_eq!(
        send(
            own,
            &Request::CurrentDocument,
            deadline,
            replies::number,
            None,
            false,
        ),
        Err(closed)
    );

    // Another process number than the running copy's: nothing is asked or sent.
    let gone = PhotoshopProcess(RunningProcess::fixture("test.photoshop", own, 0));
    let restarted = PhotoshopError::not_sent(Reason::Restarted);
    assert_eq!(gone.automation(deadline), Err(restarted));
    assert_eq!(gone.ask_automation(), Err(closed));
    let asked = || -> bool { panic!("the caller was asked about a replaced copy") };
    assert_eq!(
        gone.document_numbers(RequestTime::until(deadline), asked),
        Err(restarted)
    );
    assert_eq!(
        gone.set_current_document(1, RequestTime::until(deadline), asked),
        Err(restarted)
    );
    assert_eq!(
        gone.set_dialogs(Dialogs::Never, RequestTime::until(deadline), asked),
        Err(restarted)
    );
    assert_eq!(
        gone.export(
            1,
            ExportFormat::Png,
            Path::new(FOLDER),
            RequestTime::until(deadline),
            asked
        ),
        Err(restarted)
    );
}

#[test]
fn process_errors_stay_separate() {
    for (error, reason) in [
        (ProcessError::NotRunning, Reason::NotRunning),
        (ProcessError::SeveralCopies, Reason::SeveralCopies),
        (ProcessError::SignatureRefused, Reason::IdentityRefused),
        (ProcessError::IdentityChanged, Reason::Restarted),
        (ProcessError::Expired, Reason::Expired),
        (ProcessError::LookupFailed, Reason::Failed(None)),
    ] {
        assert_eq!(
            PhotoshopError::from(error),
            PhotoshopError::not_sent(reason)
        );
    }
}
