//! OS permission checks for serving computer calls. These readings do not
//! change which tools the module offers in its manifest.

#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::platform::{
    vocabulary::required_permission_services, PermissionLiveness, PermissionLivenessReport,
    PermissionService,
};
#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
use cerebellum_computer::platform::{PermissionLivenessProbe, PermissionProbeResult};
use serde_json::{json, Value};

use cerebellum_core::blocking_permits::PermitPool;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Permission {
    Accessibility,
    ScreenRecording,
    InputMonitoring,
    Calendars,
    Reminders,
    Contacts,
    FullDiskAccess,
}

impl Permission {
    pub fn name(self) -> &'static str {
        match self {
            Self::Accessibility => "accessibility",
            Self::ScreenRecording => "screen-recording",
            Self::InputMonitoring => "input-monitoring",
            Self::Calendars => "calendars",
            Self::Reminders => "reminders",
            Self::Contacts => "contacts",
            Self::FullDiskAccess => "full-disk-access",
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum Observation {
    Missing(Permission),
    Succeeded(Vec<Permission>),
}

/// What is known about a permission of this process.
#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// This process can use it.
    Usable,
    /// A fresh copy of the program could use it, but this process can't.
    Pending,
    /// A fresh copy can't use it either.
    Off,
}

#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
/// Shown when we can't promise that the restart comes by itself.
pub const HAS_TO_RESTART: &str = "You have already allowed this. Browser and Computer Use has to \
    restart before it can use it. Tell the person and don't repeat the action until it restarts.";

pub struct CallPermissions {
    startup: PermissionLivenessReport,
    #[cfg(any(test, desktop_fixtures, target_os = "macos"))]
    refresh: Option<Refresh>,
}

impl CallPermissions {
    pub(super) fn at_startup() -> Self {
        let (context, _responsible_process) = super::startup::default_computer_startup();
        let permissions = Self::fixed(context.startup.permissions.clone());
        #[cfg(target_os = "macos")]
        if let Some(process) = _responsible_process {
            return permissions.with_refresh(
                process.clone(),
                cerebellum_computer::platform::native::probe_permission_services,
            );
        }
        permissions
    }

    pub(super) fn fixed(startup: PermissionLivenessReport) -> Self {
        Self {
            startup,
            #[cfg(any(test, desktop_fixtures, target_os = "macos"))]
            refresh: None,
        }
    }

    pub(super) fn startup_report(&self) -> &PermissionLivenessReport {
        &self.startup
    }

    pub async fn refusal(
        &self,
        capability: ComputerCapability,
        _permits: &PermitPool,
        _cancel: &cerebellum_permissions::cancel_handle::CancelHandle,
    ) -> Option<Value> {
        let services = match required_services(capability) {
            Ok(services) => services,
            Err(reply) => return Some(reply),
        };
        let missing = {
            #[cfg(any(test, desktop_fixtures, target_os = "macos"))]
            let recovered = match &self.refresh {
                Some(refresh) => {
                    refresh.recheck(&self.startup, &services, _permits).await;
                    Some(refresh.recovered.lock().unwrap())
                }
                None => None,
            };
            select_missing(services, |service| {
                #[cfg(any(test, desktop_fixtures, target_os = "macos"))]
                if recovered
                    .as_ref()
                    .is_some_and(|recovered| recovered.contains(&service))
                {
                    return PermissionLiveness::Live;
                }
                self.startup.state(service)
            })
        };
        let (service, state) = missing?;
        #[cfg(target_os = "macos")]
        let state = match (state, self.setup_attribution(), passive_service(service)) {
            (state, Some(attribution), Some(permission))
                if state != PermissionLiveness::GrantedPendingRelaunch =>
            {
                match fresh_copy_sees(_cancel, attribution, permission).await {
                    Some(Seen::Pending) => PermissionLiveness::GrantedPendingRelaunch,
                    _ => state,
                }
            }
            _ => state,
        };
        Some(render_missing(service, state))
    }

    #[cfg(any(test, desktop_fixtures, target_os = "macos"))]
    pub(super) fn with_refresh(
        mut self,
        responsible_process: String,
        probe: impl Fn(&[PermissionService]) -> Vec<PermissionProbeResult> + Send + Sync + 'static,
    ) -> Self {
        self.refresh = Some(Refresh {
            attribution: PermissionLivenessProbe {
                responsible_process,
            },
            probe: Arc::new(probe),
            recovered: Mutex::default(),
        });
        self
    }
}

#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
type Probe = dyn Fn(&[PermissionService]) -> Vec<PermissionProbeResult> + Send + Sync;

#[cfg(any(test, desktop_fixtures))]
pub(crate) mod fixtures {
    use super::*;

