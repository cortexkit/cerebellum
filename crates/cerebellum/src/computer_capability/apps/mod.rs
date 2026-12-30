//! Resolves applications to processes and keeps their grants and conversation state.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cerebellum_ability::label::{clean_app_name, UNNAMED_APP};
use cerebellum_computer::app_state::session::AppStateSessions;
#[cfg(windows)]
use cerebellum_computer::platform::windows::identity::Principal as WindowsPrincipal;
use cerebellum_computer::platform::{ProcessGrant, TargetCandidate, TargetResolution};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use cerebellum_permissions::cancel_handle::CancelHandle;
use cerebellum_permissions::computer_grants::{
    AppCode, ComputerGrants, ConsentContext, GrantNeed, NoIdentityReader,
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use cerebellum_permissions::computer_grants::{AppIdentity, AppIdentityUnreadable};

#[cfg(windows)]
mod windows_names;

#[derive(Clone)]
pub struct Apps {
    /// The computer plane's app and takeover grants, and the questions out
    /// for them.
    pub(crate) computer_grants: Arc<ComputerGrants>,
    /// Each conversation's element ids and the diff baselines behind them.
    /// Held beside the grants because both belong to a conversation and end
    /// with it.
    pub(crate) app_state_sessions: Arc<AppStateSessions>,
    pub(crate) resolver: Arc<dyn TargetResolver>,
    /// Held while [`Self::names_for_permissions`] checks names. A check that
    /// panics frees it: unlike the standard library's mutex, Tokio's has no
    /// poisoned state that would keep names away until the module restarts.
    pub(crate) names_check: Arc<Mutex<()>>,
}

/// The names [`Apps::names_to_check`] read.
pub(crate) struct NamesToCheck {
    pub(crate) names: Vec<String>,
    /// The window server's list of names could not be read.
    pub(crate) listed_unreadable: bool,
    /// The list was read and holds no window of this process.
    pub(crate) no_listed_window: bool,
}

/// How long naming the applications of one list may take, the checks of their
/// signatures included. An application whose check isn't done by then is shown
/// by its identity.
const NAMES_BOUND: Duration = Duration::from_secs(2);

/// An application that a list names, by its identity and the signature
/// requirement stored with its permission.
pub(crate) type StoredApp = (String, String);

/// A running application's own name, with the code that has to prove it is the
/// application a permission was given to.
pub struct RunningName {
    pub name: String,
    pub code: Arc<dyn AppCode>,
}

/// The window server's name for a process could not be read, so nothing is
/// known about what it says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListedNameUnreadable;

/// Resolving an application name to the process that answers to it.
///
/// Behind a trait because the resolution reads the window server, which exists
/// only on the platform this plane drives — while everything above it is
/// ordinary logic that should be exercised wherever the tests run. A concrete
/// dependency here would put the consent flow in the half no continuous build
/// compiles.
pub trait TargetResolver: Send + Sync {
    fn resolve(&self, bundle_identity: &str) -> TargetResolution;

    #[cfg(windows)]
    fn resolve_with_policy(&self, target: &str) -> Result<TargetResolution, Value> {
        Ok(self.resolve(target))
    }

    #[cfg(windows)]
    fn prove_exact_process(&self, expected: &ProcessGrant) -> Result<(), Value> {
        if matches!(
            self.resolve_with_policy(&expected.bundle_identity)?,
            TargetResolution::Resolved(current) if &current == expected
        ) {
            Ok(())
        } else {
            Err(crate::computer_capability::windows_identity::unreadable(
                "the app is no longer the expected process",
            ))
        }
    }

    #[cfg(windows)]
    fn resolves_windows_names(&self) -> bool {
        false
    }

    /// The name the resolved process runs under, exactly as the application
    /// gave it. `None` where it cannot be read. To show a name, use
    /// [`Apps::application_name`], which cleans it.
    fn display_name(&self, _grant: &ProcessGrant) -> Option<String> {
        None
    }

    /// [`Self::display_name`] ready to show: cleaned, and cut if it is long. It
    /// is the name alone. Facts such as the publisher have lines of their own
    /// on the card, see [`AppCode::provenance`].
    fn shown_name(&self, grant: &ProcessGrant) -> Option<String> {
        self.display_name(grant)
            .and_then(|name| clean_app_name(&name))
    }

    /// The names of these applications, by identity, from one reading of what
    /// runs now. Only an application of which exactly one instance runs has a
    /// name here, and its signature isn't checked yet. `None` where this
    /// platform has no such reading.
    fn running_names(
        &self,
        _identities: &BTreeSet<String>,
    ) -> Option<BTreeMap<String, RunningName>> {
        None
    }

    /// The running names and the identities known to have no running app.
    /// An unreadable or ambiguous result is not evidence that an app is closed.
    #[cfg(windows)]
    fn windows_permission_running_names(
        &self,
        _identities: &BTreeSet<String>,
        _deadline: Instant,
    ) -> Option<(BTreeMap<String, RunningName>, BTreeSet<String>)> {
        None
    }

    #[cfg(windows)]
    fn windows_permission_registrations(
        &self,
        _families: &BTreeSet<String>,
        _deadline: Instant,
    ) -> std::io::Result<cerebellum_windows::PackageApplicationReadings> {
        Ok(BTreeMap::new())
    }

    /// The name the window server lists for the resolved process, where that
    /// is a separate source from [`Self::display_name`]. Read again on every
    /// call. `Ok(None)` where there is no such source, or it lists no window
    /// of the process; an error where it could not be read.
    fn listed_name(&self, _grant: &ProcessGrant) -> Result<Option<String>, ListedNameUnreadable> {
        Ok(None)
    }

    /// Whether [`Self::listed_name`] is a source on this platform, so that a
    /// missing name means the process has no window in the list.
    fn has_listed_names(&self) -> bool {
        false
    }

    /// The application a process belongs to, with the start time that tells
    /// it apart from a later process given the same pid. `None` where the
    /// process cannot be identified; nothing may act on it then.
    fn process_for_pid(&self, _pid: u32) -> Option<ProcessGrant> {
        None
    }

    /// Whether the process is one of the person's own confirmation apps. Asked
    /// only about a process that [`Self::process_for_pid`] has no answer for,
    /// because on Windows it answers nothing for an app that no agent may use.
    fn is_operator_app(&self, _pid: u32) -> bool {
        false
    }

    /// The code-signing identity of the resolved process, which every app
    /// grant is recorded against and checked against. Where no reader exists
    /// every reading is refused, so no app grant admits a process there.
    fn app_code(&self, _grant: &ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(NoIdentityReader)
    }
}

/// How long one code-signing reading may take before the process is refused
/// as unreadable.
///
/// Measured on Apple silicon: reading the identity took 9 ms for Finder,
/// 4 ms for TextEdit and 81 ms for Discord on first read, and checking a
/// requirement took 2 to 5 ms for each. The bound is far above that so a slow
/// disk does not refuse a real application, and still short enough that a
/// process whose image sits on a stalled volume cannot hold a call for long.
#[cfg(target_os = "macos")]
const CODE_SIGNING_BOUND: Duration = Duration::from_secs(2);

/// The code of one resolved process, read through Security.framework.
#[cfg(target_os = "macos")]
struct RunningCode {
    grant: ProcessGrant,
}

#[cfg(target_os = "macos")]
impl RunningCode {
    /// Confirm the pid still belongs to the process that was resolved.
    ///
    /// Checked after each reading: the framework looks the code up by pid,
    /// and a process that exited mid-reading could have handed its pid to
    /// another, whose signature would then have been read instead. The start
    /// time tells the two apart.
    fn same_process(&self) -> Result<(), AppIdentityUnreadable> {
        match cerebellum_macos::process_start_time_micros(self.grant.pid) {
            Some(micros) if micros.to_string() == self.grant.process_generation_evidence => Ok(()),
            _ => Err(AppIdentityUnreadable::Failed {
                detail: "the process changed while its signature was read".to_string(),
            }),
        }
    }
}

#[cfg(target_os = "macos")]
fn signing_failure(error: cerebellum_macos::CodeSigningError) -> AppIdentityUnreadable {
    AppIdentityUnreadable::Failed {
        detail: format!("{error:?}"),
    }
}

#[cfg(target_os = "macos")]
impl AppCode for RunningCode {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        let pid = self.grant.pid;
        let reading = cerebellum_macos::code_signing_identity(pid, CODE_SIGNING_BOUND)
            .map_err(signing_failure)?;
        let designated_requirement = match reading.designated_requirement {
            Some(requirement) if reading.signed => requirement,
            _ => return Err(AppIdentityUnreadable::Unsigned),
        };
        // Evaluated rather than read off the requirement text, so that only a
        // signature that chains to Apple's own root counts as Apple's.
        let apple_anchored = !reading.ad_hoc
            && cerebellum_macos::code_satisfies_requirement(
                pid,
                "anchor apple",
                CODE_SIGNING_BOUND,
            )
            .map_err(signing_failure)?
                == cerebellum_macos::RequirementCheck::Satisfied;
        self.same_process()?;
        Ok(AppIdentity {
            team_id: reading.team_id,
            designated_requirement,
            ad_hoc: reading.ad_hoc,
            apple_anchored,
        })
    }

    fn satisfies(&self, designated_requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        let check = cerebellum_macos::code_satisfies_requirement(
            self.grant.pid,
            designated_requirement,
            CODE_SIGNING_BOUND,
        )
        .map_err(signing_failure)?;
        self.same_process()?;
        Ok(check == cerebellum_macos::RequirementCheck::Satisfied)
    }

    fn provenance(&self) -> cerebellum_permissions::computer_grants::AppProvenance {
        use cerebellum_computer::platform::apple_signer;
        let read = || {
            let pid = self.grant.pid;
            let satisfies = |requirement: &str| {
                cerebellum_macos::code_satisfies_requirement(pid, requirement, CODE_SIGNING_BOUND)
                    .is_ok_and(|check| check == cerebellum_macos::RequirementCheck::Satisfied)
            };
            let signature =
                cerebellum_macos::code_signing_identity(pid, CODE_SIGNING_BOUND).ok()?;
            let publisher =
                apple_signer::publisher(signature.leaf_common_name.as_deref(), satisfies)?;
            // Read last, so that all of the above was about this process.
            self.same_process().ok()?;
            cerebellum_ability::label::clean_publisher(&publisher)
        };
        cerebellum_permissions::computer_grants::AppProvenance {
            publisher: read(),
            identifier: None,
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct LinuxAppCode {
    pub(crate) grant: ProcessGrant,
    pub(crate) reader: Arc<cerebellum_linux::identity::IdentityReader>,
}

#[cfg(target_os = "linux")]
impl LinuxAppCode {
    fn prove(&self) -> Result<cerebellum_linux::identity::VerifiedApp, AppIdentityUnreadable> {
        self.reader
            .reprove(
                self.grant.pid,
                &self.grant.process_generation_evidence,
                &self.grant.bundle_identity,
            )
            .map_err(|reason| AppIdentityUnreadable::Failed {
                detail: reason.reason().to_owned(),
            })
    }
}

#[cfg(target_os = "linux")]
impl AppCode for LinuxAppCode {
    fn identity(&self) -> Result<AppIdentity, AppIdentityUnreadable> {
        let app = self.prove()?;
        Ok(AppIdentity {
            team_id: None,
            ad_hoc: !cerebellum_linux::identity::is_package_subject(&app.subject),
            designated_requirement: app.subject,
            apple_anchored: false,
        })
    }

    fn satisfies(&self, designated_requirement: &str) -> Result<bool, AppIdentityUnreadable> {
        Ok(self.prove()?.subject == designated_requirement)
    }

    fn program_name(&self) -> Result<Option<String>, AppIdentityUnreadable> {
        let app = self.prove()?;
        Ok(app
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned()))
    }

    fn provenance(&self) -> cerebellum_permissions::computer_grants::AppProvenance {
        self.prove()
            .map(|app| crate::computer_capability::linux::provenance(&app.subject, Some(&app.path)))
            .unwrap_or_default()
    }
}

/// Read what runs once and pass on names proven against the saved requirements.
/// On Windows, use the time left to read registrations for apps known to be closed.
fn proven_names(
    resolver: &dyn TargetResolver,
    apps: BTreeMap<String, String>,
    #[cfg_attr(not(windows), allow(unused_variables))] deadline: Instant,
    mut done: impl FnMut(StoredApp, Option<String>) -> bool,
) {
    let identities = apps.keys().cloned().collect();
    #[cfg(windows)]
    let (mut running, closed) = resolver
        .windows_permission_running_names(&identities, deadline)
        .map_or_else(
            || (resolver.running_names(&identities), BTreeSet::new()),
            |(running, closed)| (Some(running), closed),
        );
    #[cfg(not(windows))]
    let mut running = resolver.running_names(&identities);
    #[cfg(windows)]
    let mut closed_apps = Vec::new();
    for (identity, requirement) in apps {
        let named = match &mut running {
            Some(running) => running.remove(&identity),
            None => match resolver.resolve(&identity) {
                TargetResolution::Resolved(process) => {
                    resolver.display_name(&process).map(|name| RunningName {
                        name,
                        code: resolver.app_code(&process),
                    })
                }
                _ => None,
            },
        };
        let name = named
            .filter(|named| named.code.satisfies(&requirement).unwrap_or(false))
            .and_then(|named| clean_app_name(&named.name));
        #[cfg(windows)]
        if name.is_none() && closed.contains(&identity) {
            closed_apps.push((identity, requirement));
            continue;
        }
        if !done((identity, requirement), name) {
            return;
        }
    }
    #[cfg(windows)]
    for (app, name) in windows_names::verified_windows_names(resolver, closed_apps, deadline) {
        if !done(app, Some(name)) {
            return;
        }
    }
}

/// Resolves application names against this machine.
///
/// macOS and Windows each supply a window-owner reading to the platform-neutral
/// [`TargetResolution::decide`]. A host with no enumerator cannot say an
/// application is absent, only that it cannot look, and reporting "not running"
/// would be a claim rather than a reading.
#[derive(Debug, Default)]
pub struct PlatformResolver {
    #[cfg(target_os = "linux")]
    linux_identity: Option<Arc<cerebellum_linux::identity::IdentityReader>>,
}

impl PlatformResolver {
    /// Whether the production resolver supplies an app-code identity reader.
    /// Keep this aligned with its `TargetResolver::app_code` implementation:
    /// the default reader refuses every identity, so it cannot mint app grants.
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    pub(crate) const HAS_APP_IDENTITY_READER: bool = cfg!(target_os = "macos");

    #[cfg(target_os = "windows")]
    pub(crate) const HAS_APP_IDENTITY_READER: bool =
        cerebellum_computer::platform::windows::identity::APP_IDENTITY_REVIEW.is_some();

    #[cfg(target_os = "linux")]
    pub(crate) const HAS_APP_IDENTITY_READER: bool =
        cerebellum_computer::platform::linux_attestation_bound(
            crate::computer_capability::linux::IDENTITY_REVIEW,
        );

    pub fn new() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            linux_identity: cerebellum_linux::identity::IdentityReader::new()
                .ok()
                .map(Arc::new),
        }
    }
}

