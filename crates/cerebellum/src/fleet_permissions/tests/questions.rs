//! The question for everything again, with a name if Connected Devices gives it back, and
//! which "caught up" is the answer to it.

use std::time::Duration;

use subc_protocol::FrameType;

use super::super::operations::CAUGHT_UP;
use super::durable::{goes_away_and_comes_back, restored};
use super::operations::{call, planes, route};
use super::*;
use crate::authorization::COMPOSE;

const SITE: &str = "https://www.example.com";
const MINUTE: Duration = Duration::from_secs(60);

fn gives_names_back(desk: &Desk, gives: bool) {
    desk.devices.names_resync.store(gives, Ordering::SeqCst);
}

/// A computer after a restore, whose Connected Devices gives the name back.
async fn restored_with_names() -> Desk {
    let desk = restored().await;
    gives_names_back(&desk, true);
    desk
}

fn questions(desk: &Desk) -> Vec<Value> {
    desk.devices.calls_of(carrier::RESYNC)
}

fn last_name(desk: &Desk) -> String {
    let last = questions(desk).pop().unwrap();
    let name = last["request"].as_str().unwrap();
    assert_eq!(last, json!({"request": name}));
    name.to_owned()
}

/// A question is asked at most once a minute.
async fn asks_a_minute_later(desk: &Desk) {
    let before = questions(desk).len();
    tokio::time::advance(MINUTE).await;
    desk.outbox(false).await;
    assert_eq!(questions(desk).len(), before + 1);
}

async fn caught_up_with(desk: &Desk, request: Option<Value>) -> (FrameType, Value) {
    let mut params = json!({"through": 7, "fleet_id": FLEET});
    if let Some(request) = request {
        params["request"] = request;
    }
    call(&planes(desk), route("callosum"), CAUGHT_UP, params).await
}

/// Connected Devices says that everything was delivered, with this name or without one.
/// Returns whether the permissions count now.
async fn ends_the_pause(desk: &Desk, request: Option<&str>) -> bool {
    let reply = caught_up_with(desk, request.map(|name| json!(name))).await;
    assert_eq!(reply, (FrameType::Response, json!({"result": {}})));
    assert_eq!(
        desk.allows(SITE, COMPOSE),
        !desk.grants.fleet.records().paused
    );
    desk.allows(SITE, COMPOSE)
}

/// It was sent before Connected Devices heard of the restore, so the removal that got lost
/// with the restore hasn't come yet.
#[tokio::test(start_paused = true)]
async fn an_answer_that_was_on_its_way_before_the_question_ends_no_pause() {
    let desk = restored_with_names().await;
    desk.outbox(false).await;
    assert!(!ends_the_pause(&desk, None).await);
    assert!(!ends_the_pause(&desk, Some("somebody-else")).await);
    let name = last_name(&desk);

    // When it asks again, a late answer to the first time still counts.
    asks_a_minute_later(&desk).await;
    assert_eq!(last_name(&desk), name);
    assert!(!ends_the_pause(&desk, None).await);
    assert!(ends_the_pause(&desk, Some(&name)).await);
}

#[tokio::test(start_paused = true)]
async fn a_named_question_counts_only_once_it_was_taken_over() {
    let desk = restored_with_names().await;
    desk.devices.takes.store(false, Ordering::SeqCst);
    desk.outbox(false).await;
    let name = last_name(&desk);
    assert!(!ends_the_pause(&desk, Some(&name)).await, "no answer");
    desk.devices.takes.store(true, Ordering::SeqCst);
    *desk.devices.resync.lock().unwrap() = json!({"queued": true});
    asks_a_minute_later(&desk).await;
    assert!(!ends_the_pause(&desk, Some(&name)).await, "another form");
    *desk.devices.resync.lock().unwrap() = json!({});
    asks_a_minute_later(&desk).await;

    // A message that can't be read takes the keys away, but not the question.
    desk.grants.take_key_book(b"unreadable").await;
    assert!(!ends_the_pause(&desk, Some(&name)).await, "no keys");
    desk.hear().await;
    assert!(ends_the_pause(&desk, Some(&name)).await);
}

