//! Host-side admission and reply delivery for the agent-data participant.

use std::sync::Arc;

use cortexkit_role_agent_data::{errors::RefusalCode, request::Request};
use serde::Deserialize;
use serde_json::{json, Value};
use subc_protocol::{Frame, Principal, RouteTarget};
use tokio::sync::{mpsc, oneshot};

use crate::{
    agent_data::{
        error, unavailable,
        write_context::{AgentDataWrite, Failure, WriteContext, WriteTurn},
    },
    terminal_arbiter::TerminalArbiter,
    AcceptedBindFacts, ModuleError, Planes,
};

pub(crate) mod door;
pub(crate) mod waiting;

impl WriteTurn for TerminalArbiter {
    fn watch_reply(&self) -> oneshot::Receiver<bool> {
        TerminalArbiter::watch_reply(self)
    }

    fn publish_read(&self, publish: Box<dyn FnOnce() + '_>) -> bool {
        self.publish_agent_data_read(publish)
    }

    fn authorize_write(&self, kind: AgentDataWrite) -> bool {
        self.authorize_agent_data_write(kind)
    }

    fn release_outcome(&self) {
        self.release_agent_data_outcome();
    }

    fn silence_outcome(&self) -> bool {
        self.silence_agent_data_outcome()
    }
}

pub(crate) fn bind_admitted(principal: &Option<Principal>, target: &RouteTarget) -> bool {
    is_driver(principal)
        && matches!(target, RouteTarget::InternalService {module_id,service_id} if module_id == "cerebellum" && service_id == cortexkit_role_agent_data::SERVICE_ID)
}

fn is_driver(principal: &Option<Principal>) -> bool {
    matches!(principal, Some(Principal::Reserved {module_id}) if cortexkit_role_agent_data::caller_admitted(&format!("reserved:{module_id}")))
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    facts: &AcceptedBindFacts,
    planes: &Planes,
) -> Result<(), ModuleError> {
    let outcome = if !is_driver(&facts.principal) {
        Err(error(
            RefusalCode::CallerForbidden,
            "agent-data admits only reserved:entorhinal",
        ))
    } else {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Envelope {
            method: String,
            params: Value,
        }
        match serde_json::from_slice::<Envelope>(&frame.body) {
            Err(_) => Err(error(
                RefusalCode::InvalidRequest,
                "invalid agent-data envelope",
            )),
            Ok(body) => match Request::decode(&body.method, &body.params) {
                Err(e) => Err(e),
                Ok(request) => {
                    let op = request.op();
                    let turn =
                        TerminalArbiter::current().map(|turn| -> Arc<dyn WriteTurn> { turn });
                    let writes = WriteContext::capture(turn);
                    match planes
                        .agent_data
                        .execute(&planes.private_content, request, writes)
                        .await
                    {
                        Ok(reply) => Ok(reply),
                        Err(Failure::Silent) => return Ok(()),
                        Err(Failure::Refusal(e)) => Err({
                            if cortexkit_role_agent_data::errors::allowed_refusals(op)
                                .contains(&e.code)
                            {
                                e
                            } else {
                                unavailable(e)
                            }
                        }),
                    }
                }
            },
        }
    };
    let (ty, body) = match outcome {
        Ok(reply) => (subc_protocol::FrameType::Response, json!({"result":reply})),
        Err(e) => (
            subc_protocol::FrameType::Error,
            serde_json::to_value(e).map_err(ModuleError::Json)?,
        ),
    };
    let response = Frame::build_with_version(
        frame.header.ver,
        ty,
        subc_protocol::Flags::new(false, subc_protocol::Priority::Background, false),
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
        serde_json::to_vec(&body).map_err(ModuleError::Json)?,
    )
    .map_err(|e| ModuleError::Message(e.to_string()))?;
    crate::send(writer, response).await
}
