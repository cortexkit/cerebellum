use super::{AppStateSource, InstalledApp, ResolvedInstalled, Value};
use crate::computer_capability::{fronting::Fronting, target_resolution::names_in_part};
use crate::terminal_arbiter::windows_launch::creation::{
    CreateError, CreationCleanupGuard, DaemonCreation,
};
use crate::terminal_arbiter::windows_launch::LaunchPermit;
use cerebellum_computer::app_state::source::{
    AppStateReadError, RunningAppInstance, WindowsLaunchGate, WindowsResumeFailure,
};
use cerebellum_computer::platform::windows::{fronting::BackgroundForeground, identity::Principal};
use serde_json::json;
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

const SESSION_WRITABLE_REMEDY: &str = "Can't be opened from the app list. Ask the person to start it; once it runs, it can be approved for this session.";

/// The returned process and thread handles are not bound to the approved image
/// and cannot use the destructive cleanup for a child created in the module's
/// own job. Dropping this token only closes the handles; the guard reports
/// unconfirmed exit until ownership of cleanup is established.
#[allow(dead_code)] // Not called by the in-job open_app path.
pub(super) struct DaemonCreated {
    pub(super) app: subc_client_rs::app_launch::SuspendedApp,
    pub(super) sent: cerebellum_windows::SentCreate,
    pub(super) cleanup: CreationCleanupGuard,
}

#[allow(dead_code)] // Launch selection still uses the in-job path.
pub(super) fn create_suspended_with_daemon(
    launch: DaemonCreation,
    connection: &crate::registration::LaunchConnection,
    request: subc_protocol::session::AppLaunchSuspended,
) -> Result<DaemonCreated, super::OpenAppError> {
    let (sent, cleanup) = launch.handoff(
        || connection.reserve_create(request),
        |prepared, cleanup| {
            prepared
                .handoff(|| cleanup.commit())
                .ok_or(CreateError::Failed)?
        },
    )?;
    let (app, cleanup) = cleanup.receive(|wait| sent.receive(wait))?;
    Ok(DaemonCreated { app, sent, cleanup })
}

impl From<CreateError> for super::OpenAppError {
    fn from(error: CreateError) -> Self {
        match error {
            CreateError::Failed => Self::Failed,
            CreateError::Stopped => Self::StoppedBeforeResume,
            CreateError::TimedOut => Self::TimedOut,
        }
    }
}

pub(super) struct ResumeGate {
    terminal: Option<(Arc<crate::TerminalArbiter>, LaunchPermit)>,
    cancel: crate::CancelHandle,
    latch: Arc<cerebellum_computer::app_state::LaunchLatch>,
    deadline: Instant,
    exit_unconfirmed: AtomicBool,
    resume_may_have_run: AtomicBool,
}

impl ResumeGate {
    pub(super) fn prepare(
        terminal: Option<Arc<crate::TerminalArbiter>>,
        cancel: crate::CancelHandle,
        latch: Arc<cerebellum_computer::app_state::LaunchLatch>,
        deadline: Instant,
    ) -> Self {
        let terminal = terminal.map(|terminal| {
            let permit = terminal.prepare_windows_launch();
            (terminal, permit)
        });
        Self {
            terminal,
            cancel,
            latch,
            deadline,
            exit_unconfirmed: AtomicBool::new(false),
            resume_may_have_run: AtomicBool::new(false),
        }
    }

    pub(super) fn exit_unconfirmed(&self) -> bool {
        self.exit_unconfirmed.load(Ordering::Acquire)
    }

    pub(super) fn resume_may_have_run(&self) -> bool {
        self.resume_may_have_run.load(Ordering::Acquire)
    }
}

impl WindowsLaunchGate for ResumeGate {
    fn begin_creation(&self) -> bool {
        !self.cancel.is_cancelled()
            && Instant::now() < self.deadline
            && self
                .terminal
                .as_ref()
                .is_none_or(|(terminal, permit)| terminal.begin_windows_creation(*permit))
    }

    fn refuse_image(&self) {
        if let Some((terminal, permit)) = &self.terminal {
            terminal.refuse_windows_launch_image(*permit);
        }
    }

    fn resume(
        &self,
        native: &mut dyn FnMut() -> Result<(), WindowsResumeFailure>,
    ) -> Option<Result<(), WindowsResumeFailure>> {
        if self.cancel.is_cancelled() || Instant::now() >= self.deadline {
            self.latch.stop();
            return None;
        }
        let result = if let Some((terminal, permit)) = &self.terminal {
            terminal.resume_windows_launch(*permit, native)
        } else if self.latch.start() {
            let result = native();
            self.latch.complete();
            Some(result)
        } else {
            None
        };
        if result.is_some_and(|result| result != Err(WindowsResumeFailure::NotResumed)) {
            self.resume_may_have_run.store(true, Ordering::Release);
        }
        result
    }

    fn unconfirmed_exit(&self) {
        self.exit_unconfirmed.store(true, Ordering::Release);
        if let Some((terminal, permit)) = &self.terminal {
            terminal.note_unconfirmed_windows_exit(*permit);
        }
    }

    fn creation_released(&self) {
        if let Some((terminal, permit)) = &self.terminal {
            terminal.release_windows_creation(*permit);
        }
    }
}

pub(super) fn consent_name(app: &InstalledApp) -> String {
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
            format!(
                "{} (any program this publisher, {}, signs as {})",
                app.name, subject, program
            )
        }
        _ => app.name.clone(),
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
