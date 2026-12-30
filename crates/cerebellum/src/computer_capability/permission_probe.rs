//! A fresh process can see grants that the running module cannot use yet.

use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};

use cerebellum_computer::platform::native::SetupPermission;

use super::permissions::Seen;

pub(crate) const ARG: &str = "--permission-preflight-copy";
const ANSWER_LEN: usize = 7;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Grants(pub(crate) [bool; 3]);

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

pub(crate) fn entry(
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

pub(crate) mod worker;
pub(crate) use worker::fresh_grants;
