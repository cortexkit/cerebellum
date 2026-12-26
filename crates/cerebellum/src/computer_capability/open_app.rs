//! Launch admission binds the same per-app consent to the selected bundle's
//! signer before the platform receives the launch request. No process must
//! already exist.

use super::*;
use crate::computer_grants::{AppCode, AppIdentity, AppIdentityUnreadable, ExpectedApp, GrantNeed};
use crate::open_app_history::{AppKey, Observation, Outcome};
use cerebellum_ability::label::{app_name_or_identity, clean_publisher};
use cerebellum_computer::app_state::source::{InstalledApp, InstalledApps};
use cerebellum_computer::app_state::source::{OpenAppError, OpenAppRequest, OpenedApp};
use cerebellum_computer::app_state::LaunchLatch;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_core::config::AppUse;
use cerebellum_core::journal::DispatchCommitmentToken;
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(windows))]
use std::time::Duration;

#[cfg(any(windows, test))]
mod packaged;
#[cfg(windows)]
mod windows;
#[cfg(all(windows, test))]
pub(super) use windows::{daemon_resume_gate, LaunchScript};

#[cfg(test)]
tokio::task_local! {
    pub(in crate::computer_capability) static OPEN_APP_AUDIT_ACK: Arc<dyn Fn() + Send + Sync>;
}

struct BundleCode {
    source: Arc<dyn AppStateSource>,
    app: InstalledApp,
    expected: Option<crate::ability_grants::invocation::AppCall<ExpectedApp>>,
    refusals: crate::ability_runtime::CommitRefusals,
}

impl AppCode for BundleCode {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        let observed = super::ability_reach::installed_identity(self.source.as_ref(), &self.app);
        if let Some(expected) = &self.expected {
            expected.check(observed.as_ref()).map_err(|refusal| {
                self.refusals.record_before_input(refusal);
                AppIdentityUnreadable::Failed {
                    detail: "the application changed before launch".into(),
                }
            })?;
        }
        let Some(ExpectedApp::Installed {
            signer: signature, ..
        }) = observed
        else {
            return Err(AppIdentityUnreadable::Failed {
                detail: "bundle signature unavailable".into(),
            });
        };
        // Launching an untrusted build is itself acting in it. An ad-hoc seal
        // identifies bytes but no signer, so it cannot authorize this launch.
        if !signature.signed || signature.ad_hoc {
            return Err(AppIdentityUnreadable::Unsigned);
        }
        Ok(AppIdentity {
            team_id: signature.team_id,
            designated_requirement: signature
                .designated_requirement
                .filter(|s| !s.is_empty())
                .ok_or(AppIdentityUnreadable::Unsigned)?,
            ad_hoc: false,
            apple_anchored: signature.apple_anchored,
        })
    }

    fn satisfies(&self, requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        self.identity()?;
        let satisfies = self.source.bundle_satisfies(&self.app, requirement);
        if self.expected.is_some() {
            self.identity()?;
        }
        Ok(satisfies)
    }

    fn provenance(&self) -> crate::computer_grants::AppProvenance {
        #[cfg(windows)]
        if let Some(provenance) = windows::provenance(&self.app) {
            return provenance;
        }
        crate::computer_grants::AppProvenance {
            publisher: self
                .source
                .bundle_signature(&self.app)
                .ok()
                .and_then(|signature| clean_publisher(&signature.publisher?)),
            identifier: None,
        }
    }
}

