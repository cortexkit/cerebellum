#![cfg(all(windows, feature = "spawn-test-fixtures"))]

use std::ffi::OsString;
use std::fs::{self, File};
use std::io;
use std::num::NonZeroUsize;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use cerebellum_windows::{LaunchEnvironment, PreparedDevToolsPipe, PreparedSpawn};
use windows_sys::Win32::Foundation::{
    CompareObjectHandles, DuplicateHandle, SetHandleInformation, DUPLICATE_SAME_ACCESS, HANDLE,
    HANDLE_FLAG_INHERIT, WAIT_OBJECT_0,
};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::SystemServices::JOB_OBJECT_MSG_NEW_PROCESS;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_DUP_HANDLE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};

#[path = "support/spawn_token_probe.rs"]
mod spawn_token_probe;

const WAIT_MS: u32 = 20_000;
const MARKER: &str = "s6a-child-marker";
// Only this integration executable holds the sentinel. Prevent its inheritable
// interval from reaching another test's child if the runner executes them concurrently.
static SERIAL: Mutex<()> = Mutex::new(());

struct Fixture {
    root: PathBuf,
    image: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ck-gui-spawn-{}-{seq}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let image = root.join("test child.exe");
        let fixture = Self { root, image };
        fs::create_dir(fixture.root.join(MARKER)).unwrap();
        fs::copy(
            env!("CARGO_BIN_EXE_ckdev-windows-spawn-child"),
            &fixture.image,
        )
        .unwrap();
        fixture
    }

    fn prepared(&self, probe: Option<&str>) -> (PreparedSpawn, PreparedDevToolsPipe) {
        let pipe = PreparedDevToolsPipe::new().unwrap();
        let mut args = vec![
            OsString::from("--remote-debugging-pipe"),
            pipe.handle_argument(),
        ];
        if let Some(probe) = probe {
            args.push(probe.into());
        }
        let environment = LaunchEnvironment::from_source(std::env::vars_os().chain([
            ("CK_SPAWN_TEST_SECRET".into(), "secret".into()),
            ("CK_UNLISTED_TEST_VARIABLE".into(), "parent".into()),
        ]))
        .unwrap();
        let spawn =
            PreparedSpawn::new(&self.image, &args, &self.root.join(MARKER), environment).unwrap();
        (spawn, pipe)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn test_process_handle(pid: u32, access: u32) -> OwnedHandle {
    // SAFETY: The caller still owns the returned spawn object, which holds the
    // process reference and prevents this PID from being reused.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    assert!(
        !handle.is_null(),
        "open fixture: {}",
        io::Error::last_os_error()
    );
    // SAFETY: OpenProcess transferred unique ownership of its non-null handle.
    unsafe { OwnedHandle::from_raw_handle(handle) }
}

fn duplicate(process: HANDLE, handle: HANDLE) -> io::Result<OwnedHandle> {
    let mut copy = null_mut();
    // SAFETY: The process references are live; Windows validates handle numbers
    // in the source process before creating a live copy.
    unsafe {
        if DuplicateHandle(
            process,
            handle,
            GetCurrentProcess(),
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedHandle::from_raw_handle(copy))
    }
}

fn inherited(process: &OwnedHandle, number: HANDLE, parent: &impl AsRawHandle) -> bool {
    duplicate(process.as_raw_handle(), number).is_ok_and(|child| {
        // SAFETY: Both handles are live. Equal numbers do not establish that
        // the two processes refer to the same object.
        unsafe { CompareObjectHandles(child.as_raw_handle(), parent.as_raw_handle()) != 0 }
    })
}

fn reap_failed_fixture(process: &OwnedHandle) {
    // SAFETY: Only the test-owned fixture is reachable through this handle.
    unsafe {
        TerminateProcess(process.as_raw_handle(), 1);
        WaitForSingleObject(process.as_raw_handle(), WAIT_MS);
    }
}