/// Turn an unreadable-target reason into the remedy a caller can act on.
///
/// One word ("unreadable") used to carry every cause, and the remedy attached
/// to it named a macOS screen-recording grant -- which is what a Windows caller
/// running in the wrong session was told to check. The reasons are distinct
/// because the remedies are, and the wire carries the reason itself so a
/// caller need not parse the prose.
pub(crate) fn unreadable_remedy(
    reason: &cerebellum_computer::platform::UnreadableReason,
) -> &'static str {
    use cerebellum_computer::platform::UnreadableReason;
    match reason {
        UnreadableReason::RunningAppListUnavailable => {
            "the list of running applications could not be read; nothing was done, retry shortly"
        }
        UnreadableReason::WindowListUnavailable => {
            "the window list could not be read, so nothing is known about this application; \
             nothing was done, retry shortly"
        }
        UnreadableReason::SessionNotInteractive { .. } => {
            "this module is running in a session that cannot see the user's desktop, so \
             nothing is known about this application; run it from the console session"
        }
        UnreadableReason::NoConsoleSession { .. } => {
            "no user is logged in at the console, so no desktop exists to read; log a user in \
             at the console"
        }
        UnreadableReason::PartialWindowList { .. } => {
            "some windows' owners could not be read, so this name may belong to a window that \
             could not be attributed; retry, and if it persists the application may be a \
             protected process this module cannot inspect"
        }
        UnreadableReason::GenerationUnreadable { .. } => {
            "exactly one instance is running but its start time could not be read, so no grant \
             can be bound to it safely; do NOT start another instance -- retry, and if it \
             persists the process is one this module cannot inspect"
        }
    }
}

