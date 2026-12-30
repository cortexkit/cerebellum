//! A fresh process can see grants that the running module cannot use yet.

use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

use cerebellum_computer::platform::native::SetupPermission;

use super::{planned_restart::Seen, Permission};

const ARG: &str = "--permission-preflight-copy";
const ANSWER_LEN: usize = 7;
pub(super) const SCREEN_REQUEST_ARG: &str = "--permission-request-screen-copy";
const SCREEN_ANSWER_LEN: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Grants([bool; 3]);

impl Grants {
    pub(crate) fn allows(self, permission: SetupPermission) -> bool {
        self.0[match permission {
            SetupPermission::Accessibility => 0,
            SetupPermission::ScreenRecording => 1,
            SetupPermission::InputMonitoring => 2,
        }]
    }

    fn encode(self) -> [u8; ANSWER_LEN] {
        let [ax, screen, input] = self.0.map(|grant| b'0' + u8::from(grant));
        [b'C', b'P', b'1', ax, screen, input, b'\n']
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        let [b'C', b'P', b'1', ax @ (b'0' | b'1'), screen @ (b'0' | b'1'), input @ (b'0' | b'1'), b'\n'] =
            bytes
        else {
            return None;
        };
        Some(Self([*ax == b'1', *screen == b'1', *input == b'1']))
    }
}

/// Internal binary entry point, called before any other command-line mode or
/// module startup. It is not a management operation or a tool.
pub fn preflight_entry(args: &[OsString]) -> Option<ExitCode> {
    entry(
        args,
        || {
            Grants([
                cerebellum_macos::accessibility_is_permitted(),
                cerebellum_macos::screen_capture_is_permitted(),
                cerebellum_macos::listen_event_is_permitted(),
            ])
        },
        io::stdout().lock(),
    )
}

fn entry(
    args: &[OsString],
    checks: impl FnOnce() -> Grants,
    mut output: impl Write,
) -> Option<ExitCode> {
    if !args.iter().any(|arg| arg == ARG) {
        return None;
    }
    if args.len() != 1 {
        return Some(ExitCode::from(2));
    }
    Some(
        if output
            .write_all(&checks().encode())
            .and_then(|()| output.flush())
            .is_ok()
        {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        },
    )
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

/// What a fresh copy of the program says about a permission that this process
/// can't use. `None` when there is no answer from a copy.
pub(crate) fn seen_by_copy(copy: Option<Grants>, permission: SetupPermission) -> Option<Seen> {
    copy.map(|grants| {
        if grants.allows(permission) {
            Seen::Pending
        } else {
            Seen::Off
        }
    })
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

mod worker;
pub(crate) use worker::fresh_grants;
#[cfg(not(test))]
pub(crate) use worker::request_screen_copy;

#[cfg(test)]
mod tests;
