//! OS permission checks for serving computer calls. These readings do not
//! change which tools the module offers in its manifest.

#[cfg(any(test, target_os = "macos"))]
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex},
};

use cerebellum_computer::audit::ComputerCapability;
use cerebellum_computer::platform::{
    vocabulary::required_permission_services, PermissionLiveness, PermissionLivenessReport,
    PermissionService,
};
#[cfg(any(test, target_os = "macos"))]
use cerebellum_computer::platform::{PermissionLivenessProbe, PermissionProbeResult};
use serde_json::{json, Value};

use crate::{
    blocking_permits::PermitPool,
    permission_setup::{Observation, Permission},
};

pub(super) struct CallPermissions {
    startup: PermissionLivenessReport,
    #[cfg(any(test, target_os = "macos"))]
    refresh: Option<Refresh>,
}

impl CallPermissions {
    pub(super) fn at_startup() -> Self {
        let (context, _responsible_process) = crate::default_computer_startup();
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
            #[cfg(any(test, target_os = "macos"))]
            refresh: None,
        }
    }

    pub(super) fn startup_report(&self) -> &PermissionLivenessReport {
        &self.startup
    }

    pub(super) async fn refusal(
        &self,
        capability: ComputerCapability,
        _permits: &PermitPool,
    ) -> Option<Value> {
        let services = match required_services(capability) {
            Ok(services) => services,
            Err(reply) => return Some(reply),
        };
        #[cfg(any(test, target_os = "macos"))]
        if let Some(refresh) = &self.refresh {
            refresh.recheck(&self.startup, &services, _permits).await;
            let recovered = refresh.recovered.lock().unwrap();
            return refuse_missing(services, |service| {
                if recovered.contains(&service) {
                    PermissionLiveness::Live
                } else {
                    self.startup.state(service)
                }
            });
        }
        refuse_missing(services, |service| self.startup.state(service))
    }

    #[cfg(any(test, target_os = "macos"))]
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

#[cfg(any(test, target_os = "macos"))]
type Probe = dyn Fn(&[PermissionService]) -> Vec<PermissionProbeResult> + Send + Sync;

#[cfg(any(test, target_os = "macos"))]
struct Refresh {
    attribution: PermissionLivenessProbe,
    probe: Arc<Probe>,
    recovered: Mutex<BTreeSet<PermissionService>>,
}

#[cfg(any(test, target_os = "macos"))]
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

#[cfg(any(test, target_os = "macos"))]
fn refreshable(service: PermissionService) -> bool {
    matches!(
        service,
        PermissionService::Accessibility
            | PermissionService::PostEvent
            | PermissionService::InputMonitoring
    )
}

#[cfg(any(test, target_os = "linux", windows))]
pub(super) fn refusal(
    capability: ComputerCapability,
    report: &PermissionLivenessReport,
) -> Option<Value> {
    match required_services(capability) {
        Ok(services) => refuse_missing(services, |service| report.state(service)),
        Err(reply) => Some(reply),
    }
}

