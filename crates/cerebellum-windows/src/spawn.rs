//! Windows process creation and explicit browser launch inputs.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::mem::{size_of, size_of_val};
use std::num::NonZeroUsize;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED, HANDLE,
    INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_ASSOCIATE_COMPLETION_PORT, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
    InitializeProcThreadAttributeList, ResumeThread, UpdateProcThreadAttribute,
    WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
    EXTENDED_STARTUPINFO_PRESENT, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, STARTUPINFOEXW,
};
use windows_sys::Win32::System::IO::{CreateIoCompletionPort, GetQueuedCompletionStatus};

use crate::{DevToolsPipeReader, PreparedDevToolsPipe, RetainedProcessHandle};

static SPAWN_LOCK: Mutex<()> = Mutex::new(());

pub(super) fn with_spawn_lock<T>(create: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
    // A panic could have interrupted cleanup. Never open a new inheritance
    // window, or spawn through one, after the lock has been poisoned.
    let _guard = SPAWN_LOCK
        .lock()
        .map_err(|_| io::Error::other("spawn lock poisoned"))?;
    create()
}

/// Start a configured Windows command, holding the shared lock only across creation.
#[allow(
    clippy::disallowed_methods,
    reason = "this is the guarded std spawn boundary"
)]
pub fn spawn_command(command: &mut Command) -> io::Result<Child> {
    with_spawn_lock(|| command.spawn())
}

/// Tokio creates the process synchronously; no waiting or output collection is guarded.
#[allow(
    clippy::disallowed_methods,
    reason = "this is the guarded Tokio spawn boundary"
)]
pub fn spawn_tokio_command(
    command: &mut tokio::process::Command,
) -> io::Result<tokio::process::Child> {
    with_spawn_lock(|| command.spawn())
}

/// Capture a command that has not customized its standard streams. Like
/// `Command::output` with default streams, the child sees EOF on stdin.
pub fn capture_command(command: &mut Command) -> io::Result<std::process::Output> {
    use std::process::Stdio;
    spawn_command(
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped()),
    )?
    .wait_with_output()
}

/// Set the same capture streams as Tokio's `Command::output` and spawn
/// synchronously. The returned future only collects output.
pub fn output_tokio_command(
    command: &mut tokio::process::Command,
) -> impl std::future::Future<Output = io::Result<std::process::Output>> {
    use std::process::Stdio;
    let child = spawn_tokio_command(command.stdout(Stdio::piped()).stderr(Stdio::piped()));
    async { child?.wait_with_output().await }
}

/// Spawn now; wait for exit without holding the shared lock.
pub fn status_tokio_command(
    command: &mut tokio::process::Command,
) -> impl std::future::Future<Output = io::Result<std::process::ExitStatus>> {
    let child = spawn_tokio_command(command);
    async { child?.wait().await }
}

const ENVIRONMENT_NAMES: &[&str] = &[
    "SystemRoot",
    "windir",
    "SystemDrive",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "ProgramW6432",
];

/// The same allowlisted entries are available to the launch intent and the process.
/// This constructor takes a source, not the ambient environment.
pub struct LaunchEnvironment {
    entries: Vec<(OsString, OsString)>,
    block: Vec<u16>,
}

