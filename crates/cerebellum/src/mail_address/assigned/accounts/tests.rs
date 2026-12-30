use super::*;

mod picker;

const FIRST: &str = "fixture-account-a";
const SECOND: &str = "fixture-account-b";
const ADDRESS: &str = "bill.ing+orders@example.org";
const OTHER: &str = "other@example.org";
const HOST: &str = "mail.example.org";

fn configured(addresses: &[&str]) -> Property<Vec<Option<String>>> {
    Property::Value(
        addresses
            .iter()
            .map(|address| Some((*address).into()))
            .collect(),
    )
}

fn account(id: &str, name: &str, addresses: &[&str]) -> Account {
    Account {
        id: id.into(),
        name: Property::Value(name.into()),
        enabled: Property::Value(true),
        addresses: configured(addresses),
        incoming_server: Property::Value(Some(HOST.into())),
        kind: Property::Value(AccountKind::Imap),
    }
}

fn good() -> Account {
    account(FIRST, "Office", &[ADDRESS])
}

fn inventory(accounts: Vec<Account>) -> Inventory {
    Inventory::new(accounts, Loopback::default()).expect("valid fixture ids")
}

fn selected() -> Binding {
    inventory(vec![good()]).rows()[0]
        .select()
        .expect("eligible fixture")
}

fn with_server(account: &mut Account, server: Option<&str>) {
    account.incoming_server = Property::Value(server.map(str::to_owned));
}

fn assert_reason(account: Account, reason: RowReason) {
    let picker = inventory(vec![account]);
    for row in picker.rows() {
        assert_eq!(row.reason(), Some(reason));
        assert_eq!(
            row.select().err(),
            Some(SelectionError::Unavailable(reason))
        );
    }
    assert!(!picker.rows().is_empty());
}

#[test]
fn it_requires_a_supported_receiving_kind_without_guessing() {
    for kind in [AccountKind::Imap, AccountKind::Pop, AccountKind::ICloud] {
        let mut row = good();
        row.kind = Property::Value(kind);
        let picker = inventory(vec![row]);
        assert!(picker.rows()[0].select().is_ok());
    }
    for kind in [AccountKind::Smtp, AccountKind::Unknown, AccountKind::Other] {
        let mut row = good();
        row.kind = Property::Value(kind);
        assert_reason(row, RowReason::UnsupportedKind);
    }
    let mut row = good();
    row.kind = Property::Unreadable;
    assert_reason(row, RowReason::Unreadable);
}

#[test]
fn incoming_host_requires_dns_labels_with_length_and_root_dot_limits() {
    let label63 = "a".repeat(63);
    let label64 = "a".repeat(64);
    let long = format!("{label63}.{label63}.{label63}.{}", "b".repeat(60));
    assert_eq!(long.len(), 252);
    for server in [HOST, "F1.mail-test.EXAMPLE.org.", &format!("{long}.")] {
        let mut row = good();
        with_server(&mut row, Some(server));
        let picker = inventory(vec![row]);
        let bound = picker.rows()[0].select().expect("confirmed host");
        assert_eq!(bound.server(), server);
    }

    for server in [
        None,
        Some(""),
        Some("localhost"),
        Some("imap.LOCALHOST."),
        Some("mail"),
        Some("192.0.2.1"),
        Some("2001:db8::1"),
        Some("mail.example.org:993"),
        Some("mail_server.example.org"),
        Some("máil.example.org"),
        Some("mail.example.org.."),
        Some("mail..example.org"),
        Some("mail.example.123"),
        Some("-mail.example.org"),
        Some("mail-.example.org"),
        Some(" mail.example.org"),
        Some(&format!("{label64}.example.org")),
        Some(&format!("{long}b.")),
    ] {
        let mut row = good();
        with_server(&mut row, server);
        assert_reason(row, RowReason::NoConfirmedServer);
    }
}

#[test]
fn loopback_is_off_by_default_and_the_attended_allowance_is_exact() {
    let mut row = good();
    with_server(&mut row, Some("127.0.0.1"));
    assert_reason(row.clone(), RowReason::NoConfirmedServer);
    let picker = Inventory::new(vec![row.clone()], Loopback::AttendedFixture).unwrap();
    let binding = picker.rows()[0].select().expect("exact fixture host");
    assert_eq!(binding.server(), "127.0.0.1");
    let live = inventory(vec![row.clone()]);
    assert_eq!(
        live.recheck(&binding).err(),
        Some(SelectionError::Unavailable(RowReason::NoConfirmedServer))
    );

    row.enabled = Property::Value(false);
    let picker = Inventory::new(vec![row], Loopback::AttendedFixture).unwrap();
    assert_eq!(picker.rows()[0].reason(), Some(RowReason::Disabled));
    let mut row = account(FIRST, "Office", &[ADDRESS, "alias@gmail.com"]);
    with_server(&mut row, Some("127.0.0.1"));
    let picker = Inventory::new(vec![row], Loopback::AttendedFixture).unwrap();
    assert_eq!(picker.rows()[0].reason(), Some(RowReason::Google));

    for server in ["localhost", "::1", "127.0.0.2", "127.0.0.1."] {
        let mut row = good();
        with_server(&mut row, Some(server));
        let picker = Inventory::new(vec![row], Loopback::AttendedFixture).unwrap();
        assert_eq!(
            picker.rows()[0].reason(),
            Some(RowReason::NoConfirmedServer)
        );
    }
}

