use std::{
    sync::{atomic::AtomicBool, Arc},
    time::Duration,
};

use cerebellum::{
    control_flags,
    desk_probe::linux_ability_scope_refusal,
    flat_tools::{ABILITY_USE, ABILITY_USE_CAPABILITY},
    handle_frame_for_test, session_caller_principal_for_test, AcceptedBindFacts, HealthState,
    JournalPersistence, Planes,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subc_protocol::{
    peer::OperatorApp,
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::sync::mpsc;

use super::{
    ensure_running,
    fixtures::{self, Family, FAMILIES},
    Check, Report,
};

const AGENT: &str = "linux-abilities-desk-probe";
const SETTINGS: u16 = 19;
const TOOLS: u16 = 51;
const EPOCH: u32 = 1;

struct Routes {
    planes: Planes,
    corr: u64,
}

impl Routes {
    fn new() -> Self {
        let planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::new()),
            None,
            JournalPersistence::Isolated,
        );
        let mut settings = AcceptedBindFacts::from_bind(
            &BindIdentity::new(AGENT, "settings"),
            Some(Principal::Direct),
            None,
            None,
            &RouteTarget::ManagementSurface {
                module_id: "cerebellum".into(),
            },
        );
        settings.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
        planes.routes.insert_for_test(SETTINGS, EPOCH, settings);
        let tools = AcceptedBindFacts::from_bind(
            &BindIdentity::new(AGENT, "tools"),
            session_caller_principal_for_test(),
            Some(&json!({"agentProjectId": AGENT, "sessionKind": "primary",
                "effectiveCapabilityScope": [ABILITY_USE_CAPABILITY]})),
            None,
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(
            ScopeStamp::new(
                Principal::Reserved {
                    module_id: "prefrontal".into(),
                },
                AGENT,
                1,
                ScopeKind::Head,
            )
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_agent_id(Some(AGENT.into()))
                    .with_delegates(true),
            ),
        ));
        planes.routes.insert_for_test(TOOLS, EPOCH, tools);
        Self { planes, corr: 0 }
    }

    async fn call(
        &mut self,
        channel: u16,
        body: Value,
        confirm: bool,
    ) -> Result<Value, &'static str> {
        self.corr += 1;
        let corr = self.corr;
        let (writer, mut outgoing) = mpsc::channel(8);
        let request = frame(FrameType::Request, channel, EPOCH, corr, body);
        handle_frame_for_test(request, &writer, &self.planes)
            .await
            .map_err(|_| "wire request failed")?;
        let mut confirmed = false;
        tokio::time::timeout(Duration::from_secs(30), async {
            while let Some(reply) = outgoing.recv().await {
                let body: Value =
                    serde_json::from_slice(&reply.body).map_err(|_| "invalid wire reply")?;
                let header = reply.header;
                if (header.channel, header.epoch) == (0, 0) {
                    if !confirm
                        || confirmed
                        || header.ty != FrameType::Request
                        || body["op"] != "operator.confirm"
                        || body["route_channel"] != SETTINGS
                        || body["route_epoch"] != EPOCH
                    {
                        return Err("unexpected control request");
                    }
                    // The run's explicit approval stands in for the desktop's
                    // confirmation only on this private channel. The grant
                    // request contains exactly one verified synthetic UID.
                    let response = frame(
                        FrameType::Response,
                        0,
                        0,
                        header.corr,
                        json!({"op":"operator.confirm", "outcome":"confirmed"}),
                    );
                    handle_frame_for_test(response, &writer, &self.planes)
                        .await
                        .map_err(|_| "wire confirmation failed")?;
                    confirmed = true;
                } else if (header.channel, header.epoch, header.corr) == (channel, EPOCH, corr) {
                    if header.ty != FrameType::Response {
                        return Err("wire call refused");
                    }
                    return Ok(body);
                } else {
                    return Err("unrelated wire reply");
                }
            }
            Err("wire closed before reply")
        })
        .await
        .map_err(|_| "wire reply timed out")?
    }

    async fn read(&mut self, family: Family, uid: &str, interrupted: &AtomicBool) -> Check {
        ensure_running(interrupted)?;
        let offer = self
            .call(
                SETTINGS,
                json!({"method": "ability_access.choices",
            "params": {"agent_id": AGENT, "ability": family.ability}}),
                false,
            )
            .await?;
        let offer = success(&offer, "choices failed")?;
        let key = family.token.info().scope_key;
        let option_id = choice(family, uid, offer)?;
        ensure_running(interrupted)?;
        let grant = self
            .call(
                SETTINGS,
                json!({"method": "ability_access.grant", "params": {
            "agent_id": AGENT, "ability": family.ability, "reach_digest": offer["reach_digest"],
            "picks": {key: [option_id]}}}),
                true,
            )
            .await?;
        if success(&grant, "grant failed")?["state"] != "granted" {
            return Err("grant not committed");
        }
        ensure_running(interrupted)?;
        let reply = self.call(TOOLS, tool_call(family), false).await?;
        let result = success(&reply, "built-in read failed")?;
        if reply["ability"] != family.ability || reply["action"] != family.action {
            return Err("wrong built-in reply");
        }
        fixtures::check_items(result, family.expected(uid))
    }

    async fn negative(&mut self, interrupted: &AtomicBool) -> Check {
        ensure_running(interrupted)?;
        self.corr += 1;
        let family = FAMILIES[0];
        let request = frame(
            FrameType::Request,
            TOOLS,
            EPOCH,
            self.corr,
            tool_call(family),
        );
        linux_ability_scope_refusal(&self.planes, request, &family.input()).await
    }
}

