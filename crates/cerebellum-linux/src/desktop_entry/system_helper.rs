use super::*;
use std::time::Instant;

pub use crate::identity::packages::{
    DpkgPackageStatus, PackageSource, RpmBrowser, RpmBrowserOwner, RpmChromeStableStatus,
};

pub struct SystemHelperReading {
    pub file: File,
    pub resolved_path: PathBuf,
    pub before: Metadata,
    pub after: Metadata,
    pub magic: [u8; 4],
    pub package: Result<Option<PackageReading>, Refusal>,
}

/// Open a helper through root-owned system paths and keep that file descriptor
/// open while reading its package evidence and in the returned reading.
/// The caller decides whether these readings identify the helper it can run.
pub fn read_system_helper(reader: &IdentityReader, path: &Path) -> io::Result<SystemHelperReading> {
    read_system_helper_at(reader, path, None, PackageSource::default())
}

/// Open and hold a helper file on a protected system mount. The rpm queries share the
/// earlier of `deadline` and their usual limit. `NotFound` means the path walk
/// did not find the image, not that reading an already-open image failed.
/// File reads can still block; a caller that must return on time needs to
/// bound its own wait.
pub fn read_system_helper_until(
    reader: &IdentityReader,
    path: &Path,
    deadline: Instant,
    source: PackageSource,
) -> io::Result<SystemHelperReading> {
    read_system_helper_at(reader, path, Some(deadline), source)
}

/// Read a package's status without opening its executable or consulting rpm.
/// A readable inventory can establish absence even when it has no row for the package.
pub fn read_dpkg_package_status(package: &str) -> Result<DpkgPackageStatus, Refusal> {
    with_initial_id_maps(check_id_maps)?;
    let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
    packages::read_dpkg_package_status_at(&root, package)
}

/// Read the protected rpm status of the stable Chrome package without opening its image.
/// This reading does not establish ownership or integrity of any file. The
/// deadline bounds rpm queries, not filesystem I/O.
pub fn read_rpm_chrome_stable_status_until(
    reader: &IdentityReader,
    deadline: Instant,
) -> Result<RpmChromeStableStatus, Refusal> {
    if Instant::now() >= deadline {
        return Err(AppIdentityUnproven);
    }
    let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
    reader
        .packages
        .lock()
        .map_err(|_| AppIdentityUnproven)?
        .rpm_chrome_stable_status(
            &root,
            |file, key, algorithm| reader.digest(file, key, algorithm),
            deadline,
        )
}

/// Read which installed rpm packages own this browser's program file. The list
/// is empty without an rpm database, or when rpm doesn't have it installed.
/// The deadline bounds the rpm queries.
pub fn read_rpm_browser_owners_until(
    reader: &IdentityReader,
    browser: RpmBrowser,
    deadline: Instant,
) -> Result<Vec<RpmBrowserOwner>, Refusal> {
    let root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
    reader
        .packages
        .lock()
        .map_err(|_| AppIdentityUnproven)?
        .rpm_browser_owners(
            &root,
            browser,
            |file, key, algorithm| reader.digest(file, key, algorithm),
            deadline,
        )
}

fn read_system_helper_at(
    reader: &IdentityReader,
    path: &Path,
    deadline: Option<Instant>,
    source: PackageSource,
) -> io::Result<SystemHelperReading> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let read_error = |error: io::Error| {
        if deadline.is_some() && error.kind() == io::ErrorKind::NotFound {
            io::Error::other(error)
        } else {
            error
        }
    };
    let root = open_path(Path::new("/")).map_err(read_error)?;
    let leaf = walk(&root, path, true)?;
    if deadline.is_some() {
        ProcessDirectory::open(std::process::id())
            .and_then(|process| Mounts::read(&process))
            .and_then(|mounts| mounts.trusted_mount(&leaf).map(|_| ()))
            .map_err(|reason| io::Error::new(io::ErrorKind::PermissionDenied, reason.reason()))?;
    }
    let resolved_path = fs::read_link(fd_path(&leaf)).map_err(read_error)?;
    let mut file = regular_read(&leaf).map_err(read_error)?;
    let before = file.metadata().map_err(read_error)?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic).map_err(read_error)?;
    let package = reader
        .packages
        .lock()
        .map_err(|_| AppIdentityUnproven)
        .and_then(|mut packages| {
            packages.launch_package_reading_with(
                &root,
                path,
                &mut file,
                |file, key, algorithm| reader.digest(file, key, algorithm),
                source,
                deadline,
            )
        });
    let after = file.metadata().map_err(read_error)?;
    Ok(SystemHelperReading {
        file,
        resolved_path,
        before,
        after,
        magic,
        package,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expired_helper_read_does_not_open_the_image() {
        let reader = IdentityReader::new().unwrap();
        let result = read_system_helper_until(
            &reader,
            Path::new("/proc/self/this-helper-does-not-exist"),
            Instant::now(),
            PackageSource::DpkgOnly,
        );
        assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::TimedOut));
    }
}
