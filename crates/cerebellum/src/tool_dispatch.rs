use super::*;
use crate::browser_choice::launch::{browser_launch_prerequisite, no_launch_service_refusal};

#[cfg(test)]
mod browser_lifecycle_tests;

/// Wait for consent and window handover, not the person's sign-in. The durable
/// obligation is saved before replying so a restart can settle it, and only
/// closed outcome codes, never the captured header, enter the late entry.
pub(super) async fn capture_browser_login(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    address: (u16, u32, u64),
    request: &login_capture::CaptureRequest,
    call_key: &str,
) -> Value {
    browser::activity::record(
        &planes.activity,
        &facts.identity,
        facts.flow_id.as_deref(),
        "browser.capture_login",
        None,
        async {
            capture_browser_login_inner(planes, facts, writer, address, request, call_key).await
        },
    )
    .await
}

async fn capture_browser_login_inner(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    writer: &mpsc::Sender<Frame>,
    address: (u16, u32, u64),
    request: &login_capture::CaptureRequest,
    call_key: &str,
) -> Value {
    let (channel, epoch, corr) = address;
    if !computer_grants::admits_consent(facts) {
        let why = if facts.flow_id.is_some() {
            return flow_consent_refusal("unattended_flow");
        } else {
            cingulate_client::desk::NoCard::NoAgentSession
        };
        return json!({"outcome":"consent_unavailable","detail":{"reason":why.reason(),"remedy":why.remedy()}});
    }
    // Before the sign-in window is handed to the person, cancellation of the
    // request also cancels consent. Once the caller has been told the window
    // was handed over, its result is owed to the caller as a late result, so
    // closing the request must not stop sign-in. Module shutdown still
    // interrupts the capture and disposes its throwaway profile.
    let cancel = planes.cancellations.get((channel, epoch, corr));
    let draining = Arc::clone(&planes.draining);
    let cancel_for_capture = cancel.clone();
    let cancel_for_handover = cancel.clone();
    let held_calls = Arc::clone(&planes.calls);
    let deleted_fonsos = Arc::clone(&planes.deleted_fonsos);
    let agent = facts.identity.agent_project_id.clone();
    let held_scope = facts
        .scope
        .as_ref()
        .map(journal::call_records::ScopeIdentity::from_stamp);
    let detached = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let detached_for_capture = Arc::clone(&detached);
    // The card is raised through the module's computer grants, which hold
    // the call for a bounded wait, leave the card open past it, and answer a
    // retry from a late approval; the capture reports to Cingulate what
    // became of an approval it used that way.
    let capture = Arc::clone(&planes.capture);
    let request = request.clone();
    let accepted = facts.clone();
    let grants = Arc::clone(planes.management.apps.computer_grants());
    let consent = login_consent_request(
        planes,
        facts,
        writer,
        (channel, epoch),
        computer_grants::LoginCapability::CaptureLogin,
        request.consent_parameters(),
        cancel,
    );
    let (ready, handed_over) = tokio::sync::oneshot::channel();
    let mut handed_over = handed_over;
    let deposit_calls = Arc::clone(&planes.calls);
    let deposit_principal = journal::call_records::principal_label(facts.principal.as_ref());
    let deposit_key = call_key.to_owned();
    let deposit_fonsos = Arc::clone(&planes.deleted_fonsos);
    let deposit_agent = agent.clone();
    let mut running = Box::pin(async move {
        capture
            .run_notifying(
                &request,
                login_capture::CaptureCall {
                    accepted: &accepted,
                    grants: &grants,
                    consent,
                    cancelled: move || {
                        (!detached_for_capture.load(std::sync::atomic::Ordering::Acquire)
                            && cancel_for_capture
                                .as_ref()
                                .is_some_and(CancelHandle::is_cancelled))
                            || draining.load(std::sync::atomic::Ordering::Acquire)
                            // No sign-in is saved for a Fonso that was deleted
                            // while the person signed in.
                            || deleted_fonsos.has_ended(&agent)
                            || held_scope
                                .as_ref()
                                .is_some_and(|scope| held_calls.held_scope_ended(scope))
                    },
                },
                Some(ready),
                Some(Box::new(move || {
                    // The browser took a while to close, and the Fonso can have
                    // been deleted meanwhile.
                    !deposit_fonsos.has_ended(&deposit_agent)
                        && deposit_calls.begin_capture_deposit(&deposit_principal, &deposit_key)
                })),
            )
            .await
    });
    let handoff = tokio::select! {
        biased;
        ready = &mut handed_over => ready.ok(),
        outcome = &mut running => {
            return outcome.reply;
        }
    };
    let Some(handoff) = handoff else {
        return running.await.reply;
    };
    // A Cancel that came in while the window was being shown is honoured
    // before any settlement obligation is saved.
    if cancel_for_handover
        .as_ref()
        .is_some_and(CancelHandle::is_cancelled)
    {
        let _ = handoff.proceed.send(false);
        return running.await.reply;
    }
    let principal = journal::call_records::principal_label(facts.principal.as_ref());
    let scope = facts
        .scope
        .as_ref()
        .map(journal::call_records::ScopeIdentity::from_stamp)
        .unwrap_or_else(|| journal::call_records::ScopeIdentity {
            owner: principal.clone(),
            reference: facts.identity.conversation_key.clone(),
            scope_epoch: 0,
        });
    let calls = Arc::clone(&planes.calls);
    let key = call_key.to_owned();
    let (save_principal, save_key, origin) =
        (principal.clone(), key.clone(), handoff.origin.clone());
    let saved = tokio::task::spawn_blocking(move || {
        calls.hold_capture(&save_principal, &save_key, scope, &origin, wall_clock_ms())
    })
    .await;
    if !matches!(saved, Ok(Ok(()))) {
        let _ = handoff.proceed.send(false);
        let _ = running.await;
        return json!({"outcome":"internal_failure","reason":"call_record_unavailable"});
    }
    // The capture is handed over only once `capture_pending` is this call's
    // reply. Until then a Cancel (or another stop) can still choose the
    // reply, and the capture must then end even though its hold is saved.
    let reply_chosen = capture_pending_chosen(TerminalArbiter::current(), cancel_for_handover);
    let activity = planes.activity.clone();
    let identity = facts.identity.clone();
    let flow = facts.flow_id.clone();
    let capture_origin = handoff.origin.clone();
    let calls = Arc::clone(&planes.calls);
    #[cfg(test)]
    let module = Arc::clone(&planes.capture);
    tokio::spawn(async move {
        let handed_over = reply_chosen.await;
        // Set before the capture may proceed, so a Cancel arriving after the
        // pending reply was chosen can no longer stop the sign-in.
        detached.store(handed_over, std::sync::atomic::Ordering::Release);
        let _ = handoff.proceed.send(handed_over);
        #[cfg(test)]
        if handed_over {
            module.note_detached();
        }
        // A capture stopped here ends as cancelled, which settles the saved
        // hold as interrupted. The call's own record ended with the handover, so
        // the capture's end gets one, too.
        let outcome = browser::activity::record(
            &activity,
            &identity,
            flow.as_deref(),
            "browser.capture_login",
            None,
            async {
                browser::activity::at(&capture_origin);
                running.await
            },
        )
        .await;
        let ending = if outcome.deposit_unknown {
            journal::call_records::HandoffEnding::Unknown
        } else {
            capture_ending(&outcome.reply)
        };
        let _ = tokio::task::spawn_blocking(move || {
            calls.finish_handoff(&principal, &key, ending, wall_clock_ms())
        })
        .await;
        #[cfg(test)]
        module.note_detached_settlement();
    });
    let mut reply = json!({
        "outcome":"capture_pending", "origin":handoff.origin,
        "expires_in_ms":handoff.expires_in_ms,
        "message":"The capture result will arrive later as a notice; do not poll for it."
    });
    // The text an agent reads shows a reply's `remedy`, but not its `message`.
    if handoff.window == login_capture::SignInWindow::BehindOtherWindows {
        reply["remedy"] = json!(login_capture::WINDOW_BEHIND_NOTICE);
    }
    reply
}

/// Resolves to whether this call's reply is the `capture_pending` the caller
/// is about to send, rather than a reply a stop chose first.
///
/// Watched before that reply is sent: the call's terminal arbiter decides
/// under its lock which reply wins, so a Cancel is ordered either before the
/// handover (and stops the capture) or after it (and is ignored). Without an
/// arbiter only the cancel flag can say.
fn capture_pending_chosen(
    terminal: Option<Arc<TerminalArbiter>>,
    cancel: Option<CancelHandle>,
) -> impl std::future::Future<Output = bool> + Send + 'static {
    let watched = terminal.map(|terminal| terminal.watch_reply());
    async move {
        match watched {
            // A call that ends with no reply chosen never handed it over.
            Some(watched) => watched.await == Ok(false),
            None => !cancel.as_ref().is_some_and(CancelHandle::is_cancelled),
        }
    }
}

fn capture_ending(reply: &Value) -> journal::call_records::HandoffEnding {
    use journal::call_records::HandoffEnding;
    match reply["outcome"].as_str() {
        Some("captured") => HandoffEnding::Captured,
        Some("expired") if reply["reason"] != login_capture::LOGIN_NOT_VERIFIED => {
            HandoffEnding::Expired
        }
        Some(
            "expired"
            | "no_login_observed"
            | "capture_no_cookies_for_url"
            | "capture_header_unusable",
        ) => HandoffEnding::SessionInvalid,
        _ => HandoffEnding::HandoffInterrupted,
    }
}

/// Direct callers skip processing approval answers and resuming waiting calls.
/// They still need to keep a move from releasing this Fonso during dispatch.
pub(super) async fn handle_keyed_tool_request(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    let bind = planes.routes.get(frame.header.channel, frame.header.epoch);
    let _released_hold = match bind
        .as_ref()
        .map(|facts| planes.agent_data.admit_call(facts))
    {
        Some(Err(refusal)) => return send_release_refusal(&frame, writer, refusal).await,
        Some(Ok(hold)) => Some(hold),
        None => None,
    };
    Box::pin(handle_admitted_keyed_tool_request(frame, writer, planes)).await
}

pub(super) async fn send_release_refusal(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    refusal: agent_data::released::Refusal,
) -> Result<(), ModuleError> {
    send_route_error(
        writer,
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
        refusal.code(),
        refusal.message(),
    )
    .await
}

/// Handle the optional key of a tool call after release admission.
///
/// A call carrying a key is recorded under `(route principal, call_key)` before
/// it can do anything. Only the original caller and tool may replay its reply,
/// and only if the route still admits the call. `tool.withdraw` is a provider
/// operation on the same route and takes a tool envelope, not a management one.
pub(super) async fn handle_admitted_keyed_tool_request(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    let original = match original_ability_body(&frame) {
        Ok(body) => body,
        Err(()) => return refuse_ability_envelope(&frame, writer).await,
    };
    let object = serde_json::from_slice::<Value>(&frame.body).ok();
    let name = object.as_ref().and_then(|value| value["name"].as_str());
    let bind = planes.routes.get(frame.header.channel, frame.header.epoch);
    if let (Some(name), Some(facts)) = (name, bind.as_ref()) {
        if let Err(error) = tool_provider::check_call_mode(name, &facts.call_mode, planes) {
            return tool_provider::send_error(
                error,
                (
                    frame.header.ver,
                    frame.header.channel,
                    frame.header.epoch,
                    frame.header.corr,
                ),
                writer,
            )
            .await;
        }
    }
    // Result-reader support is a route declaration, never a call argument.
    // Older cores retain their exact legacy body until they declare the reader.
    let result_bind = name.zip(bind).map(|(name, bind)| (name.to_owned(), bind));
    use crate::agent_grants::app_use_approval::operator_confirm;
    let operator_call = operator_confirm::Call::new(
        Arc::clone(&planes.operator_confirm),
        writer.clone(),
        (frame.header.channel, frame.header.epoch),
    );
    let request = cerebellum_core::reply_notes::INPUT_POSTED.scope(
        cerebellum_core::reply_notes::InputPosted::default(),
        cingulate_client::desk::program::PERSON_STOP.scope(
            cingulate_client::desk::program::PERSON_STOP
                .try_with(Arc::clone)
                .unwrap_or_default(),
            Box::pin(dispatch_keyed_tool_request(
                frame,
                writer,
                planes,
                original.as_deref(),
            )),
        ),
    );
    // Keep the keyed handler out of the picture scope's stack frame. Otherwise
    // the wrapper holds both the captured handler and its active await state.
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    let request = Box::pin(request);
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    let request = async {
        // A read fixture may scope its own slot to inspect the receipt from
        // the actual dispatch. Other requests always get a fresh slot.
        #[cfg(test)]
        let fixture_receipt = crate::computer_capability::picture_slot::PICTURE_TEXT_TEST
            .try_with(|_| ())
            .ok()
            .and_then(|_| {
                crate::computer_capability::picture_slot::PICTURE_TEXT
                    .try_with(|slot| Arc::clone(&slot.receipt))
                    .ok()
            });
        #[cfg(not(test))]
        let fixture_receipt: Option<
            crate::computer_capability::picture_slot::PictureTextReceiptCell,
        > = None;
        let slot = fixture_receipt
            .is_none()
            .then(crate::computer_capability::picture_slot::PictureTextSlot::default);
        if let Some(terminal) = TerminalArbiter::current() {
            let mut state = terminal.state.lock().unwrap();
            if state.chosen.is_none() {
                state.picture_text_receipt =
                    fixture_receipt.or_else(|| slot.as_ref().map(|slot| Arc::clone(&slot.receipt)));
            }
        }
        match slot {
            Some(slot) => {
                crate::computer_capability::picture_slot::PICTURE_TEXT
                    .scope(slot, request)
                    .await
            }
            None => request.await,
        }
    };
    cerebellum_core::reply_notes::RESULT_BIND
        .scope(
            result_bind,
            tool_result::SETTLEMENT_NOTE_OMITTED.scope(
                std::cell::Cell::new(false),
                tool_result::IMAGE_HANDLE_NOTE.scope(
                    std::cell::RefCell::new(None),
                    crate::computer_capability::picture_slot::APP_USE_NOTE.scope(
                        std::cell::RefCell::new(None),
                        codemode::with_card_records(
                            Arc::clone(&planes.calls),
                            operator_confirm::scope(operator_call, request),
                        ),
                    ),
                ),
            ),
        )
        .await
}

