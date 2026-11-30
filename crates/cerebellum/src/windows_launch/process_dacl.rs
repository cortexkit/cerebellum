use crate::browser_launch::PlatformLaunchError;
use cerebellum_windows::spawn::{
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE, THREAD_TERMINATE,
};

// Daemon accounting opens every descendant with these three process rights.
pub(in crate::windows_launch) const SUPERVISION_RIGHTS: u32 =
    PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
const THREAD_SUPERVISION_RIGHTS: u32 =
    THREAD_SYNCHRONIZE | THREAD_QUERY_LIMITED_INFORMATION | THREAD_TERMINATE;

pub(super) fn browser_descriptors() -> Result<(String, String), PlatformLaunchError> {
    let user = cerebellum_windows::current_process_token_user_sid()
        .map_err(|_| PlatformLaunchError::Spawn)?;
    // OWNER RIGHTS replaces the owner's implicit WRITE_DAC and READ_CONTROL.
    let sddl = |rights| {
        format!("D:P(A;;GA;;;SY)(A;;{rights:#010x};;;{user})(A;;{rights:#010x};;;S-1-3-4)")
    };
    Ok((sddl(SUPERVISION_RIGHTS), sddl(THREAD_SUPERVISION_RIGHTS)))
}
