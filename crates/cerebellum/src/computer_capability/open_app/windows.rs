use super::{AppStateSource, InstalledApp, OpenAppError, ResolvedInstalled, Value};
use crate::computer_capability::{fronting::Fronting, target_resolution::names_in_part};
use crate::registration::{LaunchConnection, LaunchRoute};
use crate::terminal_arbiter::windows_launch::creation::{
    CreateError, CreationEvidence, CreationWaiter, DaemonCreation, ResumeAuthority,
};
use crate::terminal_arbiter::windows_launch::LaunchPermit;
use cerebellum_ability::label::app_name_or_identity;
use cerebellum_computer::app_state::source::{
    AppStateReadError, DaemonCreated, OpenAppBounds, OpenedApp, RunningAppInstance,
    WindowsLaunchGate, WindowsResumeFailure,
};
use cerebellum_computer::app_state::LaunchLatch;
use cerebellum_computer::platform::windows::{fronting::BackgroundForeground, identity::Principal};
use serde_json::json;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

const SESSION_WRITABLE_REMEDY: &str = "Can't be opened from the app list. Ask the person to start it; once it runs, it can be approved for this session.";

pub(super) enum WorkerLaunch {
    InJob(ResumeGate),
    Refused,
    Daemon(DaemonCreation, LaunchConnection, Arc<ResumeEvidence>),
    #[cfg(test)]
    Script(DaemonCreation, Arc<ResumeEvidence>, LaunchScript),
}

#[cfg(test)]
pub(in crate::computer_capability) type LaunchScript =
    Box<dyn FnOnce(DaemonCreation, Arc<ResumeEvidence>) -> Result<OpenedApp, OpenAppError> + Send>;

pub(super) struct Attempt {
    pub(super) worker: WorkerLaunch,
    pub(super) evidence: Arc<ResumeEvidence>,
    // Dropping this waiter prevents a detached worker from creating or resuming.
    pub(super) waiter: Option<CreationWaiter>,
}

impl Attempt {
    pub(super) fn prepare(
        route: LaunchRoute,
        work: &super::super::quarantine::CallWork,
        cancel: &crate::CancelHandle,
        deadline: Instant,
        #[cfg(test)] script: Option<LaunchScript>,
    ) -> Result<Self, CreateError> {
        let terminal = work.terminal.clone();
        #[cfg(test)]
        if let Some(script) = script {
            let (attempt, waiter) =
                DaemonCreation::capture(terminal, cancel.clone(), deadline, deadline)?;
            let creation = waiter.evidence();
            let evidence = Arc::new(ResumeEvidence::new(creation.latch.clone(), Some(creation)));
            return Ok(Self {
                worker: WorkerLaunch::Script(attempt, evidence.clone(), script),
                evidence,
                waiter: Some(waiter),
            });
        }
        if let LaunchRoute::Daemon(connection) = route {
            let (attempt, waiter) =
                DaemonCreation::capture(terminal, cancel.clone(), deadline, deadline)?;
            let creation = waiter.evidence();
            let evidence = Arc::new(ResumeEvidence::new(creation.latch.clone(), Some(creation)));
            return Ok(Self {
                worker: WorkerLaunch::Daemon(attempt, connection, evidence.clone()),
                evidence,
                waiter: Some(waiter),
            });
        }
        let evidence = Arc::new(ResumeEvidence::new(super::arm_launch(work, cancel), None));
        let worker = match route {
            LaunchRoute::InJob => WorkerLaunch::InJob(ResumeGate::prepare(
                terminal,
                cancel.clone(),
                evidence.clone(),
                deadline,
            )),
            LaunchRoute::Refused => {
                if let Some(terminal) = terminal {
                    terminal.prepare_windows_launch();
                }
                WorkerLaunch::Refused
            }
            LaunchRoute::Daemon(_) => unreachable!(),
        };
        Ok(Self {
            worker,
            evidence,
            waiter: None,
        })
    }
}

impl WorkerLaunch {
    pub(super) fn is_daemon(&self) -> bool {
        #[cfg(test)]
        if matches!(self, Self::Script(..)) {
            return true;
        }
        matches!(self, Self::Daemon(..))
    }