#[test]
fn any_google_address_or_host_refuses_the_whole_account() {
    for server in [
        "imap.gmail.com",
        "pop.gmail.com",
        "MAIL.GooGle.COM.",
        "googlemail.com",
    ] {
        let mut row = good();
        with_server(&mut row, Some(server));
        assert_reason(row, RowReason::Google);
    }
    for alias in [
        "alias@GMAIL.COM.",
        "alias@googlemail.com",
        "alias@google.com",
        "alias@sub.gmail.com",
    ] {
        let row = account(FIRST, "Office", &[ADDRESS, alias]);
        assert_reason(row, RowReason::Google);
        let added = inventory(vec![account(FIRST, "Office", &[ADDRESS, alias])]);
        assert_eq!(
            added.recheck(&selected()).err(),
            Some(SelectionError::Unavailable(RowReason::Google))
        );
    }
    for lookalike in ["notgmail.com", "gmail.com.example.org"] {
        let address = format!("alias@{lookalike}");
        let mut row = account(FIRST, "Office", &[ADDRESS, &address, "alias@single"]);
        with_server(&mut row, Some(lookalike));
        let picker = inventory(vec![row]);
        assert_eq!(picker.rows().len(), 3);
        assert!(picker.rows().iter().all(|row| row.select().is_ok()));
    }
}

#[test]
fn malformed_addresses_leave_the_other_account_usable() {
    for malformed in [
        "x@gmail.com..",
        "not an address",
        "x@mail_.example.org",
        "x@example.123",
        "*@example.org",
    ] {
        let bad = account(SECOND, "Orders", &[OTHER, malformed]);
        let picker = inventory(vec![good(), bad]);
        assert_eq!(picker.rows().len(), 3);
        assert!(picker.rows()[0].select().is_ok());
        assert!(picker.recheck(&selected()).is_ok());
        assert_eq!(picker.rows()[2].address(), Some(malformed));
        assert!(picker.rows()[1..]
            .iter()
            .all(|row| row.reason() == Some(RowReason::Unreadable)));
    }
}

#[test]
fn reasons_keep_the_first_problem_in_the_required_order() {
    let mut row = account(FIRST, "Office", &[ADDRESS, "x@gmail.com.."]);
    row.enabled = Property::Value(false);
    assert_reason(row, RowReason::Unreadable);

    let mut row = good();
    row.enabled = Property::Value(false);
    with_server(&mut row, None);
    assert_reason(row, RowReason::Disabled);

    let mut row = good();
    row.kind = Property::Value(AccountKind::Smtp);
    with_server(&mut row, None);
    assert_reason(row, RowReason::NoConfirmedServer);

    let mut row = good();
    row.kind = Property::Value(AccountKind::Smtp);
    with_server(&mut row, Some("imap.gmail.com"));
    assert_reason(row, RowReason::UnsupportedKind);

    let mut row = good();
    with_server(&mut row, Some("imap.gmail.com"));
    let picker = inventory(vec![row, account(SECOND, "Office", &[ADDRESS])]);
    assert_eq!(picker.rows()[0].reason(), Some(RowReason::Google));
    assert_eq!(picker.rows()[1].reason(), Some(RowReason::Ambiguous));
}

#[test]
fn picker_keeps_dots_tags_and_first_spelling_and_deduplicates_only_per_account() {
    let addresses = [
        ADDRESS,
        "BILL.ING+ORDERS@EXAMPLE.ORG",
        "billing+orders@example.org",
        "bill.ing@example.org",
        ADDRESS,
    ];
    let picker = inventory(vec![
        account(FIRST, "Office", &addresses),
        account(SECOND, "Orders", &[ADDRESS]),
    ]);
    assert_eq!(
        picker.rows().iter().map(Row::address).collect::<Vec<_>>(),
        vec![
            Some(ADDRESS),
            Some(addresses[2]),
            Some(addresses[3]),
            Some(ADDRESS)
        ]
    );
    for (row, id) in picker.rows().iter().zip([FIRST, FIRST, FIRST, SECOND]) {
        let binding = row.select().expect("distinct account or address");
        assert_eq!(binding.account_id(), id);
        assert_eq!(binding.address(), row.address().unwrap());
    }
}

