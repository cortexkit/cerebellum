//! The grant file's saved names for the macOS scopes whose picks changed
//! meaning. The codec takes the platform explicitly, so these run anywhere.

use std::fs;

use cerebellum_ability::{Platform, Token};
use serde_json::{json, Value};

use super::*;
use crate::ability_grants::storage::Filesystem;

/// A grant file as an earlier macOS build wrote it: Calendar, Mail mailbox
/// URLs, Messages chat ids whose text equals the new `all` and person ids, and
/// an Outlook Mail grant from a Windows machine sharing the file.
const EARLIER_MACOS: &[u8] = include_bytes!("scope_keys/earlier_macos.json");
const MAIL: &str = "@cortexkit/ability-mail";
const MESSAGES: &str = "@cortexkit/ability-messages";
const CALENDAR: &str = "@cortexkit/ability-calendar";
const ALL_PLATFORMS: [Platform; 3] = [Platform::MacOs, Platform::Windows, Platform::Linux];

fn current(token: Token) -> Reach {
    Reach {
        apps: vec![],
        sites: vec![],
        stores: vec![token.as_str().into()],
    }
}

fn pair(agent: &str, ability: &str) -> Pair {
    Pair::new(agent, ability)
}

fn decode(bytes: &[u8], platform: Platform) -> Result<Rows, StoreError> {
    Filesystem::decode(bytes, platform)
}

fn encode(rows: &Rows, platform: Platform) -> Vec<u8> {
    Filesystem::encode(rows, platform).unwrap()
}

fn rows_json(bytes: &[u8]) -> Vec<Value> {
    serde_json::from_slice::<Value>(bytes).unwrap()["rows"]
        .as_array()
        .unwrap()
        .clone()
}

fn stored_names(bytes: &[u8], agent: &str, ability: &str) -> (Value, Value) {
    let row = rows_json(bytes)
        .into_iter()
        .find(|row| row["agent_id"] == agent && row["ability"] == ability)
        .unwrap();
    (
        row["reach"]["stores"].clone(),
        row["picks"]["stores"].clone(),
    )
}

fn mail_row(ids: &[&str]) -> GrantRow {
    GrantRow {
        agent_id: AGENT.into(),
        ability: MAIL.into(),
        reach: current(Token::Mail),
        reach_digest: "sha256:mail".into(),
        acts_allowed: false,
        picks: Picks {
            apps: vec![],
            sites: vec![],
            stores: [(
                Token::Mail.as_str().into(),
                ids.iter().map(|id| (*id).into()).collect(),
            )]
            .into(),
        },
        granted_at_ms: 2,
        machine_uuid: None,
    }
}

#[test]
fn every_platform_writes_an_earlier_file_back_byte_for_byte() {
    for platform in ALL_PLATFORMS {
        let rows = decode(EARLIER_MACOS, platform).unwrap();
        assert_eq!(rows.len(), 4);
        assert_eq!(encode(&rows, platform), EARLIER_MACOS, "{platform:?}");
    }
}

#[test]
fn on_macos_an_earlier_mail_or_messages_grant_grants_nothing_even_for_matching_ids() {
    let rows = decode(EARLIER_MACOS, Platform::MacOs).unwrap();
    for (ability, token) in [(MAIL, Token::Mail), (MESSAGES, Token::Messages)] {
        let row = &rows[&pair(AGENT, ability)];
        let reach = current(token);
        assert!(!row.covers(&reach, false), "{ability}");
        assert_eq!(row.allowed_reach(&reach, false), None, "{ability}");
        assert!(row.preselected_picks(&reach, |_, _| true).stores.is_empty());
        assert_eq!(row.scopes_to_pick_again(&reach), [token], "{ability}");
        // The public token appears nowhere in memory, so nothing can read
        // the saved ids, `all` included, with the new meaning.
        assert!(!row.reach.stores.contains(&token.as_str().to_owned()));
        assert!(!row.picks.stores.contains_key(token.as_str()));
    }
    // Calendar is unaffected and still covers with its saved pick.
    let calendar = &rows[&pair(AGENT, CALENDAR)];
    let reach = current(Token::Calendar);
    assert_eq!(
        calendar
            .allowed_reach(&reach, false)
            .unwrap()
            .store_ids(Token::Calendar.as_str()),
        Ok(&["work".to_owned()][..])
    );
    assert!(calendar.scopes_to_pick_again(&reach).is_empty());
}

#[test]
fn other_platforms_read_mail_and_messages_grants_as_before() {
    for platform in [Platform::Windows, Platform::Linux] {
        let rows = decode(EARLIER_MACOS, platform).unwrap();
        let outlook = &rows[&pair("outlook-agent", MAIL)];
        let reach = current(Token::Mail);
        assert_eq!(
            outlook
                .allowed_reach(&reach, false)
                .unwrap()
                .store_ids(Token::Mail.as_str()),
            Ok(&["AAMkOutlookInbox".to_owned()][..]),
            "{platform:?}"
        );
        assert!(outlook.scopes_to_pick_again(&reach).is_empty());
    }
}

