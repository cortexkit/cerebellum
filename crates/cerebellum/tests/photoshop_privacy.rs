//! This test needs its own process because it installs a process-wide tracing
//! subscriber and a panic hook.
//!
//! Photoshop and Mail are pretended. Nothing here sends an Apple Event.
#![cfg(all(unix, feature = "test-support"))]

use cerebellum::{
    control_flags, handle_frame_for_test,
    test_support::{
        photoshop_vectors::{Fixture, CHANNEL, CORR, DESKTOP, EPOCH},
        HANG_GUARD,
    },
};
use cortexkit_test_support::ScratchDir;
use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType};
use tokio::sync::mpsc;

const MAIL: &str = "@cortexkit/ability-mail-drafts";
const PHOTOSHOP: &str = "@cortexkit/ability-photoshop-export";

/// Made-up documents, whose names and numbers occur nowhere else.
const OPEN: [(i32, &str); 2] = [
    (734_205_118, "Harbour at Dusk.psd"),
    (734_205_119, "Paper Lanterns.tif"),
];

/// Each ability has a review key of its own. The gate runs this in a build
/// without a key, with each of the two, and with both.
#[tokio::test]
async fn photoshop_and_mail_each_need_only_their_own_key() {
    let bound = |key: Option<&str>| key.is_some_and(|value| !value.trim().is_empty());
    let photoshop = bound(option_env!("CEREBELLUM_PHOTOSHOP_EXPORT_REVIEW_REVISION"));
    let mail = bound(option_env!("CEREBELLUM_APP_COMMANDS_REVIEW_REVISION"));

    let person = ScratchDir::new("app-commands-by-key");
    let f = Fixture::new(person.path(), &OPEN);
    f.turn_on_mail_and_photoshop();
    let export = json!({"document": OPEN[0].0, "format": "png"});
    let draft = json!({"to": ["test@example.com"], "subject": "Subject", "body": "Body"});
    for (ability, action, input, offered) in [
        (PHOTOSHOP, "documents", &json!({}), photoshop),
        (PHOTOSHOP, "export", &export, photoshop),
        (MAIL, "create_draft", &draft, mail),
    ] {
        let reply = call(&f, request(ability, action, input, None)).await;
        if !offered {
            assert_eq!(reply["outcome"], "ability_unknown", "{action}: {reply}");
            continue;
        }
        let result = &reply["result"];
        match action {
            "documents" => assert_eq!(result["documents"][1]["name"], OPEN[1].1),
            "export" => {
                let file = person.join("home/Pictures/Alfonso/Harbour at Dusk.png");
                assert_eq!(result["file"], file.to_str().unwrap());
                let saved = std::fs::metadata(file).unwrap().len();
                assert_eq!(result["bytes"], saved);
            }
            _ => assert_eq!(result["status"], "created", "{reply}"),
        }
    }
    let listed = abilities(&f).await;
    let shown = |ability: &str| listed.iter().any(|row| row["ability"] == ability);
    assert_eq!((shown(PHOTOSHOP), shown(MAIL)), (photoshop, mail));
}

fn request(ability: &str, action: &str, input: &Value, key: Option<&str>) -> Value {
    let mut request = json!({
        "name": "ability_use",
        "arguments": {"ability": ability, "action": action, "input": input},
    });
    if let Some(key) = key {
        request["call_key"] = json!(key);
    }
    request
}

async fn call(f: &Fixture, request: Value) -> Value {
    exchange(f, CHANNEL, request).await
}

/// The rows the desktop app gets for the agent.
async fn abilities(f: &Fixture) -> Vec<Value> {
    let reply = exchange(f, DESKTOP, list_request()).await;
    reply["result"]["abilities"].as_array().unwrap().clone()
}

fn list_request() -> Value {
    json!({
        "method": "ability_access.list",
        "params": {"agent_id": cerebellum::test_support::photoshop_vectors::AGENT},
    })
}

