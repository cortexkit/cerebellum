//! Resolve the actual application rather than the name used to order its lane.

use super::*;
#[cfg(ability_package_host_reviewed)]
use cerebellum_computer::app_state::session::{AppStateSessions, ElementResolution};
use cerebellum_computer::app_state::source::{InstalledApp, InstalledApps};
use cerebellum_computer::dispatch::MutationGate;
use cerebellum_computer::platform::ProcessGrant;
use cerebellum_permissions::ability_grants::invocation::AppCall;
use cerebellum_permissions::ability_grants::AppReach;
use cerebellum_permissions::computer_grants::{AppCode, AppIdentity, ExpectedApp, InstalledSigner};
use std::time::Duration;

// Resolution uses the same blocking capacity and bound as the lane's lookup.
pub const REACH_BOUND: Duration = Duration::from_secs(2);

#[cfg(ability_package_host_reviewed)]
pub enum ReachTarget {
    Ready(Option<ExpectedApp>),
    Invalid(Value),
}

/// Keep the request parser's own refusal without exposing its parsed types.
#[cfg(any(test, desktop_fixtures, ability_package_host_reviewed))]
pub fn parse_served_request(
    capability: ComputerCapability,
    arguments: &Value,
) -> Result<(), Value> {
    match capability {
        ComputerCapability::ReadState => parse_read_state_request(arguments).map(|_| ()),
        ComputerCapability::OpenApp => open_app::parse_request(arguments).map(|_| ()),
        ComputerCapability::ListApps => parse_list_apps_request(arguments).map(|_| ()),
        ComputerCapability::Wait => parse_wait_request(arguments).map(|_| ()),
        ComputerCapability::PressElement => {
            element_actions::parse_press_element(arguments).map(|_| ())
        }
        ComputerCapability::PressPoint => element_actions::parse_press_point(arguments).map(|_| ()),
        ComputerCapability::WriteText => element_actions::parse_write_text(arguments).map(|_| ()),
        ComputerCapability::TakeoverMove
        | ComputerCapability::TakeoverClick
        | ComputerCapability::TakeoverDrag
        | ComputerCapability::TakeoverScroll => {
            takeover::parse_request(capability, arguments).map(|_| ())
        }
        _ => parse_synthetic_request(capability, arguments).map(|_| ()),
    }
}

pub struct ProcessCheck {
    app: AppCall<ExpectedApp>,
    resolver: Arc<dyn crate::computer_capability::apps::TargetResolver>,
    refusals: cerebellum_permissions::ability_grants::invocation::commit::CommitRefusals,
}

impl ProcessCheck {
    pub(super) fn new(consent: &ConsentContext, app_services: &Apps) -> Option<Arc<Self>> {
        consent.expects_process().then(|| {
            Arc::new(Self {
                app: consent.expected_app.clone().expect("process expectation"),
                resolver: app_services.target_resolver(),
                refusals: cerebellum_permissions::ability_grants::invocation::commit::current(),
            })
        })
    }

    pub(super) fn check(&self, process: Option<&ProcessGrant>) -> bool {
        use cerebellum_computer::platform::TargetResolution;
        let ExpectedApp::Process(expected) = self.app.expected() else {
            return false;
        };
        let observed = if process.is_none_or(|process| process == expected) {
            match self.resolver.resolve(&expected.bundle_identity) {
                TargetResolution::Resolved(current) => Some(ExpectedApp::Process(current)),
                _ => None,
            }
        } else {
            None
        };
        match self.app.check(observed.as_ref()) {
            Ok(()) => true,
            Err(refusal) => {
                self.refusals.record_before_input(refusal);
                false
            }
        }
    }
}

pub(super) struct ProcessGate(
    pub(super) Arc<dyn MutationGate>,
    pub(super) Arc<ProcessCheck>,
    pub(super) Option<ProcessGrant>,
);

