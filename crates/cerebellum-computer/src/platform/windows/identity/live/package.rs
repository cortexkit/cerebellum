use cerebellum_windows::identity::{ordinal_eq_ignore_case, read_dos_path, DosPathReading};
use cerebellum_windows::{desk_note, package_install_path, RetainedProcessHandle};
use std::ffi::OsStr;
use std::io;
use std::path::Path;

pub(super) fn read(process: &RetainedProcessHandle) -> io::Result<bool> {
    let package = process.package_full_name();
    // The package claim and kernel image path must come from the same handle.
    let image = process.image_path();
    let install = match &package {
        Ok(Some(name)) => Some(package_install_path(name)),
        _ => None,
    };
    let result = match (&package, &image, &install) {
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Some(Err(error))) => {
            Err(error.raw_os_error().map_or_else(
                || io::Error::new(error.kind(), error.to_string()),
                io::Error::from_raw_os_error,
            ))
        }
        (Ok(None), Ok(_), _) => Ok(false),
        (_, Ok(image), Some(Ok(install))) => full_package(install, image, read_dos_path),
        _ => Err(io::ErrorKind::InvalidData.into()),
    };
    desk_note!(
        "running.package_owner",
        "pid={} package_full_name={package:?} install_path={install:?} image_path={image:?} full_package={result:?}",
        process.pid()
    );
    result
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
pub(super) fn trace_window_owners(numbers: &[u32], deadline: std::time::Instant) {
    use cerebellum_windows::{retain_process_handle_for_image, window_owner};
    if cerebellum_windows::desk_trace::Context::capture().is_none() {
        return;
    }
    let mut seen = std::collections::BTreeSet::new();
    for &number in numbers {
        if std::time::Instant::now() >= deadline {
            desk_note!("running.package_owner", "owner trace incomplete: deadline");
            return;
        }
        match window_owner(number) {
            Ok((pid, _)) if seen.insert(pid) => match retain_process_handle_for_image(pid) {
                Ok(process) => { let _ = read(&process); }
                Err(error) => desk_note!(
                    "running.package_owner",
                    "pid={pid} package_full_name=unreadable install_path=unreadable image_path=unreadable full_package=blocked open_error={error:?}"
                ),
            },
            Ok(_) => (),
            Err(error) => desk_note!(
                "running.package_owner",
                "hwnd={number} pid=unreadable package_full_name=unreadable install_path=unreadable image_path=unreadable full_package=blocked owner_error={error:?}"
            ),
        }
    }
}

fn dos_form(path: &Path) -> io::Result<&str> {
    let value = path.to_str().ok_or(io::ErrorKind::InvalidData)?;
    let value = value.strip_prefix(r"\\?\").unwrap_or(value);
    if !matches!(value.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
        || (!value[3..].is_empty()
            && value[3..].split('\\').any(|part| {
                part.is_empty() || part.ends_with(['.', ' ']) || part.contains(['/', ':', '\0'])
            }))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "not an absolute Win32 path",
        ));
    }
    Ok(value)
}

fn install_form(path: &Path) -> io::Result<&str> {
    let value = path.to_str().ok_or(io::ErrorKind::InvalidData)?;
    // An Install directory may have a trailing separator; a drive root needs it.
    let prefix = if value.starts_with(r"\\?\") { 4 } else { 0 };
    let value = if value.len() > prefix + 3 {
        value.strip_suffix('\\').unwrap_or(value)
    } else {
        value
    };
    dos_form(Path::new(value))
}

fn long_form(path: &str, reading: &DosPathReading, directory: bool) -> io::Result<()> {
    let normalized = reading.normalized.as_ref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "package path traverses a reparse point",
        )
    })?;
    let normalized = if directory {
        install_form(Path::new(normalized))?
    } else {
        dos_form(Path::new(normalized))?
    };
    // The held object's normalized name expands aliases. A path using a short
    // name is refused, not silently replaced by the expanded name.
    if directory != reading.is_directory
        || !ordinal_eq_ignore_case(OsStr::new(path), OsStr::new(normalized))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "package path is not a long Win32 name of the expected kind",
        ));
    }
    Ok(())
}

pub(super) fn full_package(
    install: &Path,
    image: &Path,
    mut read_path: impl FnMut(&str) -> io::Result<DosPathReading>,
) -> io::Result<bool> {
    let install = install_form(install)?;
    let image = dos_form(image)?;
    let install_reading = read_path(install)?;
    long_form(install, &install_reading, true)?;
    let image_reading = read_path(image)?;
    long_form(image, &image_reading, false)?;

    let mut image_components = image.split_terminator('\\');
    if !install.split_terminator('\\').all(|part| {
        image_components
            .next()
            .is_some_and(|other| ordinal_eq_ignore_case(OsStr::new(part), OsStr::new(other)))
    }) || image_components.next().is_none()
    {
        return Ok(false);
    }
    // Case-insensitive string equality is not enough on a directory that can
    // contain two differently cased names. Require the same ancestor objects.
    if !image_reading
        .identities
        .starts_with(&install_reading.identities)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "package image and Install ancestors differ",
        ));
    }
    Ok(true)
}

#[cfg(test)]
pub(super) fn package_on_machine_volume(
    _name: &str,
    install: &Path,
    image: &Path,
    _default_root: io::Result<std::path::PathBuf>,
    _other_roots: impl FnOnce() -> io::Result<Vec<std::path::PathBuf>>,
    read_path: impl FnMut(&str) -> io::Result<DosPathReading>,
) -> io::Result<bool> {
    full_package(install, image, read_path)
}
