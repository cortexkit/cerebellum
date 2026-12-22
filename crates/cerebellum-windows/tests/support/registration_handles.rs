use cerebellum_windows::{suspended_process, RetainedProcessHandle, SuspendedProcess};
use std::io;
use std::mem::size_of;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use subc_protocol::session::AppLaunchSuspendedReply;
use windows_sys::Wdk::System::Threading::{NtQueryInformationThread, ThreadSuspendCount};
use windows_sys::Win32::Foundation::{
    CompareObjectHandles, DuplicateHandle, DUPLICATE_SAME_ACCESS, ERROR_INVALID_HANDLE, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessIdOfThread, OpenThread, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, THREAD_QUERY_INFORMATION,
    THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
};

const PROCESS_RIGHTS: u32 =
    PROCESS_QUERY_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE | PROCESS_TERMINATE;
const THREAD_RIGHTS: u32 = THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION;
// Current Windows adds THREAD_RESUME to the granted mask when it copies a
// thread handle with THREAD_SUSPEND_RESUME. Never request that extra bit.
const THREAD_RESUME: u32 = 0x1000;
pub(super) const WAIT_MS: u32 = 15_000;

pub(super) struct Target {
    // Keep the original creation handle, including termination authority, on
    // the test supervisor. Its drop cleans up even if the client panics.
    child: SuspendedProcess,
    thread: OwnedHandle,
}

impl Target {
    pub(super) fn new(image: &Path) -> Self {
        let mut child = None;
        suspended_process(image, &mut child).expect("create only the suspended fixture image");
        let child = child.unwrap();
        let thread = initial_thread(child.process().pid());
        Self { child, thread }
    }

    pub(super) fn process(&self) -> &RetainedProcessHandle {
        self.child.process()
    }

    pub(super) fn assert_never_resumed(&self) {
        assert!(!self.process().wait_for_exit_signal(0).unwrap());
        let mut count = 0u32;
        // SAFETY: The fixture still owns the thread; the result buffer is a ULONG.
        let status = unsafe {
            NtQueryInformationThread(
                self.thread.as_raw_handle(),
                ThreadSuspendCount,
                (&mut count as *mut u32).cast(),
                size_of::<u32>() as u32,
                null_mut(),
            )
        };
        assert_eq!(status, 0, "query the initial thread's suspend count");
        assert_eq!(count, 1, "the fixture's initial thread was not resumed");
    }

    pub(super) fn reap(&self) {
        self.process().terminate().unwrap();
        assert!(self.process().wait_for_exit_signal(WAIT_MS).unwrap());
    }

    pub(super) fn transfer(
        &self,
        receiver: BorrowedHandle<'_>,
        thread_owner: &Self,
        process_inheritable: bool,
        thread_inheritable: bool,
    ) -> AppLaunchSuspendedReply {
        // SAFETY: The receiver belongs to the test and both sources are kept
        // alive by the original owners. The copies are for this registration only.
        let current = unsafe { GetCurrentProcess() };
        let copy = |source: BorrowedHandle<'_>, rights, inherit| {
            duplicate(
                current,
                source.as_raw_handle(),
                receiver.as_raw_handle(),
                rights,
                inherit,
                0,
            )
            .expect("duplicate the owned fixture handle to the registration client")
                as usize as u64
        };
        AppLaunchSuspendedReply {
            launch_id: "owned-fixture".into(),
            pid: self.process().pid(),
            creation_time: self.process().lifetime_ticks().unwrap().0,
            process_handle: copy(
                self.process().as_handle(),
                PROCESS_RIGHTS,
                process_inheritable,
            ),
            thread_handle: copy(
                thread_owner.thread.as_handle(),
                THREAD_RIGHTS,
                thread_inheritable,
            ),
        }
    }

    pub(super) fn assert_remote_pair(
        &self,
        receiver: BorrowedHandle<'_>,
        thread_owner: &Self,
        reply: &AppLaunchSuspendedReply,
    ) {
        for (remote, original, rights, implied) in [
            (
                reply.process_handle,
                self.process().as_handle(),
                PROCESS_RIGHTS,
                0,
            ),
            (
                reply.thread_handle,
                thread_owner.thread.as_handle(),
                THREAD_RIGHTS,
                THREAD_RESUME,
            ),
        ] {
            let copy = copy_back(receiver, remote).expect("the transferred handle is still live");
            // SAFETY: Both are live references. A recycled handle number alone
            // would not establish that it still refers to the same object.
            assert_ne!(
                unsafe { CompareObjectHandles(copy.as_raw_handle(), original.as_raw_handle()) },
                0
            );
            assert_eq!(granted_access(copy.as_handle()) & !implied, rights);
        }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if matches!(self.process().wait_for_exit_signal(0), Ok(false)) {
            let _ = self.process().terminate();
            let _ = self.process().wait_for_exit_signal(WAIT_MS);
        }
    }
}

