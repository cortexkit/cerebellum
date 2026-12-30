use super::*;
use std::fmt;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

mod dpkg_status;
#[cfg(test)]
mod lookup_tests;
mod rpm_reader;
pub(super) use dpkg_status::read_dpkg_package_status_at;
pub use dpkg_status::DpkgPackageStatus;
use dpkg_status::{DpkgInventory, DpkgStatus};
use rpm_reader::RpmQuery;
pub use rpm_reader::{RpmBrowser, RpmBrowserOwner, RpmChromeStableStatus};

const PKG_FILE_LIMIT: u64 = 32 * 1024 * 1024;
const RPM_OUTPUT_LIMIT: usize = 64 * 1024 * 1024;
const RPM_DIAGNOSTIC_LIMIT: usize = 4096;
const RPM_QUERY_LIMIT: Duration = Duration::from_secs(2);
const DPKG: &str = "/var/lib/dpkg";
const RPM_DBS: [&str; 2] = ["/usr/lib/sysimage/rpm", "/var/lib/rpm"];
const RPM: &str = "/usr/bin/rpm";

#[derive(Debug, Default)]
pub(super) struct Database {
    dpkg: Option<DpkgIndex>,
    rpm_desktop: Option<rpm_reader::DesktopPaths>,
}

#[derive(Debug)]
struct DpkgIndex {
    stamp: ImageKey,
    paths: HashMap<PathBuf, Vec<String>>,
    desktop_paths: HashMap<String, Vec<PathBuf>>,
}

/// The recorded and observed checksums for a package-owned file.
#[derive(Debug)]
pub struct PackageReading {
    pub subject: String,
    pub expected_checksum: String,
    pub observed_checksum: String,
}

/// Package inventories to consult for a system helper.
#[derive(Clone, Copy, Debug, Default)]
pub enum PackageSource {
    DpkgOnly,
    #[default]
    DpkgOrRpm,
}

enum PackageLookup {
    Process,
    Launch {
        source: PackageSource,
        deadline: Option<Instant>,
    },
}

impl Database {
    pub(super) fn subject(
        &mut self,
        host: &File,
        target: &File,
        path: &Path,
        exe: &mut File,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
    ) -> Result<Option<String>, Refusal> {
        self.package_reading_at(host, target, path, exe, digest, PackageLookup::Process)?
            .map(|reading| {
                if reading.expected_checksum == reading.observed_checksum {
                    Ok(reading.subject)
                } else {
                    Err(AppIdentityUnproven)
                }
            })
            .transpose()
    }

    /// For a desktop file or an unstarted program, distinguish a missing or
    /// mismatched package record from a package database we cannot read.
    pub(super) fn launch_subject(
        &mut self,
        host: &File,
        path: &Path,
        file: &mut File,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
    ) -> Result<Option<String>, Refusal> {
        Ok(self
            .launch_package_reading(host, path, file, digest)?
            .filter(|reading| reading.expected_checksum == reading.observed_checksum)
            .map(|reading| reading.subject))
    }

    pub(super) fn launch_package_reading(
        &mut self,
        host: &File,
        path: &Path,
        file: &mut File,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
    ) -> Result<Option<PackageReading>, Refusal> {
        self.launch_package_reading_with(host, path, file, digest, PackageSource::default(), None)
    }

    pub(super) fn launch_package_reading_with(
        &mut self,
        host: &File,
        path: &Path,
        file: &mut File,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
        source: PackageSource,
        deadline: Option<Instant>,
    ) -> Result<Option<PackageReading>, Refusal> {
        self.package_reading_at(
            host,
            host,
            path,
            file,
            digest,
            PackageLookup::Launch { source, deadline },
        )
    }

    fn package_reading_at(
        &mut self,
        host: &File,
        target: &File,
        path: &Path,
        exe: &mut File,
        digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
        lookup: PackageLookup,
    ) -> Result<Option<PackageReading>, Refusal> {
        let candidates = candidates(path);
        let image = exe.metadata().map_err(|_| AppIdentityUnproven)?;
        let key = image_key(&image);
        if let Some(matched) = self.dpkg_record(host, &candidates)? {
            verify_package_path(host, target, &matched.path, &image)?;
            return Ok(Some(PackageReading {
                subject: format!("dpkg:{}", matched.name),
                expected_checksum: matched.sum,
                observed_checksum: digest(exe, key, Algorithm::Md5)?,
            }));
        }
        if matches!(
            lookup,
            PackageLookup::Launch {
                source: PackageSource::DpkgOnly,
                ..
            }
        ) {
            return Ok(None);
        }
        let Some(db) = rpm_database(host)? else {
            // A readable dpkg inventory can establish that the path is
            // unowned. An optional rpm executable does not make a dpkg host
            // an RPM host, even when that executable has no dpkg record.
            if matches!(lookup, PackageLookup::Launch { .. })
                && self.dpkg.is_none()
                && optional_owned(host, Path::new(RPM))?.is_some()
            {
                return Err(AppIdentityUnproven);
            }
            return Ok(None);
        };
        let caller_deadline = match lookup {
            PackageLookup::Launch { deadline, .. } => deadline,
            PackageLookup::Process => None,
        };
        let deadline = self.verify_rpm_reader(host, &db, &digest, caller_deadline)?;
        let Some(matched) = rpm_records_for_paths(host, &db, &candidates, deadline)? else {
            return Ok(None);
        };
        verify_package_path(host, target, &matched.path, &image)?;
        Ok(Some(PackageReading {
            subject: format!("rpm:{}", matched.name),
            expected_checksum: matched.sum,
            observed_checksum: digest(exe, key, matched.algorithm)?,
        }))
    }