impl<B, R, T, S, D> ComputerPlane<B, R, T, S, D>
where
    B: CaptureBackend + Send + 'static,
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
    D: PlatformDriver + 'static,
{
    #[cfg(windows)]
    pub(crate) fn install_launch_route(&self, route: crate::registration::LaunchRoute) {
        let _ = self.launch_route.set(route);
    }

    pub(super) async fn serve_open_app<C: MonotonicClock>(
        &self,
        arguments: &Value,
        context: ServeContext<'_, C>,
    ) -> Value {
        let request = match parse_request(arguments) {
            Ok(target) => target,
            Err(reply) => return reply,
        };
        #[cfg(target_os = "linux")]
        if let Some(session) = &self.linux_session {
            if let Err(refusal) = context.consent.check_expected_app(None) {
                return refusal.reply(None);
            }
            return Box::pin(self.serve_linux_open_app(session, request, context)).await;
        }
        let source = self.app_state_source.clone();
        #[cfg(windows)]
        let listed = {
            let start = std::time::Instant::now();
            let target = request.target.clone();
            super::windows_source::read_installed(move || {
                source.installed_apps_for_open_app(
                    super::windows_source::INVENTORY_BOUND.saturating_sub(start.elapsed()),
                    &target,
                )
            })
            .await
        };
        #[cfg(not(windows))]
        let listed =
            tokio::task::spawn_blocking(move || source.installed_apps(Duration::from_secs(2)))
                .await
                .unwrap_or_default();
        let source = self.app_state_source.clone();
        let inventory = listed.clone();
        let target = request.target.clone();
        let resolved = tokio::task::spawn_blocking(move || resolve_installed(&target, &inventory, &*source))
            .await
            .unwrap_or_else(|_| Err(json!({"outcome":"launch_failed", "remedy":"The list of apps couldn't be read, so nothing was opened. Call list_apps, then try once more."})));
        // Only a complete inventory's miss asks whether the target is a
        // registered package; that read never launches or touches one.
        #[cfg(windows)]
        let resolved = match resolved {
            Err(miss) if listed.complete && miss["outcome"] == "no_installed_app_named" => {
                let source = self.app_state_source.clone();
                let target = request.target.clone();
                let kept = miss.clone();
                Err(tokio::task::spawn_blocking(move || {
                    packaged::after_installed_miss(&target, miss, || {
                        source.registered_package_names(packaged::LOOKUP_BOUND)
                    })
                })
                .await
                .unwrap_or(kept))
            }
            other => other,
        };
        let mut reply = self
            .serve_installed_open_app(&request, &listed, resolved, context)
            .await;
        // Disclose the inventory limit on both launches and inventory-backed refusals.
        reply["installed_list"] = json!(if listed.complete {
            "complete"
        } else {
            "partial"
        });
        reply
    }

    async fn serve_installed_open_app<C: MonotonicClock>(
        &self,
        request: &OpenRequest,
        listed: &InstalledApps,
        resolved: Result<ResolvedInstalled, Value>,
        context: ServeContext<'_, C>,
    ) -> Value {
        let ResolvedInstalled { app, running } = match resolved {
            Ok(resolved) => resolved,
            Err(mut reply) => {
                let _ = context.consent.check_expected_app(None);
                if !listed.complete && reply["outcome"] == "no_installed_app_named" {
                    reply["remedy"] = json!(missing_app_remedy(false, cfg!(windows)));
                }
                return reply;
            }
        };
        // The installed application a name leads to is known only now; an
        // application no agent may use is refused before its signature is
        // read or its grant looked up.
        if super::operator_apps::installed_app_blocked(&app) {
            self.operator_app_refused(context.grantee, &request.target)
                .await;
            return super::operator_apps::installed_app_refusal(&app, &context.consent.caller);
        }
        if let Some(url) = request.url.as_deref() {
            let source = self.app_state_source.clone();
            let bundle = app.clone();
            let registered =
                tokio::task::spawn_blocking(move || source.bundle_url_schemes(&bundle))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or_default();
            if let Err(reply) = admit_url(url, &registered, &app.bundle_identity) {
                return reply;
            }
        }
        let code = Arc::new(BundleCode {
            source: self.app_state_source.clone(),
            app: app.clone(),
            expected: context.consent.expected_app.clone(),
            refusals: crate::ability_runtime::CommitRefusals::current(),
        });
        // Validate even when a conversation already holds a grant. The grant's
        // requirement is then checked against these on-disk bytes by require.
        let read_code = code.clone();
        let identity = tokio::task::spawn_blocking(move || read_code.identity())
            .await
            .ok()
            .and_then(Result::ok);
        let Some(identity) = identity else {
            #[cfg(target_os = "windows")]
            let remedy = "On Windows, open_app requires an installed app with a verified publisher and program identity";
            #[cfg(not(target_os = "windows"))]
            let remedy = "On macOS, the installed application must carry a valid, non-ad-hoc signature before it can be launched";
            return json!({"outcome":"consent_unavailable", "detail":{"reason":"app_identity_unreadable","grant":"app","grant_label":app_name_or_identity(&app.name, &app.bundle_identity)}, "remedy":remedy});
        };
        let history_key = AppKey::verified(&app.bundle_identity, &identity);
        let need = GrantNeed::App {
            bundle_identity: app.bundle_identity.clone(),
            display_name: {
                #[cfg(windows)]
                {
                    windows::shown_name(&app)
                }
                #[cfg(not(windows))]
                {
                    app_name_or_identity(&app.name, &app.bundle_identity)
                }
            },
            code: code.clone(),
        };
        let admission = match context
            .management
            .computer_grants()
            .require(&need, &context.consent, &context.cancel)
            .await
        {
            Ok(admission) => admission,
            Err(refusal) => return open_app_consent_refusal(refusal, &app.bundle_identity),
        };
        if let Some(locked) = self.locked_after_wait(admission.waited, &admission) {
            return locked;
        }
        // Consent can take minutes; a different copy or signer must not inherit it.
        if context.consent.expected_app.is_some() {
            let current = super::ability_reach::matching_installed(
                self.app_state_source.clone(),
                request.target.clone(),
            )
            .await;
            if let Err(refusal) = context
                .consent
                .check_expected_app(current.as_ref().map(|(_, app)| app))
            {
                return refusal.reply(None);
            }
        }
        if !context
            .management
            .computer_grants()
            .holds(&context.consent.caller, &need)
        {
            return json!({"outcome":"consent_unavailable", "remedy":"The app changed after the person approved it, so it wasn't opened. Call again to ask them about the app as it is now."});
        }
        if context.cancel.is_cancelled() {
            return cancelled_before_dispatch();
        }
        let work = super::quarantine::CallWork::current();
        let launch_deadline = work.dispatch_deadline();
        #[cfg(windows)]
        let (worker_launch, resume_evidence, _creation_waiter) =
            if native_windows_app(&app) && running.is_none() && request.url.is_none() {
                match windows::Attempt::prepare(
                    self.launch_route.get().cloned().unwrap_or_default(),
                    &work,
                    &context.cancel,
                    launch_deadline,
                    #[cfg(test)]
                    self.launch_script.lock().unwrap().take(),
                ) {
                    Ok(attempt) => (Some(attempt.worker), Some(attempt.evidence), attempt.waiter),
                    Err(_) => return cancelled_before_dispatch(),
                }
            } else {
                (None, None, None)
            };
        #[cfg(windows)]
        let latch = resume_evidence
            .as_ref()
            .map(|evidence| evidence.latch.clone())
            .unwrap_or_else(|| arm_launch(&work, &context.cancel));
        #[cfg(not(windows))]
        let latch = arm_launch(&work, &context.cancel);
        #[cfg(windows)]
        let guarded_windows_launch = resume_evidence.is_some();
        let conversation_key = context.identity.conversation_key.clone();
        let rejection: &[u8] = br#"{"outcome":"dispatch_stopped"}"#;
        #[cfg(windows)]
        let rejection = if guarded_windows_launch {
            &br#"{"outcome":"dispatch_stopped","detail":{"dispatched":false,"step":"dispatch"}}"#[..]
        } else {
            rejection
        };
        let reservation =
            match reserve_open_app_audit(&self.audit, work.clone(), context.identity, rejection)
                .await
            {
                Ok(token) => token,
                Err(reply) => return reply,
            };
        let source = self.app_state_source.clone();
        let launching = app.clone();
        let url = request.url.clone();
        let bounds = history_key
            .as_ref()
            .map(|key| self.launch_history.advice(key).bounds)
            .unwrap_or_default();
        let attempted = Arc::new(AtomicBool::new(false));
        let launch_started = attempted.clone();
        let launch_work = work.clone();
        let launch_latch = latch.clone();
        let expected = context.consent.expected_app.clone();
        let refusals = crate::ability_runtime::CommitRefusals::current();
        let launch_cancel = context.cancel.clone();
        let target = request.target.clone();
        #[cfg(windows)]
        let background =
            self.fronting_admission(&context.consent, false).mode == AppUse::Background;
        #[cfg(windows)]
        let restore_admitted = self.windows_background_restore_admitted;
        #[cfg(windows)]
        let launch_resume_evidence = resume_evidence.clone();
        let open = move |reservation: &mut OpenAppReservation<R, T, S>| {
            let _ax = launch_work.bound_ax();
            let mut refused_before_launch = false;
            #[cfg(windows)]
            let mut in_job_creation = false;
            #[cfg(not(windows))]
            let in_job_creation = false;
            #[cfg(windows)]
            {
                reservation.resume_evidence = launch_resume_evidence.clone();
            }
            #[cfg(windows)]
            let foreground =
                (background && launching.windows_entry.is_some()).then(windows::sample);
            let admit =
                || start_launch(&launch_latch, &launch_work, &launch_cancel, launch_deadline);
            let launch = || {
                if let Some(expected) = &expected {
                    // Re-resolve on the launch worker: the selected path or
                    // its signer can change while the worker is queued. Reach
                    // names the publisher's app, not one build of it.
                    let observed =
                        super::ability_reach::resolve_installed_identity(source.as_ref(), &target);
                    let observed = observed.as_ref().map(|(_, app)| app);
                    if let Err(refusal) = expected.check(observed) {
                        refusals.record_before_input(refusal);
                        return Err(OpenAppError::RunningChanged);
                    }
                }
                if let Some(url) = url.as_deref() {
                    // Consent can outlive a bundle update. Re-read the declarations
                    // immediately before dispatch, just as the signer is rechecked.
                    let schemes = source.bundle_url_schemes(&launching).unwrap_or_default();
                    if admit_url(url, &schemes, &launching.bundle_identity).is_err() {
                        #[cfg(windows)]
                        cerebellum_windows::desk_note!(
                            "launch.pre_create",
                            "URL revalidation refused"
                        );
                        return Err(OpenAppError::Failed);
                    }
                }
                // The worker can itself queue or spend time revalidating the
                // app. Check again before either launch or URL delivery.
                if !launch_live(&launch_work, &launch_cancel, launch_deadline) {
                    #[cfg(windows)]
                    if worker_launch
                        .as_ref()
                        .is_some_and(windows::WorkerLaunch::is_daemon)
                    {
                        launch_latch.stop();
                        return Err(if launch_cancel.is_cancelled() || launch_work.stopped() {
                            OpenAppError::StoppedBeforeResume
                        } else {
                            OpenAppError::TimedOut
                        });
                    }
                    refused_before_launch = true;
                    launch_latch.stop();
                    return Err(OpenAppError::Failed);
                }
                if let Some(process) = running {
                    #[cfg(windows)]
                    cerebellum_windows::desk_note!(
                        "launch.pre_create",
                        "target already running; no creation requested"
                    );
                    // A URL is still an instruction when the app is running. Bind
                    // delivery to the selected path and generation, and disclose
                    // any replacement instead of claiming it was already running.
                    return if let Some(url) = url {
                        source.open_app_guarded(
                            &launching,
                            OpenAppRequest::RunningUrl(&process, &url),
                            bounds,
                            &admit,
                        )
                    } else {
                        source.opened_running_app(&launching, &process)
                    };
                }
                // URL revalidation can refuse before any launch call. Keep that
                // out of history, while still counting a worker failure after the
                // platform was asked to open the app as a real launch attempt.
                launch_started.store(true, Ordering::Release);
                #[cfg(windows)]
                if let Some(worker) = worker_launch {
                    let (result, in_job) = worker.open(&*source, &launching, bounds);
                    in_job_creation = in_job;
                    return result;
                }
                let request = url
                    .as_deref()
                    .map_or(OpenAppRequest::Launch, OpenAppRequest::Url);
                source.open_app_guarded(&launching, request, bounds, &admit)
            };
            let opened = launch();
            launch_latch.complete();
            #[cfg(windows)]
            let guarded = launch_resume_evidence.is_some();
            #[cfg(not(windows))]
            let guarded = false;
            // Guarded Windows launches carry their own cleanup and resume evidence.
            refused_before_launch |= !guarded && launch_latch.stopped();
            if !refused_before_launch {
                let summary = open_app_summary(&launching, opened_outcome(&opened));
                #[cfg(windows)]
                let summary = {
                    let mut summary = summary;
                    if let Some(evidence) = &launch_resume_evidence {
                        attach_resume_evidence(&mut summary, evidence);
                    }
                    summary
                };
                reservation.known_outcome(&summary);
            }
            #[cfg(windows)]
            let changed = foreground.and_then(|before| {
                windows::foreground_change(
                    before,
                    restore_admitted,
                    opened.as_ref().ok().and_then(|app| {
                        app.windows_process_generation.map(|start| (app.pid, start))
                    }),
                    &launching.bundle_identity,
                    launch_work.deadline(),
                )
            });
            #[cfg(not(windows))]
            let changed: Option<super::fronting::Fronting> = None;
            (opened, changed, refused_before_launch, in_job_creation)
        };
        let opening = match reservation.submit(latch.clone(), &work, &context.cancel, open) {
            Ok(opening) => opening,
            Err(reservation) => return reservation.stop(work, &context.cancel).await,
        };
        #[cfg(windows)]
        let opened = cerebellum_windows::desk_step!("launch.worker.join", opening.await);
        #[cfg(not(windows))]
        let opened = opening.await;
        let (reservation, (opened, foreground_change, refused_before_launch, in_job_creation)) =
            match opened {
                Ok((reservation, opened)) => (Some(reservation), opened),
                Err(_) => {
                    #[cfg(windows)]
                    let error = resume_evidence.as_deref().map_or(
                        OpenAppError::Failed,
                        windows::ResumeEvidence::interrupted_worker,
                    );
                    #[cfg(not(windows))]
                    let error = OpenAppError::Failed;
                    (None, (Err(error), None, false, false))
                }
            };
        if refused_before_launch {
            return reservation
                .expect("stopped launch worker returned its reservation")
                .stop(work, &context.cancel)
                .await;
        }
        if opened.is_ok() {
            // Opening can wait many seconds for a window. If the screen locked
            // meanwhile the app is still open, but the reply says that its
            // window may have been hidden; the front below is then refused.
            work.screen_locked();
        }
        let mut observation = Observation::default();
        match &opened {
            Ok(opened) => {
                observation.process_started_ms = Some(opened.process_started_ms);
                observation.first_window_ms = opened
                    .has_window
                    .then_some(opened.first_window_ms)
                    .flatten();
                if !opened.has_window {
                    // The default budget totals 40 seconds: 30 for a process,
                    // then 10 for a window. Doubling only the short window
                    // stage gives 20 seconds, below that minimum total, so it
                    // would repeat the same wait. Use the full configured
                    // budget as a conservative timeout sample instead.
                    observation.timeout_floor_ms = Some(bounds.ready_timeout.as_millis() as u64);
                }
            }
            Err(OpenAppError::TimedOut) => {
                observation.timeout_floor_ms = Some(bounds.ready_timeout.as_millis() as u64);
            }
            Err(
                OpenAppError::Failed
                | OpenAppError::RunningChanged
                | OpenAppError::ElevationRequired
                | OpenAppError::IdentityMismatch,
            ) => {}
            #[cfg(windows)]
            Err(
                OpenAppError::StoppedBeforeResume
                | OpenAppError::ResumeFailed
                | OpenAppError::ResumeOutcomeUnknown
                | OpenAppError::PendingReap,
            ) => {}
        }
        let mut reply = match opened {
            Ok(opened) => json!({
                "outcome": if opened.already_running { "already_running" } else if opened.has_window { "launched" } else { "launched_no_window" },
                "pid": opened.pid, "has_window": opened.has_window, "frontmost": opened.frontmost,
            }),
            #[cfg(windows)]
            Err(OpenAppError::TimedOut) if guarded_windows_launch => json!({
                "outcome":"launch_failed", "detail":{"dispatched":false},
                "remedy":"The app didn't start in time, so it wasn't opened. Call open_app once more. If it fails again, ask the person to open it."
            }),
            #[cfg(windows)]
            Err(OpenAppError::Failed) if guarded_windows_launch => {
                json!({
                    "outcome":"launch_failed", "detail":{"dispatched":false},
                    "remedy":"The app couldn't be opened safely, so it wasn't started. Ask the person to open it."
                })
            }
            Err(OpenAppError::TimedOut) => {
                let wait_ms = bounds.process_timeout.as_millis();
                #[cfg(target_os = "windows")]
                let remedy = format!("The launcher did not return a process within its {wait_ms} ms process wait; use list_apps before retrying because the application may still start");
                #[cfg(not(target_os = "windows"))]
                let remedy = format!("On macOS, LaunchServices did not return a process within its {wait_ms} ms process wait; list_apps before retrying because the application may still start");
                json!({"outcome":"launch_failed", "remedy":remedy})
            }
            Err(OpenAppError::Failed) => {
                #[cfg(target_os = "windows")]
                let remedy = "The application could not be opened; use list_apps before retrying because the application may still start";
                #[cfg(not(target_os = "windows"))]
                let remedy = "On macOS, LaunchServices could not open the application; list_apps before retrying because the application may still start";
                json!({"outcome":"launch_failed", "remedy":remedy})
            }
            Err(OpenAppError::RunningChanged) => {
                let mut remedy = "The running application changed or an additional process appeared while delivering the URL. The URL may have been delivered and another copy may have started; use list_apps and read_state before retrying.";
                if native_windows_app(&app) {
                    remedy = "The running application changed; use list_apps before retrying.";
                }
                json!({"outcome":"launch_failed", "remedy":remedy})
            }
            Err(OpenAppError::ElevationRequired) => json!({
                "outcome":"launch_failed", "detail":{"reason":"target_elevated"},
                "remedy":"This app needs administrator rights, so it wasn't started. Repeating the call won't help. Ask the person to open it."
            }),
            #[cfg(windows)]
            Err(OpenAppError::IdentityMismatch) if guarded_windows_launch => {
                crate::terminal_arbiter::windows_launch::image_refusal_reply()
            }
            Err(OpenAppError::IdentityMismatch) => json!({
                "outcome":"launch_failed", "detail":{"reason":"identity_indeterminate"},
                "remedy":"It couldn't be confirmed that the app that started is the approved one. Call list_apps to see what runs before you open it again."
            }),
            #[cfg(windows)]
            Err(OpenAppError::StoppedBeforeResume) => cancelled_before_dispatch(),
            #[cfg(windows)]
            Err(OpenAppError::ResumeFailed) => {
                crate::terminal_arbiter::windows_launch::resume_failure_reply()
            }
            #[cfg(windows)]
            Err(OpenAppError::ResumeOutcomeUnknown) => {
                crate::terminal_arbiter::unknown_open_app_dispatch_reply()
            }
            #[cfg(windows)]
            Err(OpenAppError::PendingReap) => json!({
                "outcome":"launch_failed", "detail":{"reason":"pending_reap", "dispatched":false},
                "remedy":"An earlier app start is still being cleaned up, so nothing was started. Wait a few seconds, then call open_app again. If it's refused again, tell the person."
            }),
        };
        #[cfg(windows)]
        let exit_unconfirmed = resume_evidence
            .as_deref()
            .is_some_and(windows::ResumeEvidence::exit_unconfirmed);
        // Foreground mode brings the opened application to the front through
        // the same one-way front and guards every action uses: once a running
        // application is found, or a launch reports its first window. The
        // launch itself never activates. A front that stops leaves the launch
        // result standing and says why.
        if native_windows_app(&app) {
            // Do not resolve a bare launch pid into an action grant. Windows
            // never admits the app-use foreground path, even for a proven window.
            let admission = self.fronting_admission(&context.consent, false);
            if let (AppUse::Foreground, Err(stop)) = (admission.mode, admission.may_front()) {
                super::fronting::Fronting::stopped(
                    AppUse::Foreground,
                    super::fronting::Purpose::ForegroundMode,
                    stop,
                )
                .apply(&mut reply);
            }
        } else if let Ok(opened) = &opened {
            if opened.already_running || opened.has_window {
                if let Some(grant) = context.management.process_for_pid(opened.pid) {
                    let front = self
                        .front_for_foreground_with_latch(
                            super::fronting::FrontCall {
                                grant: &grant,
                                consent: &context.consent,
                                cancel: &context.cancel,
                                management: context.management,
                                conversation_key: &conversation_key,
                                input_follows: false,
                            },
                            Some(latch),
                        )
                        .await;
                    // The launch's own row, reserved before the launch and
                    // finalized below, records the outcome after this front.
                    super::fronting::action_row_started();
                    if let Some(front) = front {
                        if let (true, Some(change)) = (opened.already_running, front.change) {
                            // Nothing was launched; the action was the front,
                            // refused because the person changed the target.
                            reply = super::element_actions::state_changed_by_person_reply(
                                &app_name_or_identity(&app.name, &app.bundle_identity),
                                change,
                            );
                        }
                        front.fronting.apply(&mut reply);
                    }
                }
            }
        }
        if let Some(change) = foreground_change {
            change.apply(&mut reply);
        }
        let history_advice = if let (true, Some(key), Some(outcome)) = (
            attempted.load(Ordering::Acquire),
            history_key,
            Outcome::from_reply(reply["outcome"].as_str().unwrap_or("")),
        ) {
            // Advice describes completed history, not this launch. The
            // detached save can run after we return the reply.
            let usual = self.launch_history.advice(&key).usual_ready_ms;
            let elapsed = observation.first_window_ms;
            self.launch_history.queue_record(key, observation, outcome);
            usual.map(|ms| (ms, elapsed))
        } else {
            None
        };
        append_restart_note(
            &mut reply,
            in_job_creation && opened.as_ref().is_ok_and(|opened| !opened.already_running),
        );
        // Record app, outcome and resume evidence, not the path,
        // window content, request text, PID or frontmost state.
        let summary = open_app_summary(
            &app,
            reply["outcome"]
                .as_str()
                .expect("launch reply has an outcome"),
        );
        #[cfg(windows)]
        let summary = {
            let mut summary = summary;
            // A cancellation can still win after the audit row is finalized.
            // Record the resume evidence regardless of whether stop has won yet.
            if let Some(evidence) = &resume_evidence {
                attach_resume_evidence(&mut summary, evidence);
            }
            summary
        };
        #[cfg(not(windows))]
        let exit_unconfirmed = false;
        if let Some(reservation) = reservation {
            reservation
                .finish(
                    work.dispatch_deadline(),
                    summary,
                    &mut reply,
                    exit_unconfirmed,
                )
                .await;
        } else {
            // The blocking worker owned the audit reservation. On unwind its
            // drop records the evidence, but the join cannot acknowledge it.
            #[cfg(windows)]
            if guarded_windows_launch {
                apply_open_app_evidence(&summary, &mut reply, exit_unconfirmed);
            } else {
                apply_open_app_audit(&summary, &mut reply, exit_unconfirmed, false);
            }
            #[cfg(not(windows))]
            apply_open_app_audit(&summary, &mut reply, exit_unconfirmed, false);
        }
        if reply["outcome"] != "audit_unavailable" {
            if let Some((usual, elapsed)) = history_advice {
                reply["usual_ready_ms"] = json!(usual);
                if let Some(elapsed) = elapsed.filter(|elapsed| *elapsed > usual) {
                    let note = format!("This launch is slower than usual ({elapsed} ms elapsed; usual readiness {usual} ms).");
                    reply["launch_note"] = json!(match reply["launch_note"].as_str() {
                        Some(limit) => format!("{note} {limit}"),
                        None => note,
                    });
                }
            }
        }
        admission.decorate(&mut reply);
        reply
    }
}