    pub(super) fn open(
        self,
        source: &dyn AppStateSource,
        app: &InstalledApp,
        bounds: OpenAppBounds,
    ) -> (Result<OpenedApp, OpenAppError>, bool) {
        match self {
            #[cfg(test)]
            Self::Script(attempt, evidence, script) => (script(attempt, evidence), false),
            Self::InJob(gate) => (source.open_app_with_resume_gate(app, bounds, &gate), true),
            Self::Refused => (Err(OpenAppError::Failed), false),
            Self::Daemon(attempt, connection, evidence) => (
                source.open_app_with_daemon(
                    app,
                    bounds,
                    Box::new(move |path, end| {
                        create_suspended_with_daemon(
                            attempt.limit_process_deadline(end),
                            &connection,
                            daemon_request(path)?,
                            evidence,
                        )
                    }),
                ),
                false,
            ),
        }
    }
}

fn daemon_request(
    path: &std::path::Path,
) -> Result<subc_protocol::session::AppLaunchSuspended, OpenAppError> {
    if !path.is_absolute() {
        return Err(OpenAppError::Failed);
    }
    let image = path.to_str().ok_or(OpenAppError::Failed)?.to_owned();
    let working_directory = path
        .parent()
        .and_then(std::path::Path::to_str)
        .ok_or(OpenAppError::Failed)?
        .to_owned();
    Ok(subc_protocol::session::AppLaunchSuspended {
        image,
        arguments: Vec::new(),
        working_directory,
    })
}

fn create_suspended_with_daemon(
    launch: DaemonCreation,
    connection: &LaunchConnection,
    request: subc_protocol::session::AppLaunchSuspended,
    evidence: Arc<ResumeEvidence>,
) -> Result<DaemonCreated, OpenAppError> {
    let (sent, cleanup) = launch.handoff(
        || connection.reserve_create(request),
        |prepared, cleanup| {
            prepared
                .handoff(|| cleanup.commit())
                .ok_or(CreateError::Failed)?
        },
    )?;
    let (app, cleanup) = cleanup.receive(|wait| sent.receive(wait))?;
    let deadline = cleanup.deadline();
    let gate = Box::new(daemon_resume_gate(&cleanup, evidence));
    Ok(DaemonCreated {
        app,
        sent,
        cleanup: Box::new(cleanup.into_cleanup()),
        gate,
        deadline,
    })
}

pub(in crate::computer_capability) fn daemon_resume_gate(
    cleanup: &crate::terminal_arbiter::windows_launch::creation::CreationCleanupGuard,
    evidence: Arc<ResumeEvidence>,
) -> impl WindowsLaunchGate + use<> {
    ResumeGate {
        authority: Authority::Daemon(cleanup.resume_authority()),
        evidence,
        refusal: OnceLock::new(),
    }
}

impl From<CreateError> for OpenAppError {
    fn from(error: CreateError) -> Self {
        match error {
            CreateError::Failed => Self::Failed,
            CreateError::Stopped => Self::StoppedBeforeResume,
            CreateError::TimedOut => Self::TimedOut,
        }
    }
}

pub(super) struct ResumeGate {
    authority: Authority,
    evidence: Arc<ResumeEvidence>,
    refusal: OnceLock<CreateError>,
}

enum Authority {
    InJob {
        terminal: Option<(Arc<crate::TerminalArbiter>, LaunchPermit)>,
        cancel: crate::CancelHandle,
        deadline: Instant,
    },
    Daemon(ResumeAuthority),
}

pub(in crate::computer_capability) struct ResumeEvidence {
    pub(super) latch: Arc<LaunchLatch>,
    creation: Option<CreationEvidence>,
    exit_unconfirmed: AtomicBool,
    possible_resume: AtomicBool,
    not_resumed: AtomicBool,
}

impl ResumeEvidence {
    fn new(latch: Arc<LaunchLatch>, creation: Option<CreationEvidence>) -> Self {
        Self {
            latch,
            creation,
            exit_unconfirmed: AtomicBool::new(false),
            possible_resume: AtomicBool::new(false),
            not_resumed: AtomicBool::new(false),
        }
    }