    pub trait PermissionReadingsFixture {
        fn fixed(startup: PermissionLivenessReport) -> Self;
        fn with_refresh(
            self,
            responsible_process: String,
            probe: impl Fn(&[PermissionService]) -> Vec<PermissionProbeResult> + Send + Sync + 'static,
        ) -> Self;
    }

    impl PermissionReadingsFixture for CallPermissions {
        fn fixed(startup: PermissionLivenessReport) -> Self {
            Self::fixed(startup)
        }
        fn with_refresh(
            self,
            responsible_process: String,
            probe: impl Fn(&[PermissionService]) -> Vec<PermissionProbeResult> + Send + Sync + 'static,
        ) -> Self {
            self.with_refresh(responsible_process, probe)
        }
    }
}

#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
struct Refresh {
    attribution: PermissionLivenessProbe,
    probe: Arc<Probe>,
    recovered: Mutex<BTreeSet<PermissionService>>,
}

#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
impl Refresh {
    async fn recheck(
        &self,
        startup: &PermissionLivenessReport,
        services: &[PermissionService],
        permits: &PermitPool,
    ) {
        let needed: Vec<_> = {
            let recovered = self.recovered.lock().unwrap();
            services
                .iter()
                .copied()
                .filter(|&service| {
                    refreshable(service)
                        && startup.state(service) != PermissionLiveness::Live
                        && !recovered.contains(&service)
                })
                .collect()
        };
        if needed.is_empty() {
            return;
        }
        // A system query that stalls must keep its permit even if the request
        // is cancelled. If no permit is free, the existing refusal still holds.
        let Some(permit) = permits.try_resolution() else {
            return;
        };
        let probe = self.probe.clone();
        let Ok((needed, readings)) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let readings = probe(&needed);
            (needed, readings)
        })
        .await
        else {
            return;
        };
        let report = self.attribution.run(&readings);
        // A negative reading never replaces a positive one or prevents retry.
        self.recovered.lock().unwrap().extend(
            needed
                .into_iter()
                .filter(|&service| report.state(service) == PermissionLiveness::Live),
        );
    }
}

#[cfg(any(test, desktop_fixtures, target_os = "macos"))]
fn refreshable(service: PermissionService) -> bool {
    matches!(
        service,
        PermissionService::Accessibility
            | PermissionService::PostEvent
            | PermissionService::InputMonitoring
    )
}

#[cfg(any(test, desktop_fixtures, target_os = "linux", windows))]
pub fn refusal(capability: ComputerCapability, report: &PermissionLivenessReport) -> Option<Value> {
    match required_services(capability) {
        Ok(services) => select_missing(services, |service| report.state(service))
            .map(|(service, state)| render_missing(service, state)),
        Err(reply) => Some(reply),
    }
}

fn required_services(capability: ComputerCapability) -> Result<Vec<PermissionService>, Value> {
    let mut services = match required_permission_services(capability.capability_id()) {
        Ok(services) => services,
        Err(_) => {
            return Err(json!({
                "outcome": "not_servable",
                "remedy": "This build of the tool can't do this action. Repeating the call won't help. Ask the person to do this step.",
            }))
        }
    };
    // The pointer move and drag also hit-test through accessibility. Preserve
    // that requirement from the advertisement gate even though their frozen
    // rows name only the posting/monitoring services.
    if matches!(
        capability,
        ComputerCapability::TakeoverMove
            | ComputerCapability::TakeoverClick
            | ComputerCapability::TakeoverDrag
    ) {
        // First, because on a Mac it brings Input Monitoring with it. Who is sent to
        // Input Monitoring instead finds a list in which this program doesn't stand.
        services.insert(0, PermissionService::Accessibility);
    }
    Ok(services)
}

