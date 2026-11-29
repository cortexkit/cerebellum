use super::*;
use windows_sys::core::w;
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, WinAuthenticatedUserSid, WinBuiltinAdministratorsSid,
    SECURITY_MAX_SID_SIZE, WELL_KNOWN_SID_TYPE,
};
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_SUBKEY_WOW6464KEY,
};

pub(crate) fn trace_token() {
    let token = impersonation_token();
    let groups = token.as_ref().map(|token| {
        (
            membership(token, WinBuiltinAdministratorsSid),
            membership(token, WinAuthenticatedUserSid),
        )
    });
    println!(
        "path-token: facts={:?} elevation_type={:?} user={:?} (administrators_enabled, authenticated_users_enabled)={groups:?} EnableLUA={:?}",
        crate::current_process_token_facts(),
        crate::current_process_token_elevation_type(),
        crate::current_process_token_user_sid(),
        enable_lua(),
    );
}

fn enable_lua() -> io::Result<u32> {
    let mut value = 0u32;
    let mut len = size_of::<u32>() as u32;
    // Read the machine's UAC flag without opening a writable registry key.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"),
            w!("EnableLUA"),
            RRF_RT_REG_DWORD | RRF_SUBKEY_WOW6464KEY,
            null_mut(),
            (&mut value as *mut u32).cast(),
            &mut len,
        )
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(value)
}

fn membership(token: &OwnedHandle, group: WELL_KNOWN_SID_TYPE) -> io::Result<bool> {
    let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / size_of::<u32>()];
    let mut length = size_of_val(&sid) as u32;
    let sid = sid.as_mut_ptr().cast();
    // The stack buffer is aligned and large enough for any well-known SID.
    if unsafe { CreateWellKnownSid(group, null_mut(), sid, &mut length) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut member = 0;
    // Query the same kind of duplicated token supplied to the ACL check.
    if unsafe { CheckTokenMembership(token.as_raw_handle(), sid, &mut member) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(member != 0)
}

pub(crate) fn browser_impersonation_token() -> io::Result<OwnedHandle> {
    match crate::spawn::test_browser_token()? {
        Some(token) => duplicate_impersonation_token(&token),
        None => impersonation_token(),
    }
}

pub(crate) fn filtered_namespace_writability(
    token: &OwnedHandle,
    ancestors: &[File],
    leaf: &File,
    executable: bool,
) -> InstallWritability {
    inspect_namespace_as_desktop(token, ancestors, leaf, executable)
}

pub(crate) fn trace_access(label: &str, ancestors: &[File], leaf: &File, executable: bool) {
    let token = match impersonation_token() {
        Ok(token) => token,
        Err(error) => {
            println!("path-acl {label}: token read failed: {error:?}");
            return;
        }
    };
    for (index, file) in ancestors.iter().chain([leaf]).enumerate() {
        let path = crate::identity::final_path(
            file,
            windows_sys::Win32::Storage::FileSystem::VOLUME_NAME_NT,
        );
        let descriptor = match security_descriptor(file) {
            Ok(descriptor) => descriptor,
            Err(error) => {
                println!("path-acl {label} [{index}] {path:?}: GetSecurityInfo failed: {error:?}");
                continue;
            }
        };
        let sddl = security_descriptor_sddl(&descriptor);
        match maximum_allowed(&token, &descriptor) {
            Ok((granted, access_status)) => {
                let mask = if index == ancestors.len() {
                    IMAGE_FILE_MASK
                } else {
                    namespace_directory_mask(index, ancestors.len(), executable)
                };
                let matching = if access_status { granted & mask } else { 0 };
                println!("path-acl {label} [{index}] {path:?}: AccessCheck={access_status} granted={granted:#010x} intersect={matching:#010x} rights={} sddl={sddl:?}", rights(matching));
            }
            Err(error) => println!(
                "path-acl {label} [{index}] {path:?}: AccessCheck failed: {error:?} sddl={sddl:?}"
            ),
        }
    }
}

fn rights(mask: u32) -> String {
    [
        (FILE_ADD_FILE, "ADD_FILE/WRITE_DATA"),
        (FILE_ADD_SUBDIRECTORY, "ADD_SUBDIRECTORY/APPEND_DATA"),
        (FILE_DELETE_CHILD, "DELETE_CHILD"),
        (DELETE, "DELETE"),
        (WRITE_DAC, "WRITE_DAC"),
        (WRITE_OWNER, "WRITE_OWNER"),
        (FILE_WRITE_ATTRIBUTES, "WRITE_ATTRIBUTES"),
        (FILE_WRITE_EA, "WRITE_EA"),
    ]
    .into_iter()
    .filter_map(|(bit, name)| (mask & bit != 0).then_some(name))
    .collect::<Vec<_>>()
    .join(",")
}

fn security_descriptor_sddl(descriptor: &SecurityDescriptor) -> io::Result<String> {
    let mut buffer = null_mut();
    let mut units = 0;
    // The descriptor stays live. The returned string is a LocalAlloc buffer.
    if unsafe {
        ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor.0,
            SDDL_REVISION_1,
            OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut buffer,
            &mut units,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let text = unsafe { std::slice::from_raw_parts(buffer, units as usize) };
    let value =
        String::from_utf16(text.strip_suffix(&[0]).unwrap_or(text)).map_err(io::Error::other);
    unsafe { LocalFree(buffer.cast()) };
    value
}