    pub(super) fn exit_unconfirmed(&self) -> bool {
        self.exit_unconfirmed.load(Ordering::Acquire)
            || self
                .creation
                .as_ref()
                .is_some_and(CreationEvidence::exit_unconfirmed)
    }

    pub(super) fn resume_may_have_run(&self) -> bool {
        // A worker can unwind after admission without reporting a native
        // result. Only a definite NotResumed can clear that uncertainty.
        self.possible_resume.load(Ordering::Acquire)
            || (self.latch.started() && !self.not_resumed.load(Ordering::Acquire))
    }

    pub(super) fn interrupted_worker(&self) -> OpenAppError {
        if self.resume_may_have_run() {
            OpenAppError::ResumeOutcomeUnknown
        } else if self.not_resumed.load(Ordering::Acquire) {
            OpenAppError::ResumeFailed
        } else {
            OpenAppError::Failed
        }
    }
}

impl ResumeGate {
    pub(super) fn prepare(
        terminal: Option<Arc<crate::TerminalArbiter>>,
        cancel: crate::CancelHandle,
        evidence: Arc<ResumeEvidence>,
        deadline: Instant,
    ) -> Self {
        let terminal = terminal.map(|terminal| {
            let permit = terminal.prepare_windows_launch();
            (terminal, permit)
        });
        Self {
            authority: Authority::InJob {
                terminal,
                cancel,
                deadline,
            },
            evidence,
            refusal: OnceLock::new(),
        }
    }

    fn in_job_terminal(&self) -> Option<&(Arc<crate::TerminalArbiter>, LaunchPermit)> {
        match &self.authority {
            Authority::InJob { terminal, .. } => terminal.as_ref(),
            Authority::Daemon(_) => None,
        }
    }
}

impl WindowsLaunchGate for ResumeGate {
    fn begin_creation(&self) -> bool {
        let Authority::InJob {
            terminal,
            cancel,
            deadline,
        } = &self.authority
        else {
            return false;
        };
        !cancel.is_cancelled()
            && Instant::now() < *deadline
            && terminal
                .as_ref()
                .is_none_or(|(terminal, permit)| terminal.begin_windows_creation(*permit))
    }

    fn refuse_image(&self) {
        if let Authority::Daemon(authority) = &self.authority {
            authority.refuse_image();
        } else if let Some((terminal, permit)) = self.in_job_terminal() {
            terminal.refuse_windows_launch_image(*permit);
        }
    }

    fn resume(
        &self,
        native: &mut dyn FnMut() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        let mut run = || {
            let result = native();
            if result == Err(WindowsResumeFailure::NotResumed) {
                self.evidence.not_resumed.store(true, Ordering::Release);
            }
            result
        };
        match &self.authority {
            Authority::Daemon(authority) => match authority.resume(run) {
                Ok(result) => Some(result),
                Err(error) => {
                    let _ = self.refusal.set(error);
                    None
                }
            },
            Authority::InJob {
                terminal,
                cancel,
                deadline,
            } => {
                if cancel.is_cancelled() || Instant::now() >= *deadline {
                    self.evidence.latch.stop();
                    return None;
                }
                if let Some((terminal, permit)) = terminal {
                    terminal.resume_windows_launch(*permit, run)
                } else if self.evidence.latch.start() {
                    let result = run();
                    self.evidence.latch.complete();
                    Some(result)
                } else {
                    None
                }
            }
        }
    }

    fn resume_refusal(&self) -> OpenAppError {
        self.refusal
            .get()
            .copied()
            .unwrap_or(CreateError::Stopped)
            .into()
    }

    fn note_possible_resume(&self) {
        self.evidence.possible_resume.store(true, Ordering::Release);
        if let Some(creation) = &self.evidence.creation {
            creation.transfer_runnable_child();
        }
    }

    fn unconfirmed_exit(&self) {
        self.evidence
            .exit_unconfirmed
            .store(true, Ordering::Release);
        if let Some((terminal, permit)) = self.in_job_terminal() {
            terminal.note_unconfirmed_windows_exit(*permit);
        }
    }

    fn creation_released(&self) {
        if let Some((terminal, permit)) = self.in_job_terminal() {
            terminal.release_windows_creation(*permit);
        }
    }
}

