//! The two Photoshop commands for the attended check
//! (`examples/photoshop_desk_check.rs`). A call goes the whole way an agent's
//! call goes: the route, the saved permission, the worker and the real adapter.
//! The permission and the journal exist only in memory, and pictures go to a
//! folder of the check instead of the person's own Pictures.

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
use std::sync::Mutex;
use std::{
    path::PathBuf,
    sync::{Arc, OnceLock},
};

use cerebellum_ability::{
    app_command::AppCommand,
    package::{parse_builtin, PHOTOSHOP_EXPORT},
};
use serde_json::{json, Value};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::sync::mpsc;

use crate::{
    ability::{app_command_reviewed, host_builtin, platform},
    ability_grants::{turn_on::AbilityVersion, GrantRow, Picks},
    AcceptedBindFacts, HealthState, JournalPersistence, Planes,
};

const AGENT: &str = "photoshop-desk-check";
const CHANNEL: u16 = 61;
const EPOCH: u32 = 1;

/// Takes the place of the person's home folder in the `export` command.
pub(super) static PICTURES_HOME: OnceLock<PathBuf> = OnceLock::new();

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
static TEMPORARY: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(all(feature = "desk-probe", target_os = "macos"))]
pub(super) fn temporary_folder() -> Option<PathBuf> {
    TEMPORARY.lock().unwrap().clone()
}

/// Whether this build offers the two commands at all.
pub fn commands_in_this_build() -> bool {
    app_command_reviewed(platform(), AppCommand::PhotoshopExport)
}

/// Save every later export of this process in `Pictures/Alfonso` of this
/// folder. It must have a `Pictures` folder. False if one was chosen before.
pub fn save_pictures_in(home: PathBuf) -> bool {
    PICTURES_HOME.set(home).is_ok()
}

/// A host with one agent that has Photoshop export turned on.
pub struct Host {
    planes: Planes,
    calls: u64,
}

impl Default for Host {
    fn default() -> Self {
        Self::new(Planes::with_browser_config_journaling(
            Arc::new(HealthState::new()),
            None,
            JournalPersistence::Isolated,
        ))
    }
}

impl Host {
    fn new(planes: Planes) -> Self {
        turn_on(&planes);
        planes.routes.insert(CHANNEL, EPOCH, agent());
        Self { planes, calls: 0 }
    }

    /// Exercise the real export command on an unwritable or nearly full test
    /// disk without redirecting the attended check's other exports.
    #[cfg(all(feature = "desk-probe", target_os = "macos"))]
    pub async fn export_in(&mut self, input: Value, temporary: PathBuf) -> Value {
        struct Reset;
        impl Drop for Reset {
            fn drop(&mut self) {
                *TEMPORARY.lock().unwrap() = None;
            }
        }

        {
            let mut active = TEMPORARY.lock().unwrap();
            if active.is_some() {
                drop(active);
                panic!("a desk export already has a temporary folder");
            }
            *active = Some(temporary);
        }
        let _reset = Reset;
        self.call("export", input).await
    }

    /// Call `documents` or `export` as the agent, and return the whole answer.
    pub async fn call(&mut self, action: &str, input: Value) -> Value {
        self.calls += 1;
        let request = json!({
            "name": crate::flat_tools::ABILITY_USE,
            "arguments": {"ability": PHOTOSHOP_EXPORT, "action": action, "input": input},
        });
        let frame = Frame::build(
            FrameType::Request,
            crate::control_flags(),
            CHANNEL,
            EPOCH,
            self.calls,
            serde_json::to_vec(&request).expect("a JSON request"),
        )
        .expect("a small request frame");
        let (writer, mut outgoing) = mpsc::channel(8);
        Box::pin(crate::handle_frame(frame, &writer, &self.planes))
            .await
            .expect("the isolated host handles its own request");
        let reply = outgoing.recv().await.expect("one reply for one request");
        serde_json::from_slice(&reply.body).expect("a JSON reply")
    }
}

/// Save the permission that a person gives by turning the ability on.
fn turn_on(planes: &Planes) {
    let manifest = host_builtin(PHOTOSHOP_EXPORT)
        .expect("a built-in ability")
        .manifest;
    let package = parse_builtin(manifest).expect("the built-in manifest");
    let version = AbilityVersion::from_package(&package);
    let grants = planes.management.abilities.ability_grants.as_ref();
    let grants = grants.expect("an isolated host keeps permissions in memory");
    let stamp = grants
        .snapshot(AGENT, PHOTOSHOP_EXPORT)
        .expect("permissions in memory")
        .stamp;
    let row = GrantRow {
        agent_id: AGENT.into(),
        ability: version.ability,
        reach: version.reach,
        reach_digest: version.reach_digest,
        acts_allowed: version.acts,
        picks: Picks {
            apps: vec![],
            sites: vec![],
            stores: Default::default(),
        },
        granted_at_ms: 1,
        machine_uuid: None,
    };
    grants
        .compare_and_write(row, stamp)
        .expect("permissions in memory")
        .expect("nobody else changes them");
}

/// An interactive agent, as the daemon presents one.
fn agent() -> AcceptedBindFacts {
    let prefrontal = Principal::Reserved {
        module_id: "prefrontal".into(),
    };
    let mut agent = AcceptedBindFacts::from_bind(
        &BindIdentity::new(AGENT, "session"),
        Some(prefrontal.clone()),
        None,
        None,
        &RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
    )
    .with_scope(Some(
        ScopeStamp::new(prefrontal, AGENT, 1, ScopeKind::Head)
            .with_owner_authorized(true)
            .with_attributes(
                ScopeAttributes::new()
                    .with_delegates(true)
                    .with_agent_id(Some(AGENT.into())),
            ),
    ));
    agent.effective_capability_scope = Some(vec![crate::flat_tools::ABILITY_USE_CAPABILITY.into()]);
    agent
}

#[cfg(test)]
mod tests {
    use cerebellum_ability::{app_command::CommandArgs, Platform};

    use super::*;
    use crate::ability_use::host_command::Outcome;

    /// Without a person nobody can try the check itself. This shows at least
    /// that a call of its host gets to the commands and brings back an answer.
    #[tokio::test]
    async fn a_call_of_the_attended_check_reaches_the_commands() {
        let mut planes = crate::isolated_test_planes(&Arc::new(HealthState::new()));
        let management = Arc::get_mut(&mut planes.management).unwrap();
        Arc::get_mut(&mut management.abilities.abilities)
            .unwrap()
            .platform = Platform::MacOs;
        management
            .abilities
            .ability_access_fixture
            .invoke_app_command = Some(Arc::new(|_, args| {
            let code = match args {
                CommandArgs::PhotoshopDocuments => "documents reached",
                CommandArgs::PhotoshopExport(_) => "export reached",
                _ => "another command",
            };
            Box::pin(async move { Outcome::Refused(code) })
        }));
        let mut host = Host::new(planes);
        let documents = host.call("documents", json!({})).await;
        assert_eq!(documents["outcome"], "documents reached", "{documents}");
        let export = json!({"document": 7, "format": "png"});
        let export = host.call("export", export).await;
        assert_eq!(export["outcome"], "export reached", "{export}");
    }
}
