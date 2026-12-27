//! Messages picks for Desktop and the phone, recorded through the real
//! management handler with synthetic addresses: a choices reply with a large
//! searchable section, a grant of "All chats", a grant of three addresses, the
//! `exclusive_conflict` refusal, and an old-reader control (the choices reply
//! without the optional members, and a grant built from it).
//!
//! To record, set `CEREBELLUM_RECORD_ABILITY_SAMPLES` to a directory; the test
//! writes the files there instead of checking them. Copy them into
//! `tests/vectors/ability-access-v1/management/messages/` and add their lines
//! to that folder's `SHA256SUMS`.

use super::*;
use std::path::PathBuf;

const MESSAGES: &str = "@cortexkit/ability-messages";
const RECORD: &str = "CEREBELLUM_RECORD_ABILITY_SAMPLES";

const GIVEN: [&str; 10] = [
    "Ada", "Bea", "Cyd", "Dev", "Eli", "Fay", "Gus", "Hal", "Ivy", "Jon",
];
const FAMILY: [&str; 20] = [
    "Abbott", "Baker", "Carter", "Diaz", "Evans", "Fischer", "Garcia", "Hughes", "Ito", "Jensen",
    "Kowalski", "Lopez", "Moreau", "Nakamura", "Okafor", "Patel", "Quinn", "Rossi", "Silva",
    "Tanaka",
];

/// A synthetic Messages offer: "All chats", 240 addresses labelled by Contacts,
/// and 60 addresses on no card, labelled by address. The settings page marks
/// those as not in Contacts.
fn addresses() -> Vec<ScopeChoice> {
    let choice = |id: String, label: String, detail: Option<String>| ScopeChoice {
        id,
        label,
        account: None,
        kind: None,
        detail,
    };
    let mut choices = vec![choice("all".into(), "All chats".into(), None)];
    let names = FAMILY
        .iter()
        .flat_map(|family| GIVEN.iter().map(move |given| (*given, *family)));
    for (n, (given, family)) in names.enumerate() {
        let label = format!("{given} {family}");
        let phone = format!("+1555011{n:04}");
        choices.push(choice(format!("h:{phone}"), label.clone(), Some(phone)));
        if n % 5 == 0 {
            let email = format!(
                "{}.{}@example.com",
                given.to_lowercase(),
                family.to_lowercase()
            );
            choices.push(choice(format!("h:{email}"), label, Some(email)));
        }
    }
    for n in 0..40 {
        let number = format!("+1555010{n:04}");
        choices.push(choice(format!("h:{number}"), number, None));
    }
    for n in 0..20 {
        let address = format!("friend{n:03}@example.org");
        choices.push(choice(format!("h:{address}"), address, None));
    }
    choices
}

/// Writes each body to the recording directory, or checks it against the
/// vector and its checksum.
struct Recorder(Option<PathBuf>);

impl Recorder {
    fn file(&self, name: &str, body: &[u8]) {
        match &self.0 {
            Some(dir) => {
                let path = dir.join(format!("{name}.json"));
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, [body, b"\n"].concat()).unwrap();
            }
            None => assert_eq!(
                std::str::from_utf8(&vector(&format!("messages/{name}"))).unwrap(),
                std::str::from_utf8(body).unwrap(),
                "{name}"
            ),
        }
    }
}

fn frame(body: &[u8]) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        CHANNEL,
        EPOCH,
        CORR,
        body.to_vec(),
    )
    .unwrap()
}