pub(super) fn consent_name(app: &InstalledApp) -> String {
    // Cut the name before facts about the program are joined to it.
    let name = app_name_or_identity(&app.name, &app.bundle_identity);
    match app.bundle_identity.parse::<Principal>() {
        Ok(Principal::Signed {
            cn,
            organization,
            program,
            ..
        }) => {
            let subject = [cn, organization]
                .into_iter()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            format!("{name} (any program this publisher, {subject}, signs as {program})")
        }
        _ => name,
    }
}

pub(super) fn sample() -> BackgroundForeground {
    BackgroundForeground::sample()
}

pub(super) fn foreground_change(
    before: BackgroundForeground,
    admitted: bool,
    process: Option<(u32, u64)>,
    principal: &str,
    deadline: Instant,
) -> Option<Fronting> {
    before
        .after_launch(
            admitted,
            process,
            principal,
            crate::computer_capability::windows_identity::blocked,
            deadline,
        )
        .map(Fronting::windows_background)
}

pub(super) fn without_packages(apps: &[InstalledApp]) -> Cow<'_, [InstalledApp]> {
    let packaged =
        |app: &InstalledApp| matches!(app.bundle_identity.parse(), Ok(Principal::Packaged { .. }));
    if apps.iter().any(packaged) {
        Cow::Owned(apps.iter().filter(|app| !packaged(app)).cloned().collect())
    } else {
        Cow::Borrowed(apps)
    }
}

pub(super) fn resolve(
    target: &str,
    apps: &[InstalledApp],
    source: &dyn AppStateSource,
) -> Result<ResolvedInstalled, Value> {
    let entries = apps.iter().filter_map(|app| {
        let entry = app.windows_entry.as_ref()?;
        Some(Entry {
            app,
            executable_name: entry.executable_name(),
            session_writable: entry.session_writable(),
        })
    });
    resolve_entries(target, entries, |name| source.running_app_instances(name))
}

#[derive(Clone, Copy)]
struct Entry<'a> {
    app: &'a InstalledApp,
    executable_name: Option<&'a str>,
    session_writable: bool,
}