impl TargetResolver for PlatformResolver {
    #[cfg(target_os = "macos")]
    fn resolve(&self, bundle_identity: &str) -> TargetResolution {
        cerebellum_computer::platform::native::resolve_target(bundle_identity)
    }

    #[cfg(target_os = "macos")]
    fn display_name(&self, grant: &ProcessGrant) -> Option<String> {
        cerebellum_computer::platform::native::application_name(grant.pid)
    }

    #[cfg(target_os = "macos")]
    fn running_names(
        &self,
        identities: &BTreeSet<String>,
    ) -> Option<BTreeMap<String, RunningName>> {
        let running = cerebellum_computer::platform::native::running_names(identities);
        let named = |(identity, (process, name))| {
            let code = self.app_code(&process);
            (identity, RunningName { name, code })
        };
        Some(running.into_iter().map(named).collect())
    }

    #[cfg(target_os = "macos")]
    fn listed_name(&self, grant: &ProcessGrant) -> Result<Option<String>, ListedNameUnreadable> {
        cerebellum_computer::platform::native::listed_application_name(grant.pid)
            .map_err(|_| ListedNameUnreadable)
    }

    #[cfg(target_os = "macos")]
    fn has_listed_names(&self) -> bool {
        true
    }

    #[cfg(target_os = "macos")]
    fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        cerebellum_computer::platform::native::grant_for_pid(pid)
    }

    #[cfg(target_os = "macos")]
    fn app_code(&self, grant: &ProcessGrant) -> Arc<dyn AppCode> {
        Arc::new(RunningCode {
            grant: grant.clone(),
        })
    }

    #[cfg(target_os = "windows")]
    fn resolve(&self, target: &str) -> TargetResolution {
        self.resolve_with_policy(target)
            .unwrap_or(TargetResolution::Unreadable(
                cerebellum_computer::platform::UnreadableReason::RunningAppListUnavailable,
            ))
    }

    #[cfg(windows)]
    fn resolve_with_policy(&self, target: &str) -> Result<TargetResolution, Value> {
        if !Self::HAS_APP_IDENTITY_READER {
            return Ok(cerebellum_computer::platform::windows::resolve_target(
                target,
            ));
        }
        crate::computer_capability::windows_identity::resolve_target(target)
    }

    #[cfg(windows)]
    fn prove_exact_process(&self, expected: &ProcessGrant) -> Result<(), Value> {
        if !Self::HAS_APP_IDENTITY_READER {
            return Err(crate::computer_capability::windows_identity::unreadable(
                "this build has no reader for app identities",
            ));
        }
        crate::computer_capability::windows_identity::prove_exact_process(expected)
    }

    #[cfg(windows)]
    fn resolves_windows_names(&self) -> bool {
        Self::HAS_APP_IDENTITY_READER
    }

    #[cfg(windows)]
    fn display_name(&self, grant: &ProcessGrant) -> Option<String> {
        Self::HAS_APP_IDENTITY_READER
            .then(|| crate::computer_capability::windows_identity::name_to_check(grant))
            .flatten()
    }

    #[cfg(windows)]
    fn windows_permission_running_names(
        &self,
        identities: &BTreeSet<String>,
        deadline: Instant,
    ) -> Option<(BTreeMap<String, RunningName>, BTreeSet<String>)> {
        Self::HAS_APP_IDENTITY_READER.then(|| {
            crate::computer_capability::windows_identity::running_names(identities, deadline)
        })
    }

    #[cfg(windows)]
    fn windows_permission_registrations(
        &self,
        families: &BTreeSet<String>,
        deadline: Instant,
    ) -> std::io::Result<cerebellum_windows::PackageApplicationReadings> {
        cerebellum_windows::current_user_package_applications(families, deadline)
    }

    #[cfg(windows)]
    fn shown_name(&self, grant: &ProcessGrant) -> Option<String> {
        Self::HAS_APP_IDENTITY_READER
            .then(|| crate::computer_capability::windows_identity::consent_name(grant))
            .flatten()
    }

    #[cfg(windows)]
    fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        Self::HAS_APP_IDENTITY_READER
            .then(|| crate::computer_capability::windows_identity::grant_for_pid(pid))
            .flatten()
    }

    #[cfg(windows)]
    fn is_operator_app(&self, pid: u32) -> bool {
        crate::computer_capability::windows_identity::is_operator_app(pid)
    }

    #[cfg(windows)]
    fn app_code(&self, grant: &ProcessGrant) -> Arc<dyn AppCode> {
        if Self::HAS_APP_IDENTITY_READER {
            Arc::new(crate::computer_capability::windows_identity::RunningCode(
                grant.clone(),
            ))
        } else {
            Arc::new(NoIdentityReader)
        }
    }

    #[cfg(target_os = "linux")]
    fn app_code(&self, grant: &ProcessGrant) -> Arc<dyn AppCode> {
        if Self::HAS_APP_IDENTITY_READER {
            if let Some(reader) = &self.linux_identity {
                return Arc::new(LinuxAppCode {
                    grant: grant.clone(),
                    reader: Arc::clone(reader),
                });
            }
        }
        Arc::new(NoIdentityReader)
    }

    // No enumerator exists for these platforms, so the answer is that the
    // module could not look. `NotRunning` here would assert an absence about a
    // machine nobody inspected.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn resolve(&self, _bundle_identity: &str) -> TargetResolution {
        TargetResolution::Unreadable(
            cerebellum_computer::platform::UnreadableReason::WindowListUnavailable,
        )
    }
}

