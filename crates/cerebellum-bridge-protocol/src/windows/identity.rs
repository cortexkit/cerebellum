use super::{
    retain_process_handle_for_image, verify_installed_chrome, verify_system_cmd, ImageRefusal,
    OpenedProcessImage, ProcessHandleError, RetainedProcessHandle,
};
use crate::install_place;
use crate::peer_trailer_v2::PeerRole;
use crate::peer_trust::{OpenPeer, PeerTrust};
use crate::{AttestationV1, HostParentAttestation, PlatformParentAttestation, WindowsProcess};
use cerebellum_windows::{
    current_process_token_user_sid, lock_image_file, measure_image_check, named_pipe_client_pid,
    named_pipe_server_pid, read_named_pipe_name, retain_image_process, ImageMappingReading,
    ProcessStartTime,
};
use std::{fmt, io, os::windows::io::AsHandle};

#[cfg(test)]
mod tests;

const TARGET: &str = env!("CEREBELLUM_WINDOWS_TARGET");

pub fn current_user_sid() -> io::Result<String> {
    current_process_token_user_sid()
}

#[derive(Debug)]
pub enum PeerObservationError {
    WrongUser,
    Observation(io::Error),
}

impl fmt::Display for PeerObservationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WrongUser => f.write_str("could not establish a matching pipe peer user SID"),
            Self::Observation(error) => write!(f, "could not observe pipe peer: {error}"),
        }
    }
}

impl std::error::Error for PeerObservationError {}

#[derive(Debug)]
pub struct PeerIdentity(Process);

/// Observe the pipe client before reading the hello or verifying its image.
/// Record `connected_at` as the first action after observing connect completion.
pub fn observe_client_peer(
    pipe: &impl AsHandle,
    connected_at: u64,
) -> Result<PeerIdentity, PeerObservationError> {
    observe_peer(named_pipe_client_pid(pipe.as_handle()), connected_at)
}

/// Observe the pipe server before verifying its image or sending the hello.
/// Record `connected_at` immediately before the CreateFileW call that succeeds.
pub fn observe_server_peer(
    pipe: &impl AsHandle,
    connected_at: u64,
) -> Result<PeerIdentity, PeerObservationError> {
    observe_peer(named_pipe_server_pid(pipe.as_handle()), connected_at)
}

fn observe_peer(
    pid: io::Result<u32>,
    connected_at: u64,
) -> Result<PeerIdentity, PeerObservationError> {
    use PeerObservationError::{Observation, WrongUser};
    let pid = pid.map_err(Observation)?;
    let handle = retain_image_process(pid).map_err(|error| match error {
        ProcessHandleError::AccessDenied => WrongUser,
        other => Observation(handle_error(other)),
    })?;
    let process = Process::observe(pid, handle).map_err(Observation)?;
    require_earlier(process.generation.creation_100ns, connected_at).map_err(Observation)?;
    let peer_sid = process.handle.token_user_sid().map_err(|error| {
        if error.kind() == io::ErrorKind::PermissionDenied {
            WrongUser
        } else {
            Observation(error)
        }
    })?;
    if peer_sid != current_user_sid().map_err(Observation)? {
        return Err(WrongUser);
    }
    Ok(PeerIdentity(process))
}

impl PeerIdentity {
    pub fn verify_cerebellum(self, trust: &PeerTrust) -> io::Result<OpenPeer> {
        self.verify_image(trust, PeerRole::Cerebellum)
    }

    pub fn verify_host(self, trust: &PeerTrust) -> io::Result<(VerifiedHost, OpenPeer)> {
        let open = self.verify_image(trust, PeerRole::Host)?;
        Ok((VerifiedHost(self.0), open))
    }

    fn verify_image(&self, trust: &PeerTrust, role: PeerRole) -> io::Result<OpenPeer> {
        let process = &self.0.handle;
        let image = lock_image_file(&process.image_path()?)?;
        require_mapped_image(process.image_mapping(&image)?)?;
        // An update moves the running file aside and puts a new one in its place.
        // Until it restarts, the old program then has another name, or doesn't map
        // the file that is at the install path now.
        let installed = trust.installed_program(role)?;
        if image.final_path()? != installed
            || !matches!(
                process.image_mapping(&lock_image_file(&installed)?)?,
                ImageMappingReading::SameFile(_)
            )
        {
            return Err(install_place::wrong_place());
        }
        let open = trust.verify(&mut image.read_only_handle(), role, TARGET)?;
        self.0.require_live()?;
        Ok(open)
    }
}

