use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

use super::*;

const IN_SUBJECT: &str = "ck.box_test.event.cingulate.grant_revoke.v1.cerebellum";
const OUT_SUBJECT: &str = "ck.box_test.event.cerebellum.grant_revoke_applied.v1.cingulate";
const INFO_SUBJECT: &str = "$JS.API.CONSUMER.INFO.CK_BOX_TEST_EVENT.m_cerebellum_revokes";

// Serve the small JetStream request/response subset this adapter uses. The
// tests skip daemon credential issuance and use a local NATS connection, but
// the consumer-info request and publish receipt use the real async-nats codec.
async fn wire(
    mut reply: impl FnMut(&str, &[u8], &[u8]) -> Value + Send + 'static,
) -> (jetstream::Context, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("nats://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (reader, mut writer) = socket.into_split();
        let mut reader = BufReader::new(reader);
        writer.write_all(b"INFO {\"server_id\":\"fixture\",\"version\":\"2.15.0\",\"proto\":1,\"headers\":true,\"max_payload\":1048576}\r\n").await.unwrap();
        let mut subscriptions = HashMap::<String, String>::new();
        let mut line = String::new();
        while reader.read_line(&mut line).await.unwrap() != 0 {
            let tokens: Vec<_> = line.split_whitespace().collect();
            match tokens[0] {
                "CONNECT" => (),
                "PING" => writer.write_all(b"PONG\r\n").await.unwrap(),
                "SUB" => {
                    subscriptions.insert(tokens[1].into(), tokens.last().unwrap().to_string());
                }
                "UNSUB" => (),
                "PUB" | "HPUB" => {
                    let size = tokens.last().unwrap().parse::<usize>().unwrap();
                    let header_size = if tokens[0] == "HPUB" {
                        tokens[tokens.len() - 2].parse::<usize>().unwrap()
                    } else {
                        0
                    };
                    let mut data = vec![0; size + 2];
                    reader.read_exact(&mut data).await.unwrap();
                    assert_eq!(&data[size..], b"\r\n");
                    let inbox = tokens[2];
                    let sid = subscriptions
                        .iter()
                        .find_map(|(subject, sid)| {
                            if let Some(prefix) = subject.strip_suffix('*') {
                                inbox.starts_with(prefix).then_some(sid)
                            } else {
                                (inbox == subject).then_some(sid)
                            }
                        })
                        .expect("subscribed reply inbox");
                    let body = reply(tokens[1], &data[..header_size], &data[header_size..size])
                        .to_string();
                    writer
                        .write_all(
                            format!("MSG {inbox} {sid} {}\r\n{body}\r\n", body.len()).as_bytes(),
                        )
                        .await
                        .unwrap();
                }
                other => panic!("unexpected NATS command {other}"),
            }
            line.clear();
        }
    });
    let client = async_nats::ConnectOptions::new()
        .request_timeout(Some(Duration::from_secs(2)))
        .connect(url)
        .await
        .unwrap();
    (jetstream::new(client), task)
}

#[tokio::test]
async fn probe_checks_fresh_pending_ack_pending_and_exact_filters() {
    let mut step = 0;
    let (bus, server) = wire(move |subject, _, _| {
        assert_eq!(subject, INFO_SUBJECT);
        let (pending, ack_pending, filter) = match step {
            0 => (1, 0, IN_SUBJECT),
            1 => (0, 1, IN_SUBJECT),
            2 => (0, 0, IN_SUBJECT),
            3 => (0, 0, "ck.box_test.event.cingulate.>"),
            4 => return json!({"error":{"code":404,"err_code":10014,"description":"consumer not found"}}),
            _ => panic!("unexpected info request"),
        };
        step += 1;
        json!({
            "stream_name":"CK_BOX_TEST_EVENT", "name":"m_cerebellum_revokes", "created":"2026-01-01T00:00:00Z",
            "config":{"durable_name":"m_cerebellum_revokes","deliver_policy":"all","ack_policy":"explicit","replay_policy":"instant","filter_subject":filter},
            "delivered":{"consumer_seq":0,"stream_seq":0},"ack_floor":{"consumer_seq":0,"stream_seq":0},
            "num_pending":pending,"num_ack_pending":ack_pending,"num_redelivered":0,"num_waiting":0
        })
    }).await;
    let names = AccountNames::derive("box_test").unwrap();
    for expected in [Ok(false), Ok(false), Ok(true), Err(()), Err(())] {
        assert_eq!(probe_empty(&bus, &names).await, expected);
    }
    server.abort();
}