impl Apps {
    pub(crate) fn agent_grants(&self) -> &Arc<cerebellum_permissions::agent_grants::AgentGrants> {
        self.computer_grants.agent_grants()
    }

    /// The computer plane's grants.
    pub fn computer_grants(&self) -> &Arc<ComputerGrants> {
        &self.computer_grants
    }

    /// Every conversation's application-state sessions.
    pub fn app_state_sessions(&self) -> &Arc<AppStateSessions> {
        &self.app_state_sessions
    }

    /// Resolve an application name to the one process answering to it now,
    /// or the refusal that says why there is not exactly one.
    ///
    /// Called for every action, and again after a call waited for consent:
    /// a grant says the person agreed, and resolving says the process they
    /// agreed about is still the one answering to that name. A process that
    /// exited and had its identifier reused would otherwise inherit a grant
    /// made for something else.
    pub fn resolve_process(&self, bundle_identity: &str) -> Result<ProcessGrant, Value> {
        #[cfg(windows)]
        let resolved = self.resolver.resolve_with_policy(bundle_identity)?;
        #[cfg(not(windows))]
        let resolved = self.resolver.resolve(bundle_identity);
        match resolved {
            TargetResolution::Resolved(grant) => Ok(grant),
            // Windows resolves names and canonical identities in one pass. A
            // name miss doesn't tell us that the app itself isn't running.
            #[cfg(windows)]
            TargetResolution::NotRunning
                if self.resolves_windows_names()
                    && bundle_identity.trim().parse::<WindowsPrincipal>().is_err() =>
            {
                Err(super::target_resolution::not_named(bundle_identity.trim()))
            }
            TargetResolution::NotRunning => Err(json!({
                "outcome": "not_running",
                "bundle_identity": bundle_identity,
                "remedy": "start the application, then retry",
            })),
            TargetResolution::Ambiguous(candidates) => Err(json!({
                "outcome": "ambiguous",
                "bundle_identity": bundle_identity,
                "instances": describe(&candidates),
                // Named rather than chosen between: picking one would act on a
                // process the person never selected.
                "remedy": "quit all but one instance, then retry",
            })),
            // Separate from `not_running` because that answer is a claim about
            // the world and this one is only about our own sight. Telling
            // someone their running application is not running sends them to
            // start a second copy.
            TargetResolution::Unreadable(reason) => Err(json!({
                "outcome": "targets_unreadable",
                "bundle_identity": bundle_identity,
                "unreadable": reason,
                "remedy": unreadable_remedy(&reason),
            })),
        }
    }