pub(super) async fn handle_keyed_tool_request_inner(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    let original = match original_ability_body(&frame) {
        Ok(body) => body,
        Err(()) => return refuse_ability_envelope(&frame, writer).await,
    };
    cingulate_client::desk::program::PERSON_STOP
        .scope(
            Arc::default(),
            Box::pin(dispatch_keyed_tool_request(
                frame,
                writer,
                planes,
                original.as_deref(),
            )),
        )
        .await
}

fn original_ability_body(frame: &Frame) -> Result<Option<Vec<u8>>, ()> {
    use cerebellum_ability::app_command::raw;

    let original = frame.body.clone();
    // The parsed selector sees only the last name. Check all names before the
    // dispatcher starts a new call record or replays an existing one.
    if !raw::top_level_names(&original)
        .is_ok_and(|names| names.iter().any(|name| name == flat_tools::ABILITY_USE))
    {
        return Ok(None);
    }
    raw::unique_top_level(&original).map_err(|_| ())?;
    Ok(Some(original))
}

async fn refuse_ability_envelope(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
) -> Result<(), ModuleError> {
    let h = &frame.header;
    tool_provider::send_error(
        cortexkit_role_tool_provider::errors::invalid_request(
            "request",
            "tool request must have unique top-level members",
        )
        .with_detail(json!({"field": "request"})),
        (h.ver, h.channel, h.epoch, h.corr),
        writer,
    )
    .await
}

async fn dispatch_keyed_tool_request(
    mut frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    original: Option<&[u8]>,
) -> Result<(), ModuleError> {
    use journal::call_records::{self, Begin};

    let ingress = crate::ability_use::Ingress::from_original(original);
    let (ver, channel, epoch, corr) = (
        frame.header.ver,
        frame.header.channel,
        frame.header.epoch,
        frame.header.corr,
    );
    // A body that does not decode, or is not an object, is left to the call's
    // own envelope check, which already refuses it by name.
    let Ok(Value::Object(mut object)) = serde_json::from_slice::<Value>(&frame.body) else {
        return Box::pin(handle_tool_request(
            frame,
            writer,
            planes,
            &CallObservation::new(),
            ingress,
        ))
        .await;
    };
    if let Some(facts) = planes.routes.get(channel, epoch) {
        let name = object.get("name").and_then(Value::as_str);
        if let Some(refusal) = mail_address::tool::route_refusal(name, &facts, planes) {
            return send_tool_response(writer, ver, channel, epoch, corr, refusal).await;
        }
    }
    if object.contains_key("schema_pin") {
        if let Err(error) = tool_provider::check_tool_call(&object, planes) {
            return tool_provider::send_error(error, (ver, channel, epoch, corr), writer).await;
        }
    }
    let call_key = match object.remove("call_key") {
        None => None,
        Some(Value::String(key)) if call_records::valid_call_key(&key) => Some(key),
        Some(_) => {
            return tool_provider::send_error(
                cortexkit_role_tool_provider::errors::invalid_request(
                    "call_key",
                    "expected 1..256 printable non-space ASCII bytes",
                ),
                (ver, channel, epoch, corr),
                writer,
            )
            .await
        }
    };
    if tool_provider::is_operation(object.get("name").and_then(Value::as_str).unwrap_or("")) {
        if call_key.is_some() {
            return tool_provider::send_error(
                cortexkit_role_tool_provider::errors::invalid_request(
                    "call_key",
                    "provider operations take no envelope call key",
                ),
                (ver, channel, epoch, corr),
                writer,
            )
            .await;
        }
        return tool_provider::serve(&object, (ver, channel, epoch, corr), writer, planes).await;
    }
    if object.get("name").and_then(Value::as_str) == Some(call_records::WITHDRAW_OPERATION) {
        // The key a withdrawal names is `arguments.call_key`. A second key on
        // the envelope would leave it unclear which call is meant.
        if call_key.is_some() {
            return tool_provider::send_error(
                cortexkit_role_tool_provider::errors::invalid_request(
                    "call_key",
                    "withdrawal names arguments.call_key only",
                ),
                (ver, channel, epoch, corr),
                writer,
            )
            .await;
        }
        return handle_tool_withdraw(&object, (ver, channel, epoch, corr), writer, planes).await;
    }
    // We don't use model step ordering. Drop the optional hint before the
    // call body can reach dispatch or persistence, regardless of its shape.
    // The keyed path already rebuilds the body from this object.
    if object.remove("step").is_some() && call_key.is_none() {
        frame.body = serde_json::to_vec(&object).map_err(ModuleError::Json)?;
    }
    // Read once, here, so the call record and every audit row the call writes
    // carry the same value. An origin that fails validation never refuses the
    // call: it says who a relaying module claims to be acting for, which is
    // attribution, not authorization. It is recorded as absent with a marker
    // instead, and nothing below this point decides anything by it.
    let origin =
        cerebellum_core::journal::CallOriginRecord::from_request_member(object.get("origin"));
    let Some(call_key) = call_key else {
        let _resumed_run = browser_held::resuming()
            .then(|| {
                let facts = planes.routes.get(channel, epoch)?;
                let key = call_context::current_call_key()?;
                planes.run_calls.register(
                    &facts,
                    &key,
                    planes.cancellations.get_call((channel, epoch, corr)),
                )
            })
            .flatten();
        let mut observation = CallObservation::new().with_origin(origin);
        if browser_held::resuming() {
            if let Some(key) = call_context::current_call_key() {
                observation = observation.with_key(key);
            }
        }
        return handle_tool_request(frame, writer, planes, &observation, ingress).await;
    };
    let name = object.get("name").and_then(Value::as_str);
    let flat_tool = matches!(
        name,
        Some(flat_tools::BROWSER_USE | flat_tools::COMPUTER_USE)
    );
    let ability_tool = name == Some(flat_tools::ABILITY_USE);
    let mut call = frame;
    call.body = serde_json::to_vec(&object).map_err(ModuleError::Json)?;
    // Without an accepted bind there is no principal to record the call under.
    // Nothing is lost by not recording it: `handle_tool_request` refuses any
    // call on an unbound route (`route_not_bound`) before it does anything.
    let Some(facts) = planes.routes.get(channel, epoch) else {
        return handle_tool_request(
            call,
            writer,
            planes,
            &CallObservation::new().with_origin(origin),
            ingress,
        )
        .await;
    };
    let principal = call_records::principal_label(facts.principal.as_ref());
    // Install before durable admission finishes: a withdrawal can observe the
    // new record as soon as its write completes, before this task resumes.
    // Duplicate/replayed keys must not replace an executing call's handle.
    let _run_call = planes.run_calls.register(
        &facts,
        &call_key,
        planes.cancellations.get_call((channel, epoch, corr)),
    );
    let original_action = replay_action(name, object.get("arguments"));
    let collect_release = matches!(
        original_action,
        call_records::ReplayAction::UserBrowser { .. }
    );
    // Only an admission completed within its budget can authorize execution.
    // The worker keeps its permit through any late refusal write.
    let begun = {
        let calls = Arc::clone(&planes.calls);
        let conversation_key = facts.identity.conversation_key.clone();
        let call_key = call_key.clone();
        // The scope comes from the route's bind stamp, never from the request.
        let scope = facts
            .scope
            .as_ref()
            .map(call_records::ScopeIdentity::from_stamp);
        let scope = if facts.is_runner_head_route() {
            call_records::CallScope::RunnerHead(scope.expect("admitted runner has a head stamp"))
        } else {
            call_records::CallScope::Recorded(scope)
        };
        let agent = if crate::ability_use::runs_under_grant(name) {
            crate::ability_use::agent(&facts)
        } else {
            facts
                .agent_project_id_attested
                .then_some(facts.identity.agent_project_id.as_str())
                .filter(|agent| !agent.is_empty())
        };
        let replay_tool = call_records::ReplayTool {
            name: name.map(str::to_owned),
            agent: agent.map(str::to_owned),
            action: original_action,
        };
        let origin = origin.clone();
        begin_call_record(planes, (ver, channel, epoch, corr), move || {
            calls.begin_tool(
                &principal,
                &call_key,
                &conversation_key,
                scope,
                origin,
                wall_clock_ms(),
                Some(replay_tool),
            )
        })
        .await
    };
    let replay_action = match &begun {
        Begin::Replay(reply) | Begin::AbilityReplay(reply, ..) => {
            Some(reply.action().expect("recorded action"))
        }
        Begin::MailReplay(replay) => Some(&replay.action),
        _ => None,
    };
    if let Some(action) = replay_action {
        // The journal only returns a cached reply with matching caller facts
        // and a remembered original action.
        let name = name.expect("a replay has a recorded tool name");
        let Some(capability) =
            admitted_capability(name, planes, planes.browser_dispatch_admitted())
        else {
            return tool_provider::send_error(
                if flat_tool {
                    cortexkit_role_tool_provider::errors::tool_disabled(name)
                } else {
                    cortexkit_role_tool_provider::errors::unknown_tool(name)
                },
                (ver, channel, epoch, corr),
                writer,
            )
            .await;
        };
        if refuse_tool_admission(
            &facts,
            &object,
            name,
            capability,
            planes,
            writer,
            (ver, channel, epoch, corr),
        )
        .await?
        {
            return Ok(());
        }
        if let Some(refusal) = action_route_refusal(action, &facts) {
            return refusal
                .send(
                    writer,
                    (ver, channel, epoch, corr),
                    planes.management.agent_grants(),
                )
                .await;
        }
    } else if !matches!(
        &begun,
        Begin::Execute(_) | Begin::ReplayRefused | Begin::ScopeMismatch
    ) {
        if let Some(refusal) = session_flow_refusal(&facts) {
            return send_tool_response(writer, ver, channel, epoch, corr, refusal).await;
        }
        if ability_tool {
            if !facts.admits_session_calls() {
                return send_session_caller_not_admitted(writer, ver, channel, epoch, corr, &facts)
                    .await;
            }
            if !facts.allows_capability(flat_tools::ABILITY_USE_CAPABILITY) {
                return send_route_error(
                    writer,
                    ver,
                    channel,
                    epoch,
                    corr,
                    "capability_denied",
                    "capability is outside the effective capability scope",
                )
                .await;
            }
            if crate::ability_use::agent(&facts).is_none() {
                return send_tool_response(
                    writer,
                    ver,
                    channel,
                    epoch,
                    corr,
                    json!({"outcome": "ability_agent_required"}),
                )
                .await;
            }
        }
    }
    let ticket = match begun {
        Begin::Execute(ticket) => ticket,
        Begin::MailReplay(replay) => {
            return Box::pin(ability_calls::send_mail_replay(
                planes,
                &facts,
                writer,
                (ver, channel, epoch, corr),
                *replay,
                call_key,
            ))
            .await;
        }
        Begin::AbilityReplay(reply, state, kept) => {
            let agent = crate::ability_use::agent(&facts).expect("replay admission checked agent");
            #[cfg(any(test, organizer_changes_reviewed))]
            {
                use crate::ability_use::{change_replay, Replay};
                let outer = reply.result();
                let body = outer
                    .as_ref()
                    .map(|body| body.get("structuredContent").unwrap_or(body));
                if change_replay::is_change(kept.as_ref(), body) {
                    let address = (ver, channel, epoch, corr);
                    match change_replay::check(planes, agent, body, state, kept.as_ref()) {
                        Replay::Kept => {}
                        Replay::NotRetained => {
                            return send_not_retained(writer, address, reply.outcome()).await
                        }
                        Replay::OutcomeUnknown => {
                            return send_outcome_unknown(writer, address).await
                        }
                    }
                }
            }
            #[cfg(not(any(test, organizer_changes_reviewed)))]
            let _ = state;
            if let Some(body) = reply.result() {
                let address = (ver, channel, epoch, corr);
                if name == Some(mail_address::tool::NAME) {
                    return match mail_address::tool::replay(planes, agent, &body, kept.as_ref()) {
                        Ok(Some(result)) => {
                            Box::pin(mail_address::tool::send(
                                planes,
                                &facts,
                                writer,
                                address,
                                result,
                                kept,
                                Some(call_key),
                            ))
                            .await
                        }
                        Ok(None) => send_not_retained(writer, address, reply.outcome()).await,
                        Err(error) => tool_provider::send_error(error, address, writer).await,
                    };
                }
                match crate::ability_use::check_delivery(
                    planes.ability_lookup(),
                    agent,
                    &body,
                    kept.as_ref(),
                )
                .await
                {
                    Ok(Some(refusal)) => {
                        return send_tool_response(writer, ver, channel, epoch, corr, refusal)
                            .await;
                    }
                    Ok(None) => {
                        let mut result = body.get("structuredContent").cloned().unwrap_or(body);
                        crate::permission_cards::finalize_fenced_reply(
                            &mut result,
                            planes.management.agent_grants(),
                            crate::permission_cards::GrantReply::OtherConsent,
                        );
                        return Box::pin(crate::tool_dispatch::ability_calls::send_replay(
                            planes, &facts, writer, address, result, kept, call_key,
                        ))
                        .await;
                    }
                    Err(error) => {
                        return crate::tool_provider::send_error(error, address, writer).await;
                    }
                }
            }
            return send(writer, reply.readdressed(ver, channel, epoch, corr)).await;
        }
        Begin::ReplayRefused => {
            return send_route_error(
                writer,
                ver,
                channel,
                epoch,
                corr,
                "call_result_not_retained",
                "this call key cannot replay a reply outside its original caller and tool",
            )
            .await;
        }
        Begin::Replay(reply) => {
            use crate::permission_cards::{finalize_fenced_reply, GrantRecovery, GrantReply};

            let address = (ver, channel, epoch, corr);
            if !reply.permits_disclosure() {
                return send_not_retained(writer, address, reply.outcome()).await;
            }
            // A reconnect can change its declared result reader without changing
            // the recorded action. Adapt only the encoding, never execute again.
            let wants_content = cerebellum_core::reply_notes::RESULT_BIND
                .try_with(|binding| {
                    binding.as_ref().is_some_and(|(_, bind)| {
                        cortexkit_role_tool_provider::consumer_reads_tool_result_v1(
                            bind.consumer_capabilities(),
                        )
                    })
                })
                .unwrap_or(false);
            let kind = match reply.action() {
                Some(call_records::ReplayAction::Management(method)) => {
                    management_dispatch::grant_reply_kind(method)
                }
                _ => GrantReply::Detect,
            };
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            let original_len = reply.picture_text_original_len();
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            if let Some(len) = original_len.filter(|_| !wants_content) {
                let Some(mut legacy) = legacy_picture_text_projection(&reply, len) else {
                    return send_not_retained(writer, address, reply.outcome()).await;
                };
                // The projection is regenerated anyway, so grant fields are
                // finalized on it exactly as on any other replayed reply.
                finalize_fenced_reply(&mut legacy, planes.management.agent_grants(), kind);
                return send_regenerated_replay(writer, planes, &facts, &reply, address, legacy)
                    .await;
            }
            // A supplemented reply to a v1 reader must keep the original frame,
            // even if an envelope field would otherwise select a projection.
            let adapt = flat_tool;
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            let adapt = adapt && original_len.is_none();
            if let Some(mut result) = reply.result() {
                let was_held = adapt && result.get("held").is_some();
                let is_content =
                    result.get("content").is_some() && result.get("structuredContent").is_some();
                let structured = if is_content {
                    &mut result["structuredContent"]
                } else {
                    &mut result
                };
                let updated =
                    finalize_fenced_reply(structured, planes.management.agent_grants(), kind)
                        == GrantRecovery::Updated;

                // If the grant store needs recovery or the caller changes
                // readers, regenerate the rendered text from the reply being
                // served. Leave the recorded reply unchanged. Grant recovery
                // takes precedence over keeping a supplemented reply's frame:
                // a stale grant field must never be served again.
                if updated || was_held || (adapt && is_content != wants_content) {
                    let legacy = std::mem::take(structured);
                    let send_reply =
                        send_regenerated_replay(writer, planes, &facts, &reply, address, legacy);
                    if was_held {
                        return call_context::CALL_KEY.scope(call_key, send_reply).await;
                    }
                    return send_reply.await;
                }
                private_content::mark_delivered(
                    planes,
                    &facts,
                    private_content::replay_plane(&result),
                    &result,
                )
                .await;
            }
            if !reply.permits_disclosure() {
                return send_not_retained(writer, address, reply.outcome()).await;
            }
            return send_cached_replay(
                writer,
                planes,
                &reply,
                address,
                reply.readdressed(ver, channel, epoch, corr),
            )
            .await;
        }
        Begin::InFlight => {
            return send_route_error(
                writer,
                ver,
                channel,
                epoch,
                corr,
                "call_in_flight",
                "a call with this call_key is still in flight; it is not run a second time. Wait \
                 for its reply, or ask what became of it with tool.withdraw",
            )
            .await;
        }
        Begin::NotRetained { outcome } => {
            return send_not_retained(writer, (ver, channel, epoch, corr), outcome.as_deref())
                .await;
        }
        Begin::OutcomeUnknown => {
            return send_outcome_unknown(writer, (ver, channel, epoch, corr)).await;
        }
        Begin::ScopeMismatch => {
            return send_route_error(
                writer,
                ver,
                channel,
                epoch,
                corr,
                "unknown_call",
                "no call record with this call_key belongs to this scope",
            )
            .await;
        }
        Begin::Unavailable(error) => {
            return send(
                writer,
                call_record_unavailable((ver, channel, epoch, corr), &error),
            )
            .await;
        }
    };

    browser_held::retain(planes, &facts, &call_key, &call);
    if let Some(terminal) = TerminalArbiter::current() {
        let observation = CallObservation::new()
            .with_origin(origin)
            .with_key(call_key.clone())
            .with_reply_release(collect_release);
        let mut pending = Some(PendingSettlement {
            ticket: Some(ticket),
            observation: observation.clone(),
            unattributed_at_start: cerebellum_core::dispatch_witness::unattributed_commit_count(),
            request: (channel, epoch, corr),
        });
        let late = {
            let mut state = terminal.state.lock().unwrap();
            if let Some(chosen) = &state.chosen {
                Some(chosen.clone())
            } else {
                state.settlement = pending.take();
                None
            }
        };
        if let Some(reply) = late {
            // Admission can finish after the terminal has already taken its
            // suffix. Settle that ticket to the chosen reply, never execute it.
            let evidence = journal::call_records::DispatchEvidence {
                gate_dispatched: false,
                committed: false,
                commit_point: false,
                unattributed_commit: false,
                refused_before_dispatch: refused_before_dispatch(&reply),
            };
            let settlement = journal::call_records::Settlement::from_reply(&reply, evidence);
            let calls = Arc::clone(&planes.calls);
            let ticket = pending
                .expect("late admission")
                .ticket
                .expect("admitted ticket");
            settle_call_record(planes, move || {
                calls.settle(ticket, settlement, wall_clock_ms())
            })
            .await;
            return Ok(());
        }
        return call_context::CALL_KEY
            .scope(
                call_key,
                Box::pin(handle_tool_request(
                    call,
                    writer,
                    planes,
                    &observation,
                    ingress.admitted(&observation),
                )),
            )
            .await;
    }

    // The call writes its frames into this channel rather than the route's, so
    // its terminal reply can be recorded before it is forwarded when the write
    // finishes within the settlement budget. Every other frame (a consent
    // question, say) is forwarded untouched.
    let (proxy, mut outgoing) = mpsc::channel::<Frame>(16);
    let delivery = Arc::new(crate::egress::RecordingProxy::new(&proxy));
    let mut pending = PendingSettlement {
        ticket: Some(ticket),
        observation: CallObservation::new()
            .with_origin(origin)
            .with_key(call_key.clone())
            .with_reply_release(collect_release),
        unattributed_at_start: cerebellum_core::dispatch_witness::unattributed_commit_count(),
        request: (channel, epoch, corr),
    };
    let result = {
        let observation = pending.observation.clone();
        let call = crate::egress::RECORDING_PROXY.scope(
            Arc::clone(&delivery),
            call_context::CALL_KEY.scope(
                call_key,
                Box::pin(handle_tool_request(
                    call,
                    &proxy,
                    planes,
                    &observation,
                    ingress.admitted(&observation),
                )),
            ),
        );
        tokio::pin!(call);
        loop {
            tokio::select! {
                biased;
                Some(out) = outgoing.recv() => {
                    Box::pin(forward_from_recording_proxy(out, &delivery, &mut pending, writer, planes)).await?;
                }
                result = &mut call => break result,
            }
        }
    };
    drop(proxy);
    while let Ok(out) = outgoing.try_recv() {
        Box::pin(forward_from_recording_proxy(
            out,
            &delivery,
            &mut pending,
            writer,
            planes,
        ))
        .await?;
    }
    // No reply: the route closed while the call ran, so nobody is owed one.
    // The call may have acted, which is what the record now says.
    if let Some(ticket) = pending.ticket.take() {
        let calls = Arc::clone(&planes.calls);
        settle_call_record(planes, move || {
            calls.settle_unknown(ticket, wall_clock_ms())
        })
        .await;
    }
    // A task the call started (a consent question still waiting for its answer)
    // can hold a clone of the channel past the call. Keep forwarding for it.
    let writer = writer.clone();
    tokio::spawn(async move {
        while let Some(out) = outgoing.recv().await {
            if send(&writer, out).await.is_err() {
                break;
            }
        }
    });
    result
}

