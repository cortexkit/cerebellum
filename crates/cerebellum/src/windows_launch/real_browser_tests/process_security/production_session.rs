//! Drive Chrome through the production module's authenticated registration pipe.

use std::{io, path::Path, time::Duration};

use serde_json::{json, Value};
use subc_client_rs::config::Layer;
use subc_protocol::config::{ConfigGetReply, ConfigStatus, ConfigView, CONFIG_GATE_CAPABILITY};
use subc_protocol::scope::{ScopeAttributes, ScopeKind, ScopeStamp};
use subc_protocol::{
    BindIdentity, Flags, Frame, FrameType, ModuleHelloAckBody, Priority, RouteTarget,
    PROTOCOL_VERSION,
};
use tokio::io::{AsyncRead, AsyncWrite};

const CONTROL_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSER_TIMEOUT: Duration = Duration::from_secs(35);
const ROUTE: (u16, u32) = (10, 1);
const CONTROL: (u16, u32) = (0, 0);

pub(super) async fn launch_and_close(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    hello_corr: u64,
    chrome: &Path,
) -> io::Result<()> {
    let ack = ModuleHelloAckBody {
        negotiated_ver: PROTOCOL_VERSION,
        subc_ops: Vec::new(),
        subc_capabilities: vec![CONFIG_GATE_CAPABILITY.into()],
        storage: None,
        machine_id: None,
    };
    write(stream, FrameType::HelloAck, CONTROL, hello_corr, &ack).await?;
    answer_setting(stream, "config.declare", json!({"op":"config.declare"})).await?;

    // The module uses only its daemon-approved settings. Supply the CI install
    // and mark it as configured, without consulting the user's settings file.
    let mut view = ConfigView::new(
        1,
        json!({"browser": {"executable_path": chrome}}),
        [("/browser/executable_path".into(), Layer::User)].into(),
        vec![],
        ConfigStatus::Pending,
    );
    view.attempt = Some(2);
    answer_setting(
        stream,
        "config.get",
        serde_json::to_value(ConfigGetReply::new(None, Some(view)))?,
    )
    .await?;
    // A successful apply report tells us the module is ready for browser calls.
    answer_setting(stream, "config.applied", json!({"op":"config.applied"})).await?;

    bind(stream).await?;
    let launched = browser_call(stream, 2, json!({"browser":"own", "action":"launch"})).await?;
    if launched["outcome"] != "launched" {
        return Err(io::Error::other(format!(
            "production launch refused: {launched}"
        )));
    }
    let session = launched["browser_session_id"]
        .as_str()
        .ok_or_else(|| io::Error::other("production launch did not name the browser session"))?;
    let closed = browser_call(
        stream,
        3,
        json!({"browser":"own", "action":"close", "browser_session_id":session}),
    )
    .await?;
    if closed["outcome"] != "closed" {
        return Err(io::Error::other(format!(
            "production close refused: {closed}"
        )));
    }
    Ok(())
}

async fn bind(stream: &mut (impl AsyncRead + AsyncWrite + Unpin)) -> io::Result<()> {
    use subc_protocol::session::ModuleControlRequest;

    let principal = crate::session_caller_principal_for_test().expect("fixture session principal");
    let project = "windows-process-access-fixture";
    let scope = ScopeStamp::new(principal.clone(), project, 1, ScopeKind::Head)
        .with_owner_authorized(true)
        .with_attributes(
            ScopeAttributes::new()
                .with_agent_id(Some(project.into()))
                .with_delegates(true),
        );
    let bind = ModuleControlRequest::RouteBind {
        role_versions: None,
        call_mode: None,
        route_channel: ROUTE.0,
        epoch: ROUTE.1,
        target: RouteTarget::ToolProvider {
            module_id: "cerebellum".into(),
        },
        identity: BindIdentity::new(project, "process-access-session"),
        principal: Some(principal),
        consumer_capabilities: None,
        admission_facts: Some(json!({
            "agentProjectId": project,
            "sessionKind": "primary",
            "effectiveCapabilityScope": ["*"],
            "browserControlOperations": ["browser.launch", "browser.close"],
        })),
        scope: Some(scope),
    };
    write(stream, FrameType::Request, CONTROL, 1, &bind).await?;
    let body = response(stream, CONTROL, 1, CONTROL_TIMEOUT).await?;
    if body["op"] != "route.bind" {
        return Err(io::Error::other(format!(
            "expected route.bind acknowledgement: {body}"
        )));
    }
    Ok(())
}

async fn answer_setting(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    expected_op: &str,
    reply: Value,
) -> io::Result<()> {
    let request = read(stream, CONTROL_TIMEOUT).await?;
    let body: Value = serde_json::from_slice(&request.body)?;
    if request.header.ty != FrameType::Request
        || request.header.channel != CONTROL.0
        || request.header.epoch != CONTROL.1
        || body["op"] != expected_op
    {
        return Err(io::Error::other(format!(
            "expected {expected_op}, got {body}"
        )));
    }
    write(
        stream,
        FrameType::Response,
        CONTROL,
        request.header.corr,
        &reply,
    )
    .await
}

async fn browser_call(
    stream: &mut (impl AsyncRead + AsyncWrite + Unpin),
    corr: u64,
    arguments: Value,
) -> io::Result<Value> {
    let body = json!({"name":"browser_use", "arguments":arguments});
    write(stream, FrameType::Request, ROUTE, corr, &body).await?;
    let reply = response(stream, ROUTE, corr, BROWSER_TIMEOUT).await?;
    Ok(reply
        .get("structuredContent")
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or(reply))
}

async fn response(
    stream: &mut (impl AsyncRead + Unpin),
    (channel, epoch): (u16, u32),
    corr: u64,
    timeout: Duration,
) -> io::Result<Value> {
    let frame = read(stream, timeout).await?;
    let body = serde_json::from_slice(&frame.body)?;
    if frame.header.ty != FrameType::Response
        || frame.header.channel != channel
        || frame.header.epoch != epoch
        || frame.header.corr != corr
    {
        return Err(io::Error::other(format!(
            "expected reply on ({channel}, {epoch}) for {corr}, got {:?}: {body}",
            frame.header
        )));
    }
    Ok(body)
}

async fn write(
    stream: &mut (impl AsyncWrite + Unpin),
    kind: FrameType,
    (channel, epoch): (u16, u32),
    corr: u64,
    body: &impl serde::Serialize,
) -> io::Result<()> {
    let flags = if channel == CONTROL.0 {
        crate::control_flags()
    } else {
        Flags::new(false, Priority::Interactive, false)
    };
    let frame = Frame::build(kind, flags, channel, epoch, corr, serde_json::to_vec(body)?)
        .map_err(io::Error::other)?;
    subc_transport::write_frame(stream, &frame)
        .await
        .map_err(io::Error::other)
}

async fn read(stream: &mut (impl AsyncRead + Unpin), timeout: Duration) -> io::Result<Frame> {
    tokio::time::timeout(timeout, subc_transport::read_frame(stream))
        .await
        .map_err(io::Error::other)?
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "module disconnected"))
}