pub fn setup_observation(capability: ComputerCapability, reply: &Value) -> Option<Observation> {
    match reply["outcome"].as_str()? {
        // A missing attribution, failed probe or grant pending relaunch does
        // not name a permission the person needs to turn on.
        "permission_missing" if reply["detail"]["state"] == "unavailable" => {
            let permission = match reply["detail"]["permission"].as_str()? {
                "accessibility" => Permission::Accessibility,
                "screen_recording" => Permission::ScreenRecording,
                "input_monitoring" => Permission::InputMonitoring,
                _ => return None,
            };
            Some(Observation::Missing(permission))
        }
        "accessibility_permission_unavailable" => {
            Some(Observation::Missing(Permission::Accessibility))
        }
        // A read with no visible state can report completion and a reason.
        // Only a named permission refusal is actionable in that envelope.
        "completed"
            if capability == ComputerCapability::ReadState && reply.get("reason").is_some() =>
        {
            (reply["reason"] == "accessibility_not_permitted")
                .then_some(Observation::Missing(Permission::Accessibility))
        }
        "completed"
            if capability == ComputerCapability::ReadState
                && reply["image_unavailable"]["reason"] == "screen_recording_not_live" =>
        {
            Some(Observation::Missing(Permission::ScreenRecording))
        }
        "completed" | "already_running" | "launched" | "launched_no_window" => {
            let mut permissions = Vec::new();
            for service in required_services(capability).ok()? {
                let permission = match service {
                    PermissionService::Accessibility | PermissionService::PostEvent => {
                        Permission::Accessibility
                    }
                    PermissionService::ScreenRecording => Permission::ScreenRecording,
                    PermissionService::InputMonitoring | PermissionService::RawHidObservation => {
                        Permission::InputMonitoring
                    }
                };
                if !permissions.contains(&permission) {
                    permissions.push(permission);
                }
            }
            // Screen Recording is optional for the semantic read. Only an
            // image in the reply proves this read also used that permission.
            if capability == ComputerCapability::ReadState
                && reply["image"]["image_id"].is_string()
                && !permissions.contains(&Permission::ScreenRecording)
            {
                permissions.push(Permission::ScreenRecording);
            }
            Some(Observation::Succeeded(permissions))
        }
        _ => None,
    }
}

fn select_missing(
    services: Vec<PermissionService>,
    state: impl Fn(PermissionService) -> PermissionLiveness,
) -> Option<(PermissionService, PermissionLiveness)> {
    services.into_iter().find_map(|service| {
        let state = state(service);
        (state != PermissionLiveness::Live).then_some((service, state))
    })
}

fn render_missing(service: PermissionService, state: PermissionLiveness) -> Value {
    let (permission, _label) = match service {
        PermissionService::Accessibility | PermissionService::PostEvent => {
            ("accessibility", running_accessibility_pane_name())
        }
        PermissionService::ScreenRecording => ("screen_recording", "Screen Recording"),
        PermissionService::InputMonitoring | PermissionService::RawHidObservation => {
            ("input_monitoring", "Input Monitoring")
        }
    };
    #[cfg(target_os = "macos")]
    let remedy = if state == PermissionLiveness::GrantedPendingRelaunch {
        HAS_TO_RESTART.to_string()
    } else {
        missing_permission_remedy(service, _label)
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let remedy = if state == PermissionLiveness::GrantedPendingRelaunch {
        "Restart Browser and Computer Use with `ck module restart cerebellum` to use the permission that it already has.".to_string()
    } else {
        missing_permission_remedy(service, _label)
    };
    #[cfg(target_os = "linux")]
    let remedy = missing_permission_remedy(service);
    json!({
            "outcome": "permission_missing",
            "detail": {"permission": permission, "state": state},
            "remedy": remedy,
    })
}

/// The major and minor version of macOS.
pub(super) type MacosVersion = (u32, u32);

/// The name of the System Settings > Privacy & Security pane that grants the
/// accessibility permission. macOS 27.0 renamed the pane that macOS 26 and earlier
/// call "Accessibility", and 27.3 renamed it again. 27.3 also has a pane named
/// "Accessibility", but only screen readers and similar apps appear there. When the
/// version could not be read, all names are given rather than a guess.
pub(super) fn accessibility_pane_name(macos: Option<MacosVersion>) -> &'static str {
    match macos {
        Some(version) if version >= (27, 3) => "System & App Protection Override",
        Some((27, _)) => "Device Control and Data Access",
        Some(_) => "Accessibility",
        None => {
            "System & App Protection Override (Device Control and Data Access before macOS 27.3, \
             Accessibility before macOS 27)"
        }
    }
}