impl LaunchEnvironment {
    pub fn from_source(source: impl IntoIterator<Item = (OsString, OsString)>) -> io::Result<Self> {
        let mut sorted = BTreeMap::new();
        for (name, value) in source {
            if name
                .encode_wide()
                .chain(value.encode_wide())
                .any(|unit| unit == 0)
            {
                return Err(io::ErrorKind::InvalidInput.into());
            }
            if let Some(allowed) = name.to_str().and_then(|name| {
                ENVIRONMENT_NAMES
                    .iter()
                    .find(|allowed| allowed.eq_ignore_ascii_case(name))
            }) {
                sorted.insert(allowed.to_ascii_lowercase(), (name, value));
            }
        }
        let entries = sorted.into_values().collect::<Vec<_>>();
        let mut block = Vec::new();
        for (name, value) in &entries {
            block.extend(name.encode_wide());
            block.push(b'=' as u16);
            block.extend(value.encode_wide());
            block.push(0);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        Ok(Self { entries, block })
    }

    pub fn entries(&self) -> &[(OsString, OsString)] {
        &self.entries
    }
}

/// Validated before writing a launch intent. The command line (without its
/// terminating NUL) is exactly the UTF-16 passed to Windows.
pub struct PreparedSpawn {
    image: Vec<u16>,
    directory: Vec<u16>,
    command_line: Vec<u16>,
    arguments: Vec<OsString>,
    environment: LaunchEnvironment,
}

impl PreparedSpawn {
    pub fn new(
        image: &Path,
        arguments: &[OsString],
        directory: &Path,
        environment: LaunchEnvironment,
    ) -> io::Result<Self> {
        if !image.is_absolute() || !directory.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut image = wide(image.as_os_str())?;
        let directory = wide(directory.as_os_str())?;
        if image.contains(&(b'"' as u16)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        // CommandLineToArgvW parses argv[0] as a special case: the quotes
        // surround the program name and backslashes are always literal here.
        let mut command_line = vec![b'"' as u16];
        command_line.extend_from_slice(&image);
        command_line.push(b'"' as u16);
        for argument in arguments {
            append_argument(&mut command_line, argument)?;
        }
        image.push(0);
        let mut directory = directory;
        directory.push(0);
        Ok(Self {
            image,
            directory,
            command_line,
            arguments: arguments.to_vec(),
            environment,
        })
    }

    pub fn command_line(&self) -> &[u16] {
        &self.command_line
    }

    pub fn spawn(
        self,
        pipe: PreparedDevToolsPipe,
        attempt: NonZeroUsize,
    ) -> Result<(DevToolsProcess, File, DevToolsPipeReader), SpawnError> {
        self.spawn_inner(pipe, attempt, Job::new, || {})
    }

    fn spawn_inner<G>(
        self,
        pipe: PreparedDevToolsPipe,
        attempt: NonZeroUsize,
        create_job: impl FnOnce(NonZeroUsize) -> io::Result<Job>,
        after_inheritable: impl FnOnce() -> G,
    ) -> Result<(DevToolsProcess, File, DevToolsPipeReader), SpawnError> {
        if !pipe.matches_arguments(&self.arguments) {
            return Err(SpawnError::Create(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected one DevTools pipe switch and its prepared handle pair",
            )));
        }
        let job = create_job(attempt).map_err(SpawnError::JobUnavailable)?;
        let token = token::browser_token().map_err(SpawnError::Create)?;
        let mut command_line = self.command_line;
        command_line.push(0);
        // The pipe transfers ownership of the child ends into this closure.
        // Their destructor runs on every exit, before the mutex is released.
        let result = with_spawn_lock(move || {
            let (child, writer, reader) = pipe.into_parts();
            let handles = child.make_inheritable()?;
            let _window = after_inheritable();
            let jobs = [job.handle.as_raw_handle()];
            let mut attributes = Attributes::new()?;
            attributes.insert(PROC_THREAD_ATTRIBUTE_JOB_LIST as usize, &jobs)?;
            attributes.insert(PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize, &handles)?;
            let mut startup = STARTUPINFOEXW::default();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.lpAttributeList = attributes.as_ptr();
            let mut process = PROCESS_INFORMATION::default();
            let flags = CREATE_SUSPENDED
                | EXTENDED_STARTUPINFO_PRESENT
                | CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW;
            // SAFETY: The image and directory are terminated, the command line
            // can be modified, and the environment has its double terminator.
            // The attribute arrays, token and inheritable handles are all live.
            // Null process/thread security creates non-inheritable handles.
            unsafe {
                let ok = match &token {
                    Some(token) => CreateProcessAsUserW(
                        token.as_raw_handle(),
                        self.image.as_ptr(),
                        command_line.as_mut_ptr(),
                        null(),
                        null(),
                        1,
                        flags,
                        self.environment.block.as_ptr().cast(),
                        self.directory.as_ptr(),
                        &startup.StartupInfo,
                        &mut process,
                    ),
                    None => CreateProcessW(
                        self.image.as_ptr(),
                        command_line.as_mut_ptr(),
                        null(),
                        null(),
                        1,
                        flags,
                        self.environment.block.as_ptr().cast(),
                        self.directory.as_ptr(),
                        &startup.StartupInfo,
                        &mut process,
                    ),
                };
                bool_result(ok)?;
                let thread = OwnedHandle::from_raw_handle(process.hThread);
                let pid = process.dwProcessId;
                let process = RetainedProcessHandle::from_owned(OwnedHandle::from_raw_handle(
                    process.hProcess,
                ));
                Ok((
                    DevToolsProcess {
                        job,
                        process,
                        pid,
                        thread: Some(thread),
                    },
                    writer,
                    reader,
                ))
            }
        });
        result.map_err(|error| match error.raw_os_error().map(|code| code as u32) {
            // Windows does not supply separate diagnostics for job nesting from
            // the other restrictions in the atomic creation call.
            Some(ERROR_ACCESS_DENIED | ERROR_INVALID_PARAMETER | ERROR_NOT_SUPPORTED) => {
                SpawnError::JobUnavailable(error)
            }
            _ => SpawnError::Create(error),
        })
    }
}

/// No process is returned or resumed after an unavailable job.
#[derive(Debug)]
pub enum SpawnError {
    JobUnavailable(io::Error),
    Create(io::Error),
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::JobUnavailable(error) => write!(f, "job_unavailable: {error}"),
            Self::Create(error) => write!(f, "Windows process creation failed: {error}"),
        }
    }
}

