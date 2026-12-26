use super::{shell_image, version::read_image_version, Principal};
use crate::platform::windows::app_state::windows::{eligible_state, is_default_desktop};
use crate::platform::{ProcessGrant, TargetCandidate, TargetResolution, UnreadableReason};
use cerebellum_windows::{
    desk_note, desk_step, desktop_window_numbers, direct_child_window_owners, file_change_time,
    file_identity, file_link_count, lock_image_file, retain_image_process,
    retain_process_handle_for_image, window_identity_facts, window_owner, window_routing_facts,
    AuthenticodeFacts, ChildWindowOwner, FileIdentity, ImageMappingReading, ImageNamespace,
    LockedImageFile, ProcessStartTime, RetainedProcessHandle, SignerFields, WindowIdentityFacts,
    WindowRoutingFacts,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_IMAGE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
pub const IDENTITY_BOUND: Duration = Duration::from_secs(2);

mod console_logon;
mod image;
mod package;
use super::bounded::{Worker, WorkerError};
use super::held_logon::{HeldLogon, Recheck};
use super::packaged::{self, PackageRefusal};
use console_logon::ConsoleLogon;
pub(in crate::platform::windows) use package::reprove as reprove_package;

/// Read a process's identity: a packaged process through the package check
/// only, any other process through the classic executable checks. A package
/// that fails its check is refused, never read as a classic program.
fn owner_identity(
    limited: &RetainedProcessHandle,
    deadline: Instant,
    logon: &mut HeldLogon<ConsoleLogon>,
    classic: impl FnOnce(&mut HeldLogon<ConsoleLogon>) -> Result<LiveIdentity, IdentityError>,
) -> Result<LiveIdentity, IdentityError> {
    match package::read(limited, deadline, logon)? {
        Some(identity) => Ok(identity),
        None => classic(logon),
    }
}

/// [`owner_identity`] for a caller that reads this one process only.
fn single_owner_identity(
    limited: &RetainedProcessHandle,
    deadline: Instant,
    classic: impl FnOnce(&mut HeldLogon<ConsoleLogon>) -> Result<LiveIdentity, IdentityError>,
) -> Result<LiveIdentity, IdentityError> {
    owner_identity(
        limited,
        deadline,
        &mut HeldLogon::new(Recheck::EachProgram),
        classic,
    )
}

// Verify the signature on the held catalog bytes and require the held image's
// member hash in that catalog. WinTrust's primary-signer leaf certificate bytes
// (DER) must exactly match those of the held catalog's signer.
const HELD_CATALOG_PROVEN: bool = true;

#[derive(Debug)]
pub enum IdentityError {
    Deadline,
    ImageHashDeadline,
    ReadingUnavailable,
    SessionWritable,
    ProcessChanged,
    ImageMappingStatus(i32),
    AuthenticodeStatus(i32),
    Shell,
    /// A packaged process that failed the package check, with the package
    /// principal its handle claimed, if it could be read. The claim only
    /// names the refused app; it never resolves to a target.
    Package {
        refusal: PackageRefusal,
        claimed: Option<Principal>,
    },
}

/// Who signed a verified package, as its registration records it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackagePublisher {
    /// The signer's subject, part of what an approval binds to.
    pub publisher: String,
    /// The raw `PackageSignatureKind`: 3 Store or 4 system.
    pub signature_kind: i32,
}

#[derive(Clone, Debug)]
pub struct LiveIdentity {
    pub principal: Principal,
    pub image_path: PathBuf,
    pub image_name: String,
    pub original_filename: Option<String>,
    pub display_name: String,
    pub generation: u64,
    /// The console logon can modify the executable or its containing namespace.
    pub session_writable: bool,
    /// Set only for a package that passed the package check.
    pub package: Option<PackagePublisher>,
}

impl LiveIdentity {
    pub fn grant(&self, pid: u32) -> ProcessGrant {
        ProcessGrant {
            pid,
            bundle_identity: self.principal.to_string(),
            process_generation_evidence: self.generation.to_string(),
        }
    }

    pub fn matches_grant(&self, grant: &ProcessGrant) -> bool {
        grant.bundle_identity == self.principal.to_string()
            && grant.process_generation_evidence == self.generation.to_string()
    }
}

fn remaining(deadline: Instant) -> Result<Duration, IdentityError> {
    desk_step!(
        "identity.deadline_check",
        deadline
            .checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero())
            .ok_or(IdentityError::Deadline)
    )
}

/// Reads whole identities. Signature checks, the package service and filesystem
/// opens can hang, so these reads never run on their caller's thread. Several
/// parts of one call read identities at the same moment, so a caller waits its
/// turn.
static IDENTITY_WORKER: Worker = Worker::new();

fn within_deadline<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> Result<T, IdentityError> + Send + 'static,
) -> Result<T, IdentityError> {
    within_deadline_tracking(deadline, work, drop)
}

fn within_deadline_tracking<T: Send + 'static>(
    deadline: Instant,
    work: impl FnOnce() -> Result<T, IdentityError> + Send + 'static,
    track_worker: impl FnOnce(std::thread::JoinHandle<()>),
) -> Result<T, IdentityError> {
    desk_step!(
        "identity.worker.run",
        IDENTITY_WORKER.run(deadline, work, track_worker,)
    )
    .map_err(|error| match error {
        WorkerError::Deadline => IdentityError::Deadline,
        WorkerError::Occupied | WorkerError::Failed => IdentityError::ReadingUnavailable,
    })?
}

pub(in crate::platform::windows) fn retained_identity(
    process: RetainedProcessHandle,
    deadline: Instant,
) -> Result<(RetainedProcessHandle, LiveIdentity), IdentityError> {
    within_deadline(deadline, move || {
        let limited = retain_limited(process.pid())?;
        check_process_object(&limited, &process)?;
        let identity = single_owner_identity(&limited, deadline, |logon| {
            read_identity(&process, deadline, logon)
        })?;
        Ok((process, identity))
    })
}

/// A newly launched classic app already has a retained process reference with
/// query and mapping rights. Use it for both reads without reopening the PID.
pub(in crate::platform::windows) fn retained_launch_identity(
    process: std::sync::Arc<RetainedProcessHandle>,
    deadline: Instant,
) -> Result<LiveIdentity, IdentityError> {
    within_deadline(deadline, move || {
        single_owner_identity(&process, deadline, |logon| {
            read_identity(&process, deadline, logon)
        })
    })
}

pub fn live_identity(pid: u32, deadline: Instant) -> Result<LiveIdentity, IdentityError> {
    within_deadline(deadline, move || read_live_identity(pid, deadline))
}

/// Return the exact worker handle so the desk probe can check that a timed-out
/// attempt has exited before retrying. This does not start any additional work.
#[cfg(feature = "desk-probe")]
pub fn live_identity_for_desk_probe(
    pid: u32,
    deadline: Instant,
) -> (
    Result<LiveIdentity, IdentityError>,
    Option<std::thread::JoinHandle<()>>,
) {
    let mut worker = None;
    let result = within_deadline_tracking(
        deadline,
        move || read_live_identity(pid, deadline),
        |handle| worker = Some(handle),
    );
    (result, worker)
}

fn read_live_identity(pid: u32, deadline: Instant) -> Result<LiveIdentity, IdentityError> {
    let limited = retain_limited(pid)?;
    single_owner_identity(&limited, deadline, |logon| {
        read_classic_identity(&limited, pid, deadline, logon)
    })
}

fn retain_limited(pid: u32) -> Result<RetainedProcessHandle, IdentityError> {
    desk_step!(
        "identity.OpenProcess(limited)",
        retain_process_handle_for_image(pid)
    )
    .map_err(|_| IdentityError::ReadingUnavailable)
}

fn check_process_object(
    limited: &RetainedProcessHandle,
    mapping: &RetainedProcessHandle,
) -> Result<(), IdentityError> {
    if !limited.same_process_object(mapping) {
        return Err(IdentityError::ProcessChanged);
    }
    Ok(())
}

fn read_classic_identity(
    limited: &RetainedProcessHandle,
    pid: u32,
    deadline: Instant,
    logon: &mut HeldLogon<ConsoleLogon>,
) -> Result<LiveIdentity, IdentityError> {
    remaining(deadline)?;
    let process = desk_step!("identity.OpenProcess(mapping)", retain_image_process(pid))
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    check_process_object(limited, &process)?;
    read_identity(&process, deadline, logon)
}

fn current_generation(process: &RetainedProcessHandle) -> Result<u64, IdentityError> {
    let exit = desk_step!(
        "identity.WaitForSingleObject",
        process.wait_for_exit_signal(0)
    );
    generation_from_observations(exit, || process.creation_time())
}

fn generation_from_observations(
    exit: std::io::Result<bool>,
    creation_time: impl FnOnce() -> ProcessStartTime,
) -> Result<u64, IdentityError> {
    if exit.map_err(|_| IdentityError::ReadingUnavailable)? {
        desk_note!("identity.generation", "process handle signalled exit");
        return Err(IdentityError::ProcessChanged);
    }
    match creation_time() {
        ProcessStartTime::Started(generation) => Ok(generation),
        _error => {
            desk_note!("identity.generation", "creation time not read: {_error:?}");
            Err(IdentityError::ReadingUnavailable)
        }
    }
}

