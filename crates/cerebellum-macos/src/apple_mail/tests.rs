//! On-wire descriptor fixtures transcribed from Mail.sdef and the Apple Event
//! Manager record layout. All events are built or decoded locally, never sent.

use super::native::{code, Desc, Ticks};
use super::*;

const PID: i32 = 172;
const FIRST: i32 = 13;
const SECOND: i32 = 59;

fn assert_event(event: &Desc, class: &[u8; 4], kind: &[u8; 4]) {
    for (attr, expected) in [(b"evcl", class), (b"evid", kind)] {
        assert_eq!(
            event.attribute(code(attr)).unwrap().as_code(code(b"type")),
            Some(code(expected))
        );
    }
    assert_eq!(
        event
            .attribute(code(b"addr"))
            .unwrap()
            .fixed_data(code(b"kpid")),
        Some(PID.to_ne_bytes())
    );
}

fn direct_object(event: &Desc) -> Desc {
    event.get(code(b"----")).unwrap()
}

fn assert_selector(object: &Desc, want: &[u8; 4], form: &[u8; 4]) -> Desc {
    assert_eq!(object.kind(), code(b"obj "));
    assert_eq!(
        object.get(code(b"want")).unwrap().as_code(code(b"type")),
        Some(code(want))
    );
    assert_eq!(
        object.get(code(b"form")).unwrap().as_code(code(b"enum")),
        Some(code(form))
    );
    object.get(code(b"seld")).unwrap()
}

fn assert_message(object: &Desc, id: i32) {
    assert_eq!(assert_selector(object, b"bcke", b"ID  ").as_i32(), Some(id));
    assert_eq!(object.get(code(b"from")).unwrap().kind(), code(b"null"));
}

fn assert_property(object: &Desc, field: &[u8; 4]) -> Desc {
    assert_eq!(
        assert_selector(object, b"prop", b"prop").as_code(code(b"type")),
        Some(code(field))
    );
    object.get(code(b"from")).unwrap()
}

fn assert_all(object: &Desc, class: &[u8; 4]) -> Desc {
    assert_eq!(
        assert_selector(object, class, b"indx").as_code(code(b"abso")),
        Some(code(b"all "))
    );
    object.get(code(b"from")).unwrap()
}

#[test]
fn make_is_hidden_and_requires_a_root_outgoing_message_by_unique_integer_id() {
    let make = wire::make(PID).unwrap();
    assert_event(&make, b"core", b"crel");
    assert_eq!(
        make.get(code(b"kocl")).unwrap().as_code(code(b"type")),
        Some(code(b"bcke"))
    );
    let props = make.get(code(b"prdt")).unwrap();
    assert_eq!(props.get(code(b"pvis")).unwrap().as_bool(), Some(false));
    assert!(matches!(make.get(code(b"insh")), Err(native::NOT_FOUND)));

    let null = || Desc::data(code(b"null"), &[]).unwrap();
    let integer = || Desc::data(code(b"long"), &FIRST.to_ne_bytes()).unwrap();
    let specifier = |class, form, parent, selector| {
        Desc::object(code(class), parent, code(form), selector).unwrap()
    };
    let reply_with = |value: Desc| {
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        reply.put(code(b"----"), &value).unwrap();
        reply
    };
    assert_eq!(
        wire::made_message(&reply_with(specifier(b"bcke", b"ID  ", null(), integer()))),
        Some(FIRST)
    );
    for bad in [
        integer(),
        specifier(b"mact", b"ID  ", null(), integer()),
        specifier(b"bcke", b"indx", null(), integer()),
        specifier(b"bcke", b"name", null(), Desc::text("draft").unwrap()),
        specifier(b"bcke", b"ID  ", null(), Desc::text("13").unwrap()),
        specifier(
            b"bcke",
            b"ID  ",
            specifier(b"bcke", b"ID  ", null(), integer()),
            integer(),
        ),
    ] {
        assert_eq!(wire::made_message(&reply_with(bad)), None);
    }
}

