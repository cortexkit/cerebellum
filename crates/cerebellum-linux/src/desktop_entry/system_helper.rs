use super::*;
use std::time::Instant;

pub use crate::identity::packages::{DpkgPackageStatus, PackageSource};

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
/// earlier of `deadline` and their usual limit. File reads can still block;
/// a caller that must return on time needs to bound its own wait.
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

fn read_system_helper_at(
    reader: &IdentityReader,
    path: &Path,
    deadline: Option<Instant>,
    source: PackageSource,
) -> io::Result<SystemHelperReading> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    let root = open_path(Path::new("/"))?;
    let leaf = walk(&root, path, true)?;
    if deadline.is_some() {
        ProcessDirectory::open(std::process::id())
            .and_then(|process| Mounts::read(&process))
            .and_then(|mounts| mounts.trusted_mount(&leaf).map(|_| ()))
            .map_err(|reason| io::Error::new(io::ErrorKind::PermissionDenied, reason.reason()))?;
    }
    let resolved_path = fs::read_link(fd_path(&leaf))?;
    let mut file = regular_read(&leaf)?;
    let before = file.metadata()?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic)?;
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
    let after = file.metadata()?;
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
