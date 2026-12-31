//! Today's service against the extension of an earlier contract. The recordings
//! live in `extension/tests/contracts`, whose README says what they are, how to
//! make one and when to remove one. The extension's tests replay the same files
//! against today's extension.

use super::*;

/// Each contract an extension in someone's Chrome may still speak, with the
/// recording that today's service is held to.
const RECORDINGS: [(u64, &str); 1] = [(
    40,
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../extension/tests/contracts/40/exchanges-webp.json"
    )),
)];

/// Names the folder shared with `extension/tests/contracts/record.mjs`.
const RECORD_INTO: &str = "CEREBELLUM_RECORD_CONTRACT";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    /// The tool action the plan was sent for. Only messages use it.
    call: String,
    plan: Value,
    replies: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recording {
    contract: u64,
    #[serde(rename = "connection_epoch")]
    _connection_epoch: u64,
    exchanges: Vec<Exchange>,
}

/// JSON writes 100 and 100.0 differently, but JavaScript has one number for
/// both, and the recording was written by JavaScript.
fn as_the_extension_reads(value: Value) -> Value {
    match value {
        Value::Number(number) => match number.as_f64() {
            Some(float)
                if number.is_f64() && float.fract() == 0.0 && float.abs() < 2f64.powi(53) =>
            {
                json!(float as i64)
            }
            _ => Value::Number(number),
        },
        Value::Array(items) => items.into_iter().map(as_the_extension_reads).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, value)| (name, as_the_extension_reads(value)))
                .collect(),
        ),
        other => other,
    }
}

enum Extension {
    Recorded(std::collections::VecDeque<Exchange>),
    /// The real extension, answering through files in this folder.
    Recording {
        folder: std::path::PathBuf,
        sent: usize,
    },
}

impl Extension {
    async fn answer(&mut self, call: &str, plan: &Value) -> Result<Vec<Value>, String> {
        match self {
            Self::Recorded(exchanges) => {
                let Some(next) = exchanges.pop_front() else {
                    return Err(format!("{call} sent a plan after the last recorded one"));
                };
                if next.plan != as_the_extension_reads(plan.clone()) {
                    return Err(format!(
                        "{call} sent another plan than the one recorded for {}:\n{plan}\nrecorded:\n{}",
                        next.call, next.plan
                    ));
                }
                Ok(next.replies)
            }
            Self::Recording { folder, sent } => {
                let request = folder.join(format!("{sent}.plan.json"));
                let reply = folder.join(format!("{sent}.reply.json"));
                *sent += 1;
                let partial = request.with_extension("partial");
                std::fs::write(&partial, json!({"call":call,"plan":plan}).to_string()).unwrap();
                std::fs::rename(partial, request).unwrap();
                while !reply.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Ok(serde_json::from_slice(&std::fs::read(reply).unwrap()).unwrap())
            }
        }
    }
}

/// A fixture whose browser connection is answered by `extension` instead of
/// the usual extension double.
struct Service {
    fixture: Fixture,
    call: Arc<Mutex<String>>,
    failure: Arc<Mutex<Option<String>>>,
    extension: tokio::task::JoinHandle<Extension>,
    epoch: u64,
}

impl Service {
    fn new(mut extension: Extension) -> Self {
        let fixture = Fixture::new();
        let bridge = fixture.planes.user_browser.clone();
        bridge.disconnect_for_policy_test(fixture.epoch);
        let (epoch, mut messages) = bridge.connect_for_policy_test();
        let call = Arc::new(Mutex::new(String::new()));
        let failure = Arc::new(Mutex::new(None));
        let (calling, failed) = (Arc::clone(&call), Arc::clone(&failure));
        let extension = tokio::spawn(async move {
            let mut after_dispatch = Vec::new();
            while let Some(message) = messages.recv().await {
                if !bridge.should_send_for_test(&message) {
                    continue;
                }
                let replies = match message.body {
                    MessageBody::Attach { command, .. } => {
                        let call = calling.lock().unwrap().clone();
                        extension.answer(&call, &command).await.map(|mut replies| {
                            after_dispatch = replies.split_off(1);
                            replies
                        })
                    }
                    MessageBody::Dispatch => Ok(std::mem::take(&mut after_dispatch)),
                    other => Err(format!("the service sent {other:?} instead of going on")),
                };
                let replies = match replies {
                    Ok(replies) => replies,
                    Err(problem) => {
                        *failed.lock().unwrap() = Some(problem);
                        bridge.disconnect_for_policy_test(epoch);
                        break;
                    }
                };
                for mut body in replies {
                    // The one value that belongs to a connection, not to the contract.
                    if let Some(recorded) = body.pointer_mut("/result/connection_epoch") {
                        *recorded = json!(epoch);
                    }
                    bridge.receive_for_policy_test(Message {
                        id: message.id,
                        epoch,
                        body: serde_json::from_value(body).expect("a message of the extension"),
                    });
                }
            }
            extension
        });
        Self {
            fixture,
            call,
            failure,
            extension,
            epoch,
        }
    }