fn resolve_entries<'a>(
    target: &str,
    entries: impl Iterator<Item = Entry<'a>> + Clone,
    running: impl FnOnce(&str) -> Result<Vec<RunningAppInstance>, AppStateReadError>,
) -> Result<ResolvedInstalled, Value> {
    let wanted = target.trim();
    let canonical = wanted.parse::<Principal>().ok();
    let mut matches: Vec<_> = entries
        .clone()
        .filter(|entry| {
            let app = entry.app;
            let Ok(principal) = app.bundle_identity.parse::<Principal>() else {
                return false;
            };
            if let Some(canonical) = &canonical {
                return canonical == &principal;
            }
            app.name.trim().eq_ignore_ascii_case(wanted)
                || entry
                    .executable_name
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
                || principal
                    .executable()
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        })
        .collect();
    if canonical.is_none() && matches.is_empty() {
        matches = entries
            .filter(|entry| names_in_part(&entry.app.name, wanted))
            .collect();
    }
    match matches.as_slice() {
        [] => Err(
            json!({"outcome":"no_installed_app_named", "target":wanted, "remedy":"list_apps shows installed applications; use an exact name or app identity"}),
        ),
        [entry] => {
            let app = entry.app;
            if entry.session_writable {
                return Err(json!({
                    "outcome": "launch_failed",
                    "detail": {"reason": "app_install_session_writable"},
                    "remedy": SESSION_WRITABLE_REMEDY,
                }));
            }
            let instances = running(&app.bundle_identity)
                .map_err(|_| json!({"outcome":"launch_failed", "remedy":"Running applications could not be checked; use list_apps before retrying."}))?;
            match instances.as_slice() {
                [] => Ok(ResolvedInstalled {
                    app: app.clone(),
                    running: None,
                }),
                [instance] => Ok(ResolvedInstalled {
                    app: app.clone(),
                    running: Some(instance.process.clone()),
                }),
                _ => Err(
                    json!({"outcome":"ambiguous_app", "target":wanted, "candidates":[{"name":app.name,"bundle_identity":app.bundle_identity}], "remedy":"Multiple instances are running. Ask the person to close extra instances, then retry."}),
                ),
            }
        }
        _ => Err(
            json!({"outcome":"ambiguous_app", "target":wanted, "candidates":matches.iter().map(|entry| json!({"name":entry.app.name,"bundle_identity":entry.app.bundle_identity})).collect::<Vec<_>>(), "remedy":"Several installed applications match. Use a unique app identity or ask the person which to open."}),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, image: &str, hash: u8) -> InstalledApp {
        InstalledApp {
            name: name.into(),
            bundle_identity: Principal::Unsigned {
                sha256: [hash; 32],
                image_name: image.into(),
            }
            .to_string(),
            path: format!(r"C:\fixtures\{name}.lnk").into(),
            version: None,
            build_version: None,
            windows_entry: None,
        }
    }

    #[test]
    fn windows_open_app_cuts_a_long_name_before_the_publisher_is_added() {
        let mut long = app(&"x".repeat(300), "editor.exe", 1);
        let cut = format!("{}…", "x".repeat(117));
        assert_eq!(consent_name(&long), cut);
        long.bundle_identity = Principal::Signed {
            root: [1; 32],
            cn: "Publisher".into(),
            organization: String::new(),
            program: "editor.exe".into(),
        }
        .to_string();
        assert_eq!(
            consent_name(&long),
            format!("{cut} (any program this publisher, Publisher, signs as editor.exe)")
        );
    }

    #[test]
    fn windows_open_app_session_writable_only_match_is_not_launchable() {
        let writable = app("Writable Editor", "VerifiedEditor.exe", 1);
        let entry = Entry {
            app: &writable,
            executable_name: Some("Editor.exe"),
            session_writable: true,
        };
        for target in [
            "Writable Editor",
            "Editor.exe",
            "VerifiedEditor.exe",
            "Writable",
            &writable.bundle_identity,
        ] {
            let reply = resolve_entries(target, [entry].into_iter(), |_| {
                panic!("a verified writable app must be refused before running-instance lookup")
            })
            .err()
            .expect("a writable installed match must not be launchable");
            assert_eq!(reply["outcome"], "launch_failed", "{reply}");
            assert_eq!(
                reply["detail"]["reason"], "app_install_session_writable",
                "{reply}"
            );
            assert_eq!(
                reply["remedy"],
                "Can't be opened from the app list. Ask the person to start it; once it runs, it can be approved for this session.",
                "{reply}"
            );
        }
    }

    #[test]
    fn windows_open_app_session_writable_and_launchable_are_ambiguous() {
        let writable = app("Editor", "WritableEditor.exe", 1);
        let launchable = app("Editor", "LaunchableEditor.exe", 2);
        let entries = [
            Entry {
                app: &writable,
                executable_name: None,
                session_writable: true,
            },
            Entry {
                app: &launchable,
                executable_name: None,
                session_writable: false,
            },
        ];
        let reply = resolve_entries("Editor", entries.into_iter(), |_| {
            panic!("two verified matches cannot select one program")
        })
        .err()
        .unwrap();
        assert_eq!(reply["outcome"], "ambiguous_app", "{reply}");
        assert_eq!(
            reply["candidates"][0]["bundle_identity"],
            writable.bundle_identity
        );
        assert_eq!(
            reply["candidates"][1]["bundle_identity"],
            launchable.bundle_identity
        );
    }

    #[test]
    fn windows_open_app_session_writable_does_not_block_an_unrelated_match() {
        let writable = app("Writable Editor", "WritableEditor.exe", 1);
        let unrelated = app("Unrelated", "Unrelated.exe", 2);
        let entries = [
            Entry {
                app: &writable,
                executable_name: None,
                session_writable: true,
            },
            Entry {
                app: &unrelated,
                executable_name: None,
                session_writable: false,
            },
        ];
        let resolved = resolve_entries("Unrelated", entries.into_iter(), |identity| {
            assert_eq!(identity, unrelated.bundle_identity);
            Ok(Vec::new())
        })
        .unwrap();
        assert_eq!(resolved.app.bundle_identity, unrelated.bundle_identity);
    }
}
