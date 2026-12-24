//! Linux process and package evidence for the native-messaging handshake.
//!
//! These checks do blocking work. The caller owns the handshake deadlines and
//! maps an error to the refusal for its current step.

use crate::install_place;
use crate::peer_trailer_v2::PeerRole;
use crate::peer_trust::{OpenPeer, PeerTrust};
use crate::{AttestationV1, HostParentAttestation, PlatformParentAttestation};
use cerebellum_linux::bridge::{
    observe_kernel_pidfds, open_executable, read_effective_uid, read_executable_metadata,
    read_executable_path, read_parent_pid, read_peer_credentials, read_process_environment,
    read_process_threads, PidFd, ProcessStat, ProcessThread,
};
use std::fs::File;
use std::io;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

mod dpkg;
mod rpm;
#[cfg(test)]
mod tests;

const TARGET: &str = env!("CEREBELLUM_LINUX_TARGET");

/// Check for both pidfd primitives before binding a bridge listener.
/// Only this probe reports an unsupported primitive as `needs Linux 6.5+`;
/// observations of a particular peer or parent report the underlying read failure.
pub fn probe_kernel() -> io::Result<()> {
    observe_kernel_pidfds()
}

/// Failure to acquire Linux socket peer evidence before image verification.
#[derive(Debug)]
pub enum PeerObservationError {
    /// The kernel-reported peer UID differs from this process's effective UID.
    WrongUser,
    /// The same-user peer (or credentials) could not be observed.
    Observation(io::Error),
}

impl std::fmt::Display for PeerObservationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongUser => f.write_str("socket peer has a different UID"),
            Self::Observation(error) => write!(f, "could not observe socket peer: {error}"),
        }
    }
}

impl std::error::Error for PeerObservationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::WrongUser => None,
            Self::Observation(error) => Some(error),
        }
    }
}

/// The process ID and kernel-issued pidfd of a connected Unix socket peer.
#[derive(Debug)]
pub struct PeerIdentity {
    pid: u32,
    pidfd: PidFd,
}

/// Check the peer UID before acquiring its `SO_PEERPIDFD` descriptor.
/// This does not touch procfs or inspect the peer image.
pub fn observe_peer(socket: &impl AsFd) -> Result<PeerIdentity, PeerObservationError> {
    let socket = socket.as_fd();
    let creds = read_peer_credentials(socket).map_err(PeerObservationError::Observation)?;
    if creds.uid != read_effective_uid() {
        return Err(PeerObservationError::WrongUser);
    }
    let pid = u32::try_from(creds.pid)
        .ok()
        .filter(|&pid| pid > 0)
        .ok_or_else(|| PeerObservationError::Observation(invalid("invalid socket peer PID")))?;
    let pidfd = PidFd::open_peer(socket).map_err(PeerObservationError::Observation)?;
    Ok(PeerIdentity { pid, pidfd })
}

impl PeerIdentity {
    /// Verify a daemon peer before the host writes its hello.
    pub fn verify_cerebellum(self, trust: &PeerTrust) -> io::Result<OpenPeer> {
        let (_, open) = self.verify_image(trust, PeerRole::Cerebellum)?;
        Ok(open)
    }

    /// Before reading the hello, verify the host and retain its identity for the parent re-check.
    pub fn verify_host(self, trust: &PeerTrust) -> io::Result<(VerifiedHost, OpenPeer)> {
        let (image, open) = self.verify_image(trust, PeerRole::Host)?;
        Ok((VerifiedHost { peer: self, image }, open))
    }

    fn verify_image(
        &self,
        trust: &PeerTrust,
        role: PeerRole,
    ) -> io::Result<(VerifiedImage, OpenPeer)> {
        let mut image = open_executable(self.pid)?;
        let stat = ProcessStat::read(self.pid)?;
        require_pid(&self.pidfd, self.pid)?;
        require_live(&self.pidfd)?;
        require_peer_environment(&read_process_environment(self.pid)?)?;
        let metadata = image.metadata()?;
        require_installed(
            &trust.installed_program(role)?,
            &read_executable_path(self.pid)?,
            (metadata.dev(), metadata.ino()),
        )?;
        let open = trust.verify(&mut image, role, TARGET)?;
        // Keep only readings across the hello so all image I/O, including
        // closing the file, stays on the blocking verifier.
        let verified = VerifiedImage {
            stat,
            device_inode: (metadata.dev(), metadata.ino()),
        };
        verified.require_unchanged(self.pid)?;
        require_live(&self.pidfd)?;
        Ok((verified, open))
    }
}

/// Evidence retaining the launching process's pidfd and image across connect.
#[derive(Debug)]
pub struct ParentEvidence {
    process: ParentProcess,
    attestation: HostParentAttestation,
    thread_start_before: Option<u64>,
}