#[test]
fn an_unrelated_save_on_macos_keeps_earlier_rows_and_other_machines_rows_unchanged() {
    let home = DataHome::new();
    home.seed(EARLIER_MACOS);
    let store = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    // Reading never writes.
    store.rows_for_agent(AGENT).unwrap();
    assert_eq!(fs::read(home.path()).unwrap(), EARLIER_MACOS);

    let mut contacts = mail_row(&["family"]);
    contacts.ability = "@cortexkit/ability-contacts".into();
    contacts.reach = current(Token::Contacts);
    contacts.picks.stores = [(Token::Contacts.as_str().into(), vec!["family".into()])].into();
    save(&store, contacts);
    let saved = fs::read(home.path()).unwrap();
    let before = rows_json(EARLIER_MACOS);
    let after = rows_json(&saved);
    assert_eq!(after.len(), 5);
    for row in &before {
        assert!(after.contains(row), "changed on an unrelated save: {row}");
    }

    // Reopening still finds the earlier grants inactive.
    let reopened = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    let mail = reopened.snapshot(AGENT, MAIL).unwrap().row.unwrap();
    assert!(!mail.covers(&current(Token::Mail), false));
    assert_eq!(
        mail.scopes_to_pick_again(&current(Token::Mail)),
        [Token::Mail]
    );
}

#[test]
fn a_fresh_macos_grant_is_saved_privately_and_an_earlier_reader_cannot_use_it() {
    let home = DataHome::new();
    home.seed(EARLIER_MACOS);
    let store = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    save(&store, mail_row(&["ACCOUNT-1"]));
    let saved = fs::read(home.path()).unwrap();
    assert_eq!(
        stored_names(&saved, AGENT, MAIL),
        (
            json!(["macos:mail.accounts/v1"]),
            json!({"macos:mail.accounts/v1": ["ACCOUNT-1"]})
        )
    );
    // The Windows machine's Outlook grant keeps its public token.
    assert_eq!(
        stored_names(&saved, "outlook-agent", MAIL),
        (
            json!(["cap/mail.read@1"]),
            json!({"cap/mail.read@1": ["AAMkOutlookInbox"]})
        )
    );

    // This build covers the new grant with the account it picked.
    let reopened = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    let mail = reopened.snapshot(AGENT, MAIL).unwrap().row.unwrap();
    assert_eq!(mail, {
        let mut expected = mail_row(&["ACCOUNT-1"]);
        expected.machine_uuid = Some(MACHINE.into());
        expected
    });
    assert!(mail.scopes_to_pick_again(&current(Token::Mail)).is_empty());

    // A reader that predates the private names (it reads every name as
    // written, like the other platforms) finds no Mail grant it can use.
    let earlier_reader = decode(&saved, Platform::Linux).unwrap();
    let mail = &earlier_reader[&pair(AGENT, MAIL)];
    assert!(!mail.covers(&current(Token::Mail), false));
    assert!(mail
        .preselected_picks(&current(Token::Mail), |_, _| true)
        .stores
        .is_empty());
}

#[test]
fn ambiguous_or_unknown_private_names_refuse_the_whole_file_on_macos() {
    let mutate = |change: &dyn Fn(&mut Value)| {
        let mut document: Value = serde_json::from_slice(EARLIER_MACOS).unwrap();
        change(&mut document["rows"][1]);
        serde_json::to_vec(&document).unwrap()
    };
    let cases = [
        (
            "unknown private name",
            mutate(&|row| row["reach"]["stores"] = json!(["macos:mail.accounts/v2"])),
        ),
        (
            "in-memory name on disk",
            mutate(&|row| row["reach"]["stores"] = json!(["earlier macos cap/mail.read@1"])),
        ),
        (
            "earlier reach, current picks",
            mutate(&|row| {
                row["picks"]["stores"] = json!({"macos:mail.accounts/v1": ["ACCOUNT-1"]});
            }),
        ),
        (
            "both names in the reach",
            mutate(&|row| {
                row["reach"]["stores"] = json!(["cap/mail.read@1", "macos:mail.accounts/v1"]);
            }),
        ),
    ];
    for (case, bytes) in &cases {
        assert!(
            matches!(
                decode(bytes, Platform::MacOs),
                Err(StoreError::Malformed(_))
            ),
            "{case}"
        );
        // Other platforms never interpret the names, so nothing changes there.
        for platform in [Platform::Windows, Platform::Linux] {
            let rows = decode(bytes, platform).unwrap();
            assert_eq!(rows_json(&encode(&rows, platform)), rows_json(bytes));
        }
    }
    // A refused file is unavailable, never read as an empty store.
    let home = DataHome::new();
    home.seed(&cases[2].1);
    let store = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    assert_unavailable(&store.snapshot(AGENT, CALENDAR).unwrap_err());
}

#[test]
fn saving_borrows_every_row_whose_names_do_not_change() {
    use crate::ability_grants::scope_keys::saved_form;
    use std::borrow::Cow;

    for platform in ALL_PLATFORMS {
        let rows = decode(EARLIER_MACOS, platform).unwrap();
        for (pair, row) in &rows {
            let renamed = platform == Platform::MacOs && pair.ability != CALENDAR;
            assert_eq!(
                matches!(saved_form(row, platform), Cow::Owned(_)),
                renamed,
                "{platform:?} {pair:?}"
            );
        }
    }
    // A current row is copied only where its saved name differs.
    let fresh = mail_row(&["ACCOUNT-1"]);
    assert!(matches!(
        saved_form(&fresh, Platform::MacOs),
        Cow::Owned(_)
    ));
    for platform in [Platform::Windows, Platform::Linux] {
        assert!(matches!(saved_form(&fresh, platform), Cow::Borrowed(_)));
    }
}

#[test]
fn a_refused_file_names_no_store_from_its_contents() {
    let mut document: Value = serde_json::from_slice(EARLIER_MACOS).unwrap();
    document["rows"][1]["reach"]["stores"] = json!(["macos:private-marker"]);
    let bytes = serde_json::to_vec(&document).unwrap();
    let Err(StoreError::Malformed(error)) = decode(&bytes, Platform::MacOs) else {
        panic!("refused");
    };
    let text = format!("{error} {error:?}");
    assert!(!text.contains("private-marker"), "{text}");
}