async fn response(outgoing: &mut mpsc::Receiver<Frame>) -> Vec<u8> {
    let reply = grant::recv(outgoing).await;
    assert_eq!(
        (
            reply.header.ty,
            reply.header.channel,
            reply.header.epoch,
            reply.header.corr
        ),
        (FrameType::Response, CHANNEL, EPOCH, CORR),
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    reply.body.to_vec()
}

fn saved_picks(f: &Fixture) -> Vec<String> {
    let grant = f.store().snapshot(AGENT, MESSAGES).unwrap();
    let mut picks = grant.row.unwrap().picks.stores[Token::Messages.as_str()].clone();
    picks.sort();
    picks
}

#[tokio::test]
async fn messages_address_picks_match_the_recorded_samples() {
    let record = Recorder(std::env::var_os(RECORD).map(PathBuf::from));
    let f = Fixture::on(Platform::MacOs, addresses());
    let (writer, mut outgoing) = mpsc::channel(8);

    let choices = serde_json::to_vec(
        &json!({"method": CHOICES, "params": {"agent_id": AGENT, "ability": MESSAGES}}),
    )
    .unwrap();
    record.file("choices.request", &choices);
    crate::handle_frame(frame(&choices), &writer, &f.planes)
        .await
        .unwrap();
    let body = response(&mut outgoing).await;
    record.file("choices.reply", &body);
    let reply: Value = serde_json::from_slice(&body).unwrap();
    let section = &reply["result"]["sections"][0];
    let options = section["options"].as_array().unwrap();
    assert_eq!(options.len(), 301);
    assert_eq!(options[0]["label"], "All chats");
    let all = options[0]["id"].clone();
    assert_eq!(section["default"], json!([all]));
    assert_eq!(section["exclusive"], json!([all]));
    assert_eq!(section["searchable"], true);
    assert_eq!(section["empty"], "No chats yet.");
    let labels: Vec<_> = options[1..]
        .iter()
        .map(|option| option["label"].as_str().unwrap().to_lowercase())
        .collect();
    assert!(labels.windows(2).all(|pair| pair[0] <= pair[1]));
    // An address on no card says so; one on a card shows the address.
    assert!(options[0].get("detail").is_none());
    for option in &options[1..] {
        let label = option["label"].as_str().unwrap();
        let unmatched = label.starts_with('+') || label.starts_with("friend");
        assert_eq!(
            option["detail"] == "No matching contact",
            unmatched,
            "{option}"
        );
    }
    let id_of = |label: &str| {
        options
            .iter()
            .find(|option| option["label"] == label)
            .unwrap_or_else(|| panic!("{label} not offered"))["id"]
            .clone()
    };
    assert_eq!(
        options
            .iter()
            .filter(|option| option["label"] == "Ada Abbott")
            .map(|option| option["detail"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["+15550110000", "ada.abbott@example.com"]
    );
    let three = [
        id_of("Ada Abbott"),
        id_of("+15550100007"),
        id_of("friend019@example.org"),
    ];
    let digest = reply["result"]["reach_digest"].clone();
    let grant_request = |picks: Value| {
        serde_json::to_vec(&json!({"method": GRANT, "params": {
            "agent_id": AGENT, "ability": MESSAGES, "reach_digest": digest,
            "picks": {"conversation": picks}}}))
        .unwrap()
    };

    // "All chats" with anyone else is refused before the operator is asked.
    let conflict = grant_request(json!([all, three[0]]));
    record.file("exclusive_conflict.request", &conflict);
    crate::handle_frame(frame(&conflict), &writer, &f.planes)
        .await
        .unwrap();
    let body = response(&mut outgoing).await;
    record.file("exclusive_conflict.reply", &body);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        invalid("picks", "exclusive_conflict")
    );
    grant::assert_no_effect(&f, MESSAGES);

    for (name, summary, picks, saved) in [
        (
            "grant.all",
            "Turn on Messages for this Fonso (all chats)",
            json!([all]),
            vec!["all"],
        ),
        (
            "grant.people",
            "Turn on Messages for this Fonso: “Ada Abbott”, “+15550100007” and “friend019@example.org”",
            json!(three),
            vec![
                "h:+15550100007",
                "h:+15550110000",
                "h:friend019@example.org",
            ],
        ),
    ] {
        let request = grant_request(picks);
        record.file(&format!("{name}.request"), &request);
        crate::handle_frame(frame(&request), &writer, &f.planes)
            .await
            .unwrap();
        let corr = grant::confirmation(&mut outgoing, summary).await;
        grant::allow(&f, corr);
        let body = response(&mut outgoing).await;
        record.file(&format!("{name}.reply"), &body);
        assert_eq!(saved_picks(&f), saved, "{name}");
    }

    // A reader that predates the optional members sees the same reply without
    // them, and a grant it builds from that reply still succeeds.
    let mut old = reply.clone();
    for section in old["result"]["sections"].as_array_mut().unwrap() {
        let section = section.as_object_mut().unwrap();
        for member in ["default", "exclusive", "searchable", "empty"] {
            assert!(section.remove(member).is_some(), "{member}");
        }
        for option in section["options"].as_array_mut().unwrap() {
            option.as_object_mut().unwrap().remove("detail");
        }
    }
    record.file(
        "choices.old-reader.reply",
        &serde_json::to_vec(&old).unwrap(),
    );
    let options = &old["result"]["sections"][0]["options"];
    let request = serde_json::to_vec(&json!({"method": GRANT, "params": {
        "agent_id": AGENT, "ability": MESSAGES,
        "reach_digest": old["result"]["reach_digest"],
        "picks": {"conversation": [options[1]["id"], options[2]["id"]]}}}))
    .unwrap();
    record.file("grant.old-reader.request", &request);
    crate::handle_frame(frame(&request), &writer, &f.planes)
        .await
        .unwrap();
    let summary = "Turn on Messages for this Fonso: “+15550100000” and “+15550100001”";
    let corr = grant::confirmation(&mut outgoing, summary).await;
    grant::allow(&f, corr);
    let body = response(&mut outgoing).await;
    record.file("grant.old-reader.reply", &body);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"result": {"state": "granted"}})
    );
    assert_eq!(saved_picks(&f), ["h:+15550100000", "h:+15550100001"]);
    assert!(outgoing.try_recv().is_err());
}

