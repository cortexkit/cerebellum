use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
    RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE,
    REG_OPTION_OPEN_LINK, REG_SAM_FLAGS, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_SZ,
    RRF_SUBKEY_WOW6464KEY,
};

/// The GUID that the setup of Windows gave this installation. It isn't part of a
/// user's profile, so a copy of one doesn't carry it along.
pub fn machine_guid() -> io::Result<String> {
    // The 36 characters and the terminator. A longer value isn't a GUID.
    let mut text = [0u16; 37];
    let mut bytes = std::mem::size_of_val(&text) as u32;
    // SAFETY: both names are static, terminated strings; text and bytes are a
    // writable buffer and its size in bytes.
    status(unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows_sys::w!(r"SOFTWARE\Microsoft\Cryptography"),
            windows_sys::w!("MachineGuid"),
            RRF_SUBKEY_WOW6464KEY | RRF_RT_REG_SZ | RRF_NOEXPAND,
            null_mut(),
            text.as_mut_ptr().cast(),
            &mut bytes,
        )
    })?;
    guid(&text).ok_or_else(|| io::ErrorKind::InvalidData.into())
}

/// `text` as a lowercase GUID, unless it isn't one or is all zeros.
fn guid(text: &[u16; 37]) -> Option<String> {
    let text = String::from_utf16(text.strip_suffix(&[0])?)
        .ok()?
        .to_ascii_lowercase();
    let valid = text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
        && text.bytes().any(|byte| !matches!(byte, b'0' | b'-'));
    valid.then_some(text)
}

/// Set the unnamed REG_SZ value of a subkey of HKEY_CURRENT_USER, creating it if needed.
pub fn set_current_user_default_string(subkey: &OsStr, value: &OsStr) -> io::Result<()> {
    let subkey = wide_string(subkey)?;
    let value = wide_string(value)?;
    let bytes = u32::try_from(std::mem::size_of_val(value.as_slice())).map_err(io::Error::other)?;
    let mut key = null_mut();
    // SAFETY: subkey is NUL-terminated, key is writable, and all optional
    // parameters are null. The returned key is owned and requests only set access.
    status(unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        )
    })?;
    let key = RegistryKey(key);
    // SAFETY: The key is live; the null name selects the default value and
    // value covers bytes initialized bytes including its terminator.
    status(unsafe { RegSetValueExW(key.0, null(), 0, REG_SZ, value.as_ptr().cast(), bytes) })
}

/// Remove the default string value (REG_SZ) when the caller recognizes it.
/// Keep the key if it contains any other values or subkeys.
pub fn remove_current_user_default_string(
    subkey: &OsStr,
    matches: impl Fn(&OsStr) -> bool,
) -> io::Result<()> {
    if subkey.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let subkey = wide_string(subkey)?;
    // A readable key owned by someone else need not be writable.
    let Some(key) = open_current_user_key(&subkey, KEY_QUERY_VALUE)? else {
        return Ok(());
    };
    if !key.default_string()?.as_deref().is_some_and(&matches) {
        return Ok(());
    }
    drop(key);

    let Some(key) = open_current_user_key(&subkey, KEY_QUERY_VALUE | KEY_SET_VALUE)? else {
        return Ok(());
    };
    if !key.default_string()?.as_deref().is_some_and(matches) {
        return Ok(());
    }

    let mut subkeys = 0;
    let mut values = 0;
    // SAFETY: The key is live; both non-null outputs are writable DWORDs.
    status(unsafe {
        RegQueryInfoKeyW(
            key.0,
            null_mut(),
            null_mut(),
            null(),
            &mut subkeys,
            null_mut(),
            null_mut(),
            &mut values,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
        )
    })?;
    let code = if subkeys == 0 && values == 1 {
        // SAFETY: This deletes only the named key, never its parent or children.
        // subkey is a NUL-terminated string.
        unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, subkey.as_ptr()) }
    } else {
        // SAFETY: The key is live and a null value name selects the default value.
        unsafe { RegDeleteValueW(key.0, null()) }
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    status(code)
}

fn open_current_user_key(subkey: &[u16], access: REG_SAM_FLAGS) -> io::Result<Option<RegistryKey>> {
    let mut key = null_mut();
    // SAFETY: Callers pass a NUL-terminated subkey and the output is writable.
    let code = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            REG_OPTION_OPEN_LINK,
            access,
            &mut key,
        )
    };
    if code == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    status(code)?;
    Ok(Some(RegistryKey(key)))
}

fn wide_string(value: &OsStr) -> io::Result<Vec<u16>> {
    let mut value: Vec<_> = value.encode_wide().collect();
    if value.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    value.push(0);
    Ok(value)
}

fn status(code: WIN32_ERROR) -> io::Result<()> {
    if code == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

struct RegistryKey(HKEY);

impl RegistryKey {
    fn default_string(&self) -> io::Result<Option<OsString>> {
        let mut kind = 0;
        let mut bytes = 0;
        // SAFETY: The key is live; a null data pointer requests only the type and size.
        let code =
            unsafe { RegQueryValueExW(self.0, null(), null(), &mut kind, null_mut(), &mut bytes) };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status(code)?;
        if kind != REG_SZ {
            return Ok(None);
        }

        let mut units = vec![0u16; (bytes as usize).div_ceil(2)];
        // SAFETY: The buffer has room for the reported byte count, and a null
        // value name selects the default value.
        let code = unsafe {
            RegQueryValueExW(
                self.0,
                null(),
                null(),
                &mut kind,
                units.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if code == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        status(code)?;
        if kind != REG_SZ || !bytes.is_multiple_of(2) {
            return Ok(None);
        }
        let units = &units[..(bytes as usize) / 2];
        Ok(Some(OsString::from_wide(
            units.strip_suffix(&[0]).unwrap_or(units),
        )))
    }
}

impl Drop for RegistryKey {
    fn drop(&mut self) {
        // SAFETY: This wrapper owns the key returned by RegCreateKeyExW or RegOpenKeyExW.
        unsafe { RegCloseKey(self.0) };
    }
}