    fn dpkg_record(
        &mut self,
        root: &File,
        candidates: &[PathBuf],
    ) -> Result<Option<PackageFile>, Refusal> {
        let Some(inventory) = DpkgInventory::open(root)? else {
            self.dpkg = None;
            return Ok(None);
        };
        let bytes = inventory.read_status()?;
        let status = DpkgStatus::read(&bytes)?;
        let info = Path::new(DPKG).join("info");
        let index = self.dpkg_index(&inventory)?;
        let mut found: Option<PackageFile> = None;
        for candidate in candidates {
            for package in index.paths.get(candidate).into_iter().flatten() {
                status.require_installed(package)?;
                let list = info.join(format!("{package}.list"));
                let bytes = read_owned(root, &list).map_err(|_| AppIdentityUnproven)?;
                if !bytes
                    .split(|b| *b == b'\n')
                    .any(|line| line == candidate.as_os_str().as_bytes())
                {
                    return Err(AppIdentityUnproven);
                }
                let sums = match read_owned(root, &info.join(format!("{package}.md5sums"))) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        return Err(PackageChecksumUnavailable)
                    }
                    Err(_) => return Err(AppIdentityUnproven),
                };
                let sum = dpkg_checksum(&sums, candidate)?;
                let name = package
                    .split(':')
                    .next()
                    .ok_or(AppIdentityUnproven)?
                    .to_owned();
                merge_record(
                    &mut found,
                    PackageFile {
                        path: candidate.clone(),
                        name,
                        sum,
                        algorithm: Algorithm::Md5,
                    },
                )?;
            }
        }
        inventory.check_current(root)?;
        Ok(found)
    }

    fn dpkg_index(&mut self, inventory: &DpkgInventory) -> Result<&DpkgIndex, Refusal> {
        let stamp = inventory.info_stamp;
        if self.dpkg.as_ref().is_none_or(|index| index.stamp != stamp) {
            self.dpkg =
                Some(DpkgIndex::read(&inventory.info, stamp).map_err(|_| AppIdentityUnproven)?);
        }
        self.dpkg.as_ref().ok_or(AppIdentityUnproven)
    }

    /// Shortlist desktop entries by package name. The index is not evidence
    /// of current ownership; the selected files still need their own proof.
    pub(super) fn dpkg_desktop_paths(
        &mut self,
        root: &File,
        name: &str,
    ) -> Result<Vec<PathBuf>, Refusal> {
        let Some(inventory) = DpkgInventory::open(root)? else {
            self.dpkg = None;
            return Ok(Vec::new());
        };
        let paths = self
            .dpkg_index(&inventory)?
            .desktop_paths
            .get(name)
            .cloned()
            .unwrap_or_default();
        inventory.check_current(root)?;
        Ok(paths)
    }
}

impl DpkgIndex {
    fn read(dir: &File, stamp: ImageKey) -> io::Result<Self> {
        let mut paths = HashMap::<PathBuf, Vec<String>>::new();
        let mut desktop_paths = HashMap::<String, Vec<PathBuf>>::new();
        for entry in fs::read_dir(fd_path(dir))? {
            let name = entry?.file_name();
            let Some(stem) = name.as_encoded_bytes().strip_suffix(b".list") else {
                continue;
            };
            let package = std::str::from_utf8(stem).map_err(|_| invalid())?;
            let (name_part, arch) = package.split_once(':').unwrap_or((package, "any"));
            if !package_name(name_part) || !package_name(arch) {
                return Err(invalid());
            }
            let list = open_component(dir, &name)?;
            if !protected(&list.metadata()?) {
                return Err(invalid());
            }
            let contents = read_limited(regular_read(&list)?, PKG_FILE_LIMIT)?;
            for line in contents
                .split(|b| *b == b'\n')
                .filter(|line| !line.is_empty())
            {
                if !line.starts_with(b"/") {
                    return Err(invalid());
                }
                let path = PathBuf::from(OsStr::from_bytes(line));
                if path.extension().is_some_and(|ext| ext == "desktop") {
                    desktop_paths
                        .entry(name_part.to_ascii_lowercase())
                        .or_default()
                        .push(path.clone());
                }
                paths.entry(path).or_default().push(package.to_owned());
            }
        }
        if image_key(&dir.metadata()?) != stamp {
            return Err(invalid());
        }
        Ok(Self {
            stamp,
            paths,
            desktop_paths,
        })
    }
}

struct PackageFile {
    path: PathBuf,
    name: String,
    sum: String,
    algorithm: Algorithm,
}

fn merge_record(found: &mut Option<PackageFile>, record: PackageFile) -> Result<(), Refusal> {
    if let Some(prior) = found {
        if prior.name != record.name
            || prior.sum != record.sum
            || prior.algorithm != record.algorithm
        {
            return Err(AppIdentityUnproven);
        }
    } else {
        *found = Some(record);
    }
    Ok(())
}

pub(super) fn package_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-' | b'_'))
}

fn candidates(path: &Path) -> Vec<PathBuf> {
    let mut candidates = vec![path.to_owned()];
    for dir in ["bin", "sbin", "lib", "lib64"] {
        let merged = Path::new("/usr").join(dir);
        let legacy = Path::new("/").join(dir);
        if let Ok(rest) = path.strip_prefix(&merged) {
            candidates.push(legacy.join(rest));
        } else if let Ok(rest) = path.strip_prefix(&legacy) {
            candidates.push(merged.join(rest));
        }
    }
    candidates
}

fn optional_owned(root: &File, path: &Path) -> Result<Option<File>, Refusal> {
    match walk(root, path, true) {
        Ok(file) => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(AppIdentityUnproven),
    }
}

fn read_limited(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(invalid());
    }
    Ok(bytes)
}

fn read_owned(root: &File, path: &Path) -> io::Result<Vec<u8>> {
    read_limited(regular_read(&walk(root, path, true)?)?, PKG_FILE_LIMIT)
}

fn dpkg_checksum(sums: &[u8], path: &Path) -> Result<String, Refusal> {
    let expected = path
        .strip_prefix("/")
        .map_err(|_| AppIdentityUnproven)?
        .as_os_str()
        .as_bytes();
    let mut found = None;
    for line in sums.split(|b| *b == b'\n').filter(|line| !line.is_empty()) {
        let Some((sum, name)) = line.split_first_chunk::<34>() else {
            return Err(AppIdentityUnproven);
        };
        if &sum[32..] != b"  " && &sum[32..] != b" *" {
            return Err(AppIdentityUnproven);
        }
        if name == expected && found.replace(checksum(&sum[..32], 32)?).is_some() {
            return Err(AppIdentityUnproven);
        }
    }
    found.ok_or(PackageChecksumUnavailable)
}

fn checksum(sum: &[u8], width: usize) -> Result<String, Refusal> {
    if sum.len() != width || !sum.iter().all(u8::is_ascii_hexdigit) {
        return Err(AppIdentityUnproven);
    }
    Ok(String::from_utf8_lossy(sum).to_ascii_lowercase())
}

