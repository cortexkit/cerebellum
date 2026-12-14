//! Loopback ckbus responses for a daemon fixture with an empty revoke durable.

use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Notify,
    task::{JoinHandle, JoinSet},
};

const STREAM: &str = "CK_BOX_TEST_EVENT";
const DURABLE: &str = "m_cerebellum_revokes";
const SUBJECT: &str = "ck.box_test.event.cingulate.grant_revoke.v1.cerebellum";
const PUBLIC_KEY: &str = "UFLOWTEST";
const NONCE_B64: &str = "Zmxvdy1ub25jZQ==";

pub(super) const OPERATIONS: [&str; 2] = ["ckbus.credential", "ckbus.nonce_sign"];

pub(super) struct EmptyRevokes {
    pub(super) url: String,
    pulling: Arc<Notify>,
    task: JoinHandle<()>,
}

impl EmptyRevokes {
    pub(super) async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("nats://{}", listener.local_addr().unwrap());
        let pulling = Arc::new(Notify::new());
        let ready = pulling.clone();
        let task = tokio::spawn(async move {
            let mut peers = JoinSet::new();
            loop {
                tokio::select! {
                    accepted = listener.accept() => {
                        let (socket, _) = accepted.unwrap();
                        peers.spawn(serve(socket, ready.clone()));
                    }
                    closed = peers.join_next(), if !peers.is_empty() => {
                        // Closing a connection can leave an outstanding response.
                        let _ = closed.unwrap().unwrap();
                    }
                }
            }
        });
        Self { url, pulling, task }
    }

    pub(super) async fn wait_for_drain(&self, deadline: Duration) {
        // The module checks the counts and opens the gate before issuing its
        // standing pull. Wait for that pull, not just for module registration.
        tokio::time::timeout(deadline, self.pulling.notified())
            .await
            .expect("module checks the empty revoke durable and starts pulling");
    }
}

impl Drop for EmptyRevokes {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn answer(url: &str, request: &Value) -> Value {
    let result = match request["method"].as_str() {
        Some("ckbus.credential") => json!({
            "jwt":"loopback-fixture", "acct":"box_test", "server_url":url,
            "credential_public":PUBLIC_KEY, "inbox_prefix":format!("_INBOX.{PUBLIC_KEY}"),
            "exp":SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 900,
        }),
        Some("ckbus.nonce_sign") => {
            assert_eq!(request["params"]["credential_public"], PUBLIC_KEY);
            assert_eq!(request["params"]["nonce_b64"], NONCE_B64);
            // The loopback peer only checks the wire, so use a fixed reply
            // rather than issuing a credential or signing with a real key.
            json!({"signature_b64":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=="})
        }
        _ => panic!("unexpected fixture credential request: {request}"),
    };
    json!({"result":result})
}

async fn serve(socket: TcpStream, pulling: Arc<Notify>) -> io::Result<()> {
    let (reader, mut writer) = socket.into_split();
    let mut reader = BufReader::new(reader);
    writer.write_all(b"INFO {\"server_id\":\"flow-test\",\"version\":\"2.15.0\",\"proto\":1,\"headers\":true,\"max_payload\":1048576,\"auth_required\":true,\"nonce\":\"flow-nonce\"}\r\n").await?;
    let consumer_api = format!("$JS.API.CONSUMER.INFO.{STREAM}.{DURABLE}");
    let pull_api = format!("$JS.API.CONSUMER.MSG.NEXT.{STREAM}.{DURABLE}");
    let mut subscriptions = HashMap::<String, String>::new();
    let mut line = String::new();
    while reader.read_line(&mut line).await? != 0 {
        let tokens: Vec<_> = line.split_whitespace().collect();
        match tokens[0] {
            "CONNECT" => (),
            "PING" => writer.write_all(b"PONG\r\n").await?,
            "SUB" => {
                subscriptions.insert(tokens[1].into(), tokens.last().unwrap().to_string());
            }
            "UNSUB" => (),
            "PUB" | "HPUB" => {
                let size = tokens.last().unwrap().parse::<usize>().unwrap();
                let mut data = vec![0; size + 2];
                reader.read_exact(&mut data).await?;
                let subject = tokens[1];
                if subject == pull_api {
                    pulling.notify_one();
                } else if let Some(inbox) = match tokens[0] {
                    "PUB" if tokens.len() == 4 => Some(tokens[2]),
                    "HPUB" if tokens.len() == 5 => Some(tokens[2]),
                    _ => None,
                } {
                    let sid = subscriptions
                        .iter()
                        .find_map(|(pattern, sid)| {
                            pattern
                                .strip_suffix('*')
                                .map_or(inbox == pattern, |prefix| inbox.starts_with(prefix))
                                .then_some(sid)
                        })
                        .expect("subscribed fixture reply inbox");
                    let body = if subject == consumer_api {
                        json!({
                            "stream_name":STREAM, "name":DURABLE, "created":"2026-01-01T00:00:00Z",
                            "config":{"durable_name":DURABLE,"filter_subject":SUBJECT,"deliver_policy":"all","ack_policy":"explicit","replay_policy":"instant"},
                            "delivered":{"consumer_seq":0,"stream_seq":0},"ack_floor":{"consumer_seq":0,"stream_seq":0},
                            "num_pending":0,"num_ack_pending":0,"num_redelivered":0,"num_waiting":0
                        })
                    } else {
                        // Other startup services, such as the views bucket,
                        // are intentionally not provisioned by this fixture.
                        json!({"error":{"code":404,"err_code":10059,"description":"not provisioned"}})
                    }.to_string();
                    writer
                        .write_all(
                            format!("MSG {inbox} {sid} {}\r\n{body}\r\n", body.len()).as_bytes(),
                        )
                        .await?;
                }
            }
            other => panic!("unexpected fixture NATS command {other}"),
        }
        line.clear();
    }
    Ok(())
}