fn append_restart_note(reply: &mut Value, in_job_creation: bool) {
    if in_job_creation {
        let limit =
            "On Windows, apps opened this way close when Browser and Computer Use restarts.";
        reply["launch_note"] = json!(match reply["launch_note"].as_str() {
            Some(note) => format!("{note}\n{limit}"),
            None => limit.to_owned(),
        });
    }
}

fn opened_outcome(opened: &Result<OpenedApp, OpenAppError>) -> &'static str {
    match opened {
        Ok(opened) if opened.already_running => "already_running",
        Ok(opened) if opened.has_window => "launched",
        Ok(_) => "launched_no_window",
        #[cfg(windows)]
        Err(OpenAppError::StoppedBeforeResume) => "cancelled",
        #[cfg(windows)]
        Err(OpenAppError::ResumeOutcomeUnknown) => "dispatch_outcome_unknown",
        Err(_) => "launch_failed",
    }
}

fn open_app_summary(app: &InstalledApp, outcome: &str) -> Value {
    json!({"app":{"name":app.name,"bundle_identity":app.bundle_identity},"outcome":outcome})
}

#[cfg(windows)]
fn attach_resume_evidence(summary: &mut Value, evidence: &windows::ResumeEvidence) {
    summary["detail"] = json!({"dispatched": evidence.resume_may_have_run(), "step": "dispatch"});
    if evidence.exit_unconfirmed() {
        crate::terminal_arbiter::windows_launch::mark_exit_unconfirmed(summary);
    }
}

