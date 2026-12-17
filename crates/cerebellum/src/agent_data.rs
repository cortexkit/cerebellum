//! The move driver's private-content participant. Import adds provenance before
//! replying; activation is bookkeeping, and release never removes provenance.
//!
//! Archiving and restoring an agent reuse the same steps. Releasing a cut to an
//! archive file is recorded exactly like releasing it to another computer: the
//! cut reads `released` and the local flags stay. A restore is a move back
//! whose cut comes from the file: `import` applies the union of the archived
//! flags at once, as on any move, while `activate` and `abort` are bookkeeping.
//! Abort therefore removes nothing, neither the flags held here before the
//! archive nor the ones the restore added; an extra flag only makes content
//! more private.
//!
//! This build reads version 3 checkpoints, written by a newer build that
//! stages an import and makes its labels effective only at activation. It
//! answers queries and `diverged` with their activated labels, replays their
//! saved replies and refuses every other operation on them; see `execute`.

mod carried;
mod checkpoint;
pub(crate) mod door;
mod transfer;
pub(crate) mod waiting;

use crate::{
    private_content::{PrivateContent, Source},
    AcceptedBindFacts, Frame, ModuleError, Planes,
};
use cerebellum_core::format_floor::DurableFormat;
use cortexkit_role_agent_data::{
    errors::{ErrorBody, RefusalCode},
    refs::Refs,
    request::Request,
    step::{self, Step},
    Op,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// The newest checkpoint version this build reads, as staging's floor check
/// sees it. Version 3 adds activated labels and staged imports; this build
/// reads and serves it but never writes it.
pub const CHECKPOINT_READ_FORMAT: DurableFormat = DurableFormat::new("agent-data-cuts", 3);
/// The checkpoint version this build writes and raises the floor to. Version
/// 2 records each agent's flags at its last export or import
/// (`checkpoint::Document::last`).
const CHECKPOINT_WRITE_FORMAT: DurableFormat = DurableFormat::new("agent-data-cuts", 2);
const FORMAT: &str = "cerebellum-marks/v1";
/// The format `describe` names for the agent ref kind, so entorhinal can check
/// that a receiving computer reads what this one writes.
const FLAGS_FORMAT: &str = "cerebellum-flags/1";
const STREAM: &str = "reserved:cerebellum";

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    v: u64,
    agent_id: String,
    sources: BTreeSet<Source>,
}

pub(crate) struct Participant {
    state: Arc<tokio::sync::Mutex<checkpoint::Document>>,
    path: Option<PathBuf>,
    requires_persistence: bool,
    door: Mutex<Option<Arc<dyn door::Door>>>,
    waiting: Mutex<waiting::Source>,
    /// Whether the checkpoint directory has been synced since this process
    /// started. Until it has, no request trusts what the directory holds.
    directory_synced: Arc<std::sync::atomic::AtomicBool>,
    last_view_retry: Mutex<Option<tokio::time::Instant>>,
    #[cfg(test)]
    after_retry_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

pub(crate) fn error(code: RefusalCode, message: impl Into<String>) -> ErrorBody {
    ErrorBody::new(code, message)
}

fn unavailable(why: impl std::fmt::Debug) -> ErrorBody {
    error(
        RefusalCode::Unavailable,
        format!("agent-data storage or door unavailable: {why:?}"),
    )
}

fn detailed(code: RefusalCode, message: &str, detail: Value) -> ErrorBody {
    let mut e = error(code, message);
    e.detail = Some(detail);
    e
}

pub(crate) fn bind_admitted(
    principal: &Option<subc_protocol::Principal>,
    target: &subc_protocol::RouteTarget,
) -> bool {
    is_driver(principal)
        && matches!(target, subc_protocol::RouteTarget::InternalService {module_id,service_id} if module_id == "cerebellum" && service_id == cortexkit_role_agent_data::SERVICE_ID)
}

fn is_driver(principal: &Option<subc_protocol::Principal>) -> bool {
    matches!(principal, Some(subc_protocol::Principal::Reserved {module_id}) if cortexkit_role_agent_data::caller_admitted(&format!("reserved:{module_id}")))
}

fn check_ref_kinds(op: Op, refs: &Refs) -> Result<(), ErrorBody> {
    let Some(other) = refs.as_slice().iter().find(|r| r.ref_kind != "agent") else {
        return Ok(());
    };
    if matches!(op, Op::Busy | Op::Prepare | Op::Export | Op::Release) {
        return Err(detailed(
            RefusalCode::UnknownRef,
            "only agent refs are held here",
            serde_json::to_value(other).unwrap(),
        ));
    }
    Err(error(
        RefusalCode::InvalidRequest,
        "only agent refs are supported",
    ))
}

impl Participant {
    pub(crate) fn in_memory() -> Self {
        Self {
            state: Arc::new(tokio::sync::Mutex::new(checkpoint::Document::default())),
            path: None,
            requires_persistence: false,
            door: Mutex::new(None),
            waiting: Mutex::new(waiting::Source::Isolated),
            directory_synced: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_view_retry: Mutex::new(None),
            #[cfg(test)]
            after_retry_read: Mutex::new(None),
        }
    }

