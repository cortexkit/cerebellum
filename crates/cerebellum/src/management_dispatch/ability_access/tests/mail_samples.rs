//! Synthetic wire samples for Mail account picks on macOS: two accounts
//! with the same name told apart by their address (`detail`), and a control
//! recorded from a source that sends no detail, as a client that predates
//! `detail` sees the same offer. Run with
//! `CEREBELLUM_WRITE_ABILITY_ACCESS_VECTORS=1` to rewrite the files, then
//! refresh their lines in `SHA256SUMS`; normal runs compare exact bytes.

use super::*;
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
/// listed in `SHA256SUMS`.
fn write_or_compare(name: &str, body: &[u8]) {
    let relative = format!("management/mail/{name}.json");
    let path = vectors_dir().join(&relative);
    let mut bytes = body.to_vec();
    bytes.push(b'\n');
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
/// "Gmail". With `detail`, each carries its address as Mail's helper sends it.
fn mail_fixture(detail: bool) -> Fixture {
    let mut f = Fixture::new();
    *f.choices.lock().unwrap() = [(ACCOUNT_A, "a@example.test"), (ACCOUNT_B, "b@example.test")]
        .map(|(id, address)| ScopeChoice {
            detail: detail.then(|| address.into()),
            id: id.into(),
            label: "Gmail".into(),
            account: None,
            kind: None,
        })
        .into();
    Arc::get_mut(&mut f.planes.management).unwrap().abilities =
        crate::ability::AbilityPlane::for_access_tests(
            Platform::MacOs,
            f.choices.clone(),
            f.source_calls.clone(),
        );
    f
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