#[test]
fn construction_read_back_save_send_and_delete_stay_on_each_messages_id() {
    for id in [FIRST, SECOND] {
        for field in [b"sndr", b"subj", b"ctnt"] {
            let value = "Café\nsecond line\n";
            let set = wire::set_text(PID, id, code(field), value).unwrap();
            assert_event(&set, b"core", b"setd");
            assert_message(&assert_property(&direct_object(&set), field), id);
            assert_eq!(
                set.get(code(b"data")).unwrap().as_text().as_deref(),
                Some(value)
            );

            let property = wire::property(wire::message(id).unwrap(), code(field)).unwrap();
            let get = wire::read_text(PID, property).unwrap();
            assert_event(&get, b"core", b"getd");
            assert_message(&assert_property(&direct_object(&get), field), id);
            assert_eq!(
                get.get(code(b"rtyp")).unwrap().as_code(code(b"type")),
                Some(code(b"utxt"))
            );
        }

        let append = wire::add_to(PID, id, "alice@example.org").unwrap();
        assert_event(&append, b"core", b"crel");
        assert_eq!(
            append.get(code(b"kocl")).unwrap().as_code(code(b"type")),
            Some(code(b"trcp"))
        );
        assert_eq!(
            append
                .get(code(b"prdt"))
                .unwrap()
                .get(code(b"radd"))
                .unwrap()
                .as_text()
                .as_deref(),
            Some("alice@example.org")
        );
        let location = append.get(code(b"insh")).unwrap();
        assert_eq!(location.kind(), code(b"insl"));
        assert_eq!(
            location.get(code(b"kpos")).unwrap().as_code(code(b"enum")),
            Some(code(b"end "))
        );
        assert_message(
            &assert_all(&location.get(code(b"kobj")).unwrap(), b"trcp"),
            id,
        );

        let signature = wire::clear_signature(PID, id).unwrap();
        assert_event(&signature, b"core", b"setd");
        assert_message(&assert_property(&direct_object(&signature), b"tnrg"), id);
        assert_eq!(
            signature.get(code(b"data")).unwrap().as_code(code(b"type")),
            Some(code(b"msng"))
        );

        for (command, class, kind) in [
            (wire::SAVE, b"core", b"save"),
            (wire::SEND, b"emsg", b"send"),
            (wire::DELETE, b"core", b"delo"),
        ] {
            let event = wire::command(PID, id, command).unwrap();
            assert_event(&event, class, kind);
            assert_message(&direct_object(&event), id);
        }
    }
}