fn required_services(capability: ComputerCapability) -> Result<Vec<PermissionService>, Value> {
    let mut services = match required_permission_services(capability.capability_id()) {
        Ok(services) => services,
        Err(_) => {
            return Err(json!({
                "outcome": "not_servable",
                "remedy": "this capability's permission requirements cannot be read; report it",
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
        services.push(PermissionService::Accessibility);
    }
    Ok(services)
}

pub(crate) fn setup_observation(
    capability: ComputerCapability,
    reply: &Value,
) -> Option<Observation> {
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

fn refuse_missing(
    services: Vec<PermissionService>,
    state: impl Fn(PermissionService) -> PermissionLiveness,
) -> Option<Value> {
    services.into_iter().find_map(|service| {
        let state = state(service);
        if state == PermissionLiveness::Live {
            return None;
        }
        let (permission, _label) = match service {
            PermissionService::Accessibility | PermissionService::PostEvent => {
                ("accessibility", running_accessibility_pane_name())
            }
            PermissionService::ScreenRecording => ("screen_recording", "Screen Recording"),
            PermissionService::InputMonitoring | PermissionService::RawHidObservation => {
                ("input_monitoring", "Input Monitoring")
            }
        };
        #[cfg(not(target_os = "linux"))]
        let remedy = if state == PermissionLiveness::GrantedPendingRelaunch {
            "restart cerebellum to use the permission already granted to ck-cerebellum".to_string()
        } else {
            missing_permission_remedy(service, _label)
        };
        #[cfg(target_os = "linux")]
        let remedy = missing_permission_remedy(service);
        Some(json!({
            "outcome": "permission_missing",
            "detail": {"permission": permission, "state": state},
            "remedy": remedy,
        }))
    })
}

/// The name of the System Settings > Privacy & Security pane that grants the
/// accessibility permission, for the given macOS major version. macOS 27
/// renamed the pane that macOS 26 and earlier call "Accessibility". When the
/// version could not be read, both names are given rather than a guess.
pub(super) fn accessibility_pane_name(macos_major: Option<u32>) -> &'static str {
    match macos_major {
        Some(major) if major >= 27 => "Device Control and Data Access",
        Some(_) => "Accessibility",
        None => "Device Control and Data Access (called Accessibility before macOS 27)",
    }
}

/// The running macOS major version, read once; `None` on other platforms or
/// when the version could not be read.
fn running_macos_major() -> Option<u32> {
    #[cfg(target_os = "macos")]
    {
        static MACOS_MAJOR: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        *MACOS_MAJOR.get_or_init(|| cerebellum_macos::macos_major_version().ok())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The accessibility pane name to show in refusals on this host. On macOS it
/// follows the running version. Other platforms keep the wording they have
/// always shown.
pub(super) fn running_accessibility_pane_name() -> &'static str {
    if cfg!(target_os = "macos") {
        accessibility_pane_name(running_macos_major())
    } else {
        "Accessibility"
    }
}

/// The remedy when the application-state reader reports that this module may
/// not read other applications' accessibility trees, for the operating system
/// named as in `std::env::consts::OS`. Taking the OS as a value lets every
/// platform's wording be tested on any host.
pub(super) fn accessibility_regrant_remedy(os: &str, macos_major: Option<u32>) -> String {
    match (os, macos_major) {
        ("macos", Some(_)) => format!(
            "On macOS, this module may not read other applications' accessibility trees; the \
             {} permission must be granted to it again",
            accessibility_pane_name(macos_major)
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
pub(super) fn running_accessibility_regrant_remedy() -> String {
    accessibility_regrant_remedy(std::env::consts::OS, running_macos_major())
}

/// What to do on Windows when a permission or an accessibility read is refused.
const WINDOWS_PERMISSION_REMEDY: &str = "On Windows, run cerebellum and the target app without \
     administrator privileges in the same interactive desktop session, then restart cerebellum; \
     if the permission is still unavailable, report it";

#[cfg(target_os = "windows")]
fn missing_permission_remedy(_service: PermissionService, _label: &str) -> String {
    WINDOWS_PERMISSION_REMEDY.to_string()
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn missing_permission_remedy(_service: PermissionService, label: &str) -> String {
    #[cfg(target_os = "macos")]
    if refreshable(_service) {
        return format!(
            "On macOS, grant {label} to ck-cerebellum in System Settings > Privacy & Security, \
             then retry; restart cerebellum if the permission is still unavailable"
        );
    }
    format!(
        "On macOS, grant {label} to ck-cerebellum in System Settings > Privacy & Security, then \
         restart cerebellum; permission readings are taken only at startup"
    )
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

#[cfg(all(test, target_os = "macos"))]
use cerebellum_computer::platform::native::{
    probe_setup_permissions, SetupPermission, SetupPermissionStatus,
};

#[cfg(all(test, target_os = "macos"))]
impl super::RunningComputerPlane {
    /// Settings must never reuse the positive action cache. Look up only the
    /// requested services and hold the work slot even if the caller goes away.
    pub(crate) async fn setup_readings(
        &self,
        needs: Vec<SetupPermission>,
    ) -> Result<std::collections::BTreeMap<SetupPermission, SetupPermissionStatus>, ()> {
        let attribution = self
            .permissions
            .refresh
            .as_ref()
            .map(|r| r.attribution.responsible_process.clone());
        let permit = self.serializer.permits.try_resolution().ok_or(())?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            probe_setup_permissions(&needs, attribution.as_deref())
        })
        .await
        .map_err(|_| ())
    }
}

#[cfg(test)]
pub(crate) fn live_for_test() -> PermissionLivenessReport {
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
