//! A scratch module instance in this process, called exactly as a session's
//! agent would call it: a bound tool route whose consumer reads
//! tool-result/v1 results, carrying `computer_use` read requests.
//!
//! The planes use isolated storage: in-memory journal, grants and call
//! records, and a card registry file inside the scratch folder. Nothing is
//! read from or written to the operator's module data or settings.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cerebellum::cingulate_client::desk::FileRegistryStore;
use cerebellum::{
    control_flags, handle_frame_for_test, session_caller_principal_for_test, AcceptedBindFacts,
    HealthState, JournalPersistence, Planes,
};
use serde_json::{json, Value};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    BindIdentity, Frame, FrameType, Principal, RouteTarget,
};
use tokio::sync::mpsc;

use super::checks::SourceWindow;
use super::consent::QuietAllowing;

const AGENT: &str = "picture-text-desk";
/// The route's session, which is also its conversation key.
const SESSION: &str = "picture-text-desk";
const CHANNEL: u16 = 41;
const EPOCH: u32 = 1;
const REPLY_WAIT: Duration = Duration::from_secs(60);

#[cfg(target_os = "macos")]
fn mac_picture_plane() -> Result<cerebellum::computer_capability::RunningComputerPlane, String> {
    use cerebellum::computer::{dispatch::UserIdleEstimator, platform::MacOs26PlatformDriver};
    use cerebellum::computer_capability::{computer_audit, ComputerPlane};

    let audit = computer_audit(JournalPersistence::Isolated).map_err(|error| error.to_string())?;
    let idle = Arc::new(Mutex::new(UserIdleEstimator::new()));
    // The native picture bracket checks the driver's takeover review as well
    // as the plane's admission. Give only this isolated driver a desk binding;
    // the route below admits read_state, not any input capability.
    Ok(ComputerPlane::with_synthetic_driver(audit, move || {
        MacOs26PlatformDriver::default()
            .without_expected_post_condition()
            .with_takeover_dispatch_review_revision(Some("picture-text-desk-unreviewed".into()))
            .with_shared_user_idle(Arc::clone(&idle))
    })
    .with_fronting_bracket_admitted(true)
    .with_app_use_fronting_admitted(true))
}

#[cfg(windows)]
fn require_picture_permissions(
    report: &cerebellum::computer::platform::PermissionLivenessReport,
) -> Result<(), String> {
    use cerebellum::computer::platform::{PermissionLiveness, PermissionService};

    for service in [
        PermissionService::Accessibility,
        PermissionService::ScreenRecording,
    ] {
        let state = report.state(service);
        if state != PermissionLiveness::Live {
            return Err(format!("Windows startup permission {service:?}: {state:?}"));
        }
    }
    Ok(())
}

fn read_arguments(target: &str, picture: bool) -> Value {
    let mut arguments = json!({"action": "read_state", "target": target});
    if picture {
        arguments["include_image"] = json!(true);
        // Background app-use mode is the default. In that mode this request
        // uses the picture bracket. The driver brings the test app forward
        // first, so the bracket finds it already in front: it switches and
        // restores nothing, and the capture gets the whole per-call limit.
        // The request stays so a read whose front was lost still fronts.
        #[cfg(target_os = "macos")]
        {
            arguments["bring_to_front"] = json!(true);
        }
    }
    arguments
}

pub struct Wire {
    planes: Planes,
    corr: u64,
    pub target: Arc<Mutex<Option<String>>>,
    pub cards: Arc<Mutex<Vec<Value>>>,
}