impl std::error::Error for SpawnError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::JobUnavailable(error) | Self::Create(error) => Some(error),
        }
    }
}

pub(super) fn bool_result(result: i32) -> io::Result<()> {
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let wide = value.encode_wide().collect::<Vec<_>>();
    if wide.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(wide)
}

fn append_argument(line: &mut Vec<u16>, argument: &OsStr) -> io::Result<()> {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    line.extend([b' ' as u16, QUOTE]);
    // Backslashes are literal unless immediately followed by a quote.
    let mut slashes = 0;
    for unit in argument.encode_wide() {
        match unit {
            0 => return Err(io::ErrorKind::InvalidInput.into()),
            SLASH => slashes += 1,
            _ => {
                let count = if unit == QUOTE {
                    2 * slashes + 1
                } else {
                    slashes
                };
                line.extend(std::iter::repeat_n(SLASH, count));
                line.push(unit);
                slashes = 0;
            }
        }
    }
    line.extend(std::iter::repeat_n(SLASH, 2 * slashes));
    line.push(QUOTE);
    Ok(())
}

struct Attributes(Vec<usize>);

impl Attributes {
    fn new() -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: The null list queries storage for two attributes.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut bytes) };
        let mut storage = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
        if storage.is_empty() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: Storage is aligned and at least `bytes` bytes long.
        unsafe {
            bool_result(InitializeProcThreadAttributeList(
                storage.as_mut_ptr().cast(),
                2,
                0,
                &mut bytes,
            ))?;
        }
        Ok(Self(storage))
    }

    fn as_ptr(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.0.as_mut_ptr().cast()
    }

    fn insert<const N: usize>(&mut self, key: usize, handles: &[HANDLE; N]) -> io::Result<()> {
        // SAFETY: The list is initialized and the arrays outlive it at its sole
        // call site. Windows refers to the original arrays, not to copies.
        unsafe {
            bool_result(UpdateProcThreadAttribute(
                self.as_ptr(),
                0,
                key,
                handles.as_ptr().cast(),
                size_of_val(handles),
                null_mut(),
                null_mut(),
            ))
        }
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        // SAFETY: Only successfully initialized lists have this owner.
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

struct Job {
    // Close the job before its completion port. This is its only job handle.
    handle: OwnedHandle,
    port: OwnedHandle,
    attempt: NonZeroUsize,
}

impl Job {
    fn new(attempt: NonZeroUsize) -> io::Result<Self> {
        // SAFETY: Null inputs create an unnamed, non-inheritable job. The port
        // is a new, empty port, not a reference to any existing one.
        let (handle, port) = unsafe {
            let handle = CreateJobObjectW(null(), null());
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            let handle = OwnedHandle::from_raw_handle(handle);
            let port = CreateIoCompletionPort(INVALID_HANDLE_VALUE, null_mut(), 0, 1);
            if port.is_null() {
                return Err(io::Error::last_os_error());
            }
            (handle, OwnedHandle::from_raw_handle(port))
        };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        let completion = JOBOBJECT_ASSOCIATE_COMPLETION_PORT {
            CompletionKey: attempt.get() as *mut _,
            CompletionPort: port.as_raw_handle(),
        };
        // SAFETY: Both handles are live and these are the structs for the
        // specified information classes. The key is opaque, not dereferenced.
        unsafe {
            bool_result(SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            ))?;
            bool_result(SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectAssociateCompletionPortInformation,
                (&completion as *const JOBOBJECT_ASSOCIATE_COMPLETION_PORT).cast(),
                size_of_val(&completion) as u32,
            ))?;
        }
        Ok(Self {
            handle,
            port,
            attempt,
        })
    }
}

/// The retained process, initial thread, and sole handle to the containing job.
/// Dropping the job handle kills every remaining process in the job.
pub struct DevToolsProcess {
    job: Job,
    process: RetainedProcessHandle,
    pid: u32,
    thread: Option<OwnedHandle>,
}

impl DevToolsProcess {
    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn process(&self) -> &RetainedProcessHandle {
        &self.process
    }

    /// Read the root token's integrity RID and whether Administrators is enabled.
    pub fn token_integrity_and_administrators(&self) -> io::Result<(u32, bool)> {
        token::process_readings(self.process.raw_handle())
    }

