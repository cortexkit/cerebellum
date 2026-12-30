use super::{AppStateSource, InstalledApp, LaunchCheck, OpenAppError, ResolvedInstalled, Value};
#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures;
use crate::computer_capability::app_launch::creation::{
    CreateError, CreationEvidence, CreationWaiter, DaemonCreation, ResumeAuthority,
};
use crate::computer_capability::app_launch::{in_job::InJobLaunch, LaunchPermit};
use crate::computer_capability::{
    fronting::Fronting,
    windows_identity::known_publisher,
    windows_identity_card::{program_card_name, program_provenance},
};
use cerebellum_ability::label::app_name_or_identity;
use cerebellum_computer::app_state::source::{
    AppStateReadError, DaemonCreated, OpenAppBounds, OpenedApp, RunningAppInstance,
    WindowsLaunchGate, WindowsResumeFailure,
};
use cerebellum_computer::app_state::LaunchLatch;
use cerebellum_computer::platform::windows::{
    fronting::BackgroundForeground,
    identity::{shared_runtime, Principal},
};
use cerebellum_permissions::computer_grants::AppProvenance;
use serde_json::json;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

/// The remedy for an app whose approval counts only for a running process, so
/// that an approval of a start would never apply to the app that started.
const START_BY_PERSON_REMEDY: &str = "Can't be opened from the app list. Ask the person to start it; once it runs, it can be approved for this session.";

/// Reserves a daemon creation without sending it. The launch worker commits
/// cleanup before handing it off, then waits for the typed reply.
pub trait DaemonLaunch: Send + Sync {
    fn reserve_create(
        &self,
        request: subc_protocol::session::AppLaunchSuspended,
    ) -> Option<cerebellum_windows::PreparedCreate>;
}

#[derive(Clone, Default)]
pub enum LaunchRoute {
    #[default]
    InJob,
    Refused,
    Daemon(Arc<dyn DaemonLaunch>),
}

pub(super) enum WorkerLaunch {
    InJob(ResumeGate),
    Refused,
    Daemon(DaemonCreation, Arc<dyn DaemonLaunch>, Arc<ResumeEvidence>),
    #[cfg(any(test, desktop_fixtures))]
    Script(DaemonCreation, Arc<ResumeEvidence>, LaunchScript),
}