/// While it was away, nobody brought it the removals of its group.
#[tokio::test(start_paused = true)]
async fn an_answer_to_a_question_from_before_the_computer_was_away_counts_for_nothing() {
    let desk = restored_with_names().await;
    desk.outbox(false).await;
    let first = last_name(&desk);
    goes_away_and_comes_back(&desk).await;
    assert!(!ends_the_pause(&desk, Some(&first)).await);
    desk.outbox(false).await;
    let second = last_name(&desk);
    assert_ne!(first, second);
    assert!(!ends_the_pause(&desk, Some(&first)).await);

    // The same when the reply to the question comes only after the return.
    desk.devices.slow.store(true, Ordering::SeqCst);
    tokio::join!(
        desk.grants.fleet.ask_for_all(FLEET),
        goes_away_and_comes_back(&desk)
    );
    assert_eq!(questions(&desk).len(), 3);
    assert!(!ends_the_pause(&desk, Some(&second)).await);
    desk.outbox(false).await;
    let third = last_name(&desk);
    assert!(ends_the_pause(&desk, Some(&third)).await);
}

/// Without the watch nobody hears that the computer has left its group and come back.
#[tokio::test(start_paused = true)]
async fn an_answer_to_a_question_from_before_the_watch_was_lost_counts_for_nothing() {
    let desk = restored_with_names().await;
    desk.outbox(false).await;
    let first = last_name(&desk);
    desk.devices.go_silent();
    desk.hear().await;
    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(!ends_the_pause(&desk, Some(&first)).await);
    asks_a_minute_later(&desk).await;
    let second = last_name(&desk);
    assert_ne!(first, second);
    assert!(!ends_the_pause(&desk, Some(&first)).await);
    assert!(ends_the_pause(&desk, Some(&second)).await);
}

/// An older Connected Devices refuses the whole question because of the name.
#[tokio::test(start_paused = true)]
async fn an_older_connected_devices_is_asked_as_before() {
    let desk = restored().await;
    desk.outbox(false).await;
    let asked = questions(&desk).pop().unwrap();
    assert_eq!(
        carrier::request(carrier::RESYNC, &asked),
        br#"{"method":"callosum.fleet_resync","params":{}}"#
    );
    assert!(!ends_the_pause(&desk, Some("somebody-else")).await);
    assert!(ends_the_pause(&desk, None).await);
}

/// What was sent before Connected Devices went away can't be told from an answer to that
/// question. So it's asked again, like one with a name.
#[tokio::test(start_paused = true)]
async fn a_question_without_a_name_ends_with_the_watch_and_is_asked_again() {
    let desk = restored().await;
    desk.outbox(false).await;
    desk.devices.go_silent();
    desk.hear().await;
    desk.devices.say(|_| {});
    desk.hear().await;
    assert!(!ends_the_pause(&desk, None).await);
    asks_a_minute_later(&desk).await;
    assert!(ends_the_pause(&desk, None).await);
}

/// Nobody can say whether Connected Devices is a new one that gives names back.
#[tokio::test(start_paused = true)]
async fn without_an_answer_about_names_nothing_is_asked_and_nothing_ends_the_pause() {
    let desk = restored_with_names().await;
    let answers = |answers: bool| desk.devices.names_unknown.store(!answers, Ordering::SeqCst);
    answers(false);
    desk.outbox(false).await;
    assert!(questions(&desk).is_empty());
    assert!(!ends_the_pause(&desk, None).await);
    answers(true);
    asks_a_minute_later(&desk).await;
    assert!(ends_the_pause(&desk, Some(&last_name(&desk))).await);

    // The same if it's silent only when the call comes.
    let desk = restored().await;
    desk.outbox(false).await;
    desk.devices.names_unknown.store(true, Ordering::SeqCst);
    assert!(!ends_the_pause(&desk, None).await);
    desk.devices.names_unknown.store(false, Ordering::SeqCst);
    assert!(ends_the_pause(&desk, None).await);
}

/// Connected Devices is updated and put back while a question is open. Each time it knows
/// nothing of that question and says by its own books that everything was delivered.
#[tokio::test(start_paused = true)]
async fn each_question_goes_by_what_connected_devices_can_do_just_then() {
    let desk = restored().await;
    desk.outbox(false).await;
    gives_names_back(&desk, true);
    assert!(!ends_the_pause(&desk, None).await, "updated");
    asks_a_minute_later(&desk).await;
    let name = last_name(&desk);

    gives_names_back(&desk, false);
    assert!(!ends_the_pause(&desk, None).await, "put back");
    asks_a_minute_later(&desk).await;
    assert_eq!(questions(&desk).pop().unwrap(), json!({}));
    gives_names_back(&desk, true);
    asks_a_minute_later(&desk).await;
    assert_eq!(last_name(&desk), name);
    gives_names_back(&desk, false);
    asks_a_minute_later(&desk).await;
    assert!(ends_the_pause(&desk, None).await);
}