/// Derive the current parent's Linux attestation without connecting.
/// Call [`ParentEvidence::check_before_connect`] again at the connection decision.
pub fn attest_parent(trust: &PeerTrust) -> io::Result<ParentEvidence> {
    let child = ProcessStat::read(std::process::id())?;
    let pid = child.parent_pid;
    let pidfd = PidFd::open_process(pid)?;
    if read_parent_pid() != pid {
        return Err(invalid("launching parent changed"));
    }
    let mut process = ParentProcess::observe(pid, pidfd)?;
    let attestation = process.attest(trust, child.start_ticks)?;
    let evidence = ParentEvidence {
        process,
        thread_start_before: required_thread_order(&attestation, child.start_ticks),
        attestation: attestation.into(),
    };
    evidence.check_before_connect()?;
    Ok(evidence)
}

impl ParentEvidence {
    /// The attestation for the hello, after the host has verified its daemon peer.
    pub fn attestation(&self) -> &HostParentAttestation {
        &self.attestation
    }

    /// Call immediately before connecting, leaving the evidence alive across connect.
    pub fn check_before_connect(&self) -> io::Result<()> {
        self.check_before_connect_with(read_parent_pid, ParentLaunchReadings::read)
    }

    fn check_before_connect_with(
        &self,
        parent_pid: impl FnOnce() -> u32,
        read_launch: impl FnOnce(u32) -> io::Result<ParentLaunchReadings>,
    ) -> io::Result<()> {
        let process = &self.process;
        process.require_unchanged()?;
        read_launch(process.pid)?.require(process.pid, self.thread_start_before)?;
        if parent_pid() != process.pid {
            return Err(invalid("launching parent changed"));
        }
        require_live(&process.pidfd)
    }
}

/// The verified host image's process generation, backed by a retained pidfd.
#[derive(Debug)]
pub struct VerifiedHost {
    peer: PeerIdentity,
    image: VerifiedImage,
}

impl VerifiedHost {
    /// After the hello, re-derive the host's parent evidence and match it
    /// exactly. Call only after the listener checks the hello protocol and origin.
    pub fn recheck_parent(
        self,
        attestation: &HostParentAttestation,
        trust: &PeerTrust,
    ) -> io::Result<()> {
        let pid = self.image.stat.parent_pid;
        let pidfd = PidFd::open_process(pid)?;
        self.image.require_unchanged(self.peer.pid)?;
        let mut parent = ParentProcess::observe(pid, pidfd)?;
        let observed = parent.attest(trust, self.image.stat.start_ticks)?;
        let thread_start_before = required_thread_order(&observed, self.image.stat.start_ticks);
        require_matching_parent(attestation, observed)?;
        parent.require_unchanged()?;
        ParentLaunchReadings::read(pid)?.require(pid, thread_start_before)?;
        self.image.require_unchanged(self.peer.pid)?;
        // The host and parent must still be live after the final procfs lookup.
        require_live(&parent.pidfd)?;
        require_live(&self.peer.pidfd)
    }
}

#[derive(Debug)]
struct VerifiedImage {
    stat: ProcessStat,
    device_inode: (u64, u64),
}

impl VerifiedImage {
    fn require_unchanged(&self, pid: u32) -> io::Result<()> {
        let running = read_executable_metadata(pid)?;
        require_same_peer(
            self.stat,
            ProcessStat::read(pid)?,
            self.device_inode,
            (running.dev(), running.ino()),
        )?;
        require_peer_environment(&read_process_environment(pid)?)
    }
}

/// The process must run the very file at the install path. An update replaces that
/// file, so a program that was started before it is refused until it restarts. The
/// kernel then reports its path with " (deleted)" added, or under a new name.
fn require_installed(
    installed: &Path,
    running: &Path,
    running_image: (u64, u64),
) -> io::Result<()> {
    if running != installed {
        return Err(install_place::wrong_place());
    }
    let file = std::fs::symlink_metadata(installed)?;
    if (file.dev(), file.ino()) != running_image {
        return Err(install_place::wrong_place());
    }
    Ok(())
}

fn require_same_peer(
    verified: ProcessStat,
    current: ProcessStat,
    verified_image: (u64, u64),
    current_image: (u64, u64),
) -> io::Result<()> {
    if verified != current || verified_image != current_image {
        return Err(invalid("peer generation, parent or image changed"));
    }
    Ok(())
}

fn require_matching_parent(
    claimed: &HostParentAttestation,
    observed: PlatformParentAttestation,
) -> io::Result<()> {
    if *claimed != HostParentAttestation::from(observed) {
        return Err(invalid(
            "Linux parent attestation does not match observed evidence",
        ));
    }
    Ok(())
}

#[derive(Debug)]
struct ParentProcess {
    pid: u32,
    pidfd: PidFd,
    start_ticks: u64,
    image: File,
    path: PathBuf,
}