#[cfg(any(test, desktop_fixtures))]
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
        cancel: &cerebellum_permissions::cancel_handle::CancelHandle,
        deadline: Instant,
        check: Arc<LaunchCheck>,
        #[cfg(any(test, desktop_fixtures))] script: Option<LaunchScript>,
    ) -> Result<Self, CreateError> {
        let terminal = work.terminal.clone();
        #[cfg(any(test, desktop_fixtures))]
        if let Some(script) = script {
            let (attempt, waiter) =
                DaemonCreation::capture(terminal, cancel.clone(), deadline, deadline)?;
            let creation = waiter.evidence();
            let evidence = Arc::new(ResumeEvidence::new(
                creation.latch.clone(),
                Some(creation),
                check,
            ));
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
            let evidence = Arc::new(ResumeEvidence::new(
                creation.latch.clone(),
                Some(creation),
                check,
            ));
            return Ok(Self {
                worker: WorkerLaunch::Daemon(attempt, connection, evidence.clone()),
                evidence,
                waiter: Some(waiter),
            });
        }
        let evidence = Arc::new(ResumeEvidence::new(
            super::arm_launch(work, cancel),
            None,
            check,
        ));
        let worker = match route {
            LaunchRoute::InJob => {
                let launch = InJobLaunch::capture(
                    terminal,
                    cancel.clone(),
                    evidence.latch.clone(),
                    deadline,
                )
                .ok_or(CreateError::Stopped)?;
                WorkerLaunch::InJob(ResumeGate::new(Authority::InJob(launch), evidence.clone()))
            }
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
        #[cfg(any(test, desktop_fixtures))]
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
            #[cfg(any(test, desktop_fixtures))]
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
                            connection.as_ref(),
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
    connection: &dyn DaemonLaunch,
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
    cleanup: &crate::computer_capability::app_launch::creation::CreationCleanupGuard,
    evidence: Arc<ResumeEvidence>,
) -> impl WindowsLaunchGate + use<> {
    ResumeGate::new(Authority::Daemon(cleanup.resume_authority()), evidence)
}

impl From<CreateError> for OpenAppError {
    fn from(error: CreateError) -> Self {
        match error {
            CreateError::Failed => Self::Failed,
            CreateError::Stopped => Self::StoppedBeforeResume,
            CreateError::TimedOut => Self::TimedOut,
            CreateError::ProgramUnconfirmed => Self::IdentityMismatch,
        }
    }
}

pub(super) struct ResumeGate {
    authority: Authority,
    evidence: Arc<ResumeEvidence>,
    refusal: OnceLock<CreateError>,
}

enum Authority {
    InJob(InJobLaunch),
    Daemon(ResumeAuthority),
}

pub(in crate::computer_capability) struct ResumeEvidence {
    pub(super) latch: Arc<LaunchLatch>,
    creation: Option<CreationEvidence>,
    check: Arc<LaunchCheck>,
    exit_unconfirmed: AtomicBool,
    possible_resume: AtomicBool,
    not_resumed: AtomicBool,
}

impl ResumeEvidence {
    fn new(
        latch: Arc<LaunchLatch>,
        creation: Option<CreationEvidence>,
        check: Arc<LaunchCheck>,
    ) -> Self {
        Self {
            latch,
            creation,
            check,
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
    fn new(authority: Authority, evidence: Arc<ResumeEvidence>) -> Self {
        Self {
            authority,
            evidence,
            refusal: OnceLock::new(),
        }
    }

    fn in_job_terminal(
        &self,
    ) -> Option<&(
        Arc<dyn crate::computer_capability::call::DesktopCall>,
        LaunchPermit,
    )> {
        match &self.authority {
            Authority::InJob(launch) => launch.terminal(),
            Authority::Daemon(_) => None,
        }
    }
}

impl WindowsLaunchGate for ResumeGate {
    fn begin_creation(&self) -> bool {
        match &self.authority {
            Authority::InJob(launch) => {
                let begun = launch.begin_creation();
                if !begun {
                    let _ = self.refusal.set(launch.refusal());
                }
                begun
            }
            Authority::Daemon(_) => false,
        }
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
        let check = &self.evidence.check;
        let authorize = || check.admit(None);
        let run = |leave| {
            let result = check.effect(leave, native);
            if result == Err(WindowsResumeFailure::NotResumed) {
                self.evidence.not_resumed.store(true, Ordering::Release);
            }
            result
        };
        match &self.authority {
            Authority::Daemon(authority) => match authority.resume_with(authorize, run) {
                Ok(result) => Some(result),
                Err(error) => {
                    let _ = self.refusal.set(error);
                    None
                }
            },
            Authority::InJob(launch) => {
                let resumed = launch.resume_with(authorize, run);
                if resumed.is_none() {
                    let _ = self.refusal.set(launch.refusal());
                }
                resumed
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

/// The publisher and the app of the question before a start, from the same facts as
/// the card of the running program. `None` for an identity that Windows did
/// not read. `app.path` is the shortcut's, so it doesn't name the program.
pub(super) fn provenance(app: &InstalledApp) -> Option<AppProvenance> {
    let principal: Principal = app.bundle_identity.parse().ok()?;
    let files_can_change = app
        .windows_entry
        .as_ref()
        .is_some_and(|entry| entry.session_writable());
    let shown = program_provenance(&principal, None, files_can_change);
    Some(known_publisher(shown, &principal))
}

/// `app.name` is the title of a shortcut, which any program of the person's
/// account can write.
pub(super) fn shown_name(app: &InstalledApp) -> String {
    app.bundle_identity.parse::<Principal>().map_or_else(
        |_| app_name_or_identity(&app.name, &app.bundle_identity),
        |principal| program_card_name(&app.name, &principal),
    )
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

struct Entry<'a> {
    app: &'a InstalledApp,
    executable_name: Option<&'a str>,
    session_writable: bool,
}

fn resolve_entries<'a>(
    target: &str,
    entries: impl Iterator<Item = Entry<'a>>,
    running: impl FnOnce(&str) -> Result<Vec<RunningAppInstance>, AppStateReadError>,
) -> Result<ResolvedInstalled, Value> {
    let wanted = target.trim();
    let canonical = wanted.parse::<Principal>().ok();
    let matches: Vec<_> = entries
        .filter(|entry| {
            let app = entry.app;
            let Ok(principal) = app.bundle_identity.parse::<Principal>() else {
                return false;
            };
            if let Some(canonical) = &canonical {
                return canonical == &principal;
            }
            super::super::target_resolution::same_name(&app.name, wanted)
                || entry
                    .executable_name
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
                || principal
                    .executable()
                    .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
        })
        .collect();
    match matches.as_slice() {
        [] => Err(super::no_installed_app(wanted)),
        [entry] => {
            let app = entry.app;
            // An unsigned program is never started, so the original name that
            // only such a one is asked for doesn't matter here.
            let shared = app
                .bundle_identity
                .parse::<Principal>()
                .is_ok_and(|principal| shared_runtime(&principal, None));
            let refused = if entry.session_writable {
                Some("app_install_session_writable")
            } else {
                shared.then_some("app_is_shared_runtime")
            };
            if let Some(reason) = refused {
                return Err(json!({
                    "outcome": "launch_failed",
                    "detail": {"reason": reason},
                    "remedy": START_BY_PERSON_REMEDY,
                }));
            }
            let instances = running(&app.bundle_identity)
                .map_err(|_| json!({"outcome":"launch_failed", "remedy":"The list of running apps couldn't be read, so nothing was opened. Call list_apps, then try once more."}))?;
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
    use crate::computer_capability::windows_identity::machine_root_digest;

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
    fn windows_open_app_start_question_shows_the_same_facts_as_the_card() {
        let mut shortcut = app("Notepad (part of Windows)", "x.exe", 1);
        assert_eq!(shown_name(&shortcut), "Notepad part of Windows");
        shortcut.name = "\u{3164}".into();
        assert_eq!(shown_name(&shortcut), "x.exe");
        let unsigned = provenance(&shortcut).unwrap();
        assert_eq!(unsigned.publisher, None);
        let signed = Principal::Signed {
            root: machine_root_digest(),
            cn: "Publisher".into(),
            organization: String::new(),
            program: "editor.exe".into(),
        };
        shortcut.bundle_identity = signed.to_string();
        assert_eq!(
            provenance(&shortcut),
            Some(program_provenance(&signed, Some(r"C:\editor.exe"), false))
        );
        shortcut.bundle_identity = "no Windows identity".into();
        assert_eq!(provenance(&shortcut), None);
    }

    #[test]
    fn windows_open_app_session_writable_only_match_is_not_launchable() {
        let writable = app("Writable Editor Tool", "VerifiedEditor.exe", 1);
        let entries = || {
            [Entry {
                app: &writable,
                executable_name: Some("Editor.exe"),
                session_writable: true,
            }]
            .into_iter()
        };
        for target in [
            "Writable Editor Tool",
            "Editor.exe",
            "VerifiedEditor.exe",
            &writable.bundle_identity,
        ] {
            let reply = resolve_entries(target, entries(), |_| {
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
        for target in ["Writable", "Editor"] {
            let reply = resolve_entries(target, entries(), |_| {
                panic!("a partial name must not reach running-instance lookup")
            })
            .err()
            .expect("a partial name must not match the installed app");
            assert_eq!(
                reply["outcome"], "no_installed_app_named",
                "{target}: {reply}"
            );
        }
    }

    #[test]
    fn windows_open_app_never_starts_a_runtime_that_many_apps_share() {
        let mut node = app("Node.js", "node.exe", 1);
        node.bundle_identity = Principal::Signed {
            root: [1; 32],
            cn: "OpenJS Foundation".into(),
            organization: String::new(),
            program: "node.exe".into(),
        }
        .to_string();
        let entry = Entry {
            app: &node,
            executable_name: Some("node.exe"),
            session_writable: false,
        };
        let reply = resolve_entries("Node.js", [entry].into_iter(), |_| {
            panic!("a shared runtime must be refused before running-instance lookup")
        })
        .err()
        .expect("a shared runtime must not be launchable");
        assert_eq!(reply["outcome"], "launch_failed", "{reply}");
        assert_eq!(
            reply["detail"]["reason"], "app_is_shared_runtime",
            "{reply}"
        );
        assert_eq!(reply["remedy"], START_BY_PERSON_REMEDY, "{reply}");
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
