use super::*;
use crate::apple_events::native::TYPE;

const FIRST: &str = "fixture-account-a";
const SECOND: &str = "fixture-account-b";
const FIELDS: [Code; 5] = [
    wire::NAME,
    wire::ENABLED,
    wire::ADDRESSES,
    SERVER_NAME,
    ACCOUNT_TYPE,
];

fn missing() -> Desc {
    Desc::data(TYPE, &code(b"msng").to_ne_bytes()).unwrap()
}

fn text_list(values: &[&str]) -> Desc {
    let items: Vec<_> = values
        .iter()
        .map(|text| Desc::text(text).unwrap())
        .collect();
    Desc::list(&items).unwrap()
}

fn enumeration(value: &[u8; 4]) -> Desc {
    Desc::data(ENUM, &code(value).to_ne_bytes()).unwrap()
}

fn supplied(id: Option<&str>, field: Code) -> Desc {
    if id.is_none() {
        assert_eq!(field, wire::ID);
        return text_list(&[FIRST, SECOND]);
    }
    assert!(matches!(id, Some(FIRST | SECOND)));
    match field {
        wire::NAME => Desc::text("Fixture Mail").unwrap(),
        wire::ENABLED => Desc::boolean(true).unwrap(),
        wire::ADDRESSES => text_list(&["fixture@example.org"]),
        SERVER_NAME => Desc::text("mail.example.org").unwrap(),
        field if field == code(b"atyp") => enumeration(b"etim"),
        _ => panic!("a property outside the account settings was requested"),
    }
}

fn with_property(field: Code, reply: Result<Desc, MailError>) -> AssignedAccountInventory {
    let mut reply = Some(reply);
    let result = inventory(|id, requested| {
        if id == Some(FIRST) && requested == field {
            reply.take().expect("property read once per account")
        } else {
            Ok(supplied(id, requested))
        }
    })
    .expect("inventory returned");
    assert!(reply.is_none(), "the supplied answer was used");
    result
}

fn unreadable(account: &AssignedAccount) -> [bool; 5] {
    [
        account.name.is_unreadable(),
        account.enabled.is_unreadable(),
        account.addresses.is_unreadable(),
        account.incoming_server.is_unreadable(),
        account.kind.is_unreadable(),
    ]
}

fn assert_one_unreadable(inventory: AssignedAccountInventory, field: Code) {
    assert!(inventory.incomplete);
    assert_eq!(inventory.accounts.len(), 2);
    assert_eq!(
        unreadable(&inventory.accounts[0]),
        FIELDS.map(|f| f == field)
    );
    assert_eq!(unreadable(&inventory.accounts[1]), [false; 5]);
}

#[test]
fn each_property_is_read_by_id_between_the_two_id_lists() {
    let mut reads = Vec::new();
    let reading = inventory(|id, field| {
        reads.push((id.map(str::to_owned), field));
        Ok(supplied(id, field))
    })
    .expect("complete read");
    let mut expected = vec![(None, wire::ID)];
    for id in [FIRST, SECOND] {
        expected.extend(FIELDS.map(|field| (Some(id.to_owned()), field)));
    }
    expected.push((None, wire::ID));
    assert_eq!(reads, expected);
    assert!(!reading.incomplete);
    let [first, second] = &reading.accounts[..] else {
        panic!("expected both accounts");
    };
    assert_eq!(first.id, FIRST);
    assert_eq!(second.id, SECOND);
    assert!(matches!(&first.name, AccountProperty::Value(name) if name == "Fixture Mail"));
    assert!(matches!(first.enabled, AccountProperty::Value(true)));
    assert!(
        matches!(&first.addresses, AccountProperty::Value(addresses) if addresses == &["fixture@example.org"])
    );
    assert!(
        matches!(&first.incoming_server, AccountProperty::Value(Some(server)) if server == "mail.example.org")
    );
    assert!(matches!(
        first.kind,
        AccountProperty::Value(AccountKind::Imap)
    ));
}

