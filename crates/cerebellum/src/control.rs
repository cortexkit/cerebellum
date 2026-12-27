use super::*;
use crate::health_sentences::{Report, Sentence};
use subc_protocol::{call_mode::CallMode, RouteTarget};

/// Accepted bind facts retained for the lifetime of a route.
///
/// This is an in-memory route table, not a profile registry or storage layer.
/// It lets data-plane frames inherit the identity and effective scope that the
/// daemon accepted on `route.bind`.
#[derive(Clone, Default)]
pub struct RouteBindings {
    pub(super) inner: Arc<RwLock<HashMap<(u16, u32), AcceptedBindFacts>>>,
    pub(super) removed: Arc<tokio::sync::Notify>,
    /// When each bound route's bind was accepted, as a sequence number that
    /// only grows. Re-recording an already-bound route's facts keeps its
    /// place. Writers lock `inner` before this; `bind_sequence` locks this
    /// alone or while `inner` is held, never the other way round.
    pub(super) bind_order: Arc<std::sync::Mutex<BindOrder>>,
    pub(super) display: Arc<tool_display::Records>,
}

#[derive(Default)]
pub(super) struct BindOrder {
    next: u64,
    sequence: HashMap<(u16, u32), u64>,
}

impl RouteBindings {
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn insert(&self, channel: u16, epoch: u32, facts: AcceptedBindFacts) {
        if let Ok(mut routes) = self.inner.write() {
            routes.insert((channel, epoch), facts);
            let mut order = self
                .bind_order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let next = order.next;
            if let std::collections::hash_map::Entry::Vacant(entry) =
                order.sequence.entry((channel, epoch))
            {
                entry.insert(next);
                order.next += 1;
            }
        }
    }

    /// The order in which this route's bind was accepted among all routes
    /// bound now or before; lower is older.
    pub(super) fn bind_sequence(&self, channel: u16, epoch: u32) -> Option<u64> {
        self.bind_order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .sequence
            .get(&(channel, epoch))
            .copied()
    }

    pub(super) fn get(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        self.inner
            .read()
            .ok()
            .and_then(|routes| routes.get(&(channel, epoch)).cloned())
    }

    /// Return the facts recorded when this route was bound, unchanged.
    #[doc(hidden)]
    pub fn accepted_bind_for_test(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        self.get(channel, epoch)
    }

    /// Record a route's facts without a control bind, for fixtures that need a
    /// head or run route under an exact scope the control path would have to
    /// mint first.
    #[doc(hidden)]
    pub fn insert_for_test(&self, channel: u16, epoch: u32, facts: AcceptedBindFacts) {
        self.insert(channel, epoch, facts);
    }

    /// Every route's scope stamp, for fixtures that must see what a union
    /// walks.
    #[doc(hidden)]
    pub fn scope_stamps_for_test(&self) -> Vec<subc_protocol::scope::ScopeStamp> {
        self.inner
            .read()
            .unwrap()
            .values()
            .filter_map(|facts| facts.scope.clone())
            .collect()
    }

    pub(super) fn remove(&self, channel: u16, epoch: u32) -> Option<AcceptedBindFacts> {
        let facts = self.inner.write().ok().and_then(|mut routes| {
            self.bind_order
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .sequence
                .remove(&(channel, epoch));
            routes.remove(&(channel, epoch))
        });
        self.removed.notify_waiters();
        facts
    }

    pub(super) async fn closed(&self, channel: u16, epoch: u32) {
        loop {
            let removed = self.removed.notified();
            tokio::pin!(removed);
            // Subscribe before checking so an unbind between the check and the
            // wait cannot leave a detached grant question alive on a dead route.
            removed.as_mut().enable();
            if self.get(channel, epoch).is_none() {
                return;
            }
            removed.await;
        }
    }

    /// Only a route admitted to act in a conversation can keep it alive.
    /// Another caller's bind may carry the same string as an attribution label.
    pub(super) fn carries_conversation(&self, conversation_key: &str) -> bool {
        self.inner.read().ok().is_some_and(|routes| {
            routes.values().any(|facts| {
                facts.admits_session_calls() && facts.identity.conversation_key == conversation_key
            })
        })
    }

    /// Whether any admitted session route was stamped with this scope.
    pub(super) fn carries_scope(&self, key: &scope_watch::ScopeKey) -> bool {
        !self.conversations_under_scope(key).is_empty()
    }