/// The gate of a call that may act only on the app its permission names, as the
/// calls build it, over an arbiter that nothing stops.
#[cfg(all(any(test, desktop_fixtures), ability_package_host_reviewed))]
pub fn gate_for_expected_app(
    consent: &ConsentContext,
    apps: &Apps,
    process: Option<ProcessGrant>,
) -> Arc<dyn MutationGate> {
    Arc::new(ProcessGate(
        Arc::new(super::quarantine::ArbiterGate(None)),
        ProcessCheck::new(consent, apps).expect("a permission that names a process"),
        process,
    ))
}

impl MutationGate for ProcessGate {
    fn begin_mutation(&self) -> bool {
        if self.0.stopped() || !self.1.check(self.2.as_ref()) || !self.0.begin_mutation() {
            return false;
        }
        self.1.refusals.record_mutation_commit();
        true
    }

    fn stopped(&self) -> bool {
        self.0.stopped()
    }
}

pub fn installed_identity(source: &dyn AppStateSource, app: &InstalledApp) -> Option<ExpectedApp> {
    let signature = source.bundle_signature(app).ok()?;
    Some(ExpectedApp::Installed {
        path: app.path.clone(),
        bundle_identity: app.bundle_identity.clone(),
        signer: InstalledSigner {
            signed: signature.signed,
            ad_hoc: signature.ad_hoc,
            team_id: signature.team_id,
            designated_requirement: signature.designated_requirement,
            apple_anchored: signature.apple_anchored,
        },
    })
}

#[derive(Clone, Copy)]
enum IdentityForm {
    #[cfg_attr(
        windows,
        allow(dead_code, reason = "Windows reads publisher and program instead")
    )]
    Mac,
    #[cfg(windows)]
    Windows,
    Unavailable,
}

impl IdentityForm {
    fn for_plane(uses_linux_semantics: bool) -> Self {
        // The native Linux signer verifies the package subject. It does not
        // identify which desktop entry belongs to that process.
        if uses_linux_semantics || !cfg!(any(test, desktop_fixtures, target_os = "macos", windows))
        {
            return Self::Unavailable;
        }
        #[cfg(windows)]
        return Self::Windows;
        #[cfg(not(windows))]
        Self::Mac
    }

    fn could_match(self, picks: &[AppReach], bundle: &str) -> bool {
        match self {
            Self::Mac => picks
                .iter()
                .any(|pick| pick.macos.as_ref().is_some_and(|id| id.bundle_id == bundle)),
            #[cfg(windows)]
            Self::Windows => picks.iter().any(|pick| pick.windows.is_some()),
            Self::Unavailable => false,
        }
    }

    fn matches(
        self,
        picks: &[AppReach],
        bundle: &str,
        team: Option<&str>,
        _requirement: Option<&str>,
    ) -> bool {
        match self {
            Self::Mac => picks.iter().any(|pick| {
                pick.macos
                    .as_ref()
                    .is_some_and(|id| id.bundle_id == bundle && id.team_id.as_deref() == team)
            }),
            #[cfg(windows)]
            Self::Windows => {
                use cerebellum_computer::platform::windows::identity::Principal;
                let Some(Principal::Signed {
                    organization,
                    program,
                    ..
                }) = _requirement.and_then(|requirement| requirement.parse().ok())
                else {
                    return false;
                };
                !organization.is_empty()
                    && !program.is_empty()
                    && picks.iter().any(|pick| {
                        pick.windows
                            .as_ref()
                            .is_some_and(|id| id.publisher == organization && id.exe == program)
                    })
            }
            Self::Unavailable => false,
        }
    }

    fn process_matches(
        self,
        picks: &[AppReach],
        process: &ProcessGrant,
        code: &dyn AppCode,
    ) -> bool {
        if !self.could_match(picks, &process.bundle_identity) {
            return false;
        }
        let Ok(AppIdentity {
            team_id,
            designated_requirement,
            ..
        }) = code.identity()
        else {
            return false;
        };
        self.matches(
            picks,
            &process.bundle_identity,
            team_id.as_deref(),
            Some(&designated_requirement),
        )
    }