#[test]
fn windows_spawn_job_is_attached_before_resume_and_selects_two_handles() {
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let f = Fixture::new();
    let (spawn, pipe) = f.prepared(Some("inspect-child"));
    let pair = pipe.handle_argument();
    let (_, numbers) = pair.to_str().unwrap().split_once('=').unwrap();
    let (input, output) = numbers.split_once(',').unwrap();
    let ends = [input, output].map(|number| number.parse::<usize>().unwrap() as HANDLE);
    // SAFETY: This pseudo-handle identifies the parent, whose pipe ends are
    // still live. Each witness is made non-inheritable by DuplicateHandle.
    let parent = unsafe { GetCurrentProcess() };
    let originals = ends.map(|end| duplicate(parent, end).unwrap());
    let sentinel = File::open(&f.image).unwrap();
    // SAFETY: The fixture owns this live handle. Only this test executable
    // can inherit it, and the serial guard excludes its other spawn test.
    let marked = unsafe {
        SetHandleInformation(
            sentinel.as_raw_handle(),
            HANDLE_FLAG_INHERIT,
            HANDLE_FLAG_INHERIT,
        )
    };
    assert_ne!(
        marked,
        0,
        "mark inheritable sentinel: {}",
        io::Error::last_os_error()
    );
    let spawned = spawn.spawn(pipe, NonZeroUsize::new(57).unwrap());
    // SAFETY: This test still owns the sentinel; clear its inheritance bit
    // before releasing the serial guard, regardless of the spawn result.
    let cleared = unsafe { SetHandleInformation(sentinel.as_raw_handle(), HANDLE_FLAG_INHERIT, 0) };
    assert_ne!(
        cleared,
        0,
        "clear inheritable sentinel: {}",
        io::Error::last_os_error()
    );
    let (mut child, _, mut response) = spawned.unwrap();
    let witness = test_process_handle(
        child.pid(),
        PROCESS_DUP_HANDLE | PROCESS_TERMINATE | SYNCHRONIZE,
    );
    let active = child.active_processes().unwrap();
    if active == 0 {
        reap_failed_fixture(&witness);
    }
    // This is a new unnamed job. Before resume its only possible member is
    // the freshly created root, which cannot have created descendants yet.
    assert_eq!(active, 1, "child is not in this attempt's job at creation");
    assert_eq!(
        child.next_job_message(WAIT_MS).unwrap(),
        Some(JOB_OBJECT_MSG_NEW_PROCESS)
    );
    for (end, original) in ends.into_iter().zip(&originals) {
        assert!(inherited(&witness, end, original));
    }
    assert!(
        !inherited(&witness, sentinel.as_raw_handle(), &sentinel),
        "unrelated inheritable sentinel reached the child"
    );
    drop(originals);
    assert_eq!(child.wait(0).unwrap(), None);
    assert_eq!(
        response.try_read(&mut [0]).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    child.resume().unwrap();
    assert_eq!(child.wait(WAIT_MS).unwrap(), Some(0));
    let mut marker = [0; MARKER.len()];
    assert_eq!(response.try_read(&mut marker).unwrap(), marker.len());
    assert_eq!(marker, MARKER.as_bytes());
}

#[test]
fn windows_spawn_last_job_handle_kills_a_member_that_ignores_eof() {
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let f = Fixture::new();
    let (spawn, pipe) = f.prepared(None);
    let (mut child, command, response) = spawn.spawn(pipe, NonZeroUsize::MIN).unwrap();
    child.resume().unwrap();
    // Hold a process handle for the observation, never a job handle.
    let witness = test_process_handle(child.pid(), SYNCHRONIZE | PROCESS_TERMINATE);
    drop((command, response));
    assert_eq!(child.wait(100).unwrap(), None, "child exited on pipe EOF");
    drop(child);
    // SAFETY: The process witness is live, and no job handle remains.
    let status = unsafe { WaitForSingleObject(witness.as_raw_handle(), WAIT_MS) };
    if status != WAIT_OBJECT_0 {
        reap_failed_fixture(&witness);
    }
    assert_eq!(
        status, WAIT_OBJECT_0,
        "the fixture outlived the last job handle"
    );
}

#[test]
// This proves only that a child spawned with the browser token can open its
// own token with full access, which Chrome's sandbox setup needs. It does not
// start Chrome or read a renderer's integrity level.
fn windows_spawned_child_can_open_its_own_token_with_full_access() {
    let _serial = SERIAL.lock().unwrap_or_else(|error| error.into_inner());
    let f = Fixture::new();
    let (spawn, pipe) = f.prepared(Some("probe-broker-token"));
    let (mut child, _command, mut response) = spawn.spawn(pipe, NonZeroUsize::MIN).unwrap();
    let user_sid = cerebellum_windows::current_process_token_user_sid().unwrap();
    // SAFETY: This pseudo-handle identifies the test parent.
    let parent = unsafe { GetCurrentProcess() };
    let witness = test_process_handle(child.pid(), PROCESS_QUERY_LIMITED_INFORMATION);
    eprintln!(
        "parent token: {}",
        spawn_token_probe::describe(parent, &user_sid)
    );
    eprintln!(
        "child token observed by parent: {}",
        spawn_token_probe::describe(witness.as_raw_handle(), &user_sid)
    );
    if std::env::var_os("CK_WINDOWS_BROWSER_CHROME").is_some() {
        assert!(
            cerebellum_windows::current_process_token_facts()
                .unwrap()
                .elevated
        );
        assert_eq!(
            child.token_integrity_and_administrators().unwrap(),
            (0x2000, false)
        );
        assert_eq!(child.process().token_user_sid().unwrap(), user_sid);
    }
    child.resume().unwrap();
    assert_eq!(child.wait(WAIT_MS).unwrap(), Some(0));
    let mut bytes = [0; 2048];
    let len = response
        .try_read(&mut bytes)
        .expect("read the broker token probe result");
    let report = String::from_utf8_lossy(&bytes[..len]);
    let (status, detail) = report
        .split_once('\n')
        .unwrap_or((&report, "no token details"));
    eprintln!("child token observed from inside child: {detail}");
    assert_eq!(status, "OpenProcessToken(TOKEN_ALL_ACCESS): ok");
}
