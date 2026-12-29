use super::{
    hold_multithreaded_apartment, os_error, package_manager, registration_identity, text,
    PackageRegistrationIdentity,
};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ptr::null_mut;
use std::time::Instant;
use windows::core::HSTRING;
use windows::ApplicationModel::Package;
use windows::Management::Deployment::PackageManager;
use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows_sys::Win32::Storage::Packaging::Appx::{
    ClosePackageInfo, GetPackageApplicationIds, OpenPackageInfoByFullName, _PACKAGE_INFO_REFERENCE,
    APPLICATION_USER_MODEL_ID_MAX_LENGTH, PACKAGE_APPLICATIONS_MAX_COUNT,
};

/// A package's registration on each side of the application ID query.
#[derive(Debug)]
pub struct PackageApplicationRegistration {
    pub before: PackageRegistrationIdentity,
    pub application_ids: Vec<String>,
    pub after: PackageRegistrationIdentity,
}

pub type PackageApplicationReadings =
    BTreeMap<String, Vec<io::Result<PackageApplicationRegistration>>>;

/// Read the current user's main package registrations in one enumeration.
/// Keep failures for known families so callers can distinguish an unreadable
/// candidate from an absent one. This reads no resources or manifest files.
pub fn current_user_package_applications(
    families: &BTreeSet<String>,
    deadline: Instant,
) -> io::Result<PackageApplicationReadings> {
    time_left(deadline)?;
    hold_multithreaded_apartment()?;
    let manager = package_manager()?;
    let user = HSTRING::new();
    let packages = manager
        .FindPackagesByUserSecurityId(&user)
        .and_then(|packages| packages.First())
        .map_err(os_error)?;
    let mut readings = BTreeMap::<_, Vec<_>>::new();
    while packages.HasCurrent().map_err(os_error)? {
        time_left(deadline)?;
        let package = packages.Current().map_err(os_error)?;
        let family = text(package.Id().and_then(|id| id.FamilyName()))?;
        if families.contains(&family) {
            match is_main_package(&package) {
                Ok(false) => (),
                Ok(true) => readings
                    .entry(family)
                    .or_default()
                    .push(read_package(&manager, &user, &package, deadline)),
                Err(error) => readings.entry(family).or_default().push(Err(error)),
            }
        }
        time_left(deadline)?;
        packages.MoveNext().map_err(os_error)?;
    }
    time_left(deadline)?;
    Ok(readings)
}

fn is_main_package(package: &Package) -> io::Result<bool> {
    Ok(!package.IsFramework().map_err(os_error)?
        && !package.IsResourcePackage().map_err(os_error)?
        && !package.IsBundle().map_err(os_error)?)
}

fn read_package(
    manager: &PackageManager,
    user: &HSTRING,
    package: &Package,
    deadline: Instant,
) -> io::Result<PackageApplicationRegistration> {
    time_left(deadline)?;
    let before = registration_identity(package)?;
    let application_ids = application_ids(&before.full_name, deadline)?;
    // The enumeration may outlive an uninstall or update. Look up the exact
    // full name again instead of reading the old package object twice.
    time_left(deadline)?;
    let current = manager
        .FindPackageByUserSecurityIdPackageFullName(user, &HSTRING::from(&before.full_name))
        .map_err(os_error)?;
    let after = registration_identity(&current)?;
    time_left(deadline)?;
    Ok(PackageApplicationRegistration {
        before,
        application_ids,
        after,
    })
}

fn time_left(deadline: Instant) -> io::Result<()> {
    if Instant::now() >= deadline {
        Err(io::ErrorKind::TimedOut.into())
    } else {
        Ok(())
    }
}

struct PackageInfo(*mut _PACKAGE_INFO_REFERENCE);

impl Drop for PackageInfo {
    fn drop(&mut self) {
        // The reference was opened by OpenPackageInfoByFullName.
        unsafe { ClosePackageInfo(self.0) };
    }
}