#[test]
fn picker_reports_collisions_by_visible_label_including_disabled_accounts() {
    let first = account(FIRST, "Office Mail", &[ADDRESS]);
    let second = account(
        SECOND,
        "  oFFICE\t Mail  ",
        &["BILL.ING+ORDERS@EXAMPLE.ORG"],
    );
    let picker = inventory(vec![first.clone(), second.clone()]);
    for (row, id) in picker.rows().iter().zip([FIRST, SECOND]) {
        assert_eq!(row.account_id(), id);
        assert_eq!(row.reason(), Some(RowReason::Ambiguous));
        let names = row.ambiguous_names().expect("collision names");
        assert_eq!(names.len(), 2);
        assert_eq!(names, ["Office Mail", "  oFFICE\t Mail  "]);
        assert_eq!(
            row.select().err(),
            Some(SelectionError::Unavailable(RowReason::Ambiguous))
        );
    }

    let mut disabled = second;
    disabled.enabled = Property::Value(false);
    let picker = inventory(vec![first.clone(), disabled.clone()]);
    assert_eq!(picker.rows()[0].reason(), Some(RowReason::Ambiguous));
    assert_eq!(picker.rows()[0].ambiguous_names().map(<[_]>::len), Some(2));
    assert_eq!(picker.rows()[1].reason(), Some(RowReason::Disabled));
    assert!(picker.rows()[1].ambiguous_names().is_none());

    disabled.name = Property::Value("Orders".into());
    let picker = inventory(vec![first, disabled]);
    assert!(picker.rows()[0].select().is_ok());
    assert_eq!(picker.rows()[1].reason(), Some(RowReason::Disabled));
}

#[test]
fn recheck_never_redirects_and_recovers_after_a_label_collision_clears() {
    let binding = selected();
    let colliding = account(SECOND, "Office", &[ADDRESS]);
    let picker = inventory(vec![colliding.clone(), good()]);
    assert_eq!(
        picker.recheck(&binding).err(),
        Some(SelectionError::Unavailable(RowReason::Ambiguous))
    );

    let renamed = account(FIRST, "Orders", &["BILL.ING+ORDERS@EXAMPLE.ORG"]);
    let picker = inventory(vec![colliding.clone(), renamed]);
    let live_row = picker
        .recheck(&binding)
        .expect("renamed account still bound");
    assert_eq!(live_row.account_id(), FIRST);
    assert_eq!(live_row.name(), Some("Orders"));
    assert_eq!(binding.address(), ADDRESS);
    assert_eq!(picker.rows()[0].select().unwrap().account_id(), SECOND);
    assert_eq!(live_row.select().unwrap().account_id(), FIRST);

    let mut changed_server = good();
    with_server(&mut changed_server, Some("MAIL.example.org"));
    let mut missing_server = good();
    with_server(&mut missing_server, None);
    for changed in [
        vec![],
        vec![colliding],
        vec![changed_server],
        vec![missing_server],
        vec![account(FIRST, "Office", &["bill.ing@example.org"])],
        vec![account(FIRST, "Office", &["billing+orders@example.org"])],
        vec![account(FIRST, "Office", &[])],
    ] {
        assert_eq!(
            inventory(changed).recheck(&binding).err(),
            Some(SelectionError::Stale)
        );
    }
}

#[test]
fn no_ids_or_readable_empty_addresses_do_not_make_rows() {
    let picker = inventory(vec![]);
    assert!(picker.rows().is_empty());
    assert!(!picker.incomplete());
    let picker = inventory(vec![account(FIRST, "Office", &[])]);
    assert!(picker.rows().is_empty());
    assert!(!picker.incomplete());
    for accounts in [
        vec![account("", "Office", &[ADDRESS])],
        vec![good(), account(FIRST, "Orders", &[OTHER])],
    ] {
        assert_eq!(
            Inventory::new(accounts, Loopback::default()).err(),
            Some(InventoryError::InvalidIds)
        );
    }
}

#[test]
fn hidden_addresses_block_selection_and_use_for_every_address() {
    let binding = selected();
    for addresses in [
        Property::Unreadable,
        Property::Value(vec![Some(OTHER.into()), None]),
        configured(&[OTHER, "\t "]),
    ] {
        let mut hidden = account(SECOND, "Orders", &[OTHER]);
        hidden.addresses = addresses;
        let picker = inventory(vec![account(FIRST, "Office", &[ADDRESS, OTHER]), hidden]);
        assert!(picker.incomplete());
        assert_eq!(picker.rows().len(), 3);
        for candidate in &picker.rows()[..2] {
            assert!(candidate.blocked());
            assert_eq!(candidate.reason(), None);
            assert_eq!(
                candidate.select().err(),
                Some(SelectionError::IncompleteInventory)
            );
        }
        let hidden = &picker.rows()[2];
        assert_eq!(hidden.account_id(), SECOND);
        assert_eq!(hidden.address(), None);
        assert_eq!(hidden.reason(), Some(RowReason::Unreadable));
        assert_eq!(
            picker.recheck(&binding).err(),
            Some(SelectionError::IncompleteInventory)
        );
    }
}

