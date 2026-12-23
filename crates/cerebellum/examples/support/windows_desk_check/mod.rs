use std::{
    env, fs,
    io::{self, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use cerebellum::{
    cingulate_client::{
        desk::ConsentDesk,
        live_call::{LiveCall, NotLive},
    },
    computer_grants::{AlwaysOpenRoute, ConsentContext, GrantCaller, QuestionCarrier},
    desk_probe::DeskProbeCalls,
    scope_watch::ScopeKey,
};
use cerebellum_computer::platform::windows::{identity, launch::desk_probe as launch_trace};
use cerebellum_core::{
    clock::SystemClock,
    dispatch::{DispatchTimingState, InFlightGuard},
    identity::SessionKind,
    journal::JournalIdentity,
};
use cerebellum_windows::{foreground_window_number, window_identity_facts, window_owner};
use serde_json::{json, Value};
use subc_protocol::{
    scope::{ScopeAttributes, ScopeKind, ScopeStamp},
    Principal,
};

use crate::allowing_cingulate::AllowingCingulate;

mod fixture;
mod front;
mod front_by_keys;
mod handoff;
mod input_rows;
mod lock_screen;
mod packaged;
mod raw_input;
mod rows;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const CALLER: &str = "windows-desk-check";
const COMMIT: &str = match option_env!("CK_WINDOWS_DESK_COMMIT") {
    Some(commit) => commit,
    None => "unbound",
};
const REVIEWS: [(&str, Option<&str>, Option<&str>); 8] = [
    (
        "A",
        option_env!("CEREBELLUM_WINDOWS_APP_IDENTITY_REVIEW_REVISION"),
        Some("desk-check-only/app-identity"),
    ),
    (
        "L",
        option_env!("CEREBELLUM_WINDOWS_APP_LAUNCH_REVIEW_REVISION"),
        Some("desk-check-only/l"),
    ),
    (
        "S",
        option_env!("CEREBELLUM_WINDOWS_APP_STATE_REVIEW_REVISION"),
        Some("desk-check-only/s"),
    ),
    (
        "C",
        option_env!("CEREBELLUM_WINDOWS_CAPTURE_REVIEW_REVISION"),
        Some("desk-check-only/c"),
    ),
    (
        "E",
        option_env!("CEREBELLUM_WINDOWS_ELEMENT_ADDRESSED_REVIEW_REVISION"),
        Some("desk-check-only/e"),
    ),
    (
        "F",
        option_env!("CEREBELLUM_WINDOWS_FRONTING_REVIEW_REVISION"),
        Some("desk-check-only/f"),
    ),
    (
        "I",
        option_env!("CEREBELLUM_WINDOWS_INPUT_BRACKET_REVIEW_REVISION"),
        Some("desk-check-only/i"),
    ),
    (
        "T",
        option_env!("CEREBELLUM_WINDOWS_TAKEOVER_REVIEW_REVISION"),
        Some("desk-check-only/t"),
    ),
];

struct Run {
    trace: cerebellum_windows::desk_trace::Trace,
    scratch: PathBuf,
    log: fs::File,
    failures: usize,
    operator_handoff: bool,
    front_by_keys: bool,
    checkpoints: crate::setup::ManualCheckpoints,
    image_phase: Option<Duration>,
    /// Write only the trace steps that tell what was heard of the person.
    only_input_steps: bool,
}

impl Run {
    fn scratch() -> Result<PathBuf> {
        if !matches!(
            cerebellum_windows::current_session_provenance(),
            cerebellum_windows::SessionProvenance::Console { session_id: 1.. }
        ) || cerebellum_windows::input_desktop_name()?.as_str() != "Default"
            || !cerebellum_windows::current_process_token_facts()
                .is_some_and(|token| !token.elevated && token.integrity_rid == 0x2000)
        {
            return Err(
                "a medium-integrity process on the active Default console desktop is required"
                    .into(),
            );
        }
        let scratch =
            PathBuf::from(env::var_os("XDG_DATA_HOME").ok_or("XDG_DATA_HOME is required")?);
        let exe = env::current_exe()?;
        let parent = PathBuf::from(env::var_os("ProgramData").ok_or("ProgramData is required")?)
            .join("cereb-desk");
        if scratch.parent() != Some(parent.as_path()) || exe.parent() != Some(scratch.as_path()) {
            return Err(
                "run the staged probe from its private ProgramData/cereb-desk directory".into(),
            );
        }
        for component in [&parent, &scratch] {
            let metadata = fs::symlink_metadata(component)?;
            if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
                return Err("scratch root and directory must not be reparse points".into());
            }
        }
        fixture::require_private_directory(&scratch)?;
        Ok(scratch)
    }

    fn prepare(operator_handoff: bool) -> Result<Self> {
        let scratch = Self::scratch()?;
        let log = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(scratch.join("run-windows.log"))?;
        Ok(Self {
            trace: Default::default(),
            scratch,
            log,
            failures: 0,
            operator_handoff,
            front_by_keys: false,
            checkpoints: Default::default(),
            image_phase: None,
            only_input_steps: false,
        })
    }

    fn line(&mut self, message: std::fmt::Arguments<'_>) -> io::Result<()> {
        writeln!(self.log, "{message}")?;
        self.log.flush()
    }

    fn begin_checkpoint(
        &mut self,
        checkpoint: crate::setup::Checkpoint,
        instruction: String,
        bound: Duration,
    ) -> io::Result<usize> {
        self.checkpoints
            .begin(&mut self.log, checkpoint, instruction, bound)
    }

    fn skip_checkpoint(
        &mut self,
        checkpoint: crate::setup::Checkpoint,
        reason: std::fmt::Arguments<'_>,
    ) -> io::Result<()> {
        if self.operator_handoff {
            self.checkpoints.skip(&mut self.log, checkpoint, reason)?;
        }
        Ok(())
    }

    fn trace_lines(&mut self) -> io::Result<()> {
        let (omitted, events) = self.trace.drain();
        if omitted != 0 {
            self.line(format_args!("  trace: {omitted} older steps omitted"))?;
        }
        for event in events {
            const INPUT: [&str; 5] = [
                "input_",
                "front.",
                "person_watch.",
                "person_check.",
                "pointer.",
            ];
            if self.only_input_steps && !INPUT.iter().any(|step| event.step().starts_with(step)) {
                continue;
            }
            self.line(format_args!("  {event}"))?;
        }
        Ok(())
    }

    fn row(
        &mut self,
        id: &str,
        app: &str,
        pass: bool,
        detail: std::fmt::Arguments<'_>,
    ) -> io::Result<()> {
        self.failures += usize::from(!pass);
        let outcome = if pass { "PASS" } else { "FAIL" };
        self.line(format_args!(
            "{id} {outcome} commit={COMMIT} app={app} {detail}"
        ))
    }
}

struct Carrier {
    desk: Arc<ConsentDesk>,
    guard: Arc<InFlightGuard>,
    stamp: ScopeStamp,
}

impl Carrier {
    fn grant_caller(&self) -> GrantCaller {
        // A running-process approval is bound to the same session scope as its card.
        let mut caller = GrantCaller::new(CALLER.into(), CALLER.into(), false);
        caller.scope = Some(ScopeKey::from_stamp(&self.stamp));
        caller
    }
}

impl QuestionCarrier for Carrier {
    fn desk(&self) -> Arc<ConsentDesk> {
        Arc::clone(&self.desk)
    }
    fn live(&self) -> std::result::Result<LiveCall, NotLive> {
        LiveCall::from_inbound(Some(&self.stamp), &self.guard, Arc::new(AlwaysOpenRoute))
    }
}

struct Probe {
    calls: DeskProbeCalls,
    route: Arc<AllowingCingulate>,
    carrier: Arc<Carrier>,
    _drain: tokio::sync::watch::Sender<bool>,
    drain: tokio::sync::watch::Receiver<bool>,
}

impl Probe {
    fn new() -> Result<Self> {
        // Unit tests never assemble the live Windows plane. Test builds carry
        // none of the CEREBELLUM_WINDOWS_*_REVIEW_REVISION build bindings, so
        // the default `DeskProbeCalls` refuses every row without acting.
        #[cfg(test)]
        let calls = DeskProbeCalls::default();
        #[cfg(not(test))]
        let calls = DeskProbeCalls::windows()?;
        Ok(Self::with_calls(calls))
    }

    fn with_calls(calls: DeskProbeCalls) -> Self {
        let route = Arc::new(AllowingCingulate::new("el_windows_desk_"));
        let desk = Arc::new(ConsentDesk::new(route.clone()));
        let clock = SystemClock::new();
        let timing = Arc::new(DispatchTimingState::new(&clock));
        let carrier = Arc::new(Carrier {
            desk: Arc::clone(&desk),
            guard: Arc::new(timing.enter(&clock)),
            stamp: ScopeStamp::new(
                Principal::Reserved {
                    module_id: "prefrontal-core".into(),
                },
                CALLER,
                1,
                ScopeKind::Ephemeral,
            )
            .with_attributes(ScopeAttributes::new().with_agent_id(Some(CALLER.into())))
            .with_owner_authorized(true),
        });
        let (_drain, drain) = tokio::sync::watch::channel(false);
        Self {
            calls: calls.with_consent_desk(desk),
            carrier,
            route,
            _drain,
            drain,
        }
    }

    async fn call(
        &self,
        run: &mut Run,
        label: &str,
        name: &'static str,
        args: Value,
        stop: bool,
    ) -> Result<Value> {
        let began = Instant::now();
        let reply = Box::pin(self.reply(run, name, args, stop)).await;
        let mut summary = reply.clone();
        if let Some(fields) = summary.as_object_mut() {
            if let Some(tree) = fields.remove("state_text") {
                fields.insert(
                    "state_text_bytes".into(),
                    json!(tree.as_str().map_or(0, str::len)),
                );
            }
            if let Some(image) = fields.get_mut("image").and_then(Value::as_object_mut) {
                image.remove("data_b64");
            }
        }
        let cards = std::mem::take(&mut *self.route.cards().lock().unwrap());
        run.line(format_args!(
            "  {label} {name} elapsed_ms={} reply={summary} cards={}",
            began.elapsed().as_millis(),
            json!(cards)
        ))?;
        run.trace_lines()?;
        Ok(reply)
    }

    /// Serve one computer call and return its reply without logging it. Its
    /// trace steps stay in `run.trace` and its cards in `route.cards()`.
    async fn reply(&self, run: &mut Run, name: &'static str, args: Value, stop: bool) -> Value {
        let trace = run.trace.clone();
        let (reply, image_phase) = self.serve(&trace, name, args, stop).await;
        run.image_phase = image_phase;
        reply
    }

    /// Serve one computer call without borrowing the run, so two calls can be
    /// in flight at once.
    async fn serve(
        &self,
        trace: &cerebellum_windows::desk_trace::Trace,
        name: &'static str,
        args: Value,
        stop: bool,
    ) -> (Value, Option<Duration>) {
        let identity = JournalIdentity {
            witness: cerebellum_core::dispatch_witness::DispatchWitness::armed(),
            principal: CALLER.into(),
            conversation_key: CALLER.into(),
            agent_project_id: CALLER.into(),
            session_kind: SessionKind::Primary,
            origin: Default::default(),
            computer_order: None,
        };
        let consent = ConsentContext::new(
            self.carrier.grant_caller(),
            Some(self.carrier.clone()),
            Arc::new(AlwaysOpenRoute),
            self.drain.clone(),
            None,
        );
        // An unoptimized build gives every awaited future its own stack slot
        // in each enclosing poll frame, so an unboxed serve future would be
        // copied into this call, every row function and the runtime's
        // block_on frames. Boxing keeps only a pointer in those frames.
        let observe_image = name == "computer.read_state" && args["include_image"] == true;
        trace
            .scope(name, async {
                if stop {
                    (
                        Box::pin(self.calls.stop_windows_launch(args, identity, consent)).await,
                        None,
                    )
                } else {
                    let call = Box::pin(self.calls.serve_windows(name, args, identity, consent));
                    if observe_image {
                        cerebellum::desk_probe::windows_image_phase(call).await
                    } else {
                        (call.await, None)
                    }
                }
            })
            .await
    }
}

/// Stack for the thread that runs the checklist, instead of the 1 MiB that
/// Windows gives the main thread. Production serves each route on a Tokio
/// worker thread, which has 2 MiB by default. The checklist polls that same
/// route beneath its own row and trace futures, measured at about 125 KiB of
/// poll frames in this unoptimized build, so it gets twice the worker stack.
const CHECK_STACK_BYTES: usize = 4 * 1024 * 1024;

/// Which unattended run the desk script asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// The launch, state, element, capture and fronting rows.
    Checklist,
    /// `--packaged-apps`: the packaged-app rows in `packaged.rs`.
    PackagedApps,
    /// `--lock-screen`: the locked-session rows in `lock_screen.rs`.
    LockScreen,
}

