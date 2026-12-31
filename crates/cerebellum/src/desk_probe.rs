//! Isolated route arbitration for manually approved desk probes. This wrapper
//! supplies the terminal that owns any release or restore, as the frame loop does.

#[cfg(all(windows, not(debug_assertions)))]
compile_error!("desk-probe is forbidden in Windows release builds");

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use subc_protocol::{Frame, FrameType, PROTOCOL_VERSION};
use tokio::sync::mpsc;

use crate::{CancelHandle, HealthState, JournalPersistence, Planes, TerminalArbiter};

#[cfg(all(target_os = "macos", mail_source_reviewed, not(test)))]
mod assigned_mail;
#[cfg(all(target_os = "macos", mail_source_reviewed, not(test)))]
pub use assigned_mail::measure_served;
#[cfg(target_os = "linux")]
mod linux_abilities;
#[cfg(target_os = "macos")]
pub mod photoshop_desk {
    pub use crate::photoshop_desk::{commands_in_this_build, save_pictures_in, Host};
}
#[cfg(all(notes_reviewed, organizer_changes_reviewed))]
#[doc(hidden)]
pub fn notes_change_for_probe(op: &str, input: Value, folder: &str) -> Result<Value, String> {
    crate::notes_port::change_for_probe(
        op,
        input,
        folder,
        crate::terminal_arbiter::ability_call::unowned_ability_call,
    )
}
#[cfg(target_os = "linux")]
pub use linux_abilities::linux_ability_scope_refusal;

pub use crate::computer_capability::probe_observations::*;

pub struct DeskProbeCalls {
    planes: Planes,
    correlation: AtomicU64,
}

impl Default for DeskProbeCalls {
    fn default() -> Self {
        Self {
            planes: Planes::with_browser_config_journaling(
                Arc::new(HealthState::new()),
                None,
                JournalPersistence::Isolated,
            ),
            correlation: AtomicU64::new(1),
        }
    }
}