    #[cfg(windows)]
    pub(crate) fn resolves_windows_names(&self) -> bool {
        self.resolver.resolves_windows_names()
    }

    /// What the person sees an application called, on approval cards and in
    /// replies: its running name, the name the window server lists when the
    /// running name shows nothing, its bundle identity when neither does, or
    /// [`UNNAMED_APP`] when that shows nothing as well.
    ///
    /// The application chooses its names, so the result is always cleaned to
    /// one visible line. A check that must recognise a name uses
    /// [`Self::names_to_check`] instead.
    pub fn application_name(&self, grant: &ProcessGrant) -> String {
        self.resolver
            .shown_name(grant)
            .or_else(|| {
                self.listed_name_to_check(grant)
                    .and_then(|name| clean_app_name(&name))
            })
            .or_else(|| clean_app_name(&grant.bundle_identity))
            .unwrap_or_else(|| UNNAMED_APP.to_owned())
    }

    /// The names of these applications for the permissions list. Only a name
    /// proven against the saved requirement is shown. On Windows this includes
    /// the registered name of a closed Store app. An application stored with
    /// several requirements is checked against only one, so that no signature
    /// is read twice. This may read every running program, so it doesn't belong
    /// on a thread that answers other calls.
    ///
    /// Without names while an earlier check still runs. One that hangs would
    /// otherwise get another beside it each time the list is asked for.
    pub(crate) fn names_for_permissions(
        &self,
        apps: impl IntoIterator<Item = StoredApp>,
    ) -> BTreeMap<StoredApp, String> {
        let Ok(only_check) = Arc::clone(&self.names_check).try_lock_owned() else {
            return BTreeMap::new();
        };
        let apps: BTreeMap<_, _> = apps.into_iter().collect();
        let deadline = Instant::now() + NAMES_BOUND;
        let resolver = Arc::clone(&self.resolver);
        let (sender, receiver) = std::sync::mpsc::channel();
        // A program on a disk that doesn't answer can hold its check up, so the
        // checks run on a thread that the list doesn't wait for.
        let started = std::thread::Builder::new().name("app-names".into()).spawn(
            cerebellum_core::thread_entry::protect(move || {
                // Rust drops these last to first, after a panic too. The lock goes
                // first, so when the list ends with the sender, the next one can
                // check names again.
                let sender = sender;
                let _only_check = only_check;
                proven_names(resolver.as_ref(), apps, deadline, |app, name| {
                    Instant::now() < deadline && sender.send((app, name)).is_ok()
                });
            }),
        );
        let mut names = BTreeMap::new();
        while started.is_ok() {
            let left = deadline.saturating_duration_since(Instant::now());
            let Ok((app, name)) = receiver.recv_timeout(left) else {
                break;
            };
            if let Some(name) = name {
                names.insert(app, name);
            }
        }
        names
    }

