//! What the kernel says about the shared worker threads of another process, the
//! ones that its dispatch queues run on. It needs no permission, sends the
//! process nothing, and works while the process answers nobody.

use std::time::{Duration, Instant};

/// How long one reading tries at most.
///
/// The kernel refuses while the process's work queue is locked, for example
/// while threads are added to it, and it says `ESRCH` then, as for a process
/// that doesn't exist. So a refusal alone tells nothing. Measured on macOS 27
/// with a reading about every 0.1 ms while Mail started: 6 to 8 refusals among
/// 8,500 answers, nearly all of them shorter than 1.3 ms, one of 20.7 ms. A
/// process also has no work queue in its first milliseconds.
pub const LONGEST_READING: Duration = Duration::from_millis(50);
const BETWEEN_TRIES: Duration = Duration::from_millis(1);

/// One reading. The numbers can change at any moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkerThreads {
    /// How many wait for something inside a piece of work.
    pub blocked: u32,
    /// The kernel's `pwq_state`, whose bits `<sys/proc_info.h>` names `WQ_…`.
    pub state: u32,
}

/// What a reading needs from the system, so that tests can refuse at will.
trait Kernel {
    /// `None` when the kernel refuses.
    fn ask(&mut self) -> Option<WorkerThreads>;
    /// Whether the process that is meant still runs.
    fn runs(&mut self) -> bool;
    fn now(&self) -> Instant;
    fn sleep(&mut self, time: Duration);
}