#[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
fn legacy_picture_text_projection(
    reply: &journal::call_records::CachedReply,
    len: usize,
) -> Option<Value> {
    use cerebellum_computer::app_state::picture_text::has_picture_text_prefix;

    let mut result = reply.result()?;
    let mut structured = result.as_object_mut()?.remove("structuredContent")?;
    let fields = structured.as_object_mut()?;
    let Value::String(mut text) = fields.remove("state_text")? else {
        return None;
    };
    let image_id = fields.get("image")?.get("image_id")?.as_str()?;
    // The recorded length is the cut. The prefix only detects corrupt cuts;
    // the base itself can contain text that looks like a picture header.
    let (base, suffix) = text.split_at_checked(len)?;
    if !has_picture_text_prefix(base, suffix, image_id) {
        return None;
    }
    text.truncate(len);
    fields.insert("state_text".into(), Value::String(text));
    Some(structured)
}

async fn send_not_retained(
    writer: &mpsc::Sender<Frame>,
    address: (u8, u16, u32, u64),
    outcome: Option<&str>,
) -> Result<(), ModuleError> {
    send(writer, not_retained_frame(address, outcome)?).await
}

async fn send_outcome_unknown(
    writer: &mpsc::Sender<Frame>,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
) -> Result<(), ModuleError> {
    send_route_error(
        writer,
        ver,
        channel,
        epoch,
        corr,
        "call_outcome_unknown",
        "a call with this call_key started and no reply was recorded (the module \
         restarted or the route closed first); it may or may not have run, and it is \
         not run again",
    )
    .await
}

/// Send a recorded reply whose text was rendered again for this caller. Its
/// permission is checked again here, after the delivery record is written.
async fn send_regenerated_replay(
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    facts: &AcceptedBindFacts,
    cached: &crate::journal::call_records::CachedReply,
    address: (u8, u16, u32, u64),
    reply: Value,
) -> Result<(), ModuleError> {
    let (ver, channel, epoch, corr) = address;
    let plane = private_content::replay_plane(&reply);
    // This task posted nothing. Whether the first call did decides if an
    // unconfirmed reply is an error, so take that from the recorded reply.
    let response = cerebellum_core::reply_notes::INPUT_POSTED
        .sync_scope(cached.input_posted(), || {
            tool_response_frame(ver, channel, epoch, corr, reply)
        })?;
    let delivered = serde_json::from_slice(&response.body).map_err(ModuleError::Json)?;
    private_content::mark_delivered(planes, facts, plane, &delivered).await;
    if !cached.permits_disclosure() {
        return send_not_retained(writer, address, cached.outcome()).await;
    }
    send_cached_replay(writer, planes, cached, address, response).await
}

async fn send_cached_replay(
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    cached: &crate::journal::call_records::CachedReply,
    address: (u8, u16, u32, u64),
    response: Frame,
) -> Result<(), ModuleError> {
    if let Some(proof) = cached.page_proof() {
        let fallback = not_retained_frame(address, cached.outcome())?;
        return crate::egress::StoredReply::single(response, proof, fallback)
            .send(writer, planes)
            .await;
    }
    send(writer, response).await
}

fn not_retained_frame(
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    outcome: Option<&str>,
) -> Result<Frame, ModuleError> {
    crate::build_error_frame(
        ver,
        channel,
        epoch,
        corr,
        "call_result_not_retained",
        &format!(
            "a call with this call_key already replied with outcome '{}'; its result \
                  body is no longer retained, and the call is not run again",
            outcome.unwrap_or("unrecorded")
        ),
    )
    .map_err(|error| ModuleError::Message(error.to_string()))
}

