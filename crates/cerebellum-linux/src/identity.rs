//! Descriptor-based Linux desktop app identity. Pids must come from a trusted
//! peer credential source; this module does not discover desktop applications.

use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::mem::size_of;
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use md5::Md5;
use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};

use crate::bridge::PidFd;
use crate::linux::process_generation_from_readings;
use crate::{ProcessGeneration, ProcessGenerationReading};

#[path = "desktop_entry.rs"]
pub mod desktop_entry;
mod id_maps;
mod mount_source;
mod packages;
#[cfg(test)]
mod tests;

use id_maps::{check_id_maps, with_initial_id_maps};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    AppIdentityUnproven,
    /// The sandbox of a Flatpak app hides its program and its accessibility
    /// connection, so nothing here can prove which app it is.
    FlatpakApp,
    PackageChecksumUnavailable,
    InterpreterHostedImage,
    ImageReplacedSinceLaunch,
    ExecutableMappingUnverifiable,
    OperatorAppBlocked,
    StaleReference,
}

impl Refusal {
    pub fn reason(self) -> &'static str {
        match self {
            Self::AppIdentityUnproven => "app_identity_unproven",
            Self::FlatpakApp => "flatpak_app_unsupported",
            Self::PackageChecksumUnavailable => "package_checksum_unavailable",
            Self::InterpreterHostedImage => "interpreter_hosted_image",
            Self::ImageReplacedSinceLaunch => "image_replaced_since_launch",
            Self::ExecutableMappingUnverifiable => "executable_mapping_unverifiable",
            Self::OperatorAppBlocked => "operator_app_blocked",
            Self::StaleReference => "stale_reference",
        }
    }
}

use Refusal::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedApp {
    pub generation: ProcessGeneration,
    pub exe_device: u64,
    pub exe_inode: u64,
    pub path: PathBuf,
    pub subject: String,
}

impl VerifiedApp {
    pub fn generation_evidence(&self) -> String {
        generation_evidence(self.generation, self.exe_device, self.exe_inode)
    }
}

pub fn is_subject(target: &str) -> bool {
    ["dpkg:", "rpm:", "snap:", "sha256:"]
        .iter()
        .any(|prefix| target.starts_with(prefix))
}

pub fn is_package_subject(subject: &str) -> bool {
    subject.split_once(':').is_some_and(|(scheme, package)| {
        matches!(scheme, "dpkg" | "rpm" | "snap")
            && !package.is_empty()
            && package
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-' | b'_'))
    })
}

/// The desktop session owns these caches, so rebuilding a driver does not
/// drop them. Each proof still checks procfs, paths, mounts and package records.
#[derive(Debug)]
pub struct IdentityReader {
    digests: Mutex<DigestCache>,
    packages: Mutex<packages::Database>,
}

impl IdentityReader {
    /// Create independent digest and package caches. An attempt can use its
    /// own reader when it cannot wait for an outstanding shared read.
    pub fn new() -> Result<Self, Refusal> {
        with_initial_id_maps(Self::with_id_maps)
    }

    fn with_id_maps(uid_map: &[u8], gid_map: &[u8]) -> Result<Self, Refusal> {
        check_id_maps(uid_map, gid_map)?;
        Ok(Self {
            digests: Mutex::default(),
            packages: Mutex::default(),
        })
    }
    pub fn reprove(
        &self,
        pid: u32,
        expected_generation: &str,
        subject: &str,
    ) -> Result<VerifiedApp, Refusal> {
        self.reprove_in(&ProcessDirectory::open(pid)?, expected_generation, subject)
    }

    pub(crate) fn reprove_in(
        &self,
        proc: &ProcessDirectory,
        expected_generation: &str,
        subject: &str,
    ) -> Result<VerifiedApp, Refusal> {
        let started = proc.generation()?;
        let image = proc
            .open_entry(c"exe", libc::O_PATH)
            .and_then(|file| file.metadata())
            .map_err(|_| StaleReference)?;
        if generation_evidence(started, image.dev(), image.ino()) != expected_generation {
            return Err(StaleReference);
        }
        let app = self.prove_at(proc, started)?;
        if app.generation_evidence() != expected_generation {
            return Err(StaleReference);
        }
        if app.subject != subject {
            return Err(if is_package_subject(subject) {
                ImageReplacedSinceLaunch
            } else {
                StaleReference
            });
        }
        Ok(app)
    }

    pub fn prove(&self, pid: u32) -> Result<VerifiedApp, Refusal> {
        self.prove_in(&ProcessDirectory::open(pid)?)
    }

    pub(crate) fn prove_in(&self, proc: &ProcessDirectory) -> Result<VerifiedApp, Refusal> {
        let started = proc.generation()?;
        self.prove_at(proc, started)
    }

    fn prove_at(
        &self,
        proc: &ProcessDirectory,
        started: ProcessGeneration,
    ) -> Result<VerifiedApp, Refusal> {
        self.read_at(proc, started, false).map(|(proof, _)| proof)
    }

    pub(crate) fn read_daemon_image(
        &self,
        proc: &ProcessDirectory,
    ) -> Result<(VerifiedApp, bool), Refusal> {
        self.read_at(proc, proc.generation()?, true)
    }