pub(super) struct OpenAppReservation<
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
> {
    audit: cerebellum_computer::audit::SharedAudit<R, T, S>,
    token: Option<DispatchCommitmentToken>,
    rejection: &'static [u8],
    launch: Option<Arc<LaunchLatch>>,
    known_outcome: Option<Vec<u8>>,
    #[cfg(windows)]
    resume_evidence: Option<Arc<windows::ResumeEvidence>>,
}

impl<
        R: Redactor + Send + 'static,
        T: SeverityTaxonomy + Send + 'static,
        S: JournalStorage + Send + 'static,
    > OpenAppReservation<R, T, S>
{
    pub(super) fn submit<U: Send + 'static>(
        mut self,
        latch: Arc<LaunchLatch>,
        work: &super::quarantine::CallWork,
        cancel: &crate::CancelHandle,
        launch: impl FnOnce(&mut Self) -> U + Send + 'static,
    ) -> Result<tokio::task::JoinHandle<(Self, U)>, Self> {
        self.launch = Some(latch);
        if !launch_live(work, cancel, work.dispatch_deadline()) {
            return Err(self);
        }
        // The worker, not its waiter, owns the durable commitment from here.
        let run = move || {
            let result = launch(&mut self);
            (self, result)
        };
        #[cfg(all(windows, feature = "desk-probe", debug_assertions))]
        let run = cerebellum_windows::desk_trace::carry(run);
        Ok(tokio::task::spawn_blocking(run))
    }

    pub(super) fn known_outcome(&mut self, summary: &Value) {
        self.known_outcome = Some(summary.to_string().into_bytes());
    }

    pub(super) async fn finish(
        mut self,
        deadline: std::time::Instant,
        summary: Value,
        reply: &mut Value,
        exit_unconfirmed: bool,
    ) {
        let token = self.token.take().expect("committed launch reservation");
        let material = summary.to_string().into_bytes();
        let finalized = super::audit_thread::wait(
            deadline,
            self.audit.finalize(
                token.action_obligation_id(),
                Some(deadline),
                move |audit, _| {
                    audit
                        .finalize_dispatched(token, material, Vec::new())
                        .map(drop)
                },
            ),
        )
        .await
        .is_ok();
        apply_open_app_audit(&summary, reply, exit_unconfirmed, finalized);
    }

    pub(super) async fn stop(
        mut self,
        work: super::quarantine::CallWork,
        cancel: &crate::CancelHandle,
    ) -> Value {
        let mut reply = if cancel.is_cancelled() {
            cancelled_before_dispatch()
        } else {
            super::quarantine::stopped_before_dispatch_reply()
        };
        if let Some(token) = self.token.take() {
            let rejection = self.rejection;
            let deadline = work.dispatch_deadline();
            let finalized = super::audit_thread::wait(
                deadline,
                self.audit.finalize(
                    token.action_obligation_id(),
                    Some(deadline),
                    move |audit, _| {
                        audit
                            .finalize_dispatched(token, rejection.to_vec(), Vec::new())
                            .map(drop)
                    },
                ),
            )
            .await
            .is_ok();
            apply_open_app_audit(
                &json!({"detail":{"dispatched": false}}),
                &mut reply,
                false,
                finalized,
            );
        }
        reply
    }
}