/// A Messages grant saved by an earlier macOS build picked chats. Its chat ids
/// here are literally `all` and a current address id, yet it grants nothing:
/// the section comes back explicitly empty with no "All chats" default, and an
/// option id from an offer made before the change is not offered. "All chats"
/// is preselected only when no grant is saved, as the first sample shows.
#[tokio::test]
async fn an_earlier_messages_grant_must_be_picked_again_and_matches_the_recorded_samples() {
    let record = Recorder(std::env::var_os(RECORD).map(PathBuf::from));
    let f = Fixture::on(Platform::MacOs, addresses());
    f.set_earlier_macos_grant(Token::Messages, &["all", "h:+15550110000"]);
    let earlier = f.saved_row(MESSAGES);
    let (writer, mut outgoing) = mpsc::channel(8);
    let send = |body: Vec<u8>| {
        let writer = writer.clone();
        let planes = &f.planes;
        async move {
            crate::handle_frame(frame(&body), &writer, planes)
                .await
                .unwrap();
        }
    };

    for (method, params) in [
        (GET, json!({"agent_id": AGENT, "ability": MESSAGES})),
        (LIST, json!({"agent_id": AGENT})),
    ] {
        send(serde_json::to_vec(&json!({"method": method, "params": params})).unwrap()).await;
        let reply: Value = serde_json::from_slice(&response(&mut outgoing).await).unwrap();
        let state = match method {
            GET => &reply["result"]["state"],
            _ => &reply["result"]["abilities"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["ability"] == MESSAGES)
                .unwrap()["state"],
        };
        assert_eq!(state, "none", "{method}");
    }

    send(vector("messages/choices.request")).await;
    let body = response(&mut outgoing).await;
    record.file("choices.earlier-grant.reply", &body);
    let reply: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(reply["result"]["picks"], json!({"conversation": []}));
    let section = &reply["result"]["sections"][0];
    assert!(section.get("default").is_none(), "{}", section["default"]);
    let options = section["options"].as_array().unwrap();
    assert_eq!(options.len(), 301);
    assert_eq!(options[0]["label"], "All chats");
    assert_eq!(section["exclusive"], json!([options[0]["id"]]));
    assert_eq!(section["max"], 301);

    // "All chats" from an offer made before the change names no option now.
    let stale = serde_json::to_vec(&json!({"method": GRANT, "params": {
        "agent_id": AGENT, "ability": MESSAGES,
        "reach_digest": reply["result"]["reach_digest"],
        "picks": {"conversation": [earlier_option_id(Token::Messages, "all")]}}}))
    .unwrap();
    record.file("grant.earlier-offer.request", &stale);
    send(stale).await;
    let body = response(&mut outgoing).await;
    record.file("grant.earlier-offer.reply", &body);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        invalid("picks", "not_offered")
    );
    assert_eq!(f.saved_row(MESSAGES), earlier);

    // Picking "All chats" again grants it, and it stays picked.
    let fresh = serde_json::to_vec(&json!({"method": GRANT, "params": {
        "agent_id": AGENT, "ability": MESSAGES,
        "reach_digest": reply["result"]["reach_digest"],
        "picks": {"conversation": [options[0]["id"]]}}}))
    .unwrap();
    send(fresh).await;
    let corr =
        grant::confirmation(&mut outgoing, "Turn on Messages for this Fonso (all chats)").await;
    grant::allow(&f, corr);
    assert_eq!(
        serde_json::from_slice::<Value>(&response(&mut outgoing).await).unwrap(),
        json!({"result": {"state": "granted"}})
    );
    assert_eq!(saved_picks(&f), ["all"]);
    let saved = f.saved_row(MESSAGES);
    assert_eq!(
        (&saved["reach"]["stores"], &saved["picks"]["stores"]),
        (
            &json!(["macos:messages.people/v1"]),
            &json!({"macos:messages.people/v1": ["all"]})
        )
    );
    send(vector("messages/choices.request")).await;
    let regranted: Value = serde_json::from_slice(&response(&mut outgoing).await).unwrap();
    assert_eq!(
        regranted["result"]["picks"],
        json!({"conversation": [options[0]["id"]]})
    );
    // The saved pick carries the selection; with a grant saved, no default.
    assert!(regranted["result"]["sections"][0].get("default").is_none());
    assert!(outgoing.try_recv().is_err());
}

