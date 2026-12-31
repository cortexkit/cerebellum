use super::*;
use serde_json::json;
use subc_protocol::MachineId;

const HERE: &str = "01010101010101010101010101010101";
const THERE: &str = "02020202020202020202020202020202";

#[test]
fn the_picker_and_the_registry_follow_the_account_not_its_name_or_place() {
    let here = MachineId::parse(HERE).unwrap();
    let another = account(SECOND, "Office", &[ADDRESS]);
    let both = inventory(vec![good(), another.clone()]);
    let shown = both.picker_reply(&here).unwrap();
    let rows = shown["addresses"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let first = rows[0]["address_id"].as_str().unwrap();
    let second = rows[1]["address_id"].as_str().unwrap();
    assert_ne!(first, second);
    for (row, id) in rows.iter().zip([first, second]) {
        assert_eq!(id.len(), 64);
        assert!(id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(
            *row,
            json!({
                "address_id":id,"address":ADDRESS,"account_name":"Office",
                "can_assign":false,"reason":"twice","account_names":["Office","Office"],"count":2
            })
        );
        assert!(both.resolve_address(&here, id, ADDRESS).is_none());
    }

    let upper = ADDRESS.to_ascii_uppercase();
    let renamed = inventory(vec![another, account(FIRST, "Orders", &[&upper, ADDRESS])]);
    assert_eq!(
        renamed.picker_reply(&here).unwrap(),
        json!({
            "source":"apple_mail","addresses":[
                {"address_id":second,"address":ADDRESS,"account_name":"Office","can_assign":true},
                {"address_id":first,"address":upper,"account_name":"Orders","can_assign":true}
            ]
        })
    );
    let chosen = renamed.resolve_address(&here, first, ADDRESS).unwrap();
    assert_eq!(chosen.account_id(), FIRST);
    assert_eq!(chosen.address(), upper);
    assert_eq!(chosen.server(), HOST);
    assert!(both.recheck(&chosen).is_err());
    assert!(renamed.resolve_address(&here, first, OTHER).is_none());
    assert!(renamed.resolve_address(&here, FIRST, ADDRESS).is_none());
    let there = MachineId::parse(THERE).unwrap();
    assert!(renamed.resolve_address(&there, first, ADDRESS).is_none());
    let mut changed = good();
    with_server(&mut changed, Some("another.example.org"));
    assert!(inventory(vec![changed])
        .resolve_address(&here, first, ADDRESS)
        .is_none());
}

#[test]
fn the_picker_shows_google_and_unreadable_accounts_but_cannot_bind_them() {
    let here = MachineId::parse(HERE).unwrap();
    let mut google = account(SECOND, "Sales", &[OTHER]);
    with_server(&mut google, Some("imap.gmail.com"));
    let mut incomplete = good();
    incomplete.enabled = Property::Unreadable;
    let picker = inventory(vec![incomplete, google]);
    let reply = picker.picker_reply(&here).unwrap();
    for (index, address, reason) in [(0, ADDRESS, "not_readable"), (1, OTHER, "use_gmail")] {
        let row = &reply["addresses"][index];
        assert_eq!(row["can_assign"], false);
        assert_eq!(row["reason"], reason);
        assert_eq!(row["address"], address);
        let id = row["address_id"].as_str().unwrap();
        assert!(picker.resolve_address(&here, id, address).is_none());
    }
    let rendered = reply.to_string();
    for private in [FIRST, SECOND, HOST, "imap.gmail.com", HERE] {
        assert!(!rendered.contains(private));
    }
}

#[test]
fn missing_names_and_missing_addresses_have_different_effects_on_other_rows() {
    let here = MachineId::parse(HERE).unwrap();
    let mut hidden = account(SECOND, "West", &[OTHER]);
    hidden.name = Property::Unreadable;
    let once = inventory(vec![good(), hidden.clone()]);
    let named = once.picker_reply(&here).unwrap();
    let id = named["addresses"][0]["address_id"].as_str().unwrap();
    assert_eq!(named["addresses"][0]["can_assign"], true);
    assert!(once.resolve_address(&here, id, ADDRESS).is_some());
    hidden.addresses = Property::Unreadable;
    let twice = inventory(vec![good(), hidden]);
    let unknown = twice.picker_reply(&here).unwrap();
    assert_eq!(unknown["addresses"][0]["address_id"], id);
    assert_eq!(unknown["addresses"][0]["reason"], "not_readable");
    assert_eq!(unknown["addresses"][0]["can_assign"], false);
    assert!(twice.resolve_address(&here, id, ADDRESS).is_none());
    for (reply, address) in [(&named, OTHER), (&unknown, "")] {
        let rows = reply["addresses"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1]["address"], address);
        assert_eq!(rows[1]["account_name"], "");
        assert_eq!(rows[1]["can_assign"], false);
        assert_eq!(rows[1]["reason"], "not_readable");
        assert_ne!(rows[1]["address_id"].as_str().unwrap(), id);
    }
}