    /// The admitted conversations of the routes stamped with this session scope.
    pub(super) fn conversations_under_scope(
        &self,
        key: &scope_watch::ScopeKey,
    ) -> std::collections::BTreeSet<String> {
        self.inner
            .read()
            .map(|routes| {
                routes
                    .values()
                    .filter(|facts| facts.admits_session_calls())
                    .filter(|facts| facts.scope.as_ref().is_some_and(|stamp| key.names(stamp)))
                    .map(|facts| facts.identity.conversation_key.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Exact head-scope routes whose person-browser state ends with that scope.
    pub(super) fn user_browser_head_routes_under_scope(
        &self,
        key: &scope_watch::ScopeKey,
    ) -> Vec<user_browser_bridge::Route> {
        self.inner
            .read()
            .expect("route bindings lock poisoned")
            .iter()
            .filter(|(_, facts)| facts.admits_session_calls())
            .filter(|(_, facts)| {
                facts.scope.as_ref().is_some_and(|stamp| {
                    stamp.kind == subc_protocol::scope::ScopeKind::Head && key.names(stamp)
                })
            })
            .map(|(&(channel, epoch), _)| user_browser_bridge::Route { channel, epoch })
            .collect()
    }
}

pub(super) async fn handle_control_request(
    frame: Frame,
    writer: &mpsc::Sender<Frame>,
    health_state: &Arc<HealthState>,
    route_bindings: &Arc<RouteBindings>,
    planes: Option<&Planes>,
) -> Result<(), ModuleError> {
    let request = match serde_json::from_slice::<ModuleControlRequest>(&frame.body) {
        Ok(request) => request,
        // A control body this build does not recognise is answered on the
        // control channel and the loop goes on. Propagating the parse error
        // would end `module_loop`, which turns every future daemon-side
        // control op (a drain notice, for one) into an instant module exit,
        // the opposite of what an advisory notice asks for.
        Err(error) => {
            let frame = build_error_frame(
                frame.header.ver,
                0,
                0,
                frame.header.corr,
                "unknown_control_op",
                &format!("cerebellum does not recognise this control request: {error}"),
            )
            .map_err(|e| ModuleError::Message(e.to_string()))?;
            return send(writer, frame).await;
        }
    };
    let response_body = match request {
        ModuleControlRequest::RouteBind {
            route_channel,
            epoch,
            principal,
            identity,
            admission_facts,
            consumer_capabilities,
            target,
            scope,
            // Cerebellum declares no versioned roles today.
            role_versions,
            call_mode,
        } => {
            use cerebellum_core::identity::{PairedBind, PAIRED_DEVICE_CARRIER};
            if scope.is_none() && wire::automations_discovery::is_basal(principal.as_ref()) {
                if !matches!(&target, RouteTarget::ToolProvider { module_id } if module_id == "cerebellum")
                    || !matches!(call_mode, None | Some(CallMode::Classic))
                    || !admission_facts.as_ref().is_none_or(|facts| {
                        facts.as_object().is_some_and(serde_json::Map::is_empty)
                    })
                    || role_versions.is_some()
                    || consumer_capabilities.is_some()
                {
                    return send_principal_denied(
                        writer,
                        frame.header.ver,
                        frame.header.corr,
                        &principal,
                    )
                    .await;
                }
                // Install-time discovery has no conversation authority. Only the
                // daemon's principal and target matter; bind identity is attribution.
                let facts = AcceptedBindFacts::from_bind(&identity, principal, None, None, &target);
                route_bindings.insert(route_channel, epoch, facts);
                return send_control_response(
                    &frame,
                    writer,
                    ModuleControlResponse::RouteBindAck {},
                )
                .await;
            }
            let surface = RouteSurface::from_target(&target);
            // Only paired management routes distinguish an absent stamp from
            // an unreadable one. Keep the extra check off ordinary tool binds.
            let peer = if surface == RouteSurface::Management
                && matches!(&principal, Some(subc_protocol::Principal::Reserved { module_id })
                    if module_id == PAIRED_DEVICE_CARRIER)
            {
                PairedBind::peer_stamps(&frame.body)
            } else {
                serde_json::from_slice::<subc_protocol::peer::RouteBindPeer>(&frame.body).ok()
            };
            let paired = if surface == RouteSurface::Management {
                PairedBind::classify(&principal, &identity, peer.as_ref(), scope.as_ref())
            } else {
                PairedBind::NotPaired
            };
            if paired == PairedBind::Refused {
                return send_principal_denied(
                    writer,
                    frame.header.ver,
                    frame.header.corr,
                    &principal,
                )
                .await;
            }
            let catalog_consumer = surface == RouteSurface::CatalogConsumer;
            if catalog_consumer && !ability_catalog::caller_admitted(principal.as_ref()) {
                let error = ability_catalog::caller_forbidden();
                return send_route_error(
                    writer,
                    frame.header.ver,
                    0,
                    0,
                    frame.header.corr,
                    &error.code,
                    &error.message,
                )
                .await;
            }
            let runner_head = if surface == RouteSurface::Tools
                && principal
                    .as_ref()
                    .is_some_and(cerebellum_core::principal::is_session_runner)
            {
                if scope
                    .as_ref()
                    .is_some_and(|stamp| stamp.kind == subc_protocol::scope::ScopeKind::Worker)
                {
                    return send_route_error(
                        writer,
                        frame.header.ver,
                        0,
                        0,
                        frame.header.corr,
                        SESSION_CALLER_NOT_ADMITTED,
                        "a runner's worker scope is not served browser, computer or ability tools",
                    )
                    .await;
                }
                if !scope.as_ref().is_some_and(|stamp| {
                    cerebellum_core::identity::runner_head_scope_admitted(stamp, &principal)
                }) {
                    return send_principal_denied(
                        writer,
                        frame.header.ver,
                        frame.header.corr,
                        &principal,
                    )
                    .await;
                }
                true
            } else {
                false
            };
            // A flow under a pending, ended or inconsistent parent link binds on
            // no surface. Management serves session reads and narrowing
            // operations, so admitting it there would act under the same
            // unavailable parent that the tool surface refuses. The code matches
            // the refusal a call on such a route gets at dispatch.
            if scope
                .as_ref()
                .is_some_and(cerebellum_core::identity::flow_parent_not_admitted)
            {
                let refusal = crate::codemode::ParentRefusal::NotLinked;
                return send_route_error(
                    writer,
                    frame.header.ver,
                    0,
                    0,
                    frame.header.corr,
                    refusal.code(),
                    refusal.message(),
                )
                .await;
            }
            // Scoped Basal needs verified flow delegation or a resolved codemode head.
            // Cingulate may bind only to
            // this module's management surface, where its calls are limited to
            // permissions.list/revoke before any grant lookup. Neither needs
            // the unrelated powers that first-party membership would confer.
            let trust = trust_for_principal(&principal);
            // First-party binds are admitted without it, and they are the busiest
            // binders, so they must not drive catalog re-reads.
            let view_reader = !trust.is_first_party()
                && !runner_head
                && route_bindings
                    .display
                    .admits_view_reader(principal.as_ref(), &target)
                    .await;
            if matches!(principal, Some(subc_protocol::Principal::Reserved { .. }))
                && scope
                    .as_ref()
                    .is_some_and(|stamp| Some(&stamp.owner) != principal.as_ref())
            {
                let _ = route_bindings.display.declarers().await;
            }
            if private_content::is_broca(&principal)
                && !private_content::bind_admitted(&principal, &target)
                && !runner_head
            {
                return send_principal_denied(
                    writer,
                    frame.header.ver,
                    frame.header.corr,
                    &principal,
                )
                .await;
            }
            let mode = call_mode
                .clone()
                .unwrap_or(subc_protocol::call_mode::CallMode::Classic);
            let run_candidate = scope.as_ref().is_some_and(|stamp| {
                cerebellum_core::identity::codemode_carrier_candidate(stamp, &principal, &mode)
            });
            if !trust.is_first_party()
                && !runner_head
                && !run_candidate
                && !scope.as_ref().is_some_and(|stamp| {
                    cerebellum_core::identity::flow_carrier_admitted(stamp, &principal)
                })
                && !permissions::bind_admitted(&principal, &target)
                && !private_content::bind_admitted(&principal, &target)
                && !crate::agent_data::bind_admitted(&principal, &target)
                && !catalog_consumer
                && !management_dispatch::ability_access::bind_admitted(paired, &target)
                && !crate::fleet_permissions::operations::bind_admitted(paired, &target)
                && !view_reader
            {
                return send_principal_denied(
                    writer,
                    frame.header.ver,
                    frame.header.corr,
                    &principal,
                )
                .await;
            }

            // A capability scope stamped where it is no longer read would, if
            // ignored, leave the route with the permissive default scope. Refuse
            // the bind and bind nothing, so the route serves no request at all.
            if let Some(refusal) =
                AcceptedBindFacts::admission_facts_refusal(admission_facts.as_ref()).or_else(|| {
                    AcceptedBindFacts::scope_facts_refusal(
                        &principal,
                        scope.as_ref(),
                        admission_facts.as_ref(),
                        surface,
                    )
                })
            {
                let body = serde_json::to_vec(&subc_protocol::ErrorBody {
                    code: refusal.reason_code().to_string(),
                    message: refusal.message(),
                    detail: Some(refusal.detail()),
                })
                .map_err(ModuleError::Json)?;
                let frame = Frame::build_with_version(
                    frame.header.ver,
                    FrameType::Error,
                    control_flags(),
                    0,
                    0,
                    frame.header.corr,
                    body,
                )
                .map_err(|e| ModuleError::Message(e.to_string()))?;
                return send(writer, frame).await;
            }

            let head = if run_candidate {
                match route_bindings.run_head(scope.as_ref().expect("run candidate has a scope")) {
                    Ok(head) => Some(head),
                    Err(refusal) => {
                        return send_route_error(
                            writer,
                            frame.header.ver,
                            0,
                            0,
                            frame.header.corr,
                            refusal.code(),
                            refusal.message(),
                        )
                        .await
                    }
                }
            } else {
                None
            };
            // Retain only facts from the accepted bind. Data-plane frames inherit
            // these facts by (channel, epoch); request bodies cannot replace them.
            let mut accepted_facts = AcceptedBindFacts::from_bind(
                &identity,
                principal.clone(),
                admission_facts.as_ref(),
                consumer_capabilities.as_deref(),
                &target,
            )
            // An authorized orchestrator scope stamp supplies identity and
            // delegation. Retaining it also lets call records name the scope
            // and lets its owner withdraw calls when the scope is revoked.
            .with_scope(scope);
            if let Some(peer) = peer {
                accepted_facts.operator_app = peer.operator_app;
                accepted_facts.peer_build = peer.peer_build;
            }
            accepted_facts.paired_device = paired.device();
            accepted_facts.record_carrier = paired == PairedBind::RecordCarrier;
            accepted_facts.call_mode =
                call_mode.unwrap_or(subc_protocol::call_mode::CallMode::Classic);
            if let Some(head) = head {
                accepted_facts = accepted_facts.with_codemode_head(&head);
            }
            // Only a fully admitted bind changes who the flow acts for. End
            // the prior conversation before the new route can serve calls.
            if let Some(planes) = planes.filter(|_| accepted_facts.flow_id.is_some()) {
                let stamp = accepted_facts.scope.as_ref().expect("flow has a scope");
                let previous = planes
                    .scopes
                    .note_flow_acting(stamp, &accepted_facts.identity.conversation_key);
                scope_watch::end_conversations_at_bind(planes, &previous).await;
            }
            route_bindings.insert(route_channel, epoch, accepted_facts);
            // Accept the bind — capability scope is checked at dispatch time.
            ModuleControlResponse::RouteBindAck {}
        }
        ModuleControlRequest::HealthCheck {} => health_report(health_state, route_bindings, planes),
    };
    send_control_response(&frame, writer, response_body).await
}

pub(super) fn health_report(
    health_state: &HealthState,
    route_bindings: &RouteBindings,
    planes: Option<&Planes>,
) -> ModuleControlResponse {
    collected_health(health_state, route_bindings, planes).into_response()
}

/// The health report before it's sent, with everything that is wrong for the person. The
/// connection adds what only it knows.
pub(super) fn collected_health(
    health_state: &HealthState,
    route_bindings: &RouteBindings,
    planes: Option<&Planes>,
) -> Report {
    // The health report reads published gauges without waiting on dispatch.
    let mut report = Report::of(health_state);
    add_process_gauges(&mut report);
    if let ModuleControlResponse::HealthCheck {
        metrics: Some(Value::Object(metrics)),
        ..
    } = &mut report.response
    {
        metrics.insert("toolDisplay".into(), route_bindings.display.metrics());
        let (invalid_copy, sweep_failed) = crate::ability_catalog::copy_store::health_counts();
        metrics.insert(
            crate::ability_catalog::copy_store::CopyInvalid::CODE.into(),
            json!(invalid_copy),
        );
        metrics.insert("ability_copy_sweep_failed".into(), json!(sweep_failed));
        crate::ability_catalog::reconcile::add_health_metrics(metrics);
        let catalog = planes.and_then(|planes| planes.catalog.as_deref());
        crate::ability_catalog::marker_watch::add_health_metrics(metrics, catalog);
        if let Some(catalog) = catalog {
            catalog.add_package_health_metrics(metrics);
        }
        crate::ability_runtime::add_health_metrics(metrics);
        crate::tool_result::add_health_metrics(metrics);
        crate::egress::add_health_metrics(metrics);
        metrics.insert(
            "privateContentStore".into(),
            json!(planes.map_or("not_opened", |planes| planes.private_content.health())),
        );
    }
    if let Some(worker) = planes.and_then(|planes| planes.mail_address.as_ref()) {
        if let ModuleControlResponse::HealthCheck {
            metrics: Some(Value::Object(metrics)),
            ..
        } = &mut report.response
        {
            metrics.insert("mailAddressPauses".into(), json!(worker.pauses()));
        }
    }
    if let Some(planes) = planes {
        planes.call_record_workers.annotate_health(&mut report);
        if planes.calls.file_unavailable() {
            let message = "the call records cannot be saved";
            degrade_health(&mut report, message, Some(Sentence::CallsNotSaved));
        }
        if let Some((message, sentence)) = planes.consent.registry_health_message() {
            degrade_health(&mut report, message, Some(sentence));
        }
        // A build without the Mail commands can't remove it. `ck doctor` says so.
        let left = planes.management.email_rules.leftovers.health_message();
        if let Some((message, sentence)) = left.filter(|_| cfg!(mail_reviewed)) {
            degrade_health(&mut report, message, Some(sentence));
        }
        let grants = planes.management.agent_grants();
        let held = grants.revoke_drain.health_message();
        if let Some((message, sentence)) = &held {
            degrade_health(&mut report, message, Some(*sentence));
        }
        // The message about cards often ends with one of these.
        let said = |message: &str| {
            held.as_ref()
                .is_some_and(|(held, _)| held.contains(message))
        };
        for (message, sentence) in grants.fleet.health_messages() {
            if !said(message) {
                degrade_health(&mut report, message, Some(sentence));
            }
        }
        if planes.deleted_fonsos.has_browser_left() {
            let message = crate::deleted_fonso::BROWSER_LEFT_MESSAGE;
            degrade_health(&mut report, message, Some(Sentence::BrowserLeft));
        }
        if let Some(message) = planes.agent_data.released_health_message() {
            degrade_health(&mut report, message, Some(Sentence::MovesUnreadable));
        }
        if let Some(message) = planes.private_content.unreadable_store_health_message() {
            degrade_health(
                &mut report,
                message,
                Some(Sentence::PrivateRecordUnreadable),
            );
        }
        if let Some(message) = planes.user_browser.listener_health_message() {
            degrade_health(&mut report, message, Some(Sentence::ChromeNotListened));
        }
    }
    if let ModuleControlResponse::HealthCheck {
        metrics: Some(Value::Object(metrics)),
        ..
    } = &mut report.response
    {
        let records = metrics
            .get("detachedCallRecordWorkers")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let workers = metrics
            .get("detachedWorkers")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        metrics.insert("detachedWorkers".into(), json!(workers + records));
        if let Some(planes) = planes {
            metrics.insert(
                "consentAnswersUnread".into(),
                json!(planes.consent.unread_answer_count()),
            );
        }
    }
    report
}

/// `reason` is for operators. `sentence` is what the person reads if no other reason matters
/// more. `None` only for something that they don't notice and can do nothing about.
pub(super) fn degrade_health(report: &mut Report, reason: &str, sentence: Option<Sentence>) {
    if let ModuleControlResponse::HealthCheck { status, detail, .. } = &mut report.response {
        use subc_protocol::session::HealthStatus;
        if *status == HealthStatus::Ok {
            *status = HealthStatus::Degraded;
        }
        *detail = Some(match detail.take() {
            Some(existing) => format!("{existing}; {reason}"),
            None => reason.to_owned(),
        });
    }
    if let Some(sentence) = sentence {
        report.show(sentence);
    }
}

pub(super) fn is_health_request(frame: &Frame) -> bool {
    frame.header.channel == 0
        && frame.header.ty == FrameType::Request
        && matches!(
            serde_json::from_slice(&frame.body),
            Ok(ModuleControlRequest::HealthCheck {})
        )
}

pub(super) async fn send_control_response(
    frame: &Frame,
    writer: &mpsc::Sender<Frame>,
    body: ModuleControlResponse,
) -> Result<(), ModuleError> {
    let body = serde_json::to_vec(&body).map_err(ModuleError::Json)?;
    let response = Frame::build_with_version(
        frame.header.ver,
        FrameType::Response,
        control_flags(),
        0,
        0,
        frame.header.corr,
        body,
    )
    .map_err(|e| ModuleError::Message(e.to_string()))?;
    send(writer, response).await
}

/// Send the pinned transport rejection for an ineligible principal.
async fn send_principal_denied(
    writer: &mpsc::Sender<Frame>,
    ver: u8,
    corr: u64,
    principal: &Option<subc_protocol::Principal>,
) -> Result<(), ModuleError> {
    let label = principal_label(principal);
    let frame = build_error_frame(
        ver,
        0,
        0,
        corr,
        "principal_denied",
        &format!(
            "cerebellum capabilities are first-party only; principal '{label}' is not eligible"
        ),
    )
    .map_err(|e| ModuleError::Message(e.to_string()))?;
    send(writer, frame).await
}

/// Add the process-wide gauges to a health reply:
///
/// - `crashReportLeftovers: {removed, failed}`, counts of crash-report
///   directories removed or left behind when no session was available to report
///   them. These directories can contain page memory from signed-in sessions;
/// - `privateStateTightenFailures`, the number of state directories or files
///   whose owner-only mode could not be enforced at startup;
/// - `engramCatalogWriteFailures`, the number of startup attempts to write the
///   backup catalog (`engram-catalog.json`) that failed;
/// - `auditReservationCleanupFailures`, unused computer reservations whose Drop
///   cleanup failed to durably close their journal row;
/// - `computerAuditWriterFailures`, writers that stopped accepting new computer
///   reservations because a durable transition or the writer itself failed;
/// - `lateFrontingJournalFailures`, late focus-cleanup records that could not
///   be persisted;
/// - `toolResultEncodingFallbacks`, negotiated replies that could not be encoded
///   or validated and were replaced by the fixed outcome-unknown result;
/// - on Linux, `desktopReaperWaitFailures`, detached desktop child waits that
///   failed, including failures after the launch reply was sent;
/// - on Linux, `x11LateReleaseSeatsKept`, how often an X11 pointer release
///   whose echo came only after the drain that follows it, with nothing else
///   in between, kept the seat's input observer live (the call still
///   reported the release as unknown);
/// - on Windows, `windowsAppLaunchPendingReaps`, rejected app processes whose
///   creation handles are retained because their exit was not confirmed;
/// - on macOS, `previewCaptureRequests` and `previewFramesWritten`, how many
///   capture requests the background-mode preview has made and how many frame
///   lines it has written to the agent-cursor helper since the process
///   started, so an idle preview can be seen to cost nothing;
/// - on macOS, `cursorHelperBinaryUnavailable`, whether the helper's executable
///   could not be captured or verified against the module's startup executable;
/// - on macOS, `previewNoFrameReasons` counts terminal capture or delivery
///   losses by stage; `previewCaptureWaitTimeouts` counts expired waits even
///   if a frame arrives late, and `previewShowEnqueueDrops` counts show or
///   retarget messages that could not be queued for the helper;
/// - on macOS, `cursorHelperStartOutcomes`, `cursorHelperLastStartFailure`,
///   `cursorHelperExitReasons`, `cursorHelperLastWaitStatus`,
///   `cursorHelperReplyReaderDisconnects`, and `cursorHelperPid` distinguish
///   an unavailable helper from a refused capture or failed frame write;
/// - `turnEndedReceived`, `turnEndedRefused`, and `turnEndedMatchedBadge`, the
///   process-lifetime counts for the quiet `session.turn_ended` adapter, plus
///   `turnEndedLastAtMs`, its last admitted event timestamp or `null`;
/// - on macOS, the live turn-hint subscription's process-lifetime counts:
///   `turnHintSubscriptionsOpened`, `turnHintOpenFailures`,
///   `turnHintSubscriptionsClosed`, `turnHintNoticesReceived` and
///   `turnHintBadgesEnded`, plus `turnHintActiveBadges` (visible cursor badges
///   or previews), `turnHintSubscriptionOpen`, and `turnHintLastOpenFailureReason`
///   (`timeout`, `unavailable`, or `null` before the first failure);
///   `turnHintBrocaEventsReceived`, `turnHintBrocaMissingSession`, and
///   `turnHintBrocaEventsMatched` count Broca run events, events without a plain
///   session header, and end events that hid at least one badge or preview;
/// - `userBrowserConnections` and `userBrowserDisconnects`, how many Chrome
///   extension native-host connections were accepted (after the host's hello
///   was verified) and how many of them ended; `userBrowserConnectedAtMs` and
///   `userBrowserDisconnectedAtMs`, the wall-clock milliseconds of the latest
///   of each or `null`; and `userBrowserLastDisconnectReason`, one word from
///   [`user_browser_bridge::DISCONNECT_REASONS`] for the latest end or `null`;
/// - `userBrowserClaimReleases`, how many Goodbyes to the extension released a
///   tab claim, `userBrowserClaimReleasedAtMs`, the wall-clock milliseconds of
///   the latest or `null`, and `userBrowserLastClaimReleaseReason`, one word
///   from [`user_browser_bridge::CLAIM_RELEASE_REASONS`] or `null`;
/// - `sigtermListener`, whether SIGTERM will run the module's teardown or
///   just end the process (see [`sigterm_listener_state`]);
/// - `computerGrantStore`, whether the operator's "always allow" app grants are
///   in force, or withheld because their store could not be read;
/// - on Unix, `profileRegistryUnlockFailures`, how often the kernel refused
///   to unlock the browser profile registry slot since this process started;
/// - `openAppLaunchHistory`, whether optional timing history is available or
///   launches are using default waits after a read or write failure;
/// - `hardwareInputObserver`, whether the
///   timestamp-only hardware observer is running and how often it re-enabled
///   its macOS event tap. On Windows, `untagged_mouse_echo_count` counts the
///   no-op heartbeat echoes accepted without our mouse tag since process start.
///   Reading health never starts an observer.
/// - `frontingLockHeldForUnsettledRelease`, how many fronting locks are kept
///   because a held key's release had not settled when its call replied
///   (`count`), and since when the oldest has been held (`oldest_since_ms`,
///   wall-clock milliseconds, or `null`). Such a lock has no time bound: it
///   is released only when that release settles, so a nonzero count that
///   stays is a stuck release, and no app is brought forward meanwhile.
///   `total` counts replies sent before release settled since process start;
/// - `frontingRestoreForgone`, restore obligations closed as forgone after
///   a front was attempted, since process start. This includes a late watch
///   that could not start or unwound before deciding;
/// - `frontingRestoreInProgress`, owner restore decisions in progress (`count`)
///   and the age of the oldest (`oldest_age_ms`, or `null`). A stuck native
///   call can keep other fronts from taking the lock;
/// - on Windows with the agent browser built in, the launch counts that show
///   the weaker Chrome install guarantee is in force (see
///   `windows_launch::writability::insert_health_metrics`):
///   `browserInstallWritableLaunches`, `browserInstallWritabilityUnknownLaunches`
///   and `browserMachineInstallBypassedLaunches`;
/// - `browserTeardownUnseenJobProcesses`, the Windows count of processes admitted
///   during completed browser teardowns but never retained for an exit wait;
/// - `browserStrandedCaptureRecords`, the number of pending Windows capture
///   records in the last published startup recovery whose recorded profile path
///   could not be matched to the checked capture root;
/// - `pictureReadsPastLifetime`, fronted picture reads that outlived their
///   lifetime (`PICTURE_READ_LIFETIME_MS`) and had their fronting lock
///   released as for a timed-out read: how many have still not returned
///   (`still_running`) and how many there have been since the module
///   started (`total`);
/// - `windowImageWithholding`, stale-cover refusals by stage and prepare error
///   kind since module start. Missing keys are zero.
///
/// The bus connection tracker can degrade health. When the agent-cursor helper
/// has a PID, health checks its OS process-start time without querying the helper.
fn add_process_gauges(report: &mut Report) {
    let (grant_store_health, grant_store_detail) =
        computer_grants::durable_grant_store_health_report();
    if let ModuleControlResponse::HealthCheck {
        metrics: Some(serde_json::Value::Object(metrics)),
        ..
    } = &mut report.response
    {
        let counts = browser_crash_reports::leftover_counts();
        crate::browser_launch::diagnostics::add_health_metrics(metrics);
        metrics.insert(
            "auditReservationCleanupFailures".into(),
            json!(cerebellum_computer::audit::audit_reservation_cleanup_failures()),
        );
        metrics.insert(
            "computerAuditWriterFailures".into(),
            json!(cerebellum_computer::audit::audit_writer_failures()),
        );
        #[cfg(unix)]
        metrics.insert(
            "profileRegistryUnlockFailures".into(),
            json!(crate::profile::registry_unlock_failures()),
        );
        #[cfg(target_os = "linux")]
        metrics.insert(
            "desktopReaperWaitFailures".into(),
            json!(cerebellum_linux::desktop_reaper_wait_failures()),
        );
        #[cfg(target_os = "linux")]
        metrics.insert(
            "x11LateReleaseSeatsKept".into(),
            json!(cerebellum_computer::platform::linux::input::late_release_seats_kept()),
        );
        #[cfg(windows)]
        metrics.insert(
            "windowsAppLaunchPendingReaps".into(),
            json!(cerebellum_computer::platform::windows::launch::pending_reap_count()),
        );
        #[cfg(all(windows, windows_agent_browser_reviewed))]
        {
            crate::windows_launch::writability::insert_health_metrics(metrics);
            metrics.insert(
                "browserStrandedCaptureRecords".into(),
                json!(crate::browser_launch_service::stranded_capture_records()),
            );
            metrics.insert(
                "browserTeardownUnseenJobProcesses".into(),
                json!(crate::windows_launch::teardown::unseen_job_processes()),
            );
        }
        metrics.insert(
            "windowImageWithholding".into(),
            computer_capability::image_withholding::image_withholding_counts(),
        );
        #[cfg(target_os = "macos")]
        {
            metrics.insert(
                "cursorHelperBinaryUnavailable".into(),
                json!(computer_capability::cursor::helper_binary_unavailable()),
            );
            metrics.insert(
                "cursorAvatarMalformedRows".into(),
                json!(computer_capability::cursor::avatar::malformed_rows()),
            );
            metrics.insert(
                "cursorAvatarReadRefusals".into(),
                json!(computer_capability::cursor::avatar::read_refusals()),
            );
            metrics.insert(
                "previewCaptureRequests".into(),
                json!(computer_capability::preview_capture_requests()),
            );
            metrics.insert(
                "previewFramesWritten".into(),
                json!(computer_capability::preview_frames_written()),
            );
            for report in [
                computer_capability::preview_diagnostics(),
                computer_capability::cursor::helper_health(),
            ] {
                if let serde_json::Value::Object(fields) = report {
                    metrics.extend(fields);
                }
            }
        }
        metrics.insert(
            "privateStateTightenFailures".to_string(),
            serde_json::Value::from(
                PRIVATE_STATE_TIGHTEN_FAILURES.load(std::sync::atomic::Ordering::Relaxed),
            ),
        );
        metrics.insert(
            "engramCatalogWriteFailures".to_string(),
            serde_json::Value::from(
                ENGRAM_CATALOG_WRITE_FAILURES.load(std::sync::atomic::Ordering::Relaxed),
            ),
        );
        metrics.insert(
            "turnEndedReceived".into(),
            json!(TURN_ENDED_RECEIVED.load(std::sync::atomic::Ordering::Relaxed)),
        );
        metrics.insert(
            "turnEndedRefused".into(),
            json!(TURN_ENDED_REFUSED.load(std::sync::atomic::Ordering::Relaxed)),
        );
        metrics.insert(
            "turnEndedMatchedBadge".into(),
            json!(TURN_ENDED_MATCHED_BADGE.load(std::sync::atomic::Ordering::Relaxed)),
        );
        let last_at_ms = if TURN_ENDED_HAS_LAST_AT_MS.load(std::sync::atomic::Ordering::Acquire) {
            json!(TURN_ENDED_LAST_AT_MS.load(std::sync::atomic::Ordering::Relaxed))
        } else {
            Value::Null
        };
        metrics.insert("turnEndedLastAtMs".into(), last_at_ms);
        USER_BROWSER_CONNECTION_GAUGES.insert_into(metrics);
        event_publish::gauges().insert_into(metrics);
        crate::grant_revokes::insert_health(metrics);
        #[cfg(any(target_os = "macos", test))]
        crate::turn_hints::HINT_GAUGES.insert_into(metrics);
        metrics.insert(
            "crashReportLeftovers".to_string(),
            serde_json::json!({"removed": counts.removed, "failed": counts.failed}),
        );
        metrics.insert(
            "sigtermListener".to_string(),
            serde_json::Value::from(sigterm_listener_state()),
        );
        metrics.insert(
            "computerGrantStore".to_string(),
            serde_json::Value::from(grant_store_health),
        );
        metrics.insert(
            "openAppLaunchHistory".to_string(),
            serde_json::Value::from(open_app_history::durable_history_health()),
        );
        metrics.insert(
            "openAppLaunchHistoryQueueFull".to_string(),
            serde_json::Value::from(open_app_history::durable_history_queue_full()),
        );
        #[cfg(target_os = "macos")]
        let observer = {
            let health = cerebellum_macos::SessionEventTap::hardware_observer_health();
            json!({
                "state": health.state,
                "disabled_reenabled_count": health.disabled_reenabled_count,
                "install_failure_count": health.install_failure_count,
                "coverage_gap_count": health.coverage_gap_count,
                "last_problem": health.last_problem,
            })
        };
        #[cfg(not(target_os = "macos"))]
        let observer = json!({
            "state": "platform_unsupported",
            "disabled_reenabled_count": 0,
            "install_failure_count": 0,
            "coverage_gap_count": 0,
            "last_problem": Value::Null,
        });
        #[cfg(windows)]
        let observer = {
            let mut observer = observer;
            observer["untagged_mouse_echo_count"] = json!(
                cerebellum_computer::platform::windows::fronting::untagged_mouse_echo_count()
            );
            observer
        };
        metrics.insert("hardwareInputObserver".to_string(), observer);
        let (count, oldest_since_ms, total) =
            crate::terminal_arbiter::unsettled_release_fronting_locks();
        metrics.insert(
            "frontingLockHeldForUnsettledRelease".to_string(),
            json!({"count": count, "oldest_since_ms": oldest_since_ms, "total": total}),
        );
        metrics.insert(
            "frontingRestoreForgone".to_string(),
            json!(crate::terminal_arbiter::restore_forgone()),
        );
        let (count, oldest_age_ms) = crate::terminal_arbiter::deciding_restores();
        metrics.insert(
            "frontingRestoreInProgress".to_string(),
            json!({"count": count, "oldest_age_ms": oldest_age_ms}),
        );
        let (native, other) = crate::terminal_arbiter::restore_preparation::held_release_counts();
        metrics.insert(
            "frontingRestoreAfterHeldRelease".to_string(),
            json!({"count": native.saturating_add(other), "native_overrun": native, "no_native_overrun": other}),
        );
        let (stalled, stalled_total) = crate::terminal_arbiter::stalled_picture_reads();
        metrics.insert(
            "pictureReadsPastLifetime".to_string(),
            json!({"still_running": stalled, "total": stalled_total}),
        );
        metrics.insert(
            "frontingPreviousBindFailed".to_string(),
            json!(crate::terminal_arbiter::restore_preparation::previous_bind_failures()),
        );
        metrics.insert(
            "frontingRestoreExpiredAtWrite".to_string(),
            json!(crate::terminal_arbiter::restore_preparation::expired_writes()),
        );
        metrics.insert(
            "frontingRestoreExpiredAtWriteOsDelay".to_string(),
            json!(crate::terminal_arbiter::restore_preparation::expired_os_delay()),
        );
        metrics.insert(
            "frontingRestoreExpiredAtWriteInternal".to_string(),
            json!(crate::terminal_arbiter::restore_preparation::expired_internal()),
        );
    }
    if crate::permission_files::degraded() {
        let message = crate::permission_files::HEALTH_MESSAGE;
        degrade_health(report, message, Some(Sentence::PermissionsUnsafe));
        // The other troubles of the store come from this one. A missing ID doesn't.
        if let Some((_, Some(sentence @ Sentence::PermissionsCantBeSaved))) = grant_store_detail {
            report.also(sentence);
        }
    } else if let Some((detail, sentence)) = grant_store_detail {
        degrade_health(report, detail, sentence);
    }
    if let Some(message) = crate::permission_files::were_open_health() {
        degrade_health(report, message, Some(Sentence::PermissionsWereOpen));
    }
    event_publish::gauges().annotate_health(report);
}

#[cfg(test)]
pub(super) fn with_process_gauges(report: ModuleControlResponse) -> ModuleControlResponse {
    let mut report = report.into();
    add_process_gauges(&mut report);
    report.into_response()
}
