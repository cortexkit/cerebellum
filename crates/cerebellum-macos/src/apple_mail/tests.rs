//! On-wire descriptor fixtures transcribed from Mail.sdef and the Apple Event
//! Manager record layout. All events are built or decoded locally, never sent.

use super::native::{code, Desc, Ticks};
use super::wire::{ID, RECEIVED};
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
    let wide = |n: i64| Desc::data(code(b"comp"), &n.to_ne_bytes()).unwrap();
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
    // Mail's own answer to Make on macOS 27.0.1.
    let answer = specifier(b"bcke", b"ID  ", null(), wide(0x2d));
    let bytes = answer.get(code(b"seld")).unwrap().bytes(8).unwrap();
    assert_eq!(bytes, [0x2d, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(wire::made_message(&reply_with(answer)), Some(0x2d));
    for bad in [
        integer(),
        wide(0x2d),
        specifier(b"bcke", b"ID  ", null(), wide(i64::from(i32::MAX) + 1)),
        specifier(b"bcke", b"ID  ", null(), wide(i64::from(i32::MIN) - 1)),
        // The low half alone would be a valid id.
        specifier(b"bcke", b"ID  ", null(), wide(0x1_0000_002d)),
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
fn a_whole_number_may_have_32_or_64_bits_but_must_fit_32() {
    let read = |kind: &[u8; 4], bytes: &[u8]| Desc::data(code(kind), bytes).unwrap().as_i32();
    for value in [0, 7, -5, i32::MIN, i32::MAX] {
        assert_eq!(read(b"long", &value.to_ne_bytes()), Some(value));
        assert_eq!(read(b"comp", &i64::from(value).to_ne_bytes()), Some(value));
    }
    for value in [i64::from(i32::MAX) + 1, i64::from(i32::MIN) - 1, i64::MAX] {
        assert_eq!(read(b"comp", &value.to_ne_bytes()), None);
    }
    for (kind, bytes) in [
        (b"long", &[0; 8][..]),
        (b"long", &[0; 2]),
        (b"comp", &[0; 4]),
        (b"comp", &[0; 9]),
        (b"comp", &[]),
        (b"shor", &[0; 2]),
        (b"doub", &[0; 8]),
        (b"utf8", b"7"),
    ] {
        assert_eq!(read(kind, bytes), None, "{kind:?} {bytes:?}");
    }
}

#[test]
fn construction_read_back_save_and_send_stay_on_each_messages_id() {
    for id in [FIRST, SECOND] {
        for field in [b"sndr", b"subj"] {
            let value = "Café\nsecond line\n";
            let set = wire::set_text(PID, id, code(field), value).unwrap();
            assert_event(&set, b"core", b"setd");
            assert_message(&assert_property(&direct_object(&set), field), id);
            assert_eq!(
                set.get(code(b"data")).unwrap().as_text().as_deref(),
                Some(value)
            );
        }
        for field in [b"sndr", b"subj", b"ctnt"] {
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

        for (command, class, kind) in [
            (wire::SAVE, b"core", b"save"),
            (wire::SEND, b"emsg", b"send"),
        ] {
            let event = wire::command(PID, id, command).unwrap();
            assert_event(&event, class, kind);
            assert_message(&direct_object(&event), id);
        }
    }
}

fn assert_signature(object: &Desc, name: &str) {
    let key = assert_selector(object, b"situ", b"name");
    assert_eq!(key.as_text().as_deref(), Some(name));
    assert_eq!(object.get(code(b"from")).unwrap().kind(), code(b"null"));
}

#[test]
fn signatures_are_made_read_set_and_deleted_by_their_whole_name() {
    let name = "Alfonso temporary text 0f1e2d3c-4b5a-4678-9a0b-c1d2e3f40516";
    let text = "Café\n\tzwei  Leerzeichen\n";

    let make = wire::make_signature(PID, name, text).unwrap();
    assert_event(&make, b"core", b"crel");
    let class = make.get(code(b"kocl")).unwrap();
    assert_eq!(class.as_code(code(b"type")), Some(code(b"situ")));
    let properties = make.get(code(b"prdt")).unwrap();
    for (key, value) in [(b"pnam", name), (b"ctnt", text)] {
        let found = properties.get(code(key)).unwrap().as_text();
        assert_eq!(found.as_deref(), Some(value));
    }
    assert!(matches!(make.get(code(b"insh")), Err(native::NOT_FOUND)));

    let every = wire::all(wire::root().unwrap(), wire::SIGNATURE).unwrap();
    let list = wire::read(PID, wire::property(every, wire::NAME).unwrap()).unwrap();
    assert_event(&list, b"core", b"getd");
    let every = assert_property(&direct_object(&list), b"pnam");
    assert_eq!(assert_all(&every, b"situ").kind(), code(b"null"));

    let content = wire::property(wire::signature(name).unwrap(), wire::CONTENT).unwrap();
    let read = wire::read(PID, content).unwrap();
    assert_event(&read, b"core", b"getd");
    assert_signature(&assert_property(&direct_object(&read), b"ctnt"), name);

    let delete = wire::delete_signature(PID, name).unwrap();
    assert_event(&delete, b"core", b"delo");
    assert_signature(&direct_object(&delete), name);

    for id in [FIRST, SECOND] {
        let set = wire::set_message_signature(PID, id, name).unwrap();
        assert_event(&set, b"core", b"setd");
        assert_message(&assert_property(&direct_object(&set), b"tnrg"), id);
        assert_signature(&set.get(code(b"data")).unwrap(), name);

        let used = wire::message(id).unwrap();
        let used = wire::property(used, wire::MESSAGE_SIGNATURE).unwrap();
        let read = wire::read(PID, wire::property(used, wire::NAME).unwrap()).unwrap();
        assert_event(&read, b"core", b"getd");
        let used = assert_property(&direct_object(&read), b"pnam");
        assert_message(&assert_property(&used, b"tnrg"), id);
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

    for (class, expected) in [
        (wire::TO, b"trcp"),
        (wire::CC, b"crcp"),
        (wire::BCC, b"brcp"),
    ] {
        let read = wire::recipient_addresses(PID, SECOND, class).unwrap();
        assert_event(&read, b"core", b"getd");
        assert_message(
            &assert_all(&assert_property(&direct_object(&read), b"radd"), expected),
            SECOND,
        );
    }
    for (class, expected) in [
        (wire::CC, b"crcp"),
        (wire::BCC, b"brcp"),
        (wire::ATTACHMENT, b"atts"),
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

#[cfg(feature = "desk-probe")]
fn assert_in_inbox(mails: &Desc) {
    let inbox = assert_property(&mails.get(code(b"from")).unwrap(), b"inmb");
    assert_eq!(inbox.kind(), code(b"null"));
}

/// Checks the operator of a comparison and returns both sides.
#[cfg(feature = "desk-probe")]
fn assert_comparison(test: &Desc, operator: &[u8; 4]) -> [Desc; 2] {
    assert_eq!(test.kind(), code(b"cmpd"));
    assert_eq!(
        test.get(code(b"relo")).unwrap().as_code(code(b"enum")),
        Some(code(operator))
    );
    [b"obj1", b"obj2"].map(|side| test.get(code(side)).unwrap())
}

/// Checks the operator of a joined test and returns the tests in it.
#[cfg(feature = "desk-probe")]
fn assert_logical(test: &Desc, operator: &[u8; 4]) -> Vec<Desc> {
    assert_eq!(test.kind(), code(b"logi"));
    assert_eq!(
        test.get(code(b"logc")).unwrap().as_code(code(b"enum")),
        Some(code(operator))
    );
    let terms = test.get(code(b"term")).unwrap();
    let terms = terms.items().unwrap().map(Option::unwrap).collect();
    terms
}

#[cfg(feature = "desk-probe")]
fn assert_after(test: &Desc, date: i64) {
    let [received, limit] = assert_comparison(test, b">   ");
    assert_eq!(assert_property(&received, b"rdrc").kind(), code(b"exmn"));
    assert_eq!(
        limit.fixed_data(code(b"ldt ")).map(i64::from_ne_bytes),
        Some(date)
    );
}

#[cfg(feature = "desk-probe")]
fn assert_address_is(test: &Desc, address: &str) {
    let [examined, wanted] = assert_comparison(test, b"=   ");
    assert_eq!(assert_property(&examined, b"radd").kind(), code(b"exmn"));
    assert_eq!(wanted.as_text().as_deref(), Some(address));
}

#[cfg(feature = "desk-probe")]
const FILTER_DATE: i64 = 3_900_000_000;
#[cfg(feature = "desk-probe")]
const FILTER_ADDRESS: &str = "list@example.com";

/// The object of a reading event for a filter.
#[cfg(feature = "desk-probe")]
fn filter_event(filter: inbox_probe::Filter<'_>, answer: inbox_probe::FilterAnswer) -> Desc {
    let question = inbox_probe::Question::Filtered(filter, answer);
    let event = inbox_probe::question_event(PID, question).unwrap();
    assert_event(&event, b"core", b"getd");
    direct_object(&event)
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_recipient_test_looks_at_the_addresses_in_the_way_it_names() {
    use inbox_probe::{AddressTest, Filter, FilterAnswer, MailTest, RecipientField};

    let test = |field, how| {
        let filter = Filter::Mails(MailTest::Recipient(field, how, FILTER_ADDRESS));
        let mails = assert_property(&filter_event(filter, FilterAnswer::Id), b"ID  ");
        assert_in_inbox(&mails);
        assert_selector(&mails, b"mssg", b"test")
    };
    let assert_all_of_examined = |addresses: &Desc, class| {
        let mail = assert_all(&assert_property(addresses, b"radd"), class);
        assert_eq!(mail.kind(), code(b"exmn"));
    };
    for (field, class) in [
        (RecipientField::To, b"trcp"),
        (RecipientField::Cc, b"crcp"),
        (RecipientField::Any, b"rcpt"),
    ] {
        for (how, operator, in_list) in [
            (AddressTest::AllContain, b"cont", false),
            (AddressTest::AllContainList, b"cont", true),
            (AddressTest::AllEqual, b"=   ", false),
            (AddressTest::AllEqualList, b"=   ", true),
        ] {
            let [addresses, wanted] = assert_comparison(&test(field, how), operator);
            assert_all_of_examined(&addresses, class);
            if in_list {
                let list = wire::text_list(&wanted);
                assert_eq!(list, Some(vec![FILTER_ADDRESS.to_owned()]));
            } else {
                assert_eq!(wanted.as_text().as_deref(), Some(FILTER_ADDRESS));
            }
        }

        let [address, wanted] = assert_comparison(&test(field, AddressTest::FirstEquals), b"=   ");
        let first = assert_property(&address, b"radd");
        assert_eq!(assert_selector(&first, class, b"indx").as_i32(), Some(1));
        assert_eq!(first.get(code(b"from")).unwrap().kind(), code(b"exmn"));
        assert_eq!(wanted.as_text().as_deref(), Some(FILTER_ADDRESS));

        let terms = assert_logical(&test(field, AddressTest::AnyWithAddress), b"NOT ");
        let [none] = &terms[..] else {
            panic!("a turned test has one part");
        };
        let [found, nothing] = assert_comparison(none, b"=   ");
        assert_address_is(&assert_selector(&found, class, b"test"), FILTER_ADDRESS);
        assert_eq!(found.get(code(b"from")).unwrap().kind(), code(b"exmn"));
        assert_eq!(wire::text_list(&nothing), Some(vec![]));
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_message_id_a_date_and_a_recipient_can_be_joined_or_applied_in_turn() {
    use inbox_probe::{AddressTest, Filter, FilterAnswer, MailTest, RecipientField};

    let id = "small.000001.s7@example.com";
    let one = filter_event(Filter::Mails(MailTest::MessageId(id)), FilterAnswer::Id);
    let mails = assert_property(&one, b"ID  ");
    assert_in_inbox(&mails);
    let test = assert_selector(&mails, b"mssg", b"test");
    let [examined, wanted] = assert_comparison(&test, b"=   ");
    assert_eq!(assert_property(&examined, b"meid").kind(), code(b"exmn"));
    assert_eq!(wanted.as_text().as_deref(), Some(id));

    let after = MailTest::ReceivedAfter(FILTER_DATE);
    let how = AddressTest::AllContain;
    let recipient = MailTest::Recipient(RecipientField::To, how, FILTER_ADDRESS);
    let both = filter_event(Filter::Both(after, recipient), FilterAnswer::Id);
    let mails = assert_property(&both, b"ID  ");
    assert_in_inbox(&mails);
    let terms = assert_logical(&assert_selector(&mails, b"mssg", b"test"), b"AND ");
    let [date, address] = &terms[..] else {
        panic!("two tests are joined");
    };
    assert_after(date, FILTER_DATE);
    assert_comparison(address, b"cont");

    let chained = filter_event(Filter::Chained(after, recipient), FilterAnswer::Id);
    let outer = assert_property(&chained, b"ID  ");
    assert_comparison(&assert_selector(&outer, b"mssg", b"test"), b"cont");
    let inner = outer.get(code(b"from")).unwrap();
    assert_after(&assert_selector(&inner, b"mssg", b"test"), FILTER_DATE);
    assert_in_inbox(&inner);
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_filter_can_name_the_recipients_and_be_counted() {
    use inbox_probe::{Filter, FilterAnswer, MailTest, Question, RecipientField};

    let every = Filter::Recipients(RecipientField::To, FILTER_ADDRESS, None);
    let addresses = filter_event(every, FilterAnswer::Address);
    let recipients = assert_property(&addresses, b"radd");
    let test = assert_selector(&recipients, b"trcp", b"test");
    assert_address_is(&test, FILTER_ADDRESS);
    let inbox = assert_all(&recipients.get(code(b"from")).unwrap(), b"mssg");
    assert_property(&inbox, b"inmb");

    let newer = Filter::Recipients(RecipientField::Cc, FILTER_ADDRESS, Some(FILTER_DATE));
    let recipients = filter_event(newer, FilterAnswer::Object);
    let test = assert_selector(&recipients, b"crcp", b"test");
    assert_address_is(&test, FILTER_ADDRESS);
    let mails = recipients.get(code(b"from")).unwrap();
    assert_after(&assert_selector(&mails, b"mssg", b"test"), FILTER_DATE);
    assert_in_inbox(&mails);

    let filter = Filter::Mails(MailTest::ReceivedAfter(FILTER_DATE));
    for (answer, each) in [
        (FilterAnswer::Count, None),
        (FilterAnswer::CountItems, Some(code(b"cobj"))),
    ] {
        let question = Question::Filtered(filter, answer);
        let count = inbox_probe::question_event(PID, question).unwrap();
        assert_event(&count, b"core", b"cnte");
        let mails = direct_object(&count);
        assert_after(&assert_selector(&mails, b"mssg", b"test"), FILTER_DATE);
        let class = count.get(code(b"kocl")).ok();
        assert_eq!(class.and_then(|class| class.as_code(code(b"type"))), each);
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn processor_time_grows_with_work_and_is_unknown_without_a_process() {
    let process = |pid| MailProcess {
        pid,
        started: 0,
        may_ask: true,
    };
    let own = process(std::process::id() as i32);
    let before = own.processor_time().unwrap();
    let started = Instant::now();
    while started.elapsed() < Duration::from_millis(200) {
        std::hint::black_box(started);
    }
    let used = own.processor_time().unwrap() - before;
    // Other tests run at the same time and only add to it. A busy computer can
    // take most of the 200 ms away, but not a unit that is wrong by 40 times.
    assert!(used > Duration::from_millis(10), "{used:?}");
    assert!(used < Duration::from_secs(60), "{used:?}");
    assert_eq!(process(-1).processor_time(), None);
}

#[cfg(feature = "desk-probe")]
fn assert_mailbox_mails(mails: &Desc, mailbox: &[u8; 4]) {
    assert_eq!(
        assert_property(&assert_all(mails, b"mssg"), mailbox).kind(),
        code(b"null")
    );
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_reply_is_made_only_to_the_sender_and_opens_a_window_only_when_asked() {
    use reply_probe::{change_event, Change};

    let reply = |window| {
        let original = FIRST;
        change_event(PID, Change::Reply { original, window }).unwrap()
    };
    let shown = reply(true).get(code(b"ropw")).unwrap();
    assert_eq!(shown.as_bool(), Some(true));
    let reply = reply(false);
    assert_event(&reply, b"emal", b"rpms");
    let original = direct_object(&reply);
    assert_eq!(
        assert_selector(&original, b"mssg", b"ID  ").as_i32(),
        Some(FIRST)
    );
    assert_eq!(
        assert_property(&original.get(code(b"from")).unwrap(), b"inmb").kind(),
        code(b"null")
    );
    for option in [b"ropw", b"rpal"] {
        assert_eq!(reply.get(code(option)).unwrap().as_bool(), Some(false));
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn changes_to_an_outgoing_message_stay_on_its_id() {
    use reply_probe::{change_event, Change};

    let event = |change| change_event(PID, change).unwrap();
    let address = "ada@example.com";
    for (change, field) in [
        (Change::Sender(FIRST, address), b"sndr"),
        (Change::Subject(FIRST, address), b"subj"),
        (Change::Content(FIRST, address), b"ctnt"),
    ] {
        let set = event(change);
        assert_event(&set, b"core", b"setd");
        assert_message(&assert_property(&direct_object(&set), field), FIRST);
        let value = set.get(code(b"data")).unwrap();
        assert_eq!(value.as_text().as_deref(), Some(address));
    }

    let set = event(Change::FirstTo(FIRST, address));
    assert_event(&set, b"core", b"setd");
    let first = assert_property(&direct_object(&set), b"radd");
    assert_eq!(assert_selector(&first, b"trcp", b"indx").as_i32(), Some(1));
    assert_message(&first.get(code(b"from")).unwrap(), FIRST);

    let remove = event(Change::RemoveEveryTo(FIRST));
    assert_event(&remove, b"core", b"delo");
    assert_message(&assert_all(&direct_object(&remove), b"trcp"), FIRST);

    let close = event(Change::Close(FIRST));
    assert_event(&close, b"core", b"clos");
    assert_message(&direct_object(&close), FIRST);
    // Without this, closing could ask the person what to do.
    let saving = close.get(code(b"savo")).unwrap();
    assert_eq!(saving.as_code(code(b"enum")), Some(code(b"no  ")));

    let header = event(Change::AddHeader(FIRST, "Auto-Submitted", "auto-replied"));
    assert_event(&header, b"core", b"crel");
    let kind = header.get(code(b"kocl")).unwrap();
    assert_eq!(kind.as_code(code(b"type")), Some(code(b"mhdr")));
    let properties = header.get(code(b"prdt")).unwrap();
    for (key, value) in [(b"pnam", "Auto-Submitted"), (b"ctnt", "auto-replied")] {
        let found = properties.get(code(key)).unwrap().as_text();
        assert_eq!(found.as_deref(), Some(value));
    }
    let place = header.get(code(b"insh")).unwrap().get(code(b"kobj"));
    assert_message(&assert_all(&place.unwrap(), b"mhdr"), FIRST);

    let empty = event(Change::EmptyOutbox);
    assert_event(&empty, b"core", b"delo");
    assert_mailbox_mails(&direct_object(&empty), b"oumb");
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_message_can_be_made_with_its_subject_and_text() {
    use reply_probe::{change_event, Change};

    for visible in [false, true] {
        let make = change_event(
            PID,
            Change::MakeWith {
                subject: "Invoice",
                content: "Line ü\nLine €",
                visible,
            },
        )
        .unwrap();
        assert_event(&make, b"core", b"crel");
        let class = make.get(code(b"kocl")).unwrap();
        assert_eq!(class.as_code(code(b"type")), Some(code(b"bcke")));
        let properties = make.get(code(b"prdt")).unwrap();
        for (key, value) in [(b"subj", "Invoice"), (b"ctnt", "Line ü\nLine €")] {
            let found = properties.get(code(key)).unwrap().as_text();
            assert_eq!(found.as_deref(), Some(value));
        }
        let shown = properties.get(code(b"pvis")).unwrap();
        assert_eq!(shown.as_bool(), Some(visible));
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn text_elements_are_made_and_set_inside_one_messages_content() {
    use reply_probe::{change_event, Change, Place, TextElement};

    let text = "Line ü\nLine €";
    for (element, class) in [
        (TextElement::Paragraph, b"cpar"),
        (TextElement::Word, b"cwor"),
        (TextElement::Character, b"cha "),
    ] {
        for (place, position) in [(Place::Beginning, b"bgng"), (Place::End, b"end ")] {
            let make = change_event(PID, Change::Insert(FIRST, element, place, text)).unwrap();
            assert_event(&make, b"core", b"crel");
            let made = make.get(code(b"kocl")).unwrap();
            assert_eq!(made.as_code(code(b"type")), Some(code(class)));
            let data = make.get(code(b"data")).unwrap();
            assert_eq!(data.as_text().as_deref(), Some(text));
            let insertion = make.get(code(b"insh")).unwrap();
            assert_eq!(insertion.kind(), code(b"insl"));
            assert_eq!(
                insertion.get(code(b"kpos")).unwrap().as_code(code(b"enum")),
                Some(code(position))
            );
            let container = insertion.get(code(b"kobj")).unwrap();
            assert_message(&assert_property(&container, b"ctnt"), FIRST);
        }
        let set = change_event(PID, Change::SetFirst(FIRST, element, text)).unwrap();
        let first = direct_object(&set);
        assert_eq!(assert_selector(&first, class, b"indx").as_i32(), Some(1));
        let every = change_event(PID, Change::SetEvery(FIRST, element, text)).unwrap();
        let all = assert_all(&direct_object(&every), class);
        for (set, content) in [(set, first.get(code(b"from")).unwrap()), (every, all)] {
            assert_event(&set, b"core", b"setd");
            assert_message(&assert_property(&content, b"ctnt"), FIRST);
            let data = set.get(code(b"data")).unwrap();
            assert_eq!(data.as_text().as_deref(), Some(text));
        }
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn links_drafts_windows_and_the_format_have_their_own_events() {
    use reply_probe::{change_event, Change, MessageFormat};

    let link = "mailto:ada@example.com?body=%C3%BC";
    for (change, class, kind) in [
        (Change::MailTo(link), b"emal", b"emto"),
        (Change::OpenLink(link), b"GURL", b"GURL"),
    ] {
        let event = change_event(PID, change).unwrap();
        assert_event(&event, class, kind);
        assert_eq!(direct_object(&event).as_text().as_deref(), Some(link));
    }

    let save = change_event(PID, Change::Save(SECOND)).unwrap();
    assert_event(&save, b"core", b"save");
    assert_message(&direct_object(&save), SECOND);

    let close = change_event(PID, Change::CloseWindow(FIRST)).unwrap();
    assert_event(&close, b"core", b"clos");
    let window = direct_object(&close);
    let id = assert_selector(&window, b"cwin", b"ID  ");
    assert_eq!(id.as_i32(), Some(FIRST));
    assert_eq!(window.get(code(b"from")).unwrap().kind(), code(b"null"));
    // Without this, closing could ask the person or leave a draft.
    let saving = close.get(code(b"savo")).unwrap();
    assert_eq!(saving.as_code(code(b"enum")), Some(code(b"no  ")));

    for (format, word) in [
        (MessageFormat::Plain, b"dmpt"),
        (MessageFormat::Rich, b"dmrt"),
    ] {
        let set = change_event(PID, Change::DefaultFormat(format)).unwrap();
        assert_event(&set, b"core", b"setd");
        let setting = assert_property(&direct_object(&set), b"demf");
        assert_eq!(setting.kind(), code(b"null"));
        let value = set.get(code(b"data")).unwrap();
        assert_eq!(value.as_code(code(b"enum")), Some(code(word)));
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn the_choice_of_a_signature_and_a_messages_own_have_their_events() {
    use reply_probe::{change_event, reading_event, Change, OutgoingField, Reading};

    let set = change_event(PID, Change::SelectedSignature("randomly")).unwrap();
    assert_event(&set, b"core", b"setd");
    let setting = assert_property(&direct_object(&set), b"sesi");
    assert_eq!(setting.kind(), code(b"null"));
    let value = set.get(code(b"data")).unwrap();
    assert_eq!(value.as_text().as_deref(), Some("randomly"));

    let names = reading_event(PID, Reading::EverySignature).unwrap();
    let every = assert_property(&direct_object(&names), b"pnam");
    assert_eq!(assert_all(&every, b"situ").kind(), code(b"null"));
    let named = Reading::Outgoing(SECOND, OutgoingField::Signature);
    let named = reading_event(PID, named).unwrap();
    let signature = assert_property(&direct_object(&named), b"pnam");
    assert_message(&assert_property(&signature, b"tnrg"), SECOND);
}

#[cfg(feature = "desk-probe")]
#[test]
fn readings_around_a_reply_name_what_they_read() {
    use reply_probe::{
        reading_event, Mailbox, OriginalField, OutgoingField, Reading, ServerField, WindowField,
    };

    let ask = |reading| {
        let event = reading_event(PID, reading).unwrap();
        assert_event(&event, b"core", b"getd");
        direct_object(&event)
    };
    for (field, name) in [(ServerField::Host, b"host"), (ServerField::Port, b"port")] {
        let server = assert_property(&ask(Reading::DeliveryServer("account-id", field)), name);
        let account = assert_property(&server, b"dact");
        let id = assert_selector(&account, b"mact", b"ID  ").as_text();
        assert_eq!(id.as_deref(), Some("account-id"));
        let every = assert_property(&ask(Reading::EveryDeliveryServer(field)), name);
        assert_eq!(assert_all(&every, b"dact").kind(), code(b"null"));
    }
    let titles = assert_property(&ask(Reading::EveryWindow(WindowField::Title)), b"pnam");
    assert_eq!(assert_all(&titles, b"cwin").kind(), code(b"null"));
    let ids = assert_property(&ask(Reading::EveryOutgoingId), b"ID  ");
    assert_eq!(assert_all(&ids, b"bcke").kind(), code(b"null"));
    for (field, class) in [
        (OutgoingField::To, b"trcp"),
        (OutgoingField::Cc, b"crcp"),
        (OutgoingField::Bcc, b"brcp"),
    ] {
        let addresses = assert_property(&ask(Reading::Outgoing(SECOND, field)), b"radd");
        assert_message(&assert_all(&addresses, class), SECOND);
    }
    let everything = ask(Reading::Outgoing(SECOND, OutgoingField::Everything));
    assert_message(&assert_property(&everything, b"pALL"), SECOND);
    let answered = ask(Reading::Original(FIRST, OriginalField::WasRepliedTo));
    let original = assert_property(&answered, b"isrp");
    assert_eq!(
        assert_selector(&original, b"mssg", b"ID  ").as_i32(),
        Some(FIRST)
    );
    for (mailbox, name) in [(Mailbox::Sent, b"stmb"), (Mailbox::Outbox, b"oumb")] {
        let ids = assert_property(&ask(Reading::MessageIds(mailbox)), b"meid");
        assert_mailbox_mails(&ids, name);
        let count = reading_event(PID, Reading::MailCount(mailbox)).unwrap();
        assert_event(&count, b"core", b"cnte");
        assert_property(&direct_object(&count), name);
    }
}

#[cfg(feature = "desk-probe")]
#[test]
fn a_reply_keeps_its_error_text_its_object_and_its_record() {
    use reply_probe::reply_value;

    let reply = |entries: &[(&[u8; 4], Desc)]| {
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        for (key, value) in entries {
            reply.put(code(key), value).unwrap();
        }
        reply_value(&reply)
    };
    let integer = |n: i32| Desc::data(code(b"long"), &n.to_ne_bytes()).unwrap();
    assert!(matches!(reply(&[]), Ok(None)));

    let failure = reply(&[
        (b"errn", integer(-10000)),
        (b"errs", Desc::text("Mail got an error").unwrap()),
        (b"----", integer(1)),
    ]);
    let failure = failure.err().unwrap();
    assert_eq!(failure.error, MailError::Reply(-10000));
    assert_eq!(failure.text.as_deref(), Some("Mail got an error"));

    let object = reply(&[(b"----", wire::message(FIRST).unwrap())]);
    let object = object.ok().unwrap().unwrap();
    assert_eq!(&object.kind, b"obj ");
    let [want, form, key, container] = &object.items[..] else {
        panic!("an object specifier has four parts");
    };
    assert_eq!(want.bytes, code(b"bcke").to_ne_bytes());
    assert_eq!(form.bytes, code(b"ID  ").to_ne_bytes());
    assert_eq!(
        (&key.kind, &key.bytes[..]),
        (b"long", &FIRST.to_ne_bytes()[..])
    );
    assert_eq!(&container.kind, b"null");

    let mut record = Desc::record().unwrap();
    record
        .put(code(b"subj"), &Desc::text("Re: Invoice").unwrap())
        .unwrap();
    record
        .put(code(b"pvis"), &Desc::boolean(false).unwrap())
        .unwrap();
    let record = reply(&[(b"----", record)]).ok().unwrap().unwrap();
    assert_eq!(&record.kind, b"reco");
    let keys: Vec<_> = record.items.iter().map(|entry| &entry.kind).collect();
    assert_eq!(keys, [b"subj", b"pvis"]);
    assert_eq!(record.items[0].items[0].bytes, b"Re: Invoice");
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
fn a_question_about_every_signature_is_answered_with_none_when_there_is_none() {
    use wire::texts_of_every as texts;
    assert_eq!(texts(Err(MailError::ObjectGone)), Ok(Vec::new()));
    for error in [MailError::Reply(-1712), MailError::BadReply] {
        assert_eq!(texts(Err(error)), Err(error));
    }
    let reply_with = |value: Desc| {
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        reply.put(code(b"----"), &value).unwrap();
        reply
    };
    let work = || Desc::text("Work").unwrap();
    let names = Desc::list(&[work(), work()]).unwrap();
    assert_eq!(texts(Ok(reply_with(names))), Ok(vec!["Work".to_owned(); 2]));
    assert_eq!(texts(Ok(reply_with(work()))), Err(MailError::BadReply));
}

#[test]
fn added_recipients_count_as_read_only_with_an_address_for_each_one() {
    // What a list that came back from Mail becomes, as in the read-back.
    let read = |items: &[Desc]| {
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        reply
            .put(code(b"----"), &Desc::list(items).unwrap())
            .unwrap();
        wire::text_list(&direct(&reply).unwrap()).ok_or(MailError::BadReply)
    };
    let me = || Desc::text("me@example.com").unwrap();
    let missing = || Desc::tagged(code(b"type"), code(b"msng")).unwrap();
    let mine = "me@example.com".to_owned();
    assert_eq!(added(1, read(&[me()])), Ok(Some(vec![mine.clone()])));
    assert_eq!(added(2, read(&[me(), me()])), Ok(Some(vec![mine; 2])));
    // Another number than was counted, or one without an address.
    for (count, items) in [
        (1, vec![]),
        (1, vec![me(), me()]),
        (2, vec![me()]),
        (1, vec![missing()]),
        (2, vec![me(), missing()]),
    ] {
        assert_eq!(added(count, read(&items)), Ok(None), "{count}");
    }
    // Mail answered with an error about the recipients.
    for error in [MailError::ObjectGone, MailError::Reply(-1700)] {
        assert_eq!(added(1, Err(error)), Ok(None));
    }
    // These say nothing about the recipients, so the call ends as it does when
    // any other question about the message fails.
    for error in [
        MailError::Transport(-1712),
        MailError::Reply(-1743),
        MailError::Expired,
        MailError::IdentityChanged,
    ] {
        assert_eq!(added(1, Err(error)), Err(error));
    }
}

#[test]
fn drafts_are_asked_for_by_number_in_the_drafts_of_all_accounts() {
    let numbers = drafts::numbers_event(PID).unwrap();
    assert_event(&numbers, b"core", b"getd");
    let every = assert_property(&direct_object(&numbers), b"ID  ");
    let mailbox = assert_all(&every, b"mssg");
    assert_eq!(assert_property(&mailbox, b"drmb").kind(), code(b"null"));

    let content = drafts::content_event(PID, FIRST).unwrap();
    assert_event(&content, b"core", b"getd");
    let plain = content.get(code(b"rtyp")).unwrap();
    assert_eq!(plain.as_code(code(b"type")), Some(code(b"utxt")));
    let subject = drafts::subject_event(PID, FIRST).unwrap();
    assert_event(&subject, b"core", b"getd");
    let recipients = drafts::recipients_event(PID, FIRST).unwrap();
    assert_event(&recipients, b"core", b"getd");
    let every = assert_property(&direct_object(&recipients), b"radd");
    for draft in [
        assert_property(&direct_object(&content), b"ctnt"),
        assert_property(&direct_object(&subject), b"subj"),
        assert_all(&every, b"trcp"),
    ] {
        let number = assert_selector(&draft, b"mssg", b"ID  ");
        assert_eq!(number.as_i32(), Some(FIRST));
        let mailbox = draft.get(code(b"from")).unwrap();
        assert_eq!(assert_property(&mailbox, b"drmb").kind(), code(b"null"));
    }
}

#[test]
fn a_list_of_drafts_counts_only_when_every_number_in_it_can_be_read() {
    use wire::numbers_of_every as numbers;
    assert_eq!(numbers(Err(MailError::ObjectGone)), Ok(Vec::new()));
    for error in [MailError::Reply(-1712), MailError::BadReply] {
        assert_eq!(numbers(Err(error)), Err(error));
    }
    let reply_with = |value: Desc| {
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        reply.put(code(b"----"), &value).unwrap();
        reply
    };
    let integer = |n: i32| Desc::data(code(b"long"), &n.to_ne_bytes()).unwrap();
    let text = || Desc::text("59").unwrap();
    let list = |items: &[Desc]| reply_with(Desc::list(items).unwrap());
    assert_eq!(numbers(Ok(list(&[]))), Ok(vec![]));
    let two = list(&[integer(FIRST), integer(SECOND)]);
    assert_eq!(numbers(Ok(two)), Ok(vec![FIRST, SECOND]));
    let bad = list(&[integer(FIRST), text()]);
    assert_eq!(numbers(Ok(bad)), Err(MailError::BadReply));
    assert_eq!(numbers(Ok(reply_with(text()))), Err(MailError::BadReply));
}

#[test]
fn a_message_without_a_signature_has_nothing_and_not_an_error() {
    let nothing = [
        Desc::tagged(code(b"type"), code(b"msng")).unwrap(),
        Desc::data(code(b"null"), &[]).unwrap(),
    ];
    for value in nothing {
        // The value comes back from Mail inside a reply.
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        reply.put(code(b"----"), &value).unwrap();
        let read = direct(&reply).unwrap();
        assert_eq!(wire::text_or_nothing(&read), Some(None));
    }
    let named = Desc::text("Work").unwrap();
    assert_eq!(wire::text_or_nothing(&named), Some(Some("Work".into())));
    for other in [
        Desc::tagged(code(b"type"), code(b"situ")).unwrap(),
        Desc::boolean(false).unwrap(),
    ] {
        assert_eq!(wire::text_or_nothing(&other), None);
    }
}

#[test]
fn timeouts_round_down_to_whole_ticks() {
    assert!(Ticks::within(Duration::ZERO).is_none());
    assert!(Ticks::within(Duration::from_millis(16)).is_none());
    assert_eq!(Ticks::within(Duration::from_millis(33)).unwrap().count(), 1);
    assert_eq!(Ticks::within(SAVE_TIMEOUT).unwrap().count(), 36);
    assert_eq!(Ticks::within(EVENT_TIMEOUT).unwrap().count(), 60);
}

#[test]
fn stale_handles_and_exhausted_windows_do_not_reach_the_issue_notification() {
    // Stale or closed handles and an exhausted window need no process lookup or event.
    let mail = MailProcess {
        pid: PID,
        started: 12,
        may_ask: true,
    };
    let mut stale = OutgoingMessage {
        process: MailProcess {
            pid: PID,
            started: 11,
            may_ask: true,
        },
        id: FIRST,
        is_reply: false,
        gone: false,
    };
    let mut gone = OutgoingMessage {
        process: mail,
        id: SECOND,
        is_reply: false,
        gone: true,
    };
    let mut expired = OutgoingMessage {
        process: mail,
        id: FIRST,
        is_reply: false,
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
        event.send(ticks, true, hook),
        Err(MailError::EventsClosed)
    ));
}

fn assert_inbox(object: &Desc, place: i32) {
    let position = assert_selector(object, b"mbxp", b"indx");
    assert_eq!(position.as_i32(), Some(place));
    let unified = object.get(code(b"from")).unwrap();
    let root = assert_property(&unified, b"inmb");
    assert_eq!(root.kind(), code(b"null"));
}

#[test]
fn received_mail_is_asked_for_by_inbox_and_number_only() {
    use inbox::{accounts_event, every_event, received_event, ReceivedField::*};

    let accounts = accounts_event(PID).unwrap();
    assert_event(&accounts, b"core", b"getd");
    let account = assert_property(&direct_object(&accounts), b"ID  ");
    let inboxes = assert_property(&account, b"mact");
    let unified = assert_all(&inboxes, b"mbxp");
    assert_property(&unified, b"inmb");

    for (property, name) in [(ID, b"ID  "), (RECEIVED, b"rdrc")] {
        let event = every_event(PID, 2, property).unwrap();
        assert_event(&event, b"core", b"getd");
        let mails = assert_property(&direct_object(&event), name);
        assert_inbox(&assert_all(&mails, b"mssg"), 2);
    }

    for (field, name, of) in [
        (MessageId, b"meid", None),
        (Junk, b"isjk", None),
        (Sender, b"sndr", None),
        (Subject, b"subj", None),
        (Read, b"isrd", None),
        (Size, b"msze", None),
        (Source, b"raso", None),
        (Content, b"ctnt", None),
        (Headers, b"alhe", None),
        (WasRepliedTo, b"isrp", None),
        (ToAddresses, b"radd", Some(b"trcp")),
        (ToNames, b"pnam", Some(b"trcp")),
        (CcAddresses, b"radd", Some(b"crcp")),
        (CcNames, b"pnam", Some(b"crcp")),
        (AttachmentNames, b"pnam", Some(b"attc")),
    ] {
        let event = received_event(PID, 1, FIRST, field).unwrap();
        assert_event(&event, b"core", b"getd");
        let mut mail = assert_property(&direct_object(&event), name);
        if let Some(class) = of {
            mail = assert_all(&mail, class);
        }
        let number = assert_selector(&mail, b"mssg", b"ID  ");
        assert_eq!(number.as_i32(), Some(FIRST));
        assert_inbox(&mail.get(code(b"from")).unwrap(), 1);
        let plain = event.get(code(b"rtyp"));
        assert_eq!(plain.is_ok(), field == Content);
    }
}

#[test]
fn a_reply_names_the_mail_by_its_number_and_opens_no_window_and_answers_only_the_sender() {
    let event = inbox::reply_event(PID, FIRST).unwrap();
    assert_event(&event, b"emal", b"rpms");
    let mail = direct_object(&event);
    let number = assert_selector(&mail, b"mssg", b"ID  ");
    assert_eq!(number.as_i32(), Some(FIRST));
    let unified = assert_property(&mail.get(code(b"from")).unwrap(), b"inmb");
    assert_eq!(unified.kind(), code(b"null"));
    for option in [b"ropw", b"rpal"] {
        assert_eq!(event.get(code(option)).unwrap().as_bool(), Some(false));
    }
}

#[test]
fn an_accounts_server_and_the_setting_for_quotes_are_plain_reads() {
    let server = inbox::server_event(PID, "account-id").unwrap();
    assert_event(&server, b"core", b"getd");
    let account = assert_property(&direct_object(&server), b"host");
    let id = assert_selector(&account, b"mact", b"ID  ");
    assert_eq!(id.as_text().as_deref(), Some("account-id"));

    let quotes = inbox::quotes_event(PID).unwrap();
    assert_event(&quotes, b"core", b"getd");
    let application = assert_property(&direct_object(&quotes), b"inom");
    assert_eq!(application.kind(), code(b"null"));
}

#[test]
fn received_values_keep_missing_ones_apart_from_unreadable_ones() {
    use inbox::{value, ReceivedField::*, ReceivedValue};

    let missing = || Desc::tagged(code(b"type"), code(b"msng")).unwrap();
    let names = Desc::list(&[Desc::text("Ada").unwrap(), missing()]).unwrap();
    let Some(ReceivedValue::Texts(found)) = value(&names, ToNames) else {
        panic!("a list of names")
    };
    assert_eq!(found, [Some("Ada".to_owned()), None]);
    let none = Desc::list(&[]).unwrap();
    assert!(matches!(value(&none, ToNames), Some(ReceivedValue::Texts(found)) if found.is_empty()));
    assert!(matches!(
        value(&missing(), Subject),
        Some(ReceivedValue::Text(None))
    ));
    // Longer than the texts of a Mail command may be.
    let long = Desc::text(&"x".repeat(600 * 1024)).unwrap();
    assert!(matches!(
        value(&long, Source),
        Some(ReceivedValue::Text(Some(_)))
    ));
    let flag = Desc::boolean(true).unwrap();
    for field in [Junk, WasRepliedTo] {
        assert!(matches!(
            value(&flag, field),
            Some(ReceivedValue::Flag(true))
        ));
    }
    for (reply, field) in [
        (&flag, Subject),
        (&names, Subject),
        (&missing(), Junk),
        (&flag, ToNames),
        (
            &Desc::list(&[Desc::boolean(true).unwrap()]).unwrap(),
            ToNames,
        ),
    ] {
        assert!(value(reply, field).is_none(), "{field:?}");
    }
}

#[test]
fn dates_come_back_as_the_same_second() {
    // Summer and winter, and a time before 1970.
    for second in [1_798_000_000, 1_782_000_000, 1, -86_400] {
        let date = Desc::date_of_unix_second(second).unwrap();
        assert_eq!(date.as_unix_second(), Some(second));
    }
    assert_eq!(Desc::boolean(true).unwrap().as_unix_second(), None);
}

/// Mail's answer about an inbox has one entry for each mail in it. Reading the
/// entries must stay far below the few seconds that a check for new mail has.
#[test]
fn a_list_of_many_mails_is_read_in_a_moment() {
    let number = |number: i32| Desc::data(code(b"long"), &number.to_ne_bytes()).unwrap();
    let list = Desc::list(&(0..30_000).map(number).collect::<Vec<_>>()).unwrap();
    let started = Instant::now();
    let numbers: Option<Vec<i32>> = list.items().unwrap().map(|item| item?.as_i32()).collect();
    assert_eq!(numbers.unwrap().len(), 30_000);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_test_build_cannot_read_or_ask_for_the_permission() {
    open_events_for_module();
    let mail = MailProcess {
        pid: std::process::id() as i32,
        started: 0,
        may_ask: true,
    };
    assert_eq!(mail.permission(), Err(MailError::EventsClosed));
    assert_eq!(mail.ask_permission(), Err(MailError::EventsClosed));
}

#[test]
fn only_work_that_nobody_waits_for_forbids_macos_to_ask_the_person() {
    // The values of kAEWaitReply, kAENeverInteract, kAEDontReconnect and
    // kAEDontRecord, and of kAEDoNotPromptForUserConsent.
    assert_eq!(native::send_mode(true), 0x1093);
    assert_eq!(native::send_mode(false), 0x2_1093);
    let mail = MailProcess {
        pid: PID,
        started: 12,
        may_ask: true,
    };
    assert!(!mail.never_asking().may_ask);
}

/// The process that was checked gets the quit event, and the event says nothing
/// about unsaved text, so Mail keeps it or asks the person.
#[test]
fn a_restart_asks_only_the_checked_process_and_never_says_how_to_save() {
    let quit = restart::quit_event(PID).unwrap();
    assert_event(&quit, b"aevt", b"quit");
    assert!(matches!(quit.get(code(b"savo")), Err(native::NOT_FOUND)));
    assert!(matches!(quit.get(code(b"----")), Err(native::NOT_FOUND)));
    // kAEWaitReply, kAECanInteract, kAEDontReconnect, kAEDontRecord and
    // kAEDoNotPromptForUserConsent. Without kAECanSwitchLayer (0x40).
    assert_eq!(native::SendMode::QUIT.0, 0x2_10a3);

    // `id of every window` and `id of window of every message viewer`
    let windows = restart::window_ids(PID).unwrap();
    let main = restart::viewer_window_ids(PID).unwrap();
    for ids in [&windows, &main] {
        assert_event(ids, b"core", b"getd");
    }
    let every = assert_property(&direct_object(&windows), b"ID  ");
    assert_eq!(assert_all(&every, b"cwin").kind(), code(b"null"));
    let of_viewers = assert_property(&direct_object(&main), b"ID  ");
    let viewers = assert_property(&of_viewers, b"cwin");
    assert_eq!(assert_all(&viewers, b"mvwr").kind(), code(b"null"));

    let windows = restart::window_count(PID).unwrap();
    assert_eq!(direct_object(&windows).kind(), code(b"null"));
    let mails = restart::outbox_count(PID).unwrap();
    let outbox = assert_property(&direct_object(&mails), b"oumb");
    assert_eq!(outbox.kind(), code(b"null"));
    for (count, class) in [(windows, b"cwin"), (mails, b"mssg")] {
        assert_event(&count, b"core", b"cnte");
        assert_eq!(
            count.get(code(b"kocl")).unwrap().as_code(code(b"type")),
            Some(code(class))
        );
    }
}

/// An error of Mail stays apart from an empty list, and one item that is no
/// number spoils the whole answer.
#[test]
fn the_ids_of_windows_are_all_numbers_or_not_read() {
    let number = |id: i32| Desc::data(native::INTEGER, &id.to_ne_bytes()).unwrap();
    let missing = || Desc::tagged(code(b"type"), code(b"msng")).unwrap();
    let ids = |items: &[Desc]| {
        let mut reply = Desc::event(PID, code(b"aevt"), code(b"ansr")).unwrap();
        reply
            .put(code(b"----"), &Desc::list(items).unwrap())
            .unwrap();
        restart::ids(Ok(reply))
    };
    assert_eq!(ids(&[number(4), number(7)]), Ok(Some(vec![4, 7])));
    assert_eq!(ids(&[]), Ok(Some(Vec::new())));
    assert_eq!(restart::ids(Err(MailError::ObjectGone)), Ok(None));
    assert_eq!(ids(&[number(4), missing()]), Err(MailError::BadReply));
    let other = Err(MailError::Reply(-1700));
    assert_eq!(restart::ids(other), Err(MailError::Reply(-1700)));
}

#[test]
fn a_process_that_is_not_the_checked_mail_is_never_asked_to_quit() {
    // This process isn't Mail, so nothing is sent to it.
    let other = MailProcess {
        pid: std::process::id() as i32,
        started: 0,
        may_ask: true,
    };
    assert_eq!(
        other.quit(Duration::from_secs(1)),
        Err(MailError::IdentityChanged)
    );
    assert_eq!(other.app(), None);
    // An app with another signature isn't opened.
    let textedit = std::path::Path::new("/System/Applications/TextEdit.app");
    assert!(!open_in_background(textedit, Duration::ZERO));
}
