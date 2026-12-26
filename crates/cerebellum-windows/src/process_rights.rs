//! What other programs of the same person may do with this process.

use std::{io, ptr::null_mut};

use windows_sys::Win32::Security::{
    Authorization::{SetSecurityInfo, SE_KERNEL_OBJECT},
    DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_TERMINATE,
};

use crate::spawn::security::Descriptor;

#[cfg(feature = "spawn-test-fixtures")]
pub mod fixture;

/// The rights that `subc_os::windows_acl::restrict_current_process` leaves.
const CLOSED: u32 = PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | PROCESS_TERMINATE;

/// Let the person's other programs compare this process with its program file.
///
/// Call it right after `subc_os::windows_acl::restrict_current_process`, which
/// closes the process. The program that Chrome starts for "Your Chrome" then
/// makes sure that it talks to the installed Browser and Computer Use, and
/// Windows says which file a process runs only through a handle with
/// `PROCESS_QUERY_INFORMATION`. This adds that one right, for the person alone.
/// Memory, handles and threads stay closed to everybody.
pub fn let_own_programs_verify_this_process() -> io::Result<()> {
    let user = crate::current_process_token_user_sid()?;
    let descriptor = Descriptor::new(&access_list(&user))?;
    let list = descriptor.access_list()?;
    // SAFETY: The pseudo handle always refers to this process and may change its
    // list. `list` points into the descriptor, which lives until after the call.
    let status = unsafe {
        SetSecurityInfo(
            GetCurrentProcess(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            list,
            null_mut(),
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// The whole list, for the person `user`. The second entry, OWNER RIGHTS, takes
/// from the owner the right to change the list again.
fn access_list(user: &str) -> String {
    let user_rights = CLOSED | PROCESS_QUERY_INFORMATION;
    format!("D:P(A;;{user_rights:#010x};;;{user})(A;;{CLOSED:#010x};;;S-1-3-4)")
}

#[cfg(test)]
mod tests {
    #[test]
    fn windows_the_list_names_the_person_and_the_owner_only() {
        assert_eq!(
            super::access_list("S-1-5-21-7"),
            "D:P(A;;0x00101401;;;S-1-5-21-7)(A;;0x00101001;;;S-1-3-4)"
        );
    }
}