fn frame(ty: FrameType, channel: u16, epoch: u32, corr: u64, body: Value) -> Frame {
    Frame::build(
        ty,
        control_flags(),
        channel,
        epoch,
        corr,
        serde_json::to_vec(&body).unwrap(),
    )
    .expect("desk probe frame fits wire bounds")
}

fn tool_call(family: Family) -> Value {
    json!({"name": ABILITY_USE, "arguments": {"ability": family.ability,
        "action": family.action, "input": family.input()}})
}

fn success<'a>(reply: &'a Value, fallback: &'static str) -> Result<&'a Value, &'static str> {
    reply
        .get("result")
        .ok_or_else(|| match reply["outcome"].as_str() {
            Some("ability_store_unavailable") => match reply["detail"]["reason"].as_str() {
                Some("data_service_missing") => "EDS service missing",
                Some("format_unrecognized") => "EDS service version unrecognized",
                _ => "EDS store unavailable",
            },
            Some("ability_out_of_reach") => "read out of reach",
            Some("ability_source_failed") => "EDS source could not serve the read",
            Some("ability_source_timeout") => "EDS source timed out",
            Some("ability_scope_stale") => "picked EDS source disappeared",
            Some("ability_recurrence_unsupported") => "event recurrence or time zone unsupported",
            Some("operator_confirmation_unavailable") => {
                "isolated operator confirmation unavailable"
            }
            Some("journal_unavailable") => "isolated journal unavailable",
            _ => fallback,
        })
}

fn choice(family: Family, uid: &str, offer: &Value) -> Result<String, &'static str> {
    let key = family.token.info().scope_key;
    let digest = format!(
        "{:x}",
        Sha256::digest(format!("{}\n{uid}", family.token.as_str()))
    );
    let option_id = format!("s{}", &digest[..24]);
    let expected_label = format!("CK Desk Probe {uid}");
    let matching = offer["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|section| section["key"] == key)
        .flat_map(|section| section["options"].as_array().into_iter().flatten())
        .filter(|option| option["id"] == option_id && option["label"] == expected_label)
        .count();
    if matching != 1 || offer["ability"] != family.ability || !offer["reach_digest"].is_string() {
        return Err("exact scratch source missing from choices");
    }
    Ok(option_id)
}

pub(super) async fn check_all(ids: &[String; 3], report: &mut Report, interrupted: &AtomicBool) {
    let mut routes = Routes::new();
    for (family, uid) in FAMILIES.into_iter().zip(ids) {
        let result = routes.read(family, uid, interrupted).await;
        report.write(family.label, result);
    }
    report.write("unpicked source", routes.negative(interrupted).await);
}