impl Wire {
    pub fn new(registry: PathBuf) -> Result<Self, String> {
        // The Windows constructor uses this same cached production startup
        // context to install the UI Automation source and permission report.
        #[cfg(windows)]
        require_picture_permissions(&cerebellum::default_computer_context().permissions)?;
        let mut planes = Planes::with_browser_config_journaling(
            Arc::new(HealthState::new()),
            None,
            JournalPersistence::Isolated,
        );
        #[cfg(target_os = "macos")]
        {
            planes.computer = Ok(Arc::new(mac_picture_plane()?));
        }
        #[cfg(windows)]
        if !planes.computer_admitted.contains("computer.read_state") {
            return Err("Windows startup did not admit computer.read_state".into());
        }
        planes
            .computer
            .as_ref()
            .map_err(|error| error.to_string())?;
        // Keep this route read-only even when the Windows build admits more.
        planes.computer_admitted = Arc::new(["computer.read_state".to_string()].into());
        let consent = Arc::new(QuietAllowing::default());
        let target = Arc::clone(&consent.target);
        let cards = Arc::clone(&consent.cards);
        let planes = planes.with_cingulate(consent, Arc::new(FileRegistryStore::new(registry)));
        let facts = AcceptedBindFacts::from_bind(
            &BindIdentity::new(AGENT, SESSION),
            session_caller_principal_for_test(),
            Some(&json!({
                "agentProjectId": AGENT,
                "sessionKind": "primary",
                "effectiveCapabilityScope": ["*"],
            })),
            Some(&[
                "elicitation".to_string(),
                cortexkit_role_tool_provider::TOOL_RESULT_V1_CAPABILITY.to_string(),
            ]),
            &RouteTarget::ToolProvider {
                module_id: "cerebellum".into(),
            },
        )
        .with_scope(Some(
            ScopeStamp::new(
                Principal::Reserved {
                    module_id: "prefrontal".into(),
                },
                SESSION,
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
        planes.routes.insert_for_test(CHANNEL, EPOCH, facts);
        Ok(Self {
            planes,
            corr: 0,
            target,
            cards,
        })
    }

    /// One `computer_use` read of `target`, with a picture when asked. The
    /// reply is the tool-result/v1 body the route's consumer would receive.
    pub async fn read(&mut self, target: &str, picture: bool) -> Result<Value, String> {
        self.corr += 1;
        let corr = self.corr;
        let body = json!({"name": "computer_use", "arguments": read_arguments(target, picture)});
        let request = Frame::build(
            FrameType::Request,
            control_flags(),
            CHANNEL,
            EPOCH,
            corr,
            serde_json::to_vec(&body).map_err(|error| error.to_string())?,
        )
        .map_err(|error| format!("request frame: {error:?}"))?;
        let (writer, mut outgoing) = mpsc::channel(16);
        // Boxed so the serve future lives on the heap, not in this frame.
        Box::pin(handle_frame_for_test(request, &writer, &self.planes))
            .await
            .map_err(|error| format!("request failed: {error:?}"))?;
        tokio::time::timeout(REPLY_WAIT, async {
            while let Some(reply) = outgoing.recv().await {
                let header = reply.header;
                if (header.channel, header.epoch, header.corr) != (CHANNEL, EPOCH, corr) {
                    continue;
                }
                let parsed: Value = serde_json::from_slice(&reply.body)
                    .map_err(|_| "reply is not JSON".to_string())?;
                return if header.ty == FrameType::Response {
                    Ok(parsed)
                } else {
                    Err(format!("error frame: {parsed}"))
                };
            }
            Err("the route closed before its reply".to_string())
        })
        .await
        .map_err(|_| "no reply within 60 s".to_string())?
    }

    /// The window the module recorded for a picture it returned on this
    /// route: the process and start time it was granted for, and the window
    /// number the picture was captured from.
    pub fn recorded_source(&self, image_id: &str) -> Option<SourceWindow> {
        let sessions = self.planes.management.app_state_sessions();
        let image = sessions.resolve_image(SESSION, image_id)?;
        let window = sessions.image_window(SESSION, image_id)?;
        Some(SourceWindow {
            pid: image.pid,
            start: image.process_generation,
            window: u64::from(window),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn mac_picture_reads_request_temporary_fronting_but_plain_reads_do_not() {
        assert_eq!(
            read_arguments("scratch-app", true),
            json!({"action": "read_state", "target": "scratch-app", "include_image": true, "bring_to_front": true})
        );
        assert_eq!(
            read_arguments("scratch-app", false),
            json!({"action": "read_state", "target": "scratch-app"})
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_setup_refuses_an_unresolved_startup_report() {
        assert_eq!(
            require_picture_permissions(&Default::default()),
            Err("Windows startup permission Accessibility: Unresolved".into())
        );
    }
}