    async fn call(&self, mut args: Value, outcome: &str) -> Value {
        *self.call.lock().unwrap() = args["action"].as_str().unwrap().into();
        args["browser"] = json!("user");
        let (reply, _) = self.fixture.call(1, args, "allow_30m").await;
        if let Some(problem) = self.failure.lock().unwrap().take() {
            panic!("{problem}");
        }
        assert_eq!(reply["outcome"], outcome, "{reply}");
        reply
    }

    async fn finish(self) -> Extension {
        self.fixture
            .planes
            .user_browser
            .disconnect_for_policy_test(self.epoch);
        self.extension.await.unwrap()
    }
}

/// Every action once, on a page without embedded frames. A new action or a new
/// kind of plan gets its call here, and thereby its place in the next recording.
async fn use_the_browser(service: &Service) {
    let status = service.call(json!({"action":"status"}), "ok").await;
    let tab = status["tabs"][0]["tab"].as_str().unwrap().to_owned();
    let severity = json!({"tier":2,"credential":false,"financial":false});
    service
        .call(json!({"action":"claim_tab","tab":"t-aaaaaaaa"}), "refused")
        .await;
    service
        .call(json!({"action":"claim_tab","tab":tab}), "ok")
        .await;
    service
        .call(
            json!({"action":"snapshot","tab":tab,"mode":"dom_full","max_bytes":4096}),
            "ok",
        )
        .await;
    service
        .call(
            json!({"action":"scroll","tab":tab,"direction":"down"}),
            "ok",
        )
        .await;
    for (name, input, outcome) in [
        (
            "Go",
            json!({"action":"click","intent":"press Go","severity":severity}),
            "ok",
        ),
        // Another button lies over this one, so the call stops half-way.
        (
            "Covered",
            json!({"action":"click","intent":"press the covered button","severity":severity}),
            "refused",
        ),
        ("Message", json!({"action":"type","text":"hi"}), "ok"),
        (
            "Message",
            json!({"action":"type","text":"ho","clear_first":true}),
            "ok",
        ),
        ("Message", json!({"action":"press_key","key":"tab"}), "ok"),
        (
            "option macOS",
            json!({"action":"click","intent":"choose macOS","severity":severity}),
            "ok",
        ),
    ] {
        let page = service
            .call(json!({"action":"snapshot","tab":tab}), "ok")
            .await;
        let mut input = input;
        input["tab"] = json!(tab);
        input["snapshot_id"] = page["snapshot_id"].clone();
        input["ref"] = json!(reference(&page, name));
        service.call(input, outcome).await;
    }
    let image = service
        .call(json!({"action":"screenshot","tab":tab}), "ok")
        .await;
    service.call(json!({"action":"click_point","tab":tab,"snapshot_id":image["snapshot_id"],"image_width_px":image["image_width_px"],"image_height_px":image["image_height_px"],"point":{"x":0,"y":0},"intent":"press Go","severity":severity}), "ok").await;
    service.call(json!({"action":"navigate","tab":tab,"url":"https://example.com/next","intent":"read the next page","severity":{"tier":1,"credential":false,"financial":false}}), "ok").await;
    service
        .call(json!({"action":"present","tab":tab}), "presented")
        .await;
    service
        .call(json!({"action":"release_tab","tab":tab}), "ok")
        .await;
    service
        .call(
            json!({"action":"open_tab","url":"https://example.com/opened"}),
            "ok",
        )
        .await;
    service.call(json!({"action":"close"}), "closed").await;
}

#[tokio::test]
async fn todays_service_works_with_the_extension_of_every_recorded_contract() {
    for (contract, recording) in RECORDINGS {
        let recording: Recording = serde_json::from_str(recording).unwrap();
        assert_eq!(recording.contract, contract);
        assert!(!recording.exchanges.is_empty());
        let service = Service::new(Extension::Recorded(recording.exchanges.into()));
        use_the_browser(&service).await;
        let Extension::Recorded(unused) = service.finish().await else {
            unreachable!()
        };
        assert!(
            unused.is_empty(),
            "contract {contract}: {} recorded plans were never sent",
            unused.len()
        );
    }
}

#[tokio::test]
#[ignore = "generator: makes a recording together with extension/tests/contracts/record.mjs"]
async fn record_todays_contract() {
    let folder = std::path::PathBuf::from(
        std::env::var_os(RECORD_INTO).expect("the folder shared with record.mjs"),
    );
    let service = Service::new(Extension::Recording {
        folder: folder.clone(),
        sent: 0,
    });
    use_the_browser(&service).await;
    std::fs::write(folder.join("done"), "").unwrap();
}
