//! Run the real frame handlers over an attended Mail worker and a local fixture registry.

use std::{future::ready, num::NonZeroU64, path::Path, sync::Arc, time::Duration};

use cerebellum_macos::apple_mail::{EventWindow, MailError, MailProcess};
use serde_json::{json, Value};
use subc_protocol::{
    peer::OperatorApp,
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, MachineId, Principal, RouteTarget,
};
use tokio::{sync::mpsc, time::Instant};

use crate::{
    ability_catalog::{
        reader::{CallError, CatalogReadReply, CatalogReadRoute},
        route::{CatalogOpener, MailOpener, OpenedAck, OpenedRoute},
    },
    ability_grants::AbilityGrants,
    mail_address::{
        apple::{AppleMail, Native},
        assigned::accounts::Loopback,
        progress_directory::Directory,
        source::{service::Service, tool::Config},
        MailWorker,
    },
    mail_restrictions, AcceptedBindFacts, HealthState, JournalPersistence, Planes,
};

use super::Preflight;

const MACHINE: &str = "01010101010101010101010101010101";
const ADDRESSES: [&str; 2] = ["billing@example.com", "orders@example.com"];
const ASSIGNMENTS: [&str; 2] = ["desk-billing", "desk-orders"];
const OWNERS: [&str; 2] = ["agent_0123456789abcdef", "agent_2123456789abcdef"];
const POSITIONS: &str = "desk-positions.json";

pub fn measure_served(
    process: MailProcess,
    _preflight: Preflight,
    effective_ms: u64,
    expected: [usize; 2],
    exhaust: bool,
) -> Result<String, &'static str> {
    if !crate::mail_desk::attended_run_ready() {
        return Err("passive permission to control Mail was not confirmed");
    }
    let home = std::env::var_os("XDG_DATA_HOME").ok_or("the assigned Mail check failed")?;
    let home = Path::new(&home);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .map_err(|_| "could not start the Mail runtime")?;
    runtime
        .block_on(run(process, home, effective_ms, expected, exhaust))
        .ok_or("the assigned Mail check failed")
}

#[derive(Clone)]
struct Registry {
    limits: Value,
    access: [Value; 2],
}

impl CatalogOpener for Registry {
    fn open(&self) -> OpenedRoute<'_> {
        Box::pin(ready(Ok(
            Box::new(self.clone()) as Box<dyn CatalogReadRoute>
        )))
    }
}