#[test]
fn account_type_uses_the_mail_enumeration() {
    for (code, expected) in [
        (b"etim", AccountKind::Imap),
        (b"etpo", AccountKind::Pop),
        (b"etit", AccountKind::ICloud),
        (b"etsm", AccountKind::Smtp),
        (b"etun", AccountKind::Unknown),
        (b"extn", AccountKind::Other),
    ] {
        let inventory = with_property(ACCOUNT_TYPE, Ok(enumeration(code)));
        assert!(!inventory.incomplete);
        assert!(
            matches!(inventory.accounts[0].kind, AccountProperty::Value(kind) if kind == expected)
        );
    }
    assert_one_unreadable(
        with_property(ACCOUNT_TYPE, Ok(Desc::text("etim").unwrap())),
        ACCOUNT_TYPE,
    );
}

#[test]
fn property_reply_errors_are_local_to_that_property_and_account() {
    for field in FIELDS {
        for error in [
            MailError::BadReply,
            MailError::ObjectGone,
            MailError::Reply(-1708),
        ] {
            assert_one_unreadable(with_property(field, Err(error)), field);
        }
    }
}

#[test]
fn a_missing_server_and_an_empty_address_list_are_readable() {
    let inventory = with_property(SERVER_NAME, Ok(missing()));
    assert!(!inventory.incomplete);
    assert!(matches!(
        inventory.accounts[0].incoming_server,
        AccountProperty::Value(None)
    ));

    let inventory = with_property(wire::ADDRESSES, Ok(text_list(&[])));
    assert!(!inventory.incomplete);
    assert!(
        matches!(&inventory.accounts[0].addresses, AccountProperty::Value(addresses) if addresses.is_empty())
    );
}

#[test]
fn missing_properties_blank_labels_and_missing_or_blank_address_entries_are_unreadable() {
    for field in [wire::NAME, wire::ENABLED, wire::ADDRESSES, ACCOUNT_TYPE] {
        assert_one_unreadable(with_property(field, Ok(missing())), field);
    }
    for blank in ["", " \t "] {
        let label = Desc::text(blank).unwrap();
        assert_one_unreadable(with_property(wire::NAME, Ok(label)), wire::NAME);
        assert_one_unreadable(
            with_property(
                wire::ADDRESSES,
                Ok(text_list(&["fixture@example.org", blank])),
            ),
            wire::ADDRESSES,
        );
    }
    let addresses = Desc::list(&[Desc::text("fixture@example.org").unwrap(), missing()]).unwrap();
    assert_one_unreadable(
        with_property(wire::ADDRESSES, Ok(addresses)),
        wire::ADDRESSES,
    );
}

const FATAL: [(MailError, AssignedAccountsError); 13] = [
    (MailError::Expired, AssignedAccountsError::Deadline),
    (MailError::Reply(-1712), AssignedAccountsError::Deadline),
    (MailError::Transport(-1712), AssignedAccountsError::Deadline),
    (MailError::Reply(-1743), AssignedAccountsError::Permission),
    (MailError::Reply(-1744), AssignedAccountsError::Permission),
    (
        MailError::Transport(-1743),
        AssignedAccountsError::Permission,
    ),
    (
        MailError::Transport(-1744),
        AssignedAccountsError::Permission,
    ),
    (MailError::NotRunning, AssignedAccountsError::NotRunning),
    (
        MailError::IdentityChanged,
        AssignedAccountsError::IdentityChanged,
    ),
    (MailError::Transport(-600), AssignedAccountsError::Failed),
    (MailError::BuildFailed, AssignedAccountsError::Failed),
    (MailError::IssueRefused, AssignedAccountsError::Failed),
    (MailError::EventsClosed, AssignedAccountsError::Failed),
];

#[test]
fn a_fatal_property_answer_fails_the_whole_call_without_further_reads() {
    for (error, expected) in FATAL {
        for failed_field in FIELDS {
            let mut failed = false;
            let result = inventory(|id, field| {
                assert!(!failed, "no more reads after a fatal result");
                if id == Some(FIRST) && field == failed_field {
                    failed = true;
                    Err(error)
                } else {
                    Ok(supplied(id, field))
                }
            });
            assert_eq!(result.err(), Some(expected), "{error:?}");
        }
    }
}