    pub(crate) fn production() -> Self {
        Self::with_data_home(cerebellum_core::platform_dirs::data_home().as_deref())
    }

    fn with_data_home(home: Option<&Path>) -> Self {
        let path = home.map(|home| {
            let directory =
                cerebellum_core::format_floor::module_directory(home).join("agent-data");
            // Backups look for this directory even before an agent move writes a checkpoint.
            // Leave existing permissions alone; checkpoint writes still report storage errors.
            if !directory.is_dir() {
                let _ = cerebellum_core::private_fs::create_dir_all(&directory);
            }
            directory.join("cuts.json")
        });
        let participant = Self {
            path,
            requires_persistence: true,
            // Startup sets the route; until then, queries answer private.
            waiting: Mutex::new(waiting::Source::Unwired),
            ..Self::in_memory()
        };
        // A failed sync is not reported here: every request retries it first
        // and answers `unavailable` while it keeps failing.
        if let Some(path) = &participant.path {
            let _ = checkpoint::sync_at_start(path, &participant.directory_synced);
        }
        participant
    }

    pub(crate) fn set_door(&self, door: Arc<dyn door::Door>) {
        *self.door.lock().unwrap() = Some(door);
    }

    fn door(&self) -> Result<Arc<dyn door::Door>, ErrorBody> {
        self.door
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| unavailable("no session door configured"))
    }