    /// Every name this process goes by now, exactly as its sources give them,
    /// for the check that refuses the person's own confirmation apps when
    /// their identity cannot be read. The sources can disagree, so a check
    /// that must not miss a name reads all of them;
    /// [`Self::application_name`] alone is for showing.
    pub(crate) fn names_to_check(&self, grant: &ProcessGrant) -> NamesToCheck {
        let shown = self
            .resolver
            .display_name(grant)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| grant.bundle_identity.clone());
        let listed = self.resolver.listed_name(grant);
        NamesToCheck {
            listed_unreadable: listed.is_err(),
            no_listed_window: listed == Ok(None) && self.has_listed_names(),
            names: std::iter::once(shown)
                .chain(listed.ok().flatten())
                .collect(),
        }
    }

    /// The name the window server lists for this process, exactly as given.
    pub(crate) fn listed_name_to_check(&self, grant: &ProcessGrant) -> Option<String> {
        self.resolver.listed_name(grant).ok().flatten()
    }

    /// Whether this platform lists application names apart from the running
    /// name.
    pub(crate) fn has_listed_names(&self) -> bool {
        self.resolver.has_listed_names()
    }

    /// The app grant a call on this process needs, carrying the process's
    /// code so the grant is recorded and checked against its signature.
    pub fn app_need(
        &self,
        bundle_identity: &str,
        grant: &ProcessGrant,
        display_name: String,
    ) -> GrantNeed {
        #[cfg(windows)]
        let bundle_identity = if self.resolves_windows_names() {
            grant.bundle_identity.as_str()
        } else {
            bundle_identity
        };
        GrantNeed::App {
            bundle_identity: bundle_identity.to_string(),
            display_name,
            code: self.resolver.app_code(grant),
        }
    }

    /// The application a process belongs to, identified by its start time,
    /// or `None` when it cannot be identified. Used where an action learns a
    /// pid rather than a name, such as the application under a point.
    pub fn process_for_pid(&self, pid: u32) -> Option<ProcessGrant> {
        self.resolver.process_for_pid(pid)
    }

    /// See [`TargetResolver::is_operator_app`].
    pub(crate) fn is_operator_app(&self, pid: u32) -> bool {
        self.resolver.is_operator_app(pid)
    }

    pub(crate) fn target_resolver(&self) -> Arc<dyn TargetResolver> {
        self.resolver.clone()
    }

    /// Resolve an application and hold its app grant, asking the person and
    /// waiting for the answer when it is not held.
    ///
    /// The process is resolved before asking, so nobody is asked about an
    /// application that is not running, and again after a wait, so the call
    /// acts on the process that answers to the name now.
    pub async fn admit_app(
        &self,
        bundle_identity: &str,
        consent: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Result<
        (
            ProcessGrant,
            cerebellum_permissions::computer_grants::GrantAdmission,
        ),
        AppRefusal,
    > {
        let resolution_refusal = |reply: Value| {
            let consent_refusal = if consent.expects_process() || reply["outcome"] != "not_running"
            {
                consent.check_process(None).err()
            } else {
                None
            };
            consent_refusal.map_or(AppRefusal::Resolution(reply), AppRefusal::Consent)
        };
        let resolve = || {
            self.resolve_process(bundle_identity)
                .map_err(resolution_refusal)
        };
        #[cfg(windows)]
        let exact = self
            .computer_grants
            .exact_process_approval(&consent.caller, bundle_identity.trim());
        #[cfg(windows)]
        let grant = match &exact {
            Some(grant) => {
                self.resolver
                    .prove_exact_process(grant)
                    .map_err(resolution_refusal)?;
                grant.clone()
            }
            None => resolve()?,
        };
        #[cfg(not(windows))]
        let grant = resolve()?;
        let need = self.app_need(bundle_identity, &grant, self.application_name(&grant));
        let admission = self
            .computer_grants
            .require_process(&grant, &need, consent, cancel)
            .await
            .map_err(AppRefusal::Consent)?;
        #[cfg(windows)]
        if exact.is_some() && !admission.is_process_bound() {
            return Err(AppRefusal::Resolution(
                crate::computer_capability::windows_identity::unreadable(
                    "the approval isn't bound to this process",
                ),
            ));
        }
        let grant = if admission.waited {
            #[cfg(windows)]
            if admission.is_process_bound() {
                self.resolver
                    .prove_exact_process(&grant)
                    .map_err(resolution_refusal)?;
                consent
                    .check_process(Some(&grant))
                    .map_err(AppRefusal::Consent)?;
                return Ok((grant, admission));
            }
            let current = resolve()?;
            consent
                .check_process(Some(&current))
                .map_err(AppRefusal::Consent)?;
            // A different process may answer to the name after the wait. The
            // grant is then checked against it too, so a process that did not
            // satisfy the signature the person approved does not act under
            // the answer; its retry asks again.
            if current != grant
                && !self.computer_grants.holds(
                    &consent.caller,
                    &self.app_need(bundle_identity, &current, String::new()),
                )
            {
                return Err(AppRefusal::Consent(
                    cerebellum_permissions::computer_grants::ConsentRefusal::Unavailable {
                        reason: "grant_not_recorded",
                        remedy: "retry this call",
                    },
                ));
            }
            current
        } else {
            grant
        };
        Ok((grant, admission))
    }

    /// `computer.open_target`: settle an application's app grant now.
    ///
    /// Blocks exactly as an action does, and replies `granted` once the grant
    /// is held; nothing is done in the application.
    pub async fn open_target(
        &self,
        bundle_identity: &str,
        consent: &ConsentContext,
        cancel: &CancelHandle,
    ) -> Value {
        match self.admit_app(bundle_identity, consent, cancel).await {
            Ok((grant, admission)) => {
                let mut reply = json!({
                    "outcome": "granted",
                    "bundle_identity": bundle_identity,
                    "pid": grant.pid,
                });
                crate::computer_capability::hidden_apps::decorate_grant(&admission, &mut reply);
                reply
            }
            Err(refusal) => {
                let mut reply = refusal.reply(bundle_identity);
                cerebellum_permissions::permission_cards::apply_pending_grant_recovery_remedy(
                    &mut reply,
                    self.agent_grants(),
                );
                reply
            }
        }
    }
}

