use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use cerebellum_ability::{
    changes,
    helper_server::pim_changes::{expected_result, InspectReply},
    Token,
};
use serde_json::Value;

use super::*;
use crate::{
    ability::call::AbilityCall,
    ability_helper::change_turn::{ChangeDeadline, Handoff, HandoffEnd, NotSent},
    ability_use::organizer::{replies, source::ChangeRequest},
};

struct ProbeHandoff;

impl Handoff for ProbeHandoff {
    fn ended(self, _: HandoffEnd) {}
}

/// Send one synthetic request through the two inspections, the worker and
/// the same reply writer. Only available in an attended desk-probe build.
#[doc(hidden)]
pub(crate) fn change_for_probe(
    op: &str,
    input: Value,
    folder: &str,
    new_call: fn(subc_protocol::Frame) -> Arc<dyn AbilityCall>,
) -> Result<Value, String> {
    let scratch = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .ok_or("no scratch home")?;
    let meta = scratch.symlink_metadata().map_err(|_| "no scratch home")?;
    let root = Path::new("/tmp/cereb-desk")
        .canonicalize()
        .map_err(|_| "no scratch root")?;
    if std::env::var_os("CK_DESK_PROBE_APPROVED").as_deref() != Some(std::ffi::OsStr::new("1"))
        || !meta.is_dir()
        || meta.mode() & 0o7777 != 0o700
        || meta.uid() != cerebellum_macos::effective_user_id()
        || scratch
            .canonicalize()
            .map_err(|_| "no scratch home")?
            .parent()
            != Some(root.as_path())
    {
        return Err("desk check is not approved with a private scratch home".into());
    }
    let bytes = serde_json::to_vec(&input).map_err(|_| "invalid fixture input")?;
    let change = changes::decode("@cortexkit/ability-notes", op, &bytes)
        .map_err(|_| "invalid fixture input")?;
    let request = ChangeRequest {
        token: Token::Notes,
        op: op.into(),
        input,
        scope: [folder.into()].into(),
    };
    let runtime = tokio::runtime::Runtime::new().map_err(|_| "no runtime")?;
    runtime.block_on(async {
        let frame = subc_protocol::Frame::build(
            subc_protocol::FrameType::Request,
            crate::control_flags(),
            19,
            1,
            7,
            b"{}".to_vec(),
        )
        .map_err(|_| "no request frame")?;
        let gate = new_call(frame);
        let deadline = ChangeDeadline::new(tokio::time::Instant::now() + Duration::from_secs(30));
        let turns = native_turns().map_err(|_| "no Notes worker")?;
        let InspectReply::Inspected { inspection } = turns
            .inspect(request.clone(), deadline, gate.clone())
            .await
            .map_err(stop_text)?
        else {
            return Err("inspection refused".into());
        };
        let expected =
            expected_result(&change, &inspection).map_err(|_| "invalid fixture projection")?;
        let mut session = turns
            .take(deadline, gate.as_ref())
            .await
            .map_err(stop_text)?
            .open_session();
        session.inspect(request, gate).await.map_err(stop_text)?;
        let outcome = session
            .apply(expected, async { Ok::<_, ()>(ProbeHandoff) })
            .await
            .map_err(|error| match error {
                NotSent::Commit(()) => "commit refused".into(),
                NotSent::Stopped(stop) => stop_text(stop),
            })?;
        Ok(replies::reply_for_probe(change.operation(), outcome))
    })
}

fn stop_text(stop: ChangeStop) -> String {
    match stop {
        ChangeStop::SourceRefused(code) => code.into(),
        _ => format!("{stop:?}"),
    }
}