#[tokio::test]
async fn a_name_that_no_question_can_have_is_refused() {
    let desk = restored().await;
    desk.outbox(false).await;
    let long = "a".repeat(65);
    let others = ["", "a b", "a/b", "é", "a\n", &long];
    let others = others.into_iter().map(|name| json!(name));
    for other in others.chain([Value::Null, json!(7), json!({})]) {
        let (kind, reply) = caught_up_with(&desk, Some(other.clone())).await;
        assert_eq!(
            (kind, &reply["code"]),
            (FrameType::Error, &json!("invalid_params")),
            "{other}"
        );
    }
    let longest = format!("AZaz09-_.{}", "x".repeat(55));
    for name in ["a", &longest] {
        assert!(!ends_the_pause(&desk, Some(name)).await);
    }
    assert!(ends_the_pause(&desk, None).await);
}

/// Reads the real catalog entry, and again each time.
#[tokio::test]
async fn only_connected_devices_itself_says_whether_it_gives_the_name_back() {
    use subc_control::{CatalogEntry, ClientControlRequest, ClientControlResponse};
    use subc_protocol::{manifest::CapabilityDeclarations, Frame};
    use subc_transport::connection_file::{self, ConnectionInfo, Endpoint, SCHEMA_VERSION};
    use subc_transport::{authenticate_server, read_frame, write_frame};

    let entries = [
        (
            "callosum",
            vec!["other/v1", "fleet-resync-request/v1"],
            Some(true),
        ),
        ("callosum", vec!["fleet-resync-request/v10"], Some(false)),
        ("callosum", vec![], Some(false)),
        ("cingulate", vec!["fleet-resync-request/v1"], None),
        ("callosum", vec!["fleet-resync-request/v1"], Some(true)),
    ];
    let scratch = cortexkit_test_support::ScratchDir::new("cerebellum-resync-names");
    let path = scratch.path().join("connection.json");
    let devices = ConnectedDevices::supervised(path.clone(), "cerebellum".into());
    assert_eq!(devices.names_resync().await, None, "nobody is there");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let info = ConnectionInfo {
        schema: SCHEMA_VERSION,
        wire_version: None,
        endpoints: vec![Endpoint {
            host: "127.0.0.1".into(),
            port: listener.local_addr().unwrap().port(),
        }],
        key: vec![0x42; 32],
        daemon_id: [0x21; 16],
        pid: std::process::id(),
        daemon_ver: "0.49.0".into(),
    };
    connection_file::write_atomic(&path, &info).unwrap();
    let served = entries.clone();
    let daemon = tokio::spawn(async move {
        for (module, provides, _) in served {
            let (mut stream, _) = listener.accept().await.unwrap();
            let limit = crate::test_support::HANG_GUARD;
            let (key, id) = (&info.key, &info.daemon_id);
            authenticate_server(&mut stream, key, id, &info.daemon_ver, limit)
                .await
                .unwrap();
            let asked = read_frame(&mut stream).await.unwrap().unwrap();
            assert_eq!(
                serde_json::from_slice::<ClientControlRequest>(&asked.body).unwrap(),
                ClientControlRequest::CatalogList {
                    module_id: Some("callosum".into())
                }
            );
            let entry = CatalogEntry::new(module, vec![], vec![]);
            let entry = entry.with_capabilities(Some(CapabilityDeclarations {
                provides: provides.into_iter().map(Into::into).collect(),
                requires: vec![],
                must_never_reach: vec![],
            }));
            let reply = ClientControlResponse::CatalogList {
                generation: 1,
                modules: vec![entry],
                subc_ops: vec![],
            };
            let reply = Frame::build(
                FrameType::Response,
                crate::control_flags(),
                0,
                0,
                asked.header.corr,
                serde_json::to_vec(&reply).unwrap(),
            );
            write_frame(&mut stream, &reply.unwrap()).await.unwrap();
        }
    });
    for (module, provides, expected) in entries {
        let says = devices.names_resync().await;
        assert_eq!(says, expected, "{module} {provides:?}");
    }
    daemon.await.unwrap();
}