impl<
        R: Redactor + Send + 'static,
        T: SeverityTaxonomy + Send + 'static,
        S: JournalStorage + Send + 'static,
    > Drop for OpenAppReservation<R, T, S>
{
    fn drop(&mut self) {
        let Some(token) = self.token.take() else {
            return;
        };
        let material = self.known_outcome.take().unwrap_or_else(|| {
            #[cfg(windows)]
            if let Some(evidence) = &self.resume_evidence {
                let outcome = if evidence.resume_may_have_run() {
                    "dispatch_outcome_unknown"
                } else {
                    "launch_failed"
                };
                let mut summary = json!({"outcome":outcome});
                attach_resume_evidence(&mut summary, evidence);
                return summary.to_string().into_bytes();
            }
            if self.launch.as_ref().is_some_and(|launch| launch.started()) {
                // Unwinding across the native request does not prove that the
                // application did not run.
                br#"{"outcome":"dispatch_outcome_unknown","detail":{"dispatched":true}}"#.to_vec()
            } else {
                self.rejection.to_vec()
            }
        });
        self.audit
            .finalize(token.action_obligation_id(), None, move |audit, _| {
                audit
                    .finalize_dispatched(token, material, Vec::new())
                    .map(drop)
            });
    }
}

pub(super) fn arm_launch(
    work: &super::quarantine::CallWork,
    cancel: &crate::CancelHandle,
) -> Arc<LaunchLatch> {
    work.terminal.as_ref().map_or_else(
        || cancel.arm_standalone_launch(),
        |terminal| terminal.arm_open_app(),
    )
}

