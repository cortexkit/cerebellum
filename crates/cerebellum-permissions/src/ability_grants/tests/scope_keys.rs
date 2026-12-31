//! The grant file's saved names for the macOS scope whose picks changed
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
        mail_address: false,
        app_commands: vec![],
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

fn messages_row(ids: &[&str]) -> GrantRow {
    GrantRow {
        agent_id: AGENT.into(),
        ability: MESSAGES.into(),
        reach: current(Token::Messages),
        reach_digest: "sha256:messages".into(),
        acts_allowed: false,
        picks: Picks {
            mail_address: None,
            apps: vec![],
            sites: vec![],
            stores: [(
                Token::Messages.as_str().into(),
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
fn on_macos_an_earlier_messages_grant_grants_nothing_and_mail_and_calendar_still_cover() {
    let rows = decode(EARLIER_MACOS, Platform::MacOs).unwrap();
    let row = &rows[&pair(AGENT, MESSAGES)];
    let token = Token::Messages;
    let reach = current(token);
    assert!(!row.covers(&reach, false));
    assert_eq!(row.allowed_reach(&reach, false), None);
    assert!(row.preselected_picks(&reach, |_, _| true).stores.is_empty());
    assert_eq!(row.scopes_to_pick_again(&reach), [token]);
    // The public token appears nowhere in memory, so nothing can read the
    // saved ids, `all` included, with the new meaning.
    assert!(!row.reach.stores.contains(&token.as_str().to_owned()));
    assert!(!row.picks.stores.contains_key(token.as_str()));
    // A saved Mail mailbox and a saved calendar still cover.
    for (ability, token, id) in [
        (MAIL, Token::Mail, "imap://work@example.test/INBOX"),
        (CALENDAR, Token::Calendar, "work"),
    ] {
        let row = &rows[&pair(AGENT, ability)];
        let reach = current(token);
        assert_eq!(
            row.allowed_reach(&reach, false)
                .unwrap()
                .store_ids(token.as_str()),
            Ok(&[id.to_owned()][..])
        );
        assert!(row.scopes_to_pick_again(&reach).is_empty());
    }
}

#[test]
fn other_platforms_read_every_grant_as_before() {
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
    // Giving earlier picks their inactive name is no grant change either, so it
    // refuses no launch.
    assert_eq!(store.grants.publication(), Some(0));

    let mut contacts = messages_row(&["family"]);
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

    // Reopening still finds the earlier Messages grant inactive.
    let reopened = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    let reach = current(Token::Messages);
    let messages = reopened.snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
    assert!(!messages.covers(&reach, false));
    assert_eq!(messages.scopes_to_pick_again(&reach), [Token::Messages]);
    // Mail keeps working with its saved mailbox.
    let mail = reopened.snapshot(AGENT, MAIL).unwrap().row.unwrap();
    assert!(mail.covers(&current(Token::Mail), false));
}

#[test]
fn a_fresh_macos_grant_is_saved_privately_and_an_earlier_reader_cannot_use_it() {
    let home = DataHome::new();
    home.seed(EARLIER_MACOS);
    let store = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    let reach = current(Token::Messages);
    save(&store, messages_row(&["h:+15551234567"]));
    let saved = fs::read(home.path()).unwrap();
    assert_eq!(
        stored_names(&saved, AGENT, MESSAGES),
        (
            json!(["macos:messages.people/v1"]),
            json!({"macos:messages.people/v1": ["h:+15551234567"]})
        )
    );
    // Mail grants keep the public token.
    assert_eq!(
        stored_names(&saved, AGENT, MAIL),
        (
            json!(["cap/mail.read@1"]),
            json!({"cap/mail.read@1": ["imap://work@example.test/INBOX"]})
        )
    );

    // This build covers the new grant with the address it picked.
    let reopened = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    let messages = reopened.snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
    assert_eq!(messages, {
        let mut expected = messages_row(&["h:+15551234567"]);
        expected.machine_uuid = Some(MACHINE.into());
        expected
    });
    assert!(messages.scopes_to_pick_again(&reach).is_empty());

    // A reader that predates the private name (it reads every name as
    // written, like the other platforms) finds no Messages grant it can use.
    let earlier_reader = decode(&saved, Platform::Linux).unwrap();
    let messages = &earlier_reader[&pair(AGENT, MESSAGES)];
    assert!(!messages.covers(&reach, false));
    assert!(messages
        .preselected_picks(&reach, |_, _| true)
        .stores
        .is_empty());
}

#[test]
fn a_legacy_messages_grant_for_only_the_literal_all_chat_stays_inactive() {
    let home = DataHome::new();
    let mut legacy = rows_json(EARLIER_MACOS)
        .into_iter()
        .find(|row| row["ability"] == MESSAGES)
        .unwrap();
    legacy["picks"]["stores"] = json!({"cap/messages.read@1": ["all"]});
    home.seed(&serde_json::to_vec(&json!({"format": 1, "rows": [&legacy]})).unwrap());

    let open = || AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    let reach = current(Token::Messages);
    let assert_inactive = |store: &AbilityGrants| {
        let messages = store.snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
        assert!(!messages.covers(&reach, false));
        assert_eq!(messages.allowed_reach(&reach, false), None);
        assert!(messages
            .preselected_picks(&reach, |_, _| true)
            .stores
            .is_empty());
        assert_eq!(messages.scopes_to_pick_again(&reach), [Token::Messages]);
    };

    let store = open();
    assert_inactive(&store);
    save(&store, earlier_calendar_row());
    drop(store);

    let saved = rows_json(&fs::read(home.path()).unwrap());
    assert_eq!(saved.len(), 2);
    assert!(saved.contains(&legacy));
    assert_inactive(&open());
}

#[test]
fn a_current_macos_all_chats_grant_survives_an_earlier_writer() {
    assert_current_messages_grant_survives_an_earlier_writer(&["all"]);
}

#[test]
fn a_current_macos_picked_people_grant_survives_an_earlier_writer() {
    assert_current_messages_grant_survives_an_earlier_writer(&[
        "p:00000000-0000-4000-8000-000000000001:ABPerson",
        "p:00000000-0000-4000-8000-000000000002:ABPerson",
    ]);
}

fn earlier_calendar_row() -> GrantRow {
    decode(EARLIER_MACOS, Platform::MacOs).unwrap()[&pair(AGENT, CALENDAR)].clone()
}

fn assert_current_messages_grant_survives_an_earlier_writer(ids: &[&str]) {
    let home = DataHome::new();
    let open = |platform| AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), platform);
    let reach = current(Token::Messages);
    let ids: Vec<_> = ids.iter().map(|id| (*id).to_owned()).collect();
    let messages = GrantRow {
        agent_id: AGENT.into(),
        ability: MESSAGES.into(),
        reach: reach.clone(),
        reach_digest: "sha256:messages".into(),
        acts_allowed: false,
        picks: Picks {
            mail_address: None,
            apps: vec![],
            sites: vec![],
            stores: [(Token::Messages.as_str().into(), ids.clone())].into(),
        },
        granted_at_ms: 2,
        machine_uuid: Some(MACHINE.into()),
    };
    save(&open(Platform::MacOs), messages.clone());
    let assert_private_names = |bytes: &[u8]| {
        let (reach_names, picks) = stored_names(bytes, AGENT, MESSAGES);
        assert_eq!(reach_names, json!(["macos:messages.people/v1"]));
        assert_eq!(picks, json!({"macos:messages.people/v1": ids}));
    };
    assert_private_names(&fs::read(home.path()).unwrap());

    // The pass-through codec reads and writes names verbatim, as an earlier
    // build did. Its public Messages token must not match the saved name.
    let earlier = open(Platform::Linux);
    let inactive = earlier.snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
    assert!(!inactive.covers(&reach, false));
    assert_eq!(inactive.allowed_reach(&reach, false), None);
    assert!(inactive
        .preselected_picks(&reach, |_, _| true)
        .stores
        .is_empty());
    save(&earlier, earlier_calendar_row());
    drop(earlier);

    let saved = fs::read(home.path()).unwrap();
    assert_private_names(&saved);
    assert_eq!(
        stored_names(&saved, AGENT, CALENDAR),
        (
            json!(["cap/calendar.read@1"]),
            json!({"cap/calendar.read@1": ["work"]})
        )
    );
    let reopened = open(Platform::MacOs);
    let restored = reopened.snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
    assert_eq!(restored, messages);
    assert_eq!(
        restored
            .allowed_reach(&reach, false)
            .unwrap()
            .store_ids(Token::Messages.as_str()),
        Ok(ids.as_slice())
    );
}

#[test]
fn ambiguous_or_unknown_private_names_refuse_the_whole_file_on_macos() {
    let mutate = |change: &dyn Fn(&mut Value)| {
        let mut document: Value = serde_json::from_slice(EARLIER_MACOS).unwrap();
        change(&mut document["rows"][2]);
        serde_json::to_vec(&document).unwrap()
    };
    let cases = [
        (
            "unknown private name",
            mutate(&|row| row["reach"]["stores"] = json!(["macos:messages.people/v2"])),
        ),
        (
            "in-memory name on disk",
            mutate(&|row| row["reach"]["stores"] = json!(["earlier macos cap/messages.read@1"])),
        ),
        (
            "earlier reach, current picks",
            mutate(&|row| {
                row["picks"]["stores"] = json!({"macos:messages.people/v1": ["all"]});
            }),
        ),
        (
            "unknown private Mail name",
            mutate(&|row| row["reach"]["stores"] = json!(["macos:mail.accounts/v2"])),
        ),
        (
            "public and retired Mail names",
            mutate(&|row| {
                row["reach"]["stores"] = json!(["cap/mail.read@1", "macos:mail.accounts/v1"]);
            }),
        ),
        (
            "both names in the reach",
            mutate(&|row| {
                row["reach"]["stores"] = json!(["cap/messages.read@1", "macos:messages.people/v1"]);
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

/// Development builds briefly saved Mail grants under a private name of their
/// own. Such a row covers no mail, asks for Mail to be picked again and is
/// written back unchanged, and every other grant in the file keeps working.
#[test]
fn a_development_builds_mail_grant_is_inactive_and_kept_unchanged() {
    const RETIRED: &str = "macos:mail.accounts/v1";
    let mut document: Value = serde_json::from_slice(EARLIER_MACOS).unwrap();
    let mail = document["rows"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["agent_id"] == AGENT && row["ability"] == MAIL)
        .unwrap();
    mail["reach"]["stores"] = json!([RETIRED]);
    mail["picks"]["stores"] = json!({RETIRED: ["account-1"]});
    let mail = mail.clone();
    let home = DataHome::new();
    home.seed(&serde_json::to_vec(&document).unwrap());
    let store = AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);

    let reach = current(Token::Mail);
    let row = store.snapshot(AGENT, MAIL).unwrap().row.unwrap();
    assert!(!row.covers(&reach, false));
    assert_eq!(row.allowed_reach(&reach, false), None);
    assert!(row.preselected_picks(&reach, |_, _| true).stores.is_empty());
    assert_eq!(row.scopes_to_pick_again(&reach), [Token::Mail]);
    assert_eq!(row.scopes_granted_before(&reach), [Token::Mail]);
    let calendar = store.snapshot(AGENT, CALENDAR).unwrap().row.unwrap();
    assert!(calendar.covers(&current(Token::Calendar), false));

    // An unrelated save writes the row back as it was.
    save(&store, messages_row(&["all"]));
    let saved = fs::read(home.path()).unwrap();
    assert!(rows_json(&saved).contains(&mail));

    // Picking Mail again replaces it under the public name.
    let mut fresh = messages_row(&["imap://work@example.test/INBOX"]);
    fresh.ability = MAIL.into();
    fresh.reach = reach.clone();
    fresh.picks.stores = [(
        Token::Mail.as_str().into(),
        vec!["imap://work@example.test/INBOX".into()],
    )]
    .into();
    store.enable_unrestricted_mail_fixture(AGENT);
    save(&store, fresh);
    let row = store.snapshot(AGENT, MAIL).unwrap().row.unwrap();
    assert!(row.covers(&reach, false));
    assert!(!fs::read_to_string(home.path()).unwrap().contains(RETIRED));
}

#[test]
fn a_macos_file_keeps_private_messages_names_beside_a_command_permission() {
    use cerebellum_core::format_floor::{read_floors, FORMAT_FLOOR_FILE};

    let home = DataHome::new();
    home.seed(EARLIER_MACOS);
    let open = || AbilityGrants::at_data_home_on(&home.0, Some(MACHINE.into()), Platform::MacOs);
    let command = super::app_commands::command_row();
    let reach = current(Token::Messages);
    let format = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).unwrap()["format"].clone();

    // The command permission alone leaves the earlier Messages row as it was.
    let store = open();
    store.enable_unrestricted_mail_fixture(AGENT);
    save(&store, command.clone());
    let saved = fs::read(home.path()).unwrap();
    assert_eq!(format(&saved), json!(2));
    for row in rows_json(EARLIER_MACOS) {
        assert!(rows_json(&saved).contains(&row), "changed: {row}");
    }
    let messages = open().snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
    assert!(!messages.covers(&reach, false));

    // Picking Messages again in one batch with the command permission.
    let picked = messages_row(&["all"]);
    let grants = [picked.clone(), command.clone()].map(|row| {
        let stamp = store.snapshot(AGENT, &row.ability).unwrap().stamp;
        (row, stamp)
    });
    let changes = store
        .commit_settings_grants(grants.into(), |_| true)
        .unwrap();
    assert_eq!(changes.unwrap().len(), 2);
    let assert_private = |bytes: &[u8]| {
        assert_eq!(
            stored_names(bytes, AGENT, MESSAGES),
            (
                json!(["macos:messages.people/v1"]),
                json!({"macos:messages.people/v1": ["all"]})
            )
        );
    };
    let saved = fs::read(home.path()).unwrap();
    assert_eq!(format(&saved), json!(2));
    assert_private(&saved);
    let floor = home.path().with_file_name(FORMAT_FLOOR_FILE);
    assert_eq!(read_floors(&floor).unwrap()["ability-grants"], 2);
    let reopened = open();
    let messages = reopened.snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
    assert_eq!(
        messages
            .allowed_reach(&reach, false)
            .unwrap()
            .store_ids(Token::Messages.as_str()),
        Ok(&["all".to_owned()][..])
    );
    let mail = reopened.snapshot(AGENT, &command.ability).unwrap().row;
    assert!(mail.unwrap().covers(&command.reach, true));

    // Withdrawing the command permission writes format 1 again and keeps the
    // Messages row under its private name.
    assert!(reopened.revoke(AGENT, &command.ability).unwrap().is_some());
    let saved = fs::read(home.path()).unwrap();
    assert_eq!(format(&saved), json!(1));
    assert_private(&saved);
    let messages = open().snapshot(AGENT, MESSAGES).unwrap().row.unwrap();
    assert!(messages.covers(&reach, false));
}

#[test]
fn an_installation_record_saves_a_row_exactly_as_the_grant_file_does() {
    let mut both = messages_row(&["all"]);
    both.reach.app_commands = super::app_commands::command_row().reach.app_commands;
    for platform in ALL_PLATFORMS {
        for row in [messages_row(&["all"]), both.clone()] {
            let rows = Rows::from([((&row).into(), row.clone())]);
            let grant_file = rows_json(&encode(&rows, platform)).remove(0);
            let effect = CatalogRowEffect::Narrow(Box::new(row));
            let mut saved = effect.saved_form(platform);
            let record = serde_json::to_value(&saved).unwrap();
            assert_eq!(record, json!({"Narrow": grant_file}), "{platform:?}");
            saved.load(platform).unwrap();
            assert_eq!(saved, effect);
        }
    }
}

#[test]
fn saving_borrows_every_row_whose_names_do_not_change() {
    use crate::ability_grants::scope_keys::saved_form;
    use std::borrow::Cow;

    for platform in ALL_PLATFORMS {
        let rows = decode(EARLIER_MACOS, platform).unwrap();
        for (pair, row) in &rows {
            let renamed = platform == Platform::MacOs && pair.ability == MESSAGES;
            assert_eq!(
                matches!(saved_form(row, platform), Cow::Owned(_)),
                renamed,
                "{platform:?} {pair:?}"
            );
        }
    }
    // A current row is copied only where its saved name differs.
    let fresh = messages_row(&["all"]);
    assert!(matches!(saved_form(&fresh, Platform::MacOs), Cow::Owned(_)));
    for platform in [Platform::Windows, Platform::Linux] {
        assert!(matches!(saved_form(&fresh, platform), Cow::Borrowed(_)));
    }
}

#[test]
fn a_refused_file_names_no_store_from_its_contents() {
    let mut document: Value = serde_json::from_slice(EARLIER_MACOS).unwrap();
    document["rows"][2]["reach"]["stores"] = json!(["macos:private-marker"]);
    let bytes = serde_json::to_vec(&document).unwrap();
    let Err(StoreError::Malformed(error)) = decode(&bytes, Platform::MacOs) else {
        panic!("refused");
    };
    let text = format!("{error} {error:?}");
    assert!(!text.contains("private-marker"), "{text}");
}
