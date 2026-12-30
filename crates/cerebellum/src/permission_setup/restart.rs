//! A fresh process can see grants that the running module cannot use yet.

#[cfg(not(test))]
use std::time::{Duration, Instant};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    process::ExitCode,
};

use cerebellum_computer::capability::ComputerCapability;
use cerebellum_computer::platform::native::SetupPermission;
use serde_json::Value;

use super::{planned_restart::Seen, Observation, Permission};
#[cfg(not(test))]
use crate::computer_capability::permission_probe::worker::launch_verified_copy;
use crate::computer_capability::permission_probe::worker::read_bounded;
#[cfg(not(test))]
use crate::computer_capability::permission_probe::{fresh_grants, seen_by_copy};
use crate::computer_capability::{
    permissions::fresh_copy_sees, setup_observation, RunningComputerPlane,
};

pub(super) const SCREEN_REQUEST_ARG: &str = "--permission-request-screen-copy";
const SCREEN_ANSWER_LEN: usize = 5;

#[cfg(not(test))]
pub(crate) async fn request_screen_copy(
    attribution: String,
    caller_deadline: tokio::time::Instant,
    still_wanted: impl Fn() -> bool + Send + 'static,
) -> Option<bool> {
    let deadline = caller_deadline
        .into_std()
        .min(Instant::now() + Duration::from_secs(5));
    tokio::task::spawn_blocking(move || {
        launch_verified_copy(
            &attribution,
            SCREEN_REQUEST_ARG,
            deadline,
            still_wanted,
            read_screen_answer,
        )
        .filter(|_| Instant::now() < deadline)
    })
    .await
    .ok()?
}

fn read_screen_answer(output: impl Read) -> Option<bool> {
    match read_bounded(output, SCREEN_ANSWER_LEN)?.as_slice() {
        b"SR10\n" => Some(false),
        b"SR11\n" => Some(true),
        _ => None,
    }
}

/// The separate binary entry for an operator's screen-recording request.
pub fn screen_request_entry(args: &[OsString]) -> Option<ExitCode> {
    #[cfg(not(test))]
    return screen_entry(
        args,
        cerebellum_macos::screen_capture_is_permitted,
        cerebellum_macos::request_screen_capture_access,
        io::stdout().lock(),
    );
    #[cfg(test)]
    screen_entry(args, || false, || false, io::sink())
}

fn screen_entry(
    args: &[OsString],
    preflight: impl FnOnce() -> bool,
    ask: impl FnOnce() -> bool,
    mut output: impl Write,
) -> Option<ExitCode> {
    if !args.iter().any(|arg| arg == SCREEN_REQUEST_ARG) {
        return None;
    }
    if args.len() != 1 {
        return Some(ExitCode::from(2));
    }
    let granted = preflight() || ask();
    let bytes = [b'S', b'R', b'1', b'0' + u8::from(granted), b'\n'];
    Some(
        match output.write_all(&bytes).and_then(|()| output.flush()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        },
    )
}

pub(crate) fn permission(setup: SetupPermission) -> Permission {
    match setup {
        SetupPermission::Accessibility => Permission::Accessibility,
        SetupPermission::ScreenRecording => Permission::ScreenRecording,
        SetupPermission::InputMonitoring => Permission::InputMonitoring,
    }
}

pub(crate) fn setup_permission(permission: Permission) -> Option<SetupPermission> {
    match permission {
        Permission::Accessibility => Some(SetupPermission::Accessibility),
        Permission::ScreenRecording => Some(SetupPermission::ScreenRecording),
        Permission::InputMonitoring => Some(SetupPermission::InputMonitoring),
        _ => None,
    }
}

/// If an earlier process asked for a restart because of a permission, see
/// whether it helped.
#[cfg(not(test))]
pub(crate) fn look_at_start(planes: &crate::Planes) {
    use cerebellum_computer::platform::native::SetupPermissionStatus;

    let asked = planes.permission_setup.restart.remembered();
    if asked.is_empty() {
        return;
    }
    let planes = planes.clone();
    tokio::spawn(async move {
        let Ok(plane) = &planes.computer else { return };
        let needs: Vec<_> = asked.into_iter().filter_map(setup_permission).collect();
        let Ok(readings) = plane.setup_readings(needs).await else {
            return;
        };
        let usable = |status: &SetupPermissionStatus| *status == SetupPermissionStatus::Granted;
        let copy = match plane.setup_attribution() {
            Some(attribution) if !readings.values().all(usable) => fresh_grants(attribution).await,
            _ => None,
        };
        let seen: Vec<_> = readings
            .iter()
            .filter_map(|(need, status)| {
                let seen = if usable(status) {
                    Seen::Usable
                } else {
                    seen_by_copy(copy, *need)?
                };
                Some((permission(*need), seen))
            })
            .collect();
        planes.permission_setup.restart.saw(&planes, &seen).await;
    });
}

/// The permission that an admission refusal names as pending a restart.
fn pending_in(reply: &Value) -> Option<Permission> {
    let detail = &reply["detail"];
    if reply["outcome"] != "permission_missing" || detail["state"] != "granted_pending_relaunch" {
        return None;
    }
    match detail["permission"].as_str()? {
        "accessibility" => Some(Permission::Accessibility),
        "screen_recording" => Some(Permission::ScreenRecording),
        "input_monitoring" => Some(Permission::InputMonitoring),
        _ => None,
    }
}

/// Whether this reply lacks a permission that only needs a restart. Then the
/// restart is planned, and the reply says what the Fonso can expect.
pub(crate) async fn explain_pending_restart<F>(
    plane: &RunningComputerPlane,
    restart: &std::sync::Arc<crate::permission_setup::planned_restart::PlannedRestart>,
    capability: ComputerCapability,
    reply: &mut Value,
    cancel: &crate::CancelHandle,
    saw: impl FnOnce(Permission, Seen) -> F,
) -> bool
where
    F: std::future::Future<Output = Option<&'static str>>,
{
    let (permission, seen) = if let Some(permission) = pending_in(reply) {
        (permission, Seen::Pending)
    } else {
        let Some(Observation::Missing(permission)) = setup_observation(capability, reply) else {
            return false;
        };
        // An admission refusal already asked a copy. Ask again only if a
        // remembered restart request might need clearing because the permission is off. Other
        // permissions fail during the operation (for example, reading an
        // app's Accessibility tree), and nobody asked a copy yet.
        if reply["outcome"] == "permission_missing" && !restart.remembered().contains(&permission) {
            return false;
        }
        let (Some(need), Some(attribution)) =
            (setup_permission(permission), plane.setup_attribution())
        else {
            return false;
        };
        let Some(seen) = fresh_copy_sees(cancel, attribution, need).await else {
            return false;
        };
        (permission, seen)
    };
    let Some(sentence) = saw(permission, seen).await else {
        return false;
    };
    // A partially successful read can report absent pixels without a
    // remedy field. Keep that result shape; just don't open a guide.
    if let Some(remedy) = reply.get_mut("remedy") {
        *remedy = sentence.into();
    }
    true
}

#[cfg(test)]
mod tests;
