use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSecurityDescriptorToStringSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetKernelObjectSecurity, GetTokenInformation, InitializeSecurityDescriptor,
    SetSecurityDescriptorDacl, TokenDefaultDacl, DACL_SECURITY_INFORMATION,
    LABEL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SACL_SECURITY_INFORMATION, SECURITY_DESCRIPTOR, TOKEN_DEFAULT_DACL, TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::READ_CONTROL;
use windows_sys::Win32::System::Threading::OpenProcessToken;

fn checked(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn token(process: HANDLE, access: u32) -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: The caller holds the process reference and the output is writable.
    unsafe {
        checked(OpenProcessToken(process, access, &mut token))?;
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

pub fn describe(process: HANDLE, user_sid: &str) -> String {
    let default = token(process, TOKEN_QUERY).and_then(|token| default_dacl(&token));
    let object = token(process, READ_CONTROL).and_then(|token| {
        object_security(
            &token,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
        )
    });
    let label = token(process, READ_CONTROL)
        .and_then(|token| object_security(&token, LABEL_SECURITY_INFORMATION));
    format!(
        "TokenDefaultDacl: {}; token object owner/DACL: {}; token object mandatory label: {}",
        diagnostic(default, user_sid),
        diagnostic(object, user_sid),
        diagnostic(label, user_sid)
    )
}

fn diagnostic(value: io::Result<String>, user_sid: &str) -> String {
    match value {
        Ok(value) => value.replace(user_sid, "<user SID>"),
        Err(error) => error.to_string(),
    }
}

fn default_dacl(token: &OwnedHandle) -> io::Result<String> {
    let mut bytes = 0;
    // SAFETY: The null buffer requests the size and `bytes` is writable.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            null_mut(),
            0,
            &mut bytes,
        )
    };
    if (bytes as usize) < size_of::<TOKEN_DEFAULT_DACL>() {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let sd: PSECURITY_DESCRIPTOR = (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast();
    // SAFETY: The aligned buffer holds the kernel's header and ACL; keep it
    // alive while the absolute descriptor refers to the ACL.
    unsafe {
        checked(GetTokenInformation(
            token.as_raw_handle(),
            TokenDefaultDacl,
            buffer.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        ))?;
        let dacl = (*buffer.as_ptr().cast::<TOKEN_DEFAULT_DACL>()).DefaultDacl;
        checked(InitializeSecurityDescriptor(sd, SDDL_REVISION_1))?;
        checked(SetSecurityDescriptorDacl(sd, 1, dacl, 0))?;
    }
    sddl(sd, DACL_SECURITY_INFORMATION)
}

fn object_security(token: &OwnedHandle, requested: u32) -> io::Result<String> {
    let mut bytes = 0;
    // SAFETY: The null output queries the required size.
    unsafe { GetKernelObjectSecurity(token.as_raw_handle(), requested, null_mut(), 0, &mut bytes) };
    if bytes == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
    let sd = buffer.as_mut_ptr().cast();
    // SAFETY: The aligned buffer can hold the requested security descriptor.
    unsafe {
        checked(GetKernelObjectSecurity(
            token.as_raw_handle(),
            requested,
            sd,
            bytes,
            &mut bytes,
        ))?;
    }
    let render = if requested == LABEL_SECURITY_INFORMATION {
        SACL_SECURITY_INFORMATION
    } else {
        requested
    };
    sddl(sd, render)
}

fn sddl(descriptor: PSECURITY_DESCRIPTOR, requested: u32) -> io::Result<String> {
    let mut text = null_mut();
    let mut units = 0;
    // SAFETY: The descriptor and its backing storage are still live, and the
    // outputs are writable. Windows returns an allocation freed by LocalFree.
    unsafe {
        checked(ConvertSecurityDescriptorToStringSecurityDescriptorW(
            descriptor,
            SDDL_REVISION_1,
            requested,
            &mut text,
            &mut units,
        ))?;
        let wide = std::slice::from_raw_parts(text, units as usize);
        let end = wide
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(wide.len());
        let text_value = String::from_utf16_lossy(&wide[..end]);
        LocalFree(text.cast());
        Ok(text_value)
    }
}