/// The running macOS version, read once; `None` on other platforms or when the
/// version could not be read.
fn running_macos_version() -> Option<MacosVersion> {
    #[cfg(target_os = "macos")]
    {
        static MACOS: std::sync::OnceLock<Option<MacosVersion>> = std::sync::OnceLock::new();
        *MACOS.get_or_init(|| cerebellum_macos::macos_version().ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The accessibility pane's name for the description of a setting. Only a Mac
/// shows that setting. The version of another computer says nothing about it, so
/// there it gets all names.
#[cfg(all(
    permission_notice_reviewed,
    any(target_os = "macos", test, desktop_fixtures)
))]
pub fn settings_pane_name() -> &'static str {
    accessibility_pane_name(running_macos_version())
}

/// The accessibility pane name to show in refusals on this host. On macOS it
/// follows the running version. Other platforms keep the wording they have
/// always shown.
pub fn running_accessibility_pane_name() -> &'static str {
    if cfg!(target_os = "macos") {
        accessibility_pane_name(running_macos_version())
    } else {
        "Accessibility"
    }
}

/// The remedy when the application-state reader reports that this module may
/// not read other applications' accessibility trees, for the operating system
/// named as in `std::env::consts::OS`. Taking the OS as a value lets every
/// platform's wording be tested on any host.
pub(super) fn accessibility_regrant_remedy(os: &str, macos: Option<MacosVersion>) -> String {
    match (os, macos) {
        ("macos", Some(_)) => format!(
            "On macOS, this module may not read other applications' accessibility trees; the \
             {} permission must be granted to it again",
            accessibility_pane_name(macos)
        ),
        ("macos", None) => format!(
            "On macOS, this module may not read other applications' accessibility trees; grant \
             it access again in {}",
            accessibility_pane_name(None)
        ),
        ("windows", _) => WINDOWS_PERMISSION_REMEDY.to_string(),
        // The Linux AT-SPI reader never reports a refused permission (it reports
        // an unreadable or vanished application instead), so Linux and any other
        // platform get a sentence that names no operating system facility.
        _ => "this module may not read other applications' accessibility trees; restore that \
              access in the desktop session, then read again"
            .to_string(),
    }
}

/// `accessibility_regrant_remedy` for the running host.
pub fn running_accessibility_regrant_remedy() -> String {
    accessibility_regrant_remedy(std::env::consts::OS, running_macos_version())
}

/// What the person does so that this program may control another app, for a
/// refusal outside Computer Use. Naming the steps matters there: no guide opens.
pub fn missing_control_remedy() -> String {
    #[cfg(target_os = "macos")]
    return missing_permission_remedy(
        PermissionService::Accessibility,
        running_accessibility_pane_name(),
    );
    #[cfg(not(target_os = "macos"))]
    running_accessibility_regrant_remedy()
}

/// What to do on Windows when a permission or an accessibility read is refused.
const WINDOWS_PERMISSION_REMEDY: &str = "On Windows, run Browser and Computer Use and the app without administrator rights in the same \
     desktop session, then restart Browser and Computer Use with `ck module restart cerebellum`. If the app still can't \
     be used, tell the person";

#[cfg(target_os = "windows")]
fn missing_permission_remedy(_service: PermissionService, _label: &str) -> String {
    WINDOWS_PERMISSION_REMEDY.to_string()
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn missing_permission_remedy(service: PermissionService, label: &str) -> String {
    let program = std::env::current_exe().unwrap_or_default();
    let name = listed_name(&program);
    let control = matches!(
        service,
        PermissionService::Accessibility | PermissionService::PostEvent
    );
    let how = if control && has_single_app_choice(running_macos_version()) {
        allow_every_app(name, label)
    } else {
        turn_on_in_settings(name, label)
    };
    format!(
        "{how} If the permission is still unavailable, \
         restart Browser and Computer Use with `ck module restart cerebellum`."
    )
}

/// From macOS 27.3 on, the pane for controlling apps has no switches. The person
/// adds a program with "+" and then chooses between single apps and the whole Mac.
#[cfg(any(test, not(any(target_os = "windows", target_os = "linux"))))]
pub(super) fn has_single_app_choice(macos: Option<MacosVersion>) -> bool {
    macos.is_some_and(|version| version >= (27, 3))
}

/// `turn_on_in_settings` for that pane. macOS makes "Choose Apps" the blue button,
/// and a program with single apps can't tell when the person uses the keyboard.
#[cfg(any(test, not(any(target_os = "windows", target_os = "linux"))))]
pub(super) fn allow_every_app(name: &str, pane: &str) -> String {
    format!(
        "In System Settings > Privacy & Security > {pane}, press +, choose {name}, and then \
         \"Override System Protections\" (\"Choose Apps\" isn't enough). Then try again."
    )
}

/// Where the person gives a missing permission: `pane` lists the program under
/// `name`.
#[cfg(any(test, not(any(target_os = "windows", target_os = "linux"))))]
pub(super) fn turn_on_in_settings(name: &str, pane: &str) -> String {
    format!("Turn on {name} in System Settings > Privacy & Security > {pane}, then try again.")
}

/// macOS can return the launch link in `bin` rather than the executable
/// inside the app. Resolve it for display only. Never suggest granting
/// control to an arbitrary app just because its folder surrounds the link target.
#[cfg(any(
    test,
    desktop_fixtures,
    not(any(target_os = "windows", target_os = "linux"))
))]
pub fn listed_name(program: &std::path::Path) -> &'static str {
    let resolved = program.canonicalize();
    let executable = resolved.as_deref().unwrap_or(program);
    if executable.ends_with("Browser and Computer Use.app/Contents/MacOS/ck-cerebellum") {
        "Browser and Computer Use"
    } else {
        "ck-cerebellum"
    }
}