impl ParentProcess {
    fn observe(pid: u32, pidfd: PidFd) -> io::Result<Self> {
        let stat = ProcessStat::read(pid)?;
        let image = open_executable(pid)?;
        let path = read_executable_path(pid)?;
        require_named_image(&path)?;
        require_pid(&pidfd, pid)?;
        require_live(&pidfd)?;
        Ok(Self {
            pid,
            pidfd,
            start_ticks: stat.start_ticks,
            image,
            path,
        })
    }

    fn attest(
        &mut self,
        _trust: &PeerTrust,
        child_start_ticks: u64,
    ) -> io::Result<PlatformParentAttestation> {
        let error = match dpkg::verify_image(&self.path, &self.image) {
            Ok((browser, package)) => {
                ParentLaunchReadings::read(self.pid)?.require(self.pid, Some(child_start_ticks))?;
                return Ok(PlatformParentAttestation::Linux {
                    v: AttestationV1,
                    browser,
                    pid: self.pid,
                    start_ticks: self.start_ticks,
                    package,
                });
            }
            Err(error) => error,
        };
        #[cfg(feature = "bridge-test-identities")]
        if crate::peer_trailer_v2::has_trailer_marker(&mut self.image)? {
            _trust.verify_test_parent(&mut self.image, TARGET)?;
            ParentLaunchReadings::read(self.pid)?.require(self.pid, None)?;
            return Ok(PlatformParentAttestation::LinuxTest {
                v: AttestationV1,
                pid: self.pid,
                start_ticks: self.start_ticks,
            });
        }
        Err(error)
    }

    fn require_unchanged(&self) -> io::Result<()> {
        let current = ProcessStat::read(self.pid)?;
        let image = self.image.metadata()?;
        let running = read_executable_metadata(self.pid)?;
        if current.start_ticks != self.start_ticks
            || (image.dev(), image.ino()) != (running.dev(), running.ino())
            || read_executable_path(self.pid)? != self.path
        {
            return Err(invalid("launching process generation or image changed"));
        }
        Ok(())
    }
}

fn required_thread_order(attestation: &PlatformParentAttestation, child: u64) -> Option<u64> {
    matches!(attestation, PlatformParentAttestation::Linux { .. }).then_some(child)
}

struct ParentLaunchReadings {
    threads: Vec<ProcessThread>,
    environment: Vec<u8>,
}

impl ParentLaunchReadings {
    fn read(pid: u32) -> io::Result<Self> {
        Ok(Self {
            threads: read_process_threads(pid)?,
            environment: read_process_environment(pid)?,
        })
    }

    fn require(&self, pid: u32, thread_start_before: Option<u64>) -> io::Result<()> {
        if !self.threads.iter().any(|thread| thread.tid == pid) {
            return Err(invalid("launching process leader was not observed"));
        }
        require_clean_parent(&self.threads, &self.environment)?;
        if let Some(start_ticks) = thread_start_before {
            require_parent_thread(pid, start_ticks, &self.threads)?;
        }
        Ok(())
    }
}

fn require_parent_thread(
    pid: u32,
    child_start_ticks: u64,
    threads: &[ProcessThread],
) -> io::Result<()> {
    if threads
        .iter()
        .any(|thread| thread.tid != pid && thread.start_ticks < child_start_ticks)
    {
        Ok(())
    } else {
        Err(invalid("no non-leader parent thread predates the host"))
    }
}

fn require_clean_parent(threads: &[ProcessThread], environment: &[u8]) -> io::Result<()> {
    if threads.iter().any(|thread| thread.tracer_pid != 0)
        || environment_keys(environment)
            .any(|key| matches!(key, b"LD_PRELOAD" | b"LD_AUDIT" | b"LD_LIBRARY_PATH"))
    {
        return Err(invalid(
            "launching process is traced or has loader overrides",
        ));
    }
    Ok(())
}

fn require_peer_environment(environment: &[u8]) -> io::Result<()> {
    if environment_keys(environment).any(|key| key.starts_with(b"LD_")) {
        return Err(invalid("peer has dynamic loader environment variables"));
    }
    Ok(())
}

fn environment_keys(environment: &[u8]) -> impl Iterator<Item = &[u8]> {
    environment.split(|&byte| byte == 0).filter_map(|entry| {
        let delimiter = entry.iter().position(|&byte| byte == b'=')?;
        Some(&entry[..delimiter])
    })
}

fn require_pid(pidfd: &PidFd, pid: u32) -> io::Result<()> {
    if pidfd.read_pid()?.and_then(|pid| u32::try_from(pid).ok()) != Some(pid) {
        return Err(invalid("pidfd does not name the observed process"));
    }
    Ok(())
}

fn require_live(pidfd: &PidFd) -> io::Result<()> {
    if pidfd.read_ready()? {
        return Err(invalid(
            "pidfd is ready; process liveness was not established",
        ));
    }
    Ok(())
}

fn require_named_image(path: &Path) -> io::Result<()> {
    if path.as_os_str().as_bytes().ends_with(b" (deleted)") {
        return Err(invalid("launching executable was deleted"));
    }
    Ok(())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