impl CatalogReadRoute for Registry {
    fn call(&mut self, method: &'static str, params: Value) -> CatalogReadReply<'_> {
        let answer = match method {
            mail_restrictions::RESTRICTIONS => Some(self.limits.clone()),
            mail_restrictions::ACCESS if params["fresh"] == true => OWNERS
                .iter()
                .position(|owner| params["agent_id"] == *owner)
                .map(|index| self.access[index].clone()),
            _ => None,
        };
        Box::pin(ready(answer.ok_or(CallError::Transport)))
    }
}

impl MailOpener for Registry {
    fn open_mail_ack<'a>(&'a self, _: &'a str, _: NonZeroU64, _: Instant) -> OpenedAck<'a> {
        Box::pin(ready(Err(CallError::Transport)))
    }
}

impl Registry {
    fn new(rows: &[Value], effective_ms: u64) -> Option<Self> {
        let [first, second] = ADDRESSES.map(|address| {
            rows.iter()
                .find(|row| row["address"] == address && row["can_assign"] == true)
        });
        let address_ids = [
            first?["address_id"].as_str()?,
            second?["address_id"].as_str()?,
        ];
        let limits = OWNERS.map(|owner| {
            json!({
                "agent_id":owner,"restriction_revision":"1","broad_access_restricted":true,
            })
        });
        Some(Self {
            limits: json!({"restrictions":limits,"log_position":"1","sync_state":"current"}),
            access: [0, 1].map(|i| {
                json!({
                    "log_position":"1","restriction_revision":"1","broad_access_restricted":true,
                    "residence":"here","residence_revision":"0","sync_state":"current",
                    "assignments":[{
                        "agent_id":OWNERS[i],"assignment_id":ASSIGNMENTS[i],"revision":"1",
                        "address_id":address_ids[i],"address":ADDRESSES[i],"rule":{"all_new":true},
                        "effective_ms":effective_ms,"history":[],"state":"active",
                        "source":"apple_mail","module_id":"cerebellum","computer_id":MACHINE,
                    }]
                })
            }),
        })
    }
}

async fn run(
    process: MailProcess,
    home: &Path,
    effective_ms: u64,
    expected: [usize; 2],
    exhaust: bool,
) -> Option<String> {
    let machine = MachineId::parse(MACHINE).ok()?;
    let current = MailProcess::running(std::time::Instant::now() + Duration::from_secs(2)).ok()?;
    if current.never_asking() != process.never_asking() {
        return None;
    }
    // The adapter compares the unmodified lookup result for process identity.
    // Its Mail events still never prompt for macOS permission.
    let source = AppleMail::new(Arc::new(Native), Arc::default()).for_attended_pair(current);
    let mail = Arc::new(MailWorker::start(source).ok()?);
    // The registry needs a real picker ID to assign an account. The same
    // worker must prove the whole fixture before any of the routes can read.
    let inventory = mail
        .assigned_picker(
            Loopback::Refuse,
            std::time::Instant::now() + Duration::from_secs(10),
        )
        .await
        .ok()?
        .ok()?;
    let picker = serde_json::to_value(inventory.picker(&machine)?).ok()?;
    let registry = Arc::new(Registry::new(
        picker["addresses"].as_array()?,
        effective_ms,
    )?);
    let store = Arc::new(AbilityGrants::at_data_home(
        home,
        Some("attended-mail-fixture".into()),
    ));
    store.mail_call_records_opened(true).ok()?;
    let restrictions = mail_restrictions::start_attended(&store, registry, MACHINE).await?;
    let mut planes = Planes::with_browser_config_journaling(
        Arc::new(HealthState::default()),
        None,
        JournalPersistence::Isolated,
    );
    Arc::get_mut(&mut planes.management)?
        .abilities
        .ability_grants = Some(Arc::clone(&store));
    planes.mail_address = Some(Arc::clone(&mail));
    planes.mail_source.install(Service::start(
        &restrictions,
        store,
        mail,
        machine.clone(),
        home,
        |_| {},
    )?);
    planes.assigned_mail = Some(Config {
        machine,
        data_home: home.into(),
    });
    let mut desktop = bind(None, false);
    desktop.operator_app = Some(OperatorApp::new("alfonso-desktop", 42));
    planes.routes.insert(2, 1, desktop);
    planes
        .routes
        .insert(3, 1, bind(Some(principal("basal")), false));
    planes
        .routes
        .insert(4, 1, bind(Some(principal("entorhinal")), false));
    for (i, owner) in OWNERS.iter().enumerate() {
        let scope = ScopeStamp::new(principal("prefrontal"), "desk-mail", 1, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_agent_id(Some((*owner).into()))
                    .with_delegates(true),
            );
        planes.routes.insert(
            5 + i as u16,
            1,
            bind(Some(principal("prefrontal")), true).with_scope(Some(scope)),
        );
    }

    let mut rig = Rig { planes, corr: 0 };
    for route in [2, 4] {
        let found = rig
            .request(route, "mail.source_addresses", json!({}))
            .await?;
        if found["result"] != picker {
            return None;
        }
    }
    let signal = rig
        .enter(2, json!({"method":"mail.source_state_watch", "params":{}}))
        .await?;
    if signal.header.ty != FrameType::StreamData
        || !serde_json::from_slice::<Value>(&signal.body).ok()?["digest"].is_string()
    {
        return None;
    }
    let mut opened = 0;
    let scratch = Directory::open(home).ok()??;
    let mut positions = match scratch.read(POSITIONS, 2_048).ok()? {
        Some(bytes) => serde_json::from_slice::<[Value; 2]>(&bytes).ok()?,
        None => [Value::Null, Value::Null],
    };
    for (i, count) in expected.into_iter().enumerate() {
        let batch = rig.draw(i, positions[i].clone()).await?;
        match (count, batch["outcome"].as_str()) {
            (0, Some("nothing")) => positions[i] = batch.get("position")?.clone(),
            (_, Some("batch")) if batch["count"] == count => {
                let batch_ref = batch["batch_ref"].as_str()?;
                let list = rig
                    .tool(i, json!({"action":"list","batch_ref":batch_ref}))
                    .await?;
                let messages = list["messages"].as_array()?;
                if messages.len() != count {
                    return None;
                }
                let reference = messages.first()?["message_ref"].as_str()?;
                let mail = rig
                    .tool(i, json!({"action":"open","message_ref":reference}))
                    .await?;
                if mail["message_ref"] != reference
                    || mail["text"].as_str().is_none_or(str::is_empty)
                {
                    return None;
                }
                opened += 1;
                let accepted = rig.draw(i, batch["position"].clone()).await?;
                if accepted["outcome"] != "nothing" {
                    return None;
                }
                positions[i] = accepted.get("position")?.clone();
            }
            _ => return None,
        }
        let state = rig
            .request(
                2,
                "mail.source_state",
                json!({"assignment_id":ASSIGNMENTS[i],"revision":"1"}),
            )
            .await?;
        if state["result"]["state"]["code"] != "ok" {
            return None;
        }
        let gap = rig
            .request(
                2,
                "mail.gap_seen",
                json!({"assignment_id":ASSIGNMENTS[i],"expected_revision":"1","gap_id":"unused"}),
            )
            .await?;
        if gap["error"]["code"] != "changed_since_review" {
            return None;
        }
    }
    scratch
        .replace(POSITIONS, &serde_json::to_vec(&positions).ok()?)
        .ok()?;
    if exhaust {
        check_reads_at_the_limit(&mut rig, process, &positions[0]).await?;
    }
    rig.planes.mail_source.close();
    Some(format!(
        "assigned accounts=2 batches={} opens={opened} exhausted_reads_refused={exhaust}",
        expected.into_iter().filter(|count| *count > 0).count()
    ))
}

async fn check_reads_at_the_limit(
    rig: &mut Rig,
    process: MailProcess,
    position: &Value,
) -> Option<()> {
    let active = rig.tool(0, json!({"action":"list"})).await?;
    let reference = active["messages"].as_array()?.first()?["message_ref"].as_str()?;
    // Prove the reference is usable before exhausting the process that issued it.
    let open = json!({"action":"open","message_ref":reference});
    rig.tool(0, open.clone()).await?;
    let picker = rig.request(2, "mail.source_addresses", json!({})).await?;
    let rows = picker["result"]["addresses"].as_array()?;
    if rows.len() != 2 || Registry::new(rows, 0).is_none() {
        return None;
    }

    tokio::task::spawn_blocking(move || exhaust_fixture(process))
        .await
        .ok()??;
    for action in [json!({"action":"list"}), open] {
        let refusal = rig.tool_reply(0, action).await?;
        if refusal["errorCode"] != "source_unavailable"
            || refusal.get("structuredContent").is_some()
        {
            return None;
        }
    }
    let batch = rig.draw(0, position.clone()).await?;
    (batch["outcome"] == "not_now" && batch.get("count").is_none()).then_some(())
}

fn exhaust_fixture(process: MailProcess) -> Option<()> {
    let process = process.never_asking();
    let window = || {
        let limit = Duration::from_secs(2);
        EventWindow::new(std::time::Instant::now() + limit, limit)
    };
    for _ in 0..64 {
        let made = crate::mail_desk::made_by_programs(&process).ok()?;
        if made.used_up
            && matches!(
                process.accounts(&mut window()),
                Err(MailError::Transport(-1712))
            )
        {
            return Some(());
        }
        match process.make(&mut window()) {
            Ok(_) | Err(MailError::Transport(-1712)) => (),
            Err(_) => return None,
        }
    }
    None
}

fn principal(module: &str) -> Principal {
    Principal::Reserved {
        module_id: module.into(),
    }
}

fn bind(who: Option<Principal>, tool: bool) -> AcceptedBindFacts {
    let target = if tool {
        RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        }
    } else {
        RouteTarget::ManagementSurface {
            module_id: "cerebellum".into(),
        }
    };
    AcceptedBindFacts::from_bind(&BindIdentity::new("test", "chat"), who, None, None, &target)
}