fn verify_package_path(
    host: &File,
    target: &File,
    path: &Path,
    image: &Metadata,
) -> Result<(), Refusal> {
    for root in [host, target] {
        let leaf = walk(root, path, true).map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                ImageReplacedSinceLaunch
            } else {
                AppIdentityUnproven
            }
        })?;
        let metadata = leaf.metadata().map_err(|_| AppIdentityUnproven)?;
        if !metadata.is_file() || !same_file(image, &metadata) {
            return Err(ImageReplacedSinceLaunch);
        }
    }
    Ok(())
}

fn verify_rpm_install(
    root: &File,
    record: &PackageFile,
    digest: impl Fn(&mut File, ImageKey, Algorithm) -> Result<String, Refusal>,
) -> Result<(), Refusal> {
    if record.name != "rpm" {
        return Err(AppIdentityUnproven);
    }
    let leaf = walk(root, Path::new(RPM), true).map_err(|_| AppIdentityUnproven)?;
    let metadata = leaf.metadata().map_err(|_| AppIdentityUnproven)?;
    verify_package_path(root, root, &record.path, &metadata)?;
    let mut file = regular_read(&leaf).map_err(|_| AppIdentityUnproven)?;
    if digest(&mut file, image_key(&metadata), record.algorithm)? != record.sum {
        return Err(AppIdentityUnproven);
    }
    Ok(())
}

fn rpm_database(root: &File) -> Result<Option<PathBuf>, Refusal> {
    #[cfg(test)]
    lookup_tests::RPM_DATABASE_PROBES.set(lookup_tests::RPM_DATABASE_PROBES.get() + 1);
    let mut selected = None;
    for path in RPM_DBS.map(PathBuf::from) {
        let Some(directory) = optional_owned(root, &path)? else {
            continue;
        };
        if !directory
            .metadata()
            .map_err(|_| AppIdentityUnproven)?
            .is_dir()
        {
            return Err(AppIdentityUnproven);
        }
        // A legacy path may be a symlink to the canonical path. Do not pick
        // one of two distinct databases and silently ignore the other.
        let actual = fs::read_link(fd_path(&directory)).map_err(|_| AppIdentityUnproven)?;
        let populated = rpm_db_files(&directory, "discover database", &path)
            .map_err(|_| AppIdentityUnproven)?;
        if populated.iter().all(|(name, _)| name == ".rpm.lock") {
            continue;
        }
        match selected.as_ref() {
            Some((prior, _)) if prior != &actual => return Err(AppIdentityUnproven),
            Some(_) => (),
            None => selected = Some((actual, path)),
        }
    }
    Ok(selected.map(|(_, path)| path))
}

type RpmDbEntry = (OsString, ImageKey);

#[derive(Debug, PartialEq, Eq)]
enum SnapshotChange {
    Added {
        name: OsString,
        stamp: ImageKey,
    },
    Removed {
        name: OsString,
        stamp: ImageKey,
    },
    Changed {
        name: OsString,
        fields: Vec<&'static str>,
        before: ImageKey,
        after: ImageKey,
    },
}

impl fmt::Display for SnapshotChange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Added { name, stamp } => write!(f, "added {name:?}: {stamp:?}"),
            Self::Removed { name, stamp } => write!(f, "removed {name:?}: {stamp:?}"),
            Self::Changed {
                name,
                fields,
                before,
                after,
            } => write!(
                f,
                "{name:?} changed {} (before: {before:?}; after: {after:?})",
                fields.join(", ")
            ),
        }
    }
}

#[derive(Debug)]
enum RpmQueryFailure {
    Io {
        stage: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    Unprotected {
        stage: &'static str,
        path: PathBuf,
        uid: u32,
        mode: u32,
    },
    NoDatabaseFile(PathBuf),
    DatabaseDirectoryReplaced(PathBuf),
    SnapshotChanged(Box<SnapshotChange>),
    Exited {
        status: ExitStatus,
        stderr: Vec<u8>,
    },
    Stderr {
        status: ExitStatus,
        stderr: Vec<u8>,
    },
    Deadline {
        stderr: Vec<u8>,
    },
    OutputLimit,
}

impl fmt::Display for RpmQueryFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io {
                stage,
                path,
                source,
            } => write!(f, "{stage} at {}: {source}", path.display()),
            Self::Unprotected {
                stage,
                path,
                uid,
                mode,
            } => write!(
                f,
                "{stage} refused {} (uid {uid}, mode {mode:#o})",
                path.display()
            ),
            Self::NoDatabaseFile(path) => {
                write!(f, "no supported database file in {}", path.display())
            }
            Self::DatabaseDirectoryReplaced(path) => write!(
                f,
                "rpm completed, but database directory {} changed device/inode",
                path.display()
            ),
            Self::SnapshotChanged(change) => {
                write!(f, "rpm completed, but database snapshot changed: {change}")
            }
            Self::Exited { status, stderr } | Self::Stderr { status, stderr } => write!(
                f,
                "rpm {status}; stderr: {:?}",
                String::from_utf8_lossy(stderr)
            ),
            Self::Deadline { stderr } => write!(
                f,
                "rpm query passed its deadline; stderr: {:?}",
                String::from_utf8_lossy(stderr)
            ),
            Self::OutputLimit => write!(f, "rpm stdout exceeded {RPM_OUTPUT_LIMIT} bytes"),
        }
    }
}

fn rpm_io<'a>(
    stage: &'static str,
    path: &'a Path,
) -> impl FnOnce(io::Error) -> RpmQueryFailure + 'a {
    move |source| RpmQueryFailure::Io {
        stage,
        path: path.to_owned(),
        source,
    }
}

fn protected_rpm_path(
    root: &File,
    stage: &'static str,
    path: &Path,
) -> Result<File, RpmQueryFailure> {
    walk(root, path, true).map_err(rpm_io(stage, path))
}