#[test]
fn account_reads_use_ids_and_recipients_are_scoped_to_the_message() {
    let every_id = wire::property(
        wire::all(wire::root().unwrap(), wire::ACCOUNT).unwrap(),
        wire::ID,
    )
    .unwrap();
    let ids = wire::read(PID, every_id).unwrap();
    assert_event(&ids, b"core", b"getd");
    assert_eq!(
        assert_all(&assert_property(&direct_object(&ids), b"ID  "), b"mact").kind(),
        code(b"null")
    );

    for (field, expected) in [(wire::ENABLED, b"isac"), (wire::ADDRESSES, b"emad")] {
        let property = wire::property(wire::account("account-id").unwrap(), field).unwrap();
        let read = wire::read(PID, property).unwrap();
        let account = assert_property(&direct_object(&read), expected);
        assert_eq!(
            assert_selector(&account, b"mact", b"ID  ")
                .as_text()
                .as_deref(),
            Some("account-id")
        );
        assert_eq!(account.get(code(b"from")).unwrap().kind(), code(b"null"));
    }

    let to = wire::all(wire::message(SECOND).unwrap(), wire::TO).unwrap();
    let read = wire::read(PID, wire::property(to, wire::ADDRESS).unwrap()).unwrap();
    assert_message(
        &assert_all(&assert_property(&direct_object(&read), b"radd"), b"trcp"),
        SECOND,
    );
    for (class, expected) in [
        (wire::CC, b"crcp"),
        (wire::BCC, b"brcp"),
        (wire::ATTACHMENT, b"attc"),
    ] {
        let count = wire::count(PID, wire::message(FIRST).unwrap(), class).unwrap();
        assert_event(&count, b"core", b"cnte");
        assert_message(&direct_object(&count), FIRST);
        assert_eq!(
            count.get(code(b"kocl")).unwrap().as_code(code(b"type")),
            Some(code(expected))
        );
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn inbox_questions_select_mails_by_range_id_and_date() {
    use inbox_probe::{question_event, raw_value, MailField, Mails, Question};

    let ask = |question| {
        let event = question_event(PID, question).unwrap();
        assert_event(&event, b"core", b"getd");
        direct_object(&event)
    };
    let assert_inbox = |mails: &Desc| {
        let inbox = assert_property(&mails.get(code(b"from")).unwrap(), b"inmb");
        assert_eq!(inbox.kind(), code(b"null"));
    };

    let ids = ask(Question::Inbox(Mails::Range(1, 100), MailField::Id));
    let mails = assert_property(&ids, b"ID  ");
    let range = assert_selector(&mails, b"mssg", b"rang");
    assert_inbox(&mails);
    for (end, position) in [(b"star", 1), (b"stop", 100)] {
        let end = range.get(code(end)).unwrap();
        assert_eq!(
            assert_selector(&end, b"mssg", b"indx").as_i32(),
            Some(position)
        );
        assert_eq!(end.get(code(b"from")).unwrap().kind(), code(b"ccnt"));
    }

    for (field, class) in [(MailField::To, b"trcp"), (MailField::Cc, b"crcp")] {
        let addresses = ask(Question::Inbox(Mails::Id(FIRST), field));
        let mail = assert_all(&assert_property(&addresses, b"radd"), class);
        assert_eq!(
            assert_selector(&mail, b"mssg", b"ID  ").as_i32(),
            Some(FIRST)
        );
        assert_inbox(&mail);
    }

    let date = 3_900_000_000_i64;
    let newer = ask(Question::Inbox(
        Mails::ReceivedAfter(date),
        MailField::MessageId,
    ));
    let mails = assert_property(&newer, b"meid");
    let test = assert_selector(&mails, b"mssg", b"test");
    assert_inbox(&mails);
    assert_eq!(
        test.get(code(b"relo")).unwrap().as_code(code(b"enum")),
        Some(code(b">   "))
    );
    let examined = assert_property(&test.get(code(b"obj1")).unwrap(), b"rdrc");
    assert_eq!(examined.kind(), code(b"exmn"));
    let limit = raw_value(&test.get(code(b"obj2")).unwrap());
    assert_eq!(
        (&limit.kind, &limit.bytes[..]),
        (b"ldt ", &date.to_ne_bytes()[..])
    );

    let count = question_event(PID, Question::InboxCount).unwrap();
    assert_event(&count, b"core", b"cnte");
    assert_eq!(
        count.get(code(b"kocl")).unwrap().as_code(code(b"type")),
        Some(code(b"mssg"))
    );
}

#[test]
fn only_a_true_boolean_with_no_nonzero_error_confirms_send() {
    let reply = |error: Option<Desc>, body: Option<Desc>| {
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        if let Some(error) = error {
            reply.put(code(b"errn"), &error).unwrap();
        }
        if let Some(body) = body {
            reply.put(code(b"----"), &body).unwrap();
        }
        reply
    };
    let integer = |n: i32| Desc::data(code(b"long"), &n.to_ne_bytes()).unwrap();
    let yes = || Some(Desc::data(code(b"bool"), &[1]).unwrap());
    assert!(wire::send_confirmed(&reply(None, yes())));
    assert!(wire::send_confirmed(&reply(Some(integer(0)), yes())));
    assert!(wire::send_confirmed(&reply(
        None,
        Some(Desc::data(code(b"true"), &[]).unwrap())
    )));
    for error in [
        integer(-1743),
        integer(-1728),
        integer(1),
        Desc::text("0").unwrap(),
    ] {
        assert!(!wire::send_confirmed(&reply(Some(error), yes())));
    }
    assert!(!wire::send_confirmed(&reply(None, None)));
    for body in [
        Desc::data(code(b"bool"), &[0]).unwrap(),
        Desc::data(code(b"bool"), &[2]).unwrap(),
        Desc::data(code(b"bool"), &[]).unwrap(),
        Desc::text("true").unwrap(),
        integer(1),
    ] {
        assert!(!wire::send_confirmed(&reply(None, Some(body))));
    }
    assert_eq!(
        wire::reply_status(&reply(Some(integer(-1728)), yes())),
        Err(MailError::ObjectGone)
    );
    assert_eq!(
        wire::reply_status(&reply(Some(integer(-1743)), yes())),
        Err(MailError::Reply(-1743))
    );
}

#[test]
fn full_recipient_reserve_fits_and_timeouts_round_down() {
    let writes = (50 + 4) * SET_TIMEOUT;
    let pre_card = ACCOUNTS_TIMEOUT; // No default-sender event is supported.
    let post_card = MAKE_TIMEOUT
        + writes
        + 2 * READ_BACK_TIMEOUT
        + ACCOUNTS_TIMEOUT
        + SEND_TIMEOUT
        + DELETE_TIMEOUT;
    assert!(pre_card + post_card < Duration::from_secs(20));
    assert!(Ticks::within(Duration::ZERO).is_none());
    assert!(Ticks::within(Duration::from_millis(16)).is_none());
    assert_eq!(Ticks::within(Duration::from_millis(33)).unwrap().count(), 1);
    assert_eq!(Ticks::within(DELETE_TIMEOUT).unwrap().count(), 36);
}

#[test]
fn stale_handles_and_exhausted_windows_do_not_reach_the_issue_notification() {
    // Stale or closed handles and an exhausted window need no process lookup or event.
    let mail = MailProcess {
        pid: PID,
        started: 12,
    };
    let mut stale = OutgoingMessage {
        process: MailProcess {
            pid: PID,
            started: 11,
        },
        id: FIRST,
        gone: false,
    };
    let mut gone = OutgoingMessage {
        process: mail,
        id: SECOND,
        gone: true,
    };
    let mut expired = OutgoingMessage {
        process: mail,
        id: FIRST,
        gone: false,
    };
    let mut window = EventWindow::new(Instant::now(), Duration::from_secs(1));
    let hook = || -> Result<(), MailError> { panic!("a refused event reached the issue hook") };
    let prepare = || -> Result<fn() -> Result<(), MailError>, MailError> {
        panic!("a refused event reached issue preparation")
    };
    assert_eq!(
        mail.send(&mut stale, &mut window, prepare),
        Err(MailError::IdentityChanged)
    );
    assert_eq!(
        mail.save(&mut gone, &mut window, hook),
        Err(MailError::ObjectGone)
    );
    assert_eq!(
        mail.send(&mut expired, &mut window, prepare),
        Err(MailError::Expired)
    );
    assert_eq!(window.spent(), Duration::ZERO);
}

#[test]
fn a_test_build_cannot_open_mail_events_or_issue_one() {
    const { assert!(!MODULE_CAN_SEND) };
    open_events_for_module();
    let deadline = Instant::now() + Duration::from_secs(5);
    assert!(matches!(
        MailProcess::running(deadline),
        Err(MailError::EventsClosed)
    ));
    // The event is addressed to this process, and the hook panics before the
    // send, so a missing refusal fails here without an event being sent.
    let event = wire::make(std::process::id() as i32).unwrap();
    let hook = || -> Result<(), MailError> { panic!("a closed event reached its issue hook") };
    let ticks = Ticks::within(Duration::from_secs(1)).unwrap();
    assert!(matches!(
        event.send(ticks, hook),
        Err(MailError::EventsClosed)
    ));
}