fn with_ids(
    at: usize,
    reply: Result<Desc, MailError>,
) -> Result<AssignedAccountInventory, AssignedAccountsError> {
    let mut reply = Some(reply);
    let mut id_reads = 0;
    let result = inventory(|id, field| {
        if id.is_none() {
            assert_eq!(field, wire::ID);
            id_reads += 1;
            if id_reads == at {
                return reply.take().expect("only one substitution");
            }
        } else {
            assert!(id_reads < at, "no properties after the substituted list");
        }
        Ok(supplied(id, field))
    });
    assert_eq!(id_reads, at);
    assert!(reply.is_none());
    result
}

#[test]
fn any_id_list_error_fails_the_whole_call_at_either_end() {
    for at in [1, 2] {
        let otherwise_local = [
            MailError::BadReply,
            MailError::ObjectGone,
            MailError::Reply(-1708),
        ];
        for (error, expected) in FATAL
            .into_iter()
            .chain(otherwise_local.map(|e| (e, AssignedAccountsError::Failed)))
        {
            assert_eq!(
                with_ids(at, Err(error)).err(),
                Some(expected),
                "{error:?} at read {at}"
            );
        }
    }
}

#[test]
fn malformed_ids_fail_at_either_end_even_beside_a_valid_id() {
    for at in [1, 2] {
        for reply in [
            missing(),
            text_list(&[""]),
            text_list(&[FIRST, ""]),
            text_list(&[FIRST, FIRST]),
            Desc::list(&[missing()]).unwrap(),
            Desc::list(&[Desc::text(FIRST).unwrap(), missing()]).unwrap(),
        ] {
            assert_eq!(
                with_ids(at, Ok(reply)).err(),
                Some(AssignedAccountsError::InvalidIds)
            );
        }
    }
}

#[test]
fn the_id_lists_must_agree_including_their_order() {
    for ids in [
        &[][..],
        &[FIRST],
        &[SECOND, FIRST],
        &[FIRST, "fixture-account-c"],
    ] {
        assert_eq!(
            with_ids(2, Ok(text_list(ids))).err(),
            Some(AssignedAccountsError::IdsChanged)
        );
    }
}

#[test]
fn two_empty_id_lists_give_a_complete_empty_inventory() {
    let mut calls = 0;
    let result = inventory(|id, field| {
        assert!(id.is_none());
        assert_eq!(field, wire::ID);
        calls += 1;
        Ok(text_list(&[]))
    })
    .expect("empty inventory returned");
    assert_eq!(calls, 2);
    assert!(!result.incomplete);
    assert!(result.accounts.is_empty());
}

// Inferring the marker fails if both implementations apply, which happens
// exactly when the data type implements the formatting trait.
macro_rules! assert_not_formatted {
    ($ty:ty, $format:path) => {
        const _: fn() = || {
            trait FormatMarker<A> {
                fn marker() {}
            }
            struct Formatted;
            impl<T: ?Sized> FormatMarker<()> for T {}
            impl<T: ?Sized + $format> FormatMarker<Formatted> for T {}
            let _ = <$ty as FormatMarker<_>>::marker;
        };
    };
}

assert_not_formatted!(AccountProperty<String>, std::fmt::Debug);
assert_not_formatted!(AccountProperty<String>, std::fmt::Display);
assert_not_formatted!(AssignedAccount, std::fmt::Debug);
assert_not_formatted!(AssignedAccount, std::fmt::Display);
assert_not_formatted!(AssignedAccountInventory, std::fmt::Debug);
assert_not_formatted!(AssignedAccountInventory, std::fmt::Display);

// Any new failure or payload must be handled here instead of becoming
// printable through an existing catch-all pattern.
const _: fn(AssignedAccountsError) = |error| match error {
    AssignedAccountsError::Deadline
    | AssignedAccountsError::Permission
    | AssignedAccountsError::NotRunning
    | AssignedAccountsError::IdentityChanged
    | AssignedAccountsError::InvalidIds
    | AssignedAccountsError::IdsChanged
    | AssignedAccountsError::Failed => (),
};