pub(super) fn start_launch(
    latch: &LaunchLatch,
    work: &super::quarantine::CallWork,
    cancel: &crate::CancelHandle,
    deadline: std::time::Instant,
) -> bool {
    if !launch_live(work, cancel, deadline) {
        latch.stop();
    }
    latch.start()
}

pub(super) fn launch_live(
    work: &super::quarantine::CallWork,
    cancel: &crate::CancelHandle,
    deadline: std::time::Instant,
) -> bool {
    !cancel.is_cancelled() && !work.must_end() && std::time::Instant::now() < deadline
}

pub(super) async fn reserve_open_app_audit<
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
>(
    audit: &cerebellum_computer::audit::SharedAudit<R, T, S>,
    work: super::quarantine::CallWork,
    identity: JournalIdentity,
    rejection: &'static [u8],
) -> Result<OpenAppReservation<R, T, S>, Value> {
    use cerebellum_computer::audit::{
        ComputerPlaneDescriptor, ObservationState, TypedCaptureDispatch,
    };
    use cerebellum_computer::grounding::ContainmentRung;

    let deadline = work.dispatch_deadline();
    #[cfg(test)]
    let before_ack = OPEN_APP_AUDIT_ACK.try_with(Arc::clone).ok();
    let capability = ComputerCapability::OpenApp;
    // A new process has no pid yet; do not claim pid containment.
    let rung = ContainmentRung::GlobalNone;
    let observation = ObservationState::HumanUnobserved;
    let descriptor = ComputerPlaneDescriptor::new(capability, rung, observation);
    let reservation = super::audit_thread::wait(
        deadline,
        audit.reserve(
            Some(deadline),
            identity,
            descriptor,
            move |audit, reservation| {
                audit
                    .finalize_rejected(reservation, rejection.to_vec())
                    .map(drop)
            },
        ),
    )
    .await
    .map_err(|_| read_audit_unavailable_reply())?
    .take();
    if !work.begin_mutation() {
        super::audit_thread::wait(
            deadline,
            audit.finalize(
                reservation.action_obligation_id(),
                Some(deadline),
                move |audit, _| {
                    audit
                        .finalize_rejected(reservation, rejection.to_vec())
                        .map(drop)
                },
            ),
        )
        .await
        .map_err(|_| read_audit_unavailable_reply())?;
        return Err(super::quarantine::stopped_before_dispatch_reply());
    }
    let dispatch = TypedCaptureDispatch::new(capability, rung, observation)
        .dispatch_material(capability.capability_id().as_bytes().to_vec());
    let commitment = super::audit_thread::wait(
        deadline,
        audit.commit_intent(
            Some(deadline),
            reservation,
            move |audit| {
                let commitment =
                    audit.commit_dispatched(reservation, &dispatch, b"app_grant".to_vec(), None)?;
                #[cfg(test)]
                if let Some(before_ack) = before_ack {
                    before_ack();
                }
                Ok(commitment)
            },
            rejection.to_vec(),
            rejection.to_vec(),
        ),
    )
    .await
    .map_err(|_| read_audit_unavailable_reply())?
    .take();
    Ok(OpenAppReservation {
        audit: Arc::clone(audit),
        token: Some(commitment),
        rejection,
        launch: None,
        known_outcome: None,
        #[cfg(windows)]
        resume_evidence: None,
    })
}

#[cfg(test)]
pub(crate) async fn finalize_open_app_audit<
    R: Redactor + Send + 'static,
    T: SeverityTaxonomy + Send + 'static,
    S: JournalStorage + Send + 'static,
>(
    audit: &cerebellum_computer::audit::SharedAudit<R, T, S>,
    token: DispatchCommitmentToken,
    summary: Value,
    reply: &mut Value,
    exit_unconfirmed: bool,
) {
    let material = serde_json::to_vec(&summary).expect("JSON summary");
    let deadline = super::quarantine::CallWork::current().dispatch_deadline();
    let finalized = super::audit_thread::wait(
        deadline,
        audit.finalize(
            token.action_obligation_id(),
            Some(deadline),
            move |audit, _| {
                audit
                    .finalize_dispatched(token, material, Vec::new())
                    .map(drop)
            },
        ),
    )
    .await
    .is_ok();
    apply_open_app_audit(&summary, reply, exit_unconfirmed, finalized);
}

pub(super) fn apply_open_app_audit(
    summary: &Value,
    reply: &mut Value,
    exit_unconfirmed: bool,
    finalized: bool,
) {
    apply_open_app_evidence(summary, reply, exit_unconfirmed);
    if !finalized {
        let remedy = if reply["detail"]["dispatched"] == false {
            "The app wasn't started, and that couldn't be recorded. Call list_apps before you open it again."
        } else {
            "The app may have started, but that couldn't be recorded. Call list_apps to see whether it runs before you open it again."
        };
        let mut failure = json!({"outcome":"audit_unavailable", "remedy":remedy});
        for field in ["dispatched", "exit_confirmed"] {
            if let Some(value) = reply["detail"][field].as_bool() {
                failure["detail"][field] = json!(value);
            }
        }
        if reply["effect_status"] == "effect_indeterminate" {
            failure["effect_status"] = json!("effect_indeterminate");
        }
        *reply = failure;
    }
}