/// What the tool handler watches while one request runs, so a keyed call's
/// record can say whether the action was dispatched, and who the request says
/// it was relayed for.
///
/// Armed for every tool request, keyed or not, so that in a running module a
/// dispatch commitment made under a detached witness always means a commit
/// site lost its request's witness.
#[derive(Clone)]
pub(super) struct CallObservation {
    pub(super) terminal: Option<std::sync::Weak<TerminalArbiter>>,
    /// Marked at a plane's dispatch commitment for this request.
    pub(super) dispatch: cerebellum_core::dispatch_witness::DispatchWitness,
    /// Records whether an external mutation began before the terminal reply was
    /// chosen. Unlike `dispatch`, this covers the interval before the mutation's
    /// audit commitment marks the request's witness.
    pub(super) gate_dispatched: Arc<std::sync::atomic::AtomicBool>,
    /// Set just before the request is handed to a plane every one of whose
    /// dispatches passes a commitment that marks `dispatch`.
    pub(super) commit_point: Arc<std::sync::atomic::AtomicBool>,
    /// The request's `origin`, already validated, for the audit rows the call
    /// writes. Attribution only: admission reads the route's own facts.
    pub(super) origin: cerebellum_core::journal::CallOriginRecord,
    pub(super) call_key: Option<String>,
    reply_release: Option<Arc<grant_enforcement::reply_release::Collector>>,
    input_posted: Option<cerebellum_core::reply_notes::InputPosted>,
    #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
    picture_text_receipt: Option<crate::computer_capability::picture_slot::PictureTextReceiptCell>,
}

impl CallObservation {
    pub(super) fn new() -> Self {
        let terminal = TerminalArbiter::current();
        Self {
            dispatch: terminal
                .as_ref()
                .map(|t| t.witness.clone())
                .unwrap_or_else(cerebellum_core::dispatch_witness::DispatchWitness::armed),
            gate_dispatched: terminal
                .as_ref()
                .map(|t| Arc::clone(&t.gate_dispatched))
                .unwrap_or_else(|| Arc::new(std::sync::atomic::AtomicBool::new(false))),
            commit_point: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            origin: cerebellum_core::journal::CallOriginRecord::Absent,
            call_key: None,
            reply_release: None,
            input_posted: None,
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            picture_text_receipt: None,
            terminal: terminal.as_ref().map(Arc::downgrade),
        }
    }

    fn with_origin(mut self, origin: cerebellum_core::journal::CallOriginRecord) -> Self {
        self.origin = origin;
        self
    }

    pub(super) fn commit_point_follows(&self) {
        self.commit_point
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn with_key(mut self, key: String) -> Self {
        self.call_key = Some(key);
        self.input_posted = cerebellum_core::reply_notes::INPUT_POSTED
            .try_with(Arc::clone)
            .ok();
        #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
        {
            self.picture_text_receipt = crate::computer_capability::picture_slot::PICTURE_TEXT
                .try_with(|slot| Arc::clone(&slot.receipt))
                .ok();
        }
        self
    }

    fn with_reply_release(mut self, collect: bool) -> Self {
        self.reply_release = collect.then(Default::default);
        self
    }
}

/// A keyed call whose reply has not been recorded yet.
pub(super) struct PendingSettlement {
    pub(super) ticket: Option<journal::call_records::CallTicket>,
    pub(super) observation: CallObservation,
    pub(super) unattributed_at_start: u64,
    pub(super) request: (u16, u32, u64),
}

#[cfg(test)]
// Direct-plane fixtures own their commitments too: a detached fixture witness
// would make concurrently running tool tests lose their proof of no dispatch.
pub(super) fn fixture_dispatch_witness() -> cerebellum_core::dispatch_witness::DispatchWitness {
    cerebellum_core::dispatch_witness::DispatchWitness::armed()
}

#[test]
#[should_panic(expected = "detached dispatch witness committed at")]
fn unarmed_lib_fixture_is_rejected_without_test_setup() {
    cerebellum_core::dispatch_witness::DispatchWitness::detached().mark_committed();
}

/// Return true for replies sent by `handle_tool_request` before dispatch or
/// for a provider resource-busy refusal; neither case dispatched the tool.
pub(super) fn refused_before_dispatch(reply: &Frame) -> bool {
    let envelope: Value = serde_json::from_slice(&reply.body).unwrap_or(Value::Null);
    let body = envelope.get("structuredContent").unwrap_or(&envelope);
    match reply.header.ty {
        // The envelope and argument checks answer in the reply body.
        FrameType::Response => {
            matches!(
                body["outcome"].as_str(),
                Some(
                    "invalid_request"
                        | "resource_busy"
                        | "action_deadline_exceeded"
                        | "target_busy"
                        | "blocking_capacity_exhausted"
                )
            ) || (body["outcome"] == "consent_unavailable"
                && matches!(
                    body["detail"]["reason"].as_str(),
                    Some(
                        "flow_carrier_not_admitted"
                            | "run_parent_not_linked"
                            | "unattended_flow"
                            | "takeover_not_for_flows"
                            | "agent_run"
                    )
                ))
        }
        FrameType::Error => body["code"].as_str().is_some_and(|code| {
            [
                "invalid_request",
                "route_not_bound",
                "capability_denied",
                "computer_plane_unavailable",
                "call_record_unavailable",
                "request_not_interruptible",
                cerebellum_core::principal::SESSION_CALLER_NOT_ADMITTED,
                CapabilityWithheld::Unknown.reason_code(),
                CapabilityWithheld::BrowserNotConfigured.reason_code(),
                CapabilityWithheld::NotAdmitted.reason_code(),
            ]
            .contains(&code)
        }),
        _ => false,
    }
}

/// Forward one frame of a keyed call. For its terminal reply, wait for the
/// record only within the settlement budget; a late write keeps that reply.
pub(super) async fn forward_recording_reply(
    out: Frame,
    pending: &mut PendingSettlement,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    record_reply(&out, pending, planes).await;
    send(writer, out).await
}

async fn forward_from_recording_proxy(
    out: Frame,
    delivery: &crate::egress::RecordingProxy,
    pending: &mut PendingSettlement,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    if let Some(reply) = delivery.take(&out) {
        record_reply(&reply.frame, pending, planes).await;
        planes
            .egress_deadlines
            .send_stored(writer, reply, planes, None)
            .await
    } else {
        forward_recording_reply(out, pending, writer, planes).await
    }
}

pub(super) async fn record_reply(out: &Frame, pending: &mut PendingSettlement, planes: &Planes) {
    let is_reply = matches!(out.header.ty, FrameType::Response | FrameType::Error)
        && (out.header.channel, out.header.epoch, out.header.corr) == pending.request;
    if is_reply {
        if let Some(ticket) = pending.ticket.take() {
            #[cfg(test)]
            if let Some(before) = planes
                .call_record_workers
                .before_settlement
                .lock()
                .unwrap()
                .take()
            {
                before();
            }
            let evidence = journal::call_records::DispatchEvidence {
                gate_dispatched: pending
                    .observation
                    .gate_dispatched
                    .load(std::sync::atomic::Ordering::SeqCst),
                committed: pending
                    .observation
                    .terminal
                    .as_ref()
                    .and_then(std::sync::Weak::upgrade)
                    .map(|terminal| {
                        terminal
                            .witness_committed
                            .load(std::sync::atomic::Ordering::SeqCst)
                    })
                    .unwrap_or_else(|| pending.observation.dispatch.committed()),
                commit_point: pending
                    .observation
                    .commit_point
                    .load(std::sync::atomic::Ordering::SeqCst),
                unattributed_commit: cerebellum_core::dispatch_witness::unattributed_commit_count()
                    != pending.unattributed_at_start,
                refused_before_dispatch: refused_before_dispatch(out),
            };
            // Freeze the evidence and reply before detaching the write, so late
            // worker completion cannot replace the terminal settlement.
            let calls = Arc::clone(&planes.calls);
            let release = if out.header.ty == FrameType::Error {
                grant_enforcement::reply_release::Release::StaticRefusal
            } else {
                pending
                    .observation
                    .reply_release
                    .as_ref()
                    .map_or_else(Default::default, |collector| collector.release())
            };
            #[cfg(any(test, feature = "desk-probe", macos_picture_text_reviewed))]
            let settlement = {
                let receipt = pending.observation.picture_text_receipt.take();
                #[cfg(test)]
                let rewrite = planes
                    .call_record_workers
                    .rewrite_settlement_frame
                    .lock()
                    .unwrap()
                    .take();
                #[cfg(test)]
                let rewritten = rewrite.map(|rewrite| rewrite(out.clone()));
                #[cfg(test)]
                let frame = rewritten.as_ref().unwrap_or(out);
                #[cfg(not(test))]
                let frame = out;
                journal::call_records::Settlement::from_reply_with_picture_text(
                    frame,
                    evidence,
                    release,
                    receipt.as_deref().and_then(std::sync::OnceLock::get),
                )
            };
            #[cfg(not(any(test, feature = "desk-probe", macos_picture_text_reviewed)))]
            let settlement =
                journal::call_records::Settlement::from_reply_with_release(out, evidence, release);
            let settlement = settlement.with_input_posted(
                pending
                    .observation
                    .input_posted
                    .as_ref()
                    .and_then(|posted| posted.get().copied()),
            );
            // Register before queueing: a caller can withdraw as soon as this
            // frame is sent, even if the settlement exhausts its wait budget.
            let transition = planes.call_record_workers.track_settlement(&ticket);
            settle_call_record(planes, move || {
                calls.settle(ticket, settlement, wall_clock_ms());
                transition.finish();
            })
            .await;
        }
    }
}

/// `tool.withdraw {call_key, scope?, carrier?, reason?}`: what became of a recorded
/// call, interrupting a live codemode call after authorization. Only a record
/// that merely asked a person guarantees its action will never run. The
/// question may still record a grant for a future call.
///
/// The answer is read from the record, so every permitted repeat gets the
/// same bytes. A carrier looks up only its own key; an authorized scope owner
/// may name another carrier. Every found record must match the route's scope.
/// An absent explicit carrier record answers `unknown_call`; an owner with no
/// own record must name a carrier. Neither reveals another carrier's keys.
/// Caller/scope mismatches are contract route
/// errors, and the daemon's `owner_authorized` stamp remains required when an
/// owner acts for another carrier.
async fn handle_tool_withdraw(
    object: &serde_json::Map<String, Value>,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
) -> Result<(), ModuleError> {
    use journal::call_records::{self, Lookup, ScopeIdentity};

    let invalid = |field: &str, reason: &'static str| Err((field.to_string(), reason));
    let checked = (|| {
        if let Some(field) = object
            .keys()
            .filter(|field| {
                !matches!(
                    field.as_str(),
                    "name" | "arguments" | "progress_token" | "tool_call_id"
                )
            })
            .min()
        {
            return Err((field.clone(), "unknown_field"));
        }
        let arguments = match object.get("arguments") {
            None => return invalid("arguments", "missing_field"),
            Some(Value::Object(arguments)) => arguments,
            Some(_) => return invalid("arguments", "wrong_type"),
        };
        let call_key = match arguments.get("call_key") {
            None => return invalid("arguments.call_key", "missing_field"),
            Some(Value::String(key)) if call_records::valid_call_key(key) => key.clone(),
            Some(_) => return invalid("arguments.call_key", "wrong_type"),
        };
        // Only the shape is checked here. A scope named in the request is the
        // caller's own claim; below it is compared with the route's stamp and
        // never used in its place.
        let named_scope = match arguments.get("scope") {
            None => None,
            Some(scope) => {
                let named = scope.as_object().and_then(|scope| {
                    (scope.len() == 3).then_some(())?;
                    Some(ScopeIdentity {
                        owner: scope.get("owner")?.as_str()?.to_string(),
                        reference: scope.get("ref")?.as_str()?.to_string(),
                        scope_epoch: scope.get("scope_epoch")?.as_u64()?,
                    })
                });
                match named {
                    Some(named) => Some(named),
                    None => return invalid("arguments.scope", "wrong_type"),
                }
            }
        };
        // The carrier is a principal label such as `reserved:basal`,
        // the form call records are kept under.
        let carrier = match arguments.get("carrier") {
            None => None,
            Some(Value::String(carrier)) if !carrier.is_empty() => Some(carrier.clone()),
            Some(_) => return invalid("arguments.carrier", "wrong_type"),
        };
        let person_stopped =
            arguments.get("reason").and_then(Value::as_str) == Some("person_stopped");
        Ok((call_key, named_scope, carrier, person_stopped))
    })();
    let (call_key, named_scope, carrier, person_stopped) = match checked {
        Ok(checked) => checked,
        Err((field, reason)) => {
            return tool_provider::send_error(
                cortexkit_role_tool_provider::errors::invalid_request(&field, reason),
                (ver, channel, epoch, corr),
                writer,
            )
            .await
        }
    };
    let Some(facts) = planes.routes.get(channel, epoch) else {
        return send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "route_not_bound",
            "tool.withdraw requires an accepted route.bind",
        )
        .await;
    };
    let principal = call_records::principal_label(facts.principal.as_ref());
    use cortexkit_role_tool_provider::scope::ScopeIdentity as WireScope;
    use cortexkit_role_tool_provider::withdraw::{
        check_record_scope, resolve_carrier, CallerProblem, CarrierResolution, WithdrawArguments,
    };
    let to_wire = |scope: &ScopeIdentity, owner| WireScope {
        owner,
        scope_ref: scope.reference.clone(),
        scope_epoch: scope.scope_epoch,
    };
    let stamped = facts.scope.as_ref().map(ScopeIdentity::from_stamp);
    let wire_stamp = stamped
        .as_ref()
        .map(|scope| to_wire(scope, scope.owner.clone()));
    let mut arguments = WithdrawArguments::new(&call_key);
    // A requested scope can name a pre-rename record. The caller, live stamp,
    // and carrier still use the daemon's exact identity.
    arguments.scope = named_scope
        .as_ref()
        .map(|scope| to_wire(scope, scope.owner_key()));
    arguments.carrier = carrier;
    let resolution = match resolve_carrier(&principal, wire_stamp.as_ref(), &arguments) {
        Ok(resolution) => resolution,
        Err(problem) => {
            return tool_provider::send_error(problem.error(), (ver, channel, epoch, corr), writer)
                .await;
        }
    };
    let (carrier, owner_as_carrier) = match resolution {
        CarrierResolution::Carrier(carrier) => (carrier, false),
        CarrierResolution::OwnerAsCarrier(carrier) => (carrier, true),
    };
    // The contract resolves the carrier; the daemon still decides whether a
    // scope owner may act for somebody else. A claimed owner is not authority.
    if carrier != principal
        && !facts
            .scope
            .as_ref()
            .is_some_and(|stamp| stamp.owner_authorized)
    {
        return tool_provider::send_error(
            CallerProblem::NotPermitted.error(),
            (ver, channel, epoch, corr),
            writer,
        )
        .await;
    }
    // Never search other principals' keys: even a refusal would disclose that
    // another carrier has a record with this opaque key.
    let lookup =
        call_record_supervisor::lookup_call_record(planes, carrier.clone(), call_key.clone()).await;
    if let Lookup::Own(snapshot) = &lookup {
        let record_scope = snapshot
            .scope
            .as_ref()
            .map(|scope| to_wire(scope, scope.owner_key()));
        if let Err(problem) = check_record_scope(record_scope.as_ref(), wire_stamp.as_ref()) {
            return tool_provider::send_error(problem.error(), (ver, channel, epoch, corr), writer)
                .await;
        }
    } else if owner_as_carrier && matches!(lookup, Lookup::Unknown | Lookup::OtherPrincipal) {
        return tool_provider::send_error(
            CallerProblem::CarrierRequired.error(),
            (ver, channel, epoch, corr),
            writer,
        )
        .await;
    }
    match lookup {
        Lookup::Own(mut snapshot) => {
            if !person_stopped && snapshot.state == call_records::CallState::Asked {
                let _ = planes
                    .calls
                    .abandon_held_call(&carrier, &call_key, wall_clock_ms());
                // The program no longer resumes on the answer. The agent may
                // still want it, so hand an open card over before replying.
                if let Ok(live) = consent_drain::live_call_on(&facts, planes, (channel, epoch)) {
                    Box::pin(consent_drain::detach_ended_programs(planes, &live)).await;
                }
            }
            let running = planes.run_calls.cancellation(
                &carrier,
                &call_key,
                if person_stopped {
                    snapshot.scope.as_ref()
                } else {
                    stamped.as_ref()
                },
                person_stopped,
            );
            if let Some(call) = &running {
                planes.browser_resumes.cancel_handle(&call.handle);
                call.handle.cancel();
                if let (Some(agent), Some(cursor)) = (call.cursor_agent(), planes_cursor(planes)) {
                    cursor.end(&agent);
                }
            }
            if person_stopped {
                planes.calls.prevent_consent_resume(&carrier, &call_key);
            }
            if person_stopped
                && (snapshot.state == call_records::CallState::Asked
                    || planes
                        .calls
                        .stoppable_consent(&carrier, &call_key)
                        .is_some())
            {
                match consent_drain::live_call_on(&facts, planes, (channel, epoch)) {
                    Ok(live) => {
                        Box::pin(consent_drain::stop_call(planes, &live, &carrier, &call_key)).await
                    }
                    Err(_) if snapshot.state == call_records::CallState::Asked => {
                        let _ =
                            planes
                                .calls
                                .abandon_held_call(&carrier, &call_key, wall_clock_ms());
                    }
                    Err(_) => {}
                }
            }
            let answer = call_records::withdraw_answer(&snapshot);
            // Interruption does not undo dispatched input. Only a record that
            // merely asked a person proves the action will never run; a started
            // call keeps its honest outcome even after cancellation is fired.
            let proof = if answer["result_retained"] == true {
                snapshot
                    .reply
                    .as_ref()
                    .and_then(call_records::CachedReply::page_proof)
            } else {
                None
            };
            let plane = private_content::replay_plane(&answer);
            let reply = tool_response_frame(ver, channel, epoch, corr, answer)?;
            let delivered = serde_json::from_slice(&reply.body).map_err(ModuleError::Json)?;
            private_content::mark_delivered(planes, &facts, plane, &delivered).await;
            // The delivery record can take time. If the permission ended in
            // the meantime, report the completed call without its body.
            if snapshot
                .reply
                .as_ref()
                .is_some_and(|retained| !retained.permits_disclosure())
            {
                snapshot.reply = None;
                return send_tool_response(
                    writer,
                    ver,
                    channel,
                    epoch,
                    corr,
                    call_records::withdraw_answer(&snapshot),
                )
                .await;
            }
            if let Some(proof) = proof {
                snapshot.reply = None;
                let fallback = tool_response_frame(
                    ver,
                    channel,
                    epoch,
                    corr,
                    call_records::withdraw_answer(&snapshot),
                )?;
                return crate::egress::StoredReply::single(reply, proof, fallback)
                    .send(writer, planes)
                    .await;
            }
            send(writer, reply).await
        }
        Lookup::Unknown => {
            send_tool_response(
                writer,
                ver,
                channel,
                epoch,
                corr,
                json!({"answer": "unknown_call"}),
            )
            .await
        }
        Lookup::OtherPrincipal => {
            send_route_error(
                writer,
                ver,
                channel,
                epoch,
                corr,
                "withdraw_not_permitted",
                "only the principal that raised a call, or the authorized owner of the scope it \
                 was recorded under, may withdraw it",
            )
            .await
        }
        Lookup::Unavailable(error) => {
            send_route_error(
                writer,
                ver,
                channel,
                epoch,
                corr,
                "call_record_unavailable",
                &format!("the call records cannot be read ({error})"),
            )
            .await
        }
    }
}

