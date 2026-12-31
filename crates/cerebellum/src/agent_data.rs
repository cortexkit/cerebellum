//! The move driver's private-content participant. Import parks labels in a
//! checkpoint; activation makes them permanent without removing local labels.
//! Abort discards only the staged import, and release keeps the source's labels
//! but leaves a tombstone that refuses the agent's later tool calls here.
//! Archive restores follow the same steps as moves between computers.

mod carried;
mod checkpoint;
pub(crate) mod door;
pub(crate) mod released;
mod staging;
mod transfer;
pub(crate) mod waiting;
mod write_context;

use crate::{
    private_content::{PrivateContent, Source},
    AcceptedBindFacts, Frame, ModuleError, Planes,
};
use cerebellum_core::format_floor::DurableFormat;
use cortexkit_role_agent_data::{
    errors::{ErrorBody, RefusalCode},
    refs::Refs,
    release::ReleaseTarget,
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
use write_context::{Failure, Outcome, WriteContext};

/// The newest checkpoint version this build reads, as staging's floor check
/// sees it. Version 3 adds activated labels and staged imports.
pub const CHECKPOINT_READ_FORMAT: DurableFormat = DurableFormat::new("agent-data-cuts", 3);
/// The legacy checkpoint version used until an import parks new data or an
/// activation makes a legacy stage effective in the checkpoint.
const CHECKPOINT_WRITE_FORMAT: DurableFormat = DurableFormat::new("agent-data-cuts", 2);
const STORE: &str = "cerebellum-marks/v1";
/// The format of an agent's labels. `describe` names it, so that entorhinal can check
/// whether a receiving computer reads what this one writes, and every prepared item
/// has to name it, too: entorhinal refuses to archive an item in another format.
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
    state: Arc<tokio::sync::Mutex<checkpoint::State>>,
    destructive_checkpoint_io: tokio::sync::watch::Sender<bool>,
    data_home: Option<PathBuf>,
    path: Option<PathBuf>,
    requires_persistence: bool,
    door: Mutex<Option<Arc<dyn door::Door>>>,
    waiting: Mutex<waiting::Source>,
    /// Whether this process has established the durability of any checkpoint
    /// left at startup. Until then no request trusts the surviving entry.
    directory_synced: Arc<std::sync::atomic::AtomicBool>,
    view_retry: Mutex<checkpoint::ViewRetry>,
    image_imports: Arc<checkpoint::ImageImports>,
    /// Agents released from this computer, whose tool calls are refused.
    released: Arc<released::Released>,
    #[cfg(test)]
    before_retry_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    after_retry_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    after_checkpoint_read: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    #[cfg(test)]
    before_checkpoint_read_publication: Mutex<Option<Box<dyn FnOnce() + Send>>>,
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

fn ref_ids(refs: &Refs) -> Vec<String> {
    refs.as_slice().iter().map(|r| r.r#ref.clone()).collect()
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
            state: Arc::new(tokio::sync::Mutex::new(checkpoint::State::default())),
            destructive_checkpoint_io: tokio::sync::watch::Sender::new(false),
            data_home: None,
            path: None,
            requires_persistence: false,
            door: Mutex::new(None),
            waiting: Mutex::new(waiting::Source::Isolated),
            directory_synced: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            view_retry: Mutex::default(),
            image_imports: Arc::new(checkpoint::ImageImports::readable_empty()),
            released: Arc::default(),
            #[cfg(test)]
            before_retry_read: Mutex::new(None),
            #[cfg(test)]
            after_retry_read: Mutex::new(None),
            #[cfg(test)]
            after_checkpoint_read: Mutex::new(None),
            #[cfg(test)]
            before_checkpoint_read_publication: Mutex::new(None),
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
                let _ = cerebellum_core::private_fs::create_dir_all_durable(&directory);
            }
            directory.join("cuts.json")
        });
        let participant = Self {
            path,
            data_home: home.map(Path::to_owned),
            requires_persistence: true,
            image_imports: Arc::default(),
            // Startup sets the route; until then, queries answer private.
            waiting: Mutex::new(waiting::Source::Unwired),
            ..Self::in_memory()
        };
        // A failed sync is not reported here: agent-data requests retry it
        // first and answer `unavailable` while it keeps failing.
        if let Some(path) = &participant.path {
            let _ = checkpoint::sync_at_start(path, &participant.directory_synced);
        }
        // Read before the first tool call, so admission never touches the disk.
        participant
            .released
            .read_at_start(participant.released_path().as_deref());
        participant
    }

    fn released_path(&self) -> Option<PathBuf> {
        self.path.as_deref().map(released::path_beside)
    }

    pub(crate) fn released_health_message(&self) -> Option<&'static str> {
        self.released.health_message()
    }

    /// Admit a tool call on a route, or refuse it because its agent was
    /// released from this computer. Keep the returned hold until the call
    /// has delivered its reply and written its private-content flags.
    pub(crate) fn admit_call(
        &self,
        facts: &AcceptedBindFacts,
    ) -> Result<released::Hold, released::Refusal> {
        self.released.admit(
            self.released_path().as_deref(),
            released::call_agents(facts),
        )
    }

    /// [`Self::admit_call`] for an answer that is applied without a call. A Fonso
    /// that moved away gets no permission here any more.
    pub(crate) fn admit_agent(&self, agent: &str) -> Result<released::Hold, released::Refusal> {
        self.released
            .admit(self.released_path().as_deref(), vec![agent.to_owned()])
    }

    /// Keep counting an admitted call whose native work can outlive its reply.
    /// Take this while the call still has its own hold: it isn't checked
    /// against the released agents again.
    #[cfg(any(mail_command_worker, test, organizer_changes_reviewed))]
    pub(crate) fn extend_call(&self, facts: &AcceptedBindFacts) -> released::Hold {
        self.released.extend(released::call_agents(facts))
    }

    /// A participant that keeps its files under `home`.
    #[cfg(test)]
    pub(crate) fn at(home: &Path) -> Self {
        Self::with_data_home(Some(home))
    }

    /// Resolves when a release of `agent` would stop waiting for its calls.
    #[cfg(all(test, app_commands_reviewed))]
    pub(crate) async fn calls_ended_for_test(&self, agent: &str) {
        self.released.drained(&[agent.to_owned()]).await;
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

    async fn execute(&self, marks: &Arc<PrivateContent>, request: Request) -> Outcome<Value> {
        let writes = WriteContext::capture();
        let op = request.op();
        let (mut guard, mut document, protected_replay) = writes
            .until_stopped(self.load(marks, &writes, &request))
            .await?;
        if op == Op::Describe {
            // Listing carried_import authorizes the driver to start transfers.
            // Every running driver understands its refusal codes (Agents and
            // Projects 0.1.161 or later).
            return Ok(json!({
                "ref_kinds":["agent"],
                "stores":[{"name":STORE,"sync_class":"shared_merged"}],
                "external":false,
                "archive":true,
                "formats":{"writes":{"agent":FLAGS_FORMAT},"reads":[FLAGS_FORMAT]},
                "features":[cortexkit_role_agent_data::describe::CARRIED_IMPORT],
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
        // finds the flags under the stream named by sourceCutId.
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
        // §7.11). Import reads them and activate checks that they match.
        let carried = carried::of(&request);
        if op == Op::Diverged {
            check_ref_kinds(op, refs)?;
            if let Some(carried) = carried {
                carried::check_shape(refs, carried)?;
            }
            // The merged store keeps additional local labels. Only a failed
            // load of the permanent set prevents us from confirming the merge.
            let state = if marks.agent_labels_readable() {
                "at_cut"
            } else {
                "unknown"
            };
            let answers = vec![json!({"state":state}); refs.as_slice().len()];
            return Ok(json!({"refs":answers}));
        }
        // Compare every decoded parameter, including the optional holderBox on release.
        let canonical = request.with_sorted_refs().params();
        let saved = current.and_then(|c| c.replies.get(op.method()));
        if let Some(saved) = saved.filter(|saved| saved.request == canonical) {
            if matches!(op, Op::Activate | Op::Abort) {
                self.compact_released(guard, &writes, protected_replay)
                    .await?;
            }
            return Ok(saved.reply.clone());
        }
        checkpoint::require_no_confirmation(&guard)?;
        // Activate must name exactly the carried streams its import read,
        // or none if import read the cut. The saved import request holds
        // them, so this holds across restarts.
        if op == Op::Activate {
            if let Some(import) = current.and_then(|c| c.replies.get(Op::Import.method())) {
                if import.request.get("carried") != canonical.get("carried") {
                    return Err(error(
                        RefusalCode::CarriedChanged,
                        "activate names other carried streams than import",
                    )
                    .into());
                }
            }
        }
        if saved.is_some() {
            return Err(error(RefusalCode::IdReused, "cut operation request changed").into());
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
        let mut cut = current.cloned().unwrap_or_default();
        if op == Op::Activate && step == Step::Imported {
            cut.check_source_cut(&canonical)?;
        }
        // Checked before any snapshot, stream read or change here.
        match (op, carried) {
            (Op::Prepare | Op::Export, _) => self.refuse_waiting_source(refs).await?,
            (Op::Import | Op::Activate, Some(carried)) => {
                self.require_late_cut(carried, id).await?
            }
            _ => {}
        }
        let mut previous_view = None;
        let reply = match op {
            Op::Prepare => {
                let snapshot_unknown = cut.payloads.is_empty();
                if snapshot_unknown {
                    cut.refs = Some(refs.clone());
                    cut.payloads.extend(
                        refs.as_slice()
                            .iter()
                            .map(|r| (r.r#ref.clone(), transfer::empty_payload(&r.r#ref))),
                    );
                } else if cut.refs.as_ref().is_some_and(|saved| !saved.same_set(refs)) {
                    return Err(detailed(
                        RefusalCode::InvalidState,
                        "prepared snapshot ref set changed",
                        json!({"step":step,"refs":cut.refs}),
                    )
                    .into());
                }
                let growth = checkpoint::admission::prepare_growth(&cut, snapshot_unknown)?;
                document = checkpoint::admit_source(
                    document,
                    id,
                    cut.finished(next, op, &canonical, json!({"items":[],"external":[]})),
                    growth,
                )
                .await?;
                // Persist the snapshot before uploading it to the backup module's session
                // stream. A failed upload must retry the same bytes even if more
                // marks arrive meanwhile.
                if snapshot_unknown {
                    for payload in cut.payloads.values_mut() {
                        payload.sources = marks.export_agent(&payload.agent_id);
                    }
                    document.cuts.insert(id.to_owned(), cut.clone());
                    (guard, document) = self
                        .save(
                            document,
                            guard,
                            marks,
                            &writes,
                            checkpoint::Save::PrepareSnapshot,
                        )
                        .await?;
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
                    let item = self.upload(payload, id, step, &writes).await?;
                    let mut value = serde_json::to_value(item).unwrap();
                    let fields = value.as_object_mut().unwrap();
                    fields.insert("ref_kind".into(), json!("agent"));
                    fields.insert("ref".into(), json!(r.r#ref));
                    fields.insert("format".into(), json!(FLAGS_FORMAT));
                    fields.insert("frozen".into(), json!(false));
                    items.push(value);
                }
                json!({"items":items,"external":[]})
            }
            Op::Export => {
                // The baseline comes from the prepared snapshot, not from
                // labels arriving after that cut or from the upload response.
                for (owner, payload) in &cut.payloads {
                    document.last.insert(owner.clone(), payload.sources.clone());
                }
                let growth = checkpoint::admission::export_growth(&cut)?;
                document = checkpoint::admit_source(
                    document,
                    id,
                    cut.finished(next, op, &canonical, json!({"items":[]})),
                    growth,
                )
                .await?;
                let mut items = Vec::new();
                for payload in cut.payloads.values().filter(|p| !p.sources.is_empty()) {
                    let item = self.upload(payload, id, step, &writes).await?;
                    items.push(json!({"sessionRef":item.session_ref,"endOffset":item.end_offset}));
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
                document.upgrade_to_v3();
                cut.stage = Some(checkpoint::Stage::Proof(checkpoint::schema::stage_proof(
                    id, &request, &payloads,
                )));
                cut.refs = Some(refs.clone());
                cut.payloads = payloads;
                guard = self.arm_import(guard, &writes, &ref_ids(refs), id).await?;
                json!({"items":items})
            }
            Op::Activate => {
                self.require_return_binding(&ref_ids(refs), id, &cut, &document)
                    .await?;
                previous_view = staging::activate(&mut document, &cut, id, marks)?;
                json!({})
            }
            Op::Abort => {
                if step == Step::Imported {
                    cut.check_integrity(id, None)?;
                }
                json!({})
            }
            // Both release targets, another computer or an archive file, are
            // recorded the same way: the saved request names the target, and
            // the local flags stay. The agents' tool calls are refused from
            // here on (see `released`). The block is durable before draining
            // earlier calls; only the checkpoint saved after drain is a receipt.
            Op::Release => {
                let Request::Release(release) = &request else {
                    unreachable!("op is release");
                };
                let to = match &release.target {
                    ReleaseTarget::Archive { .. } => released::Destination::Archive,
                    _ => released::Destination::Computer,
                };
                let agents = ref_ids(refs);
                guard = self
                    .persist_release(guard, &writes, &agents, id, to)
                    .await?;
                // A call admitted before the tombstone may still be writing
                // flags. Answer only once it has finished.
                let drained = self.released.drained(&agents);
                writes
                    .until_stopped(async {
                        match writes.deadline() {
                            Some(deadline) => tokio::time::timeout_at(deadline, drained)
                                .await
                                .map_err(|_| {
                                    unavailable("a tool call for a released agent is still running")
                                        .into()
                                }),
                            None => {
                                drained.await;
                                Ok(())
                            }
                        }
                    })
                    .await?;
                json!({"enforced":true})
            }
            _ => unreachable!("reads returned above"),
        };
        document.cuts.insert(
            id.to_owned(),
            cut.finish(next, op, &canonical, reply.clone()),
        );
        let save = checkpoint::Save::Final {
            key: checkpoint::WriteKey { op, canonical },
            previous_view,
        };
        let (guard, _) = self.save(document, guard, marks, &writes, save).await?;
        if matches!(op, Op::Activate | Op::Abort) {
            self.compact_released(guard, &writes, true).await?;
        }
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
                    match planes
                        .agent_data
                        .execute(&planes.private_content, request)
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

#[cfg(any(test, module_fixtures))]
pub(crate) mod test_fixture;
#[cfg(test)]
pub(crate) mod tests;