    fn read_at(
        &self,
        proc: &ProcessDirectory,
        started: ProcessGeneration,
        classify_deleted_libraries: bool,
    ) -> Result<(VerifiedApp, bool), Refusal> {
        let root = proc
            .open_entry(c"root", libc::O_PATH | libc::O_DIRECTORY)
            .map_err(|_| ExecutableMappingUnverifiable)?;
        check_flatpak(proc, &root)?;
        let mut exe = proc
            .open_entry(c"exe", libc::O_RDONLY | libc::O_NONBLOCK)
            .map_err(|_| AppIdentityUnproven)?;
        let metadata = exe.metadata().map_err(|_| AppIdentityUnproven)?;
        let path = fs::read_link(fd_path(&exe)).map_err(|_| AppIdentityUnproven)?;
        let key = image_key(&metadata);
        check_exe(&path, &metadata)?;

        let mounts = Mounts::read(proc)?;
        let leaf = walk(&root, &path, false).map_err(|_| ExecutableMappingUnverifiable)?;
        if !same_file(
            &metadata,
            &leaf.metadata().map_err(|_| ExecutableMappingUnverifiable)?,
        ) {
            return Err(ImageReplacedSinceLaunch);
        }
        let exe_mount = mounts.trusted_mount(&leaf)?;
        if mount_id(&exe).map_err(|_| ExecutableMappingUnverifiable)? != exe_mount.id {
            return Err(ExecutableMappingUnverifiable);
        }
        let mappings = proc
            .read_entry(c"maps")
            .map_err(|_| ExecutableMappingUnverifiable)?;
        let deleted_library = check_mappings(&mappings, classify_deleted_libraries, |mapping| {
            if mapping.deleted {
                mapping.replacement_library(&root, &metadata, &mounts)
            } else {
                mapping.verify(&root, &metadata, &mounts)
            }
        })?;
        check_basename(&path)?;

        let host_root = open_path(Path::new("/")).map_err(|_| AppIdentityUnproven)?;
        let subject = if path.starts_with("/snap") {
            snap_subject(&host_root, &path, exe_mount, &mounts.host)?
        } else {
            self.packages
                .lock()
                .map_err(|_| AppIdentityUnproven)?
                .subject(
                    &host_root,
                    &root,
                    &path,
                    &mut exe,
                    |file, key, algorithm| self.digest(file, key, algorithm),
                )?
                .map_or_else(
                    || {
                        self.digest(&mut exe, key, Algorithm::Sha256)
                            .map(|sum| format!("sha256:{sum}"))
                    },
                    Ok,
                )?
        };
        if subject
            .split_once(':')
            .is_some_and(|(_, name)| name.eq_ignore_ascii_case("alfonso"))
        {
            return Err(OperatorAppBlocked);
        }

        let current = proc
            .open_entry(c"exe", libc::O_PATH)
            .and_then(|file| file.metadata())
            .map_err(|_| StaleReference)?;
        let current_root = proc
            .open_entry(c"root", libc::O_PATH | libc::O_DIRECTORY)
            .map_err(|_| StaleReference)?;
        if current.nlink() == 0 {
            return Err(ImageReplacedSinceLaunch);
        }
        if proc.generation()? != started
            || image_key(&current) != key
            || (deleted_library
                && !proc
                    .read_entry(c"maps")
                    .is_ok_and(|current| current == mappings))
            || !same_file(
                &root.metadata().map_err(|_| StaleReference)?,
                &current_root.metadata().map_err(|_| StaleReference)?,
            )
            || mount_id(&root).map_err(|_| StaleReference)?
                != mount_id(&current_root).map_err(|_| StaleReference)?
            || !mounts.same_namespace(proc)?
        {
            return Err(StaleReference);
        }
        Ok((
            VerifiedApp {
                generation: started,
                exe_device: key.dev,
                exe_inode: key.ino,
                path,
                subject,
            },
            deleted_library,
        ))
    }

    fn digest(
        &self,
        file: &mut File,
        image: ImageKey,
        algorithm: Algorithm,
    ) -> Result<String, Refusal> {
        let mount = cache_mount_id(file);
        let generation = inode_generation(file);
        self.digest_with_readings(file, image, algorithm, mount, generation)
    }

    fn digest_with_readings(
        &self,
        file: &mut File,
        image: ImageKey,
        algorithm: Algorithm,
        mount: Option<CacheMountId>,
        generation: Option<u32>,
    ) -> Result<String, Refusal> {
        let key = mount.zip(generation).map(|(mount, generation)| DigestKey {
            image,
            mount,
            generation,
        });
        let mut cache = self.digests.lock().map_err(|_| AppIdentityUnproven)?;
        if let Some(sum) = key.and_then(|key| cache.values.get(&(key, algorithm))) {
            return Ok(sum.clone());
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|_| AppIdentityUnproven)?;
        let sum = match algorithm {
            Algorithm::Md5 => hash::<Md5>(file),
            Algorithm::Sha224 => hash::<Sha224>(file),
            Algorithm::Sha256 => hash::<Sha256>(file),
            Algorithm::Sha384 => hash::<Sha384>(file),
            Algorithm::Sha512 => hash::<Sha512>(file),
        }
        .map_err(|_| AppIdentityUnproven)?;
        if image_key(&file.metadata().map_err(|_| AppIdentityUnproven)?) != image {
            return Err(ImageReplacedSinceLaunch);
        }
        if let Some(key) = key {
            if cache.values.len() >= 4096 {
                cache.values.clear();
            }
            cache.values.insert((key, algorithm), sum.clone());
        }
        #[cfg(test)]
        {
            cache.hashes += 1;
        }
        Ok(sum)
    }
}