pub(super) async fn handle_tool_request(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    call: &CallObservation,
    ingress: crate::ability_use::Ingress<'_>,
) -> Result<(), ModuleError> {
    let user = serde_json::from_slice::<Value>(&frame.body)
        .ok()
        .is_some_and(|body| {
            body["name"] == flat_tools::BROWSER_USE && body["arguments"]["browser"] == "user"
        });
    if !user {
        return Box::pin(handle_tool_request_enforced(
            frame, writer, planes, call, ingress,
        ))
        .await;
    }
    // Tag even admission/schema refusals, which never reach the user adapter.
    // Own calls bypass this forwarding path and keep their original bytes.
    let (tagged, mut replies) = mpsc::channel::<Frame>(16);
    let writer = writer.clone();
    let forwarding = tokio::spawn(async move {
        while let Some(frame) = replies.recv().await {
            let frame = if matches!(frame.header.ty, FrameType::Response | FrameType::Error) {
                let mut body: Value =
                    serde_json::from_slice(&frame.body).map_err(ModuleError::Json)?;
                body["browser"] = json!("user");
                Frame::build_with_version(
                    frame.header.ver,
                    frame.header.ty,
                    frame.header.flags,
                    frame.header.channel,
                    frame.header.epoch,
                    frame.header.corr,
                    serde_json::to_vec(&body).map_err(ModuleError::Json)?,
                )
                .map_err(|error| ModuleError::Message(error.to_string()))?
            } else {
                frame
            };
            send(&writer, frame).await?;
        }
        Ok::<(), ModuleError>(())
    });
    let release = call
        .reply_release
        .clone()
        .or_else(browser_held::reply_release)
        .unwrap_or_default();
    let result = grant_enforcement::reply_release::COLLECTOR
        .scope(
            release,
            Box::pin(handle_tool_request_enforced(
                frame, &tagged, planes, call, ingress,
            )),
        )
        .await;
    drop(tagged);
    forwarding
        .await
        .map_err(|error| ModuleError::Message(error.to_string()))??;
    result
}

pub(super) async fn handle_tool_request_enforced(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    call: &CallObservation,
    ingress: crate::ability_use::Ingress<'_>,
) -> Result<(), ModuleError> {
    let key = (frame.header.channel, frame.header.epoch, frame.header.corr);
    // Passing a large handler by value through the grant watcher multiplies
    // debug poll-frame stack slots. Pin it once so normal completion and
    // cancellation cleanup carry only the pointer.
    let future = Box::pin(handle_tool_request_inner(
        frame, writer, planes, call, ingress,
    ));
    match planes.cancellations.get(key) {
        Some(cancel) => grant_enforcement::scope(cancel, future).await,
        None => future.await,
    }
}

pub(super) fn admitted_capability<'a>(
    name: &'a str,
    planes: &Planes,
    browser_admitted: bool,
) -> Option<&'a str> {
    let known_capability = dispatchable_tool_with_browser(name, browser_admitted)
        .or_else(|| browser::fill::admitted(name, &planes.browser, browser_admitted))
        .or_else(|| {
            (name == mail_address::tool::NAME
                && mail_address::tool::served(planes.management.abilities.abilities.platform))
            .then_some(name)
        });
    #[cfg(windows)]
    let known_capability = if crate::windows_desktop::is_row(name) {
        crate::windows_desktop::dispatchable(name, &planes.computer_admitted).then_some(name)
    } else {
        known_capability.or_else(|| {
            crate::windows_desktop::dispatchable(name, &planes.computer_admitted).then_some(name)
        })
    };
    #[cfg(all(test, target_os = "windows"))]
    let known_capability = known_capability.or_else(|| {
        // An opted-in fixture supplies the computer plane in place of the
        // native identity reader. The catalog and per-row checks still run.
        (planes.computer.as_ref().is_ok_and(|plane| {
            cerebellum_desktop::for_tests::root::wire_dispatch_is_scripted(plane)
        }) && (name == flat_tools::COMPUTER_USE || computer_capability::servable(name).is_some()))
        .then_some(name)
    });
    #[cfg(target_os = "linux")]
    let known_capability = known_capability.or_else(|| {
        let desktop = if name == flat_tools::COMPUTER_USE {
            !planes.computer_admitted.is_empty()
        } else {
            computer_capability::servable(name).is_some()
                && !matches!(
                    planes.computer,
                    Err(computer_capability::ComputerPlaneUnavailable::NoLinuxReviews)
                )
        };
        desktop.then_some(name)
    });
    #[cfg(windows)]
    let known_capability = known_capability.or_else(|| {
        (browser_admitted
            && planes.enforce_windows_browser_refusals()
            && windows_withheld::legacy_tool_refusal(name).is_some())
        .then_some(name)
    });
    known_capability
}

pub(super) fn windows_tool_refusal(
    planes: &Planes,
    name: &str,
    arguments: &Value,
) -> Option<(&'static str, &'static str)> {
    #[cfg(windows)]
    if planes.enforce_windows_browser_refusals() {
        return windows_withheld::tool_dispatch_refusal(name, arguments)
            .map(|refusal| (refusal.code, refusal.message));
    }
    let _ = (planes, name, arguments);
    None
}

/// Route admission is shared by new calls and cached replies. A replay does
/// not dispatch again, but still exposes data to the receiving conversation.
async fn refuse_tool_admission(
    facts: &AcceptedBindFacts,
    object: &serde_json::Map<String, Value>,
    name: &str,
    capability: &str,
    planes: &Planes,
    writer: &mpsc::Sender<Frame>,
    (ver, channel, epoch, corr): (u8, u16, u32, u64),
) -> Result<bool, ModuleError> {
    if let Some(refusal) = session_flow_refusal(facts) {
        grant_enforcement::reply_release::static_refusal();
        send_tool_response(writer, ver, channel, epoch, corr, refusal).await?;
    } else if !facts.admits_session_calls() {
        send_session_caller_not_admitted(writer, ver, channel, epoch, corr, facts).await?;
    } else if let Err(error) = tool_provider::check_tool_call(object, planes) {
        tool_provider::send_error(error, (ver, channel, epoch, corr), writer).await?;
    } else {
        let scope_capability = if name == flat_tools::ABILITY_USE {
            flat_tools::ABILITY_USE_CAPABILITY
        } else {
            capability
        };
        if facts.allows_capability(scope_capability) {
            return Ok(false);
        }
        ActionRouteRefusal::Capability
            .send(
                writer,
                (ver, channel, epoch, corr),
                planes.management.agent_grants(),
            )
            .await?;
    }
    Ok(true)
}

fn translate_flat_tool(
    name: &str,
    arguments: &Value,
) -> Result<Option<flat_tools::FlatDispatch>, flat_tools::InvalidFlatRequest> {
    match name {
        flat_tools::BROWSER_USE => flat_tools::translate_browser(arguments).map(Some),
        flat_tools::COMPUTER_USE => flat_tools::translate_computer(arguments).map(Some),
        _ => Ok(None),
    }
}