/// Asks until the kernel answers, the process has ended or the time is over, and
/// at least once.
fn read(kernel: &mut impl Kernel, deadline: Instant) -> Option<WorkerThreads> {
    let end = deadline.min(kernel.now() + LONGEST_READING);
    loop {
        let answer = kernel.ask();
        // After the answer: a process that still runs then had the pid all the
        // time since its start.
        if !kernel.runs() {
            return None;
        }
        if answer.is_some() {
            return answer;
        }
        let left = end.saturating_duration_since(kernel.now());
        if left.is_zero() {
            return None;
        }
        kernel.sleep(BETWEEN_TRIES.min(left));
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::worker_threads;

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::c_int;
    use std::mem::{size_of, MaybeUninit};

    use super::{Duration, Instant, Kernel, WorkerThreads};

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

    struct Process {
        pid: u32,
        started: u64,
    }

    impl Kernel for Process {
        fn ask(&mut self) -> Option<WorkerThreads> {
            const SIZE: c_int = size_of::<RawWorkqueueInfo>() as c_int;
            let mut info = MaybeUninit::<RawWorkqueueInfo>::uninit();
            // SAFETY: the buffer is writable for the size that is passed with it.
            let read = unsafe {
                libc::proc_pidinfo(
                    c_int::try_from(self.pid).ok()?,
                    PROC_PIDWORKQUEUEINFO,
                    0,
                    info.as_mut_ptr().cast(),
                    SIZE,
                )
            };
            if read != SIZE {
                return None;
            }
            // SAFETY: the kernel filled the whole structure, and every value of it
            // is valid for four integers.
            let info = unsafe { info.assume_init() };
            Some(WorkerThreads {
                blocked: info.blocked,
                state: info.state,
            })
        }

        fn runs(&mut self) -> bool {
            crate::process_start_time_micros(self.pid) == Some(self.started)
        }

        fn now(&self) -> Instant {
            Instant::now()
        }

        fn sleep(&mut self, time: Duration) {
            std::thread::sleep(time);
        }
    }

    /// `None` when the process with this pid isn't the one that started at
    /// `started` microseconds, or when the kernel still refuses at `deadline` or
    /// after [`super::LONGEST_READING`].
    pub(crate) fn worker_threads(
        pid: u32,
        started: u64,
        deadline: Instant,
    ) -> Option<WorkerThreads> {
        super::read(&mut Process { pid, started }, deadline)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: WorkerThreads = WorkerThreads {
        blocked: 48,
        state: 0x10,
    };

    /// Its clock only moves while it sleeps.
    struct Fake {
        refusals: usize,
        /// The process ends after this many tries.
        ends_after: usize,
        tries: usize,
        now: Instant,
    }

    impl Kernel for Fake {
        fn ask(&mut self) -> Option<WorkerThreads> {
            self.tries += 1;
            (self.tries > self.refusals && self.tries <= self.ends_after).then_some(ANSWER)
        }

        fn runs(&mut self) -> bool {
            self.tries < self.ends_after
        }

        fn now(&self) -> Instant {
            self.now
        }

        fn sleep(&mut self, time: Duration) {
            self.now += time;
        }
    }

    /// The answer, the number of tries and the milliseconds it took.
    fn reading(
        refusals: usize,
        ends_after: usize,
        time: Duration,
    ) -> (Option<WorkerThreads>, usize, u128) {
        let start = Instant::now();
        let mut kernel = Fake {
            refusals,
            ends_after,
            tries: 0,
            now: start,
        };
        let answer = read(&mut kernel, start + time);
        (answer, kernel.tries, (kernel.now - start).as_millis())
    }

    #[test]
    fn a_refusal_is_asked_again_until_the_kernel_answers_or_the_time_is_over() {
        let long = Duration::from_secs(10);
        for (refusals, answer, tries, took) in [
            (0, Some(ANSWER), 1, 0),
            (1, Some(ANSWER), 2, 1),
            (20, Some(ANSWER), 21, 20),
            (usize::MAX, None, 51, 50),
        ] {
            let read = reading(refusals, usize::MAX, long);
            assert_eq!(read, (answer, tries, took), "{refusals} refusals");
        }
    }

    #[test]
    fn a_nearer_deadline_ends_the_tries_but_one_is_always_made() {
        let near = Duration::from_millis(5);
        assert_eq!(reading(usize::MAX, usize::MAX, near), (None, 6, 5));
        let over = Duration::ZERO;
        assert_eq!(reading(usize::MAX, usize::MAX, over), (None, 1, 0));
        assert_eq!(reading(0, usize::MAX, over), (Some(ANSWER), 1, 0));
    }

    #[test]
    fn a_process_that_ended_is_not_asked_again_and_its_numbers_do_not_count() {
        let long = Duration::from_secs(10);
        // Between two tries, after the first one, and during an answer.
        assert_eq!(reading(usize::MAX, 3, long), (None, 3, 2));
        assert_eq!(reading(usize::MAX, 1, long), (None, 1, 0));
        assert_eq!(reading(2, 3, long), (None, 3, 2));
    }
}

/// With real processes.
#[cfg(all(test, target_os = "macos"))]
mod process_tests {
    use std::ffi::c_void;
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc;

    use super::*;

    const BLOCKED: &str = "CEREBELLUM_TEST_BLOCKED_WORKERS";
    const HELPER: &str = "worker_threads::process_tests::block_worker_threads_for_the_test";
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
    #[ignore = "helper: blocks worker threads for another test"]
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

    fn read_now(pid: u32, started: u64) -> Option<WorkerThreads> {
        worker_threads(pid, started, Instant::now() + PATIENCE)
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
                let read = read_now(pid, started).expect("the kernel tells");
                if read.blocked == count {
                    assert_eq!(read.state & 1, 0, "far from the limit: {read:?}");
                    break;
                }
                assert!(Instant::now() < end, "{count} are blocked, not {read:?}");
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(read_now(pid, started + 1), None, "another process");
            drop(helper);
            assert_eq!(read_now(pid, started), None, "it is gone");
        }
    }

    #[test]
    fn a_child_that_wants_more_threads_than_macos_gives_it_reads_back_as_that() {
        let helper = Helper::start(200);
        let pid = helper.0.id();
        let started = crate::process_start_time_micros(pid).unwrap();
        let end = Instant::now() + PATIENCE;
        loop {
            let read = read_now(pid, started).expect("the kernel tells");
            // WQ_EXCEEDED_CONSTRAINED_THREAD_LIMIT
            if read.blocked as usize >= LIMIT && read.state & 1 == 1 {
                break;
            }
            assert!(Instant::now() < end, "not at the limit: {read:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