fn rpm_db_files(
    dir: &File,
    stage: &'static str,
    db: &Path,
) -> Result<Vec<RpmDbEntry>, RpmQueryFailure> {
    let mut files = Vec::new();
    for entry in fs::read_dir(fd_path(dir)).map_err(rpm_io(stage, db))? {
        let name = entry.map_err(rpm_io(stage, db))?.file_name();
        let path = db.join(&name);
        let metadata = open_component(dir, &name)
            .and_then(|file| file.metadata())
            .map_err(rpm_io(stage, &path))?;
        let stamp = checked_rpm_file_stamp(
            stage,
            path,
            metadata.uid(),
            metadata.mode(),
            image_key(&metadata),
        )?;
        files.push((name, stamp));
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

fn snapshot_change(before: &[RpmDbEntry], after: &[RpmDbEntry]) -> Option<SnapshotChange> {
    for (name, old) in before {
        let Ok(position) = after.binary_search_by(|(candidate, _)| candidate.cmp(name)) else {
            return Some(SnapshotChange::Removed {
                name: name.clone(),
                stamp: *old,
            });
        };
        let new = &after[position].1;
        if old != new {
            let fields = [
                (old.dev != new.dev, "device"),
                (old.ino != new.ino, "inode"),
                (old.size != new.size, "size"),
                (old.mtime != new.mtime, "mtime"),
                (old.ctime != new.ctime, "ctime"),
            ]
            .into_iter()
            .filter_map(|(changed, field)| changed.then_some(field))
            .collect();
            return Some(SnapshotChange::Changed {
                name: name.clone(),
                fields,
                before: *old,
                after: *new,
            });
        }
    }
    after
        .iter()
        .find(|(name, _)| {
            before
                .binary_search_by(|(candidate, _)| candidate.cmp(name))
                .is_err()
        })
        .map(|(name, stamp)| SnapshotChange::Added {
            name: name.clone(),
            stamp: *stamp,
        })
}

fn checked_rpm_file_stamp(
    stage: &'static str,
    path: PathBuf,
    uid: u32,
    mode: u32,
    mut key: ImageKey,
) -> Result<ImageKey, RpmQueryFailure> {
    if mode & libc::S_IFMT != libc::S_IFREG || !protected_ownership(uid, mode) {
        return Err(RpmQueryFailure::Unprotected {
            stage,
            path,
            uid,
            mode,
        });
    }
    match path.file_name().map(OsStrExt::as_bytes) {
        Some(b"rpmdb.sqlite-shm") => {
            // SQLite readers update the shared-memory index, not package data.
            key.mtime = (0, 0);
            key.ctime = (0, 0);
        }
        Some(b"rpmdb.sqlite-wal") => {
            // Opening the write-ahead log can reapply its permissions. Keep
            // checking size and mtime, since the log can hold package data.
            key.ctime = (0, 0);
        }
        _ => (),
    }
    Ok(key)
}

fn rpm_records_for_paths(
    root: &File,
    db: &Path,
    paths: &[PathBuf],
    deadline: Instant,
) -> Result<Option<PackageFile>, Refusal> {
    let mut found = None;
    for (index, path) in paths.iter().enumerate() {
        // On hosts without merged /usr the alternate path may not exist.
        // Keep failure to read the primary path distinct from an unowned file.
        if index != 0 && walk(root, path, false).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            continue;
        }
        if let Some(output) = query_rpm(root, db, RpmQuery::FileOwner(path), deadline)
            .map_err(|_| AppIdentityUnproven)?
        {
            let record = rpm_record(&output, paths)
                .map_err(RpmOutputFailure::refusal)?
                .ok_or(AppIdentityUnproven)?;
            merge_record(&mut found, record)?;
        }
    }
    Ok(found)
}

fn rpm_deadline(now: Instant, caller_deadline: Option<Instant>) -> Instant {
    let limit = now + RPM_QUERY_LIMIT;
    caller_deadline.map_or(limit, |deadline| deadline.min(limit))
}

fn check_rpm_time(deadline: Instant) -> Result<(), RpmQueryFailure> {
    if Instant::now() >= deadline {
        return Err(RpmQueryFailure::Deadline { stderr: Vec::new() });
    }
    Ok(())
}

fn query_rpm(
    root: &File,
    db: &Path,
    query: RpmQuery<'_>,
    deadline: Instant,
) -> Result<Option<Vec<u8>>, RpmQueryFailure> {
    check_rpm_time(deadline)?;
    let rpm = Path::new(RPM);
    let image = protected_rpm_path(root, "verify rpm executable path ownership", rpm)?;
    let metadata = image
        .metadata()
        .map_err(rpm_io("stat rpm executable", rpm))?;
    if !metadata.is_file() || metadata.mode() & 0o111 == 0 || metadata.mode() & 0o6000 != 0 {
        return Err(RpmQueryFailure::Unprotected {
            stage: "verify rpm executable type and mode",
            path: rpm.to_owned(),
            uid: metadata.uid(),
            mode: metadata.mode(),
        });
    }
    // No user macro, plugin, or HOME configuration.
    let rc = Path::new("/usr/lib/rpm/rpmrc");
    let macros = Path::new("/usr/lib/rpm/macros");
    for config in [rc, macros] {
        let meta = protected_rpm_path(root, "verify rpm configuration path ownership", config)?
            .metadata()
            .map_err(rpm_io("stat rpm configuration", config))?;
        if !meta.is_file() {
            return Err(RpmQueryFailure::Unprotected {
                stage: "verify rpm configuration file type",
                path: config.to_owned(),
                uid: meta.uid(),
                mode: meta.mode(),
            });
        }
    }
    let directory = protected_rpm_path(
        root,
        "verify database directory path ownership before rpm",
        db,
    )?;
    let before = rpm_db_files(&directory, "read protected database files before rpm", db)?;
    if !before.iter().any(|(file, _)| {
        matches!(
            file.as_bytes(),
            b"rpmdb.sqlite" | b"Packages" | b"Packages.db"
        )
    }) {
        return Err(RpmQueryFailure::NoDatabaseFile(db.to_owned()));
    }
    check_rpm_time(deadline)?;
    let mut command = Command::new(RPM);
    command
        .env_clear()
        .env("LC_ALL", "C")
        .args(["--rcfile"])
        .arg(rc)
        .args(["--macros"])
        .arg(macros)
        .args(["--noplugins", "--dbpath"])
        .arg(db);
    query.arguments(&mut command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(rpm_io("spawn rpm", rpm))?;
    let output = match collect_rpm(&mut child, query, deadline) {
        Ok(output) => output,
        Err(failure) => {
            let _ = child.kill();
            if child.try_wait().ok().flatten().is_none() {
                // A killed child on stalled storage may not become waitable
                // by the query deadline. Reap it without holding up dispatch.
                let _ = std::thread::Builder::new().spawn(move || child.wait());
            }
            return Err(failure);
        }
    };
    let current = protected_rpm_path(
        root,
        "verify database directory path ownership after rpm",
        db,
    )?;
    if !same_file(
        &directory
            .metadata()
            .map_err(rpm_io("stat original database directory after rpm", db))?,
        &current
            .metadata()
            .map_err(rpm_io("stat current database directory after rpm", db))?,
    ) {
        return Err(RpmQueryFailure::DatabaseDirectoryReplaced(db.to_owned()));
    }
    let after = rpm_db_files(&current, "read protected database files after rpm", db)?;
    if let Some(change) = snapshot_change(&before, &after) {
        return Err(RpmQueryFailure::SnapshotChanged(Box::new(change)));
    }
    Ok(output)
}

fn collect_rpm(
    child: &mut Child,
    query: RpmQuery<'_>,
    deadline: Instant,
) -> Result<Option<Vec<u8>>, RpmQueryFailure> {
    let rpm = Path::new(RPM);
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| rpm_io("open rpm stdout", rpm)(invalid()))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| rpm_io("open rpm stderr", rpm)(invalid()))?;
    for fd in [stdout.as_raw_fd(), stderr.as_raw_fd()] {
        // SAFETY: Both descriptors name owned pipes; fcntl changes only status flags.
        if unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } < 0 {
            return Err(rpm_io("configure nonblocking rpm pipe", rpm)(
                io::Error::last_os_error(),
            ));
        }
    }
    let mut output = Vec::new();
    let mut diagnostics = Vec::new();
    let mut eof = false;
    let mut diagnostics_closed = false;
    let mut buffer = [0; 8192];
    loop {
        let Some(budget) = deadline.checked_duration_since(Instant::now()) else {
            return Err(RpmQueryFailure::Deadline {
                stderr: diagnostics,
            });
        };
        if !diagnostics_closed {
            match stderr.read(&mut buffer) {
                Ok(0) => diagnostics_closed = true,
                Ok(n) => {
                    let remaining = RPM_DIAGNOSTIC_LIMIT - diagnostics.len();
                    diagnostics.extend_from_slice(&buffer[..n.min(remaining)]);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(rpm_io("read rpm stderr", rpm)(e)),
            }
        }
        if !eof {
            match stdout.read(&mut buffer) {
                Ok(0) => eof = true,
                Ok(n) if output.len() + n <= RPM_OUTPUT_LIMIT => {
                    output.extend_from_slice(&buffer[..n]);
                    continue;
                }
                Ok(_) => return Err(RpmQueryFailure::OutputLimit),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(rpm_io("read rpm stdout", rpm)(e)),
            }
        }
        if eof && diagnostics_closed {
            if let Some(status) = child
                .try_wait()
                .map_err(rpm_io("wait for rpm exit status", rpm))?
            {
                if !status.success() {
                    if query.confirms_absence(status.code(), &output, &diagnostics) {
                        return Ok(None);
                    }
                    return Err(RpmQueryFailure::Exited {
                        status,
                        stderr: diagnostics,
                    });
                }
                // rpm can emit database errors without returning a nonzero status.
                if !diagnostics.is_empty() {
                    return Err(RpmQueryFailure::Stderr {
                        status,
                        stderr: diagnostics,
                    });
                }
                return Ok(Some(output));
            }
        }
        std::thread::sleep(budget.min(Duration::from_millis(2)));
    }
}