fn require_mapped_image(mapping: ImageMappingReading) -> io::Result<()> {
    match mapping {
        ImageMappingReading::SameFile(_) => Ok(()),
        ImageMappingReading::NtStatus(_) => {
            Err(invalid("pipe peer does not map the verified image"))
        }
    }
}

#[derive(Debug)]
pub struct VerifiedHost(Process);

impl VerifiedHost {
    /// Re-derive the launch chain after the listener has checked protocol and origin.
    pub fn recheck_parent(
        self,
        attestation: &HostParentAttestation,
        trust: &PeerTrust,
    ) -> io::Result<()> {
        let evidence = measure_image_check("native parent launch-chain walk", || {
            attest_chain(&self.0, trust)
        })?;
        require_matching_parent(attestation, evidence.attestation())?;
        evidence.check_before_connect()?;
        self.0.require_live()
    }
}

fn require_matching_parent(
    claimed: &HostParentAttestation,
    observed: &HostParentAttestation,
) -> io::Result<()> {
    if claimed != observed {
        return Err(invalid(
            "Windows parent attestation does not match observed evidence",
        ));
    }
    Ok(())
}

/// Retains the exact ancestor process objects used for the parent attestation.
#[derive(Debug)]
pub struct ParentEvidence {
    launcher: Process,
    chrome: Option<Process>,
    attestation: HostParentAttestation,
}

impl ParentEvidence {
    pub fn attestation(&self) -> &HostParentAttestation {
        &self.attestation
    }

    /// Poll the retained handles immediately before connecting and before every retry.
    pub fn check_before_connect(&self) -> io::Result<()> {
        self.launcher.require_live()?;
        if let Some(chrome) = &self.chrome {
            chrome.require_live()?;
        }
        Ok(())
    }
}

pub fn attest_parent(trust: &PeerTrust) -> io::Result<ParentEvidence> {
    let host = measure_image_check("host process open", || Process::open(std::process::id()))?;
    let evidence = measure_image_check("native parent launch-chain walk", || {
        attest_chain(&host, trust)
    })?;
    // Only the native host can directly read its inherited standard handles.
    // The listener independently verifies the host's mapped image before it
    // accepts the result of this check.
    if let Some(chrome) = &evidence.chrome {
        require_chrome_pipe(chrome.generation.pid, &io::stdin())?;
        require_chrome_pipe(chrome.generation.pid, &io::stdout())?;
    }
    Ok(evidence)
}

fn require_chrome_pipe(chrome_pid: u32, pipe: &impl AsHandle) -> io::Result<()> {
    let pipe = pipe.as_handle();
    let pipe_error = |_| invalid("standard stream is not a Chrome native-messaging pipe");
    let pid = named_pipe_server_pid(pipe).map_err(pipe_error)?;
    let name = read_named_pipe_name(pipe).map_err(pipe_error)?;
    require_chrome_pipe_reading(chrome_pid, pid, name.to_str())
}

