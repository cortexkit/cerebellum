use crate::browser_launch::PlatformLaunchError;
use cerebellum_windows::spawn::{
    protected_user_dacl, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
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
    Ok((
        protected_user_dacl(&user, SUPERVISION_RIGHTS),
        protected_user_dacl(&user, THREAD_SUPERVISION_RIGHTS),
    ))
}