fn application_ids(full_name: &str, deadline: Instant) -> io::Result<Vec<String>> {
    const MAX_BYTES: u32 = 256 * 1024;
    time_left(deadline)?;
    if full_name.is_empty() || full_name.contains('\0') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let full_name = HSTRING::from(full_name);
    let mut info = null_mut();
    // The full name is terminated and the output is a writable reference slot.
    let status = unsafe { OpenPackageInfoByFullName(full_name.as_ptr(), 0, &mut info) };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    if info.is_null() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let info = PackageInfo(info);
    let mut bytes = 0;
    let mut count = 0;
    time_left(deadline)?;
    // A null buffer asks Windows for the required byte length.
    let status = unsafe { GetPackageApplicationIds(info.0, &mut bytes, null_mut(), &mut count) };
    match (status, bytes, count) {
        (ERROR_SUCCESS, 0, 0) => return Ok(Vec::new()),
        (ERROR_INSUFFICIENT_BUFFER, 1..=MAX_BYTES, _) => (),
        (ERROR_INSUFFICIENT_BUFFER | ERROR_SUCCESS, _, _) => {
            return Err(io::ErrorKind::InvalidData.into());
        }
        _ => return Err(io::Error::from_raw_os_error(status as i32)),
    }
    // Windows fills an array of wide-string pointers followed by their text.
    // Allocate pointer-aligned storage and never follow a pointer outside it.
    let mut buffer = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>())];
    let capacity = bytes;
    time_left(deadline)?;
    let status = unsafe {
        GetPackageApplicationIds(info.0, &mut bytes, buffer.as_mut_ptr().cast(), &mut count)
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    time_left(deadline)?;
    if bytes > capacity {
        return Err(io::ErrorKind::InvalidData.into());
    }
    read_application_ids(&buffer, bytes as usize, count as usize)
}

fn read_application_ids(buffer: &[usize], bytes: usize, count: usize) -> io::Result<Vec<String>> {
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    let base = buffer.as_ptr().addr();
    let words = buffer.get(..count).ok_or_else(invalid)?;
    if count > PACKAGE_APPLICATIONS_MAX_COUNT as usize
        || size_of_val(words) > bytes
        || bytes > size_of_val(buffer)
        || !bytes.is_multiple_of(size_of::<u16>())
    {
        return Err(invalid());
    }
    // The storage is initialized, suitably aligned, and `bytes` was checked
    // against the number of bytes allocated before Windows filled it.
    let wide = unsafe {
        std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>(), bytes / size_of::<u16>())
    };
    words
        .iter()
        .map(|&address| {
            let offset = address
                .checked_sub(base)
                .filter(|offset| *offset >= size_of_val(words) && offset.is_multiple_of(2))
                .ok_or_else(invalid)?;
            let text = wide.get(offset / 2..).ok_or_else(invalid)?;
            let end = text
                .iter()
                .take(APPLICATION_USER_MODEL_ID_MAX_LENGTH as usize + 1)
                .position(|&unit| unit == 0)
                .filter(|&end| end > 0)
                .ok_or_else(invalid)?;
            String::from_utf16(&text[..end]).map_err(|_| invalid())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_ids_must_point_into_the_returned_text_and_end_there() {
        let word = size_of::<usize>();
        let mut buffer = [0usize, usize::from(b'A')];
        let base = buffer.as_ptr().addr();
        let bytes = word + 4;
        buffer[0] = base + word;
        assert_eq!(read_application_ids(&buffer, bytes, 1).unwrap(), ["A"]);
        for offset in [0, word - 2, word + 1, word + 2, bytes, bytes + 2] {
            buffer[0] = base + offset;
            assert!(read_application_ids(&buffer, bytes, 1).is_err());
        }
        buffer[0] = base + word;
        assert!(read_application_ids(&buffer, word + 2, 1).is_err());
        assert!(read_application_ids(&buffer, bytes, 2).is_err());
        assert!(read_application_ids(&buffer, bytes, 3).is_err());
        assert!(read_application_ids(&buffer, size_of_val(&buffer) + 2, 1).is_err());
    }

    #[test]
    fn appmodel_returns_full_application_ids_for_a_registered_package() {
        const FAMILY: &str = "windows.immersivecontrolpanel_cw5n1h2txyewy";
        let settings = crate::registered_packages()
            .expect("read the packages registered to this user")
            .into_iter()
            .flatten()
            .any(|package| package.family == FAMILY);
        if !settings {
            println!("Settings is not registered to this user; nothing to read");
            return;
        }
        let mut readings = current_user_package_applications(
            &BTreeSet::from([FAMILY.to_owned()]),
            Instant::now() + std::time::Duration::from_secs(10),
        )
        .unwrap();
        let entries = readings.remove(FAMILY).expect("Settings is registered");
        assert_eq!(entries.len(), 1);
        let registration = entries.into_iter().next().unwrap().unwrap();
        assert_eq!(registration.before, registration.after);
        assert_eq!(registration.before.name, "windows.immersivecontrolpanel");
        assert!(registration.application_ids.iter().any(|id|
            id == "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel"
        ));
    }
}