#[cfg(target_os = "linux")]
fn missing_permission_remedy(service: PermissionService) -> String {
    let facility = match service {
        PermissionService::Accessibility => "the AT-SPI accessibility bus",
        PermissionService::PostEvent => "XTEST",
        PermissionService::ScreenRecording => "XComposite and XDamage",
        PermissionService::InputMonitoring | PermissionService::RawHidObservation => {
            "the XI2 raw input observer"
        }
    };
    format!("Verify that {facility} is available in the active Linux desktop session")
}

#[cfg(target_os = "macos")]
use cerebellum_computer::platform::native::{
    probe_setup_permissions, SetupPermission, SetupPermissionStatus,
};

#[cfg(target_os = "macos")]
use super::permission_probe::{fresh_grants, seen_by_copy};

#[cfg(target_os = "macos")]
fn passive_service(service: PermissionService) -> Option<SetupPermission> {
    match service {
        PermissionService::Accessibility => Some(SetupPermission::Accessibility),
        PermissionService::ScreenRecording => Some(SetupPermission::ScreenRecording),
        PermissionService::InputMonitoring => Some(SetupPermission::InputMonitoring),
        // A grant for listening is not a grant for posting or observing raw HID.
        PermissionService::PostEvent | PermissionService::RawHidObservation => None,
    }
}

#[cfg(target_os = "macos")]
pub async fn fresh_copy_sees(
    cancel: &cerebellum_permissions::cancel_handle::CancelHandle,
    attribution: &str,
    permission: SetupPermission,
) -> Option<Seen> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        copy = fresh_grants(attribution) => seen_by_copy(copy, permission),
    }
}

#[cfg(target_os = "macos")]
impl super::RunningComputerPlane {
    pub fn setup_attribution(&self) -> Option<&str> {
        self.permissions.setup_attribution()
    }

    /// Settings must never reuse the positive action cache. Look up only the
    /// requested services and hold the work slot even if the caller goes away.
    #[allow(
        clippy::result_unit_err,
        reason = "every failure means the same: nothing is known"
    )]
    pub async fn setup_readings(
        &self,
        needs: Vec<SetupPermission>,
    ) -> Result<std::collections::BTreeMap<SetupPermission, SetupPermissionStatus>, ()> {
        let attribution = self.setup_attribution().map(str::to_owned);
        let permit = self.serializer.permits.try_resolution().ok_or(())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            probe_setup_permissions(&needs, attribution.as_deref())
        })
        .await
        .map_err(|_| ())
    }
}

#[cfg(target_os = "macos")]
impl CallPermissions {
    fn setup_attribution(&self) -> Option<&str> {
        self.refresh
            .as_ref()
            .map(|refresh| refresh.attribution.responsible_process.as_str())
    }
}

#[cfg(any(test, desktop_fixtures))]
pub fn live_for_test() -> PermissionLivenessReport {
    PermissionLivenessReport::from_results(
        [
            PermissionService::Accessibility,
            PermissionService::ScreenRecording,
            PermissionService::InputMonitoring,
            PermissionService::PostEvent,
        ]
        .into_iter()
        .map(
            |service| cerebellum_computer::platform::PermissionProbeResult {
                service,
                liveness: PermissionLiveness::Live,
                responsible_process: "ck-cerebellum".into(),
                off_main: true,
            },
        ),
    )
}