fn replay_action(
    name: Option<&str>,
    arguments: Option<&Value>,
) -> journal::call_records::ReplayAction {
    use flat_tools::FlatDispatch;
    use journal::call_records::ReplayAction;
    let (Some(name), Some(arguments)) = (name, arguments) else {
        return ReplayAction::NoDispatch;
    };
    match translate_flat_tool(name, arguments) {
        Ok(Some(
            FlatDispatch::Browser { capability, .. } | FlatDispatch::Computer { capability, .. },
        )) => ReplayAction::Plane(capability),
        Ok(Some(FlatDispatch::BrowserOpenTab { .. })) => {
            ReplayAction::Plane(browser::NAVIGATE.to_owned())
        }
        Ok(Some(FlatDispatch::BrowserKey { .. })) => ReplayAction::Plane(browser::CLICK.to_owned()),
        Ok(Some(FlatDispatch::UserBrowser {
            action, capability, ..
        })) => ReplayAction::UserBrowser { action, capability },
        Ok(Some(FlatDispatch::Management { method, .. })) => ReplayAction::Management(method),
        Ok(None) if name != flat_tools::ABILITY_USE => ReplayAction::Plane(name.to_owned()),
        Ok(None) | Err(_) => ReplayAction::NoDispatch,
    }
}

enum ActionRouteRefusal {
    Reply(Value, crate::permission_cards::GrantReply),
    Capability,
    Provider(ErrorBody),
}

impl ActionRouteRefusal {
    async fn send(
        self,
        writer: &mpsc::Sender<Frame>,
        (ver, channel, epoch, corr): (u8, u16, u32, u64),
        store: &agent_grants::AgentGrants,
    ) -> Result<(), ModuleError> {
        match self {
            Self::Reply(mut reply, kind) => {
                crate::permission_cards::finalize_fenced_reply(&mut reply, store, kind);
                send_tool_response(writer, ver, channel, epoch, corr, reply).await
            }
            Self::Provider(error) => {
                tool_provider::send_error(error, (ver, channel, epoch, corr), writer).await
            }
            Self::Capability => {
                send_route_error(
                    writer,
                    ver,
                    channel,
                    epoch,
                    corr,
                    "capability_denied",
                    "capability is outside the effective capability scope",
                )
                .await
            }
        }
    }
}

fn action_route_refusal(
    action: &journal::call_records::ReplayAction,
    facts: &AcceptedBindFacts,
) -> Option<ActionRouteRefusal> {
    use crate::permission_cards::GrantReply;
    use journal::call_records::ReplayAction;
    match action {
        ReplayAction::NoDispatch => None,
        ReplayAction::Plane(name) => plane_action_route_refusal(facts, name)
            .or_else(|| browser_control_route_refusal(facts, name))
            .map(|reply| ActionRouteRefusal::Reply(reply, GrantReply::Detect)),
        ReplayAction::UserBrowser { action, capability } => {
            user_browser_call_mode_refusal(facts, &json!(action))
                .map(ActionRouteRefusal::Provider)
                .or_else(|| user_browser_route_refusal(facts, capability.as_deref()))
        }
        ReplayAction::Management(method) => {
            management_dispatch::action_route_refusal(facts, method).map(|reply| {
                ActionRouteRefusal::Reply(reply, management_dispatch::grant_reply_kind(method))
            })
        }
    }
}

fn unattended_flow_refusal(facts: &AcceptedBindFacts) -> Option<Value> {
    (facts.flow_id.is_some() && !facts.acts_as_agent)
        .then(|| flow_consent_refusal("unattended_flow"))
}

pub(super) fn user_browser_call_mode_refusal(
    facts: &AcceptedBindFacts,
    action: &Value,
) -> Option<ErrorBody> {
    // A codemode run can use the person's Chrome only through the already
    // admitted conversation route that owns its tabs and session.
    (facts.call_mode == subc_protocol::call_mode::CallMode::Codemode
        && facts.codemode_head.is_none())
    .then(|| ErrorBody {
        code: "call_mode_unsupported".into(),
        message: "a codemode route without an admitted head run cannot use the user-browser plane"
            .into(),
        detail: Some(json!({"tool":flat_tools::BROWSER_USE,"mode":"codemode","action":action})),
    })
}

pub(super) fn plane_action_route_refusal(facts: &AcceptedBindFacts, name: &str) -> Option<Value> {
    if let Some(refusal) = unattended_flow_refusal(facts) {
        return Some(refusal);
    }
    if matches!(
        name,
        "computer.takeover_move"
            | "computer.takeover_click"
            | "computer.takeover_drag"
            | "computer.takeover_scroll"
    ) {
        if facts.flow_id.is_some() {
            return Some(flow_consent_refusal("takeover_not_for_flows"));
        }
        if codemode::legacy_run(facts) {
            return Some(agent_run_consent_refusal());
        }
    }
    None
}

pub(super) fn browser_control_route_refusal(
    facts: &AcceptedBindFacts,
    name: &str,
) -> Option<Value> {
    if !browser_session::CONTROL_TOOLS.contains(&name) {
        return None;
    }
    facts.control_operation_refusal(name).map(|refusal| {
        json!({
            "outcome": "authorization_denied",
            "reason": refusal.reason_code(),
            "remedy": facts.control_refusal_remedy(refusal),
        })
    })
}

fn user_browser_route_refusal(
    facts: &AcceptedBindFacts,
    capability: Option<&str>,
) -> Option<ActionRouteRefusal> {
    use crate::permission_cards::GrantReply;
    if let Some(refusal) = unattended_flow_refusal(facts) {
        return Some(ActionRouteRefusal::Reply(refusal, GrantReply::Detect));
    }
    let capability = capability?;
    // The selector cannot widen route admission. open_tab and claim_tab
    // have launch's authority, not a separate grant from the caller.
    if !facts.allows_capability(capability) {
        return Some(ActionRouteRefusal::Capability);
    }
    browser_control_route_refusal(facts, capability).map(|mut refusal| {
        refusal["browser"] = json!("user");
        ActionRouteRefusal::Reply(refusal, GrantReply::Detect)
    })
}

pub(super) async fn handle_tool_request_inner(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    call: &CallObservation,
    ingress: crate::ability_use::Ingress<'_>,
) -> Result<(), ModuleError> {
    browser_held::track_consent(planes);
    if let Some(terminal) = TerminalArbiter::current() {
        terminal.set_step(CallStep::Queue);
    }
    let _browser_guard = match browser_queue::enter(&frame, planes).await {
        Ok(guard) => guard,
        Err(outcome) => return send_queue_refusal(writer, &frame, planes, outcome).await,
    };
    let route_bindings = &planes.routes;
    if let Some(terminal) = TerminalArbiter::current() {
        terminal.set_step(CallStep::Preflight);
    }
    let channel = frame.header.channel;
    let epoch = frame.header.epoch;
    let corr = frame.header.corr;
    let ver = frame.header.ver;

    let request: serde_json::Value = match serde_json::from_slice(&frame.body) {
        Ok(v) => v,
        Err(e) => {
            return send_route_error(
                writer,
                ver,
                channel,
                epoch,
                corr,
                "invalid_request",
                &format!("request body not decodable: {e}"),
            )
            .await;
        }
    };

    let Some(object) = request.as_object() else {
        return send_invalid_request_response(writer, ver, channel, epoch, corr, "$", "wrong_type")
            .await;
    };

    // Tool-route envelopes are closed: a member not listed here is refused by
    // name as `unknown_field`. `progress_token` is an optional gateway
    // member, accepted for correlation but not used here. `origin` names the
    // caller behind a relayed call; it was read before this handler (see
    // `handle_keyed_tool_request`) and reaches it only through `call`.
    if let Some(field) = object
        .keys()
        .filter(|field| {
            !matches!(
                field.as_str(),
                "name"
                    | "arguments"
                    | "progress_token"
                    | "origin"
                    | "preset"
                    | "schema_pin"
                    | "tool_call_id"
            )
        })
        .min()
    {
        return send_invalid_request_response(
            writer,
            ver,
            channel,
            epoch,
            corr,
            field,
            "unknown_field",
        )
        .await;
    }

    // This provider declares no presets. An absent or null preset preserves
    // the existing service; it never selects a more capable preset implicitly.
    if let Some(preset) = object.get("preset").filter(|value| !value.is_null()) {
        return send_tool_response(
            writer,
            ver,
            channel,
            epoch,
            corr,
            json!({
                "outcome": "invalid_request",
                "context": null,
                "session": null,
                "detail": {
                    "field": "preset",
                    "reason_code": "unsupported_value",
                    "value": preset,
                },
            }),
        )
        .await;
    }

    let Some(name_value) = object.get("name") else {
        return send_invalid_request_response(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "name",
            "missing_field",
        )
        .await;
    };
    let Some(name) = name_value.as_str() else {
        return send_invalid_request_response(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "name",
            "wrong_type",
        )
        .await;
    };

    if object.contains_key("schema_pin") {
        if let Err(error) = tool_provider::check_tool_call(object, planes) {
            return tool_provider::send_error(error, (ver, channel, epoch, corr), writer).await;
        }
    }

    // Route admission is completed before decoding capability arguments.
    // Admitted routes may proceed to their handlers; denied routes perform no
    // reservation, context lookup, grant lookup, or CDP work.
    // `browser.fill_login` is served only by a plane that was given a source
    // of login material. With the rollout switch on, startup gives a running
    // module's plane the live vault source; planes built for tests get none
    // unless a test installs one.
    let browser_admitted = planes.browser_dispatch_admitted();
    let known_capability = admitted_capability(name, planes, browser_admitted);
    let Some(capability_name) = known_capability else {
        if matches!(name, flat_tools::BROWSER_USE | flat_tools::COMPUTER_USE) {
            return tool_provider::send_error(
                cortexkit_role_tool_provider::errors::tool_disabled(name),
                (ver, channel, epoch, corr),
                writer,
            )
            .await;
        }
        // Say WHICH kind of unavailable. A caller who named something this build
        // withholds and a caller who named something invented both arrive here,
        // and only one of them can do anything about it.
        let withheld =
            capability_withheld(name, browser_admitted).unwrap_or(CapabilityWithheld::Unknown);
        if matches!(withheld, CapabilityWithheld::Unknown) {
            return tool_provider::send_error(
                cortexkit_role_tool_provider::errors::unknown_tool(name),
                (ver, channel, epoch, corr),
                writer,
            )
            .await;
        }
        return send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            withheld.reason_code(),
            &format!("'{name}' is not served here: {}", withheld.remedy()),
        )
        .await;
    };

    let Some(mut accepted_facts) = route_bindings.get(channel, epoch) else {
        return send_route_error(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "route_not_bound",
            "browser capability requires an accepted route.bind",
        )
        .await;
    };
    // This request's copy of the route identity carries its own witness, so a
    // browser dispatch committed for it marks this request and no other.
    accepted_facts.identity.witness = call.dispatch.clone();
    // And its own origin, so every audit row written for it names the caller
    // behind it. Set after the route lookup and read by nothing below that
    // admits, refuses or keys the call.
    accepted_facts.identity.origin = call.origin.clone();
    if refuse_tool_admission(
        &accepted_facts,
        object,
        name,
        capability_name,
        planes,
        writer,
        (ver, channel, epoch, corr),
    )
    .await?
    {
        return Ok(());
    }

    if name == flat_tools::ABILITY_USE {
        return Box::pin(crate::tool_dispatch::ability_calls::handle(
            &frame,
            writer,
            &accepted_facts,
            planes,
            object.get("arguments"),
            ingress,
        ))
        .await;
    }
    if name == mail_address::tool::NAME {
        return Box::pin(mail_address::tool::handle(
            &frame,
            writer,
            &accepted_facts,
            planes,
            object.get("arguments"),
        ))
        .await;
    }

    let Some(arguments) = object.get("arguments") else {
        return send_invalid_request_response(
            writer,
            ver,
            channel,
            epoch,
            corr,
            "arguments",
            "missing_field",
        )
        .await;
    };

    if let Some((code, message)) = windows_tool_refusal(planes, name, arguments) {
        return send_route_error(writer, ver, channel, epoch, corr, code, message).await;
    }

    let translated = match translate_flat_tool(name, arguments) {
        Ok(dispatch) => dispatch,
        Err(error) => {
            let mut reply = invalid_request_reply(&error.field, error.reason);
            if let Some(remedy) = error.remedy {
                reply["remedy"] = json!(remedy);
            }
            return send_tool_response(writer, ver, channel, epoch, corr, reply).await;
        }
    };
    // This call holds the conversation's place in the queue, so no other call can
    // start the browser between this check and the navigation.
    if matches!(
        translated,
        Some(flat_tools::FlatDispatch::BrowserOpenTab { .. })
    ) && planes
        .sessions
        .has_open_session(&accepted_facts.identity.conversation_key)
    {
        let mut reply = invalid_request_reply("action", "unsupported_value");
        reply["remedy"] = json!(flat_tools::OWN_BROWSER_HAS_ONE_PAGE);
        return send_tool_response(writer, ver, channel, epoch, corr, reply).await;
    }
    if let Some(flat_tools::FlatDispatch::Management { method, params }) = translated.as_ref() {
        let mut management_frame = frame.clone();
        management_frame.body = serde_json::to_vec(&json!({
            "method": method,
            "params": params,
        }))
        .expect("flat management request serializes");
        return handle_management_request_observed(
            management_frame,
            writer,
            &accepted_facts,
            planes,
            call.call_key.as_deref(),
        )
        .await;
    }
    if let Some(flat_tools::FlatDispatch::UserBrowser {
        action,
        capability,
        arguments,
    }) = translated.as_ref()
    {
        if let Some(refusal) = user_browser_route_refusal(&accepted_facts, capability.as_deref()) {
            grant_enforcement::reply_release::static_refusal();
            return refusal
                .send(
                    writer,
                    (ver, channel, epoch, corr),
                    planes.management.agent_grants(),
                )
                .await;
        }
        call.commit_point_follows();
        // Claims, snapshots, refs and the extension's own route bookkeeping
        // are keyed by the route resolved here: the head's for a run, so a
        // run acts on its head's tabs and its claims outlive the run's route.
        // Cancellation and consent liveness stay on the inbound route.
        let browser_route = match codemode::user_browser_route(planes, channel, epoch) {
            Ok(route) => route,
            Err(refusal) => {
                return send_route_error(
                    writer,
                    ver,
                    channel,
                    epoch,
                    corr,
                    refusal.code(),
                    refusal.message(),
                )
                .await
            }
        };
        // Only a reusable picture with page proof gets a model-facing handle.
        let mut result = user_browser::serve(
            &planes.chrome_services(),
            &accepted_facts,
            writer,
            (channel, epoch, corr),
            browser_route,
            action,
            arguments,
        )
        .await;
        let _ = grant_enforcement::reply_release::mark_page();
        image_handles::mint_reply(
            planes,
            &accepted_facts,
            private_content::ReplyPlane::PersonBrowser,
            &mut result,
        );
        if should_say_no_handle(&result) {
            tool_result::image_handle_note(NO_HANDLE_NOTE.to_owned());
        }
        if planes.routes.get(channel, epoch).is_none() {
            return Ok(());
        }
        let returned_tab = action == "release_tab" && result["outcome"] == "ok";
        let reply = private_content::send_reply(
            planes,
            &accepted_facts,
            private_content::ReplyPlane::PersonBrowser,
            writer,
            (ver, channel, epoch, corr),
            result,
        );
        return if returned_tab {
            tool_result::RETURNED_BROWSER_TAB.scope((), reply).await
        } else {
            reply.await
        };
    }
    let dispatch = match translated.as_ref() {
        Some(dispatch) => plane::PlaneDispatch::Flat(dispatch),
        None => plane::PlaneDispatch::Legacy { name, arguments },
    };
    use plane::{PlaneCall, SeamOutcome};
    let reply = Box::pin(
        PlaneCall::direct(planes, &accepted_facts, (channel, epoch, corr), call).dispatch(dispatch),
    )
    .await;
    match reply.outcome {
        SeamOutcome::Reply {
            mut value,
            plane: Some(plane),
        } => {
            image_handles::mint_reply(planes, &accepted_facts, plane, &mut value);
            if matches!(plane, private_content::ReplyPlane::OwnBrowser)
                && should_say_no_handle(&value)
            {
                tool_result::image_handle_note(NO_HANDLE_NOTE.to_owned());
            }
            private_content::send_reply(
                planes,
                &accepted_facts,
                plane,
                writer,
                (ver, channel, epoch, corr),
                value,
            )
            .await
        }
        SeamOutcome::Reply { value, plane: None } => {
            send_tool_response(writer, ver, channel, epoch, corr, value).await
        }
        SeamOutcome::RouteError(error) => {
            send_route_error(
                writer,
                ver,
                channel,
                epoch,
                corr,
                &error.code,
                &error.message,
            )
            .await
        }
        SeamOutcome::Suppressed => Ok(()),
        SeamOutcome::GuardRefused(_) | SeamOutcome::OutOfReach => {
            unreachable!("direct dispatch has no invocation guard")
        }
    }
}

