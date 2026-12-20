//! Synthetic wire samples for Mail account picks on macOS: two accounts
//! with the same name distinguished by their addresses, plus controls for
//! clients that ignore the optional `detail` field. Run with
//! `CEREBELLUM_WRITE_ABILITY_ACCESS_VECTORS=1` to rewrite the files, then
//! refresh their lines in `SHA256SUMS`; normal runs compare exact bytes.

use super::*;
use cerebellum_ability::mailboxes::MacMailPick;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const WRITE_VECTORS: &str = "CEREBELLUM_WRITE_ABILITY_ACCESS_VECTORS";
const MAIL: &str = "@cortexkit/ability-mail";
const SUMMARY: &str = "Turn on Mail for this Fonso";
const ACCOUNT_A: &str = "11111111-AAAA-4AAA-8AAA-111111111111";
const ACCOUNT_B: &str = "22222222-BBBB-4BBB-8BBB-222222222222";

fn vectors_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors/ability-access-v1")
}

/// Write the frame body (plus a final newline for editors) when recording,
/// otherwise require the recorded file to match it byte for byte and to be
/// listed in `SHA256SUMS`. Setting `CEREBELLUM_RECORD_ABILITY_SAMPLES` to a
/// directory writes the files under `mail/` there instead, for a checkout
/// whose vectors folder cannot be written.
fn write_or_compare(name: &str, body: &[u8]) {
    let relative = format!("management/mail/{name}.json");
    let path = vectors_dir().join(&relative);
    let mut bytes = body.to_vec();
    bytes.push(b'\n');
    if let Some(dir) = std::env::var_os("CEREBELLUM_RECORD_ABILITY_SAMPLES") {
        let path = PathBuf::from(dir).join(format!("mail/{name}.json"));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &bytes).unwrap();
        return;
    }
    if std::env::var(WRITE_VECTORS).is_ok_and(|value| value == "1") {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, &bytes).unwrap();
        return;
    }
    let recorded = fs::read(&path).unwrap_or_else(|error| panic!("{relative}: {error}"));
    assert_eq!(
        String::from_utf8_lossy(&recorded),
        String::from_utf8_lossy(&bytes),
        "{relative} drifted; rerun with {WRITE_VECTORS}=1 and review the wire diff"
    );
    let checksum = format!("{:x}  {relative}", Sha256::digest(&recorded));
    assert!(
        fs::read_to_string(vectors_dir().join("SHA256SUMS"))
            .unwrap()
            .lines()
            .any(|line| line == checksum),
        "{relative} does not match SHA256SUMS"
    );
}

/// The built-in Mail ability on macOS, offering two accounts both named
/// "Gmail". These controls vary only whether the source sends `detail`.
fn mail_fixture(detail: bool) -> Fixture {
    Fixture::on(
        Platform::MacOs,
        [(ACCOUNT_A, "a@example.test"), (ACCOUNT_B, "b@example.test")]
            .map(|(id, address)| ScopeChoice {
                detail: detail.then(|| address.into()),
                id: id.into(),
                label: "Gmail".into(),
                account: None,
                kind: None,
            })
            .into(),
    )
}

fn frame(body: &[u8]) -> Frame {
    Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        1,
        7,
        body.to_vec(),
    )
    .unwrap()
}

/// Send one request and return the raw body of its response.
async fn roundtrip(f: &Fixture, body: &[u8], confirm: bool) -> Vec<u8> {
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(frame(body), &writer, &f.planes)
        .await
        .unwrap();
    if confirm {
        let corr = grant::confirmation(&mut outgoing, SUMMARY).await;
        grant::allow(f, corr);
    }
    let reply = grant::recv(&mut outgoing).await;
    assert_eq!(
        (reply.header.ty, reply.header.channel, reply.header.corr),
        (FrameType::Response, 19, 7),
        "{}",
        String::from_utf8_lossy(&reply.body)
    );
    assert!(outgoing.try_recv().is_err(), "unexpected extra frame");
    reply.body.to_vec()
}

