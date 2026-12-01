//! Windows process creation and explicit browser launch inputs.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::mem::{size_of, size_of_val};
use std::num::NonZeroUsize;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, ERROR_NOT_SUPPORTED,
    HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, IsProcessInJob, JobObjectAssociateCompletionPortInformation,
    JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
    JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
    TerminateJobObject, JOBOBJECT_ASSOCIATE_COMPLETION_PORT,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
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
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

use crate::{DevToolsPipeReader, OverlappedPipe, PreparedDevToolsPipe, RetainedProcessHandle};

pub use windows_sys::Win32::System::Threading::{
    PROCESS_CREATE_THREAD, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, PROCESS_VM_READ, PROCESS_VM_WRITE,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SYNCHRONIZE, THREAD_TERMINATE,
};

#[cfg(feature = "spawn-test-fixtures")]
pub mod access_probe;
mod security;

/// Open a new process handle with the requested Win32 access mask.
pub fn open_process_with_access(
    pid: u32,
    access: u32,
) -> Result<RetainedProcessHandle, crate::ProcessHandleError> {
    crate::windows::open_process_handle_with_access(pid, access).map_err(Into::into)
}

impl RetainedProcessHandle {
    /// Read the token's integrity level identifier and enabled Administrators bit.
    pub fn token_integrity_and_administrators(&self) -> io::Result<(u32, bool)> {
        token::process_readings(self.raw_handle())
    }
}