tokio::task_local! {
    pub(super) static BROWSER_CONSENT_PARK_LIMIT: Duration;
}

/// Exercise the production dispatch with a shorter inline wait, without changing
/// the lifetime of the question that must still accept a late answer.
#[doc(hidden)]
pub async fn handle_browser_consent_deadline_for_test(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    planes: &Planes,
    deadline: Duration,
) -> Result<(), ModuleError> {
    BROWSER_CONSENT_PARK_LIMIT
        .scope(deadline, async {
            handle_frame(frame, writer, planes).await.map(|_| ())
        })
        .await
}

/// Ask only after dispatch has returned its refusal and released its conversation
/// lane and session operation guard. The outer call queue preserves browser
/// order during consent without holding CDP access.
pub(super) async fn serve_browser_with_consent(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    conversation_key: &str,
    request: (u16, u32, u64),
    capability: browser::BrowserCapability,
    arguments: &Value,
    park_limit: Duration,
) -> Result<Value, cerebellum_computer::platform::vocabulary::CapabilityResultValidationError> {
    let (what, detail) = browser::activity::action_label(capability);
    browser::activity::record(
        &planes.activity,
        &facts.identity,
        facts.flow_id.as_deref(),
        what,
        detail,
        async {
            let mut reply = Box::pin(serve_browser_with_consent_inner(
                planes,
                facts,
                conversation_key,
                request,
                capability,
                arguments,
                park_limit,
            ))
            .await?;
            if let Some(store) = planes.management.websites.unified_agent_grants() {
                crate::permission_cards::apply_pending_grant_recovery_remedy(&mut reply, store);
            }
            Ok(reply)
        },
    )
    .await
}

async fn serve_browser_with_consent_inner(
    planes: &Planes,
    facts: &AcceptedBindFacts,
    conversation_key: &str,
    request: (u16, u32, u64),
    capability: browser::BrowserCapability,
    arguments: &Value,
    park_limit: Duration,
) -> Result<Value, cerebellum_computer::platform::vocabulary::CapabilityResultValidationError> {
    let attempt = || {
        authorization::with_flow(
            facts.flow_id.is_some(),
            authorization::with_standing_caller(
                standing_caller(facts),
                browser::with_grant_reply_store(
                    planes.management.websites.unified_agent_grants().cloned(),
                    browser::login_press::with_login_press(
                        browser::login_press::may_press(facts),
                        Box::pin(planes.browser.serve_with_flow(
                            &facts.identity,
                            facts.flow_id.as_deref(),
                            capability,
                            arguments,
                        )),
                    ),
                ),
            ),
        )
    };
    use crate::grant_revokes::BrowserWait;
    let (reply, gated) = crate::grant_revokes::BROWSER_GRANT_GATED
        .scope(std::cell::Cell::new(BrowserWait::Ready), async {
            let reply = attempt().await;
            (
                reply,
                crate::grant_revokes::BROWSER_GRANT_GATED.with(std::cell::Cell::get),
            )
        })
        .await;
    let mut reply = reply?;
    if gated != BrowserWait::Ready
        && reply.pointer("/detail/grant_request").is_some()
        && browser_held::can_resume(arguments)
        && capability.name() != "browser.click_point"
        && !browser_held::resuming()
    {
        let grants = planes.management.agent_grants();
        grants.wait_for_browser_permissions(gated).await;
        if grants.revoke_drain.ready() {
            reply = attempt().await?;
        }
    }
    let Some(scope) = reply.pointer("/detail/grant_request") else {
        return Ok(reply);
    };
    if browser_held::resuming() {
        return Ok(reply);
    }
    if codemode::legacy_run(facts) {
        reply["outcome"] = json!("consent_unavailable");
        reply["detail"]["reason"] = json!("agent_run");
        reply["remedy"] = agent_run_consent_refusal()["remedy"].clone();
        return planes.browser.finish_reply(capability.name(), reply);
    }
    if facts.flow_id.is_some() {
        let detail = crate::website_grants::browser_missing_grant(
            scope["origins"][0].as_str().expect("grant request origin"),
            scope["severity_tier"].as_u64().expect("grant request tier"),
        );
        reply["outcome"] = json!("consent_unavailable");
        reply["detail"] = detail;
        reply["remedy"] =
            json!("an unattended flow cannot ask a person; configure its owner's standing grant");
        return planes.browser.finish_reply(capability.name(), reply);
    }
    let Some(cancel) = planes.cancellations.get(request) else {
        return Ok(reply);
    };
    let origins = scope["origins"].as_array().and_then(|values| {
        values
            .iter()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    });
    let hazards = scope["hazards"].as_array().and_then(|values| {
        values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .and_then(authorization::HazardClass::from_wire)
            })
            .collect::<Option<Vec<_>>>()
    });
    let tier = scope["severity_tier"]
        .as_u64()
        .and_then(|tier| u8::try_from(tier).ok());
    let (Some(origins), Some(hazards), Some(tier)) = (origins, hazards, tier) else {
        return Ok(reply);
    };
    let invocation = crate::grant_enforcement::current_invocation();
    if let Some(guard) = &invocation {
        if capability != browser::BrowserCapability::Navigate {
            if let Err(refusal) = planes
                .browser
                .check_live_site(&facts.identity, guard, false)
                .await
            {
                cerebellum_permissions::ability_grants::invocation::commit::current()
                    .record_before_input(refusal);
                return Ok(reply);
            }
        }
        // A navigation can request consent for a redirected document, not
        // just the URL the guest supplied. Never ask about an unpicked site.
        for origin in &origins {
            if let Err(refusal) = guard.check_origin(Some(origin)) {
                cerebellum_permissions::ability_grants::invocation::commit::current()
                    .record_before_input(refusal);
                return Ok(reply);
            }
        }
    }
    let detached = codemode::active() || (invocation.is_some() && codemode::program());
    let Ok((mut pending, Some(question))) = planes
        .management
        .websites
        .open_in_call_browser_grant(facts, origins, hazards, Some(tier))
        .await
    else {
        return Ok(reply);
    };
    let mut question = crate::management::Question::from(question);
    if let Err(error) = question.bind_for_website_approval(facts) {
        error.apply_to_reply(
            &mut reply,
            planes
                .management
                .websites
                .unified_agent_grants()
                .map(Arc::as_ref),
        );
        return planes.browser.finish_reply(capability.name(), reply);
    }
    use cingulate_client::desk::{Ending, InCall, LetGo};
    let live = match browser_consent::live_for_conversation(
        facts,
        &planes.routes,
        request.0,
        request.1,
        conversation_key,
    ) {
        Ok(live) => live,
        Err(ending) => {
            browser_consent::settle_failed(
                &planes.management,
                cingulate_client::card::CardKind::WebsiteAccessInCall,
                &question,
                &ending,
            );
            browser_consent::in_call_refusal(&mut reply, &ending);
            return planes.browser.finish_reply(capability.name(), reply);
        }
    };
    let mut session = match planes.consent.session(&live).await {
        Ok(session) => session,
        Err(error) => {
            let ending = Ending::of_refusal(&error);
            browser_consent::settle_failed(
                &planes.management,
                cingulate_client::card::CardKind::WebsiteAccessInCall,
                &question,
                &ending,
            );
            browser_consent::in_call_refusal(&mut reply, &ending);
            return planes.browser.finish_reply(capability.name(), reply);
        }
    };
    let approvals = planes.approval_settings();
    let timing = browser_consent::WebsiteTiming::InCall;
    let raised = async {
        let reach = planes
            .management
            .decide_website_reach(&mut question, session.features());
        Box::pin(reach).await;
        planes
            .management
            .freeze_browser_offer(&mut question, &session, timing, approvals)?;
        browser_consent::raise(
            &planes.management,
            &planes.consent,
            &live,
            &mut session,
            timing,
            &question,
            detached,
            approvals.device_check,
        )
        .await
    }
    .await;
    let (id, completion) = match raised {
        Ok(raised) => raised,
        Err(ending) => {
            browser_consent::settle_failed(
                &planes.management,
                cingulate_client::card::CardKind::WebsiteAccessInCall,
                &question,
                &ending,
            );
            browser_consent::in_call_refusal(&mut reply, &ending);
            return planes.browser.finish_reply(capability.name(), reply);
        }
    };
    question.note_pending(&id, &mut pending);
    if detached {
        pending["context"] = reply["context"].clone();
        return planes.browser.finish_reply(capability.name(), pending);
    }
    let mut drain = planes.drain_signal.subscribe();
    let mut draining = false;
    let invocation_ended = async {
        match &invocation {
            Some(guard) => {
                guard.wait_for_refusal().await;
            }
            None => std::future::pending().await,
        }
    };
    let cancelled = async {
        tokio::select! {
            biased;
            _ = drain.wait_for(|value| *value) => { draining = true; LetGo::Stopping },
            _ = cancel.cancelled() => if planes.routes.get(request.0, request.1).is_some() && planes.routes.carries_conversation(conversation_key) { LetGo::Detach } else { LetGo::Withdraw },
            _ = invocation_ended => if planes.routes.get(request.0, request.1).is_some() && planes.routes.carries_conversation(conversation_key) { LetGo::Detach } else { LetGo::Withdraw },
        }
    };
    let guard = call_context::ROUTE_GUARD.try_with(Arc::clone).ok();
    let parked = guard.as_ref().map(|guard| guard.park_on_consent());
    let (ending, settled) =
        browser_consent::park(planes, &mut session, &id, completion, park_limit, cancelled).await;
    drop(parked);
    match ending {
        InCall::Settled(_)
            if matches!(
                settled,
                crate::website_grants::BrowserGrantSettlement::Granted(_)
            ) =>
        {
            if let Some(guard) = &invocation {
                if capability != browser::BrowserCapability::Navigate {
                    if let Err(refusal) = planes
                        .browser
                        .check_live_site(&facts.identity, guard, false)
                        .await
                    {
                        cerebellum_permissions::ability_grants::invocation::commit::current()
                            .record_before_input(refusal);
                        return Ok(reply);
                    }
                }
            }
            if !browser_held::can_resume(arguments) || capability.name() == "browser.click_point" {
                return Ok(
                    json!({"outcome":"not_started", "detail":{"consent":"approved","ask_id":id}, "remedy":"Approved; call again to run it."}),
                );
            }
            if let Some(terminal) = TerminalArbiter::current() {
                terminal.track_consent(Arc::clone(&planes.consent), &id);
            }
            crate::grant_revokes::IN_CALL_ANSWER
                .scope(id, attempt())
                .await
        }
        InCall::Pending { .. } => {
            pending["context"] = reply["context"].clone();
            planes.browser.finish_reply(capability.name(), pending)
        }
        InCall::Cancelled if !draining => {
            // Stopping the call did not deny permission. Discard the original
            // grant refusal and its ask-again advice so a stopped turn cannot
            // start another consent loop.
            planes.browser.finish_reply(
                capability.name(),
                json!({
                    "outcome": "cancelled", "context": reply["context"],
                }),
            )
        }
        ending => {
            let decision = match &ending {
                InCall::Settled(_)
                    if settled == crate::website_grants::BrowserGrantSettlement::RemovedSince =>
                {
                    "removed_since_asked"
                }
                InCall::Settled(ending) => {
                    if matches!(
                        settled,
                        crate::website_grants::BrowserGrantSettlement::NotRecorded { .. }
                            | crate::website_grants::BrowserGrantSettlement::UnknownAsk
                    ) || matches!(ending, Ending::Granted { .. })
                    {
                        "unavailable"
                    } else {
                        in_call_grant_decision(ending)
                    }
                }
                InCall::Cancelled if draining => "module_draining",
                InCall::Cancelled => "cancelled",
                InCall::RouteClosed => "route_closed",
                InCall::LeftToProgram(ending) => in_call_grant_decision(ending),
                InCall::Pending { .. } => unreachable!(),
            };
            reply["detail"]["decision"] = json!(decision);
            apply_in_call_grant_remedy(
                &mut reply,
                decision,
                &settled,
                planes.management.agent_grants(),
            );
            planes.browser.finish_reply(capability.name(), reply)
        }
    }
}