fn apply_open_app_evidence(summary: &Value, reply: &mut Value, exit_unconfirmed: bool) {
    if let Some(dispatched) = summary["detail"]["dispatched"].as_bool() {
        reply["detail"]["dispatched"] = json!(dispatched);
    }
    if exit_unconfirmed {
        reply["detail"]["exit_confirmed"] = json!(false);
    }
}

fn open_app_consent_refusal(refusal: ConsentRefusal, bundle_identity: &str) -> Value {
    if refusal == ConsentRefusal::Cancelled {
        cancelled_before_dispatch()
    } else {
        AppRefusal::Consent(refusal).reply(bundle_identity)
    }
}

pub(super) fn cancelled_before_dispatch() -> Value {
    json!({"outcome":"cancelled", "detail":{"dispatched":false}})
}

#[cfg(all(
    test,
    any(target_os = "macos", target_os = "windows", target_os = "linux")
))]
#[test]
fn open_app_audit_contention_does_not_block_the_worker_or_runtime_drop() {
    let audit = cerebellum_computer::audit::AuditWriter::start(
        super::computer_audit(crate::JournalPersistence::Isolated).unwrap(),
    );
    let (progress, progressed) = std::sync::mpsc::channel();
    let (dropped, runtime_dropped) = std::sync::mpsc::channel();
    let (finished, audit_finished) = std::sync::mpsc::channel();
    let (release, stalled) = std::sync::mpsc::channel();
    let continued = Arc::new(AtomicBool::new(false));
    let launch = Arc::clone(&continued);
    let owner = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .build()
            .unwrap();
        let (entering, entered) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            let _ = audit
                .request(move |_| {
                    entering.send(()).unwrap();
                    stalled
                        .recv_timeout(crate::test_support::HANG_GUARD)
                        .unwrap();
                    finished.send(()).unwrap();
                    Ok(())
                })
                .receive()
                .await;
            launch.store(true, Ordering::Release);
        });
        entered
            .recv_timeout(crate::test_support::HANG_GUARD)
            .unwrap();
        runtime.block_on(runtime.spawn(async {})).unwrap();
        progress.send(()).unwrap();
        drop(runtime);
        dropped.send(()).unwrap();
    });

    let bound = std::time::Duration::from_secs(5);
    let worker_progress = progressed.recv_timeout(bound);
    let shutdown = worker_progress.and_then(|()| runtime_dropped.recv_timeout(bound));
    // Let even a broken runtime or writer finish before asserting the result.
    release.send(()).unwrap();
    owner.join().unwrap();
    audit_finished.recv_timeout(bound).unwrap();
    assert_eq!(
        worker_progress,
        Ok(()),
        "the single Tokio worker waited for the audit writer"
    );
    assert_eq!(shutdown, Ok(()), "runtime drop waited for the audit writer");
    assert!(
        !continued.load(Ordering::Acquire),
        "launch continued after runtime drop"
    );
}

#[cfg(test)]
#[test]
fn windows_launch_open_app_cancel_bodies_mark_no_dispatch_before_egress() {
    let queued = super::serialize::queued_refusal(
        super::servable("computer.open_app").unwrap(),
        &json!({}),
        ConsentRefusal::Cancelled,
    );
    let consent = open_app_consent_refusal(ConsentRefusal::Cancelled, "test app");
    for reply in [queued, consent] {
        assert_eq!(reply["outcome"], "cancelled", "{reply}");
        assert_eq!(reply["detail"]["dispatched"], false, "{reply}");
        cerebellum_computer::platform::vocabulary::validate_capability_result(
            "computer.open_app",
            &reply,
        )
        .unwrap();
    }
}

#[test]
fn windows_launch_restart_note_only_describes_in_job_creation() {
    let daemon = json!({"outcome":"launched_no_window", "launch_note":"Existing readiness note."});
    let mut reply = daemon.clone();
    append_restart_note(&mut reply, false);
    assert_eq!(reply, daemon);
    append_restart_note(&mut reply, true);
    assert_eq!(reply["launch_note"], "Existing readiness note.\nOn Windows, apps opened this way close when Browser and Computer Use restarts.");
}

fn native_windows_app(_app: &InstalledApp) -> bool {
    #[cfg(windows)]
    {
        _app.windows_entry.is_some()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

pub(super) struct OpenRequest {
    pub target: String,
    pub url: Option<String>,
}

pub(super) fn parse_request(arguments: &Value) -> Result<OpenRequest, Value> {
    let object = arguments
        .as_object()
        .ok_or_else(|| invalid_read_state_request("arguments", "expected an object"))?;
    if let Some(field) = object
        .keys()
        .find(|key| !["target", "url"].contains(&key.as_str()))
    {
        return Err(invalid_read_state_request(field, "unknown_field"));
    }
    let url = optional_text(object, "url")?;
    if let Some(url) = &url {
        if url.chars().any(|ch| ch.is_control() || ch.is_whitespace()) || url_scheme(url).is_none()
        {
            return Err(invalid_read_state_request("url", "invalid_url"));
        }
    }
    Ok(OpenRequest {
        target: required_text(object, "target")?,
        url,
    })
}

fn url_scheme(url: &str) -> Option<&str> {
    let (scheme, _) = url.split_once(':')?;
    (scheme
        .as_bytes()
        .first()
        .is_some_and(u8::is_ascii_alphabetic)
        && scheme
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'+' | b'-' | b'.')))
    .then_some(scheme)
}

fn admit_url(url: &str, registered: &[String], bundle: &str) -> Result<(), Value> {
    let scheme = url_scheme(url).unwrap_or("");
    if !matches!(
        scheme.to_ascii_lowercase().as_str(),
        "file" | "http" | "https"
    ) && registered
        .iter()
        .any(|claimed| claimed.eq_ignore_ascii_case(scheme))
    {
        return Ok(());
    }
    Err(
        json!({"outcome":"url_scheme_refused", "scheme":scheme, "target":bundle, "remedy":format!("On macOS, scheme {scheme:?} is forbidden or not declared by {bundle}'s CFBundleURLTypes; use a registered app page address")}),
    )
}

pub(super) struct ResolvedInstalled {
    pub app: InstalledApp,
    pub running: Option<ProcessGrant>,
}

