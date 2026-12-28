//! Wire samples for discovering and using `ability_access.grant` with
//! `params.items`. Each exchange runs through the real handler; see the README
//! beside the samples for how to check or regenerate them.

use super::grant::{allow, check_reply, recv};
use super::grant_items::{fixture, items, CALENDAR, LONG, NOTES, REMINDERS};
use super::*;
use sha2::{Digest, Sha256};
use std::{fmt::Write as _, path::Path};
use subc_protocol::manifest::ProviderRole;

const WRITE_VECTORS: &str = "CEREBELLUM_WRITE_ABILITY_ACCESS_GRANT_ITEMS_VECTORS";
const CORR: u64 = 7;

/// How the operator answers the confirmation, when one is sent.
enum Answer {
    None,
    Allow,
    Decline,
    /// Remove the fixture's "live" calendar, then allow.
    ChangeThenAllow,
}

struct Exchange {
    request: Vec<u8>,
    confirm: Option<Vec<u8>>,
    reply: Vec<u8>,
}

fn with_newline(bytes: &[u8]) -> Vec<u8> {
    // The files end in a newline for editors; it is not part of the frame body.
    let mut bytes = bytes.to_vec();
    bytes.push(b'\n');
    bytes
}

async fn capture(
    facts: AcceptedBindFacts,
    picks: &[(&str, usize)],
    edit: impl FnOnce(&mut Value),
    answer: Answer,
) -> Exchange {
    let f = fixture();
    let mut params = items(&f, picks).await;
    edit(&mut params);
    f.planes.routes.insert(19, 1, facts);
    let request = serde_json::to_vec(&json!({"method": GRANT, "params": params})).unwrap();
    let frame = Frame::build(
        FrameType::Request,
        crate::control_flags(),
        19,
        1,
        CORR,
        request.clone(),
    )
    .unwrap();
    let (writer, mut outgoing) = mpsc::channel(8);
    crate::handle_frame(frame, &writer, &f.planes)
        .await
        .unwrap();
    let confirm = match answer {
        Answer::None => None,
        answer => {
            let check = recv(&mut outgoing).await;
            assert_eq!(check.header.ty, FrameType::Request);
            let corr = check.header.corr;
            match answer {
                Answer::Decline => check_reply(
                    &f,
                    corr,
                    FrameType::Error,
                    json!({"code": "operator_declined", "message": "refused"}),
                ),
                Answer::ChangeThenAllow => {
                    f.choices
                        .lock()
                        .unwrap()
                        .retain(|choice| choice.id != "live");
                    allow(&f, corr);
                }
                _ => allow(&f, corr),
            }
            Some(with_newline(&check.body))
        }
    };
    let reply = recv(&mut outgoing).await;
    assert_eq!(
        (reply.header.ty, reply.header.corr),
        (FrameType::Response, CORR)
    );
    assert!(outgoing.try_recv().is_err(), "unexpected extra frame");
    Exchange {
        request: with_newline(&request),
        confirm,
        // This set is from before the causes, which have samples of their own.
        reply: with_newline(
            &serde_json::to_vec(&without_causes(
                serde_json::from_slice(&reply.body).unwrap(),
            ))
            .unwrap(),
        ),
    }
}

async fn list_reply() -> Vec<u8> {
    let f = Fixture::new();
    let frame = request(json!({"method": LIST, "params": params(LIST)}));
    let (writer, mut outgoing) = mpsc::channel(8);
    f.planes
        .routes
        .insert(19, 1, paired(PairedDevice::ProductionPhone));
    crate::handle_frame(frame, &writer, &f.planes)
        .await
        .unwrap();
    let reply = recv(&mut outgoing).await;
    assert_eq!(
        (reply.header.ty, reply.header.corr),
        (FrameType::Response, CORR)
    );
    assert!(outgoing.try_recv().is_err(), "unexpected extra frame");
    with_newline(&reply.body)
}