pub(super) fn assert_pair_closed(receiver: BorrowedHandle<'_>, reply: &AppLaunchSuspendedReply) {
    for (name, remote) in [
        ("process", reply.process_handle),
        ("thread", reply.thread_handle),
    ] {
        assert_eq!(
            copy_back(receiver, remote)
                .expect_err("remote copy still open")
                .raw_os_error(),
            Some(ERROR_INVALID_HANDLE as i32),
            "the live registration client released the {name} handle"
        );
    }
}

fn initial_thread(pid: u32) -> OwnedHandle {
    // SAFETY: The snapshot return is either the failure sentinel or a newly
    // owned handle. The suspended child remains alive while enumerating it.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    assert_ne!(snapshot, INVALID_HANDLE_VALUE, "snapshot fixture threads");
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: The snapshot and the correctly sized output buffer are live.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    let mut thread = None;
    while found != 0 {
        if entry.th32OwnerProcessID == pid {
            assert!(
                thread.replace(entry.th32ThreadID).is_none(),
                "one initial thread"
            );
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: Same live snapshot and buffer as for the first entry.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let tid = thread.expect("find the suspended fixture's initial thread");
    // SAFETY: The owned fixture cannot release its initial thread or recycle
    // its ID while it is suspended. Verify ownership again on the opened handle.
    let handle = unsafe { OpenThread(THREAD_RIGHTS | THREAD_QUERY_INFORMATION, 0, tid) };
    assert!(
        !handle.is_null(),
        "open the fixture thread: {}",
        io::Error::last_os_error()
    );
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    assert_eq!(unsafe { GetProcessIdOfThread(handle.as_raw_handle()) }, pid);
    handle
}

fn duplicate(
    source_process: HANDLE,
    source: HANDLE,
    receiver: HANDLE,
    rights: u32,
    inherit: bool,
    options: u32,
) -> io::Result<HANDLE> {
    let mut result = null_mut();
    // SAFETY: Callers hold both processes (or use the current-process pseudo
    // handle). Windows validates the source against its own handle table.
    if unsafe {
        DuplicateHandle(
            source_process,
            source,
            receiver,
            &mut result,
            rights,
            inherit.into(),
            options,
        )
    } == 0
    {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn copy_back(receiver: BorrowedHandle<'_>, remote: u64) -> io::Result<OwnedHandle> {
    let copy = duplicate(
        receiver.as_raw_handle(),
        remote as usize as HANDLE,
        unsafe { GetCurrentProcess() },
        0,
        false,
        DUPLICATE_SAME_ACCESS,
    )?;
    // SAFETY: A successful duplicate back to this process is freshly owned.
    Ok(unsafe { OwnedHandle::from_raw_handle(copy) })
}

fn granted_access(handle: BorrowedHandle<'_>) -> u32 {
    #[repr(C)]
    struct ObjectBasicInformation {
        attributes: u32,
        granted_access: u32,
        handle_count: u32,
        pointer_count: u32,
        reserved: [u32; 10],
    }
    #[link(name = "ntdll")]
    extern "system" {
        fn NtQueryObject(
            handle: HANDLE,
            class: u32,
            buffer: *mut ObjectBasicInformation,
            length: u32,
            returned: *mut u32,
        ) -> i32;
    }
    let mut result = std::mem::MaybeUninit::<ObjectBasicInformation>::uninit();
    // SAFETY: The live handle and a writable PUBLIC_OBJECT_BASIC_INFORMATION
    // buffer are valid for ObjectBasicInformation (class 0) on both architectures.
    let status = unsafe {
        NtQueryObject(
            handle.as_raw_handle(),
            0,
            result.as_mut_ptr(),
            size_of::<ObjectBasicInformation>() as u32,
            null_mut(),
        )
    };
    assert_eq!(status, 0, "read the duplicated handle's granted access");
    // SAFETY: STATUS_SUCCESS initialized the object information structure.
    unsafe { result.assume_init() }.granted_access
}