/// Poll the phase's checks through a multi-threaded runtime on a thread of
/// its own with the given stack.
fn run_check(run: &mut Run, stack_bytes: usize, phase: Phase) -> Result<()> {
    std::thread::scope(|scope| -> Result<()> {
        let check = std::thread::Builder::new()
            .name("windows-desk-check".into())
            .stack_size(stack_bytes)
            .spawn_scoped(scope, || -> std::result::Result<(), String> {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .map_err(|error| error.to_string())?;
                match phase {
                    Phase::Checklist => runtime.block_on(rows::check(run)),
                    Phase::PackagedApps => runtime.block_on(packaged::check(run)),
                    Phase::LockScreen => runtime.block_on(lock_screen::check(run)),
                }
                .map_err(|error| error.to_string())
            })?;
        check
            .join()
            .map_err(|_| "the checklist thread panicked")??;
        Ok(())
    })
}

pub(super) fn main() -> i32 {
    crate::setup::run_approved(
        env::var("CK_DESK_PROBE_APPROVED").as_deref() == Ok("1"),
        cerebellum_windows::set_process_per_monitor_v2,
        run_approved,
    )
}

fn run_approved() -> i32 {
    let only_argument = env::args().nth(2).is_none();
    let (operator_handoff, phase) = match env::args().nth(1).as_deref() {
        Some("--operator-handoff") if only_argument => (true, Phase::Checklist),
        Some(front_by_keys::FLAG) if only_argument => (false, Phase::Checklist),
        Some("--packaged-apps") if only_argument => (false, Phase::PackagedApps),
        Some(crate::lock_order::FLAG) if only_argument => (false, Phase::LockScreen),
        Some("--raw-input-attended") if only_argument => {
            let Ok(mut run) = Run::prepare(false) else {
                return 2;
            };
            return match raw_input::run(&mut run) {
                Ok(()) => i32::from(run.failures != 0),
                Err(error) => {
                    let _ = run.line(format_args!("raw_input aborted: {error}"));
                    2
                }
            };
        }
        Some(mode) => return fixture::helper(mode),
        None => (false, Phase::Checklist),
    };
    let Ok(mut run) = Run::prepare(operator_handoff) else {
        return 2;
    };
    run.front_by_keys = env::args().nth(1).as_deref() == Some(front_by_keys::FLAG);
    let result = (|| -> Result<()> {
        let phase_name = match phase {
            Phase::Checklist => "checklist",
            Phase::PackagedApps => "packaged-apps",
            Phase::LockScreen => "lock-screen",
        };
        run.line(format_args!("Windows console desk check commit={COMMIT} phase={phase_name}; production Windows assembly with isolated journal storage"))?;
        if COMMIT.len() != 40 || !COMMIT.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("build with a full CK_WINDOWS_DESK_COMMIT".into());
        }
        for (row, actual, expected) in REVIEWS {
            run.line(format_args!(
                "  binding {row}: {actual:?}; expected={expected:?}"
            ))?;
            if actual != expected {
                return Err("wrong review binding for this checklist".into());
            }
        }
        run_check(&mut run, CHECK_STACK_BYTES, phase)
    })();
    if let Err(error) = result.and_then(|()| run.trace_lines().map_err(Into::into)) {
        use crate::setup::Checkpoint;
        for checkpoint in [Checkpoint::EdgeTextarea, Checkpoint::FixtureTitleBar] {
            let _ = run.skip_checkpoint(checkpoint, format_args!("the checklist aborted: {error}"));
        }
        let _ = run.trace_lines();
        let _ = run.line(format_args!("check aborted: {error}"));
        let _ = run.checkpoints.summary(&mut run.log);
        return 2;
    }
    if run.checkpoints.summary(&mut run.log).is_err() {
        return 2;
    }
    i32::from(run.failures != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_desk_grant_caller_uses_the_probe_card_scope() {
        let probe = Probe::new().unwrap();
        let caller = probe.carrier.grant_caller();
        assert!(caller.scope.unwrap().names(&probe.carrier.stamp));
        assert!(!caller.durable_identity_attested);
    }

    /// Stack budget for the checklist's own row, trace and route layers above
    /// the computer call, leaving the rest of `CHECK_STACK_BYTES` for the call.
    /// The layers measured about 125 KiB in an unoptimized ARM64 build, and
    /// about 936 KiB before the serve futures were boxed.
    const PROBE_LAYERS_STACK_BYTES: usize = 512 * 1024;

    /// Run the probe's own caller, `run_check`, within the layers' budget.
    /// Test builds carry no Windows review bindings, so the default plane
    /// that `Probe::new` uses under test refuses each row before the computer
    /// call, and `rows::check` stops after the launch rows, so no application
    /// starts. An oversized poll frame aborts the whole test binary with a
    /// stack overflow rather than failing this test alone.
    #[test]
    fn windows_desk_check_layers_fit_their_stack_budget() {
        let mut run = Run {
            trace: Default::default(),
            scratch: PathBuf::new(),
            log: fs::OpenOptions::new().write(true).open("NUL").unwrap(),
            failures: 0,
            operator_handoff: false,
            front_by_keys: false,
            checkpoints: Default::default(),
            image_phase: None,
            only_input_steps: false,
        };
        run_check(&mut run, PROBE_LAYERS_STACK_BYTES, Phase::Checklist)
            .expect("the launch rows ran to their end");
    }
}