fn rpm_reports_unowned(output: &[u8], path: &Path) -> bool {
    output
        .strip_prefix(b"file ")
        .and_then(|rest| rest.strip_prefix(path.as_os_str().as_bytes()))
        == Some(b" is not owned by any package\n")
}

#[derive(Debug)]
enum RpmOutputFailure {
    Malformed { offset: usize, field: &'static str },
    MissingChecksum { path: PathBuf },
}

impl RpmOutputFailure {
    fn refusal(self) -> Refusal {
        match self {
            Self::Malformed { .. } => AppIdentityUnproven,
            Self::MissingChecksum { .. } => PackageChecksumUnavailable,
        }
    }
}

impl fmt::Display for RpmOutputFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed { offset, field } => write!(f, "rpm exited 0 with empty stderr, but stdout has invalid {field} in the record at byte {offset}"),
            Self::MissingChecksum { path } => write!(f, "rpm recorded {} without a file checksum", path.display()),
        }
    }
}

fn rpm_record(
    mut output: &[u8],
    candidates: &[PathBuf],
) -> Result<Option<PackageFile>, RpmOutputFailure> {
    let mut package = None;
    let mut found = None;
    let length = output.len();
    while !output.is_empty() {
        let offset = length - output.len();
        let malformed = |field| RpmOutputFailure::Malformed { offset, field };
        let path = if output.starts_with(b"'") {
            Some(rpm_path(&mut output).map_err(|_| malformed("quoted pathname"))?)
        } else {
            None
        };
        let (line, rest) = split_byte(output, b'\n').map_err(|_| malformed("record terminator"))?;
        output = rest;
        let (left, right) = split_byte(line, b'\t').map_err(|_| malformed("field separator"))?;
        let Some(path) = path else {
            let name = std::str::from_utf8(left).map_err(|_| malformed("package name"))?;
            if !package_name(name)
                || (right != b"(none)"
                    && (right.is_empty() || !right.iter().all(u8::is_ascii_digit)))
            {
                return Err(malformed("package name or digest algorithm"));
            }
            package = Some((name, right));
            continue;
        };
        if !left.is_empty() {
            return Err(malformed("pathname separator"));
        }
        let (name, algorithm) = package.ok_or_else(|| malformed("missing package header"))?;
        if right != b"(none)" && !right.iter().all(u8::is_ascii_hexdigit) {
            return Err(malformed("file checksum characters"));
        }
        let Some(path) = candidates
            .iter()
            .find(|candidate| candidate.as_os_str().as_bytes() == path)
        else {
            continue;
        };
        if right.is_empty() || right == b"(none)" {
            return Err(RpmOutputFailure::MissingChecksum { path: path.clone() });
        }
        let (algorithm, width) = match algorithm {
            b"(none)" | b"1" => (Algorithm::Md5, 32),
            b"8" => (Algorithm::Sha256, 64),
            b"9" => (Algorithm::Sha384, 96),
            b"10" => (Algorithm::Sha512, 128),
            b"11" => (Algorithm::Sha224, 56),
            _ => return Err(malformed("unsupported file digest algorithm")),
        };
        merge_record(
            &mut found,
            PackageFile {
                path: path.clone(),
                name: name.to_owned(),
                sum: checksum(right, width).map_err(|_| malformed("file checksum width"))?,
                algorithm,
            },
        )
        .map_err(|_| malformed("conflicting file record"))?;
    }
    Ok(found)
}