#[tokio::test]
async fn exact_revoke_decodes_and_confirmation_waits_for_the_publish_receipt() {
    let names = AccountNames::derive("box_test").unwrap();
    let sample = br#"{"revoke_id": "rvk_42", "module": "cerebellum", "grant_id": "grt_02",
 "granted_at_ms": 1000000, "requested_at_ms": 1500000}"#;
    for wrong in [
        "ck.box_test.event.plexus.grant_revoke.v1.cerebellum",
        "ck.box_test.event.cingulate.grant_revoke.v2.cerebellum",
        "ck.box_test.event.cingulate.grant_revoke.v1.plexus",
        "ck.box_test.event.cingulate.other.v1.cerebellum",
        "ck.box_test.event.cingulate.grant_revoke.v1",
    ] {
        assert!(decode_revoke(&names.parse_event_subject(wrong).unwrap(), sample).is_none());
    }
    let subject = names.parse_event_subject(IN_SUBJECT).unwrap();
    assert!(decode_revoke(&subject, b"this is not a revoke").is_none());
    let revoke = decode_revoke(&subject, sample).unwrap();
    assert_eq!(revoke.requested_at_ms, 1_500_000);

    let observed = Arc::new(Mutex::new(Vec::new()));
    let recorded = observed.clone();
    let (bus, server) = wire(move |subject, headers, body| {
        let mut recorded = recorded.lock().unwrap();
        recorded.push((
            subject.to_owned(),
            String::from_utf8(headers.to_vec()).unwrap(),
            serde_json::from_slice::<Value>(body).unwrap(),
        ));
        if recorded.len() == 1 {
            json!({"error":{"code":503,"err_code":10008,"description":"cannot publish"}})
        } else {
            json!({"stream":"CK_BOX_TEST_EVENT","seq":2,"duplicate":false})
        }
    })
    .await;
    let confirmation = Confirmation {
        revoke_id: revoke.revoke_id,
        grant_id: revoke.grant_id,
        outcome: permissions::RevokeOutcome::Revoked,
        applied_at_ms: 1_500_200,
    };
    for expected in [Err(()), Ok(())] {
        let result = publish_confirmation(&confirmation, async |event| {
            let subject = names
                .event_subject_with_reader("cerebellum", event.name, event.version, event.reader)
                .unwrap();
            let mut headers = async_nats::HeaderMap::new();
            headers.insert(async_nats::header::NATS_MESSAGE_ID, event.id);
            bus.publish_with_headers(subject, headers, event.bytes.into())
                .await
                .map_err(|_| ())?
                .await
                .map(|_| ())
                .map_err(|_| ())
        })
        .await;
        assert_eq!(result, expected);
    }
    let recorded = observed.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    for (subject, headers, body) in recorded.iter() {
        assert_eq!(subject, OUT_SUBJECT);
        assert!(headers.lines().any(|line| line == "Nats-Msg-Id: grant_revoke_applied:ba7f9c19123e926c0432e6c0ee21105ee0883c9a36187ce83156e18774cb2123"), "{headers}");
        assert_eq!(
            *body,
            json!({"revoke_id":"rvk_42","grant_id":"grt_02","outcome":"revoked","applied_at_ms":1500200})
        );
    }
    server.abort();
}