async fn exchange(f: &Fixture, channel: u16, request: Value) -> Value {
    let (writer, mut outgoing) = mpsc::channel(8);
    let frame = Frame::build(
        FrameType::Request,
        control_flags(),
        channel,
        EPOCH,
        CORR,
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();
    handle_frame_for_test(frame, &writer, &f.planes)
        .await
        .unwrap();
    let reply = tokio::time::timeout(HANG_GUARD, outgoing.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(outgoing.try_recv().is_err(), "one terminal reply");
    let body = serde_json::from_slice(&reply.body).unwrap();
    assert_eq!(reply.header.ty, FrameType::Response, "{body}");
    body
}

#[cfg(photoshop_export_reviewed)]
mod recorded {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
        time::Duration,
    };

    use cerebellum::{
        cingulate_client::{wire, Reply},
        test_support::{
            mail_vectors::excludes,
            photoshop_vectors::{recording, refusals},
        },
    };

    use super::*;

    const REQUESTED: &str = "Tide Table Poster";
    const CLOSED: i32 = 734_205_120;
    /// Whatever says which document a call was about, or where its files were.
    const PRIVATE: [&str; 8] = [
        "Harbour at Dusk",
        "Paper Lanterns",
        REQUESTED,
        "734205118",
        "734205119",
        "734205120",
        "Pictures/Alfonso",
        "alfonso-photoshop-export-",
    ];
    /// Prefix of every call key here.
    const KEY: &str = "sample-call";
    const CONTROLS: [&str; 2] = ["photoshop-first-control", "photoshop-last-control"];

    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl Write for Log {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Everything the process logs, and the message of every panic.
    fn diagnostics() -> Log {
        let log = Log::default();
        let output = log.clone();
        tracing::subscriber::set_global_default(
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .with_writer(move || output.clone())
                .finish(),
        )
        .expect("this binary owns its global subscriber");
        let mut panics = log.clone();
        let print = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = writeln!(panics, "{info}");
            print(info);
        }));
        log
    }

    /// One host for one call, with everything it wrote down about it.
    struct Run {
        person: ScratchDir,
        f: Fixture,
    }

    impl Run {
        fn new() -> Self {
            let person = ScratchDir::new("photoshop-recordings");
            let f = Fixture::new(person.path(), &OPEN);
            Self { person, f }
        }

        fn turned_on() -> Self {
            let run = Self::new();
            run.f.turn_on_mail_and_photoshop();
            run
        }

        /// A request, and its reply with the made-up home folder.
        async fn sample(&self, action: &str, input: &Value) -> Value {
            let request = request(PHOTOSHOP, action, input, Some(KEY));
            let mut reply = call(&self.f, request.clone()).await;
            if let Some(file) = reply["result"].get_mut("file") {
                let home = self.person.join("home");
                let path = file.as_str().unwrap();
                let path = path.strip_prefix(home.to_str().unwrap()).unwrap();
                *file = json!(format!("/Users/person{path}"));
            }
            json!({"request": request, "reply": reply})
        }

        /// What this host wrote down about its one call names nothing private.
        async fn scan(&self, outcome: &str) {
            let journal = tokio::time::timeout(HANG_GUARD, async {
                loop {
                    // After a stop, the export still ends after the answer.
                    let journal = self.f.planes.browser.journal_export_for_test().await;
                    if journal.contains(r#""event":"ability_use""#) {
                        return journal;
                    }
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            let ended = format!(r#""outcome":"{outcome}""#);
            assert!(journal.contains(&ended), "{outcome}: {journal}");
            let records = self.f.call_file.contents().unwrap();
            assert!(String::from_utf8_lossy(&records).contains(KEY));
            self.excludes("journal", journal.as_bytes());
            self.excludes("saved call records", &records);
        }

        fn excludes(&self, surface: &str, bytes: &[u8]) {
            excludes(surface, bytes, &PRIVATE);
            excludes(surface, bytes, &[self.person.path().to_str().unwrap()]);
        }
    }

    #[tokio::test]
    async fn photoshop_samples_match_and_nothing_written_down_names_a_document() {
        let log = diagnostics();
        tracing::debug!("{}", CONTROLS[0]);
        let export = json!({"document": OPEN[0].0, "format": "png"});

        // The ability in the desktop app's list, and the card of its first use.
        let run = Run::new();
        let photoshop = |rows: Vec<Value>| {
            let mut rows = rows.into_iter();
            rows.find(|row| row["ability"] == PHOTOSHOP).unwrap()
        };
        let off = photoshop(abilities(&run.f).await);
        run.f
            .service
            .then(
                wire::CONSENT_REQUEST,
                Reply::Result(json!({"elicitation_id": "photoshop-card"})),
            )
            .then(
                wire::CONSENT_AWAIT,
                Reply::Result(json!({
                    "elicitation_id": "photoshop-card",
                    "state": "answered",
                    "answered_choice_id": "decline",
                })),
            );
        let declined = run.sample("export", &export).await;
        assert_eq!(declined["reply"]["outcome"], "consent_denied");
        run.scan("consent_denied").await;
        run.excludes("declined call", declined["reply"].to_string().as_bytes());
        let cards = run.f.service.calls();
        let mut cards = cards
            .into_iter()
            .filter(|(method, _)| method == wire::CONSENT_REQUEST);
        let (method, mut card) = cards.next().unwrap();
        assert!(cards.next().is_none(), "one card");
        run.excludes("turn-on card", card.to_string().as_bytes());
        normalize(&mut card);
        recording(
            "turn-on-card.json",
            &json!({"method": method, "params": card}),
        );
        run.f.turn_on_mail_and_photoshop();
        let on = photoshop(abilities(&run.f).await);
        recording(
            "list.json",
            &json!({"request": list_request(), "turned_off": off, "turned_on": on}),
        );

        let run = Run::turned_on();
        let documents = run.sample("documents", &json!({})).await;
        assert!(documents.to_string().contains(PRIVATE[1]));
        run.scan("ok").await;
        recording("documents.json", &documents);

        let mut exports = Vec::new();
        for (input, name) in [
            (export.clone(), "Harbour at Dusk.png"),
            (
                json!({"document": OPEN[1].0, "format": "jpeg", "quality": 90, "name": REQUESTED}),
                "Tide Table Poster.jpg",
            ),
        ] {
            let run = Run::turned_on();
            let sample = run.sample("export", &input).await;
            assert_eq!(
                sample["reply"]["result"]["file"],
                format!("/Users/person/Pictures/Alfonso/{name}")
            );
            assert!(run.person.join("home/Pictures/Alfonso").join(name).exists());
            run.scan("ok").await;
            // The answer is kept in memory, and only there.
            assert_eq!(run.sample("export", &input).await, sample);
            run.scan("ok").await;
            exports.push(sample);
        }
        recording("export.json", &json!(exports));

        let run = Run::turned_on();
        run.f.lose_the_export_after_it_committed();
        let uncertain = run.sample("export", &export).await;
        assert_eq!(uncertain["reply"]["result"]["status"], "uncertain");
        run.scan("uncertain").await;
        run.excludes(
            "uncertain answer",
            uncertain["reply"].to_string().as_bytes(),
        );
        recording("uncertain.json", &uncertain);

        // The host answers a stop on its own, and the export ends later.
        let run = Run::turned_on();
        run.f.stop_the_export_after_its_gate();
        let unknown = run.sample("export", &export).await;
        assert_eq!(unknown["reply"]["outcome"], "dispatch_outcome_unknown");
        run.scan("ok").await;
        run.excludes("unknown answer", unknown["reply"].to_string().as_bytes());

        let mut refused = Vec::new();
        for case in refusals(OPEN[0].0, CLOSED, REQUESTED) {
            let run = Run::turned_on();
            case.prepare(&run.f);
            let sample = run.sample(case.action, &case.input).await;
            assert_eq!(sample["reply"]["outcome"], case.outcome, "{sample}");
            run.scan(case.outcome).await;
            run.excludes(case.outcome, sample["reply"].to_string().as_bytes());
            refused.push(sample);
        }
        recording("refusals.json", &json!(refused));

        // First register this callsite on a thread outside the runtime.
        std::thread::spawn(|| tracing::debug!("{}", CONTROLS[1]))
            .join()
            .unwrap();
        let log = log.0.lock().unwrap().clone();
        let text = String::from_utf8_lossy(&log);
        for control in CONTROLS.into_iter().chain(["the file work is lost"]) {
            assert!(text.contains(control), "nothing captured {control}");
        }
        excludes("diagnostics", &log, &PRIVATE);
        excludes("diagnostics", &log, &["photoshop-recordings"]);
    }

    /// Replace what differs in every run.
    fn normalize(card: &mut Value) {
        let id = card["requester_ref"].as_str().unwrap();
        assert!(id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        card["requester_ref"] = json!("00000000000000000000000000000001");
        let expiry = card["expires_in_ms"].as_u64().unwrap();
        assert!(expiry > 1_000 && expiry <= 600_000);
        card["expires_in_ms"] = json!(30_000);
    }
}