    fn installed_matches(self, picks: &[AppReach], identity: &ExpectedApp) -> bool {
        let ExpectedApp::Installed {
            bundle_identity,
            signer,
            ..
        } = identity
        else {
            return false;
        };
        self.matches(
            picks,
            bundle_identity,
            signer.team_id.as_deref(),
            signer.designated_requirement.as_deref(),
        )
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::time::timeout(REACH_BOUND, tokio::task::spawn_blocking(work))
        .await
        .ok()?
        .ok()
}

pub(super) async fn matching_installed(
    source: Arc<dyn AppStateSource>,
    target: String,
) -> Option<(open_app::ResolvedInstalled, ExpectedApp)> {
    blocking(move || resolve_installed_identity(&*source, &target)).await?
}

pub(super) fn resolve_installed_identity(
    source: &dyn AppStateSource,
    target: &str,
) -> Option<(open_app::ResolvedInstalled, ExpectedApp)> {
    let inventory = source.installed_apps(REACH_BOUND);
    // A partial inventory cannot prove that the name selected the only copy.
    if !inventory.complete {
        return None;
    }
    let resolved = open_app::resolve_installed(target, &inventory, source).ok()?;
    let identity = installed_identity(source, &resolved.app)?;
    Some((resolved, identity))
}

impl<B, D> ComputerPlane<B, D>
where
    B: CaptureBackend + Send + 'static,
    D: PlatformDriver + 'static,
{
    #[cfg(ability_package_host_reviewed)]
    pub async fn ability_app_target(
        &self,
        app_services: &Apps,
        conversation: &str,
        capability: ComputerCapability,
        arguments: &mut Value,
        picks: &[AppReach],
    ) -> Result<ReachTarget, cerebellum_permissions::ability_grants::OutOfReach> {
        use cerebellum_permissions::ability_grants::OutOfReach;
        // Malformed requests are the plane parser's to refuse. In particular,
        // a wait without an app must not become an app-reach failure.
        if let Err(reply) = parse_served_request(capability, arguments) {
            return Ok(ReachTarget::Invalid(reply));
        }
        if capability == ComputerCapability::ListApps {
            return Ok(ReachTarget::Ready(None));
        }
        let field = if capability == ComputerCapability::Wait {
            "app"
        } else {
            "target"
        };
        let target = arguments[field].as_str().ok_or(OutOfReach)?.to_owned();
        let elements = match capability {
            ComputerCapability::PressElement => {
                element_actions::parse_press_element(arguments)
                    .map_err(|_| OutOfReach)?
                    .element_ids
            }
            ComputerCapability::WriteText => vec![
                element_actions::parse_write_text(arguments)
                    .map_err(|_| OutOfReach)?
                    .element_id,
            ],
            _ => Vec::new(),
        };
        let permit = self.serializer.permits.try_resolution().ok_or(OutOfReach)?;
        let source = self.app_state_source.clone();
        let resolver = app_services.target_resolver();
        let sessions = app_services.app_state_sessions().clone();
        let conversation = conversation.to_owned();
        let picks = picks.to_owned();
        let form = IdentityForm::for_plane(self.uses_linux_semantics());
        let syntax = self.target_syntax();
        let (expected, normalized) = blocking(move || {
            let _permit = permit;
            if matches!(form, IdentityForm::Unavailable) {
                return None;
            }
            if capability != ComputerCapability::OpenApp {
                if let Some(process) = running_target(&*source, &*resolver, syntax, &target).ok()? {
                    if !elements.iter().all(|id| {
                        element_owner(&sessions, &conversation, id).as_ref() == Some(&process)
                    }) || !form.process_matches(&picks, &process, &*resolver.app_code(&process))
                    {
                        return None;
                    }
                    // The wait parser passes its app straight to process lookup.
                    let normalized = (capability == ComputerCapability::Wait)
                        .then(|| process.bundle_identity.clone());
                    return Some((ExpectedApp::Process(process), normalized));
                }
            }
            if !elements.is_empty() {
                return None;
            }
            let (resolved, identity) = resolve_installed_identity(&*source, &target)?;
            if !form.installed_matches(&picks, &identity) {
                return None;
            }
            // A non-running name resolves through the installed inventory.
            // Give the plane that identity so its process lookup can report
            // not_running, or refuse a process that has since started.
            let normalized =
                (capability != ComputerCapability::OpenApp).then_some(resolved.app.bundle_identity);
            Some((identity, normalized))
        })
        .await
        .flatten()
        .ok_or(OutOfReach)?;
        if let Some(normalized) = normalized {
            arguments[field] = Value::String(normalized);
        }
        Ok(ReachTarget::Ready(Some(expected)))
    }

    pub async fn filter_ability_apps(
        &self,
        app_services: &Apps,
        picks: &[AppReach],
        running: &mut Vec<RunningApp>,
        installed: &mut InstalledApps,
    ) {
        let form = IdentityForm::for_plane(self.uses_linux_semantics());
        let source = self.app_state_source.clone();
        let resolver = app_services.target_resolver();
        let picks: Arc<[AppReach]> = Arc::from(picks);
        let end = tokio::time::Instant::now() + REACH_BOUND;
        // A running entry omitted for its signer must not reappear as an
        // inactive entry simply because the filtering removed it first.
        installed.apps.retain(|app| {
            !running
                .iter()
                .any(|running| running.bundle_identity == app.bundle_identity)
        });
        for app in std::mem::take(running) {
            if !form.could_match(&picks, &app.bundle_identity) {
                continue;
            }
            let (resolver, picks, bundle, pid) = (
                resolver.clone(),
                picks.clone(),
                app.bundle_identity.clone(),
                app.pid,
            );
            let read = tokio::task::spawn_blocking(move || {
                let Some(process) = resolver.process_for_pid(pid) else {
                    return false;
                };
                process.bundle_identity == bundle
                    && form.process_matches(&picks, &process, &*resolver.app_code(&process))
            });
            match tokio::time::timeout_at(end, read).await {
                Ok(Ok(true)) => running.push(app),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        for app in std::mem::take(&mut installed.apps) {
            if !form.could_match(&picks, &app.bundle_identity) || tokio::time::Instant::now() >= end
            {
                continue;
            }
            let (source, picks, candidate) = (source.clone(), picks.clone(), app.clone());
            let read = tokio::task::spawn_blocking(move || {
                installed_identity(&*source, &candidate)
                    .is_some_and(|identity| form.installed_matches(&picks, &identity))
            });
            match tokio::time::timeout_at(end, read).await {
                Ok(Ok(true)) => installed.apps.push(app),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
}

#[cfg(ability_package_host_reviewed)]
fn element_owner(
    sessions: &AppStateSessions,
    conversation: &str,
    id: &str,
) -> Option<ProcessGrant> {
    let ElementResolution::Live {
        bundle_identity,
        pid,
        process_generation,
        ..
    } = sessions.resolve(conversation, id)
    else {
        return None;
    };
    Some(ProcessGrant {
        bundle_identity,
        pid,
        process_generation_evidence: process_generation,
    })
}

#[cfg(ability_package_host_reviewed)]
fn running_target(
    source: &dyn AppStateSource,
    resolver: &dyn crate::computer_capability::apps::TargetResolver,
    syntax: target_resolution::TargetSyntax,
    target: &str,
) -> Result<Option<ProcessGrant>, ()> {
    #[cfg(windows)]
    if resolver.resolves_windows_names() {
        return unique_process(resolver.resolve_with_policy(target).map_err(|_| ())?);
    }
    if syntax.is_identity(target) {
        return unique_process(resolver.resolve(target));
    }
    let running = source.running_apps().map_err(|_| ())?;
    match target_resolution::match_target_name(syntax, target, &running) {
        Ok(matched) => unique_process(resolver.resolve(&matched)),
        Err(reply) if reply["outcome"] == "no_running_app_named" => Ok(None),
        Err(_) => Err(()),
    }
}

#[cfg(ability_package_host_reviewed)]
fn unique_process(
    resolution: cerebellum_computer::platform::TargetResolution,
) -> Result<Option<ProcessGrant>, ()> {
    use cerebellum_computer::platform::TargetResolution;
    match resolution {
        TargetResolution::Resolved(process) => Ok(Some(process)),
        TargetResolution::NotRunning => Ok(None),
        _ => Err(()),
    }
}