pub(crate) fn process_image_generation(pid: u32) -> Result<String, Refusal> {
    ProcessDirectory::open(pid)?.image_generation()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PidNamespace {
    pub device: u64,
    pub inode: u64,
}

impl PidNamespace {
    fn from_metadata(meta: Metadata) -> Self {
        Self {
            device: meta.dev(),
            inode: meta.ino(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct Procfs(File);

#[derive(Debug)]
pub(crate) struct SocketPeerProcess {
    pub(crate) procfs: Procfs,
    dir: ProcessDirectory,
    pub(crate) pidfd: Option<PidFd>,
}

pub(crate) fn socket_pidfd(reading: io::Result<PidFd>) -> Result<Option<PidFd>, Refusal> {
    // Without SO_PEERPIDFD, a held directory and generation checks cannot rule
    // out reuse before the directory open.
    PidFd::read_optional_peer(reading).map_err(|_| StaleReference)
}

impl SocketPeerProcess {
    pub(crate) fn open(socket: BorrowedFd<'_>, pid: u32) -> Result<Self, Refusal> {
        Self::bind(pid, socket_pidfd(PidFd::open_peer(socket))?)
    }

    pub(crate) fn bind(pid: u32, pidfd: Option<PidFd>) -> Result<Self, Refusal> {
        let procfs = Procfs::open().map_err(|_| StaleReference)?;
        let dir = procfs.open_process(pid)?;
        let process = Self { procfs, dir, pidfd };
        // fdinfo and /proc/<pid> use the same procfs mount. A live pidfd that
        // names this slot after open rules out reuse before the directory was held.
        if let Some(pidfd) = &process.pidfd {
            let observed = pidfd
                .read_pid_with(|fd| process.procfs.read_fdinfo(fd))
                .map_err(|_| StaleReference)?;
            if observed.and_then(|pid| u32::try_from(pid).ok()) != Some(pid) {
                return Err(StaleReference);
            }
            process.check_live()?;
        }
        Ok(process)
    }

    pub(crate) fn check_live(&self) -> Result<(), Refusal> {
        if let Some(pidfd) = &self.pidfd {
            if pidfd.read_ready().map_err(|_| StaleReference)? {
                return Err(StaleReference);
            }
        }
        Ok(())
    }

    pub(crate) fn read<T>(
        &self,
        read: impl FnOnce(&ProcessDirectory) -> Result<T, Refusal>,
    ) -> Result<T, Refusal> {
        self.check_live()?;
        let result = read(&self.dir)?;
        self.check_live()?;
        Ok(result)
    }
}

impl Procfs {
    pub(crate) fn open() -> io::Result<Self> {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open("/proc")
            .map(Self)
    }

    pub(crate) fn open_process(&self, pid: u32) -> Result<ProcessDirectory, Refusal> {
        let path = CString::new(pid.to_string()).expect("numeric PID");
        let dir = open_at(
            &self.0,
            &path,
            libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
        .map_err(|_| StaleReference)?;
        Ok(ProcessDirectory { pid, dir })
    }

    pub(crate) fn read_pid_namespace(&self) -> io::Result<PidNamespace> {
        open_at(&self.0, c"self/ns/pid", libc::O_PATH)?
            .metadata()
            .map(PidNamespace::from_metadata)
    }

    pub(crate) fn read_fdinfo(&self, fd: i32) -> io::Result<String> {
        let path = CString::new(format!("self/fdinfo/{fd}")).expect("numeric descriptor");
        let mut text = String::new();
        open_at(&self.0, &path, libc::O_RDONLY)?.read_to_string(&mut text)?;
        Ok(text)
    }

    pub(crate) fn read_thread_group_ids(&self) -> io::Result<Vec<u32>> {
        let mut status = Vec::new();
        open_at(&self.0, c"self/status", libc::O_RDONLY)?.read_to_end(&mut status)?;
        thread_group_ids(&status)
    }
}

fn thread_group_ids(status: &[u8]) -> io::Result<Vec<u32>> {
    let mut fields = status
        .split(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_prefix(b"NStgid:"));
    let ids = fields.next().ok_or_else(invalid)?;
    if fields.next().is_some() {
        return Err(invalid());
    }
    std::str::from_utf8(ids)
        .map_err(|_| invalid())?
        .split_ascii_whitespace()
        .map(|number| number.parse().map_err(|_| invalid()))
        .collect()
}

#[derive(Debug)]
pub(crate) struct ProcessDirectory {
    pid: u32,
    dir: File,
}

impl ProcessDirectory {
    pub(crate) fn open(pid: u32) -> Result<Self, Refusal> {
        let dir = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(format!("/proc/{pid}"))
            .map_err(|_| StaleReference)?;
        Ok(Self { pid, dir })
    }

    pub(crate) fn read_pid_namespace(&self) -> Result<PidNamespace, Refusal> {
        self.open_entry(c"ns/pid", libc::O_PATH)
            .and_then(|file| file.metadata())
            .map(PidNamespace::from_metadata)
            .map_err(|_| StaleReference)
    }

    pub(crate) fn image_generation(&self) -> Result<String, Refusal> {
        self.executable_snapshot().map(|(_, generation)| generation)
    }

    pub(crate) fn executable_snapshot(&self) -> Result<(File, String), Refusal> {
        let started = self.generation()?;
        let exe = self
            .open_entry(c"exe", libc::O_PATH)
            .map_err(|_| StaleReference)?;
        let image = exe.metadata().map_err(|_| StaleReference)?;
        if image.nlink() == 0 || self.generation()? != started {
            return Err(StaleReference);
        }
        Ok((exe, generation_evidence(started, image.dev(), image.ino())))
    }

    fn open_entry(&self, name: &CStr, flags: libc::c_int) -> io::Result<File> {
        open_at(&self.dir, name, flags)
    }

    fn read_entry(&self, name: &CStr) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open_entry(name, libc::O_RDONLY)?
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    }

    pub(crate) fn generation(&self) -> Result<ProcessGeneration, Refusal> {
        match process_generation_from_readings(
            fs::read_to_string("/proc/sys/kernel/random/boot_id"),
            || {
                let mut stat = String::new();
                self.open_entry(c"stat", libc::O_RDONLY)?
                    .read_to_string(&mut stat)?;
                Ok(stat)
            },
        ) {
            ProcessGenerationReading::Started {
                boot_id,
                start_ticks,
            } => Ok(ProcessGeneration {
                pid: self.pid,
                boot_id,
                start_ticks,
            }),
            _ => Err(StaleReference),
        }
    }
}

pub(crate) fn generation_evidence(
    generation: ProcessGeneration,
    exe_dev: u64,
    exe_ino: u64,
) -> String {
    use std::fmt::Write;
    let mut boot = String::with_capacity(32);
    for byte in generation.boot_id {
        let _ = write!(boot, "{byte:02x}");
    }
    format!("{boot}:{}:{exe_dev}:{exe_ino}", generation.start_ticks)
}

fn check_flatpak(proc: &ProcessDirectory, root: &File) -> Result<(), Refusal> {
    let cgroup = proc
        .read_entry(c"cgroup")
        .map_err(|_| AppIdentityUnproven)?;
    if cgroup
        .split(|b| matches!(b, b'/' | b':'))
        .any(|part| part.starts_with(b"app-flatpak-"))
    {
        return Err(FlatpakApp);
    }
    match open_at(root, c".flatpak-info", libc::O_PATH | libc::O_NOFOLLOW) {
        Ok(_) => Err(FlatpakApp),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(AppIdentityUnproven),
    }
}

fn check_exe(path: &Path, metadata: &Metadata) -> Result<(), Refusal> {
    let raw = path.as_os_str().as_bytes();
    let anonymous = path.file_name().and_then(OsStr::to_str).and_then(|name| {
        name.strip_prefix('#')?
            .strip_suffix(" (deleted)")?
            .parse::<u64>()
            .ok()
    }) == Some(metadata.ino());
    if !metadata.is_file() || !path.is_absolute() || raw.starts_with(b"/memfd:") || anonymous {
        return Err(ExecutableMappingUnverifiable);
    }
    if metadata.nlink() == 0 {
        return Err(ImageReplacedSinceLaunch);
    }
    Ok(())
}

fn check_basename(path: &Path) -> Result<(), Refusal> {
    match basename_kind(path) {
        BasenameKind::MissingOrNonUtf8 | BasenameKind::NamespaceHelper => Err(AppIdentityUnproven),
        BasenameKind::DesktopOrOperator => Err(OperatorAppBlocked),
        BasenameKind::Interpreter => Err(InterpreterHostedImage),
        BasenameKind::Other => Ok(()),
    }
}

/// What a path's name is associated with, without a launch or identity verdict.
pub enum BasenameKind {
    MissingOrNonUtf8,
    NamespaceHelper,
    DesktopOrOperator,
    Interpreter,
    Other,
}

pub fn basename_kind(path: &Path) -> BasenameKind {
    let Some(basename) = path.file_name().and_then(OsStr::to_str) else {
        return BasenameKind::MissingOrNonUtf8;
    };
    if matches!(basename, "xdg-dbus-proxy" | "bwrap") {
        return BasenameKind::NamespaceHelper;
    }
    let prefix = |prefixes: &[&str]| prefixes.iter().any(|p| basename.starts_with(p));
    if matches!(
        basename,
        "polkit-gnome-authentication-agent-1"
            | "polkit-kde-authentication-agent-1"
            | "polkit-mate-authentication-agent-1"
            | "polkit-ukui-authentication-agent-1"
            | "lxpolkit"
            | "lxqt-policykit-agent"
            | "lxqt-sudo"
            | "kdesu"
            | "xfce-polkit"
            | "budgie-polkit-dialog"
            // Pantheon, elementary's desktop.
            | "io.elementary.desktop.agent-polkit"
            | "dde-polkit-agent"
            | "hyprpolkitagent"
            | "soteria"
            // COSMIC shows the question in its on-screen display.
            | "cosmic-osd"
            | "gcr-prompter"
            | "ksshaskpass"
            | "gnome-shell"
            // Cinnamon asks for the administrator password itself, as GNOME does.
            | "cinnamon"
            | "plasmashell"
            | "kwin_x11"
            | "kwin_wayland"
    ) || basename.eq_ignore_ascii_case("alfonso")
        || prefix(&["xdg-desktop-portal", "pinentry", "ssh-askpass", "kwalletd"])
        || path
            .parent()
            .into_iter()
            .flat_map(Path::ancestors)
            .any(|dir| {
                dir.file_name()
                    .is_some_and(|name| name.as_bytes().starts_with(b"polkit"))
                    && (dir.starts_with("/usr/libexec") || dir.starts_with("/usr/lib"))
            })
    {
        return BasenameKind::DesktopOrOperator;
    }
    if matches!(
        basename,
        "node"
            | "nodejs"
            | "java"
            | "sh"
            | "bash"
            | "dash"
            | "zsh"
            | "ld.so"
            | "mono"
            // `mono` is a link to this program, and `cjs` one to `cjs-console`.
            | "mono-sgen"
            | "cjs"
            | "cjs-console"
            | "dotnet"
            | "qml"
            | "qmlscene"
            | "R"
            | "Rscript"
            | "bun"
            | "deno"
            | "wine"
            | "wine64"
            | "wine-preloader"
            | "wine64-preloader"
            // They show the questions of any script that starts them.
            | "zenity"
            | "kdialog"
            | "yad"
    ) || prefix(&[
        "python", "perl", "ruby", "gjs", "ld-linux", "electron", "lua", "tclsh", "wish", "php",
        "guile", "pypy",
    ]) || path
        .strip_prefix("/usr/lib")
        .ok()
        .and_then(|p| p.components().next())
        .is_some_and(|c| c.as_os_str().as_bytes().starts_with(b"electron"))
    {
        return BasenameKind::Interpreter;
    }
    BasenameKind::Other
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Algorithm {
    Md5,
    Sha224,
    Sha256,
    Sha384,
    Sha512,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageKey {
    dev: u64,
    ino: u64,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

fn image_key(metadata: &Metadata) -> ImageKey {
    ImageKey {
        dev: metadata.dev(),
        ino: metadata.ino(),
        size: metadata.size(),
        mtime: (metadata.mtime(), metadata.mtime_nsec()),
        ctime: (metadata.ctime(), metadata.ctime_nsec()),
    }
}

#[derive(Debug, Default)]
struct DigestCache {
    values: HashMap<(DigestKey, Algorithm), String>,
    #[cfg(test)]
    hashes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct DigestKey {
    image: ImageKey,
    mount: CacheMountId,
    generation: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum CacheMountId {
    Unique(u64),
    Legacy(u64),
}

fn cache_mount_id(file: &File) -> Option<CacheMountId> {
    cache_mount_id_from(|mask| statx_mount_id(file, mask).ok())
}

fn cache_mount_id_from(mut read: impl FnMut(u32) -> Option<u64>) -> Option<CacheMountId> {
    // Linux stat.h exposes this bit since 6.8; the pinned libc does not yet name it.
    const STATX_MNT_ID_UNIQUE: u32 = 0x0000_4000;
    read(STATX_MNT_ID_UNIQUE)
        .map(CacheMountId::Unique)
        .or_else(|| read(libc::STATX_MNT_ID).map(CacheMountId::Legacy))
}

fn inode_generation(file: &File) -> Option<u32> {
    // FS_IOC_GETVERSION is _IOR('v', 1, long), but the kernel copies an int.
    // SAFETY: The held fd and a writable integer are valid for this ioctl.
    let request = 0x8000_7601 | ((size_of::<libc::c_long>() as libc::c_ulong) << 16);
    let mut generation = 0u32;
    (unsafe { libc::ioctl(file.as_raw_fd(), request as _, &mut generation) } == 0)
        .then_some(generation)
}

fn hash<D: Digest + io::Write>(file: &mut File) -> io::Result<String>
where
    sha2::digest::Output<D>: std::fmt::LowerHex,
{
    let mut state = D::new();
    io::copy(file, &mut state)?;
    Ok(format!("{:x}", state.finalize()))
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn protected(meta: &Metadata) -> bool {
    protected_ownership(meta.uid(), meta.mode())
}

fn protected_ownership(uid: u32, mode: u32) -> bool {
    uid == 0 && mode & 0o022 == 0
}

fn open_path(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(path)
}

fn open_at(dir: &File, name: &CStr, flags: libc::c_int) -> io::Result<File> {
    // SAFETY: The directory and NUL-terminated path live across openat. Callers
    // pass only flags that do not require a mode argument.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful openat returns a fresh descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn regular_read(file: &File) -> io::Result<File> {
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    File::open(fd_path(file))
}

#[repr(C)]
struct OpenHow {
    flags: u64,
    mode: u64,
    resolve: u64,
}

fn open_component(dir: &File, name: &OsStr) -> io::Result<File> {
    let name = CString::new(name.as_bytes())?;
    let how = OpenHow {
        flags: (libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64,
        mode: 0,
        resolve: 0x10 | 0x02,
    }; // RESOLVE_IN_ROOT | RESOLVE_NO_MAGICLINKS
       // SAFETY: Both syscall arguments point to initialized objects held across the call.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            dir.as_raw_fd(),
            name.as_ptr(),
            &how,
            size_of::<OpenHow>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Successful openat2 returned a fresh file descriptor.
    Ok(unsafe { File::from_raw_fd(fd as libc::c_int) })
}

fn link_contents(link: &File) -> io::Result<PathBuf> {
    let mut text = [0; 4096];
    // SAFETY: Empty path asks readlinkat to read the held O_PATH symlink; text is writable.
    let len = unsafe {
        libc::readlinkat(
            link.as_raw_fd(),
            c"".as_ptr(),
            text.as_mut_ptr().cast(),
            text.len(),
        )
    };
    if len < 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize == text.len() {
        return Err(invalid());
    }
    Ok(OsString::from_vec(text[..len as usize].to_vec()).into())
}

fn path_parts(path: &Path) -> VecDeque<OsString> {
    path.components()
        .map(|c| c.as_os_str().to_owned())
        .collect()
}

fn walk(root: &File, path: &Path, require_protected: bool) -> io::Result<File> {
    let root_meta = root.metadata()?;
    if !path.is_absolute() || !root_meta.is_dir() {
        return Err(invalid());
    }
    if require_protected && !protected(&root_meta) {
        return Err(unprotected_component(OsStr::new("/"), &root_meta));
    }
    let mut parents = vec![root.try_clone()?];
    let mut parts = path_parts(path);
    let mut followed = 0;
    while let Some(part) = parts.pop_front() {
        match part.as_bytes() {
            b"/" => parents.truncate(1),
            b"." => (),
            b".." => {
                if parents.len() > 1 {
                    parents.pop();
                }
            }
            _ => {
                let leaf = open_component(parents.last().ok_or_else(invalid)?, &part)?;
                let meta = leaf.metadata()?;
                if meta.file_type().is_symlink() {
                    if followed == 40 {
                        return Err(invalid());
                    }
                    if require_protected && meta.uid() != 0 {
                        return Err(unprotected_component(&part, &meta));
                    }
                    followed += 1;
                    let mut target = path_parts(&link_contents(&leaf)?);
                    target.append(&mut parts);
                    parts = target;
                } else if require_protected && !protected(&meta) {
                    return Err(unprotected_component(&part, &meta));
                } else if parts.is_empty() {
                    return Ok(leaf);
                } else if meta.is_dir() {
                    parents.push(leaf);
                } else {
                    return Err(invalid());
                }
            }
        }
    }
    parents.pop().ok_or_else(invalid)
}

fn unprotected_component(component: &OsStr, metadata: &Metadata) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!(
            "unprotected path component {component:?} (uid {}, mode {:#o})",
            metadata.uid(),
            metadata.mode()
        ),
    )
}

type Device = (u32, u32);

fn device(dev: u64) -> Device {
    (
        libc::major(dev as libc::dev_t),
        libc::minor(dev as libc::dev_t),
    )
}

fn parse_device(text: &[u8], radix: u32) -> Option<Device> {
    let (major, minor) = std::str::from_utf8(text).ok()?.split_once(':')?;
    Some((
        u32::from_str_radix(major, radix).ok()?,
        u32::from_str_radix(minor, radix).ok()?,
    ))
}

fn mount_id(file: &File) -> io::Result<u64> {
    statx_mount_id(file, libc::STATX_MNT_ID)
}

fn statx_mount_id(file: &File, mask: u32) -> io::Result<u64> {
    // SAFETY: statx fills initialized storage, with the empty path naming the held fd.
    let mut stat: libc::statx = unsafe { std::mem::zeroed() };
    if unsafe {
        libc::statx(
            file.as_raw_fd(),
            c"".as_ptr(),
            libc::AT_EMPTY_PATH,
            mask,
            &mut stat,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    if stat.stx_mask & mask == 0 {
        return Err(invalid());
    }
    Ok(stat.stx_mnt_id)
}

#[derive(Debug)]
struct Mapping<'a> {
    path: &'a [u8],
    dev: Device,
    ino: u64,
    deleted: bool,
}

impl<'a> Mapping<'a> {
    fn parse(text: &'a [u8]) -> Result<Option<Self>, Refusal> {
        Self::read_with_deleted(text, false)
    }

    fn read_with_deleted(mut text: &'a [u8], allow_deleted: bool) -> Result<Option<Self>, Refusal> {
        let mut token = || {
            text = text.trim_ascii_start();
            let end = text
                .iter()
                .position(|c| c.is_ascii_whitespace())
                .ok_or(ExecutableMappingUnverifiable)?;
            let value = &text[..end];
            text = &text[end..];
            Ok(value)
        };
        token()?; // address range
        if token()?.get(2) != Some(&b'x') {
            return Ok(None);
        }
        token()?; // file offset
        let dev = parse_device(token()?, 16).ok_or(ExecutableMappingUnverifiable)?;
        // The inode may be the last field when no pathname is printed.
        let text = text.trim_ascii_start();
        let end = text
            .iter()
            .position(|c| c.is_ascii_whitespace())
            .unwrap_or(text.len());
        let ino: u64 = std::str::from_utf8(&text[..end])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or(ExecutableMappingUnverifiable)?;
        let path = text[end..].trim_ascii_start();
        if ino == 0 && (path.is_empty() || (path.starts_with(b"[") && path.ends_with(b"]"))) {
            return Ok(None); // e.g. JIT pages, vDSO
        }
        if ino == 0 || path.starts_with(b"/memfd:") || !path.starts_with(b"/") {
            return Err(ExecutableMappingUnverifiable);
        }
        let deleted = path.ends_with(b" (deleted)");
        if deleted && !allow_deleted {
            return Err(ImageReplacedSinceLaunch);
        }
        // procfs escapes newlines but not literal backslashes. Neither spelling
        // can establish a unique pathname.
        if path.windows(4).any(|part| part == b"\\012") {
            return Err(ExecutableMappingUnverifiable);
        }
        Ok(Some(Self {
            path,
            dev,
            ino,
            deleted,
        }))
    }

    fn verify(&self, root: &File, exe: &Metadata, mounts: &Mounts) -> Result<(), Refusal> {
        let path = Path::new(OsStr::from_bytes(self.path));
        // The maps device can be the btrfs superblock device. Only a real
        // fstat match (not the maps tuple) can exempt the executable itself.
        let is_exe = self.ino == exe.ino()
            && walk(root, path, false)
                .ok()
                .and_then(|leaf| leaf.metadata().ok())
                .is_some_and(|meta| same_file(exe, &meta));
        let leaf = walk(root, path, !is_exe).map_err(|_| ExecutableMappingUnverifiable)?;
        let meta = leaf.metadata().map_err(|_| ExecutableMappingUnverifiable)?;
        let mount = mounts.trusted_mount(&leaf)?;
        if !meta.is_file()
            || (is_exe && !same_file(exe, &meta))
            || meta.ino() != self.ino
            || (self.dev != device(meta.dev()) && self.dev != mount.dev)
        {
            return Err(ExecutableMappingUnverifiable);
        }
        Ok(())
    }

    fn replacement_library(
        &self,
        root: &File,
        exe: &Metadata,
        mounts: &Mounts,
    ) -> Result<(), Refusal> {
        let replaced = ImageReplacedSinceLaunch;
        let original = self.deleted_library_path().ok_or(replaced)?;
        if self.ino == exe.ino() {
            return Err(replaced);
        }
        // procfs can also print the suffix for a literal pathname. Do not
        // infer deletion if a file with that spelling exists or is unreadable.
        if !matches!(walk(root, Path::new(OsStr::from_bytes(self.path)), true), Err(error) if error.kind() == io::ErrorKind::NotFound)
        {
            return Err(replaced);
        }
        let leaf = walk(root, original, true).map_err(|_| replaced)?;
        mounts.trusted_mount(&leaf).map_err(|_| replaced)?;
        let meta = leaf.metadata().map_err(|_| replaced)?;
        let mut file = regular_read(&leaf).map_err(|_| replaced)?;
        let mut header = [0; 18];
        file.read_exact(&mut header).map_err(|_| replaced)?;
        // This chooses the explanation for a refusal; it never admits these
        // mappings. We need evidence of a protected replacement, not another
        // package digest for a library the running service does not map.
        if meta.ino() == self.ino || !shared_elf(&header) {
            return Err(replaced);
        }
        Ok(())
    }

    fn deleted_library_path(&self) -> Option<&Path> {
        let path = Path::new(OsStr::from_bytes(self.path.strip_suffix(b" (deleted)")?));
        if path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
            || ![
                "/usr/lib",
                "/usr/lib64",
                "/usr/lib32",
                "/lib",
                "/lib64",
                "/lib32",
            ]
            .iter()
            .any(|root| path.starts_with(root))
        {
            return None;
        }
        let (stem, version) = path.file_name()?.to_str()?.split_once(".so")?;
        (!stem.is_empty() && (version.is_empty() || version.starts_with('.'))).then_some(path)
    }
}

fn shared_elf(header: &[u8; 18]) -> bool {
    header.starts_with(b"\x7fELF")
        && matches!(header[4], 1 | 2)
        && header[6] == 1
        && matches!((header[5], &header[16..18]), (1, [3, 0]) | (2, [0, 3]))
}

fn check_mappings(
    mappings: &[u8],
    classify_deleted_libraries: bool,
    mut check: impl FnMut(&Mapping<'_>) -> Result<(), Refusal>,
) -> Result<bool, Refusal> {
    let mut deleted_library = false;
    for line in mappings
        .split(|b| *b == b'\n')
        .filter(|line| !line.is_empty())
    {
        let mapping = if classify_deleted_libraries {
            Mapping::read_with_deleted(line, true)?
        } else {
            Mapping::parse(line)?
        };
        if let Some(mapping) = mapping {
            check(&mapping)?;
            deleted_library |= mapping.deleted;
        }
    }
    Ok(deleted_library)
}

#[derive(Debug)]
struct Mount {
    id: u64,
    dev: Device,
    root: PathBuf,
    target: PathBuf,
    readonly: bool,
    nosuid: bool,
    fs_type: String,
    source: PathBuf,
}

impl Mount {
    fn read(path: &Path) -> io::Result<HashMap<u64, Self>> {
        Self::records(&fs::read(path)?)
    }

    fn records(text: &[u8]) -> io::Result<HashMap<u64, Self>> {
        text.split(|b| *b == b'\n')
            .filter(|line| !line.is_empty())
            .map(|line| {
                Self::parse(line)
                    .map(|mount| (mount.id, mount))
                    .ok_or_else(invalid)
            })
            .collect()
    }

    fn parse(line: &[u8]) -> Option<Self> {
        let mut fields = line.split(|b| *b == b' ');
        let id = std::str::from_utf8(fields.next()?).ok()?.parse().ok()?;
        fields.next()?; // parent mount
        let dev = parse_device(fields.next()?, 10)?;
        let root = mount_path(fields.next()?)?;
        let target = mount_path(fields.next()?)?;
        let options = fields.next()?;
        let has_option = |value: &[u8]| options.split(|b| *b == b',').any(|part| part == value);
        fields.find(|field| *field == b"-")?;
        let fs_type = std::str::from_utf8(fields.next()?).ok()?.to_owned();
        let source = mount_path(fields.next()?)?;
        Some(Self {
            id,
            dev,
            root,
            target,
            readonly: has_option(b"ro"),
            nosuid: has_option(b"nosuid"),
            fs_type,
            source,
        })
    }

    fn trusted(&self, host: &HashMap<u64, Self>) -> bool {
        if self.fs_type.starts_with("fuse")
            || matches!(
                self.fs_type.as_str(),
                "tmpfs" | "overlay" | "overlayfs" | "zfs" | "nfs" | "nfs4" | "virtiofs" | "9p"
            )
        {
            return false;
        }
        let Some(dev) = self.source_device() else {
            return false;
        };
        let Ok(source) = mount_source::BlockSource::read(dev) else {
            return false;
        };
        #[cfg(not(test))]
        let fixture = false;
        #[cfg(test)]
        let fixture = self.fs_type == "btrfs" && tests::BTRFS_FIXTURE_DEVICE.get() == Some(dev);
        self.trusted_source(&source, fixture, |backing| {
            self.snap_loop(dev, backing, host, |canonical| {
                open_path(Path::new("/")).is_ok_and(|root| {
                    canonical.source_device() == Some(dev)
                        && walk(&root, backing, true)
                            .and_then(|file| file.metadata())
                            .is_ok_and(|meta| meta.is_file())
                        && snap_current(&root, &canonical.target).is_ok()
                })
            })
        })
    }

    fn trusted_source(
        &self,
        source: &mount_source::BlockSource,
        fixture: bool,
        snap_loop: impl FnOnce(&Path) -> bool,
    ) -> bool {
        (!self.nosuid || fixture)
            && !source.removable
            && source
                .loop_backing
                .as_deref()
                .is_none_or(|backing| fixture || snap_loop(backing))
    }

    fn snap_loop(
        &self,
        dev: Device,
        backing: &Path,
        host: &HashMap<u64, Mount>,
        protected_snap: impl Fn(&Mount) -> bool,
    ) -> bool {
        // A strict snap can bind its base snap elsewhere in its namespace.
        // Prove the source against the canonical mount, not the local target.
        self.dev == dev
            && self.readonly
            && self.fs_type == "squashfs"
            && host.values().any(|canonical| {
                canonical.dev == dev
                    && canonical.root == Path::new("/")
                    && canonical.readonly
                    && !canonical.nosuid
                    && canonical.fs_type == "squashfs"
                    && canonical.snap_backing().as_deref() == Some(backing)
                    && protected_snap(canonical)
            })
    }

    fn snap_backing(&self) -> Option<PathBuf> {
        let target = self.target.strip_prefix("/snap").ok()?;
        let mut parts = target.components();
        let (Some(Component::Normal(name)), Some(Component::Normal(revision)), None) =
            (parts.next(), parts.next(), parts.next())
        else {
            return None;
        };
        let name = name.to_str()?;
        let revision = revision.to_str()?;
        Some(Path::new("/var/lib/snapd/snaps").join(format!("{name}_{revision}.snap")))
    }

    fn source_device(&self) -> Option<Device> {
        if !self.source.starts_with("/dev")
            || self
                .source
                .components()
                .any(|part| part == Component::ParentDir)
        {
            return None;
        }
        if let Ok(meta) = fs::metadata(&self.source) {
            let backing_device = device(meta.rdev());
            if meta.file_type().is_block_device() && (self.dev.0 == 0 || self.dev == backing_device)
            {
                return Some(backing_device);
            }
            return None;
        }
        // Some boot configurations put /dev/root in mountinfo without a
        // node of that name. Resolve that alias using the kernel's devtmpfs name.
        if self.source != Path::new("/dev/root") {
            return None;
        }
        let (major, minor) = self.dev;
        let uevent = fs::read_to_string(format!("/sys/dev/block/{major}:{minor}/uevent")).ok()?;
        let name = uevent
            .lines()
            .find_map(|line| line.strip_prefix("DEVNAME="))?;
        let path = Path::new(name);
        if path.is_absolute()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return None;
        }
        fs::metadata(Path::new("/dev").join(path))
            .is_ok_and(|meta| meta.file_type().is_block_device() && device(meta.rdev()) == self.dev)
            .then_some(self.dev)
    }
}

fn mount_path(raw: &[u8]) -> Option<PathBuf> {
    let mut path = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' {
            let value = match raw.get(i + 1..i + 4)? {
                b"040" => b' ',
                b"011" => b'\t',
                b"012" => b'\n',
                b"134" => b'\\',
                _ => return None,
            };
            path.push(value);
            i += 4;
        } else {
            path.push(raw[i]);
            i += 1;
        }
    }
    Some(OsString::from_vec(path).into())
}

struct Mounts {
    namespace: File,
    host: HashMap<u64, Mount>,
    private: HashMap<u64, Mount>,
}

impl Mounts {
    fn read(proc: &ProcessDirectory) -> Result<Self, Refusal> {
        let namespace = proc
            .open_entry(c"ns/mnt", libc::O_RDONLY)
            .map_err(|_| ExecutableMappingUnverifiable)?;
        let host = Mount::read(Path::new("/proc/self/mountinfo"))
            .map_err(|_| ExecutableMappingUnverifiable)?;
        let private = if owned_mount_namespace(&namespace).unwrap_or(false) {
            proc.read_entry(c"mountinfo")
                .and_then(|text| Mount::records(&text))
                .map_err(|_| ExecutableMappingUnverifiable)?
        } else {
            HashMap::new()
        };
        Ok(Self {
            namespace,
            host,
            private,
        })
    }

    fn trusted_mount(&self, file: &File) -> Result<&Mount, Refusal> {
        let id = mount_id(file).map_err(|_| ExecutableMappingUnverifiable)?;
        self.record(id)
            .filter(|mount| mount.trusted(&self.host))
            .ok_or(ExecutableMappingUnverifiable)
    }

    fn record(&self, id: u64) -> Option<&Mount> {
        self.host.get(&id).or_else(|| self.private.get(&id))
    }

    fn same_namespace(&self, proc: &ProcessDirectory) -> Result<bool, Refusal> {
        let ns = self.namespace.metadata().map_err(|_| StaleReference)?;
        let current = proc
            .open_entry(c"ns/mnt", libc::O_PATH)
            .and_then(|file| file.metadata())
            .map_err(|_| StaleReference)?;
        Ok(same_file(&ns, &current))
    }
}

fn owned_mount_namespace(namespace: &File) -> io::Result<bool> {
    const NS_GET_USERNS: libc::c_ulong = 0xb701;
    // SAFETY: This ioctl takes no pointer argument and returns a fresh namespace fd.
    let fd = unsafe { libc::ioctl(namespace.as_raw_fd(), NS_GET_USERNS as _) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: A successful NS_GET_USERNS transfers ownership of the returned fd.
    let owner = unsafe { File::from_raw_fd(fd) }.metadata()?;
    Ok(same_file(&owner, &fs::metadata("/proc/self/ns/user")?))
}

fn snap_subject(
    root: &File,
    path: &Path,
    mount: &Mount,
    host: &HashMap<u64, Mount>,
) -> Result<String, Refusal> {
    let mut parts = path
        .strip_prefix("/snap")
        .map_err(|_| AppIdentityUnproven)?
        .components();
    let (
        Some(Component::Normal(name)),
        Some(Component::Normal(revision)),
        Some(Component::Normal(_)),
    ) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(AppIdentityUnproven);
    };
    let name = name.to_str().ok_or(AppIdentityUnproven)?;
    let revision_path = Path::new("/snap").join(name).join(revision);
    snap_revision(root, &revision_path, mount, host)?;
    Ok(format!("snap:{name}"))
}

fn snap_revision(
    root: &File,
    revision_path: &Path,
    mount: &Mount,
    host: &HashMap<u64, Mount>,
) -> Result<(), Refusal> {
    if !mount.readonly || mount.fs_type != "squashfs" || mount.target != revision_path {
        return Err(AppIdentityUnproven);
    }
    snap_current(root, revision_path)?;
    if !host.values().any(|host| {
        host.target == revision_path
            && host.dev == mount.dev
            && host.root == mount.root
            && host.source == mount.source
            && host.readonly
            && !host.nosuid
            && host.fs_type == "squashfs"
    }) {
        return Err(ImageReplacedSinceLaunch);
    }
    Ok(())
}

fn snap_current(root: &File, revision_path: &Path) -> Result<(), Refusal> {
    let snap = revision_path.parent().ok_or(AppIdentityUnproven)?;
    let revision = revision_path.file_name().ok_or(AppIdentityUnproven)?;
    let directory = walk(root, snap, true).map_err(|_| AppIdentityUnproven)?;
    let current =
        open_component(&directory, OsStr::new("current")).map_err(|_| ImageReplacedSinceLaunch)?;
    let meta = current.metadata().map_err(|_| AppIdentityUnproven)?;
    if !meta.file_type().is_symlink() || meta.uid() != 0 {
        return Err(AppIdentityUnproven);
    }
    if link_contents(&current).map_err(|_| AppIdentityUnproven)? != Path::new(revision) {
        return Err(ImageReplacedSinceLaunch);
    }
    Ok(())
}