fn capability() -> Vec<u8> {
    let manifest = crate::manifest::build("cerebellum");
    let provides = &manifest.capabilities.as_ref().unwrap().provides;
    assert!(provides.iter().any(|name| name == GRANT_ITEMS_CAPABILITY));
    let Some(ProviderRole::ManagementSurface { operations, .. }) = manifest
        .provides
        .iter()
        .find(|role| matches!(role, ProviderRole::ManagementSurface { .. }))
    else {
        panic!("no management surface");
    };
    let operation = operations.iter().find(|op| op.name == GRANT).unwrap();
    with_newline(
        &serde_json::to_vec(&json!({
            "capability": GRANT_ITEMS_CAPABILITY,
            "declared_in": "capabilities.provides",
            "operation": operation,
        }))
        .unwrap(),
    )
}

fn write_or_compare(dir: &Path, name: &str, bytes: &[u8], write: bool) {
    let path = dir.join(name);
    if write {
        fs::write(path, bytes).unwrap();
    } else {
        let recorded = fs::read_to_string(path).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(
            recorded,
            std::str::from_utf8(bytes).unwrap(),
            "{name} drifted; regenerate with {WRITE_VECTORS}=1 and review the wire diff"
        );
    }
}

#[tokio::test]
async fn grant_items_samples_match_the_handler() {
    let dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("test-vectors/ability-access-grant-items-v1");
    let write = std::env::var(WRITE_VECTORS).is_ok_and(|value| value == "1");
    let three = [(CALENDAR, 0), (NOTES, 1), (REMINDERS, 1)];
    let accepted = capture(desktop(), &three, |_| {}, Answer::Allow).await;
    // A paired phone or app sends the same bodies and receives the same reply.
    for device in [PairedDevice::ProductionPhone, PairedDevice::App] {
        let paired = capture(paired(device), &three, |_| {}, Answer::Allow).await;
        assert_eq!(
            (&paired.request, &paired.confirm, &paired.reply),
            (&accepted.request, &accepted.confirm, &accepted.reply),
            "{device:?}"
        );
    }
    let invalid = capture(
        desktop(),
        &three,
        |params| params["items"][2]["reach_digest"] = json!("sha256:stale"),
        Answer::None,
    )
    .await;
    let declined = capture(desktop(), &three, |_| {}, Answer::Decline).await;
    // The "live" calendar disappears during the prompt. First only Calendar
    // picks it, then Calendar and Reminders both do.
    let changed = capture(
        desktop(),
        &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 1)],
        |_| {},
        Answer::ChangeThenAllow,
    )
    .await;
    let several_changed = capture(
        desktop(),
        &[(CALENDAR, 0), (NOTES, 0), (REMINDERS, 0)],
        |_| {},
        Answer::ChangeThenAllow,
    )
    .await;

    // The two longest titles and Calendar fit in one confirmation, and
    // Reminders no longer does, so the confirmation says how many there are.
    let titles_too_long = capture(
        desktop(),
        &[(LONG[0], 0), (LONG[1], 0), (CALENDAR, 0), (REMINDERS, 0)],
        |_| {},
        Answer::Allow,
    )
    .await;

    let mut files = BTreeMap::from([
        (
            "README.md".to_owned(),
            fs::read(dir.join("README.md")).unwrap(),
        ),
        ("capability.json".to_owned(), capability()),
        ("list.reply.json".to_owned(), list_reply().await),
    ]);
    for (name, exchange) in [
        ("accepted", accepted),
        ("invalid-item", invalid),
        ("declined", declined),
        ("changed", changed),
        ("several-changed", several_changed),
        ("titles-too-long", titles_too_long),
    ] {
        files.insert(format!("{name}.request.json"), exchange.request);
        if let Some(confirm) = exchange.confirm {
            files.insert(format!("{name}.confirm.json"), confirm);
        }
        files.insert(format!("{name}.reply.json"), exchange.reply);
    }
    let mut sums = String::new();
    for (name, bytes) in &files {
        if name != "README.md" {
            write_or_compare(&dir, name, bytes, write);
        }
        writeln!(sums, "{:x}  {name}", Sha256::digest(bytes)).unwrap();
    }
    write_or_compare(&dir, "SHA256SUMS", sums.as_bytes(), write);

    let mut present: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name != "SHA256SUMS")
        .collect();
    present.sort();
    assert_eq!(present, files.into_keys().collect::<Vec<_>>());
}