fn require_chrome_pipe_reading(
    chrome_pid: u32,
    server_pid: u32,
    name: Option<&str>,
) -> io::Result<()> {
    const PREFIX: &str = "chrome.nativeMessaging.";
    if chrome_pid != server_pid
        || !name.is_some_and(|name| {
            let name = name
                .strip_prefix(r"\Device\NamedPipe\")
                .or_else(|| name.strip_prefix(r"\"))
                .unwrap_or(name);
            name.get(..PREFIX.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(PREFIX))
                && name
                    .get(PREFIX.len()..)
                    .is_some_and(|suffix| !suffix.is_empty() && !suffix.contains(['\\', '\0']))
        })
    {
        return Err(invalid(
            "standard stream is not a Chrome native-messaging pipe",
        ));
    }
    Ok(())
}

fn attest_chain(host: &Process, _trust: &PeerTrust) -> io::Result<ParentEvidence> {
    let launcher = measure_image_check("host to cmd", || host.parent())?;
    let launcher_image = measure_image_check("cmd image open", || launcher.open_image())?;
    #[cfg(feature = "bridge-test-identities")]
    let launcher_image = {
        use std::io::{Seek, SeekFrom};
        let mut image = launcher_image;
        if _trust.verify_test_parent(image.file_mut(), TARGET).is_ok() {
            let attestation = PlatformParentAttestation::WindowsTest {
                v: AttestationV1,
                parent: launcher.generation,
            };
            return finish_chain(host, launcher, None, attestation);
        }
        image.file_mut().seek(SeekFrom::Start(0))?;
        image
    };
    measure_image_check("cmd verification", || verify_system_cmd(&launcher_image))
        .map_err(io::Error::other)?;
    let chrome = measure_image_check("cmd to Chrome", || launcher.parent())?;
    let chrome_image = measure_image_check("Chrome image open", || chrome.open_image())?;
    measure_image_check("Chrome verification", || {
        verify_installed_chrome(&chrome_image)
    })
    .map_err(io::Error::other)?;
    let attestation = PlatformParentAttestation::Windows {
        v: AttestationV1,
        chrome: chrome.generation,
        launcher: launcher.generation,
    };
    finish_chain(host, launcher, Some(chrome), attestation)
}

fn finish_chain(
    host: &Process,
    launcher: Process,
    chrome: Option<Process>,
    attestation: PlatformParentAttestation,
) -> io::Result<ParentEvidence> {
    let evidence = ParentEvidence {
        launcher,
        chrome,
        attestation: attestation.into(),
    };
    measure_image_check("parent chain liveness", || {
        evidence.check_before_connect()?;
        host.require_live()
    })?;
    Ok(evidence)
}

#[derive(Debug)]
struct Process {
    handle: RetainedProcessHandle,
    generation: WindowsProcess,
}

impl Process {
    fn open(pid: u32) -> io::Result<Self> {
        Self::observe(
            pid,
            measure_image_check("OpenProcess", || retain_process_handle_for_image(pid))
                .map_err(handle_error)?,
        )
    }

    fn observe(pid: u32, handle: RetainedProcessHandle) -> io::Result<Self> {
        let creation_100ns = match measure_image_check("GetProcessTimes", || handle.creation_time())
        {
            ProcessStartTime::Started(time) => time,
            other => {
                return Err(io::Error::other(format!(
                    "could not read process creation time: {other:?}"
                )))
            }
        };
        Ok(Self {
            handle,
            generation: WindowsProcess {
                pid,
                creation_100ns,
            },
        })
    }

    fn parent(&self) -> io::Result<Self> {
        let pid = measure_image_check("NtQueryInformationProcess (parent PID)", || {
            self.handle.parent_pid()
        })?;
        let parent = Self::open(pid)?;
        measure_image_check("parent generation comparison", || {
            require_earlier(
                parent.generation.creation_100ns,
                self.generation.creation_100ns,
            )
        })?;
        Ok(parent)
    }

    fn open_image(&self) -> io::Result<OpenedProcessImage> {
        OpenedProcessImage::open(&self.handle)
            .map_err(ImageRefusal::from)
            .map_err(io::Error::other)
    }

    fn require_live(&self) -> io::Result<()> {
        if self.handle.exit_signaled()? {
            return Err(invalid("pipe peer or ancestor process exited"));
        }
        Ok(())
    }
}

fn require_earlier(created: u64, boundary: u64) -> io::Result<()> {
    if created >= boundary {
        return Err(invalid(
            "process creation time does not precede the observation",
        ));
    }
    Ok(())
}

fn handle_error(error: ProcessHandleError) -> io::Error {
    match error {
        ProcessHandleError::NoSuchProcess => invalid("process no longer exists"),
        ProcessHandleError::AccessDenied => io::ErrorKind::PermissionDenied.into(),
        ProcessHandleError::Unclassified(code) => io::Error::from_raw_os_error(code as i32),
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