impl DeskProbeCalls {
    /// Use the production Windows assembly with isolated journal storage.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows() -> Result<Self, String> {
        use cerebellum_computer::platform::{validate_vocabulary_digests, WindowsElevation};
        let context = crate::default_computer_context();
        let inputs = &context.inputs;
        if context.startup.windows_elevation != WindowsElevation::Medium
            || validate_vocabulary_digests(&inputs.vocabulary_digests).is_err()
            || inputs.release_signing_topology_revision.is_none()
            || inputs.windows_app_identity_review_revision.as_deref()
                != Some("desk-check-only/app-identity")
            || inputs.windows_app_launch_review_revision.as_deref() != Some("desk-check-only/l")
            || inputs.windows_app_state_review_revision.as_deref() != Some("desk-check-only/s")
            || inputs.windows_capture_review_revision.as_deref() != Some("desk-check-only/c")
            || inputs.windows_element_addressed_review_revision.as_deref()
                != Some("desk-check-only/e")
            || inputs.windows_fronting_review_revision.as_deref() != Some("desk-check-only/f")
            || inputs.windows_input_bracket_review_revision.as_deref() != Some("desk-check-only/i")
            || inputs.windows_takeover_review_revision.as_deref() != Some("desk-check-only/t")
        {
            return Err(
                "Windows desk route requires the check-only build bindings and medium integrity"
                    .into(),
            );
        }
        let calls = Self::default();
        calls
            .planes
            .computer
            .as_ref()
            .map_err(|error| format!("Windows computer plane unavailable: {error:?}"))?;
        Ok(calls)
    }

    #[cfg(windows)]
    pub fn windows_image_window(&self, image_id: &str) -> Option<u32> {
        self.planes
            .management
            .apps
            .app_state_sessions()
            .image_window("windows-desk-check", image_id)
    }

    #[cfg(all(windows, debug_assertions))]
    pub fn windows_element_window(&self, element_id: &str) -> Option<u32> {
        use cerebellum_computer::app_state::session::ElementResolution;
        let ElementResolution::Live { handle, .. } = self
            .planes
            .management
            .apps
            .app_state_sessions()
            .resolve("windows-desk-check", element_id)
        else {
            return None;
        };
        self.planes
            .computer
            .as_ref()
            .ok()?
            .windows_desk_element_window(&handle)
    }

    /// Why this build doesn't serve `name`, or None when it does. The reply to
    /// such a call only says that the action isn't served.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_withheld_reason(&self, name: &str) -> Option<&'static str> {
        crate::windows_desktop::blocked(&crate::default_computer_context(), name)
    }

    /// Press F20 through the module's own input path and leave it down.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_leave_key_down(&self) -> bool {
        self.planes
            .computer
            .as_ref()
            .is_ok_and(|plane| plane.windows_desk_leave_key_down())
    }

    /// Book the key left down as unconfirmed, which hands it to the module's
    /// clean-up.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_book_key_left_down(&self, grant: &cerebellum_computer::platform::ProcessGrant) {
        if let Ok(plane) = &self.planes.computer {
            plane.windows_desk_book_key(grant);
        }
    }

    /// Whether the clean-up still has a key to release.
    #[cfg(all(windows, debug_assertions))]
    pub fn windows_key_is_booked(&self) -> bool {
        self.planes
            .computer
            .as_ref()
            .is_ok_and(|plane| plane.windows_desk_key_is_booked())
    }

    /// Exercise the native view-only bracket with the route's real restore
    /// hooks. This does not advertise any otherwise withheld action.
    #[cfg(all(windows, debug_assertions))]
    pub async fn windows_native_front(
        &self,
        grant: cerebellum_computer::platform::ProcessGrant,
        bound_ms: u64,
        lose_coverage: bool,
        late_restore: Option<mpsc::Sender<Value>>,
        mut observe: impl FnMut() + Send + 'static,
    ) -> Value {
        use crate::computer_capability::fronting::{CellHooks, FrontingLock};
        use cerebellum_computer::platform::{PlatformDriver, WindowsPlatformDriver};

        self.serve("computer.read_state", move |cancel| async move {
            let terminal = TerminalArbiter::current().expect("desk route has a terminal");
            if let Some(late_restore) = late_restore {
                terminal.observe_late_watch(Box::new(move |result| {
                    let Some(result) = result else { return };
                    let _ = late_restore.try_send(json!({
                        "restore": format!("{:?}", result.restore),
                        "activation_latency_ms": result.first_landing_ms,
                        "person_input_during_fronting": result.person_input,
                        "coverage_lost": result.coverage_lost,
                    }));
                }));
            }
            let lock = match FrontingLock::process_wide().take(&cancel).await {
                Ok(lock) => lock,
                Err(stop) => return json!({"native_bracket_error": format!("{stop:?}")}),
            };
            tokio::task::spawn_blocking(cerebellum_windows::desk_trace::carry(move || {
                let hooks = CellHooks::for_desk_probe(terminal, Box::new(lock));
                let mut driver = WindowsPlatformDriver::default();
                if !driver.accept_fronted_dispatch_hooks(Box::new(hooks.clone())) {
                    return json!({"native_bracket_error":"driver refused restore hooks"});
                }
                if lose_coverage {
                    cerebellum_computer::platform::windows::fronting::desk_lose_coverage_on_next_read();
                }
                match driver.read_fronted(&grant, bound_ms, &|| cancel.is_cancelled(), &mut observe) {
                    Ok(report) => {
                        let decision = hooks.desk_probe_decision();
                        json!({"native_bracket": format!("{report:?}"), "restore": format!("{:?}", report.restore), "input_coverage_unavailable":decision.map(|end| end.input_coverage_unavailable), "person_input_during_fronting":decision.map(|end| end.person_input_during_fronting), "stop": format!("{:?}", report.stop), "interval_ms": report.longest_fronted_interval_ms})
                    }
                    Err(error) => json!({"native_bracket_error": format!("{error:?}")}),
                }
            })).await.unwrap_or_else(|error| json!({"native_bracket_error":error.to_string()}))
        }).await
    }

    /// Use the same isolated consent desk as the probe's question carrier, so
    /// terminal settlement reaches the desk that recorded the answer.
    pub fn with_consent_desk(
        mut self,
        desk: Arc<crate::cingulate_client::desk::ConsentDesk>,
    ) -> Self {
        self.planes.consent = desk;
        self
    }

    /// Constrain keyboard dispatch to the window and process the probe created.
    #[cfg(target_os = "linux")]
    pub fn require_linux_target(
        &self,
        xid: u32,
        generation: cerebellum_linux::ProcessGeneration,
    ) -> Result<Arc<std::sync::atomic::AtomicBool>, String> {
        self.planes
            .computer
            .as_ref()
            .map_err(|error| format!("Linux computer plane unavailable: {error:?}"))?
            .require_desk_target(xid, generation)
            .map_err(str::to_owned)
    }

    /// Serve with the isolated plane built from the actual Linux build bindings.
    #[cfg(target_os = "linux")]
    pub async fn serve_linux(
        &self,
        name: &'static str,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
    ) -> Value {
        cerebellum_linux::desk_trace::section(
            name,
            self.serve_native(
                name,
                arguments,
                identity,
                consent,
                "linux-desk-check",
                |_| {},
            ),
        )
        .await
    }

    /// Serve with the isolated plane built from the actual Windows build bindings.
    #[cfg(windows)]
    pub async fn serve_windows(
        &self,
        name: &'static str,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
    ) -> Value {
        self.serve_native(
            name,
            arguments,
            identity,
            consent,
            "windows-desk-check",
            |_| {},
        )
        .await
    }

    /// Cancel through the registered route when a real suspended child is seen.
    #[cfg(all(windows, debug_assertions))]
    pub async fn stop_windows_launch(
        &self,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
    ) -> Value {
        self.serve_native(
            "computer.open_app",
            arguments,
            identity,
            consent,
            "windows-desk-check",
            |cancel| {
                cerebellum_computer::platform::windows::launch::desk_probe::arm(false, move || {
                    cancel.cancel()
                });
            },
        )
        .await
    }

    #[cfg(any(target_os = "linux", windows))]
    async fn serve_native(
        &self,
        name: &'static str,
        arguments: Value,
        identity: cerebellum_core::journal::JournalIdentity,
        consent: crate::computer_grants::ConsentContext,
        grantee: &'static str,
        prepare: impl FnOnce(CancelHandle) + Send + 'static,
    ) -> Value {
        use crate::computer_capability::{native_capture_backend, servable, ServeContext};

        let Ok(plane) = &self.planes.computer else {
            return json!({"outcome":"withheld", "error":format!("{:?}", self.planes.computer.as_ref().err())});
        };
        if !self.planes.computer_admitted.contains(name) {
            #[cfg(windows)]
            {
                let withheld = crate::CapabilityWithheld::NotAdmitted;
                return json!({"code": withheld.reason_code(), "message": format!("'{name}' is not served here: {}", withheld.remedy())});
            }
            #[cfg(target_os = "linux")]
            return json!({"outcome":"withheld", "error":"capability not admitted"});
        }
        let (plane, management) = (Arc::clone(plane), Arc::clone(&self.planes.management));
        let clock = Arc::clone(&self.planes.lease_clock);
        self.serve(name, move |cancel| async move {
            prepare(cancel.clone());
            plane
                .serve(
                    servable(name).expect("an admitted computer capability"),
                    &arguments,
                    ServeContext {
                        cancel,
                        grantee,
                        identity,
                        apps: &management.apps,
                        consent,
                        clock: clock.as_ref(),
                        now_ms: 0,
                    },
                    |_| native_capture_backend(),
                )
                .await
                .unwrap_or_else(|error| json!({"outcome":"withheld", "error":format!("{error:?}")}))
        })
        .await
    }

    /// Run a computer call with production terminal arbitration, deadlines and
    /// release/restore cleanup, without a daemon or the person's journal.
    pub async fn serve<F, Fut>(&self, name: &'static str, call: F) -> Value
    where
        F: FnOnce(CancelHandle) -> Fut,
        Fut: Future<Output = Value> + Send + 'static,
    {
        self.serve_with_cancel(name, call, std::future::pending())
            .await
    }

    /// Send a Cancel frame through the request handler when the witness finishes.
    /// An already finished route wins; otherwise wait for terminal cleanup and reply.
    pub async fn serve_with_cancel<F, Fut>(
        &self,
        name: &'static str,
        call: F,
        witness: impl Future<Output = ()>,
    ) -> Value
    where
        F: FnOnce(CancelHandle) -> Fut,
        Fut: Future<Output = Value> + Send + 'static,
    {
        let action = name
            .strip_prefix("computer.")
            .expect("a computer probe call");
        let correlation = self.correlation.fetch_add(1, Ordering::Relaxed);
        let request = Frame::build_with_version(
            PROTOCOL_VERSION,
            FrameType::Request,
            crate::control_flags(),
            1,
            1,
            correlation,
            serde_json::to_vec(&json!({
                "name": crate::flat_tools::COMPUTER_USE, "arguments": {"action": action}
            }))
            .unwrap(),
        )
        .unwrap();
        let terminal = Arc::new(TerminalArbiter::new(request.clone()));
        let registration = self.planes.cancellations.register((1, 1, correlation));
        registration.bind_call(&terminal);
        // Boxed so the route and every caller's poll frame hold a pointer
        // rather than the whole computer call: unoptimized builds give every
        // awaited future its own stack slot, and the desk checklists poll
        // this route beneath their own row and trace futures.
        let work = Box::pin(call(registration.handle().clone()));
        let (proxy, outgoing) = mpsc::channel(1);
        let (writer, mut replies) = mpsc::channel(1);
        let control_writer = writer.clone();
        let now = tokio::time::Instant::now();
        let route = crate::terminal_arbiter::run_arbitrated_route(
            async move {
                let reply = work.await;
                let response = Frame::build_with_version(
                    PROTOCOL_VERSION,
                    FrameType::Response,
                    request.header.flags,
                    1,
                    1,
                    correlation,
                    serde_json::to_vec(&reply).unwrap(),
                )
                .unwrap();
                crate::send(&proxy, response).await
            },
            outgoing,
            writer,
            self.planes.clone(),
            registration,
            Arc::new(self.planes.health.enter_request()),
            terminal,
            now + Duration::from_millis(crate::budgets::COMPUTER_ENVELOPE_MS),
            now + Duration::from_millis(crate::budgets::COMPUTER_REPLY_MAX_MS),
        );
        let mut route = Box::pin(route);
        tokio::select! {
            biased;
            () = &mut route => {},
            () = witness => {
                let cancel = Frame::build_with_version(
                    PROTOCOL_VERSION,
                    FrameType::Cancel,
                    crate::control_flags(),
                    1,
                    1,
                    correlation,
                    Vec::new(),
                )
                .expect("a correlated consumer Cancel frame");
                Box::pin(crate::handle_frame(cancel, &control_writer, &self.planes))
                    .await
                    .expect("the isolated consumer Cancel is handled");
                route.await;
            },
        }
        drop(control_writer);
        let reply = replies
            .recv()
            .await
            .expect("the probe route's terminal reply");
        serde_json::from_slice(&reply.body).expect("a JSON terminal reply")
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use crate::computer_capability::restore::{
        FrontingMode, FrontingPurpose, RestoreHost, RestoreObligation,
    };
    use std::sync::Mutex;

    #[tokio::test]
    async fn a_probe_call_installs_the_terminal_needed_by_temporary_fronting() {
        assert!(TerminalArbiter::current().is_none());
        let calls = DeskProbeCalls::default();
        let reply = calls
            .serve("computer.keys", |cancel| async move {
                assert!(!cancel.is_cancelled());
                assert!(TerminalArbiter::current().is_some());
                json!({"outcome": "completed"})
            })
            .await;
        assert_eq!(reply, json!({"outcome": "completed"}));
        assert!(TerminalArbiter::current().is_none());
    }

    struct Screen {
        front: u32,
        events: Vec<&'static str>,
    }

    struct FakeHost(Arc<Mutex<Screen>>);

    impl RestoreHost for FakeHost {
        fn now_ms(&mut self) -> u64 {
            10
        }

        fn pause_ms(&mut self, _: u64) {}

        fn frontmost_pid(&mut self) -> Option<u32> {
            Some(self.0.lock().unwrap().front)
        }

        fn request_front(&mut self, pid: u32) -> bool {
            let mut screen = self.0.lock().unwrap();
            screen.events.push("restore");
            screen.front = pid;
            true
        }

        fn hardware_input_snapshot(
            &mut self,
        ) -> Option<crate::computer::dispatch::HardwareInputSnapshot> {
            Some(crate::computer::dispatch::HardwareInputSnapshot {
                coverage_start_ms: 0,
                last_input_ms: None,
            })
        }
    }

    #[tokio::test]
    async fn probe_terminal_cleanup_releases_and_reports_a_front_that_nobody_decided() {
        let screen = Arc::new(Mutex::new(Screen {
            front: 200,
            events: Vec::new(),
        }));
        let worker_screen = Arc::clone(&screen);
        let reply = DeskProbeCalls::default()
            .serve("computer.keys", |_| async move {
                let terminal = TerminalArbiter::current().unwrap();
                let cell = terminal
                    .register_restore(RestoreObligation {
                        previous_pid: 100,
                        target_pid: 200,
                        target_name: "scratch".into(),
                        mode: FrontingMode::Background,
                        purpose: FrontingPurpose::NeedsFront,
                        lock: Box::new(()),
                        host: Box::new(FakeHost(Arc::clone(&worker_screen))),
                        gate: None,
                    })
                    .unwrap();
                assert!(cell.begin_front_attempt(10));
                cell.front_attempt_returned();
                terminal.set_release(async move {
                    worker_screen.lock().unwrap().events.push("release");
                    crate::HeldState::Released
                });
                json!({"outcome": "completed"})
            })
            .await;
        // Only the thread that fronted may restore. Its call ended without
        // doing so, so the reply says that the target was left in front.
        assert_eq!(reply["fronting"]["restore"], "failed");
        let screen = screen.lock().unwrap();
        assert_eq!(screen.front, 200);
        assert_eq!(screen.events, ["release"]);
    }
}