    async fn execute(
        &self,
        marks: &Arc<PrivateContent>,
        request: Request,
    ) -> Result<Value, ErrorBody> {
        let op = request.op();
        let mut memory = self.state.clone().lock_owned().await;
        let loaded = self.load(&memory).await;
        // Every request reads the checkpoint, so the label store's activated
        // labels follow it; while it can't be read, every query answers marked.
        marks.publish_activated(
            loaded
                .as_ref()
                .ok()
                .map(checkpoint::Document::activated_view),
        );
        let mut document = loaded?;
        if op == Op::Describe {
            // Listing carried_import authorizes the driver to start transfers.
            // Keep the previous reply until staging and activation are atomic
            // and every driver understands the receiver's refusal codes.
            return Ok(json!({
                "ref_kinds":["agent"],
                "stores":[{"name":FORMAT,"sync_class":"agent"}],
                "external":false,
                "archive":true,
                "formats":{"writes":{"agent":FLAGS_FORMAT},"reads":[FLAGS_FORMAT]},
            }));
        }
        let refs = request.refs().expect("non-describe has refs");
        if op == Op::Busy {
            check_ref_kinds(op, refs)?;
            return Ok(
                json!({"refs":refs.as_slice().iter().map(|_| json!({"state":"idle"})).collect::<Vec<_>>()}),
            );
        }
        let id = request.cut_id().expect("cut operation").as_str();
        // The door stream for an agent's flags is named after the cut that
        // wrote it. A restore reads the restored cut under its own cutId, but
        // finds the flags under the stream the archived cut wrote, which
        // sourceCutId names. Nothing else here uses sourceCutId.
        let stream_cut = match &request {
            Request::Import(r) | Request::Activate(r) | Request::Abort(r) => {
                r.source_cut_id.as_ref().map_or(id, |c| c.as_str())
            }
            _ => id,
        };
        let current = document.cuts.get(id);
        if op == Op::Status {
            check_ref_kinds(op, refs)?;
            return Ok(json!({"step":current.map_or(Step::None, |c| c.step)}));
        }
        // Streams named by exact name instead of by this cut (contract
        // §7.11). They replace the cut read on diverged and import; activate
        // only checks that they are the ones import read.
        let carried = carried::of(&request);
        if op == Op::Diverged {
            check_ref_kinds(op, refs)?;
            if let Some(carried) = carried {
                carried::check_shape(refs, carried)?;
            }
            // A ref answers from this computer's own copy where it can: the
            // contract's `at_cut` for a row store means its rows still match
            // the last cut it exported or imported. Flags recorded at that cut
            // (a version 2 checkpoint) settle it without reading the incoming
            // cut. Without a record, compare with the incoming cut's item.
            let mut answers = Vec::new();
            for r in refs.as_slice() {
                let local = marks.export_agent(&r.r#ref);
                let at_cut = if local.is_empty() {
                    true
                } else if let Some(last) = document.last.get(&r.r#ref) {
                    local.is_subset(last)
                } else if let Some(carried) = carried {
                    let (_, incoming) = self.read_carried(&r.r#ref, carried).await?;
                    local.is_subset(&incoming.sources)
                } else {
                    let (_, incoming) = self.download(op, &r.r#ref, id, id).await?;
                    local.is_subset(&incoming.sources)
                };
                answers.push(json!({"state":if at_cut {"at_cut"} else {"advanced"}}));
            }
            return Ok(json!({"refs":answers}));
        }
        // Compare every decoded parameter, including the optional holderBox on release.
        let canonical = request.with_sorted_refs().params();
        let saved = current.and_then(|c| c.replies.get(op.method()));
        if let Some(saved) = saved.filter(|saved| saved.request == canonical) {
            return Ok(saved.reply.clone());
        }
        // Activate must name exactly the carried streams its import read,
        // or none if import read the cut. The saved import request holds
        // them, so this holds across restarts.
        if op == Op::Activate {
            if let Some(import) = current.and_then(|c| c.replies.get(Op::Import.method())) {
                if import.request.get("carried") != canonical.get("carried") {
                    return Err(error(
                        RefusalCode::CarriedChanged,
                        "activate names other carried streams than import",
                    ));
                }
            }
        }
        if saved.is_some() {
            return Err(error(
                RefusalCode::IdReused,
                "cut operation request changed",
            ));
        }
        // A decoded change to a saved request is a replay error, even if its
        // ref kind or carried streams could not start a new operation.
        check_ref_kinds(op, refs)?;
        if let Some(carried) = carried {
            carried::check_shape(refs, carried)?;
        }
        let step = current.map_or(Step::None, |c| c.step);
        let next = step::advance(op, step).map_err(|e| match e {
            step::StepRefusal::CutUnknown => {
                error(RefusalCode::CutUnknown, "cut has no earlier step")
            }
            step::StepRefusal::InvalidState { step } => detailed(
                RefusalCode::InvalidState,
                "operation out of order",
                json!({"step":step}),
            ),
        })?;
        step::check_ref_set(op, step, current.and_then(|c| c.refs.as_ref()), refs).map_err(
            |d| {
                detailed(
                    RefusalCode::InvalidState,
                    "cut ref set changed",
                    serde_json::to_value(d).unwrap(),
                )
            },
        )?;
        // This build reads version 3 but never writes it: writing it back as
        // version 2 would drop its activated labels and staged imports, and
        // only a newer build can stage or activate. So every operation that
        // got past the checks above, which a saved record answers alone, is
        // refused before it waits, reads a stream or changes anything.
        if document.is_version_3() {
            return Err(unavailable(
                "checkpoint version 3 is not written by this build",
            ));
        }
        // Checked before any snapshot, stream read or change here.
        match (op, carried) {
            (Op::Prepare | Op::Export, _) => self.refuse_waiting_source(refs).await?,
            (Op::Import | Op::Activate, Some(carried)) => {
                self.require_late_cut(carried, id).await?
            }
            _ => {}
        }
        let mut cut = current.cloned().unwrap_or_default();
        let reply = match op {
            Op::Prepare => {
                // Persist the snapshot before uploading it to the backup module's session
                // stream. A failed upload must retry the same bytes even if more
                // marks arrive meanwhile.
                if cut.payloads.is_empty() {
                    cut.refs = Some(refs.clone());
                    for r in refs.as_slice() {
                        cut.payloads.insert(
                            r.r#ref.clone(),
                            Payload {
                                v: 1,
                                agent_id: r.r#ref.clone(),
                                sources: marks.export_agent(&r.r#ref),
                            },
                        );
                    }
                    document.cuts.insert(id.to_owned(), cut.clone());
                    (memory, document) = self.save(document, memory).await?;
                } else if cut.refs.as_ref().is_some_and(|saved| !saved.same_set(refs)) {
                    return Err(detailed(
                        RefusalCode::InvalidState,
                        "prepared snapshot ref set changed",
                        json!({"step":step,"refs":cut.refs}),
                    ));
                }
                // An agent with no marks gets no item: an empty cut entry
                // lets the driver skip a receiver that runs no cerebellum,
                // while any marked agent still needs a participant there.
                let mut items = Vec::new();
                for r in refs.as_slice() {
                    let payload = cut.payloads.get(&r.r#ref).expect("snapshot for ref");
                    if payload.sources.is_empty() {
                        continue;
                    }
                    let item = self.upload(payload, id, step).await?;
                    let mut value = serde_json::to_value(item).unwrap();
                    let fields = value.as_object_mut().unwrap();
                    fields.insert("ref_kind".into(), json!("agent"));
                    fields.insert("ref".into(), json!(r.r#ref));
                    fields.insert("format".into(), json!(FORMAT));
                    fields.insert("frozen".into(), json!(false));
                    items.push(value);
                }
                json!({"items":items,"external":[]})
            }
            Op::Export => {
                let mut items = Vec::new();
                for payload in cut.payloads.values().filter(|p| !p.sources.is_empty()) {
                    let item = self.upload(payload, id, step).await?;
                    items.push(json!({"sessionRef":item.session_ref,"endOffset":item.end_offset}));
                }
                // Record the flags this cut carries away, the snapshot taken
                // at prepare: diverged on a later move back or restore
                // compares this computer's flags with them.
                for r in refs.as_slice() {
                    let payload = cut.payloads.get(&r.r#ref).expect("snapshot for ref");
                    document
                        .last
                        .insert(r.r#ref.clone(), payload.sources.clone());
                }
                json!({"items":items})
            }
            Op::Import => {
                let mut items = Vec::new();
                let mut payloads = BTreeMap::new();
                for r in refs.as_slice() {
                    let (item, payload) = match carried {
                        Some(carried) => self.read_carried(&r.r#ref, carried).await?,
                        None => self.download(op, &r.r#ref, id, stream_cut).await?,
                    };
                    payloads.insert(r.r#ref.clone(), payload);
                    if let Some(item) = item {
                        items.push(json!({"sessionRef":item.session_ref,"endOffset":item.end_offset,"digest":item.digest}));
                    }
                }
                // No replacement or staging: importing applies the union of
                // the incoming flags here and now, on a move and on a restore
                // alike, so activate and abort are bookkeeping. A union only
                // adds marks, so it cannot discard anything recorded here,
                // even reads made after this computer answered the driver's
                // divergence check.
                for payload in payloads.values().filter(|p| !p.sources.is_empty()) {
                    if !marks
                        .import_agent(&payload.agent_id, &payload.sources)
                        .await
                    {
                        return Err(unavailable("private-content marks did not persist"));
                    }
                }
                cut.refs = Some(refs.clone());
                cut.payloads = payloads;
                // Record the flags held here once the union is in: these,
                // not the incoming set, are the copy a later diverged
                // compares with.
                for r in refs.as_slice() {
                    document
                        .last
                        .insert(r.r#ref.clone(), marks.export_agent(&r.r#ref));
                }
                json!({"items":items})
            }
            Op::Activate | Op::Abort => json!({}),
            // Both release targets, another computer or an archive file, are
            // recorded the same way: the saved request names the target, and
            // the local flags stay.
            Op::Release => json!({"enforced":false}),
            _ => unreachable!("reads returned above"),
        };
        cut.step = next;
        // No op after a finished step reads the snapshot or the ref set: the
        // saved replies below answer every repeat. Dropping them keeps a
        // finished cut small; see the checkpoint module for retiring it.
        if matches!(next, Step::Activated | Step::Released | Step::Aborted) {
            cut.payloads.clear();
            cut.refs = None;
        }
        cut.replies.insert(
            op.method().into(),
            checkpoint::Reply {
                request: canonical,
                reply: reply.clone(),
            },
        );
        document.cuts.insert(id.to_owned(), cut);
        self.save(document, memory).await?;
        Ok(reply)
    }
}

pub(crate) async fn handle(
    frame: &Frame,
    writer: &tokio::sync::mpsc::Sender<Frame>,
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
                    planes
                        .agent_data
                        .execute(&planes.private_content, request)
                        .await
                        .map_err(|e| {
                            if cortexkit_role_agent_data::errors::allowed_refusals(op)
                                .contains(&e.code)
                            {
                                e
                            } else {
                                unavailable(e)
                            }
                        })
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

#[cfg(test)]
pub(crate) mod tests;