fn options(reply: &[u8]) -> Vec<Value> {
    let reply: Value = serde_json::from_slice(reply).unwrap();
    let [section] = reply["result"]["sections"].as_array().unwrap().as_slice() else {
        panic!("one Mail section: {reply}");
    };
    assert_eq!(
        (&section["key"], &section["label"], &section["item_noun"]),
        (
            &json!("mailbox"),
            &json!("Accounts it may read"),
            &json!("account")
        )
    );
    section["options"].as_array().unwrap().clone()
}

#[tokio::test]
async fn mail_account_picks_match_the_recorded_samples_with_and_without_detail() {
    let choices_request = serde_json::to_vec(
        &json!({"method": CHOICES, "params": {"ability": MAIL, "agent_id": AGENT}}),
    )
    .unwrap();
    write_or_compare("choices.request", &choices_request);

    let with_detail = mail_fixture(true);
    let detailed = roundtrip(&with_detail, &choices_request, false).await;
    write_or_compare("choices.reply", &detailed);
    let control = mail_fixture(false);
    let plain = roundtrip(&control, &choices_request, false).await;
    write_or_compare("choices.no-detail.reply", &plain);

    // Same title, told apart by the address; the control has no detail and
    // otherwise the same options, ids and order.
    let detailed_options = options(&detailed);
    let plain_options = options(&plain);
    assert_eq!(
        detailed_options
            .iter()
            .map(|option| (&option["label"], &option["detail"]))
            .collect::<Vec<_>>(),
        [
            (&json!("Gmail · 1"), &json!("a@example.test")),
            (&json!("Gmail · 2"), &json!("b@example.test")),
        ]
    );
    for (detailed, plain) in detailed_options.iter().zip(&plain_options) {
        assert!(plain.get("detail").is_none(), "{plain}");
        let mut without = detailed.clone();
        without.as_object_mut().unwrap().remove("detail");
        assert_eq!(&without, plain);
    }

    // A client that predates `detail` picks the second account from the
    // control reply and submits it to the current handler, whose source does
    // send detail. The grant stands and saves that same account.
    let plain_reply: Value = serde_json::from_slice(&plain).unwrap();
    let grant_request = serde_json::to_vec(&json!({"method": GRANT, "params": {
        "ability": MAIL,
        "agent_id": AGENT,
        "picks": {"mailbox": [plain_options[1]["id"]]},
        "reach_digest": plain_reply["result"]["reach_digest"],
    }}))
    .unwrap();
    write_or_compare("grant.request", &grant_request);
    write_or_compare(
        "grant.reply",
        &roundtrip(&with_detail, &grant_request, true).await,
    );
    let row = with_detail
        .store()
        .snapshot(AGENT, MAIL)
        .unwrap()
        .row
        .unwrap();
    assert_eq!(
        row.picks.stores,
        [(Token::Mail.as_str().into(), vec![ACCOUNT_B.to_owned()])].into()
    );
    let granted = roundtrip(&with_detail, &choices_request, false).await;
    write_or_compare("choices.granted.reply", &granted);
    let granted: Value = serde_json::from_slice(&granted).unwrap();
    assert_eq!(
        granted["result"]["picks"],
        json!({"mailbox": [detailed_options[1]["id"]]})
    );
}

