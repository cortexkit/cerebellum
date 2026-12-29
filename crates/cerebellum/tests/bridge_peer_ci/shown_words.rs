use cerebellum::agent_grants::{AgentGrant, AgentGrants, BrowserTarget, GrantHolder, GrantSubject};
use cerebellum::Planes;
use cerebellum_core::health::HealthState;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use subc_protocol::{Flags, Frame, FrameType, Priority, PROTOCOL_VERSION};

pub(super) fn planes() -> Planes {
    let mut planes = Planes::new(Arc::new(HealthState::new()));
    let store =
        planes.attach_grant_clock(AgentGrants::in_memory(Some("shown-words-fixture".into())));
    let management = Arc::try_unwrap(planes.management)
        .ok()
        .expect("fixture management plane");
    planes.management = Arc::new(management.with_agent_grants(Arc::new(store)));
    planes
}

struct Browser<'a> {
    planes: &'a Planes,
    corr: u64,
    tab: Value,
}

impl Browser<'_> {
    async fn call(&mut self, mut arguments: Value) -> Value {
        self.corr += 1;
        arguments["browser"] = json!("user");
        if !self.tab.is_null() {
            arguments["tab"] = self.tab.clone();
        }
        let frame = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            Flags::new(false, Priority::Interactive, false),
            1,
            1,
            self.corr,
            serde_json::to_vec(&json!({"name":"browser_use","arguments":arguments})).unwrap(),
        )
        .unwrap();
        let (writer, mut replies) = tokio::sync::mpsc::channel(4);
        cerebellum::handle_tool_request_for_test_with_planes_scoped(
            frame,
            &writer,
            self.planes,
            "shown-words-fixture",
        )
        .await
        .unwrap();
        let reply: Value = serde_json::from_slice(&replies.recv().await.unwrap().body).unwrap();
        if let Some(structured) = reply.get("structuredContent") {
            let mut value = structured.clone();
            if value.get("state_text").is_none() {
                if let Some(text) = reply["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str())
                    .find(|text| text.contains(" · snapshot "))
                {
                    value["state_text"] = json!(text);
                }
            }
            value
        } else {
            reply
        }
    }

    async fn snapshot(&mut self) -> Value {
        let read = self
            .call(json!({"action":"snapshot","mode":"ax","max_bytes":16000}))
            .await;
        assert_eq!(read["outcome"], "ok", "{read}");
        read
    }

    async fn click(&mut self, read: &Value, label: &str) -> Value {
        let text = read["state_text"]
            .as_str()
            .expect("the snapshot has state text");
        let reference = text
            .lines()
            .find(|line| line.ends_with(&format!(" {label}")))
            .and_then(|line| line.split_whitespace().next())
            .filter(|reference| reference.starts_with('e'))
            .unwrap_or_else(|| panic!("the snapshot has no ref for {label}: {text}"));
        // A busy computer can take seconds to draw a new tab. Nothing is pressed
        // before that, so the same press can be asked for again.
        let end = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let reply = self.call(json!({"action":"click","snapshot_id":read["snapshot_id"],"ref":reference,
                "intent":"exercise the synthetic fixture button","severity":{"tier":2,"credential":false,"financial":false}})).await;
            if reply["reason"] != "viewport_not_ready" || tokio::time::Instant::now() >= end {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

async fn wait(coord: &Path, event: &str) {
    let marker = coord.join(format!("shown-{event}"));
    tokio::time::timeout(Duration::from_secs(8), async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the fixture did not report {event}"));
}

pub(super) async fn real_chrome_user_click_binds_the_words_that_were_read(
    planes: &Planes,
    base: &str,
    coord: &Path,
) {
    let store = planes.management.agent_grants();
    let now = store.now_ms();
    store
        .upsert(
            AgentGrant {
                id: String::new(),
                holder: GrantHolder::Head {
                    agent_id: "test-project".into(),
                },
                subject: GrantSubject::Origin(base.into()),
                browser_target: Some(BrowserTarget::UserBrowser),
                machine_uuid: store.machine_uuid().unwrap().into(),
                granted_at_ms: now,
                // A website permission that ends counts only for the card that gave it.
                expires_at_ms: None,
                card_ref: Some("fixture-shown-words".into()),
                max_level: 3,
                hazards: Vec::new(),
                team_id: None,
                designated_requirement: None,
            },
            now,
        )
        .unwrap();

    let mut browser = Browser {
        planes,
        corr: 100,
        tab: Value::Null,
    };
    let opened = browser.call(json!({"action":"open_tab"})).await;
    assert_eq!(opened["outcome"], "ok", "{opened}");
    browser.tab = opened["tab"].clone();
    let landed = browser.call(json!({"action":"navigate","url":format!("{base}/shown-words"),"wait":"none",
        "intent":"load the synthetic list fixture","severity":{"tier":1,"credential":false,"financial":false}})).await;
    assert_eq!(landed["outcome"], "ok", "{landed}");
    wait(coord, "loaded").await;
    let before = browser.snapshot().await;
    std::fs::write(coord.join("change-shown-words"), []).unwrap();
    wait(coord, "ready").await;

    for (name, old, now) in [
        ("Delete indexed", "Alder 201", "Kestrel 965"),
        ("Delete virtual", "Client0", "Client600"),
        ("Follow", "Follow", "Following"),
    ] {
        let refusal = browser.click(&before, name).await;
        assert_eq!(refusal["reason"], "target_changed", "{name}: {refusal}");
        assert_eq!(refusal["input_dispatched"], false, "{refusal}");
        let remedy = refusal["remedy"].as_str().unwrap();
        assert!(remedy.contains(old) && remedy.contains(now), "{refusal}");
    }
    for (name, event) in [
        ("Check invoice", "counter-pressed"),
        ("Save for later", "saved"),
        ("Cart (1)", "cart-pressed"),
    ] {
        let pressed = browser.click(&before, name).await;
        assert_eq!(pressed["outcome"], "ok", "{name}: {pressed}");
        wait(coord, event).await;
    }
    let fresh = browser.snapshot().await;
    let followed = browser.click(&fresh, "Following").await;
    assert_eq!(followed["outcome"], "ok", "{followed}");
    wait(coord, "follow-pressed").await;
    let selection = browser.click(&fresh, "Size 42").await;
    assert_eq!(selection["reason"], "target_changed", "{selection}");
    assert_eq!(selection["input_dispatched"], false, "{selection}");
    assert!(
        selection["remedy"].as_str().unwrap().contains("Size 43"),
        "{selection}"
    );
    for event in [
        "indexed-deleted",
        "virtual-deleted",
        "option-input",
        "option-change",
    ] {
        assert!(
            !coord.join(format!("shown-{event}")).exists(),
            "unexpected {event}"
        );
    }
}