/// Why an action on a named application did not proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppRefusal {
    /// The name did not resolve to exactly one running process.
    Resolution(Value),
    /// The app grant was not held and the question did not grant it.
    Consent(cerebellum_permissions::computer_grants::ConsentRefusal),
}

impl AppRefusal {
    /// The reply for this refusal in the shared consent envelope.
    pub fn reply(&self, bundle_identity: &str) -> Value {
        match self {
            Self::Resolution(reply) => reply.clone(),
            Self::Consent(refusal) => refusal.reply(Some(bundle_identity)),
        }
    }
}

fn describe(candidates: &[TargetCandidate]) -> Vec<Value> {
    candidates
        .iter()
        .map(|candidate| {
            json!({
                "pid": candidate.pid,
                "window_count": candidate.window_count,
            })
        })
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    /// The platform resolver reads a real application's signature: Finder is
    /// Apple-anchored with no Team ID, so it may be offered "always"; it
    /// satisfies its own designated requirement and not one naming another
    /// signer; and a grant whose process was replaced reads as unreadable
    /// rather than as the replacement's signature.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_platform_resolver_reads_and_checks_finders_signature() {
        let finder = cerebellum_macos::all_process_ids()
            .unwrap_or_default()
            .into_iter()
            .find(|pid| {
                cerebellum_macos::process_executable_path(*pid)
                    .ok()
                    .flatten()
                    .is_some_and(|path| {
                        path.to_string_lossy()
                            .ends_with("/Finder.app/Contents/MacOS/Finder")
                    })
            });
        let Some(pid) = finder else {
            // No desktop session in this environment; nothing to read.
            return;
        };
        let generation =
            cerebellum_macos::process_start_time_micros(pid).expect("Finder's start time reads");
        let grant = ProcessGrant {
            pid,
            bundle_identity: "com.apple.finder".to_string(),
            process_generation_evidence: generation.to_string(),
        };
        let code = PlatformResolver::new().app_code(&grant);
        let identity = code.identity().expect("Finder's signature reads");
        assert_eq!(identity.team_id, None);
        assert!(!identity.ad_hoc);
        assert!(identity.apple_anchored);
        assert!(identity.names_a_lasting_signer());
        assert_eq!(code.satisfies(&identity.designated_requirement), Ok(true));
        assert_eq!(
            code.satisfies(
                "identifier \"com.apple.finder\" and anchor apple generic and \
                 certificate leaf[subject.OU] = \"ABCDE12345\""
            ),
            Ok(false)
        );

        let replaced = ProcessGrant {
            process_generation_evidence: (generation + 1).to_string(),
            ..grant
        };
        assert!(matches!(
            PlatformResolver::new().app_code(&replaced).identity(),
            Err(AppIdentityUnreadable::Failed { .. })
        ));
    }
}