/// When names collide, the helper includes the address in the label itself.
/// Even a client that ignores detail must be able to identify both accounts.
#[tokio::test]
async fn same_name_mail_accounts_are_distinct_without_a_second_line() {
    let f = mail_fixture(true);
    for choice in f.choices.lock().unwrap().iter_mut() {
        choice.label = format!("Gmail · {}", choice.detail.take().unwrap());
    }
    let request = serde_json::to_vec(
        &json!({"method": CHOICES, "params": {"ability": MAIL, "agent_id": AGENT}}),
    )
    .unwrap();
    let reply = roundtrip(&f, &request, false).await;
    write_or_compare("choices.same-name.reply", &reply);
    let offered = options(&reply);
    assert_eq!(offered.len(), 2);
    assert_eq!(offered[0]["label"], "Gmail · a@example.test");
    assert_eq!(offered[1]["label"], "Gmail · b@example.test");
    assert!(offered.iter().all(|o| o.get("detail").is_none()));
    assert_ne!(offered[0]["id"], offered[1]["id"]);
    let grant = fs::read(vectors_dir().join("management/mail/grant.request.json")).unwrap();
    let saved = roundtrip(&f, &grant, true).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({"result":{"state":"granted"}})
    );
    let row = f.store().snapshot(AGENT, MAIL).unwrap().row.unwrap();
    assert_eq!(
        row.picks.stores,
        [(Token::Mail.as_str().into(), vec![ACCOUNT_B.to_owned()])].into()
    );
}

#[tokio::test]
async fn a_mail_identity_edit_after_confirmation_is_requested_requires_a_fresh_pick() {
    let choice = |name: &str, address: &str| ScopeChoice {
        id: MacMailPick::encode(ACCOUNT_A, name, address).unwrap(),
        label: name.into(),
        detail: Some(address.into()),
        account: None,
        kind: None,
    };
    let name = "Work";
    let old = choice(name, "old@example.test");
    let new = choice(name, "new@example.test");
    let f = Fixture::on(Platform::MacOs, vec![old]);
    let choices_request = serde_json::to_vec(
        &json!({"method": CHOICES, "params": {"ability": MAIL, "agent_id": AGENT}}),
    )
    .unwrap();
    let grant_request = |choices: &[u8]| {
        let offer: Value = serde_json::from_slice(choices).unwrap();
        serde_json::to_vec(&json!({"method": GRANT, "params": {
            "ability": MAIL,
            "agent_id": AGENT,
            "picks": {"mailbox": [options(choices)[0]["id"]]},
            "reach_digest": offer["result"]["reach_digest"],
        }}))
        .unwrap()
    };

    let old_offer = roundtrip(&f, &choices_request, false).await;
    let old_request = grant_request(&old_offer);
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(frame(&old_request), &writer, &f.planes)
        .await
        .unwrap();
    let corr = grant::confirmation(&mut outgoing, SUMMARY).await;
    *f.choices.lock().unwrap() = vec![new.clone()];
    grant::allow(&f, corr);
    let reply: Value = serde_json::from_slice(&grant::recv(&mut outgoing).await.body).unwrap();
    assert_eq!(reply, refusal("ability_changed"));
    assert!(f.store().snapshot(AGENT, MAIL).unwrap().row.is_none());

    let refused = roundtrip(&f, &old_request, false).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&refused).unwrap(),
        invalid("picks", "not_offered")
    );
    let fresh = roundtrip(&f, &choices_request, false).await;
    assert_ne!(options(&old_offer)[0]["id"], options(&fresh)[0]["id"]);
    let saved = roundtrip(&f, &grant_request(&fresh), true).await;
    assert_eq!(
        serde_json::from_slice::<Value>(&saved).unwrap(),
        json!({"result":{"state":"granted"}})
    );
    let saved = f.saved_row(MAIL);
    assert_eq!(
        saved["picks"]["stores"],
        json!({"macos:mail.accounts/v1":[new.id]})
    );
    let stored = saved.to_string();
    assert!(!stored.contains(name));
    assert!(!stored.contains("@example.test"));
}