async fn send_choices(f: &Fixture, writer: &mpsc::Sender<Frame>) {
    crate::handle_frame(
        frame(&vector("messages/choices.request")),
        writer,
        &f.planes,
    )
    .await
    .unwrap();
}

/// Save a current Messages grant of `ids`, reaching `stores`.
fn save_messages(f: &Fixture, ability: &str, stores: Vec<String>, ids: &[&str]) {
    let version =
        AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Messages)).unwrap());
    let row = GrantRow {
        agent_id: AGENT.into(),
        ability: ability.into(),
        reach: crate::ability_grants::Reach {
            mail_address: false,
            app_commands: vec![],
            apps: vec![],
            sites: vec![],
            stores,
        },
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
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
        granted_at_ms: 1,
        machine_uuid: None,
    };
    let stamp = f.store().snapshot(AGENT, ability).unwrap().stamp;
    f.store().compare_and_write(row, stamp).unwrap().unwrap();
}

/// A saved grant never starts from the "All chats" default, whether it is
/// current, covers or not, or names addresses that no chat names any more. Its
/// saved addresses are always listed and picked.
#[tokio::test]
async fn a_saved_messages_grant_never_defaults_to_all_chats_and_keeps_what_survives() {
    let record = Recorder(std::env::var_os(RECORD).map(PathBuf::from));
    let f = Fixture::on(Platform::MacOs, addresses());
    let (writer, mut outgoing) = mpsc::channel(8);
    let messages = vec![Token::Messages.as_str().to_owned()];
    let ada = "h:+15550110000";
    let bea = "h:+15550110001";

    // One address is still listed and an old card pick is never offered:
    // exactly the address comes back, and nothing else is preselected.
    save_messages(&f, MESSAGES, messages.clone(), &[ada, "p:gone"]);
    send_choices(&f, &writer).await;
    let reply: Value = serde_json::from_slice(&response(&mut outgoing).await).unwrap();
    let section = &reply["result"]["sections"][0];
    let id_of = |address: &str| {
        section["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["detail"] == address)
            .unwrap()["id"]
            .clone()
    };
    assert!(section.get("default").is_none());
    assert_eq!(
        reply["result"]["picks"],
        json!({"conversation": [id_of("+15550110000")]})
    );

    // An older pick holds the address as Messages stored it. It grants the
    // address, so the settings show the address as picked. A number without
    // the plus sign is another address, and an old card pick is none.
    for (saved, picked) in [
        ("h:+1 (555) 011-0000", Some("+15550110000")),
        ("h: +15550110000", Some("+15550110000")),
        ("h:15550110000", Some("15550110000")),
        ("p:+15550110000", None),
    ] {
        save_messages(&f, MESSAGES, messages.clone(), &[saved]);
        send_choices(&f, &writer).await;
        let reply: Value = serde_json::from_slice(&response(&mut outgoing).await).unwrap();
        let options = reply["result"]["sections"][0]["options"]
            .as_array()
            .unwrap();
        let expected: Vec<_> = options
            .iter()
            .filter(|option| {
                picked.is_some_and(|address| {
                    option["label"] == address || option["detail"] == address
                })
            })
            .map(|option| &option["id"])
            .collect();
        assert_eq!(expected.len(), usize::from(picked.is_some()), "{saved}");
        assert_eq!(
            reply["result"]["picks"],
            json!({"conversation": expected}),
            "{saved}"
        );
    }

    // No chat names the saved addresses any more, but they still grant: both
    // are listed and picked, and "All chats" is not preselected.
    save_messages(&f, MESSAGES, messages.clone(), &[ada, bea]);
    f.choices
        .lock()
        .unwrap()
        .retain(|choice| choice.id != ada && choice.id != bea);
    send_choices(&f, &writer).await;
    let body = response(&mut outgoing).await;
    record.file("choices.saved-gone.reply", &body);
    let reply: Value = serde_json::from_slice(&body).unwrap();
    let section = &reply["result"]["sections"][0];
    assert_eq!(section["options"][0]["label"], "All chats");
    assert_eq!(section["exclusive"], json!([section["options"][0]["id"]]));
    assert!(section.get("default").is_none());
    let still_picked: Vec<_> = section["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|option| {
            ["+15550110000", "+15550110001"]
                .iter()
                .any(|a| option["label"] == *a)
        })
        .map(|option| option["id"].clone())
        .collect();
    assert_eq!(still_picked.len(), 2);
    assert_eq!(
        reply["result"]["picks"],
        json!({"conversation": still_picked})
    );
    let regrant = json!({"method": GRANT, "params": {
        "agent_id": AGENT, "ability": MESSAGES,
        "reach_digest": reply["result"]["reach_digest"],
        "picks": {"conversation": [still_picked[0]]}}});
    let get = serde_json::to_vec(
        &json!({"method": GET, "params": {"agent_id": AGENT, "ability": MESSAGES}}),
    )
    .unwrap();
    crate::handle_frame(frame(&get), &writer, &f.planes)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&response(&mut outgoing).await).unwrap(),
        json!({"result": {"state": "granted"}})
    );
    // Saving the list again with one of them keeps that one.
    crate::handle_frame(
        frame(&serde_json::to_vec(&regrant).unwrap()),
        &writer,
        &f.planes,
    )
    .await
    .unwrap();
    let summary = "Turn on Messages for this Fonso: “+15550110000”";
    let corr = grant::confirmation(&mut outgoing, summary).await;
    grant::allow(&f, corr);
    response(&mut outgoing).await;
    assert_eq!(saved_picks(&f), [ada]);

    // A grant that does not cover (here it never reached Messages) but saved
    // a pick for it: no default, and the pick is not carried over, since the
    // row never reached the scope.
    save_messages(&f, MESSAGES, vec![], &[ada]);
    *f.choices.lock().unwrap() = addresses();
    send_choices(&f, &writer).await;
    let reply: Value = serde_json::from_slice(&response(&mut outgoing).await).unwrap();
    assert!(reply["result"]["sections"][0].get("default").is_none());
    assert_eq!(reply["result"]["picks"], json!({"conversation": []}));

    // A grant that reached neither the scope nor picked in it leaves the
    // default for this new scope, and no picks member.
    let mut row = f.store().snapshot(AGENT, MESSAGES).unwrap();
    let mut fresh = row.row.take().unwrap();
    fresh.picks.stores.clear();
    fresh.reach.stores.clear();
    fresh.machine_uuid = None;
    f.store()
        .compare_and_write(fresh, row.stamp)
        .unwrap()
        .unwrap();
    send_choices(&f, &writer).await;
    let reply: Value = serde_json::from_slice(&response(&mut outgoing).await).unwrap();
    let section = &reply["result"]["sections"][0];
    assert_eq!(section["default"], json!([section["options"][0]["id"]]));
    assert!(reply["result"].get("picks").is_none());
    assert!(outgoing.try_recv().is_err());
}

