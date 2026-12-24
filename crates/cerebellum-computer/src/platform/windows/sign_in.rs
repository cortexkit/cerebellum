//! Whether another process runs in the sign-in this module runs in.

use cerebellum_windows::writability::{DesktopAclToken, DesktopTokenFacts};
use cerebellum_windows::RetainedProcessHandle;
use std::io;

/// Whether the process runs as the same user, in the same sign-in and session,
/// as this module. A program that the person started as somebody else, for
/// example with `runas /user:`, doesn't.
pub(super) fn same_sign_in(process: &RetainedProcessHandle) -> io::Result<bool> {
    compare(process, matches_sign_in)
}

/// [`same_sign_in`] for a program that this module had started: it must also
/// have the person's ordinary rights, neither more nor fewer.
pub(super) fn same_sign_in_with_ordinary_rights(
    process: &RetainedProcessHandle,
) -> io::Result<bool> {
    compare(process, |caller, target| {
        !target.elevated && !target.restricted && matches_sign_in(caller, target)
    })
}

fn compare(
    process: &RetainedProcessHandle,
    matches: impl FnOnce(&DesktopTokenFacts, &DesktopTokenFacts) -> bool,
) -> io::Result<bool> {
    let caller = DesktopAclToken::current()?.facts()?;
    let target = process.primary_desktop_token_facts()?;
    Ok(matches(&caller, &target))
}

fn matches_sign_in(caller: &DesktopTokenFacts, target: &DesktopTokenFacts) -> bool {
    caller.authentication_id == target.authentication_id
        && caller.session == target.session
        && caller.user_sid == target.user_sid
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_only_the_same_user_sign_in_and_session_match() {
        let caller = DesktopTokenFacts {
            session: 1,
            authentication_id: (7, 0),
            user_sid: vec![1, 5, 21],
            groups: Vec::new(),
            elevated: false,
            elevation_type: None,
            restricted: false,
            ownership_privilege: None,
            token_id: (1, 0),
            modified_id: (1, 0),
        };
        let own = DesktopTokenFacts {
            token_id: (2, 0),
            ..caller.clone()
        };
        assert!(matches_sign_in(&caller, &own));
        for other in [
            DesktopTokenFacts {
                user_sid: vec![1, 5, 22],
                ..caller.clone()
            },
            DesktopTokenFacts {
                authentication_id: (8, 0),
                ..caller.clone()
            },
            DesktopTokenFacts {
                session: 2,
                ..caller.clone()
            },
        ] {
            assert!(!matches_sign_in(&caller, &other), "{other:?}");
        }
    }

    #[test]
    fn windows_this_process_runs_in_its_own_sign_in() {
        let own = cerebellum_windows::retain_image_process(std::process::id()).unwrap();
        assert!(same_sign_in(&own).unwrap());
    }
}