fn no_installed_app(wanted: &str) -> Value {
    json!({"outcome":"no_installed_app_named", "target":wanted, "remedy":missing_app_remedy(true, cfg!(windows))})
}

/// What to do when no installed app has the name. `complete` says whether the
/// whole list of installed apps could be read.
///
/// On Windows the list holds no app from the Microsoft Store, so looking for
/// another name can't find one. A single unreadable Start menu entry already
/// makes the list incomplete there, so that answer asks nobody to restore
/// access.
fn missing_app_remedy(complete: bool, windows: bool) -> String {
    let advice = match (windows, complete) {
        (true, true) => "list_apps shows installed applications; use an exact name or app identity",
        (true, false) => "the installed list is incomplete; retry list_apps, then open_app again",
        (false, true) => "list_apps shows installed applications; use an exact name or app identity (a bundle id on macOS)",
        (false, false) => "the application may be in the unreadable part of the installed inventory; restore access and retry, or use the exact name or app identity (a bundle id on macOS) of an app shown by list_apps",
    };
    if windows {
        format!("{advice}. Apps from the Microsoft Store can't be opened by this tool. Ask the person to open it.")
    } else {
        advice.to_owned()
    }
}

#[cfg(test)]
#[test]
fn only_windows_says_that_store_apps_need_the_person() {
    const STORE: &str =
        "Apps from the Microsoft Store can't be opened by this tool. Ask the person to open it.";
    for complete in [true, false] {
        let remedy = missing_app_remedy(complete, true);
        assert!(remedy.ends_with(STORE), "{remedy}");
        assert!(!remedy.contains("restore access"), "{remedy}");
        assert!(!missing_app_remedy(complete, false).contains("Microsoft Store"));
    }
}

pub(super) fn resolve_installed(
    target: &str,
    listed: &InstalledApps,
    source: &dyn AppStateSource,
) -> Result<ResolvedInstalled, Value> {
    with_package_entries(resolve_listed(target, listed, source), target, listed)
}

/// A package entry the source supplied is never opened. When no other entry
/// matched, a target naming it learns why.
fn with_package_entries(
    resolved: Result<ResolvedInstalled, Value>,
    _target: &str,
    _listed: &InstalledApps,
) -> Result<ResolvedInstalled, Value> {
    #[cfg(windows)]
    if let Err(miss) = &resolved {
        if _listed.complete && miss["outcome"] == "no_installed_app_named" {
            if let Some(refusal) = packaged::packaged_entry(_target, &_listed.apps) {
                return Err(refusal);
            }
        }
    }
    resolved
}

fn resolve_listed(
    target: &str,
    listed: &InstalledApps,
    source: &dyn AppStateSource,
) -> Result<ResolvedInstalled, Value> {
    let wanted = target.trim();
    let apps = listed.apps.as_slice();
    #[cfg(windows)]
    let apps = {
        if !listed.complete {
            return Err(no_installed_app(wanted));
        }
        let apps = windows::without_packages(apps);
        if apps.iter().any(|app| app.windows_entry.is_some()) {
            return windows::resolve(target, &apps, source);
        }
        apps
    };
    let by_id: Vec<_> = apps
        .iter()
        .filter(|app| app.bundle_identity.eq_ignore_ascii_case(wanted))
        .collect();
    let matches: Vec<_> = if by_id.is_empty() {
        apps.iter()
            .filter(|app| app.name.trim().eq_ignore_ascii_case(wanted))
            .collect()
    } else {
        by_id
    };
    match matches.as_slice() {
        [app] => Ok(ResolvedInstalled {
            app: (*app).clone(),
            running: None,
        }),
        [] => Err(no_installed_app(wanted)),
        _ => {
            let same_bundle = matches.iter().all(|app| {
                app.bundle_identity
                    .eq_ignore_ascii_case(&matches[0].bundle_identity)
            });
            if same_bundle {
                if let Ok(running) = source.running_app_instances(&matches[0].bundle_identity) {
                    match running.as_slice() {
                        [instance] => {
                            let copies: Vec<_> = matches
                                .iter()
                                .filter(|app| {
                                    let path = app
                                        .path
                                        .canonicalize()
                                        .unwrap_or_else(|_| app.path.clone());
                                    instance.executable_path.starts_with(&path)
                                        && instance.executable_path != path
                                })
                                .collect();
                            if let [app] = copies.as_slice() {
                                return Ok(ResolvedInstalled {
                                    app: (***app).clone(),
                                    running: Some(instance.process.clone()),
                                });
                            }
                        }
                        [] => {
                            let versions: Option<Vec<_>> =
                                matches.iter().map(|app| app_version(app)).collect();
                            if let Some(versions) = versions {
                                let best = versions.iter().max().expect("nonempty candidates");
                                let newest: Vec<_> = matches
                                    .iter()
                                    .zip(&versions)
                                    .filter(|(_, version)| *version == best)
                                    .collect();
                                if let [(app, _)] = newest.as_slice() {
                                    return Ok(ResolvedInstalled {
                                        app: (**app).clone(),
                                        running: None,
                                    });
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            let copies = matches
                .iter()
                .map(|app| {
                    format!(
                        "{} (version {}; build {})",
                        app.path.display(),
                        app.version.as_deref().unwrap_or("unknown"),
                        app.build_version.as_deref().unwrap_or("unknown")
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            let remedy = if same_bundle {
                format!("Multiple copies of this app are installed ({copies}). Ask the person to close extra running copies or remove the copy they don't use, then retry.")
            } else {
                format!("Several installed applications share this name ({copies}). Use a unique app identity (a bundle id on macOS), or ask the person which app they mean.")
            };
            Err(
                json!({"outcome":"ambiguous_app", "target":wanted, "candidates":matches.iter().map(|app| json!({"name":app.name,"bundle_identity":app.bundle_identity})).collect::<Vec<_>>(), "remedy":remedy}),
            )
        }
    }
}

fn app_version(app: &InstalledApp) -> Option<Vec<u64>> {
    fn parse(version: &str) -> Option<Vec<u64>> {
        let mut parts: Vec<_> = version
            .split('.')
            .map(|part| {
                if part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_digit()) {
                    None
                } else {
                    part.parse().ok()
                }
            })
            .collect::<Option<_>>()?;
        // Missing trailing parts have value zero: 1, 1.0 and 1.0.0 tie.
        while parts.last() == Some(&0) {
            parts.pop();
        }
        Some(parts)
    }
    app.version
        .as_deref()
        .and_then(parse)
        .or_else(|| app.build_version.as_deref().and_then(parse))
}