static SPAWN_LOCK: Mutex<()> = Mutex::new(());
// From winnt.h; windows-sys does not expose the job message constants.
const JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO: u32 = 4;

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
    security: Option<(String, String)>,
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
            security: None,
            environment,
        })
    }

    pub fn command_line(&self) -> &[u16] {
        &self.command_line
    }

    #[cfg(feature = "spawn-test-fixtures")]
    pub fn working_directory(&self) -> OsString {
        OsString::from_wide(&self.directory[..self.directory.len() - 1])
    }

    /// Apply caller-supplied security descriptor text to the process and thread.
    pub fn with_security(mut self, process: String, thread: String) -> Self {
        self.security = Some((process, thread));
        self
    }

    pub fn spawn(
        self,
        pipe: PreparedDevToolsPipe,
        attempt: NonZeroUsize,
    ) -> Result<(DevToolsProcess, OverlappedPipe, DevToolsPipeReader), SpawnError> {
        self.spawn_inner(pipe, attempt, Job::new, || {})
    }

    fn spawn_inner<G>(
        self,
        pipe: PreparedDevToolsPipe,
        attempt: NonZeroUsize,
        create_job: impl FnOnce(NonZeroUsize) -> io::Result<Job>,
        after_inheritable: impl FnOnce() -> G,
    ) -> Result<(DevToolsProcess, OverlappedPipe, DevToolsPipeReader), SpawnError> {
        if !pipe.matches_arguments(&self.arguments) {
            return Err(SpawnError::Create(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected one DevTools pipe switch and its prepared handle pair",
            )));
        }
        let job = create_job(attempt).map_err(SpawnError::JobUnavailable)?;
        let token = token::browser_token().map_err(SpawnError::Create)?;
        let security = self
            .security
            .map(|(process, thread)| {
                Ok::<_, io::Error>((
                    security::Descriptor::new(&process)?,
                    security::Descriptor::new(&thread)?,
                ))
            })
            .transpose()
            .map_err(SpawnError::Create)?;
        let mut command_line = self.command_line;
        command_line.push(0);
        // The pipe transfers ownership of the child ends into this closure.
        // Their destructor runs on every exit, before the mutex is released.
        let process_security = security.as_ref();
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
            let security_attrs = process_security.map(|(process, thread)| {
                (
                    process.non_inheritable_attributes(),
                    thread.non_inheritable_attributes(),
                )
            });
            let (process_attrs, thread_attrs) = security_attrs
                .as_ref()
                .map_or((null(), null()), |(process, thread)| (process, thread));
            let flags = CREATE_SUSPENDED
                | EXTENDED_STARTUPINFO_PRESENT
                | CREATE_UNICODE_ENVIRONMENT
                | CREATE_NO_WINDOW;
            // SAFETY: The image and directory are terminated, the command line
            // can be modified, and the environment has its double terminator.
            // The descriptors, attribute arrays, token and inheritable handles
            // are all live. Neither returned handle is inheritable.
            unsafe {
                let ok = match &token {
                    Some(token) => CreateProcessAsUserW(
                        token.as_raw_handle(),
                        self.image.as_ptr(),
                        command_line.as_mut_ptr(),
                        process_attrs,
                        thread_attrs,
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
                        process_attrs,
                        thread_attrs,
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

/// Read argv through Windows' parser. `line` does not include a terminator.
pub fn read_command_line_arguments(line: &[u16]) -> io::Result<Vec<OsString>> {
    if line.is_empty() || line.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let terminated: Vec<_> = line.iter().copied().chain([0]).collect();
    let mut argc = 0;
    // SAFETY: The input is terminated and argc is a writable output.
    let argv = unsafe { CommandLineToArgvW(terminated.as_ptr(), &mut argc) };
    if argv.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: Windows returned argc pointers to terminated strings in one
    // allocation, freed with LocalFree after copying the strings.
    let arguments = unsafe {
        let arguments = std::slice::from_raw_parts(argv, argc as usize)
            .iter()
            .map(|&item| {
                let length = (0..).take_while(|&index| *item.add(index) != 0).count();
                OsString::from_wide(std::slice::from_raw_parts(item, length))
            })
            .collect();
        LocalFree(argv.cast());
        arguments
    };
    Ok(arguments)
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

    #[cfg(feature = "spawn-test-fixtures")]
    pub fn barred_primary_thread_id(&self) -> io::Result<u32> {
        let thread = self.thread.as_ref().ok_or(io::ErrorKind::InvalidInput)?;
        // SAFETY: The retained initial thread handle is live until resume.
        let id =
            unsafe { windows_sys::Win32::System::Threading::GetThreadId(thread.as_raw_handle()) };
        if id == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(id)
        }
    }

    /// Read the root token's integrity RID and whether Administrators is enabled.
    pub fn token_integrity_and_administrators(&self) -> io::Result<(u32, bool)> {
        self.process.token_integrity_and_administrators()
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
        Ok(self.job_accounting()?.ActiveProcesses)
    }

    /// Read the number of processes ever associated with this job.
    pub fn total_processes(&self) -> io::Result<u32> {
        Ok(self.job_accounting()?.TotalProcesses)
    }

    fn job_accounting(&self) -> io::Result<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION> {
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
        Ok(accounting)
    }

    /// Take a PID snapshot through the retained job handle.
    pub fn job_process_ids(&self) -> io::Result<Vec<u32>> {
        const HEADER: usize = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
        let mut capacity = 32;
        for _ in 0..8 {
            let bytes = HEADER + capacity * size_of::<usize>();
            let mut storage = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
            let info = storage
                .as_mut_ptr()
                .cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            // SAFETY: The job is live and the buffer is aligned and large enough
            // for the process-list header and `capacity` pointer-sized IDs.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.job.handle.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    info.cast(),
                    bytes.try_into().map_err(io::Error::other)?,
                    null_mut(),
                )
            };
            // SAFETY: The header is in the initialized aligned buffer, even
            // if the kernel did not fill it.
            let (assigned, listed) = unsafe {
                (
                    (*info).NumberOfAssignedProcesses as usize,
                    (*info).NumberOfProcessIdsInList as usize,
                )
            };
            if ok == 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                    return Err(error);
                }
                capacity = capacity.saturating_mul(2).max(assigned);
                continue;
            }
            if listed > capacity || assigned != listed {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let start = HEADER / size_of::<usize>();
            return storage[start..start + listed]
                .iter()
                .map(|&pid| u32::try_from(pid).map_err(io::Error::other))
                .collect();
        }
        Err(io::Error::from_raw_os_error(ERROR_MORE_DATA as i32))
    }

    /// Open waitable process handles for the job's PID snapshot and the root.
    /// The already-retained root can be duplicated even if it has left the list.
    pub fn retain_job_members(&self) -> io::Result<Vec<RetainedProcessHandle>> {
        let mut members = vec![RetainedProcessHandle::from_owned(
            self.process.as_handle().try_clone_to_owned()?,
        )];
        for pid in self.job_process_ids()? {
            if pid == self.pid {
                continue;
            }
            let handle = open_process_with_access(
                pid,
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            )
            .map_err(|error| io::Error::other(format!("open job member {pid}: {error:?}")))?;
            let mut in_job = 0;
            // SAFETY: Both handles are live and in_job is a writable BOOL.
            unsafe {
                bool_result(IsProcessInJob(
                    handle.raw_handle(),
                    self.job.handle.as_raw_handle(),
                    &mut in_job,
                ))?;
            }
            if in_job == 0 {
                return Err(io::Error::other(format!(
                    "PID {pid} no longer identifies a member of this job"
                )));
            }
            members.push(handle);
        }
        Ok(members)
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

    /// A zero-active packet for this job is a wakeup, not an accounting read.
    pub fn wait_for_job_zero_notification(&self, timeout_ms: u32) -> io::Result<bool> {
        self.next_job_message(timeout_ms)
            .map(|message| message == Some(JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO))
    }
}