/// Use the caller's accepted agent and session scope to resolve its holder.
/// For a flow, only an admitted stamp with `delegates` true identifies the
/// owner's head-agent row; a raw `agent_id` attribute is not authority.
pub(super) fn standing_caller(facts: &AcceptedBindFacts) -> Option<authorization::StandingCaller> {
    permission_scope::authorizing_holder(facts)
        .map(|holder| authorization::StandingCaller { holder })
}

/// The `detail.decision` a browser action held open on a grant question
/// reports when the question ended without an allowing answer.
///
/// Each ending keeps its own word because each calls for a different next
/// step; reporting a question nobody was shown the same way as one a person
/// ignored would send the caller to wait for an answer that cannot come.
pub(super) fn in_call_grant_decision(ending: &cingulate_client::desk::Ending) -> &'static str {
    browser_consent::word(ending, crate::website_grants::BROWSER_GRANT_DECLINE)
}

/// Apply the reply advice for a finished in-call grant question. A fenced
/// store takes priority over every ending; otherwise the decision selects its
/// corresponding advice.
pub(crate) fn apply_in_call_grant_remedy(
    reply: &mut Value,
    decision: &str,
    _settled: &crate::website_grants::BrowserGrantSettlement,
    store: &crate::agent_grants::AgentGrants,
) {
    if crate::permission_cards::apply_pending_grant_recovery_remedy(reply, store) {
        return;
    }
    if let Some(remedy) = in_call_grant_remedy(decision) {
        reply["remedy"] = json!(remedy);
    }
}

/// What the caller should do after each [`in_call_grant_decision`]. It replaces
/// the remedy the `authorization_denied` refusal already carries (open the
/// grant and retry), which is right only for a question a person might still
/// answer. Caller cancellation returns a separate `cancelled` result with no
/// grant remedy. `None` keeps the original remedy for other stop conditions.
pub(super) fn in_call_grant_remedy(decision: &str) -> Option<&'static str> {
    match decision {
        "declined" => Some("the person declined this grant; ask again only if they change their mind"),
        "no_answer" => Some("the person was asked but did not answer in time; retry this action when they are available"),
        "not_put_to_anyone" => Some("the question was shown to no one, and repeating this action puts it to no one either until the caller's consent route can put it to a person"),
        "undeliverable" => Some("the question could not be sent; retry once, and if it fails again the module needs attention"),
        "unrecognized_answer" => Some("the answer was not one this question offered; retry this action to ask again"),
        "removed_since_asked" => Some("The person revoked a permission for this site after this question was asked, so this answer doesn't count. Retry the action to ask again."),
        _ => None,
    }
}

pub(super) async fn handle_browser_control(
    name: &str,
    arguments: &Value,
    accepted: &AcceptedBindFacts,
    planes: &Planes,
) -> Value {
    let clock = planes.lease_clock.as_ref();
    match name {
        browser_session::BROWSER_STATUS => {
            if let Some(invalid) = browser_session::validate_empty_object(arguments) {
                return invalid;
            }
            planes.sessions.status(
                &accepted.identity.conversation_key,
                clock,
                std::time::SystemTime::now(),
            )
        }
        browser_session::BROWSER_CLOSE => {
            let browser_session_id = match browser_session::validate_close(arguments) {
                Ok(id) => id,
                Err(invalid) => return invalid,
            };
            let Some(config) = planes.browser_config.as_ref() else {
                return json!({"outcome":"browser_session_not_found"});
            };
            let sessions = planes.sessions.clone();
            let route = accepted.identity.conversation_key.clone();
            let browser_session_id = browser_session_id.to_owned();
            let config = config.clone();
            let result = match on_call_blocking_pool(move || {
                sessions.close(&route, &browser_session_id, &config)
            })
            .await
            {
                Ok(result) => result,
                Err(_) => return json!({"outcome":"internal_failure"}),
            };
            if let Some(id) = result["browser_session_id"]
                .as_str()
                .filter(|_| result["outcome"] == "closed")
            {
                planes
                    .browser
                    .end_session_context(&accepted.identity.conversation_key, id)
                    .await;
            }
            result
        }
        browser_session::BROWSER_LAUNCH => {
            if let Some(invalid) = browser_session::validate_empty_object(arguments) {
                return invalid;
            }
            // An admitted route can still carry an empty agent project ID, and
            // login import relaunches bypass the usual tool-call admission check.
            // Refuse before allocating a browser or opening profile storage.
            if accepted.identity.agent_project_id.is_empty() {
                let refusal =
                    cerebellum_core::identity::ControlOperationRefusal::AgentProjectIdUnattested;
                return json!({
                    "outcome": "authorization_denied",
                    "reason": refusal.reason_code(),
                    "remedy": accepted.control_refusal_remedy(refusal),
                });
            }
            if accepted.identity.profile_disposition == ProfileDisposition::None {
                return json!({"outcome": "no_profile", "profile_disposition": "none"});
            }
            let Some(config) = planes.browser_config.as_ref() else {
                return browser_launch_prerequisite(
                    &planes.browser_choice,
                    planes.runtime_browser.as_ref(),
                )
                .unwrap_or_else(|| json!({"outcome":"internal_failure"}));
            };
            let browser_session_id = match planes.sessions.acquire_launch_slot_for_profile(
                &accepted.identity.conversation_key,
                (accepted.identity.profile_disposition == ProfileDisposition::Durable)
                    .then_some(accepted.identity.agent_project_id.as_str()),
            ) {
                browser_session::LaunchSlot::Occupied { browser_session_id } => {
                    return json!({
                        "outcome": "browser_session_exists",
                        "browser_session_id": browser_session_id,
                    })
                }
                browser_session::LaunchSlot::Acquired { browser_session_id } => browser_session_id,
                browser_session::LaunchSlot::Refused(refusal) => return refusal,
            };
            let _slot = planes
                .sessions
                .guard_launch_attempt(&accepted.identity.conversation_key, &browser_session_id);
            // Asked only once the session holds its slot: a deletion of this
            // Fonso then either refuses the launch here or finds it and waits.
            if !planes
                .deleted_fonsos
                .admit_launch(&planes.sessions, &accepted.identity)
            {
                return json!({"outcome": "no_profile", "profile_disposition": "none"});
            }
            if let Some(refusal) =
                browser_launch_prerequisite(&planes.browser_choice, planes.runtime_browser.as_ref())
            {
                return refusal;
            }
            let Some(service) = planes.launch_service.clone() else {
                return no_launch_service_refusal(&planes.browser_choice, config);
            };
            start_browser_launch(planes, accepted, config, &browser_session_id, service)
                .await
                .unwrap_or_else(|_| json!({"outcome":"internal_failure"}))
        }
        _ => json!({"outcome": "internal_failure"}),
    }
}

fn start_browser_launch(
    planes: &Planes,
    accepted: &AcceptedBindFacts,
    config: &BrowserConfig,
    session_id: &str,
    service: Arc<dyn browser_session::BrowserSessionLauncher>,
) -> tokio::task::JoinHandle<Value> {
    let invocation = crate::grant_enforcement::current_invocation();
    let identity = accepted.identity.clone();
    let accepted = accepted.clone();
    let config = config.clone();
    let worker_config = config.clone();
    let id = session_id.to_owned();
    let session_id = id.clone();
    let planes = planes.clone();
    let launch = tokio::task::spawn_blocking(move || {
        let holder = accepted
            .flow_id
            .as_ref()
            .map_or_else(cortexkit_resource_busy::Holder::head, |flow_id| {
                cortexkit_resource_busy::Holder::flow(flow_id.clone())
            });
        profile_custody::with_lease_holder(holder, || {
            service.launch_cancellable(&accepted, &id, &|| {
                invocation
                    .as_ref()
                    .is_some_and(|guard| guard.check().is_err())
            })
        })
        .map(|browser| browser_session::PendingBrowser::new(browser, &worker_config))
    });
    // Dropping the caller releases its provisional slot, not responsibility
    // for the process the blocking launcher may still return.
    tokio::spawn(async move {
        match launch
            .await
            .unwrap_or_else(|_| Err(json!({"outcome":"internal_failure"})))
        {
            Ok(browser) => {
                publish_browser_launch(&planes, &identity, &config, &session_id, browser).await
            }
            Err(outcome) => {
                planes
                    .sessions
                    .abandon_launch_attempt(&identity.conversation_key, &session_id);
                outcome
            }
        }
    })
}

async fn publish_browser_launch(
    planes: &Planes,
    identity: &cerebellum_core::identity::RouteIdentity,
    config: &BrowserConfig,
    session_id: &str,
    mut browser: browser_session::PendingBrowser,
) -> Value {
    let executable_identity_checkpoints = browser.executable_identity_checkpoints;
    let key = &identity.conversation_key;
    let clock = planes.lease_clock.as_ref();
    let established = planes
        .browser
        .publish_session_context(identity.clone(), session_id, || {
            browser.establish(&planes.sessions, identity, session_id, config, clock)
        })
        .await;
    let (id, lease, cancelled) = match established {
        Ok(ready) => ready,
        Err(()) => {
            let refusal = browser.reap().await;
            planes.sessions.abandon_launch_attempt(key, session_id);
            return refusal;
        }
    };
    if cancelled {
        let sessions = planes.sessions.clone();
        let route_key = key.clone();
        let cancelled_id = id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            sessions.wait_for_retirement(&route_key, Some(&cancelled_id));
        })
        .await;
        planes.browser.end_session_context(key, session_id).await;
        return json!({"outcome": "launch_cancelled", "browser_session_id": id});
    }
    json!({
        "outcome": "launched",
        "browser_session_id": id,
        "profile_disposition": identity.profile_disposition.as_str(),
        "executable_identity_checkpoints": executable_identity_checkpoints,
        "lease": lease.as_json(clock, std::time::SystemTime::now()),
    })
}

pub(super) fn flow_consent_refusal(reason: &str) -> Value {
    json!({"outcome": "consent_unavailable", "detail": {"reason": reason},
        "remedy": "This runs without a person, so nobody can be asked. Stop here and report which permission is missing, so that the person can give it beforehand."})
}

pub(super) fn agent_run_consent_refusal() -> Value {
    json!({"outcome":"consent_unavailable", "reason":"agent_run", "detail":{"reason":"agent_run"},
        "remedy":"This run can't ask the person. Stop here and report which permission is missing, so that the person can give it beforehand."})
}

pub(super) use crate::runtime::replies::{flow_parent_refusal, session_flow_refusal};
pub(crate) mod ability_calls;
#[cfg(any(test, ability_package_host_reviewed))]
pub(crate) mod inner;
pub(crate) mod plane;