#[test]
fn hidden_labels_block_only_the_address_the_other_account_lists() {
    let binding = selected();
    let first = account(FIRST, "Office", &[ADDRESS, OTHER]);
    for name in [Property::Unreadable, Property::Value("\t ".into())] {
        let mut hidden = account(SECOND, "Fixture", &[ADDRESS]);
        hidden.name = name;
        let picker = inventory(vec![first.clone(), hidden.clone()]);
        assert!(picker.incomplete());
        let candidate = &picker.rows()[0];
        assert_eq!(candidate.reason(), None);
        assert!(candidate.blocked());
        assert!(candidate.ambiguous_names().is_none());
        assert_eq!(
            candidate.select().err(),
            Some(SelectionError::IncompleteInventory)
        );
        assert_eq!(
            picker.recheck(&binding).err(),
            Some(SelectionError::IncompleteInventory)
        );
        assert!(picker.rows()[1].select().is_ok());
        assert_eq!(picker.rows()[2].name(), None);
        assert_eq!(picker.rows()[2].reason(), Some(RowReason::Unreadable));

        hidden.name = Property::Value("Orders".into());
        let picker = inventory(vec![first.clone(), hidden]);
        assert!(!picker.incomplete());
        assert!(picker.rows()[0].select().is_ok());
        assert!(picker.recheck(&binding).is_ok());
    }
}

#[test]
fn other_unreadable_properties_do_not_block_but_readable_labels_can_collide() {
    let binding = selected();
    for address in [OTHER, ADDRESS] {
        let other = account(SECOND, "Orders", &[address]);
        let mut no_server = other.clone();
        no_server.incoming_server = Property::Unreadable;
        let mut no_kind = other.clone();
        no_kind.kind = Property::Unreadable;
        let mut no_enabled = other.clone();
        no_enabled.enabled = Property::Unreadable;
        let mut cases = vec![no_server, no_kind, no_enabled];
        if address == OTHER {
            let mut no_name = other;
            no_name.name = Property::Unreadable;
            cases.push(no_name);
        }

        for mut unreadable in cases {
            let picker = inventory(vec![good(), unreadable.clone()]);
            assert!(picker.incomplete());
            assert!(!picker.rows()[0].blocked());
            assert!(picker.rows()[0].select().is_ok());
            assert!(picker.recheck(&binding).is_ok());
            assert_eq!(picker.rows()[1].reason(), Some(RowReason::Unreadable));
            if address == ADDRESS {
                unreadable.name = Property::Value("Office".into());
                let picker = inventory(vec![good(), unreadable]);
                assert_eq!(picker.rows()[0].reason(), Some(RowReason::Ambiguous));
                assert_eq!(
                    picker.recheck(&binding).err(),
                    Some(SelectionError::Unavailable(RowReason::Ambiguous))
                );
            }
        }
    }
}

#[test]
fn unreadable_bound_properties_do_not_prove_a_stale_binding() {
    let binding = selected();
    let mut no_server = good();
    no_server.incoming_server = Property::Unreadable;
    let mut no_address = good();
    no_address.addresses = Property::Unreadable;
    for row in [no_server, no_address] {
        let picker = inventory(vec![row]);
        assert!(picker.incomplete());
        assert_eq!(
            picker.recheck(&binding).err(),
            Some(SelectionError::Unavailable(RowReason::Unreadable))
        );
    }
}

// The inferred marker becomes ambiguous if a text-bearing type implements a
// formatting trait, so a new derive cannot silently make account text printable.
const _: fn() = || {
    macro_rules! no_formatting {
        ($($ty:ty),+ $(,)?) => {
            trait NoDebug<Marker> { fn check() {} }
            impl<T> NoDebug<()> for T {}
            impl<T: std::fmt::Debug> NoDebug<u8> for T {}
            trait NoDisplay<Marker> { fn check() {} }
            impl<T> NoDisplay<()> for T {}
            impl<T: std::fmt::Display> NoDisplay<u8> for T {}
            $(
                <$ty as NoDebug<_>>::check();
                <$ty as NoDisplay<_>>::check();
            )+
        };
    }
    no_formatting!(Account, Property<String>, Inventory, Binding, Row);
};