/// A package reaching an app and Messages, with a saved grant that reached
/// Messages but not the app: the grant no longer covers, yet its surviving
/// addresses come back exactly, the app section is not picked, and "All chats"
/// is not preselected.
#[tokio::test]
async fn a_non_covering_messages_grant_keeps_its_surviving_addresses_without_a_default() {
    const CHATS: &str = "@example/ability-chats";
    let mut f = Fixture::on(Platform::MacOs, addresses());
    let mut manifest: Value = serde_json::from_slice(builtin_manifest(Token::Messages)).unwrap();
    manifest["name"] = json!(CHATS);
    manifest["reach"]["apps"] =
        json!([{"title": "Chats", "macos": {"bundle_id": "com.example.chats"}}]);
    Arc::get_mut(&mut f.planes.management)
        .unwrap()
        .abilities
        .ability_access_fixture
        .resolve = Some(Box::new(move |name| {
        (name == CHATS).then(|| parse_builtin(&serde_json::to_vec(&manifest).unwrap()).unwrap())
    }));
    let ada = "h:+15550110000";
    save_messages(
        &f,
        CHATS,
        vec![Token::Messages.as_str().into()],
        &[ada, "p:gone"],
    );

    let (writer, mut outgoing) = mpsc::channel(8);
    for (method, expected) in [
        (GET, Some(json!({"result": {"state": "none"}}))),
        (CHOICES, None),
    ] {
        let request = serde_json::to_vec(
            &json!({"method": method, "params": {"agent_id": AGENT, "ability": CHATS}}),
        )
        .unwrap();
        crate::handle_frame(frame(&request), &writer, &f.planes)
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&response(&mut outgoing).await).unwrap();
        if let Some(expected) = expected {
            assert_eq!(reply, expected);
            continue;
        }
        let sections = reply["result"]["sections"].as_array().unwrap();
        assert_eq!(
            sections.iter().map(|s| &s["key"]).collect::<Vec<_>>(),
            ["apps", "conversation"]
        );
        let conversation = &sections[1];
        assert!(conversation.get("default").is_none());
        let ada_id = &conversation["options"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["detail"] == "+15550110000")
            .unwrap()["id"];
        assert_eq!(reply["result"]["picks"], json!({"conversation": [ada_id]}));
    }
    assert!(outgoing.try_recv().is_err());
}
