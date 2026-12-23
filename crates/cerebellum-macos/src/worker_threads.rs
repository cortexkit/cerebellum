//! What the kernel says about the shared worker threads of another process, the
//! ones that its dispatch queues run on. It needs no permission, sends the
//! process nothing, and works while the process answers nobody.

use std::ffi::c_int;
use std::mem::{size_of, MaybeUninit};

/// `PROC_PIDWORKQUEUEINFO` from `<sys/proc_info.h>`.
const PROC_PIDWORKQUEUEINFO: c_int = 12;

/// `struct proc_workqueueinfo` from the same header.
#[repr(C)]
struct RawWorkqueueInfo {
    threads: u32,
    running: u32,
    blocked: u32,
    state: u32,
}

/// One reading. The numbers can change at any moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerThreads {
    /// How many wait for something inside a piece of work.
    pub blocked: u32,
    /// The kernel's `pwq_state`, whose bits `<sys/proc_info.h>` names `WQ_…`.
    pub state: u32,
}

/// `None` when the kernel doesn't tell, or when the process with this pid isn't
/// the one that started at `started` microseconds.
pub(crate) fn worker_threads(pid: u32, started: u64) -> Option<WorkerThreads> {
    const SIZE: c_int = size_of::<RawWorkqueueInfo>() as c_int;
    let mut info = MaybeUninit::<RawWorkqueueInfo>::uninit();
    // SAFETY: the buffer is writable for the size that is passed with it.
    let read = unsafe {
        libc::proc_pidinfo(
            c_int::try_from(pid).ok()?,
            PROC_PIDWORKQUEUEINFO,
            0,
            info.as_mut_ptr().cast(),
            SIZE,
        )
    };
    if read != SIZE {
        return None;
    }
    // SAFETY: the kernel filled the whole structure, and every value of it is
    // valid for four integers.
    let info = unsafe { info.assume_init() };
    // Asked after the reading: a process that still runs then had the pid all
    // the time since its start.
    (crate::process_start_time_micros(pid) == Some(started)).then_some(WorkerThreads {
        blocked: info.blocked,
        state: info.state,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use super::*;

    const BLOCKED: &str = "CEREBELLUM_TEST_BLOCKED_WORKERS";
    const HELPER: &str = "worker_threads::tests::block_worker_threads_for_the_test";
    const PATIENCE: Duration = Duration::from_secs(30);
    /// So many of these threads macOS gives a process at least.
    const LIMIT: usize = 64;

    extern "C" {
        fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut c_void;
        fn dispatch_async_f(
            queue: *mut c_void,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }

    extern "C" fn block_for_ever(started: *mut c_void) {
        // SAFETY: the helper leaked this sender, and one can be used from
        // several threads.
        let started = unsafe { &*started.cast::<mpsc::Sender<()>>() };
        started.send(()).unwrap();
        loop {
            std::thread::park();
        }
    }

    /// Not a check: the test below runs only this in a process of its own.
    #[test]
    #[ignore = "blocks worker threads for another test"]
    fn block_worker_threads_for_the_test() {
        let Ok(count) = std::env::var(BLOCKED) else {
            return;
        };
        let (started, blocked) = mpsc::channel();
        let started: *mut mpsc::Sender<()> = Box::into_raw(Box::new(started));
        let count: usize = count.parse().unwrap();
        for _ in 0..count {
            // SAFETY: the global queue always exists, and the context lives as
            // long as this process.
            unsafe {
                dispatch_async_f(
                    dispatch_get_global_queue(0, 0),
                    started.cast(),
                    block_for_ever,
                );
            }
        }
        // The rest never gets a thread.
        for _ in 0..count.min(LIMIT) {
            blocked.recv_timeout(PATIENCE).unwrap();
        }
        println!("\nall blocked");
        // The other test ends this process.
        std::thread::sleep(PATIENCE * 2);
    }

    /// Ends the helper, also when the test fails.
    struct Helper(Child);

    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Helper {
        fn start(count: u32) -> Self {
            let child = Command::new(std::env::current_exe().unwrap())
                .args([HELPER, "--exact", "--ignored", "--nocapture"])
                .env(BLOCKED, count.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut helper = Self(child);
            let output = BufReader::new(helper.0.stdout.take().unwrap());
            let ready = output
                .lines()
                .any(|line| line.is_ok_and(|line| line == "all blocked"));
            assert!(ready, "the helper ended before its threads were blocked");
            helper
        }
    }

    #[test]
    fn a_child_with_blocked_worker_threads_reads_back_as_their_number() {
        for count in [5, 12] {
            let helper = Helper::start(count);
            let pid = helper.0.id();
            let started = crate::process_start_time_micros(pid).unwrap();
            // The last thread said that it runs a moment before it blocked.
            let end = Instant::now() + PATIENCE;
            loop {
                let read = worker_threads(pid, started).expect("the kernel tells");
                if read.blocked == count {
                    assert_eq!(read.state & 1, 0, "far from the limit: {read:?}");
                    break;
                }
                assert!(Instant::now() < end, "{count} are blocked, not {read:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(worker_threads(pid, started + 1), None, "another process");
            drop(helper);
            assert_eq!(worker_threads(pid, started), None, "it is gone");
        }
    }

    #[test]
    fn a_child_that_wants_more_threads_than_macos_gives_it_reads_back_as_that() {
        let helper = Helper::start(200);
        let pid = helper.0.id();
        let started = crate::process_start_time_micros(pid).unwrap();
        let end = Instant::now() + PATIENCE;
        loop {
            let read = worker_threads(pid, started).expect("the kernel tells");
            // WQ_EXCEEDED_CONSTRAINED_THREAD_LIMIT
            if read.blocked as usize >= LIMIT && read.state & 1 == 1 {
                break;
            }
            assert!(Instant::now() < end, "not at the limit: {read:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