#[cfg(test)]
pub(crate) use token::browser_token as test_browser_token;

#[cfg(feature = "spawn-test-fixtures")]
pub use token::current_process_token_administrators_enabled;

mod token {
    use super::{
        bool_result, io, null, null_mut, size_of, AsRawHandle, FromRawHandle, OwnedHandle, HANDLE,
    };
    use std::mem::offset_of;
    use windows_sys::Win32::Foundation::{
        ERROR_INSUFFICIENT_BUFFER, GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ,
    };
    use windows_sys::Win32::Security::{
        AddAccessAllowedAce, CreateRestrictedToken, CreateWellKnownSid, EqualSid, GetLengthSid,
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, InitializeAcl,
        SetTokenInformation, TokenDefaultDacl, TokenGroups, TokenIntegrityLevel, TokenUser,
        WinBuiltinAdministratorsSid, WinLocalSystemSid, WinMediumLabelSid, ACCESS_ALLOWED_ACE, ACL,
        ACL_REVISION, DISABLE_MAX_PRIVILEGE, PSID, SECURITY_MAX_SID_SIZE, SID_AND_ATTRIBUTES,
        TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE,
        TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
        WELL_KNOWN_SID_TYPE,
    };
    use windows_sys::Win32::System::SystemServices::{
        SECURITY_MANDATORY_MEDIUM_RID, SE_GROUP_ENABLED, SE_GROUP_INTEGRITY, SE_GROUP_LOGON_ID,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    pub(crate) fn browser_token() -> io::Result<Option<OwnedHandle>> {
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
        set_broker_default_dacl(&restricted)?;
        let (integrity, enabled) = readings(&restricted, administrators.as_ptr())?;
        if integrity != SECURITY_MANDATORY_MEDIUM_RID as u32 || enabled {
            return Err(io::Error::other(
                "restricted browser token did not reach medium integrity without Administrators",
            ));
        }
        Ok(Some(restricted))
    }

    fn set_broker_default_dacl(restricted: &OwnedHandle) -> io::Result<()> {
        // Windows uses TokenDefaultDacl for the new process's token object,
        // not the descriptor of the token passed to CreateProcessAsUserW.
        // Chromium needs to open tokens with token rights to create sandbox
        // targets. The default ACL also applies to objects other than tokens:
        // do not reuse the root's process-object access mask here.
        // An elevated default DACL can grant full access to Administrators
        // but not to the user, so it stops working after Administrators is disabled.
        let (user, bytes) = token_information(restricted, TokenUser)?;
        if bytes < size_of::<TOKEN_USER>() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut system = Sid::new(WinLocalSystemSid)?;
        with_token_groups(restricted, |groups| {
            let logon = groups.iter().find(|group| {
                group.Attributes & SE_GROUP_LOGON_ID as u32 == SE_GROUP_LOGON_ID as u32
            });
            // SAFETY: Windows initialized the user's SID and the group SIDs.
            // The buffers and System SID remain live while the ACL copies them.
            unsafe {
                let owner = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
                let system = system.as_ptr();
                let mut entries = vec![(owner, GENERIC_ALL)];
                if EqualSid(owner, system) == 0 {
                    entries.push((system, GENERIC_ALL));
                }
                // Preserve limited access for this logon session; do not
                // grant it the full access assigned to the user and System.
                if let Some(logon) = logon {
                    entries.push((logon.Sid, GENERIC_READ | GENERIC_EXECUTE));
                }
                let bytes = size_of::<ACL>()
                    + entries
                        .iter()
                        .map(|&(sid, _)| {
                            offset_of!(ACCESS_ALLOWED_ACE, SidStart) + GetLengthSid(sid) as usize
                        })
                        .sum::<usize>();
                let mut storage = vec![0_usize; bytes.div_ceil(size_of::<usize>())];
                let acl = storage.as_mut_ptr().cast();
                bool_result(InitializeAcl(acl, bytes as u32, ACL_REVISION))?;
                for (sid, rights) in entries {
                    bool_result(AddAccessAllowedAce(acl, ACL_REVISION, rights, sid))?;
                }
                let dacl = TOKEN_DEFAULT_DACL { DefaultDacl: acl };
                bool_result(SetTokenInformation(
                    restricted.as_raw_handle(),
                    TokenDefaultDacl,
                    (&dacl as *const TOKEN_DEFAULT_DACL).cast(),
                    size_of::<TOKEN_DEFAULT_DACL>() as u32,
                ))
            }
        })?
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

    #[cfg(feature = "spawn-test-fixtures")]
    pub fn current_process_token_administrators_enabled() -> io::Result<bool> {
        // GetCurrentProcess returns a live pseudo-handle for the primary token query.
        let token = open_token(unsafe { GetCurrentProcess() }, TOKEN_QUERY)?;
        administrators_enabled(&token, Sid::new(WinBuiltinAdministratorsSid)?.as_ptr())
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
        Ok((integrity, administrators_enabled(token, administrators)?))
    }

    fn administrators_enabled(token: &OwnedHandle, administrators: PSID) -> io::Result<bool> {
        with_token_groups(token, |groups| {
            groups.iter().any(|group| {
                // SAFETY: Both SID pointers refer to live SID buffers.
                group.Attributes & SE_GROUP_ENABLED as u32 != 0
                    && unsafe { EqualSid(group.Sid, administrators) != 0 }
            })
        })
    }

    fn with_token_groups<T>(
        token: &OwnedHandle,
        read: impl FnOnce(&[SID_AND_ATTRIBUTES]) -> T,
    ) -> io::Result<T> {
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
        // SAFETY: The initialized group array fits the live aligned buffer.
        let array = unsafe {
            std::slice::from_raw_parts(
                groups
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<SID_AND_ATTRIBUTES>(),
                count,
            )
        };
        Ok(read(array))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Stdio;
    use std::thread;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{
        CompareObjectHandles, DuplicateHandle, DUPLICATE_SAME_ACCESS,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, CREATE_NO_WINDOW};

    const WAIT_MS: u32 = 20_000;
    const FIXTURE: &str = "spawn::tests::windows_spawn_wrapped_child_fixture";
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
        let actual = read_command_line_arguments(spawn.command_line()).unwrap();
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
    #[ignore = "subprocess entry point for the std command with configured stdio"]
    fn windows_spawn_wrapped_child_fixture() {
        thread::sleep(Duration::from_secs(60));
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
            let image = root.join("test child.exe");
            std::fs::copy(std::env::current_exe().unwrap(), &image).unwrap();
            Self { root, image }
        }

        // These tests never resume the process created without stdio. The
        // console test executable runs only through the configured std command.
        fn prepared(&self) -> (PreparedSpawn, PreparedDevToolsPipe) {
            let pipe = PreparedDevToolsPipe::new().unwrap();
            let args = [
                OsString::from("--remote-debugging-pipe"),
                pipe.handle_argument(),
            ];
            let environment = LaunchEnvironment::from_source(std::env::vars_os()).unwrap();
            let spawn = PreparedSpawn::new(&self.image, &args, &self.root, environment).unwrap();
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
        let (spawn, pipe) = f.prepared();
        let ends = pipe_handle_numbers(&pipe);
        // SAFETY: The pseudo-handle identifies the parent process that still
        // owns the prepared pipe ends. Keep non-inheritable witnesses.
        let parent = unsafe { GetCurrentProcess() };
        let originals = ends.map(|end| duplicate(parent, end as HANDLE).unwrap());
        let inherited = |child: &Child| {
            std::array::from_fn::<_, 2, _>(|index| {
                duplicate(child.as_raw_handle(), ends[index] as HANDLE).is_ok_and(|observed| {
                    // SAFETY: Both handles are live owned references. A handle
                    // number can name an unrelated object in the new process.
                    unsafe {
                        CompareObjectHandles(
                            observed.as_raw_handle(),
                            originals[index].as_raw_handle(),
                        ) != 0
                    }
                })
            })
        };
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
                    let leaks = inherited(&child.0);
                    panic!("wrapped child started inside the inheritable window (leaked ends: {leaks:?})");
                }
                Err(RecvTimeoutError::Timeout) => wrapped_rx.recv_timeout(budget).unwrap(),
                Err(error) => panic!("wrapped child spawn failed: {error}"),
            };
            assert_eq!(inherited(&wrapped.0), [false, false]);
            let (next, pipe) = f.prepared();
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
        let (spawn, pipe) = f.prepared();
        let result = spawn.spawn_inner(
            pipe,
            NonZeroUsize::MIN,
            |_| Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32)),
            || panic!("creation must not run without a job"),
        );
        assert!(matches!(result, Err(SpawnError::JobUnavailable(_))));
    }
}