fn split_byte(text: &[u8], delimiter: u8) -> Result<(&[u8], &[u8]), Refusal> {
    let end = text
        .iter()
        .position(|byte| *byte == delimiter)
        .ok_or(AppIdentityUnproven)?;
    Ok((&text[..end], &text[end + 1..]))
}

// Decode rpm's single-quoted shescape field as data, never as shell syntax.
// Quoting keeps embedded newlines and tabs from creating extra record fields.
fn rpm_path(input: &mut &[u8]) -> Result<Vec<u8>, Refusal> {
    let mut remaining = &input[1..];
    let mut path = Vec::new();
    loop {
        let (segment, rest) = split_byte(remaining, b'\'')?;
        path.extend_from_slice(segment);
        if let Some(rest) = rest.strip_prefix(b"\\''") {
            path.push(b'\'');
            remaining = rest;
        } else {
            *input = rest;
            return if path.starts_with(b"/") && !path.contains(&0) {
                Ok(path)
            } else {
                Err(AppIdentityUnproven)
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::tests::{checked, require_hosted_runner, Scratch};

    #[test]
    fn rpm_budget_uses_the_earlier_deadline() {
        let now = Instant::now();
        let earlier = now + Duration::from_millis(50);
        let later = now + Duration::from_secs(30);
        assert_eq!(rpm_deadline(now, Some(earlier)), earlier);
        assert_eq!(rpm_deadline(now, Some(later)), now + Duration::from_secs(2));
        assert_eq!(rpm_deadline(now, None), now + Duration::from_secs(2));
    }

    #[test]
    fn expired_budget_stops_rpm_before_inspecting_paths() {
        let scratch = Scratch::new();
        let root = open_path(&scratch.0).unwrap();
        assert!(matches!(
            query_rpm(&root, Path::new("/no-db"), RpmQuery::FileOwner(Path::new("/no-image")), Instant::now()),
            Err(RpmQueryFailure::Deadline { stderr }) if stderr.is_empty()
        ));
    }

    #[test]
    fn usr_merge_candidates_are_exact_and_bidirectional() {
        for prefix in ["bin", "sbin", "lib", "lib64"] {
            let old = PathBuf::from(format!("/{prefix}/nested/app"));
            let new = PathBuf::from(format!("/usr/{prefix}/nested/app"));
            assert_eq!(candidates(&old), [old.clone(), new.clone()]);
            assert_eq!(candidates(&new), [new, old]);
        }
        for unowned in [
            "/usr/local/bin/fixture",
            "/opt/fixture",
            "/home/runner/bin/fixture",
        ] {
            assert_eq!(candidates(Path::new(unowned)), [PathBuf::from(unowned)]);
        }
    }

    #[test]
    fn dpkg_checksums_are_exact_and_report_a_missing_record() {
        let records = b"900150983cd24fb0d6963f7d28e17f72  bin/a b\n";
        assert_eq!(
            dpkg_checksum(records, Path::new("/bin/a b")).unwrap(),
            "900150983cd24fb0d6963f7d28e17f72"
        );
        assert_eq!(
            dpkg_checksum(records, Path::new("/bin/a")),
            Err(PackageChecksumUnavailable)
        );
        assert_eq!(
            dpkg_checksum(b"malformed\n", Path::new("/bin/a")),
            Err(AppIdentityUnproven)
        );
    }

    #[test]
    fn dpkg_requires_the_exact_installed_state_for_the_recorded_architecture() {
        for (state, result) in [
            ("install ok installed", Ok(())),
            ("hold ok installed", Ok(())),
            ("install ok unpacked", Err(AppIdentityUnproven)),
            ("install ok half-installed", Err(AppIdentityUnproven)),
            ("hold ok half-configured", Err(AppIdentityUnproven)),
            ("install reinstreq installed", Err(AppIdentityUnproven)),
            ("hold reinstreq installed", Err(AppIdentityUnproven)),
            ("deinstall ok installed", Err(AppIdentityUnproven)),
            ("purge ok installed", Err(AppIdentityUnproven)),
            ("install ok installed ", Err(AppIdentityUnproven)),
        ] {
            let text = format!("Package: sample\nStatus: {state}\nArchitecture: amd64\nDescription: sample\n continued\n");
            let status = DpkgStatus::read(text.as_bytes()).unwrap();
            assert_eq!(status.require_installed("sample"), result, "{state}");
            assert_eq!(status.require_installed("sample:amd64"), result, "{state}");
            assert_eq!(
                status.require_installed("sample:arm64"),
                Err(AppIdentityUnproven)
            );
        }
    }

    #[test]
    fn dpkg_status_rejects_missing_folded_and_duplicate_identity_fields() {
        let installed = "Package: sample\nArchitecture: amd64\nStatus: install ok installed\n";
        for malformed in [
            installed.replace("Status: install ok installed\n", ""),
            format!("{installed} extra\n"),
            format!("{installed}status: install ok unpacked\n"),
            format!("{installed}\n{installed}"),
        ] {
            assert!(
                matches!(
                    DpkgStatus::read(malformed.as_bytes()),
                    Err(AppIdentityUnproven)
                ),
                "{malformed:?}"
            );
        }
        let held = "Package: sample\nArchitecture: arm64\nStatus: hold ok installed\n";
        let two_arches = format!("{installed}\n{held}");
        let status = DpkgStatus::read(two_arches.as_bytes()).unwrap();
        assert_eq!(status.require_installed("sample"), Err(AppIdentityUnproven));
    }

    #[test]
    fn rpm_query_requires_a_complete_record_and_uses_the_header_algorithm() {
        let paths = candidates(Path::new("/usr/bin/fi'x\nture"));
        let sum = "9f".repeat(32);
        let output = format!("Example\t8\n'/bin/fi'\\''x\nture'\t{sum}\n");
        let record = rpm_record(output.as_bytes(), &paths).unwrap().unwrap();
        assert_eq!(record.path, Path::new("/bin/fi'x\nture"));
        assert_eq!(record.name, "Example");
        assert_eq!(record.algorithm, Algorithm::Sha256);
        assert_eq!(record.sum, sum);
        let output = "Legacy\t(none)\n'/bin/fi'\\''x\nture'\t900150983cd24fb0d6963f7d28e17f72\n";
        assert_eq!(
            rpm_record(output.as_bytes(), &paths)
                .unwrap()
                .unwrap()
                .algorithm,
            Algorithm::Md5
        );
        for (output, failure) in [
            (
                "Example\t8\n'/bin/fi'\\''x\nture'\t\n",
                PackageChecksumUnavailable,
            ),
            (
                "Example\t8\n'/bin/fi'\\''x\nture'\tbad\n",
                AppIdentityUnproven,
            ),
            ("Example\t8\n'/bin/fi'\\''x\nture'\t", AppIdentityUnproven),
            ("broken stderr as stdout\n", AppIdentityUnproven),
        ] {
            assert_eq!(
                rpm_record(output.as_bytes(), &paths)
                    .err()
                    .map(RpmOutputFailure::refusal),
                Some(failure)
            );
        }
        assert!(rpm_record(b"Other\t8\n'/bin/other'\t\n", &paths)
            .unwrap()
            .is_none());
    }

    const EMPTY_WAL: ImageKey = ImageKey {
        dev: 8,
        ino: 42,
        size: 0,
        mtime: (10, 20),
        ctime: (10, 20),
    };
    const CTIME_CHANGED: ImageKey = ImageKey {
        ctime: (10, 30),
        ..EMPTY_WAL
    };
    const SHARED_MEMORY: ImageKey = ImageKey {
        size: 32768,
        ..EMPTY_WAL
    };
    const SHARED_MEMORY_AFTER_READ: ImageKey = ImageKey {
        mtime: (10, 30),
        ctime: (10, 30),
        ..SHARED_MEMORY
    };
    const PROTECTED_FILE: u32 = libc::S_IFREG | 0o644;

    fn entry(name: &str, stamp: ImageKey) -> RpmDbEntry {
        let path = Path::new("/var/lib/rpm").join(name);
        let stamp = checked_rpm_file_stamp(
            "read protected database files",
            path,
            0,
            PROTECTED_FILE,
            stamp,
        )
        .unwrap();
        (name.into(), stamp)
    }

    #[test]
    fn rpm_wal_ctime_only_change_is_bookkeeping() {
        for name in ["rpmdb.sqlite-wal", "rpmdb.sqlite-shm"] {
            assert_eq!(
                snapshot_change(&[entry(name, EMPTY_WAL)], &[entry(name, CTIME_CHANGED)]),
                None,
                "{name}"
            );
        }
    }

    #[test]
    fn rpm_wal_size_change_invalidates_the_snapshot() {
        let name = "rpmdb.sqlite-wal";
        let after = ImageKey {
            size: 4096,
            ..CTIME_CHANGED
        };
        assert!(
            matches!(snapshot_change(&[entry(name, EMPTY_WAL)], &[entry(name, after)]), Some(SnapshotChange::Changed { fields, .. }) if fields == ["size"])
        );
    }

    #[test]
    fn rpm_wal_mtime_change_invalidates_the_snapshot() {
        let name = "rpmdb.sqlite-wal";
        let after = ImageKey {
            mtime: (10, 30),
            ..CTIME_CHANGED
        };
        assert!(
            matches!(snapshot_change(&[entry(name, EMPTY_WAL)], &[entry(name, after)]), Some(SnapshotChange::Changed { fields, .. }) if fields == ["mtime"])
        );
    }

    #[test]
    fn rpm_shm_mtime_and_ctime_change_is_reader_bookkeeping() {
        let name = "rpmdb.sqlite-shm";
        assert_eq!(
            snapshot_change(
                &[entry(name, SHARED_MEMORY)],
                &[entry(name, SHARED_MEMORY_AFTER_READ)]
            ),
            None
        );
    }

    #[test]
    fn rpm_shm_size_change_invalidates_the_snapshot() {
        let name = "rpmdb.sqlite-shm";
        let after = ImageKey {
            size: 65536,
            ..SHARED_MEMORY_AFTER_READ
        };
        assert!(
            matches!(snapshot_change(&[entry(name, SHARED_MEMORY)], &[entry(name, after)]), Some(SnapshotChange::Changed { fields, .. }) if fields == ["size"])
        );
    }

    #[test]
    fn rpm_main_database_ctime_change_invalidates_the_snapshot() {
        for name in ["rpmdb.sqlite", "Packages", "other-shm", "other-wal"] {
            assert!(
                matches!(snapshot_change(&[entry(name, EMPTY_WAL)], &[entry(name, CTIME_CHANGED)]), Some(SnapshotChange::Changed { fields, .. }) if fields == ["ctime"]),
                "{name}"
            );
        }
    }

    #[test]
    fn rpm_sidecars_must_still_be_root_owned_and_protected_after_the_query() {
        let stage = "read protected database files after rpm";
        for (name, before, after) in [
            ("rpmdb.sqlite-wal", EMPTY_WAL, CTIME_CHANGED),
            ("rpmdb.sqlite-shm", SHARED_MEMORY, SHARED_MEMORY_AFTER_READ),
        ] {
            let _before = entry(name, before);
            let path = Path::new("/var/lib/rpm").join(name);
            for (uid, mode) in [
                (1000, PROTECTED_FILE),
                (0, PROTECTED_FILE | 0o020),
                (0, PROTECTED_FILE | 0o002),
            ] {
                let refusal = checked_rpm_file_stamp(stage, path.clone(), uid, mode, after);
                assert!(
                    matches!(refusal, Err(RpmQueryFailure::Unprotected { stage: "read protected database files after rpm", path: rejected, uid: owner, mode: flags }) if rejected == path && owner == uid && flags == mode)
                );
            }
        }
    }

    #[test]
    fn rpm_sidecar_replacement_invalidates_the_snapshot() {
        for name in ["rpmdb.sqlite-wal", "rpmdb.sqlite-shm"] {
            for after in [
                ImageKey {
                    dev: 9,
                    ..CTIME_CHANGED
                },
                ImageKey {
                    ino: 43,
                    ..CTIME_CHANGED
                },
            ] {
                assert!(
                    snapshot_change(&[entry(name, EMPTY_WAL)], &[entry(name, after)]).is_some(),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn an_rpm_database_diagnostic_never_produces_an_unowned_result() {
        let path = Path::new("/example");
        for code in [0, 1, 7] {
            let mut child = Command::new("/bin/sh")
                .args(["-c", &format!("printf 'file /example is not owned by any package\\n'; printf 'db error' >&2; exit {code}")])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            match collect_rpm(
                &mut child,
                RpmQuery::FileOwner(path),
                Instant::now() + RPM_QUERY_LIMIT,
            )
            .unwrap_err()
            {
                RpmQueryFailure::Exited { status, stderr } if code != 0 => {
                    assert_eq!(status.code(), Some(code));
                    assert_eq!(stderr, b"db error");
                }
                RpmQueryFailure::Stderr { status, stderr } if code == 0 => {
                    assert!(status.success());
                    assert_eq!(stderr, b"db error");
                }
                error => panic!("unexpected diagnostic: {error}"),
            }
        }
    }

    #[test]
    fn rpm_unowned_diagnostic_must_match_the_exact_query_path() {
        let path = Path::new("/example");
        assert!(rpm_reports_unowned(
            b"file /example is not owned by any package\n",
            path
        ));
        assert!(!rpm_reports_unowned(
            b"file /elsewhere is not owned by any package\n",
            path
        ));
        assert!(!rpm_reports_unowned(
            b"file /example is not owned by any package\ndb error\n",
            path
        ));
    }

    #[test]
    fn rpm_snapshot_diagnostic_names_the_changed_file_and_fields() {
        let key = ImageKey {
            dev: 8,
            ino: 42,
            size: 0,
            mtime: (10, 20),
            ctime: (10, 20),
        };
        let name = OsString::from("rpmdb.sqlite-wal");
        let before = vec![(name.clone(), key)];
        let after = vec![(
            name.clone(),
            ImageKey {
                size: 8192,
                ctime: (10, 30),
                ..key
            },
        )];
        assert_eq!(
            snapshot_change(&before, &after),
            Some(SnapshotChange::Changed {
                name: name.clone(),
                fields: vec!["size", "ctime"],
                before: key,
                after: after[0].1
            })
        );
        assert_eq!(
            snapshot_change(&before, &[]),
            Some(SnapshotChange::Removed {
                name: name.clone(),
                stamp: key
            })
        );
        assert_eq!(
            snapshot_change(&[], &after),
            Some(SnapshotChange::Added {
                name,
                stamp: after[0].1
            })
        );
    }

    #[test]
    #[ignore = "ci: requires sudo, rpm/rpmbuild and a private mount namespace on GitHub-hosted Ubuntu"]
    fn native_rpm_reads_real_file_digests_from_a_system_database() {
        require_hosted_runner();
        let scratch = Scratch::new();
        let spec = scratch.0.join("fixture.spec");
        fs::write(&spec, "Name: ck-fixture\nVersion: 1\nRelease: 1\nSummary: Test file ownership\nLicense: MIT\nBuildArch: noarch\n%description\nTest file ownership\n%install\nmkdir -p %{buildroot}/mnt/ck-fixture\nprintf abc > %{buildroot}/mnt/ck-fixture/proof\n%files\n/mnt/ck-fixture/proof\n").unwrap();
        checked(
            Command::new("rpmbuild")
                .arg("--define")
                .arg(format!("_topdir {}", scratch.0.display()))
                .args(["--define", "_binary_filedigest_algorithm 8", "-bb"])
                .arg(&spec),
        );
        let db = scratch.0.join("rpmdb");
        fs::create_dir(&db).unwrap();
        checked(
            Command::new(RPM)
                .arg("--dbpath")
                .arg(&db)
                .args(["--initdb", "--noplugins"]),
        );
        checked(
            Command::new(RPM)
                .arg("--dbpath")
                .arg(&db)
                .args([
                    "-i",
                    "--justdb",
                    "--nodeps",
                    "--noscripts",
                    "--notriggers",
                    "--noplugins",
                ])
                .arg(scratch.0.join("RPMS/noarch/ck-fixture-1-1.noarch.rpm")),
        );
        // Expose the fixture through a protected path in this mount namespace.
        // A file must exist for rpm to report it as unowned rather than missing.
        let files = scratch.0.join("ck-fixture");
        fs::create_dir_all(&files).unwrap();
        fs::write(files.join("proof"), b"abc").unwrap();
        fs::write(files.join("unowned"), b"abc").unwrap();
        checked(
            Command::new("mount")
                .arg("--bind")
                .arg(&scratch.0)
                .arg("/mnt"),
        );
        let _mount = crate::identity::tests::TestMount("/mnt");
        let root = open_path(Path::new("/")).unwrap();
        let path = Path::new("/mnt/ck-fixture/proof");
        let system_db = Path::new("/mnt/rpmdb");
        let output = query_rpm(&root, system_db, RpmQuery::FileOwner(path), Instant::now() + RPM_QUERY_LIMIT).unwrap_or_else(|cause| {
            let files: Vec<_> = fs::read_dir(&db).unwrap().filter_map(Result::ok).map(|entry| entry.file_name()).collect();
            panic!("querying the private RPM fixture database mounted at /mnt (uid {}): {cause}; database entries after query: {files:?}", crate::bridge::read_effective_uid());
        }).expect("rpm -qf must find the registered file");
        let record = rpm_record(
            &output,
            &candidates(path),
        )
        .unwrap_or_else(|cause| panic!("reading the native fixture RPM record: {cause}"))
        .expect("rpm exited 0 with empty stderr, but the populated fixture database did not list /mnt/ck-fixture/proof");
        assert_eq!(record.name, "ck-fixture");
        assert_eq!(
            query_rpm(
                &root,
                system_db,
                RpmQuery::InstalledNames,
                Instant::now() + RPM_QUERY_LIMIT
            )
            .unwrap()
            .unwrap(),
            b"ck-fixture\n"
        );
        assert_eq!(
            query_rpm(
                &root,
                system_db,
                RpmQuery::DesktopPaths("ck-fixture"),
                Instant::now() + RPM_QUERY_LIMIT
            )
            .unwrap()
            .unwrap(),
            b"'/mnt/ck-fixture/proof'\n"
        );
        assert_eq!(record.algorithm, Algorithm::Sha256);
        assert_eq!(
            record.sum,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(query_rpm(
            &root,
            system_db,
            RpmQuery::FileOwner(Path::new("/mnt/ck-fixture/unowned")),
            Instant::now() + RPM_QUERY_LIMIT
        )
        .unwrap()
        .is_none());
        assert!(matches!(
            query_rpm(
                &root,
                system_db,
                RpmQuery::FileOwner(Path::new("/mnt/ck-fixture/missing")),
                Instant::now() + RPM_QUERY_LIMIT
            ),
            Err(RpmQueryFailure::Exited { .. })
        ));
        assert!(query_rpm(
            &root,
            system_db,
            RpmQuery::BrowserStatus(RpmBrowser::ChromeStable),
            Instant::now() + RPM_QUERY_LIMIT,
        )
        .expect("rpm must confirm the stable package is absent from the private inventory")
        .is_none());
    }
}