struct Rig {
    planes: Planes,
    corr: u64,
}

impl Rig {
    async fn enter(&mut self, route: u16, request: Value) -> Option<Frame> {
        self.corr += 1;
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            route,
            1,
            self.corr,
            serde_json::to_vec(&request).ok()?,
        )
        .ok()?;
        let (writer, mut reader) = mpsc::channel(16);
        crate::handle_frame(frame, &writer, &self.planes)
            .await
            .ok()?;
        let response = tokio::time::timeout(Duration::from_secs(22), reader.recv())
            .await
            .ok()??;
        (response.header.corr == self.corr).then_some(response)
    }

    async fn request(&mut self, route: u16, method: &str, params: Value) -> Option<Value> {
        let reply = self
            .enter(route, json!({"method":method,"params":params}))
            .await?;
        (reply.header.ty == FrameType::Response)
            .then(|| serde_json::from_slice(&reply.body).ok())?
    }

    async fn draw(&mut self, index: usize, position: Value) -> Option<Value> {
        let params =
            json!({"assignment_id":ASSIGNMENTS[index],"revision":"1","accepted_position":position});
        let end = Instant::now() + Duration::from_secs(25);
        loop {
            let reply = self.request(3, "mail.next_batch", params.clone()).await?;
            let result = reply.get("result")?;
            if result["outcome"] != "not_now" || result["state"]["code"] != "starting" {
                return Some(result.clone());
            }
            if Instant::now() >= end {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn tool(&mut self, index: usize, arguments: Value) -> Option<Value> {
        self.tool_reply(index, arguments)
            .await?
            .as_object_mut()?
            .remove("structuredContent")
    }

    async fn tool_reply(&mut self, index: usize, mut arguments: Value) -> Option<Value> {
        arguments["assignment_id"] = json!(ASSIGNMENTS[index]);
        arguments["revision"] = json!("1");
        let response = self
            .enter(
                5 + index as u16,
                json!({"name":"mail_apple","arguments":arguments}),
            )
            .await?;
        if response.header.ty != FrameType::Response {
            return None;
        }
        serde_json::from_slice(&response.body).ok()
    }
}