fn mapped_id(
    process: &RetainedProcessHandle,
    file: &LockedImageFile,
) -> Result<FileIdentity, IdentityError> {
    match desk_step!("identity.image_mapping", process.image_mapping(file))
        .map_err(|_| IdentityError::ReadingUnavailable)?
    {
        ImageMappingReading::SameFile(id) => Ok(id),
        ImageMappingReading::NtStatus(status) => Err(IdentityError::ImageMappingStatus(status)),
    }
}

fn read_identity(
    process: &RetainedProcessHandle,
    deadline: Instant,
    logon: &mut HeldLogon<ConsoleLogon>,
) -> Result<LiveIdentity, IdentityError> {
    remaining(deadline)?;
    let generation = desk_step!("identity.initial_generation", current_generation(process))?;
    let path = desk_step!("identity.QueryFullProcessImageNameW", process.image_path())
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    let image_name = desk_step!("identity.image_name", image_name(&path))?;
    if shell_image(&image_name) {
        return Err(IdentityError::Shell);
    }
    let file = desk_step!("identity.lock_image_file", lock_image_file(&path))
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    let file_id = desk_step!("identity.initial_mapped_file", mapped_id(process, &file))?;
    let image_path = desk_step!("identity.GetFinalPathNameByHandleW", file.final_path())
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    if shell_image(&desk_step!(
        "identity.final_image_name",
        self::image_name(&image_path)
    )?) {
        return Err(IdentityError::Shell);
    }

    // Package metadata alone does not bind the AUMID to a sealed executable.
    let image::RunningProgram {
        principal,
        version,
        session_writable,
    } = image::read_running(
        process.pid(),
        generation,
        file_id,
        &file,
        &image_name,
        deadline,
        logon,
    )?;
    remaining(deadline)?;
    if desk_step!("identity.recheck_mapped_file", mapped_id(process, &file))? != file_id {
        desk_note!("identity.recheck_mapped_file", "mapped file changed");
        return Err(IdentityError::ProcessChanged);
    }
    if desk_step!("identity.recheck_generation", current_generation(process))? != generation {
        desk_note!("identity.recheck_generation", "creation time changed");
        return Err(IdentityError::ProcessChanged);
    }
    let display_name = version.description.unwrap_or_else(|| image_name.clone());
    Ok(LiveIdentity {
        principal,
        image_path,
        image_name,
        original_filename: version.original_filename,
        display_name,
        generation,
        session_writable,
        package: None,
    })
}

#[derive(Clone)]
struct ReadImage {
    sha256: [u8; 32],
    version: super::version::VersionFacts,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(in crate::platform::windows) struct ImageStamp {
    pub id: FileIdentity,
    len: u64,
    last_write_time: u64,
    change_time: i64,
    names: u32,
}

impl super::listed_file::Stamp for ImageStamp {
    fn differs_only_in_change_time(&self, listed: &Self) -> bool {
        Self {
            change_time: listed.change_time,
            ..*self
        } == *listed
    }
}

impl ImageStamp {
    pub(in crate::platform::windows) fn read(file: &File) -> std::io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            id: file_identity(file)?,
            len: metadata.len(),
            last_write_time: metadata.last_write_time(),
            change_time: file_change_time(file)?,
            names: file_link_count(file)?,
        })
    }
}