    /// Release only after the caller has compared the barred process image to
    /// the pinned image and durably recorded the process generation, command
    /// line and image comparison for this attempt.
    pub fn resume(&mut self) -> io::Result<()> {
        let thread = self.thread.take().ok_or(io::ErrorKind::InvalidInput)?;
        // SAFETY: This is the live initial thread returned by process creation.
        match unsafe { ResumeThread(thread.as_raw_handle()) } {
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("unexpected initial thread suspend count")),
        }
    }

    /// Returns the root's exit code, not proof of an empty job.
    pub fn wait(&self, timeout_ms: u32) -> io::Result<Option<u32>> {
        let process = self.process.raw_handle();
        // SAFETY: The process handle is live; query the writable exit-code
        // output only after the process is signaled.
        unsafe {
            match WaitForSingleObject(process, timeout_ms) {
                WAIT_OBJECT_0 => {
                    let mut code = 0;
                    bool_result(GetExitCodeProcess(process, &mut code))?;
                    Ok(Some(code))
                }
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: Only the job created for this attempt can be signaled.
        unsafe {
            bool_result(TerminateJobObject(
                self.job.handle.as_raw_handle(),
                exit_code,
            ))
        }
    }

    pub fn active_processes(&self) -> io::Result<u32> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: The output matches the information class and the job is live.
        unsafe {
            bool_result(QueryInformationJobObject(
                self.job.handle.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&mut accounting as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of_val(&accounting) as u32,
                null_mut(),
            ))?;
        }
        Ok(accounting.ActiveProcesses)
    }

    /// Wait for a notification from this attempt. Job messages are hints;
    /// query the accounting information even if a packet is missing.
    pub fn next_job_message(&self, timeout_ms: u32) -> io::Result<Option<u32>> {
        let (mut message, mut key, mut value) = (0, 0, null_mut());
        // SAFETY: The port and writable outputs are live. Job notifications
        // encode a value in the overlapped pointer; it is not dereferenced.
        let ok = unsafe {
            GetQueuedCompletionStatus(
                self.job.port.as_raw_handle(),
                &mut message,
                &mut key,
                &mut value,
                timeout_ms,
            )
        };
        if ok != 0 {
            return Ok((key == self.job.attempt.get()).then_some(message));
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(WAIT_TIMEOUT as i32) {
            Ok(None)
        } else {
            Err(error)
        }
    }
}

mod token {
    use super::{
        bool_result, io, null, null_mut, size_of, AsRawHandle, FromRawHandle, OwnedHandle, HANDLE,
    };
    use std::mem::offset_of;
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::Security::{
        CreateRestrictedToken, CreateWellKnownSid, EqualSid, GetSidSubAuthority,
        GetSidSubAuthorityCount, GetTokenInformation, SetTokenInformation, TokenGroups,
        TokenIntegrityLevel, WinBuiltinAdministratorsSid, WinMediumLabelSid, DISABLE_MAX_PRIVILEGE,
        PSID, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT,
        TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY, WELL_KNOWN_SID_TYPE,
    };
    use windows_sys::Win32::System::SystemServices::{
        SECURITY_MANDATORY_MEDIUM_RID, SE_GROUP_ENABLED, SE_GROUP_INTEGRITY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub(super) fn browser_token() -> io::Result<Option<OwnedHandle>> {
        // SAFETY: GetCurrentProcess returns a live pseudo-handle.
        let process = unsafe { GetCurrentProcess() };
        let query = open_token(process, TOKEN_QUERY)?;
        let mut administrators = Sid::new(WinBuiltinAdministratorsSid)?;
        let (integrity, enabled) = readings(&query, administrators.as_ptr())?;
        if integrity <= SECURITY_MANDATORY_MEDIUM_RID as u32 && !enabled {
            return Ok(None);
        }
        let current = open_token(
            process,
            TOKEN_QUERY | TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
        )?;
        let disabled = SID_AND_ATTRIBUTES {
            Sid: administrators.as_ptr(),
            Attributes: 0,
        };
        let mut token = null_mut();
        // SAFETY: The primary source token and the one SID to disable are live.
        // The new primary token retains the same user and logon session. The
        // kernel makes Administrators deny-only and strips optional privileges.
        let restricted = unsafe {
            bool_result(CreateRestrictedToken(
                current.as_raw_handle(),
                DISABLE_MAX_PRIVILEGE,
                1,
                &disabled,
                0,
                null(),
                0,
                null(),
                &mut token,
            ))?;
            OwnedHandle::from_raw_handle(token)
        };
        // SID storage is contiguous with its header for SetTokenInformation.
        #[repr(C)]
        struct Label {
            header: TOKEN_MANDATORY_LABEL,
            sid: Sid,
        }
        let mut label = Label {
            header: TOKEN_MANDATORY_LABEL::default(),
            sid: Sid::new(WinMediumLabelSid)?,
        };
        label.header.Label = SID_AND_ATTRIBUTES {
            Sid: label.sid.as_ptr(),
            Attributes: SE_GROUP_INTEGRITY as u32,
        };
        // SAFETY: The label and aligned SID are both live and the byte count
        // covers the header plus the actual label SID, as required by Win32.
        unsafe {
            bool_result(SetTokenInformation(
                restricted.as_raw_handle(),
                TokenIntegrityLevel,
                (&label as *const Label).cast(),
                size_of::<TOKEN_MANDATORY_LABEL>() as u32 + label.sid.len,
            ))?;
        }
        let (integrity, enabled) = readings(&restricted, administrators.as_ptr())?;
        if integrity != SECURITY_MANDATORY_MEDIUM_RID as u32 || enabled {
            return Err(io::Error::other(
                "restricted browser token did not reach medium integrity without Administrators",
            ));
        }
        Ok(Some(restricted))
    }

    #[repr(C)]
    struct Sid {
        data: [u32; SECURITY_MAX_SID_SIZE as usize / 4],
        len: u32,
    }

    impl Sid {
        fn new(kind: WELL_KNOWN_SID_TYPE) -> io::Result<Self> {
            let mut sid = Self {
                data: [0; SECURITY_MAX_SID_SIZE as usize / 4],
                len: SECURITY_MAX_SID_SIZE,
            };
            // SAFETY: `data` is aligned and has SECURITY_MAX_SID_SIZE bytes.
            unsafe {
                bool_result(CreateWellKnownSid(
                    kind,
                    null_mut(),
                    sid.as_ptr(),
                    &mut sid.len,
                ))?;
            }
            Ok(sid)
        }

        fn as_ptr(&mut self) -> PSID {
            self.data.as_mut_ptr().cast()
        }
    }

    pub(super) fn process_readings(process: HANDLE) -> io::Result<(u32, bool)> {
        let token = open_token(process, TOKEN_QUERY)?;
        readings(&token, Sid::new(WinBuiltinAdministratorsSid)?.as_ptr())
    }

    fn open_token(process: HANDLE, access: u32) -> io::Result<OwnedHandle> {
        let mut handle = null_mut();
        // SAFETY: The caller provides a live process reference; a successful
        // query transfers the token handle to us.
        unsafe {
            bool_result(OpenProcessToken(process, access, &mut handle))?;
            Ok(OwnedHandle::from_raw_handle(handle))
        }
    }

    fn token_information(
        token: &OwnedHandle,
        class: TOKEN_INFORMATION_CLASS,
    ) -> io::Result<(Vec<usize>, usize)> {
        let mut bytes = 0;
        // SAFETY: The null buffer asks for the length of the token information.
        unsafe { GetTokenInformation(token.as_raw_handle(), class, null_mut(), 0, &mut bytes) };
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) || bytes == 0 {
            return Err(error);
        }
        let mut data = vec![0_usize; (bytes as usize).div_ceil(size_of::<usize>())];
        // SAFETY: The buffer is pointer-aligned and has at least `bytes` bytes.
        unsafe {
            bool_result(GetTokenInformation(
                token.as_raw_handle(),
                class,
                data.as_mut_ptr().cast(),
                bytes,
                &mut bytes,
            ))?;
        }
        Ok((data, bytes as usize))
    }

    fn readings(token: &OwnedHandle, administrators: PSID) -> io::Result<(u32, bool)> {
        let (label, bytes) = token_information(token, TokenIntegrityLevel)?;
        if bytes < size_of::<TOKEN_MANDATORY_LABEL>() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: The kernel initialized the checked label header and its SID.
        // Keep the original buffer alive while reading its interior pointer.
        let integrity = unsafe {
            let sid = (*label.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
            let last = (*GetSidSubAuthorityCount(sid))
                .checked_sub(1)
                .ok_or(io::ErrorKind::InvalidData)?;
            *GetSidSubAuthority(sid, u32::from(last))
        };
        let (groups, bytes) = token_information(token, TokenGroups)?;
        let offset = offset_of!(TOKEN_GROUPS, Groups);
        if bytes < offset {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // SAFETY: TokenGroups starts with a u32 count, followed by the aligned
        // array of SID_AND_ATTRIBUTES. Check that array against the buffer size.
        let count = unsafe { *groups.as_ptr().cast::<u32>() } as usize;
        if count > (bytes - offset) / size_of::<SID_AND_ATTRIBUTES>() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let enabled = unsafe {
            std::slice::from_raw_parts(
                groups
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<SID_AND_ATTRIBUTES>(),
                count,
            )
            .iter()
            .any(|group| {
                group.Attributes & SE_GROUP_ENABLED as u32 != 0
                    && EqualSid(group.Sid, administrators) != 0
            })
        };
        Ok((integrity, enabled))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;
    use std::process::Stdio;
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        DuplicateHandle, LocalFree, SetHandleInformation, DUPLICATE_SAME_ACCESS,
        HANDLE_FLAG_INHERIT,
    };
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    use windows_sys::Win32::System::SystemServices::JOB_OBJECT_MSG_NEW_PROCESS;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, CREATE_NO_WINDOW};
    use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

    const WAIT_MS: u32 = 20_000;
    const FIXTURE: &str = "spawn::tests::windows_spawn_child_fixture";
    const CHILD: &str = "s6a-child-marker";
    const SECRET: &str = "CK_SPAWN_TEST_SECRET";

    #[test]
    fn windows_spawn_command_line_roundtrips_with_win32() {
        let image = Path::new(r"C:\Program Files\Google\chrome.exe");
        let args = [
            "",
            "two words",
            "ä💡",
            r#"quote"here"#,
            r#"slashes\\\"quote"#,
            r"two words\\",
            "tab\tinside",
        ]
        .map(OsString::from);
        let spawn = PreparedSpawn::new(
            image,
            &args,
            Path::new(r"C:\"),
            LaunchEnvironment::from_source([]).unwrap(),
        )
        .unwrap();
        let mut line = spawn.command_line().to_vec();
        line.push(0);
        let mut argc = 0;
        // SAFETY: The line is NUL-terminated and argc is writable.
        let argv = unsafe { CommandLineToArgvW(line.as_ptr(), &mut argc) };
        assert!(!argv.is_null());
        // SAFETY: The returned allocation holds argc pointers to terminated strings.
        let actual = unsafe {
            let result = std::slice::from_raw_parts(argv, argc as usize)
                .iter()
                .map(|item| {
                    let length = (0..).take_while(|&index| *item.add(index) != 0).count();
                    OsString::from_wide(std::slice::from_raw_parts(*item, length))
                })
                .collect::<Vec<_>>();
            LocalFree(argv.cast());
            result
        };
        assert_eq!(
            actual,
            [image.as_os_str().to_owned()]
                .into_iter()
                .chain(args)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn windows_spawn_rejects_nul_before_creation() {
        let image = Path::new(r"C:\fixture.exe");
        let directory = Path::new(r"C:\fixture");
        for (image, directory, args) in [
            (Path::new("C:\\fixture\0.exe"), directory, vec![]),
            (image, Path::new("C:\\fixture\0"), vec![]),
            (image, directory, vec![OsString::from("a\0b")]),
        ] {
            assert!(
                matches!(PreparedSpawn::new(image, &args, directory, LaunchEnvironment::from_source([]).unwrap()), Err(error) if error.kind() == io::ErrorKind::InvalidInput)
            );
        }
        for pair in [("TEMP", "a\0b"), ("TEMP\0", "a")] {
            assert!(
                matches!(LaunchEnvironment::from_source([(pair.0.into(), pair.1.into())]), Err(error) if error.kind() == io::ErrorKind::InvalidInput)
            );
        }
    }

    #[test]
    fn windows_spawn_allowlist_encodes_a_sorted_double_terminated_block() {
        let environment = LaunchEnvironment::from_source(
            [
                ("TEMP", "old"),
                ("SystemDrive", "C:"),
                ("appdata", "å"),
                ("temp", "new"),
                (SECRET, "value"),
                ("PATH", "unlisted"),
            ]
            .map(|(name, value)| (name.into(), value.into())),
        )
        .unwrap();
        assert_eq!(
            environment.entries(),
            &[
                ("appdata".into(), "å".into()),
                ("SystemDrive".into(), "C:".into()),
                ("temp".into(), "new".into())
            ]
        );
        assert_eq!(
            environment.block,
            "appdata=å\0SystemDrive=C:\0temp=new\0\0"
                .encode_utf16()
                .collect::<Vec<_>>()
        );
        assert_eq!(LaunchEnvironment::from_source([]).unwrap().block, [0, 0]);
    }

    #[test]
    fn windows_spawn_requires_exactly_the_prepared_pipe_pair() {
        let pipe = PreparedDevToolsPipe::new().unwrap();
        let enabled = OsString::from("--remote-debugging-pipe");
        let pair = pipe.handle_argument();
        assert!(pipe.matches_arguments(&[enabled.clone(), pair.clone()]));
        assert!(!pipe.matches_arguments(std::slice::from_ref(&enabled)));
        assert!(!pipe.matches_arguments(&[enabled.clone(), pair.clone(), pair.clone()]));
        let mut alias = "/REMOTE-DEBUGGING-IO-PIPES="
            .encode_utf16()
            .collect::<Vec<_>>();
        alias.push(0xd800);
        assert!(!pipe.matches_arguments(&[enabled, pair, OsString::from_wide(&alias)]));
    }

    #[test]
    #[ignore = "subprocess entry point"]
    fn windows_spawn_child_fixture() {
        use std::io::Write;
        let args: Vec<_> = std::env::args_os().collect();
        if args.contains(&OsString::from("inspect-child")) {
            let directory = std::env::current_dir().unwrap();
            assert_eq!(directory.file_name().unwrap(), CHILD);
            assert!(std::env::var_os(SECRET).is_none());
            assert!(std::env::var_os("CK_UNLISTED_TEST_VARIABLE").is_none());
            let response = args
                .iter()
                .filter_map(|arg| arg.to_str())
                .find_map(|arg| arg.strip_prefix("--remote-debugging-io-pipes="))
                .unwrap();
            let (_, output) = response.split_once(',').unwrap();
            let output = output.parse::<u32>().unwrap() as usize as HANDLE;
            // SAFETY: The command line carries the fixture's inherited pipe.
            let mut response = unsafe { File::from_raw_handle(output) };
            response.write_all(CHILD.as_bytes()).unwrap();
        } else {
            // Ignore all I/O: parent-death containment is independent of pipe EOF.
            thread::sleep(Duration::from_secs(60));
        }
    }

    struct Fixture {
        root: std::path::PathBuf,
        image: std::path::PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
            let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!("ck-spawn-{}-{seq}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            std::fs::create_dir(root.join(CHILD)).unwrap();
            let image = root.join("test child.exe");
            std::fs::copy(std::env::current_exe().unwrap(), &image).unwrap();
            Self { root, image }
        }

        fn prepared(
            &self,
            extra: impl IntoIterator<Item = OsString>,
        ) -> (PreparedSpawn, PreparedDevToolsPipe) {
            let pipe = PreparedDevToolsPipe::new().unwrap();
            let args = [
                "--ignored",
                "--exact",
                FIXTURE,
                "--",
                "--remote-debugging-pipe",
            ]
            .map(OsString::from)
            .into_iter()
            .chain([pipe.handle_argument()])
            .chain(extra)
            .collect::<Vec<_>>();
            let environment = LaunchEnvironment::from_source(std::env::vars_os().chain([
                (SECRET.into(), "secret".into()),
                ("CK_UNLISTED_TEST_VARIABLE".into(), "parent".into()),
            ]))
            .unwrap();
            let spawn = PreparedSpawn::new(&self.image, &args, &self.root.join(CHILD), environment)
                .unwrap();
            (spawn, pipe)
        }

        fn command(&self) -> Command {
            use std::os::windows::process::CommandExt;
            let mut command = Command::new(&self.image);
            command
                .args(["--ignored", "--exact", FIXTURE])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
            command
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn duplicate(process: HANDLE, handle: HANDLE) -> io::Result<OwnedHandle> {
        let mut copy = null_mut();
        // SAFETY: The two process references are live. Windows validates the
        // handle number in the source process before creating a live copy.
        unsafe {
            bool_result(DuplicateHandle(
                process,
                handle,
                GetCurrentProcess(),
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ))?;
            Ok(OwnedHandle::from_raw_handle(copy))
        }
    }

    fn pipe_handle_numbers(pipe: &PreparedDevToolsPipe) -> [usize; 2] {
        let arg = pipe.handle_argument();
        let (_, numbers) = arg.to_str().unwrap().split_once('=').unwrap();
        let (input, output) = numbers.split_once(',').unwrap();
        [input.parse().unwrap(), output.parse().unwrap()]
    }

    #[test]
    fn windows_spawn_job_is_attached_before_resume_and_selects_two_handles() {
        let f = Fixture::new();
        let (spawn, pipe) = f.prepared(["inspect-child".into()]);
        let ends = pipe_handle_numbers(&pipe);
        let sentinel = File::open(&f.image).unwrap();
        // SAFETY: The fixture owns this previously non-inheritable handle.
        // Synchronize its short inheritable interval with the other spawn tests.
        let attempt = NonZeroUsize::new(57).unwrap();
        struct ClearInherit<'a>(&'a File);
        impl Drop for ClearInherit<'_> {
            fn drop(&mut self) {
                // SAFETY: The guard borrows the live sentinel.
                unsafe { SetHandleInformation(self.0.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) };
            }
        }
        let (mut child, _, mut response) = spawn
            .spawn_inner(pipe, attempt, Job::new, || {
                let reset = ClearInherit(&sentinel);
                unsafe {
                    bool_result(SetHandleInformation(
                        sentinel.as_raw_handle(),
                        HANDLE_FLAG_INHERIT,
                        HANDLE_FLAG_INHERIT,
                    ))
                    .unwrap();
                }
                reset
            })
            .unwrap();
        // SAFETY: Both handles are live and member is writable.
        let mut member = 0;
        unsafe {
            bool_result(IsProcessInJob(
                child.process.raw_handle(),
                child.job.handle.as_raw_handle(),
                &mut member,
            ))
            .unwrap();
        }
        if member == 0 {
            // SAFETY: This handle belongs to the test-owned process. Reap the
            // fixture even if a regression left it outside the containing job.
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(
                    child.process.raw_handle(),
                    1,
                )
            };
            let _ = child.wait(WAIT_MS);
        }
        assert_eq!(member, 1, "child is not in this attempt's job at creation");
        assert_eq!(child.active_processes().unwrap(), 1);
        assert_eq!(
            child.next_job_message(WAIT_MS).unwrap(),
            Some(JOB_OBJECT_MSG_NEW_PROCESS)
        );
        for end in ends {
            assert!(duplicate(child.process.raw_handle(), end as HANDLE).is_ok());
        }
        assert!(
            duplicate(child.process.raw_handle(), sentinel.as_raw_handle()).is_err(),
            "unrelated inheritable sentinel reached the child"
        );
        // The initial thread is barred, not just slow to write the response.
        assert_eq!(child.wait(0).unwrap(), None);
        assert_eq!(
            response.try_read(&mut [0]).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        child.resume().unwrap();
        assert_eq!(child.wait(WAIT_MS).unwrap(), Some(0));
        let mut marker = [0; CHILD.len()];
        assert_eq!(response.try_read(&mut marker).unwrap(), marker.len());
        assert_eq!(marker, CHILD.as_bytes());
    }

    #[test]
    fn windows_spawn_wrapper_excludes_the_inheritance_window_without_waiting_for_exit() {
        use std::sync::mpsc;
        use std::sync::mpsc::RecvTimeoutError;
        struct WrappedChild(Child);
        impl Drop for WrappedChild {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
        let f = Fixture::new();
        let (spawn, pipe) = f.prepared([]);
        let ends = pipe_handle_numbers(&pipe);
        let (enter_tx, enter_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (wrapped_tx, wrapped_rx) = mpsc::channel();
        let (started_tx, started_rx) = mpsc::channel();
        let budget = Duration::from_millis(u64::from(WAIT_MS));
        thread::scope(|scope| {
            let spawning = scope.spawn(move || {
                spawn.spawn_inner(pipe, NonZeroUsize::MIN, Job::new, || {
                    enter_tx.send(()).unwrap();
                    release_rx.recv_timeout(budget).unwrap();
                })
            });
            enter_rx.recv_timeout(budget).unwrap();
            let mut command = f.command();
            scope.spawn(move || {
                started_tx.send(()).unwrap();
                wrapped_tx
                    .send(WrappedChild(spawn_command(&mut command).unwrap()))
                    .ok();
            });
            started_rx.recv_timeout(budget).unwrap();
            let early = wrapped_rx.recv_timeout(Duration::from_secs(2));
            release_tx.send(()).unwrap();
            let first = spawning.join().unwrap().unwrap();
            let mut wrapped = match early {
                Ok(child) => {
                    let leaks =
                        ends.map(|end| duplicate(child.0.as_raw_handle(), end as HANDLE).is_ok());
                    panic!("wrapped child started inside the inheritable window (leaked ends: {leaks:?})");
                }
                Err(RecvTimeoutError::Timeout) => wrapped_rx.recv_timeout(budget).unwrap(),
                Err(error) => panic!("wrapped child spawn failed: {error}"),
            };
            for end in ends {
                assert!(duplicate(wrapped.0.as_raw_handle(), end as HANDLE).is_err());
            }
            let (next, pipe) = f.prepared([]);
            let second = next.spawn(pipe, NonZeroUsize::new(2).unwrap()).unwrap();
            assert!(
                wrapped.0.try_wait().unwrap().is_none(),
                "wrapped child already exited before the second launch"
            );
            drop((first, second));
        });
    }

    #[test]
    fn windows_spawn_refuses_when_job_creation_is_unavailable() {
        let f = Fixture::new();
        let (spawn, pipe) = f.prepared([]);
        let result = spawn.spawn_inner(
            pipe,
            NonZeroUsize::MIN,
            |_| Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)),
            || panic!("creation must not run without a job"),
        );
        assert!(matches!(result, Err(SpawnError::JobUnavailable(_))));
    }

    #[test]
    fn windows_spawn_last_job_handle_kills_a_member_that_ignores_eof() {
        let f = Fixture::new();
        let (spawn, pipe) = f.prepared([]);
        let (mut child, command, response) = spawn.spawn(pipe, NonZeroUsize::MIN).unwrap();
        child.resume().unwrap();
        // SAFETY: The pseudo-handle identifies this process. Duplicate only the
        // test-owned root process handle, never the job handle.
        let witness =
            duplicate(unsafe { GetCurrentProcess() }, child.process.raw_handle()).unwrap();
        drop((command, response));
        assert_eq!(child.wait(100).unwrap(), None, "child exited on pipe EOF");
        drop(child);
        // SAFETY: The witness is still live and no job handle remains.
        let status = unsafe { WaitForSingleObject(witness.as_raw_handle(), WAIT_MS) };
        if status != WAIT_OBJECT_0 {
            // SAFETY: Only the test fixture can be reached through this handle.
            unsafe {
                windows_sys::Win32::System::Threading::TerminateProcess(witness.as_raw_handle(), 1)
            };
        }
        assert_eq!(
            status, WAIT_OBJECT_0,
            "the fixture outlived the last job handle"
        );
    }
}