/// A Mail grant saved by an earlier macOS build picked mailboxes. Its saved id
/// here equals a current account id, yet it grants nothing and preselects
/// nothing: the section must be picked again. An option id from an offer made
/// before the change is not offered, and a fresh grant works as usual.
#[tokio::test]
async fn an_earlier_mail_grant_must_be_picked_again_and_matches_the_recorded_samples() {
    let f = mail_fixture(true);
    f.set_earlier_macos_grant(Token::Mail, &[ACCOUNT_A]);
    let earlier = f.saved_row(MAIL);
    let request = |method: &str| {
        serde_json::to_vec(
            &json!({"method": method, "params": {"ability": MAIL, "agent_id": AGENT}}),
        )
        .unwrap()
    };
    let reply = |body: Vec<u8>| serde_json::from_slice::<Value>(&body).unwrap();
    let not_granted = json!({"result": {"state": "none"}});
    assert_eq!(
        reply(roundtrip(&f, &request(GET), false).await),
        not_granted
    );
    let listed = reply(
        roundtrip(
            &f,
            &serde_json::to_vec(&json!({"method": LIST, "params": {"agent_id": AGENT}})).unwrap(),
            false,
        )
        .await,
    );
    let entry = listed["result"]["abilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["ability"] == MAIL)
        .unwrap()
        .clone();
    assert_eq!(entry["state"], "none");

    // A write for another ability leaves the earlier row as it was saved.
    f.seed(true, &["live"]);
    assert_eq!(f.saved_row(MAIL), earlier);

    let choices = roundtrip(&f, &request(CHOICES), false).await;
    write_or_compare("choices.earlier-grant.reply", &choices);
    let choices = reply(choices);
    assert_eq!(choices["result"]["picks"], json!({"mailbox": []}));
    let options = options(&serde_json::to_vec(&choices).unwrap());
    assert_eq!(options.len(), 2);

    // A pick from an offer made before the change names no current option.
    let stale = serde_json::to_vec(&json!({"method": GRANT, "params": {
        "ability": MAIL,
        "agent_id": AGENT,
        "picks": {"mailbox": [earlier_option_id(Token::Mail, ACCOUNT_B)]},
        "reach_digest": choices["result"]["reach_digest"],
    }}))
    .unwrap();
    write_or_compare("grant.earlier-offer.request", &stale);
    let refused = roundtrip(&f, &stale, false).await;
    write_or_compare("grant.earlier-offer.reply", &refused);
    assert_eq!(reply(refused), invalid("picks", "not_offered"));
    assert_eq!(f.saved_row(MAIL), earlier);

    // A fresh pick of the same account the earlier row names grants it.
    let fresh = serde_json::to_vec(&json!({"method": GRANT, "params": {
        "ability": MAIL,
        "agent_id": AGENT,
        "picks": {"mailbox": [options[0]["id"]]},
        "reach_digest": choices["result"]["reach_digest"],
    }}))
    .unwrap();
    assert_eq!(
        reply(roundtrip(&f, &fresh, true).await),
        json!({"result": {"state": "granted"}})
    );
    assert_eq!(
        reply(roundtrip(&f, &request(GET), false).await),
        json!({"result": {"state": "granted"}})
    );
    let regranted = reply(roundtrip(&f, &request(CHOICES), false).await);
    assert_eq!(
        regranted["result"]["picks"],
        json!({"mailbox": [options[0]["id"]]})
    );
    let saved = f.saved_row(MAIL);
    assert_eq!(
        (&saved["reach"]["stores"], &saved["picks"]["stores"]),
        (
            &json!(["macos:mail.accounts/v1"]),
            &json!({"macos:mail.accounts/v1": [ACCOUNT_A]})
        )
    );

    // A reader that predates the private names finds no Mail grant it can use.
    let earlier_reader =
        AbilityGrants::at_data_home_on(f.home.path(), Some("machine".into()), Platform::Linux);
    let row = earlier_reader.snapshot(AGENT, MAIL).unwrap().row.unwrap();
    let version =
        AbilityVersion::from_package(&parse_builtin(builtin_manifest(Token::Mail)).unwrap());
    assert!(!row.covers(&version.reach, version.acts));
}