/// Note a program file's stamp and extended attributes in the desk check's
/// trace. Windows can change both while nobody writes to the file, for example
/// when it caches a signature check, and two notes show what moved. An
/// attribute's value is noted as the start of its SHA-256.
#[cfg(all(feature = "desk-probe", debug_assertions))]
pub(in crate::platform::windows) fn trace_image_stamp(step: &'static str, file: &LockedImageFile) {
    if cerebellum_windows::desk_trace::Context::capture().is_none() {
        return;
    }
    desk_note!(step, "{}", image_stamp_text(file.read_only_handle()));
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
fn image_stamp_text(file: &File) -> String {
    let attributes = cerebellum_windows::extended_attributes(file).map(|attributes| {
        attributes
            .into_iter()
            .map(|(name, value)| {
                let digest = format!("{:x}", Sha256::digest(&value));
                format!("{name} length={} sha256={digest:.12}", value.len())
            })
            .collect::<Vec<_>>()
    });
    format!(
        "{:?} extended_attributes={attributes:?}",
        ImageStamp::read(file)
    )
}

fn read_image_with(
    file: &LockedImageFile,
    hash: &mut ImageHash,
    mut has_time: impl FnMut() -> bool,
    mut stamp: impl FnMut(&File) -> std::io::Result<ImageStamp>,
) -> Result<ReadImage, IdentityError> {
    let mut reader = file.read_only_handle();
    let metadata = read_fact(desk_step!("image.metadata", stamp(reader)))?;
    hash.retain_stamp(metadata);
    if metadata.len > MAX_IMAGE_BYTES {
        desk_note!("image.metadata", "image exceeds byte bound");
        return Err(IdentityError::ReadingUnavailable);
    }
    check_hash_deadline(&mut has_time)?;
    let version = desk_step!(
        "image.parse_version",
        read_image_version(&mut reader, metadata.len as usize)
            .map_err(|()| IdentityError::ReadingUnavailable)
    )?;
    refuse_shell_program(&version)?;
    let sha256 = desk_step!(
        "image.hash",
        hash.advance(reader, metadata.len, &mut has_time)
    )?;
    if read_fact(desk_step!("image.recheck_metadata", stamp(reader)))? != metadata {
        *hash = ImageHash::default();
        desk_note!(
            "image.recheck_metadata",
            "held image id, size, write time or change time changed"
        );
        return Err(IdentityError::ProcessChanged);
    }
    check_hash_deadline(&mut has_time)?;
    Ok(ReadImage { sha256, version })
}

/// A shell program stays blocked under another file name.
fn refuse_shell_program(version: &super::version::VersionFacts) -> Result<(), IdentityError> {
    if version
        .original_filename
        .as_deref()
        .is_some_and(shell_image)
    {
        return Err(IdentityError::Shell);
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::platform::windows) fn read_image_hash_for_test(
    file: &LockedImageFile,
    hash: &mut ImageHash,
    has_time: impl FnMut() -> bool,
) -> Result<[u8; 32], IdentityError> {
    read_image_with(file, hash, has_time, ImageStamp::read).map(|image| image.sha256)
}

#[derive(Default)]
pub(in crate::platform::windows) struct ImageHash {
    stamp: Option<ImageStamp>,
    digest: Sha256,
    offset: u64,
}

impl ImageHash {
    fn retain_stamp(&mut self, stamp: ImageStamp) {
        if self.stamp != Some(stamp) {
            *self = Self {
                stamp: Some(stamp),
                ..Self::default()
            };
        }
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }

    fn advance(
        &mut self,
        mut reader: impl Read + Seek,
        len: u64,
        mut has_time: impl FnMut() -> bool,
    ) -> Result<[u8; 32], IdentityError> {
        check_hash_deadline(&mut has_time)?;
        read_fact(reader.seek(SeekFrom::Start(self.offset)))?;
        let mut buf = [0; 64 * 1024];
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        let mut pace = HashPace::from(self.offset);
        while self.offset < len {
            check_hash_deadline(&mut has_time)?;
            let count = (len - self.offset).min(buf.len() as u64) as usize;
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            let began = Instant::now();
            read_fact(reader.read_exact(&mut buf[..count]))?;
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            let read = began.elapsed();
            self.digest.update(&buf[..count]);
            self.offset += count as u64;
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            pace.note(self.offset, read, began.elapsed() - read);
        }
        check_hash_deadline(&mut has_time)?;
        Ok(self.digest.clone().finalize().into())
    }
}

/// Where the time of hashing a program file goes: into reading it from the
/// disk, or into the hash itself. Noted however the reading ends.
#[cfg(all(feature = "desk-probe", debug_assertions))]
struct HashPace {
    from: u64,
    to: u64,
    reads: std::time::Duration,
    slowest_read: std::time::Duration,
    hashing: std::time::Duration,
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
impl HashPace {
    fn from(offset: u64) -> Self {
        Self {
            from: offset,
            to: offset,
            reads: Default::default(),
            slowest_read: Default::default(),
            hashing: Default::default(),
        }
    }

    fn note(&mut self, to: u64, read: std::time::Duration, hashing: std::time::Duration) {
        self.to = to;
        self.reads += read;
        self.slowest_read = self.slowest_read.max(read);
        self.hashing += hashing;
    }
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
impl Drop for HashPace {
    fn drop(&mut self) {
        desk_note!(
            "image.hash.pace",
            "bytes={}..{} reads={:?} slowest_read={:?} hashing={:?}",
            self.from,
            self.to,
            self.reads,
            self.slowest_read,
            self.hashing
        );
    }
}

fn check_hash_deadline(has_time: &mut impl FnMut() -> bool) -> Result<(), IdentityError> {
    if !has_time() {
        return Err(IdentityError::ImageHashDeadline);
    }
    Ok(())
}

fn file_principal(
    file: &LockedImageFile,
    image_name: &str,
    image: &ReadImage,
    deadline: Instant,
    allow_writable: bool,
) -> Result<(Principal, bool), IdentityError> {
    remaining(deadline)?;
    let (reading, session_writable) = signer_facts(file, deadline, allow_writable)?;
    let principal = desk_step!(
        "image.classic_principal",
        classic_principal(reading, image_name, image)
    )?;
    remaining(deadline)?;
    Ok((principal, session_writable))
}

fn classic_principal(
    reading: Option<AuthenticodeFacts>,
    image_name: &str,
    image: &ReadImage,
) -> Result<Principal, IdentityError> {
    let unsigned = || Principal::Unsigned {
        sha256: image.sha256,
        image_name: image_name.to_owned(),
    };
    let principal = match reading {
        Some(AuthenticodeFacts::Signer(signer)) => {
            if signer.common_name.is_empty() && signer.organization.is_empty() {
                desk_note!(
                    "image.classic_principal",
                    "signer common name and organization both absent"
                );
                return Err(IdentityError::ReadingUnavailable);
            }
            match &image.version.original_filename {
                Some(program) => Principal::Signed {
                    root: Sha256::digest(&signer.root_der).into(),
                    cn: signer.common_name,
                    organization: signer.organization,
                    program: program.clone(),
                },
                None => unsigned(),
            }
        }
        None if !image.version.has_certificate_table => unsigned(),
        Some(AuthenticodeFacts::Status(status)) => {
            return Err(IdentityError::AuthenticodeStatus(status))
        }
        _ => {
            desk_note!(
                "image.classic_principal",
                "no bound signer for the held image"
            );
            return Err(IdentityError::ReadingUnavailable);
        }
    };
    Ok(principal)
}

fn read_fact<T>(value: std::io::Result<T>) -> Result<T, IdentityError> {
    value.map_err(|_| IdentityError::ReadingUnavailable)
}

fn catalog_signer(
    readings: impl IntoIterator<Item = Result<AuthenticodeFacts, IdentityError>>,
) -> Result<Option<SignerFields>, IdentityError> {
    let mut agreed = None;
    for reading in readings {
        let signer = match reading? {
            AuthenticodeFacts::Signer(signer) => signer,
            AuthenticodeFacts::Status(status) => {
                return Err(IdentityError::AuthenticodeStatus(status))
            }
            _ => return Err(IdentityError::ReadingUnavailable),
        };
        if agreed.as_ref().is_some_and(|previous| previous != &signer) {
            return Err(IdentityError::ReadingUnavailable);
        }
        agreed = Some(signer);
    }
    Ok(agreed)
}

fn signer_facts(
    file: &LockedImageFile,
    deadline: Instant,
    allow_writable: bool,
) -> Result<(Option<AuthenticodeFacts>, bool), IdentityError> {
    let logon = desk_step!(
        "signer.ConsoleLogon::read",
        ConsoleLogon::read(deadline, HELD_CATALOG_PROVEN)
    )?;
    let facts = desk_step!(
        "signer.read_target",
        signer_facts_with_logon(file, deadline, &logon, allow_writable)
    )?;
    facts_after_console_recheck(facts, || {
        desk_step!("signer.ConsoleLogon::recheck", logon.recheck())
    })
}

fn facts_after_console_recheck<T>(
    facts: T,
    reread: impl FnOnce() -> Result<(), IdentityError>,
) -> Result<T, IdentityError> {
    reread()?;
    Ok(facts)
}

fn require_catalog_context(has_matches: bool, proven: bool) -> Result<(), IdentityError> {
    if has_matches && !proven {
        desk_note!(
            "signer.require_catalog_context",
            "catalog membership found; held-catalog proof is not enabled"
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    Ok(())
}

fn read_catalog_signer<T>(
    matches: &[T],
    read: impl FnMut(&T) -> Result<AuthenticodeFacts, IdentityError>,
) -> Result<Option<SignerFields>, IdentityError> {
    require_catalog_context(!matches.is_empty(), HELD_CATALOG_PROVEN)?;
    desk_step!(
        "signer.image.catalog_consensus",
        catalog_signer(matches.iter().map(read))
    )
}

fn signer_facts_with_logon(
    file: &LockedImageFile,
    deadline: Instant,
    logon: &ConsoleLogon,
    allow_writable: bool,
) -> Result<(Option<AuthenticodeFacts>, bool), IdentityError> {
    let namespace = read_fact(desk_step!(
        "signer.image.device_namespace",
        file.device_namespace()
    ))?;
    let session_writable = desk_step!(
        "signer.executable_namespace_writable",
        logon.executable_namespace_writable(&namespace, allow_writable)
    )?;
    let facts = read_signature(
        &namespace,
        |catalog| logon.require_catalog_namespace(catalog),
        || remaining(deadline).map(drop),
    )?;
    Ok((facts, session_writable))
}

/// The signature of a program, from the file itself or from the system's
/// catalogs. `None` when neither holds one. A catalog counts only where
/// `require_protected` accepts its folder. `has_time` is asked before each
/// reading of the file.
fn read_signature(
    namespace: &ImageNamespace<'_>,
    require_protected: impl Fn(&ImageNamespace<'_>) -> Result<(), IdentityError>,
    has_time: impl Fn() -> Result<(), IdentityError>,
) -> Result<Option<AuthenticodeFacts>, IdentityError> {
    has_time()?;
    let embedded = read_fact(desk_step!(
        "signer.image.embedded_facts",
        namespace.embedded_facts()
    ))?;
    if !matches!(embedded, AuthenticodeFacts::EmbeddedAbsent) {
        return Ok(Some(embedded));
    }
    has_time()?;
    let matches = read_fact(desk_step!(
        "signer.image.catalog_matches",
        namespace.catalog_matches()
    ))?;
    let signer = read_catalog_signer(&matches, |member| {
        has_time()?;
        let catalog = read_fact(desk_step!(
            "signer.catalog_namespace",
            member.catalog_namespace()
        ))?;
        desk_step!(
            "signer.require_catalog_namespace",
            require_protected(&catalog)
        )?;
        has_time()?;
        read_fact(desk_step!(
            "signer.image.catalog_facts",
            namespace.catalog_facts(member, &catalog)
        ))
    })?;
    Ok(signer.map(AuthenticodeFacts::Signer))
}

/// What one reading of an installed program's held file found.
#[derive(Clone)]
pub(in crate::platform::windows) struct InstalledFile {
    pub principal: Principal,
    pub original: Option<String>,
    pub session_writable: bool,
    pub sha256: [u8; 32],
}

pub(in crate::platform::windows) fn installed_file_principal(
    file: &LockedImageFile,
    final_path: &Path,
    deadline: Instant,
    hash: &mut ImageHash,
    allow_writable: bool,
) -> Result<InstalledFile, IdentityError> {
    remaining(deadline)?;
    let name = desk_step!("installed.image_name", image_name(final_path))?;
    if shell_image(&name) {
        return Err(IdentityError::Shell);
    }
    let image = read_image_with(file, hash, || Instant::now() < deadline, ImageStamp::read)?;
    let (principal, session_writable) =
        file_principal(file, &name, &image, deadline, allow_writable)?;
    Ok(InstalledFile {
        principal,
        original: image.version.original_filename,
        session_writable,
        sha256: image.sha256,
    })
}

fn image_name(path: &Path) -> Result<String, IdentityError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .ok_or(IdentityError::ReadingUnavailable)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FrameProof {
    /// The content window: the root itself, or a frame's hosted `CoreWindow`.
    root: WindowKey,
    /// The `ApplicationFrameHost` frame around the content, when there is one.
    frame: Option<WindowKey>,
    process_generation: u64,
}

impl FrameProof {
    #[cfg(test)]
    pub(crate) fn for_test(hwnd: u32, pid: u32, generation: u64) -> Self {
        Self {
            root: (hwnd, pid, 1),
            frame: None,
            process_generation: generation,
        }
    }

    pub(crate) fn content_window_and_thread(&self) -> (u32, u32) {
        let (window, _, thread) = self.root;
        (window, thread)
    }
}

/// The content window a top-level window shows: the window itself, or for an
/// `ApplicationFrameWindow` that Windows' own frame host owns, its single
/// hosted `CoreWindow` child.
fn frame_content_window(
    root: WindowKey,
    class: &str,
    children: impl FnOnce() -> std::io::Result<Vec<ChildWindowOwner>>,
    system_frame_host: impl FnOnce(u32) -> bool,
) -> Result<WindowKey, IdentityError> {
    if class != packaged::FRAME_CLASS {
        return Ok(root);
    }
    // Any program can register the frame's class name; only a frame drawn
    // by Windows' frame host stands for the app it shows.
    let (_, host, _) = root;
    if !system_frame_host(host) {
        return Err(IdentityError::ReadingUnavailable);
    }
    // The frame belongs to the host; only the hosted child's owner can be
    // the app, and only when there is exactly one such child.
    let children: Vec<_> = read_fact(children())?
        .into_iter()
        .map(|child| packaged::ChildWindow {
            number: child.number,
            pid: child.pid,
            tid: child.tid,
            class: child.class,
        })
        .collect();
    packaged::frame_content(host, &children)
        .map(|child| (child.number, child.pid, child.tid))
        .ok_or(IdentityError::ReadingUnavailable)
}

/// Whether `pid` runs Windows' own frame host, as `runs` reads its process.
fn system_frame_host(pid: u32, runs: impl FnOnce(&RetainedProcessHandle) -> bool) -> bool {
    retain_limited(pid).is_ok_and(|process| process.pid() == pid && runs(&process))
}

/// [`system_frame_host`] for an action, which gives up at `deadline`.
fn system_frame_host_until(deadline: Instant) -> impl FnOnce(u32) -> bool {
    move |pid| {
        system_frame_host(pid, |process| {
            package::runs_system_frame_host(process, deadline)
        })
    }
}

/// The process that owns what a top-level window shows. A frame is
/// attributed to its hosted content window's owner, re-read on every call. A
/// frame whose host can't be proven by `deadline` is attributed to nobody.
pub(crate) fn frame_target_pid(
    root: &WindowIdentityFacts,
    deadline: Instant,
) -> Result<u32, IdentityError> {
    frame_content_window(
        window_key(root),
        &root.class,
        || direct_child_window_owners(root.number),
        system_frame_host_until(deadline),
    )
    .map(|(_, pid, _)| pid)
}

/// The same attribution as [`frame_target_pid`] for a list of the running
/// apps. The list already runs on the identity worker, whose caller stops
/// waiting at its own deadline, and leaves the action worker free.
fn listed_frame_target_pid(root: &WindowIdentityFacts) -> Result<u32, IdentityError> {
    frame_content_window(
        window_key(root),
        &root.class,
        || direct_child_window_owners(root.number),
        |pid| system_frame_host(pid, package::runs_system_frame_host_on_this_thread),
    )
    .map(|(_, pid, _)| pid)
}

/// The same attribution as [`frame_target_pid`], for a caller that never reads
/// the window's caption.
pub(in crate::platform::windows) fn frame_target_pid_for_route(
    root: &WindowRoutingFacts,
    deadline: Instant,
) -> Result<u32, IdentityError> {
    frame_content_window(
        route_key(root),
        &root.class,
        || direct_child_window_owners(root.number),
        system_frame_host_until(deadline),
    )
    .map(|(_, pid, _)| pid)
}

/// A window's number, owning process and owning thread.
type WindowKey = (u32, u32, u32);

fn window_key(window: &WindowIdentityFacts) -> WindowKey {
    (window.number, window.pid, window.tid)
}

fn route_key(window: &WindowRoutingFacts) -> WindowKey {
    (window.number, window.pid, window.tid)
}

/// Bind an HWND to the caller's retained, still-live process. Re-read and
/// compare the complete proof immediately before using the window again. A
/// frame whose host can't be proven by `deadline` is refused.
pub fn frame_proof(
    process: &RetainedProcessHandle,
    pid: u32,
    number: u32,
    deadline: Instant,
) -> Result<Option<FrameProof>, IdentityError> {
    if process.pid() != pid || pid == 0 {
        return Err(IdentityError::ProcessChanged);
    }
    let process_generation = current_generation(process)?;
    let route = window_routing_facts(number).map_err(|_| IdentityError::ReadingUnavailable)?;
    let root = route_key(&route);
    let content = frame_content_window(
        root,
        &route.class,
        || direct_child_window_owners(number),
        system_frame_host_until(deadline),
    )?;
    if content.1 != pid {
        return Ok(None);
    }
    let frame = (content != root).then_some(root);
    // Only a packaged process can be attributed a hosted frame; its identity
    // and grant come from the package check alone.
    if frame.is_some() && read_fact(process.package_full_name())?.is_none() {
        return Ok(None);
    }
    if current_generation(process)? != process_generation {
        return Err(IdentityError::ProcessChanged);
    }
    Ok(Some(FrameProof {
        root: content,
        frame,
        process_generation,
    }))
}

#[derive(Debug)]
pub struct RunningIdentity {
    pub pid: u32,
    pub identity: LiveIdentity,
    pub window_count: usize,
}

/// A running packaged app whose package check refused it. Its windows stay
/// out of every resolution; the entry only lets a target that names it get
/// the refusal instead of a silent miss.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RefusedPackage {
    pub pid: u32,
    /// Window titles and the image name, as for unreadable owners.
    pub names: Vec<String>,
    /// The package principal the process claimed, which identifies nothing.
    pub claimed: Option<Principal>,
    pub refusal: PackageRefusal,
}

#[derive(Debug, Default)]
pub struct IdentityInventory {
    pub apps: Vec<RunningIdentity>,
    pub unreadable: Vec<String>,
    pub blocked: Vec<String>,
    pub refused: Vec<RefusedPackage>,
    pub unattributed_windows: usize,
}

impl IdentityInventory {
    pub fn require_complete(&self) -> Result<(), UnreadableReason> {
        if self.unattributed_windows > 0 {
            return Err(UnreadableReason::PartialWindowList {
                unreadable_owners: self.unattributed_windows,
            });
        }
        Ok(())
    }
}

pub fn identity_inventory(deadline: Instant) -> Result<IdentityInventory, IdentityError> {
    within_deadline(deadline, move || read_inventory(deadline, None, None))
}

type ListedIdentity = (u32, LiveIdentity, bool);

/// Listing may omit unreadable identities. The second value tells whether the
/// list has every app: see [`lists_every_app`].
pub(crate) fn running_list(
    deadline: Instant,
) -> Result<(Vec<ListedIdentity>, bool), IdentityError> {
    let progress = Arc::new(Mutex::new(None));
    let worker = Arc::clone(&progress);
    let result = desk_step!(
        "running.identity_inventory",
        within_deadline(deadline, move || read_inventory(
            deadline,
            Some(&worker),
            None
        ))
    );
    if !matches!(result, Ok(_) | Err(IdentityError::Deadline)) || !is_default_desktop() {
        return Err(IdentityError::ReadingUnavailable);
    }
    let mut progress = progress
        .lock()
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    let apps = desk_step!(
        "running.identity_progress",
        progress.take().ok_or(IdentityError::ReadingUnavailable)
    )?;
    Ok((apps, lists_every_app(&result)))
}

/// Whether a list from this reading has every running app. It lacks some when
/// time ran out, when a window's owner couldn't be read, and when a packaged
/// app failed its check. Shell surfaces are left out on purpose and don't count.
fn lists_every_app(reading: &Result<IdentityInventory, IdentityError>) -> bool {
    reading
        .as_ref()
        .is_ok_and(|inventory| inventory.require_complete().is_ok() && inventory.refused.is_empty())
}

fn read_inventory(
    deadline: Instant,
    listing: Option<&Mutex<Option<Vec<ListedIdentity>>>>,
    exact_pid: Option<u32>,
) -> Result<IdentityInventory, IdentityError> {
    if !is_default_desktop() {
        desk_note!(
            "running.input_desktop",
            "not the Default desktop or desktop read failed"
        );
        return Err(IdentityError::ReadingUnavailable);
    }
    let mut inventory = IdentityInventory::default();
    let mut logon = HeldLogon::new(if listing.is_some() {
        // A list that runs out of time keeps the apps it has read by then.
        Recheck::EachProgram
    } else {
        Recheck::AtEnd
    });
    let list = || {
        read_fact(desk_step!(
            "running.EnumDesktopWindows",
            desktop_window_numbers()
        ))
    };
    // The trace checks every owner's package, which takes much longer than
    // reading the windows. It gets a list of its own, because windows close
    // while it runs.
    #[cfg(all(feature = "desk-probe", debug_assertions))]
    if exact_pid.is_none() {
        package::trace_window_owners(&list()?, deadline);
    }
    let windows;
    (windows, inventory.unattributed_windows) =
        attributed_windows(deadline, list, |number| attribute_window(number, exact_pid))?;
    let foreground = if let Some(list) = listing {
        *list.lock().map_err(|_| IdentityError::ReadingUnavailable)? = Some(Vec::new());
        cerebellum_windows::foreground_window_number()
    } else {
        None
    };
    for (pid, mut roots) in windows {
        remaining(deadline)?;
        let mut names: Vec<_> = roots
            .iter()
            .map(|root| root.title.clone())
            .filter(|title| !title.is_empty())
            .collect();
        let process = match retain_limited(pid) {
            Ok(process) => process,
            Err(_error) => {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                trace_unreadable_owner(pid, None, _error);
                inventory.unreadable.extend(names);
                inventory.unattributed_windows += 1;
                continue;
            }
        };
        names.extend(
            process
                .image_path()
                .ok()
                .and_then(|path| image_name(&path).ok()),
        );
        let identity = match desk_step!(
            "running.read_identity",
            owner_identity(&process, deadline, &mut logon, |logon| {
                read_classic_identity(&process, pid, deadline, logon)
            })
        ) {
            Ok(identity) => identity,
            Err(IdentityError::Package { refusal, claimed }) => {
                // Exclude only the windows still bound to the refused process.
                // A stale owner observation cannot make an inventory complete.
                let unchanged = roots.iter().all(|root| still_bound(root, pid));
                if !unchanged || current_generation(&process).is_err() {
                    inventory.unattributed_windows += 1;
                }
                inventory.refused.push(RefusedPackage {
                    pid,
                    names,
                    claimed,
                    refusal,
                });
                continue;
            }
            Err(IdentityError::Shell) => {
                inventory.blocked.extend(names);
                continue;
            }
            Err(IdentityError::Deadline) => return Err(IdentityError::Deadline),
            Err(_) if names.iter().any(|name| closes_itself(name)) => {
                inventory.blocked.extend(names);
                continue;
            }
            Err(_error) => {
                #[cfg(all(feature = "desk-probe", debug_assertions))]
                trace_unreadable_owner(pid, Some(&process), _error);
                inventory.unreadable.extend(names);
                inventory.unattributed_windows += 1;
                continue;
            }
        };
        // A hosted frame counts only for a verified packaged process.
        if identity.package.is_none() {
            let before = roots.len();
            roots.retain(|root| root.class != packaged::FRAME_CLASS);
            inventory.unattributed_windows += before - roots.len();
        }
        let mut frontmost = false;
        let window_count = roots
            .iter()
            .filter(|root| {
                let bound = still_bound(root, pid)
                    && window_identity_facts(root.number)
                        .is_ok_and(|now| eligible_state(&now).is_ok_and(|s| s.is_some()));
                frontmost |= bound && foreground == Some(root.number);
                bound
            })
            .count();
        if window_count != roots.len() {
            inventory.unattributed_windows += roots.len() - window_count;
            #[cfg(all(feature = "desk-probe", debug_assertions))]
            trace_unreadable_owner(
                pid,
                Some(&process),
                "window ownership changed or unreadable",
            );
        }
        if window_count > 0 {
            remaining(deadline)?;
            if let Some(list) = listing {
                if let Some(apps) = list
                    .lock()
                    .map_err(|_| IdentityError::ReadingUnavailable)?
                    .as_mut()
                {
                    apps.push((pid, identity, frontmost));
                }
            } else {
                inventory.apps.push(RunningIdentity {
                    pid,
                    identity,
                    window_count,
                });
            }
        }
    }
    desk_step!(
        "running.console_logon_recheck",
        logon.finish(ConsoleLogon::recheck)
    )?;
    remaining(deadline)?;
    if inventory.unattributed_windows > 0 {
        desk_note!(
            "running.inventory",
            "incomplete: unattributed_windows={}",
            inventory.unattributed_windows
        );
    }
    Ok(inventory)
}

/// Whether a program that couldn't be identified goes by the file name of
/// Alfonso's desktop app. That app closes its process to other programs, so that
/// none can steer the place where the person gives approvals. It is open nearly
/// always and no agent may use it, so its windows count as known and blocked.
/// Another program under this name only blocks itself.
fn closes_itself(name: &str) -> bool {
    name.eq_ignore_ascii_case("Alfonso.exe")
}

/// How many times one inventory takes the list of windows, at most. A window
/// that closes before it is read leaves its list unusable as evidence.
const WINDOW_LISTS: usize = 3;

/// `GetLastError` for a window number that names no window.
const ERROR_INVALID_WINDOW_HANDLE: i32 = 1400;

/// What one number in a list of windows turned out to be.
enum ListedWindow {
    /// Not a window an app can be used through, or not the wanted process's.
    Ignored,
    Shown(u32, WindowIdentityFacts),
    Unattributed,
    /// The window no longer exists.
    Closed,
}

/// The windows of one list, by the process that each one shows, and how many
/// of them couldn't be attributed to a process.
///
/// Any window can close between the list and its reading: a tooltip or a hidden
/// helper window of an unrelated program does so all the time. Its owner may
/// have opened another window that this list doesn't have, so the closed window
/// isn't skipped. The whole list is taken again, and only a list whose every
/// window was attributed counts as complete.
fn attributed_windows(
    deadline: Instant,
    mut list: impl FnMut() -> Result<Vec<u32>, IdentityError>,
    mut attribute: impl FnMut(u32) -> ListedWindow,
) -> Result<(BTreeMap<u32, Vec<WindowIdentityFacts>>, usize), IdentityError> {
    let mut lists = 0;
    loop {
        lists += 1;
        let mut windows = BTreeMap::<_, Vec<_>>::new();
        let mut unattributed = 0;
        let mut closed = 0;
        for number in list()? {
            remaining(deadline)?;
            match attribute(number) {
                ListedWindow::Ignored => (),
                ListedWindow::Shown(pid, root) => windows.entry(pid).or_default().push(root),
                ListedWindow::Unattributed => unattributed += 1,
                ListedWindow::Closed => closed += 1,
            }
        }
        if closed == 0 || lists == WINDOW_LISTS {
            return Ok((windows, unattributed + closed));
        }
        desk_note!(
            "running.window_list",
            "list {lists} of at most {WINDOW_LISTS}: {closed} windows closed before they were read; taking the list again"
        );
    }
}

fn attribute_window(number: u32, exact_pid: Option<u32>) -> ListedWindow {
    let unread = |_pid: Option<u32>, _cause: &'static str| {
        if window_owner(number)
            .is_err_and(|error| error.raw_os_error() == Some(ERROR_INVALID_WINDOW_HANDLE))
        {
            return ListedWindow::Closed;
        }
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        match _pid.or_else(|| window_owner(number).ok().map(|(pid, _)| pid)) {
            Some(pid) => trace_unreadable_owner(pid, None, _cause),
            None => desk_note!(
                "running.unreadable_owner",
                "hwnd={number} pid=unreadable cause={_cause:?}"
            ),
        }
        ListedWindow::Unattributed
    };
    let root = match desk_step!(
        "running.window_identity_facts",
        window_root(
            exact_pid,
            || window_owner(number),
            || window_identity_facts(number)
        )
    ) {
        Ok(Some(root)) => root,
        Ok(None) => return ListedWindow::Ignored,
        Err(_) => return unread(None, "window facts unreadable"),
    };
    match desk_step!("running.eligible_state", eligible_state(&root)) {
        Ok(Some(_)) => (),
        Ok(None) => return ListedWindow::Ignored,
        Err(_) => return unread(Some(root.pid), "window eligibility unreadable"),
    }
    let Ok(pid) = desk_step!("running.frame_target_pid", listed_frame_target_pid(&root)) else {
        // An exact read looks only for the target's windows: a host frame
        // whose content cannot be attributed is not provably the target's.
        if exact_pid.is_some_and(|exact| exact != root.pid) && root.class == packaged::FRAME_CLASS {
            return ListedWindow::Ignored;
        }
        return unread(Some(root.pid), "frame owner unproven");
    };
    if exact_pid.is_some_and(|exact| exact != pid) {
        return ListedWindow::Ignored;
    }
    ListedWindow::Shown(pid, root)
}

/// The window is still the same top-level window, and still shows content
/// owned by `pid`: its own, or a hosted frame's re-read `CoreWindow` child.
fn still_bound(root: &WindowIdentityFacts, pid: u32) -> bool {
    window_identity_facts(root.number).is_ok_and(|now| {
        window_key(&now) == window_key(root)
            && listed_frame_target_pid(&now).is_ok_and(|now_pid| now_pid == pid)
    })
}

fn window_root(
    exact_pid: Option<u32>,
    owner: impl FnOnce() -> std::io::Result<(u32, u32)>,
    facts: impl FnOnce() -> std::io::Result<WindowIdentityFacts>,
) -> std::io::Result<Option<WindowIdentityFacts>> {
    let Some(target_pid) = exact_pid else {
        return facts().map(Some);
    };
    let (pid, tid) = owner()?;
    if pid == 0 || tid == 0 {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    if pid != target_pid {
        // A host frame may show the target's content; any other foreign
        // window, or one that cannot be read, is not the target's.
        return Ok(facts().ok().filter(|root| {
            root.class == packaged::FRAME_CLASS && (root.pid, root.tid) == (pid, tid)
        }));
    }
    let root = facts()?;
    if (root.pid, root.tid) != (pid, tid) {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(Some(root))
}

#[cfg(all(feature = "desk-probe", debug_assertions))]
fn trace_unreadable_owner(
    pid: u32,
    retained: Option<&RetainedProcessHandle>,
    cause: impl std::fmt::Debug,
) {
    if cerebellum_windows::desk_trace::Context::capture().is_none() {
        return;
    }
    let inspected = retained
        .is_none()
        .then(|| cerebellum_windows::retain_process_handle_for_image(pid));
    let process = retained.or_else(|| inspected.as_ref()?.as_ref().ok());
    let image = process.and_then(|process| image_name(&process.image_path().ok()?).ok());
    let integrity_rid = process.and_then(|process| Some(process.token_facts()?.integrity_rid));
    let query_open_error = inspected.as_ref().and_then(|result| result.as_ref().err());
    desk_note!(
        "running.unreadable_owner",
        "pid={pid} image_basename={image:?} integrity_rid={integrity_rid:?} cause={cause:?} query_open_error={query_open_error:?}"
    );
}

/// Re-read only the windows of a process whose generation is already known.
pub fn exact_process_identity(
    grant: &ProcessGrant,
    deadline: Instant,
) -> Result<LiveIdentity, IdentityError> {
    let grant = grant.clone();
    within_deadline(deadline, move || {
        let inventory = read_inventory(deadline, None, Some(grant.pid))?;
        exact_identity_in_inventory(&grant, inventory)
    })
}

fn exact_identity_in_inventory(
    grant: &ProcessGrant,
    mut inventory: IdentityInventory,
) -> Result<LiveIdentity, IdentityError> {
    inventory
        .require_complete()
        .map_err(|_| IdentityError::ReadingUnavailable)?;
    let Some(app) = inventory.apps.pop() else {
        return Err(IdentityError::ReadingUnavailable);
    };
    if app.pid != grant.pid || !app.identity.matches_grant(grant) {
        return Err(IdentityError::ProcessChanged);
    }
    Ok(app.identity)
}

/// The running process of `principal`.
///
/// One that was found stands, also when the owner of another window couldn't be
/// read: the app the person approved is the one that was identified. Such a
/// window is normal, for example that of a program running as administrator, and
/// must not stop the use of every other app. Only that none was found needs the
/// whole list, because the unread window may be the app's.
pub fn resolve_principal(principal: &Principal, inventory: &IdentityInventory) -> TargetResolution {
    let matches: Vec<_> = inventory
        .apps
        .iter()
        .filter(|app| &app.identity.principal == principal)
        .collect();
    match matches.as_slice() {
        [app] => TargetResolution::Resolved(app.identity.grant(app.pid)),
        [] => match inventory.require_complete() {
            Ok(()) => TargetResolution::NotRunning,
            Err(reason) => TargetResolution::Unreadable(reason),
        },
        apps => TargetResolution::Ambiguous(
            apps.iter()
                .map(|app| TargetCandidate {
                    pid: app.pid,
                    window_count: app.window_count,
                })
                .collect(),
        ),
    }
}

#[cfg(test)]
mod package_tests;

#[cfg(test)]
pub(in crate::platform::windows) use tests::ImageFixture;

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn read_image(file: &LockedImageFile, deadline: Instant) -> Result<ReadImage, IdentityError> {
        read_image_with(
            file,
            &mut ImageHash::default(),
            || Instant::now() < deadline,
            ImageStamp::read,
        )
    }

    pub(in crate::platform::windows) struct ImageFixture(pub PathBuf);

    impl ImageFixture {
        pub(in crate::platform::windows) fn new() -> (Self, File) {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "cerebellum-stream-image-{}-{}.exe",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            let mut file = File::create_new(&path).unwrap();
            let fixture = Self(path);
            let mut header = [0; 512];
            header[..2].copy_from_slice(b"MZ");
            header[60] = 64;
            header[64..68].copy_from_slice(b"PE\0\0");
            header[84] = 224;
            header[88..90].copy_from_slice(&0x10bu16.to_le_bytes());
            header[148..152].copy_from_slice(&512u32.to_le_bytes());
            file.write_all(&header).unwrap();
            (fixture, file)
        }

        fn lock(&self) -> LockedImageFile {
            lock_image_file(&self.0).unwrap()
        }
    }

    impl Drop for ImageFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn windows_a_running_list_is_complete_only_when_no_app_is_missing() {
        let whole = IdentityInventory {
            blocked: vec!["explorer.exe".into()],
            ..Default::default()
        };
        assert!(lists_every_app(&Ok(whole)));
        for missing in [
            Err(IdentityError::Deadline),
            Ok(IdentityInventory {
                unattributed_windows: 1,
                ..Default::default()
            }),
            Ok(IdentityInventory {
                refused: vec![RefusedPackage {
                    pid: 7,
                    names: Vec::new(),
                    claimed: None,
                    refusal: PackageRefusal::NotStoreSigned,
                }],
                ..Default::default()
            }),
        ] {
            assert!(!lists_every_app(&missing), "{missing:?}");
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    fn windows_stream_image_verifies_a_large_sparse_file() {
        let (fixture, mut writer) = ImageFixture::new();
        cerebellum_windows::set_sparse_file(&writer).unwrap();
        writer.seek(SeekFrom::Start(200 * 1024 * 1024 - 1)).unwrap();
        writer.write_all(&[0x5a]).unwrap();
        drop(writer);
        let locked = fixture.lock();
        let start = Instant::now();
        // Debug builds have no optimized SHA-256; deadline behavior is tested separately.
        let image = read_image(&locked, start + Duration::from_secs(30));
        println!("200 MiB sparse image read: {:?}", start.elapsed());
        let image = image.expect("the held 200 MiB file should be read");
        assert_eq!(
            classic_principal(None, "fixture.exe", &image).unwrap().to_string(),
            "win-unsigned:d05093a1b459fcbe0cb36b797fbe2924662ca14216bfc514c95acb8954793e32/fixture.exe"
        );
    }

    /// Character Map has no signature of its own: a Windows catalog lists its
    /// hash. It stays the listed file with the same signer when it is started.
    /// Whether Windows moves its change time differs between machines and
    /// between a first and a later start, so the test only prints that.
    #[test]
    fn windows_catalog_signed_program_keeps_its_identity_across_a_start() {
        let path = cerebellum_windows::system_windows_directory()
            .unwrap()
            .join(r"System32\charmap.exe");
        let file = lock_image_file(&path).unwrap();
        let namespace = file.device_namespace().unwrap();
        assert!(matches!(
            namespace.embedded_facts(),
            Ok(AuthenticodeFacts::EmbeddedAbsent)
        ));
        assert!(!namespace.catalog_matches().unwrap().is_empty());
        let deadline = Instant::now() + Duration::from_secs(60);
        let read = || {
            // The check of the catalog's folder needs a signed-in person.
            let signature =
                read_signature(&namespace, |_| Ok(()), || remaining(deadline).map(drop)).unwrap();
            let image = read_image(&file, deadline).unwrap();
            let principal = classic_principal(signature, "charmap.exe", &image).unwrap();
            (principal, image.sha256)
        };
        let (before, sha256) = read();
        let Principal::Signed {
            cn,
            organization,
            program,
            ..
        } = &before
        else {
            panic!("a catalog signs Character Map: {before}");
        };
        assert_eq!(cn, "Microsoft Windows");
        assert_eq!(organization, "Microsoft Corporation");
        assert!(program.eq_ignore_ascii_case("charmap.exe"), "{program}");

        let stamp = ImageStamp::read(file.read_only_handle()).unwrap();
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        println!(
            "before the start: {}",
            image_stamp_text(file.read_only_handle())
        );
        // The process never runs: it is created suspended and ends with `child`.
        let mut child = None;
        cerebellum_windows::suspended_process(&path, &mut child).unwrap();
        let mapped = mapped_id(child.as_ref().unwrap().process(), &file).unwrap();
        assert_eq!(mapped, stamp.id);
        let stamp_now = || ImageStamp::read(file.read_only_handle());
        let looked =
            super::super::listed_file::look(&stamp, Some(&sha256), stamp_now, || Ok(read()))
                .unwrap_or_else(|refused| panic!("no longer the listed file: {refused:?}"));
        assert_eq!(looked.facts, before);
        println!("the change time moved: {}", looked.change_time_moved);
        #[cfg(all(feature = "desk-probe", debug_assertions))]
        println!(
            "after the start: {}",
            image_stamp_text(file.read_only_handle())
        );
    }

    #[test]
    fn windows_stream_image_refuses_a_changed_held_file() {
        let (fixture, writer) = ImageFixture::new();
        let (other, other_writer) = ImageFixture::new();
        drop((writer, other_writer));
        let locked = fixture.lock();
        let other_id = ImageStamp::read(other.lock().read_only_handle())
            .unwrap()
            .id;
        for field in 0..4 {
            let mut reads = 0;
            let mut hash = ImageHash::default();
            let result = read_image_with(
                &locked,
                &mut hash,
                || true,
                |held| {
                    let mut stamp = ImageStamp::read(held)?;
                    reads += 1;
                    if reads > 1 {
                        match field {
                            0 => stamp.id = other_id,
                            1 => stamp.len += 1,
                            2 => stamp.last_write_time += 1,
                            _ => stamp.change_time += 1,
                        }
                    }
                    Ok(stamp)
                },
            );
            assert!(
                matches!(result, Err(IdentityError::ProcessChanged)),
                "changed field {field} was accepted"
            );
            assert_eq!(reads, 2);
            assert_eq!(hash.offset(), 0, "changed image retained its hash");
        }
    }

    #[test]
    fn windows_resume_hash_restarts_after_an_on_disk_rewrite() {
        let (fixture, mut writer) = ImageFixture::new();
        let first = vec![0x5a; 128 * 1024];
        writer.write_all(&first).unwrap();
        drop(writer);

        let mut hash = ImageHash::default();
        let mut checks = 0;
        assert!(matches!(
            read_image_hash_for_test(&fixture.lock(), &mut hash, || {
                checks += 1;
                checks <= 3
            }),
            Err(IdentityError::ImageHashDeadline)
        ));
        assert_eq!(hash.offset(), 64 * 1024);

        // Opening a writer between slices must work. Change the already-read
        // prefix as well as the size so a mixed digest cannot match the new file.
        let mut writer = std::fs::OpenOptions::new()
            .write(true)
            .open(&fixture.0)
            .unwrap();
        writer.seek(SeekFrom::Start(512)).unwrap();
        writer.write_all(&vec![0x65; first.len() + 1]).unwrap();
        drop(writer);

        let expected: [u8; 32] = Sha256::digest(std::fs::read(&fixture.0).unwrap()).into();
        assert_eq!(
            read_image_hash_for_test(&fixture.lock(), &mut hash, || true).unwrap(),
            expected
        );
    }

    #[test]
    fn windows_stream_image_with_expired_hash_budget_is_not_read() {
        let (fixture, writer) = ImageFixture::new();
        drop(writer);
        assert!(matches!(
            read_image(&fixture.lock(), Instant::now()),
            Err(IdentityError::ImageHashDeadline)
        ));
    }

    pub(super) fn exact_fixture() -> (ProcessGrant, IdentityInventory) {
        let identity = LiveIdentity {
            principal: Principal::Unsigned {
                sha256: [0; 32],
                image_name: "fixture.exe".into(),
            },
            image_path: r"C:\fixtures\fixture.exe".into(),
            image_name: "fixture.exe".into(),
            original_filename: None,
            display_name: "Fixture".into(),
            generation: 42,
            session_writable: true,
            package: None,
        };
        let grant = identity.grant(123);
        let inventory = IdentityInventory {
            apps: vec![RunningIdentity {
                pid: grant.pid,
                identity,
                window_count: 1,
            }],
            ..Default::default()
        };
        (grant, inventory)
    }

    fn unreadable_window() -> std::io::Result<WindowIdentityFacts> {
        Err(std::io::ErrorKind::PermissionDenied.into())
    }

    fn listed(number: u32, pid: u32) -> ListedWindow {
        ListedWindow::Shown(
            pid,
            WindowIdentityFacts {
                number,
                pid,
                tid: 1,
                class: "Fixture".into(),
                title: String::new(),
                visible_style: true,
            },
        )
    }

    #[test]
    fn windows_identity_list_is_taken_again_when_a_window_closes_before_it_is_read() {
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut lists = [vec![10, 11], vec![10, 12]].into_iter();
        let (windows, unattributed) = attributed_windows(
            deadline,
            || Ok(lists.next().expect("the second list was complete")),
            |number| match number {
                10 => listed(10, 100),
                // The closed window's program had another one by the second list.
                11 => ListedWindow::Closed,
                _ => listed(12, 101),
            },
        )
        .unwrap();
        assert_eq!(unattributed, 0);
        assert_eq!(windows.into_keys().collect::<Vec<_>>(), [100, 101]);
    }

    #[test]
    fn windows_identity_list_stays_incomplete_while_windows_keep_closing_or_unread() {
        let deadline = Instant::now() + Duration::from_secs(60);
        for (attributed, expected_lists) in [
            (
                (|| ListedWindow::Closed) as fn() -> ListedWindow,
                WINDOW_LISTS,
            ),
            (|| ListedWindow::Unattributed, 1),
        ] {
            let mut lists = 0;
            let (_, unattributed) = attributed_windows(
                deadline,
                || {
                    lists += 1;
                    Ok(vec![10, 11])
                },
                |number| match number {
                    10 => listed(10, 100),
                    _ => attributed(),
                },
            )
            .unwrap();
            assert_eq!(unattributed, 1, "the list must not count as complete");
            assert_eq!(lists, expected_lists);
        }
    }

    #[test]
    fn windows_identity_list_tells_a_closed_window_from_an_unread_one() {
        // Zero never names a window.
        assert!(matches!(attribute_window(0, None), ListedWindow::Closed));
        assert!(matches!(attribute_window(0, Some(1)), ListedWindow::Closed));
    }

    #[test]
    fn windows_exact_process_serves_with_an_unreadable_foreign_window() {
        let (grant, inventory) = exact_fixture();
        assert!(window_root(Some(grant.pid), || Ok((456, 789)), unreadable_window)
            .expect("an unreadable window with a proven foreign pid must not make the inventory partial")
            .is_none());
        assert!(exact_identity_in_inventory(&grant, inventory)
            .unwrap()
            .matches_grant(&grant));
    }

    #[test]
    fn windows_only_the_file_name_of_the_desktop_app_counts_as_closed_to_others() {
        assert!(closes_itself("Alfonso.exe") && closes_itself("alfonso.EXE"));
        for other in [
            "Alfonso",
            "Alfonso - Focus",
            "Alfonso.exe.txt",
            "Taskmgr.exe",
        ] {
            assert!(!closes_itself(other), "{other}");
        }
    }

    #[test]
    fn windows_an_unread_window_hides_only_an_app_that_was_not_found() {
        let (grant, mut inventory) = exact_fixture();
        inventory.unattributed_windows = 1;
        let principal: Principal = grant.bundle_identity.parse().unwrap();
        assert!(matches!(
            resolve_principal(&principal, &inventory),
            TargetResolution::Resolved(found) if found == grant
        ));
        let other = Principal::Unsigned {
            sha256: [1; 32],
            image_name: "other.exe".into(),
        };
        assert!(matches!(
            resolve_principal(&other, &inventory),
            TargetResolution::Unreadable(UnreadableReason::PartialWindowList {
                unreadable_owners: 1
            })
        ));
        inventory.unattributed_windows = 0;
        assert!(matches!(
            resolve_principal(&other, &inventory),
            TargetResolution::NotRunning
        ));
    }

    #[test]
    fn windows_exact_process_refuses_when_its_own_window_is_unreadable() {
        let (grant, mut inventory) = exact_fixture();
        let unreadable = window_root(Some(grant.pid), || Ok((grant.pid, 789)), unreadable_window);
        assert!(unreadable.is_err());
        inventory.unattributed_windows += usize::from(unreadable.is_err());
        assert!(exact_identity_in_inventory(&grant, inventory).is_err());
    }

    #[test]
    fn windows_exact_process_refuses_when_window_owner_is_unreadable() {
        for owner in [
            Ok((0, 789)),
            Err(std::io::ErrorKind::PermissionDenied.into()),
        ] {
            let (grant, mut inventory) = exact_fixture();
            let unreadable = window_root(Some(grant.pid), || owner, || panic!("owner unknown"));
            assert!(unreadable.is_err());
            inventory.unattributed_windows += usize::from(unreadable.is_err());
            assert!(exact_identity_in_inventory(&grant, inventory).is_err());
        }
    }

    #[test]
    fn windows_exact_process_requires_verified_identity_and_generation() {
        let (mut grant, inventory) = exact_fixture();
        assert!(exact_identity_in_inventory(&grant, IdentityInventory::default()).is_err());
        grant.process_generation_evidence = "43".into();
        assert!(matches!(
            exact_identity_in_inventory(&grant, inventory),
            Err(IdentityError::ProcessChanged)
        ));
    }

    #[test]
    fn windows_live_failed_liveness_read_is_not_a_process_change() {
        let unavailable =
            generation_from_observations(Err(std::io::Error::from_raw_os_error(6)), || {
                panic!("a failed wait is not proof of liveness")
            });
        assert!(matches!(
            unavailable,
            Err(IdentityError::ReadingUnavailable)
        ));
        let exited = generation_from_observations(Ok(true), || {
            panic!("an exited process cannot supply a live generation")
        });
        assert!(matches!(exited, Err(IdentityError::ProcessChanged)));
        assert!(matches!(
            generation_from_observations(Ok(false), || ProcessStartTime::Started(42)),
            Ok(42)
        ));
    }

    #[test]
    fn windows_live_package_claims_do_not_bypass_classic_evidence() {
        let source = include_str!("live.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        assert!(
            !source.contains(".package_fields("),
            "live identity read a package claim"
        );
        assert!(
            !source.contains("Principal::Packaged"),
            "live identity minted a package principal"
        );
        let image = ReadImage {
            sha256: Sha256::digest(b"abc").into(),
            version: super::super::version::VersionFacts {
                original_filename: Some("program.exe".into()),
                description: None,
                has_certificate_table: false,
            },
        };
        assert_eq!(
            classic_principal(None, "program.exe", &image).unwrap().to_string(),
            "win-unsigned:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad/program.exe"
        );
        let signer = cerebellum_windows::SignerFields {
            common_name: "Test Signer".into(),
            organization: "Test Org".into(),
            root_der: b"root".to_vec(),
        };
        assert!(matches!(
            classic_principal(Some(AuthenticodeFacts::Signer(signer)), "program.exe", &image),
            Ok(Principal::Signed { program, .. }) if program == "program.exe"
        ));
        assert!(matches!(
            classic_principal(Some(AuthenticodeFacts::Status(-1)), "program.exe", &image),
            Err(IdentityError::AuthenticodeStatus(-1))
        ));
    }

    #[test]
    fn windows_hosted_frame_is_attributed_only_through_its_core_window_child() {
        let mut facts = WindowIdentityFacts {
            number: 10,
            pid: 20,
            tid: 30,
            class: "RegularWindow".into(),
            title: String::new(),
            visible_style: true,
        };
        assert!(matches!(
            frame_content_window(
                window_key(&facts),
                &facts.class,
                || panic!("an ordinary window has no frame children"),
                |_| panic!("an ordinary window has no frame host")
            ),
            Ok((10, 20, 30))
        ));
        facts.class = "ApplicationFrameWindow".into();
        let child = |number, pid, class: &str| ChildWindowOwner {
            number,
            pid,
            tid: number + 1,
            class: class.into(),
        };
        let system_host = |pid| {
            assert_eq!(pid, 20, "the frame's own owner is the one checked");
            true
        };
        assert!(matches!(
            frame_content_window(
                window_key(&facts),
                &facts.class,
                || Ok(vec![
                    child(11, 20, "ApplicationFrameTitleBarWindow"),
                    child(12, 40, "Windows.UI.Core.CoreWindow"),
                ]),
                system_host
            ),
            Ok((12, 40, 13))
        ));
        for children in [
            Ok(vec![]),
            Ok(vec![child(11, 20, "ApplicationFrameTitleBarWindow")]),
            Ok(vec![
                child(12, 40, "Windows.UI.Core.CoreWindow"),
                child(14, 50, "Windows.UI.Core.CoreWindow"),
            ]),
            Ok(vec![child(12, 20, "Windows.UI.Core.CoreWindow")]),
            Err(std::io::ErrorKind::PermissionDenied.into()),
        ] {
            assert!(matches!(
                frame_content_window(window_key(&facts), &facts.class, || children, system_host),
                Err(IdentityError::ReadingUnavailable)
            ));
        }
    }

    #[test]
    fn windows_a_frame_class_window_that_the_system_frame_host_does_not_own_is_unattributed() {
        // A program of the person's own can register the frame's class and
        // place an approved app's content window inside its own frame.
        let facts = WindowIdentityFacts {
            number: 10,
            pid: 20,
            tid: 30,
            class: "ApplicationFrameWindow".into(),
            title: String::new(),
            visible_style: true,
        };
        assert!(matches!(
            frame_content_window(
                window_key(&facts),
                &facts.class,
                || Ok(vec![ChildWindowOwner {
                    number: 12,
                    pid: 40,
                    tid: 13,
                    class: "Windows.UI.Core.CoreWindow".into(),
                }]),
                |_| false
            ),
            Err(IdentityError::ReadingUnavailable)
        ));
    }

    #[test]
    fn windows_this_test_process_is_not_the_system_frame_host() {
        let pid = std::process::id();
        assert!(!system_frame_host_until(Instant::now() + IDENTITY_BOUND)(
            pid
        ));
        assert!(!system_frame_host(
            pid,
            package::runs_system_frame_host_on_this_thread
        ));
    }

    #[test]
    fn windows_exact_read_keeps_a_foreign_host_frame_for_attribution_only() {
        let frame = |class: &str| {
            Ok(WindowIdentityFacts {
                number: 10,
                pid: 456,
                tid: 789,
                class: class.into(),
                title: String::new(),
                visible_style: true,
            })
        };
        assert!(window_root(
            Some(123),
            || Ok((456, 789)),
            || frame("ApplicationFrameWindow")
        )
        .unwrap()
        .is_some());
        assert!(window_root(Some(123), || Ok((456, 789)), || frame("Other"))
            .unwrap()
            .is_none());
        // A frame whose owner changed between the two readings is not kept.
        assert!(window_root(
            Some(123),
            || Ok((456, 1)),
            || frame("ApplicationFrameWindow")
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn windows_signer_catalog_accepts_distinct_catalogs_with_the_same_signer() {
        assert_eq!(catalog_signer([]).unwrap(), None);
        let agreed =
            catalog_signer([Ok(catalog_fixture_signer()), Ok(catalog_fixture_signer())]).unwrap();
        let AuthenticodeFacts::Signer(expected) = catalog_fixture_signer() else {
            unreachable!();
        };
        assert_eq!(agreed, Some(expected));
    }

    fn catalog_fixture_signer() -> AuthenticodeFacts {
        AuthenticodeFacts::Signer(SignerFields {
            common_name: "Test Signer".into(),
            organization: "Test Org".into(),
            root_der: b"root".to_vec(),
        })
    }

    #[test]
    fn windows_signer_catalog_withholds_on_disagreement() {
        for (cn, org, root) in [
            ("Different", "Test Org", "root"),
            ("Test Signer", "Different", "root"),
            ("Test Signer", "Test Org", "different"),
        ] {
            let different = AuthenticodeFacts::Signer(SignerFields {
                common_name: cn.into(),
                organization: org.into(),
                root_der: root.as_bytes().to_vec(),
            });
            assert!(
                catalog_signer([Ok(catalog_fixture_signer()), Ok(different)]).is_err(),
                "catalog signer disagreement was accepted: {cn}, {org}, {root}"
            );
        }
    }

    #[test]
    fn windows_signer_catalog_withholds_on_an_unreadable_signer() {
        for unreadable in [
            Ok(AuthenticodeFacts::SignerUnavailable),
            Ok(AuthenticodeFacts::Status(-1)),
            Err(IdentityError::ReadingUnavailable),
        ] {
            assert!(
                catalog_signer([Ok(catalog_fixture_signer()), unreadable]).is_err(),
                "an unreadable catalog signer was ignored"
            );
        }
    }

    #[test]
    fn windows_signer_catalog_gate_admits_candidates_to_proof_but_requires_membership() {
        let mut reached_proof = false;
        let result = read_catalog_signer(&[()], |_| {
            reached_proof = true;
            read_fact(Err(std::io::ErrorKind::InvalidData.into()))
        });
        assert!(
            reached_proof,
            "the catalog gate blocked the held-byte proof"
        );
        assert!(matches!(result, Err(IdentityError::ReadingUnavailable)));
        assert!(read_catalog_signer(&[()], |_| Ok(catalog_fixture_signer()))
            .unwrap()
            .is_some());
    }

    #[test]
    fn windows_catalog_measures_built_in_signer_admission() {
        let system = cerebellum_windows::windows_system_directory().unwrap();
        let windows = system.parent().unwrap();
        let mut measured = 0;
        for (name, path) in [
            ("notepad.exe", system.join("notepad.exe")),
            ("explorer.exe", windows.join("explorer.exe")),
            ("mspaint.exe", system.join("mspaint.exe")),
            ("cmd.exe", system.join("cmd.exe")),
            (
                "SystemSettings.exe",
                windows.join(r"ImmersiveControlPanel\SystemSettings.exe"),
            ),
            ("kernel32.dll", system.join("kernel32.dll")),
            ("ntdll.dll", system.join("ntdll.dll")),
        ] {
            if !path.try_exists().unwrap() {
                println!("catalog-admission {name}: missing");
                continue;
            }
            let file = lock_image_file(&path).unwrap();
            let namespace = file.device_namespace().unwrap();
            let matches = namespace.catalog_matches().unwrap();
            // Report catalog consensus separately from the protected-path
            // decision, which also depends on the runner's directory rights.
            let consensus = catalog_signer(matches.iter().map(|member| {
                let catalog = read_fact(member.catalog_namespace())?;
                read_fact(namespace.catalog_facts(member, &catalog))
            }));
            let catalog_admission = match consensus {
                Ok(Some(_)) => "admitted",
                Ok(None) => "no matches",
                Err(_) => "withheld",
            };
            let full = signer_facts(&file, Instant::now() + IDENTITY_BOUND, false);
            let full_signer = match full {
                Ok((Some(AuthenticodeFacts::Signer(_)), _)) => "admitted".into(),
                Ok((Some(other), _)) => format!("withheld: {other:?}"),
                Ok((None, _)) => "no signer".into(),
                Err(error) => format!("withheld: {error:?}"),
            };
            println!("catalog-admission {name}: distinct={}, consensus={catalog_admission}, protected-path={full_signer}", matches.len());
            measured += 1;
        }
        assert!(measured > 0, "no built-in image fixtures were found");
    }
}
